//! 端到端集成测试：经 `#[no_mangle] extern "C"` 入口驱动数据面 7 个导出
//! （`iocomm_connect` / `conn_send` / `endpoint_send` / `conn_recv` / `endpoint_recv` /
//! `conn_destroy` / `message_release`）。
//!
//! 设计要点：
//! - **黑盒**：只经 C 入口观测（返回码、`iocomm_message` 字段、`out_delivered`）。
//! - **独立二进制 + 串行**：自带 [`LOCK`]；端点名 / inproc 地址用 [`uniq`]（含 pid + 计数器），
//!   避免与其它测试二进制及进程级名字锁撞车；[`Guard`] 销毁 Runtime（含 panic 路径）。
//! - **线程模型**：loop 由独立 driver 线程 `run_once(budget)` 推进，main 线程做同步 API 调用
//!   （`run_once` 记录该驱动线程为 loop 线程；main 不被记录，故同步调用不触发 `WOULD_DEADLOCK`）。
//!   线程协作只用 `mpsc`/原子标志，不用固定 sleep 猜时序。
//! - **用例设计依据**：验收标准即已批准计划「测试」小节（覆盖：单 Runtime 闭环元数据、两 Runtime 跨端
//!   `source_node`、`ep_owner==0` 无扇出、空 payload 两形态、背压 `recv_queue_max=2` 保序、
//!   短轮 `run_once` 不拖长 recv、lock-busy 不掩盖静态前置与拉取模式、错误码矩阵（connect/send/recv/
//!   destroy）、loop 线程 `WOULD_DEADLOCK`、跨线程阻塞 recv、对端销毁后排空再 `DISCONNECTED`）。
//!   期望值来源：计划所引契约条文（c-abi.md §3.2.1 / §5.1c / §6.2 / §6.3）与 `iocomm_message` 冻结字段序。
//! - **慢速用例**：[`lock_busy_preserves_error_codes_and_pull_mode`] 故意让 driver 以 `run_once(2000)`
//!   持锁（真实时间 ~2 s）、[`recv_deadline_final_read_does_not_report_false_timeout`]（~0.8 s）与
//!   [`recv_deadline_final_read_returns_error_code_when_lock_stays_busy`]（~0.4 s）以 `run_for` 持锁跨过
//!   等待截止时刻（慢速测试 TPERF-001 例外：验证锁竞争边界所需）。
//! - **DET-002 例外清单**：[`recv_timeout_not_dragged_by_short_loop_rounds`]（观测真实等待时长上界）、
//!   [`recv_deadline_final_read_does_not_report_false_timeout`] / [`recv_deadline_final_read_returns_error_code_when_lock_stays_busy`]
//!   （以真实 ms 截止驱动被测 wait，并需一个确定的初始取锁窗口）——均为观测等待时限所必需的真实时钟使用。

use std::ffi::{c_char, CStr};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use iocomm::abi::{
    AbiError, AbiHeader, EndpointConfigC, MessageC, RuntimeConfigC, SendOptionsC, SliceC,
};
use iocomm_core::error::ErrorCode;

// 外部符号由 capi crate 的 `#[no_mangle]` 提供；此处按 C 签名声明。
extern "C" {
    fn iocomm_runtime_create(
        cfg: *const RuntimeConfigC,
        out_rt: *mut u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_runtime_destroy(rt: u64);
    fn iocomm_runtime_stop(rt: u64, timeout_ms: u64, err: *mut AbiError) -> i32;
    fn iocomm_runtime_run_once(rt: u64, timeout_ms: u64, err: *mut AbiError) -> i32;
    fn iocomm_runtime_run_for(rt: u64, duration_ms: u64, err: *mut AbiError) -> i32;
    fn iocomm_runtime_wakeup(rt: u64) -> i32;
    fn iocomm_endpoint_create(
        rt: u64,
        cfg: *const EndpointConfigC,
        out_ep: *mut u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_endpoint_destroy(rt: u64, ep: u64, err: *mut AbiError) -> i32;
    fn iocomm_connect(
        rt: u64,
        ep_owner: u64,
        transport: *const c_char,
        transport_len: u64,
        addr: *const c_char,
        addr_len: u64,
        connect_timeout_ms: u64,
        out_conn: *mut u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_conn_send(
        rt: u64,
        conn: u64,
        opt: *const SendOptionsC,
        payload: SliceC,
        timeout_ms: u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_endpoint_send(
        rt: u64,
        ep: u64,
        opt: *const SendOptionsC,
        payload: SliceC,
        timeout_ms: u64,
        out_delivered: *mut u32,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_conn_recv(
        rt: u64,
        conn: u64,
        out: *mut MessageC,
        timeout_ms: u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_endpoint_recv(
        rt: u64,
        ep: u64,
        out: *mut MessageC,
        timeout_ms: u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_conn_destroy(rt: u64, conn: u64, err: *mut AbiError) -> i32;
    fn iocomm_message_release(msg: *mut MessageC);
}

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn sentinel() -> AbiError {
    AbiError {
        size: 0xDEAD,
        code: 0x7FFF,
        message: [0x5A as c_char; 256],
    }
}

fn uniq(tag: &str) -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    format!("d-{tag}-{}-{n}", std::process::id())
}

fn hdr<T>() -> AbiHeader {
    AbiHeader {
        size: size_of::<T>() as u32,
        abi_major: 1,
        abi_minor: 0,
        reserved0: 0,
        features: 0,
        features_required: 0,
    }
}

fn rt_cfg(node_id: u64, recv_queue_max: u32) -> RuntimeConfigC {
    RuntimeConfigC {
        hdr: hdr::<RuntimeConfigC>(),
        driver_mode: 1, // Manual
        reserved8: [0; 7],
        node_id,
        state_dir: std::ptr::null(),
        state_dir_len: 0,
        node_name: std::ptr::null(),
        node_name_len: 0,
        send_queue_max: 0,
        recv_queue_max,
        max_message_size: 0,
        max_handles: 0,
        default_overflow_policy: 0,
        reserved1: [0; 7],
        monitor_budget_bytes: 0,
        log_fn: None,
        log_user: std::ptr::null_mut(),
        audit_fn: None,
        audit_user: std::ptr::null_mut(),
        queue_budget_bytes: 0,
        queue_total_bytes: 0,
    }
}

fn ep_cfg(name: &str, listen: Option<(&str, &str)>) -> EndpointConfigC {
    let (lt, ltp, la, lap) = match listen {
        Some((t, a)) => (
            t.as_ptr() as *const c_char,
            t.len() as u64,
            a.as_ptr() as *const c_char,
            a.len() as u64,
        ),
        None => (std::ptr::null(), 0, std::ptr::null(), 0),
    };
    EndpointConfigC {
        hdr: hdr::<EndpointConfigC>(),
        name: name.as_ptr() as *const c_char,
        name_len: name.len() as u64,
        listen_transport: lt,
        listen_transport_len: ltp,
        listen_addr: la,
        listen_addr_len: lap,
        flags: 0,
        queue_limit: 0,
        iface_index: 0,
        overflow_policy: 0,
        publish_local: 0,
        reserved8: [0; 2],
        tcp_nodelay: 0,
        reserved9: [0; 5],
        listen_backlog: 0,
        queue_budget_bytes: 0,
    }
}

fn opts(correlation_id: u64, flags: u8) -> SendOptionsC {
    SendOptionsC {
        hdr: hdr::<SendOptionsC>(),
        flags,
        reserved8: [0; 7],
        correlation_id,
        queue_timeout_ms: 0,
    }
}

fn bytes_slice(b: &[u8]) -> SliceC {
    SliceC {
        data: b.as_ptr(),
        len: b.len() as u64,
    }
}

/// RAII：Drop 时销毁 Runtime（含断言 panic 路径）。
struct RtGuard {
    rt: u64,
}

impl Drop for RtGuard {
    fn drop(&mut self) {
        // SAFETY: 句柄有效；destroy 幂等。
        unsafe { iocomm_runtime_destroy(self.rt) };
    }
}

fn rt_create(node_id: u64, recv_queue_max: u32) -> (u64, RtGuard) {
    let cfg = rt_cfg(node_id, recv_queue_max);
    let mut rt = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_runtime_create(&cfg, &mut rt, &mut err) };
    assert_eq!(rc, 0, "create runtime 应成功");
    assert_eq!(err.size, 0xDEAD, "成功路径不写 err");
    (rt, RtGuard { rt })
}

fn ep_create(rt: u64, name: &str, listen: Option<(&str, &str)>) -> u64 {
    let cfg = ep_cfg(name, listen);
    let mut ep = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_endpoint_create(rt, &cfg, &mut ep, &mut err) };
    assert_eq!(rc, 0, "endpoint_create 应成功");
    ep
}

fn connect_call(rt: u64, ep_owner: u64, transport: &str, addr: &str) -> (i32, u64, AbiError) {
    let mut out = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效；字符串存活于本帧。
    let rc = unsafe {
        iocomm_connect(
            rt,
            ep_owner,
            transport.as_ptr() as *const c_char,
            transport.len() as u64,
            addr.as_ptr() as *const c_char,
            addr.len() as u64,
            0,
            &mut out,
            &mut err,
        )
    };
    (rc, out, err)
}

fn connect_ok(rt: u64, ep_owner: u64, addr: &str) -> u64 {
    let (rc, out, _) = connect_call(rt, ep_owner, "inproc", addr);
    assert_eq!(rc, 0, "connect 应成功");
    assert_ne!(out, 0);
    out
}

fn conn_send_call(
    rt: u64,
    conn: u64,
    opt: &SendOptionsC,
    payload: SliceC,
    t: u64,
) -> (i32, AbiError) {
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_conn_send(rt, conn, opt, payload, t, &mut err) };
    (rc, err)
}

fn endpoint_send_call(
    rt: u64,
    ep: u64,
    opt: &SendOptionsC,
    payload: SliceC,
    t: u64,
) -> (i32, u32, AbiError) {
    let mut delivered = 0u32;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_endpoint_send(rt, ep, opt, payload, t, &mut delivered, &mut err) };
    (rc, delivered, err)
}

fn conn_recv_call(rt: u64, conn: u64, timeout_ms: u64) -> (i32, MessageC, AbiError) {
    let mut out: MessageC = unsafe { std::mem::zeroed() };
    let mut err = sentinel();
    // SAFETY: out/err 有效。
    let rc = unsafe { iocomm_conn_recv(rt, conn, &mut out, timeout_ms, &mut err) };
    (rc, out, err)
}

fn endpoint_recv_call(rt: u64, ep: u64, timeout_ms: u64) -> (i32, MessageC, AbiError) {
    let mut out: MessageC = unsafe { std::mem::zeroed() };
    let mut err = sentinel();
    // SAFETY: out/err 有效。
    let rc = unsafe { iocomm_endpoint_recv(rt, ep, &mut out, timeout_ms, &mut err) };
    (rc, out, err)
}

fn conn_destroy_call(rt: u64, conn: u64) -> (i32, AbiError) {
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_conn_destroy(rt, conn, &mut err) };
    (rc, err)
}

fn assert_code(rc: i32, err: &AbiError, want: ErrorCode) {
    assert_eq!(
        rc, want as i32,
        "返回码应为 {:?}（err.code={}）",
        want, err.code
    );
    if want != ErrorCode::Ok {
        assert_eq!(err.code, want as i32, "err.code 应与返回码一致");
    }
}

fn msg_bytes(m: &MessageC) -> Vec<u8> {
    if m.payload.len == 0 {
        return Vec::new();
    }
    // SAFETY: 消息由 recv 写入且在本调用期间有效（下一次同对象 recv 前）。
    unsafe { std::slice::from_raw_parts(m.payload.data, m.payload.len as usize) }.to_vec()
}

/// 驱动线程：持续 `run_once(budget)` 直到 stop；`budget` 可动态调整（锁忙测试用）。
struct Driver {
    stop: Arc<AtomicBool>,
    budget: Arc<AtomicU64>,
    join: Option<JoinHandle<()>>,
    rt: u64,
}

impl Driver {
    fn start(rt: u64, budget_ms: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let budget = Arc::new(AtomicU64::new(budget_ms));
        let (s, b) = (Arc::clone(&stop), Arc::clone(&budget));
        let join = thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                let bm = b.load(Ordering::SeqCst);
                // SAFETY: rt 由调用方保证存活至 Driver drop 前。
                let _ = unsafe { iocomm_runtime_run_once(rt, bm, std::ptr::null_mut()) };
            }
        });
        Self {
            stop,
            budget,
            join: Some(join),
            rt,
        }
    }

    fn set_budget(&self, ms: u64) {
        self.budget.store(ms, Ordering::SeqCst);
        // 唤醒当前（可能很长的）run_once，使新预算尽快生效。
        // SAFETY: rt 存活。
        let _ = unsafe { iocomm_runtime_wakeup(self.rt) };
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // SAFETY: rt 存活（Driver 先于 RtGuard 声明/drop）。
        let _ = unsafe { iocomm_runtime_wakeup(self.rt) };
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

// ───────────────────────── 单 Runtime 自连闭环 + 元数据 + release 幂等 ─────────────────────────

#[test]
fn single_runtime_loopback_metadata_and_release() {
    let _g = lock();
    let (rt, _rtg) = rt_create(7, 0);
    let addr = uniq("lp");
    let listener = ep_create(rt, &uniq("lp-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("lp-owner"), None);

    // 首次 endpoint_recv（无消息）→ TIMEOUT，并启用端点拉取模式。
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    let drv = Driver::start(rt, 1);

    let conn = connect_ok(rt, owner, &addr);

    // conn → listener（端点级拉取）。
    let (rc, err) = conn_send_call(rt, conn, &opts(0x1234, 0), bytes_slice(b"hello"), 0);
    assert_code(rc, &err, ErrorCode::Ok);

    let (rc, mut m, err) = endpoint_recv_call(rt, listener, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(m.size, 72);
    assert_eq!(m.reserved0, 0);
    assert_eq!(msg_bytes(&m), b"hello");
    assert_ne!(m.from, 0, "from 应为来源连接句柄");
    assert_eq!(m.source_node, 7);
    assert_eq!(m.sequence, 1);
    assert_ne!(m.timestamp_ns, 0);
    assert_eq!(m.correlation_id, 0x1234);
    assert_eq!(m.clock_synced, 0);
    assert_eq!(m.reserved1, [0u8; 7]);

    // listener → conn（端点扇出）。
    let (rc, delivered, err) =
        endpoint_send_call(rt, listener, &opts(9, 0), bytes_slice(b"world"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(delivered, 1);

    let (rc, m2, err) = conn_recv_call(rt, conn, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(msg_bytes(&m2), b"world");
    assert_eq!(m2.from, conn);
    assert_eq!(m2.source_node, 7);
    assert_eq!(m2.sequence, 1);
    assert_eq!(m2.correlation_id, 9);
    assert_eq!(m2.clock_synced, 0);
    assert_eq!(m2.reserved0, 0);
    assert_eq!(m2.reserved1, [0u8; 7]);

    // message_release：幂等（两次 + NULL + 栈上自造 MessageC）不崩。
    let mut stack_msg: MessageC = unsafe { std::mem::zeroed() };
    // SAFETY: 指针有效或 NULL；幂等空操作。
    unsafe {
        iocomm_message_release(&mut m);
        iocomm_message_release(&mut m);
        iocomm_message_release(std::ptr::null_mut());
        iocomm_message_release(&mut stack_msg);
    }
    drop(drv);
}

// ───────────────────────── 两 Runtime 跨端元数据 ─────────────────────────

#[test]
fn two_runtimes_cross_node_metadata() {
    let _g = lock();
    let (r1, _g1) = rt_create(1, 0);
    let (r2, _g2) = rt_create(2, 0);
    let addr = uniq("x");

    let listener2 = ep_create(r2, &uniq("x-listener"), Some(("inproc", &addr)));
    let owner1 = ep_create(r1, &uniq("x-owner"), None);

    // R2 先启用端点拉取。
    let (rc, _, err) = endpoint_recv_call(r2, listener2, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    let d1 = Driver::start(r1, 1);
    let d2 = Driver::start(r2, 1);

    let conn = connect_ok(r1, owner1, &addr);

    let (rc, err) = conn_send_call(r1, conn, &opts(0xAB, 0), bytes_slice(b"ping"), 0);
    assert_code(rc, &err, ErrorCode::Ok);

    let (rc, m, err) = endpoint_recv_call(r2, listener2, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(msg_bytes(&m), b"ping");
    assert_ne!(m.from, 0);
    assert_eq!(m.source_node, 1, "来源应为发送侧 node_id(1)，非接收侧 2");
    assert_eq!(m.sequence, 1);
    assert_eq!(m.correlation_id, 0xAB);

    let (rc, delivered, err) =
        endpoint_send_call(r2, listener2, &opts(0xCD, 0), bytes_slice(b"pong"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(delivered, 1);

    let (rc, m2, err) = conn_recv_call(r1, conn, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(msg_bytes(&m2), b"pong");
    assert_eq!(m2.from, conn);
    assert_eq!(m2.source_node, 2, "来源应为对端 node_id(2)");
    assert_eq!(m2.sequence, 1);
    assert_eq!(m2.correlation_id, 0xCD);

    drop(d1);
    drop(d2);
}

// ───────────────────────── ep_owner == 0 无主连接 ─────────────────────────

#[test]
fn ep_owner_zero_connect_and_no_fanout() {
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("o0");
    let listener = ep_create(rt, &uniq("o0-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("o0-owner"), None);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    let drv = Driver::start(rt, 1);

    let owned = connect_ok(rt, owner, &addr);
    let ownerless = connect_ok(rt, 0, &addr);

    // 无主连接仍可发送。
    let (rc, err) = conn_send_call(rt, ownerless, &opts(0, 0), bytes_slice(b"hi"), 0);
    assert_code(rc, &err, ErrorCode::Ok);

    // owner 端点扇出只含 owned 连接（1 条）——无主连接不进入任何端点 members。
    let (rc, delivered, err) = endpoint_send_call(rt, owner, &opts(0, 0), bytes_slice(b"fan"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(delivered, 1, "无主连接不得计入端点扇出");

    // 销毁 owned 后 owner 端点无成员 → NO_RECEIVER。
    let (rc, err) = conn_destroy_call(rt, owned);
    assert_code(rc, &err, ErrorCode::Ok);
    let (rc, _, err) = endpoint_send_call(rt, owner, &opts(0, 0), bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::NoReceiver);

    // 无主连接自身是正常句柄，可销毁。
    let (rc, err) = conn_destroy_call(rt, ownerless);
    assert_code(rc, &err, ErrorCode::Ok);
    drop(drv);
}

// ───────────────────────── 空 payload ─────────────────────────

#[test]
fn empty_payload_variants() {
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("ep");
    let listener = ep_create(rt, &uniq("ep-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("ep-owner"), None);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    let drv = Driver::start(rt, 1);
    let conn = connect_ok(rt, owner, &addr);

    // {data=NULL, len=0}：合法空消息，不得走 from_raw_parts(NULL, 0)。
    let null_slice = SliceC {
        data: std::ptr::null(),
        len: 0,
    };
    let (rc, err) = conn_send_call(rt, conn, &opts(1, 0), null_slice, 0);
    assert_code(rc, &err, ErrorCode::Ok);

    // {data=非空, len=0}。
    let nonnull: [u8; 4] = [1, 2, 3, 4];
    let nonnull_slice = SliceC {
        data: nonnull.as_ptr(),
        len: 0,
    };
    let (rc, err) = conn_send_call(rt, conn, &opts(2, 0), nonnull_slice, 0);
    assert_code(rc, &err, ErrorCode::Ok);

    let (rc, m1, err) = endpoint_recv_call(rt, listener, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(m1.payload.len, 0);
    assert_eq!(m1.correlation_id, 1);

    let (rc, m2, err) = endpoint_recv_call(rt, listener, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(m2.payload.len, 0);
    assert_eq!(m2.correlation_id, 2);
    drop(drv);
}

// ───────────────────────── 背压（recv_queue_max=2）+ 拉取后恢复 + 保序 ─────────────────────────

#[test]
fn backpressure_and_pull_order() {
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 2);
    let addr = uniq("bp");
    let listener = ep_create(rt, &uniq("bp-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("bp-owner"), None);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    let drv = Driver::start(rt, 1);
    let conn = connect_ok(rt, owner, &addr);

    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), bytes_slice(b"m1"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), bytes_slice(b"m2"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    // 第 3 条：接收队列满（2）→ WOULD_BLOCK（未写入）。
    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), bytes_slice(b"m3"), 0);
    assert_code(rc, &err, ErrorCode::WouldBlock);

    // 取 1 条后再发成功；整体保序。
    let (rc, m1, err) = endpoint_recv_call(rt, listener, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(msg_bytes(&m1), b"m1");

    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), bytes_slice(b"m3"), 0);
    assert_code(rc, &err, ErrorCode::Ok);

    let (rc, m2, err) = endpoint_recv_call(rt, listener, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(msg_bytes(&m2), b"m2");
    let (rc, m3, err) = endpoint_recv_call(rt, listener, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(msg_bytes(&m3), b"m3");
    drop(drv);
}

// ───────────────────────── recv 超时不被短轮次 run_once 拖长 ─────────────────────────

#[test]
fn recv_timeout_not_dragged_by_short_loop_rounds() {
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("tq");
    let listener = ep_create(rt, &uniq("tq-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("tq-owner"), None);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    let drv = Driver::start(rt, 5);
    let conn = connect_ok(rt, owner, &addr);

    // DET-002 显式例外：此用例观测真实等待时长（验证非阻塞取锁使等待≈timeout_ms）。
    let t0 = Instant::now();
    let (rc, _, err) = conn_recv_call(rt, conn, 50);
    let elapsed = t0.elapsed();
    assert_code(rc, &err, ErrorCode::Timeout);
    assert!(
        elapsed.as_millis() < 1000,
        "等待应≈50ms 量级（宽松上界 1s），实测 {:?}",
        elapsed
    );
    drop(drv);
}

// ───────────────────────── lock-busy 回归（MAJ-1/MAJ-2） ─────────────────────────

#[test]
fn lock_busy_preserves_error_codes_and_pull_mode() {
    // 慢速用例（TPERF-001 例外）：driver 初期以 run_once(2000) 持 loop-plane 锁（真实时间 ~2 s，
    // 验证锁竞争边界——静态前置错误码与端点拉取模式启用不被锁忙吞掉，见计划 MAJ-1/MAJ-2）。
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("lb");
    let _listener = ep_create(rt, &uniq("lb-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("lb-owner"), None);

    // driver 以长轮 run_once(2000) 持 loop-plane 锁（无事件时会持满 ~2000ms）。
    let drv = Driver::start(rt, 2000);

    // 1) 静态前置错误码不被 TIMEOUT 掩盖：已销毁 conn 的 recv → STALE_HANDLE（timeout 0 与 50）。
    let victim = connect_ok(rt, owner, &addr);
    let (rc, err) = conn_destroy_call(rt, victim);
    assert_code(rc, &err, ErrorCode::Ok);
    let (rc, _, err) = conn_recv_call(rt, victim, 0);
    assert_code(rc, &err, ErrorCode::StaleHandle);
    let (rc, _, err) = conn_recv_call(rt, victim, 50);
    assert_code(rc, &err, ErrorCode::StaleHandle);

    // 2) 首次 endpoint_recv 在长轮持锁期间仍必须启用拉取模式（返回 TIMEOUT 前已入门面）。
    let addr2 = uniq("lb2");
    let listener2 = ep_create(rt, &uniq("lb2-listener"), Some(("inproc", &addr2)));
    let (rc, _, err) = endpoint_recv_call(rt, listener2, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    // 之后驱动改用短轮以免测试被长轮拖慢。
    drv.set_budget(5);
    let owner2 = ep_create(rt, &uniq("lb2-owner"), None);
    let conn2 = connect_ok(rt, owner2, &addr2);
    let (rc, err) = conn_send_call(rt, conn2, &opts(0x5A, 0), bytes_slice(b"after"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    // 能收到 ⇒ 首调 TIMEOUT 返回前门面 endpoint_recv 已执行过（拉取模式已启用）。
    let (rc, m, err) = endpoint_recv_call(rt, listener2, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(msg_bytes(&m), b"after");
    drop(drv);
}

// ───────────────────────── 错误码矩阵 ─────────────────────────

#[test]
fn connect_error_matrix() {
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let owner = ep_create(rt, &uniq("ce-owner"), None);

    // out_conn NULL → INVALID_ARGUMENT。
    let mut err = sentinel();
    // SAFETY: 指针有效（out 为 NULL 属被测输入）。
    let rc = unsafe {
        iocomm_connect(
            rt,
            owner,
            b"inproc".as_ptr() as *const c_char,
            6,
            b"x".as_ptr() as *const c_char,
            1,
            0,
            std::ptr::null_mut(),
            &mut err,
        )
    };
    assert_code(rc, &err, ErrorCode::InvalidArgument);

    // transport 空 → INVALID_ARGUMENT。
    let (rc, _, err) = connect_call(rt, owner, "", "x");
    assert_code(rc, &err, ErrorCode::InvalidArgument);

    // 未知 transport 优先于 addr 空校验 → NOT_SUPPORTED。
    let (rc, _, err) = connect_call(rt, owner, "tcp", "");
    assert_code(rc, &err, ErrorCode::NotSupported);

    // inproc + addr 空 → INVALID_ARGUMENT。
    let (rc, _, err) = connect_call(rt, owner, "inproc", "");
    assert_code(rc, &err, ErrorCode::InvalidArgument);

    // 未知 inproc 名 → DISCONNECTED。
    let (rc, _, err) = connect_call(rt, owner, "inproc", &uniq("no-such"));
    assert_code(rc, &err, ErrorCode::Disconnected);

    // 无效 ep_owner → STALE_HANDLE。
    let (rc, _, err) = connect_call(rt, 0xDEAD_BEEF, "inproc", &uniq("x"));
    assert_code(rc, &err, ErrorCode::StaleHandle);

    // Stopped → CLOSED。
    let mut err = sentinel();
    // SAFETY: 指针有效。
    unsafe { assert_eq!(iocomm_runtime_stop(rt, 0, &mut err), 0) };
    let (rc, _, err) = connect_call(rt, owner, "inproc", &uniq("x"));
    assert_code(rc, &err, ErrorCode::Closed);
}

#[test]
fn send_error_matrix() {
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("se");
    let listener = ep_create(rt, &uniq("se-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("se-owner"), None);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    // connect 须先于首次 run_once（driver 尚未启动）。
    let conn = connect_ok(rt, owner, &addr);
    let drv = Driver::start(rt, 1);

    // conn_send: stale → STALE_HANDLE。
    let (rc, err) = conn_send_call(rt, 0xDEAD_BEEF, &opts(0, 0), bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::StaleHandle);

    // data==NULL && len>0 → INVALID_ARGUMENT。
    let bad = SliceC {
        data: std::ptr::null(),
        len: 3,
    };
    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), bad, 0);
    assert_code(rc, &err, ErrorCode::InvalidArgument);

    // opt NULL → INVALID_ARGUMENT。
    let mut err = sentinel();
    // SAFETY: 指针有效（opt NULL 属被测输入）。
    let rc =
        unsafe { iocomm_conn_send(rt, conn, std::ptr::null(), bytes_slice(b"x"), 0, &mut err) };
    assert_code(rc, &err, ErrorCode::InvalidArgument);

    // 小 hdr → INVALID_ARGUMENT。
    let mut o = opts(0, 0);
    o.hdr.size = 8;
    let (rc, err) = conn_send_call(rt, conn, &o, bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::InvalidArgument);

    // 坏 abi_major → NOT_SUPPORTED。
    let mut o = opts(0, 0);
    o.hdr.abi_major = 2;
    let (rc, err) = conn_send_call(rt, conn, &o, bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::NotSupported);

    // 未定义 flags 位 → INVALID_ARGUMENT。
    let mut o = opts(0, 0);
    o.flags = 0x02;
    let (rc, err) = conn_send_call(rt, conn, &o, bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::InvalidArgument);

    // 超 max_message_size → TOO_LARGE（len=u64::MAX 配非空占位指针，不 deref；须在构造切片前被判
    // TooLarge，证明无越界读）。
    let huge = SliceC {
        data: std::ptr::NonNull::<u8>::dangling().as_ptr(),
        len: u64::MAX,
    };
    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), huge, 0);
    assert_code(rc, &err, ErrorCode::TooLarge);

    // endpoint_send: out_delivered NULL → INVALID_ARGUMENT。
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe {
        iocomm_endpoint_send(
            rt,
            owner,
            &opts(0, 0),
            bytes_slice(b"x"),
            0,
            std::ptr::null_mut(),
            &mut err,
        )
    };
    assert_code(rc, &err, ErrorCode::InvalidArgument);

    // 扇出 + CLOSE_AFTER → INVALID_ARGUMENT。
    let (rc, _, err) = endpoint_send_call(rt, owner, &opts(0, 0x01), bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::InvalidArgument);

    // 无成员 → NO_RECEIVER（另建一个从未 connect 过成员的端点）。
    let no_members = ep_create(rt, &uniq("se-empty"), None);
    let (rc, _, err) = endpoint_send_call(rt, no_members, &opts(0, 0), bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::NoReceiver);

    // stale ep → STALE_HANDLE。
    let (rc, _, err) = endpoint_send_call(rt, 0xDEAD_BEEF, &opts(0, 0), bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::StaleHandle);

    // CLOSE_AFTER 成功后同 conn 再 send / recv → STALE_HANDLE；消息仍已送达。
    let (rc, err) = conn_send_call(rt, conn, &opts(7, 0x01), bytes_slice(b"bye"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::StaleHandle);
    let (rc, _, err) = conn_recv_call(rt, conn, 0);
    assert_code(rc, &err, ErrorCode::StaleHandle);
    let (rc, m, err) = endpoint_recv_call(rt, listener, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(msg_bytes(&m), b"bye");
    assert_eq!(m.correlation_id, 7);

    drop(drv);
}

#[test]
fn stopped_send_is_closed_but_recv_allowed() {
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("st");
    let listener = ep_create(rt, &uniq("st-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("st-owner"), None);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);
    let conn = connect_ok(rt, owner, &addr);
    let drv = Driver::start(rt, 1);

    // Stopped 后 conn_send / endpoint_send → CLOSED（Stopped 为第一检查，先于 TOO_LARGE）。
    let mut err = sentinel();
    // SAFETY: 指针有效。
    unsafe { assert_eq!(iocomm_runtime_stop(rt, 0, &mut err), 0) };
    let huge = SliceC {
        data: std::ptr::NonNull::<u8>::dangling().as_ptr(),
        len: u64::MAX,
    };
    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), huge, 0);
    assert_code(rc, &err, ErrorCode::Closed);
    // endpoint_send Stopped → CLOSED（注意：Stopped+超限亦为 CLOSED；此处用正常 payload）。
    let (rc, _, err) = endpoint_send_call(rt, listener, &opts(0, 0), bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::Closed);
    // recv 属只读白名单：Stopped 下仍可调用（空队列 → TIMEOUT，而非 CLOSED）。
    let (rc, _, err) = conn_recv_call(rt, conn, 0);
    assert_code(rc, &err, ErrorCode::Timeout);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);
    drop(drv);
}

#[test]
fn recv_and_destroy_error_matrix() {
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("rm");
    let listener = ep_create(rt, &uniq("rm-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("rm-owner"), None);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);
    let conn = connect_ok(rt, owner, &addr);
    let drv = Driver::start(rt, 1);

    // out NULL → INVALID_ARGUMENT。
    let mut err = sentinel();
    // SAFETY: 指针有效（out NULL 属被测输入）。
    let rc = unsafe { iocomm_conn_recv(rt, conn, std::ptr::null_mut(), 0, &mut err) };
    assert_code(rc, &err, ErrorCode::InvalidArgument);
    let mut err = sentinel();
    // SAFETY: 同上。
    let rc = unsafe { iocomm_endpoint_recv(rt, listener, std::ptr::null_mut(), 0, &mut err) };
    assert_code(rc, &err, ErrorCode::InvalidArgument);

    // stale → STALE_HANDLE（emp: 用 conn 句柄当 ep 传亦 STALE_HANDLE）。
    let (rc, _, err) = conn_recv_call(rt, 0xDEAD_BEEF, 0);
    assert_code(rc, &err, ErrorCode::StaleHandle);
    let (rc, _, err) = endpoint_recv_call(rt, conn, 0);
    assert_code(rc, &err, ErrorCode::StaleHandle);

    // 空队列 timeout 0 → TIMEOUT。
    let (rc, _, err) = conn_recv_call(rt, conn, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    // conn_destroy 重复 → STALE_HANDLE；对 ep 句柄 → STALE_HANDLE。
    let (rc, err) = conn_destroy_call(rt, conn);
    assert_code(rc, &err, ErrorCode::Ok);
    let (rc, err) = conn_destroy_call(rt, conn);
    assert_code(rc, &err, ErrorCode::StaleHandle);
    let (rc, err) = conn_destroy_call(rt, owner);
    assert_code(rc, &err, ErrorCode::StaleHandle);

    // endpoint_destroy 对 conn 句柄亦 STALE_HANDLE（清槽路径不误伤）。
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_endpoint_destroy(rt, conn, &mut err) };
    assert_code(rc, &err, ErrorCode::StaleHandle);
    drop(drv);
}

#[test]
fn conn_recv_drains_then_disconnected_after_peer_runtime_destroyed() {
    let _g = lock();
    let (r1, _g1) = rt_create(1, 0);
    let (r2, g2) = rt_create(2, 0);
    let addr = uniq("dd");
    let listener2 = ep_create(r2, &uniq("dd-listener"), Some(("inproc", &addr)));
    let owner1 = ep_create(r1, &uniq("dd-owner"), None);

    // R2 启用端点拉取（有消费者 → 入站成员被交付并存活）；R2 用 endpoint_send 经入站成员回发一条。
    let (rc, _, err) = endpoint_recv_call(r2, listener2, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    let d1 = Driver::start(r1, 1);
    let d2 = Driver::start(r2, 1);
    let conn = connect_ok(r1, owner1, &addr);

    // 等入站成员交付（R2 的 listener2 成为成员后 endpoint_send 才不是 NO_RECEIVER）。
    let mut delivered = 0u32;
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    while delivered == 0 {
        let (rc, n, err) = endpoint_send_call(r2, listener2, &opts(0, 0), bytes_slice(b"last"), 0);
        if rc == 0 {
            delivered = n;
            assert!(delivered >= 1);
        } else {
            assert_eq!(
                rc,
                ErrorCode::NoReceiver as i32,
                "未就绪时应为 NO_RECEIVER: {err:?}"
            );
        }
        if delivered == 0 {
            assert!(Instant::now() < deadline, "驱动超时：入站成员未交付");
            thread::yield_now();
        }
    }
    let _ = delivered;

    // 销毁 R2（连带其入站成员 → R1 侧通道发送端关闭）。
    drop(d2);
    drop(g2);

    // R1 先排空残留，再 DISCONNECTED；且粘滞（重复调用同为 DISCONNECTED）。
    let (rc, m, err) = conn_recv_call(r1, conn, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(msg_bytes(&m), b"last");
    let (rc, _, err) = conn_recv_call(r1, conn, 0);
    assert_code(rc, &err, ErrorCode::Disconnected);
    let (rc, _, err) = conn_recv_call(r1, conn, 0);
    assert_code(rc, &err, ErrorCode::Disconnected);
    drop(d1);
}

// ───────────────────────── loop 线程 WOULD_DEADLOCK ─────────────────────────

#[test]
fn loop_thread_would_deadlock() {
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("dl");
    let listener = ep_create(rt, &uniq("dl-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("dl-owner"), None);
    // 启用拉取（此时本线程尚未 run_once，不算 loop 线程）。
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);
    // connect 须先于首次 run_once。
    let conn = connect_ok(rt, owner, &addr);

    // 本线程运行一次 run_once(0) → 成为 loop 线程。
    // SAFETY: 指针有效。
    unsafe {
        let rc = iocomm_runtime_run_once(rt, 0, std::ptr::null_mut());
        let _ = rc;
    }

    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::WouldDeadlock);
    let (rc, _, err) = endpoint_send_call(rt, listener, &opts(0, 0), bytes_slice(b"x"), 0);
    assert_code(rc, &err, ErrorCode::WouldDeadlock);
    let (rc, _, err) = conn_recv_call(rt, conn, 0);
    assert_code(rc, &err, ErrorCode::WouldDeadlock);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::WouldDeadlock);
    // connect 在 loop 线程 → WOULD_DEADLOCK（门面已有）。
    let (rc, _, err) = connect_call(rt, owner, "inproc", &addr);
    assert_code(rc, &err, ErrorCode::WouldDeadlock);
}

// ───────────────────────── 跨线程阻塞 recv ─────────────────────────

#[test]
fn cross_thread_blocking_recv() {
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("cb");
    let listener = ep_create(rt, &uniq("cb-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("cb-owner"), None);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    let drv = Driver::start(rt, 1);
    let conn = connect_ok(rt, owner, &addr);

    // 预热：确保入站成员已交付（端点可收到一条）。
    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), bytes_slice(b"warm"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 5000);
    assert_code(rc, &err, ErrorCode::Ok);

    // 另一线程在收到信号后 endpoint_send；主线程阻塞在 conn_recv 上接收。
    let (tx, rx) = mpsc::channel::<()>();
    let sender = thread::spawn(move || {
        rx.recv().unwrap();
        let (rc, delivered, err) =
            endpoint_send_call(rt, listener, &opts(0x77, 0), bytes_slice(b"hi"), 0);
        assert_code(rc, &err, ErrorCode::Ok);
        assert_eq!(delivered, 1);
    });
    let (rc, m, err) = {
        tx.send(()).unwrap();
        conn_recv_call(rt, conn, 5000)
    };
    sender.join().unwrap();
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(msg_bytes(&m), b"hi");
    assert_eq!(m.correlation_id, 0x77);
    drop(drv);
}

// ───────────────────────── 到期终读：不得假超时丢消息 ─────────────────────────

#[test]
fn recv_deadline_final_read_does_not_report_false_timeout() {
    // 回归（慢速用例，TPERF-001 例外：需 loop-plane 持锁跨过 recv 截止时刻，真实时间 ~0.8 s）。
    // 场景：recv(timeout) 早期取锁成功但队列为空（「已取过锁」），随后消息入队、loop-plane 被
    // run_once 持续持有直到 deadline 之后——到期必须做一次阻塞终读，不能因「已取过锁」跳过而报
    // TIMEOUT（消息明明在队列里 → 假超时丢消息）。
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("fr");
    let listener = ep_create(rt, &uniq("fr-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("fr-owner"), None);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    // 先完成建连与入站成员交付。
    let drv = Driver::start(rt, 1);
    let conn = connect_ok(rt, owner, &addr);
    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), bytes_slice(b"warm"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    drop(drv);

    // R 线程：conn_recv(300)。此时队列为空且无锁竞争 → 首次尝试即成功取锁并得空（置「已取过锁」）。
    let started = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let (s0, d0) = (Arc::clone(&started), Arc::clone(&done));
    let recv_thread = thread::spawn(move || {
        s0.store(true, Ordering::SeqCst);
        // DET-002 显式例外（观测真实等待窗口）：以真实 ms 截止驱动被测等待。
        let (rc, m, err) = conn_recv_call(rt, conn, 300);
        let bytes = msg_bytes(&m);
        let corr = m.correlation_id;
        d0.store(true, Ordering::SeqCst);
        (rc, bytes, corr, err)
    });
    while !started.load(Ordering::SeqCst) {
        thread::yield_now();
    }
    // 给 R 留出首次（空）取锁尝试的时间窗口（锁空闲，1 ms 轮询 → 远小于 20 ms）。
    thread::sleep(Duration::from_millis(20));

    // 入队回信（R 此刻在 1 ms 轮询间隙中休眠）。
    let (rc, delivered, err) =
        endpoint_send_call(rt, listener, &opts(0x42, 0), bytes_slice(b"late"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(delivered, 1);

    // 主线程成为 loop 线程并以 run_for(800) 连续持 loop-plane 锁（整段无间隙）跨过 R 的 300 ms 截止时刻。
    // SAFETY: rt 存活；run_for 仅驱动 loop。
    let rc = unsafe { iocomm_runtime_run_for(rt, 800, std::ptr::null_mut()) };
    assert_eq!(rc, 0);
    while !done.load(Ordering::SeqCst) {
        thread::yield_now();
    }
    let (rc, bytes, corr, err) = recv_thread.join().unwrap();
    assert_code(rc, &err, ErrorCode::Ok);
    assert_eq!(bytes, b"late");
    assert_eq!(corr, 0x42);
}

#[test]
fn recv_deadline_final_read_returns_error_code_when_lock_stays_busy() {
    // 同一修复的谓词「终读结果原样返回」一半：截止时终读拿到 `StaleHandle` 应立即返回该码
    // （而不是把它压成 `TIMEOUT`）。场景：R 以 timeout 50 等待一个空队列的 conn；main 在其
    // deadline 内销毁该 conn，并以 run_for(400) 持续持 loop-plane 锁跨过 R 的截止时刻；R 的终读
    // 阻塞至 run_for 结束后执行 → 应得 `STALE_HANDLE`。慢速用例（~0.4 s，TPERF-001 例外）。
    let _g = lock();
    let (rt, _rtg) = rt_create(1, 0);
    let addr = uniq("fe");
    let listener = ep_create(rt, &uniq("fe-listener"), Some(("inproc", &addr)));
    let owner = ep_create(rt, &uniq("fe-owner"), None);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 0);
    assert_code(rc, &err, ErrorCode::Timeout);

    let drv = Driver::start(rt, 1);
    let conn = connect_ok(rt, owner, &addr);
    let (rc, err) = conn_send_call(rt, conn, &opts(0, 0), bytes_slice(b"warm"), 0);
    assert_code(rc, &err, ErrorCode::Ok);
    let (rc, _, err) = endpoint_recv_call(rt, listener, 5000);
    assert_code(rc, &err, ErrorCode::Ok);
    drop(drv);

    let started = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let (s0, d0) = (Arc::clone(&started), Arc::clone(&done));
    let recv_thread = thread::spawn(move || {
        s0.store(true, Ordering::SeqCst);
        // DET-002 显式例外（观测真实等待窗口）。
        let (rc, _m, err) = conn_recv_call(rt, conn, 50);
        d0.store(true, Ordering::SeqCst);
        (rc, err)
    });
    while !started.load(Ordering::SeqCst) {
        thread::yield_now();
    }
    // R 首次空取锁后（1 ms 轮询窗口内）销毁 conn。
    thread::sleep(Duration::from_millis(10));
    let (rc, err) = conn_destroy_call(rt, conn);
    assert_code(rc, &err, ErrorCode::Ok);

    // SAFETY: rt 存活；run_for 仅驱动 loop。
    let rc = unsafe { iocomm_runtime_run_for(rt, 400, std::ptr::null_mut()) };
    assert_eq!(rc, 0);
    while !done.load(Ordering::SeqCst) {
        thread::yield_now();
    }
    let (rc, err) = recv_thread.join().unwrap();
    assert_eq!(
        rc,
        ErrorCode::StaleHandle as i32,
        "终读应返回 STALE_HANDLE（非 TIMEOUT）"
    );
    assert_eq!(err.code, ErrorCode::StaleHandle as i32);
}

// 防止 `CStr` 未使用告警（err.message 检查助手）。
#[allow(dead_code)]
fn err_msg(e: &AbiError) -> String {
    // SAFETY: message 以 NUL 结尾（库保证）。
    unsafe { CStr::from_ptr(e.message.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}
