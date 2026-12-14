//! 端到端集成测试：经真正的 `#[no_mangle] extern "C"` 入口驱动端点对象层 + 热重配置。
//!
//! 设计要点：
//! - **黑盒**：只经 C 入口观测（返回码、`endpoint_count`、句柄值），不读门面内部状态。
//! - **独立二进制 + 串行**：本文件是独立测试进程（与 `runtime_abi.rs` 不共享进程级标签池），
//!   内部用 [`LOCK`] 串行「建 Runtime」用例，[`Guard`] 在 Drop（含断言 panic 路径）销毁 Runtime。
//! - **端点名受进程级唯一锁约束**（`NameLock::global`，固定前缀）：本文件内靠 [`LOCK`] 串行 + `Guard`
//!   销毁 Runtime（连带释放名字锁）避免同名撞车。今后新增 capi 测试目标时须用**不可复现的名字**，
//!   否则会因进程级锁跨用例撞车而波动（`runtime_abi.rs` 不建端点，故现无冲突）。

use std::ffi::{c_char, CStr};
use std::mem::size_of;
use std::sync::{Mutex, MutexGuard};

use iocomm::abi::{AbiError, AbiHeader, EndpointConfigC, RuntimeConfigC, TuneConfigC};
use iocomm_core::error::ErrorCode;

// 外部符号由 capi crate 的 `#[no_mangle]` 提供；此处按 C 签名声明。
extern "C" {
    // —— 复用运行时控制面（建 / 销毁 / 启动 / 停止 Runtime）——
    fn iocomm_runtime_create(
        cfg: *const RuntimeConfigC,
        out_rt: *mut u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_runtime_destroy(rt: u64);
    fn iocomm_runtime_stop(rt: u64, timeout_ms: u64, err: *mut AbiError) -> i32;
    // —— 本批新增 ——
    fn iocomm_runtime_reconfigure(rt: u64, cfg: *const TuneConfigC, err: *mut AbiError) -> i32;
    fn iocomm_endpoint_create(
        rt: u64,
        cfg: *const EndpointConfigC,
        out_ep: *mut u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_endpoint_destroy(rt: u64, ep: u64, err: *mut AbiError) -> i32;
    fn iocomm_endpoint_count(rt: u64) -> u32;
    // —— 查询 API（lookup / get / name_state）——
    fn iocomm_endpoint_lookup(
        rt: u64,
        name: *const c_char,
        name_len: u64,
        out_ep: *mut u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_endpoint_get(rt: u64, index: u32, out_ep: *mut u64, err: *mut AbiError) -> i32;
    fn iocomm_endpoint_name_state(
        rt: u64,
        name: *const c_char,
        name_len: u64,
        err: *mut AbiError,
    ) -> i32;
    // —— 原始监听地址 ——
    fn iocomm_endpoint_local_addr(
        rt: u64,
        ep: u64,
        buf: *mut c_char,
        buf_len: u64,
        out_len: *mut u64,
        err: *mut AbiError,
    ) -> i32;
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

fn good_runtime_cfg() -> RuntimeConfigC {
    RuntimeConfigC {
        hdr: hdr::<RuntimeConfigC>(),
        driver_mode: 1, // Manual
        reserved8: [0; 7],
        node_id: 7,
        state_dir: std::ptr::null(),
        state_dir_len: 0,
        node_name: std::ptr::null(),
        node_name_len: 0,
        send_queue_max: 0,
        recv_queue_max: 0,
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

fn good_ep_cfg() -> EndpointConfigC {
    EndpointConfigC {
        hdr: hdr::<EndpointConfigC>(),
        name: std::ptr::null(),
        name_len: 0,
        listen_transport: std::ptr::null(),
        listen_transport_len: 0,
        listen_addr: std::ptr::null(),
        listen_addr_len: 0,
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

fn good_tune_cfg() -> TuneConfigC {
    TuneConfigC {
        hdr: hdr::<TuneConfigC>(),
        send_queue_max: 0,
        recv_queue_max: 0,
        max_message_size: 0,
        heartbeat_ms: 0,
        heartbeat_miss_limit: 0,
        iface_index: 0,
        overflow_policy: 0,
        reserved8: [0; 3],
        discovery_heartbeat_ms: 0,
        discovery_lease_ms: 0,
        tcp_nodelay: 0,
        reserved9: [0; 5],
        listen_backlog: 0,
        queue_budget_bytes: 0,
        queue_total_bytes: 0,
    }
}

fn with_name(c: &mut EndpointConfigC, s: &[u8]) {
    c.name = s.as_ptr() as *const c_char;
    c.name_len = s.len() as u64;
}

fn with_listen(c: &mut EndpointConfigC, transport: &[u8], addr: &[u8]) {
    c.listen_transport = transport.as_ptr() as *const c_char;
    c.listen_transport_len = transport.len() as u64;
    c.listen_addr = addr.as_ptr() as *const c_char;
    c.listen_addr_len = addr.len() as u64;
}

/// 建 Runtime 并返回 (句柄, 守卫)。**调用方须先持 [`lock`]**。
fn make_rt() -> (u64, Guard) {
    let cfg = good_runtime_cfg();
    let mut rt = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_runtime_create(&cfg, &mut rt, &mut err) };
    assert_eq!(rc, 0, "建 Runtime 应成功");
    assert_ne!(rt, 0);
    (rt, Guard { rt })
}

struct Guard {
    rt: u64,
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: 句柄有效；destroy 幂等。
        unsafe { iocomm_runtime_destroy(self.rt) };
    }
}

/// 建一个端点，返回 (ep, rc)。不持锁前提：调用方已持 [`lock`] 且有存活 Runtime。
fn create_ep(rt: u64, cfg: &EndpointConfigC) -> (u64, i32) {
    let mut ep = 0u64;
    let mut err = sentinel();
    let cfg_ptr = cfg as *const EndpointConfigC;
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_endpoint_create(rt, cfg_ptr, &mut ep, &mut err) };
    (ep, rc)
}

// ───────────────────────── endpoint_create 成功路径 ─────────────────────────

#[test]
fn create_outbound_ok_and_count() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"ep-a");
    let (ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, 0);
    assert_ne!(ep, 0, "成功应写出非 0 句柄");
    assert_eq!(unsafe { iocomm_endpoint_count(rt) }, 1);
}

#[test]
fn create_inproc_listener_then_duplicate_already_exists() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    // 端点名与 listen_addr 是两套命名空间：两端点**名字不同**、**listen_addr 相同**，
    // 以确保本用例验的是 inproc `listen_addr` 名字表（而非端点名跨进程锁）。
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"ep-listen");
    with_listen(&mut cfg, b"inproc", b"ep-inproc-x");
    let (_ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, 0, "inproc 监听端点应建成功");
    // 换端点名、同 listen_addr → inproc 名字表判重 → AlreadyExists。
    let mut cfg2 = good_ep_cfg();
    with_name(&mut cfg2, b"ep-listen-2");
    with_listen(&mut cfg2, b"inproc", b"ep-inproc-x");
    let (_ep2, rc2) = create_ep(rt, &cfg2);
    assert_eq!(rc2, ErrorCode::AlreadyExists as i32);
}

#[test]
fn create_duplicate_endpoint_name_is_already_exists() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    // 纯出站、同名两次 → 端点名跨进程锁判重（同进程）→ AlreadyExists，且不注册。
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"ep-dup-name");
    let (ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, 0);
    assert_ne!(ep, 0);
    assert_eq!(unsafe { iocomm_endpoint_count(rt) }, 1);
    let (_ep2, rc2) = create_ep(rt, &cfg);
    assert_eq!(
        rc2,
        ErrorCode::AlreadyExists as i32,
        "同名第二次 → ALREADY_EXISTS"
    );
    assert_eq!(
        unsafe { iocomm_endpoint_count(rt) },
        1,
        "失败的第二次不占名额"
    );
}

#[test]
fn create_ok_does_not_write_err() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"ep-ok");
    let mut ep = 0u64;
    let mut err = sentinel();
    let cfg_ptr = &cfg as *const EndpointConfigC;
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_endpoint_create(rt, cfg_ptr, &mut ep, &mut err) };
    assert_eq!(rc, 0);
    assert_eq!(err.size, 0xDEAD, "成功路径不应写 err.size");
}

#[test]
fn create_stopped_is_closed() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut err = sentinel();
    // SAFETY: 指针有效。
    unsafe { assert_eq!(iocomm_runtime_stop(rt, 0, &mut err), 0) };
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"ep-stopped");
    let (_ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, ErrorCode::Closed as i32);
}

// ───────────────────────── endpoint_create 错误路径 ─────────────────────────

#[test]
fn create_null_inputs() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let cfg = good_ep_cfg();
    let mut ep = 0u64;
    let mut err = sentinel();
    // out_ep NULL。
    // SAFETY: 被测输入是 NULL 出参。
    unsafe {
        assert_eq!(
            iocomm_endpoint_create(rt, &cfg as *const _, std::ptr::null_mut(), &mut err),
            ErrorCode::InvalidArgument as i32
        );
    }
    // cfg NULL。
    // SAFETY: 被测输入是 NULL 入参。
    unsafe {
        assert_eq!(
            iocomm_endpoint_create(rt, std::ptr::null(), &mut ep, &mut err),
            ErrorCode::InvalidArgument as i32
        );
    }
}

#[test]
fn create_bad_abi_headers() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut err = sentinel();
    // size 过小。
    let mut cfg = good_ep_cfg();
    cfg.hdr.size = 8;
    let (_e, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, ErrorCode::InvalidArgument as i32);
    // 主版本不符。
    let mut cfg = good_ep_cfg();
    cfg.hdr.abi_major = 2;
    let (_e, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, ErrorCode::NotSupported as i32);
    // 必需能力位不满足。
    let mut cfg = good_ep_cfg();
    cfg.hdr.features_required = 1;
    let (_e, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, ErrorCode::NotSupported as i32);
    let _ = &mut err;
}

#[test]
fn create_enum_and_reserved_fields() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    for set in [
        (|c: &mut EndpointConfigC| c.flags = 1) as fn(&mut EndpointConfigC),
        |c| c.publish_local = 2,
        |c| c.tcp_nodelay = 3,
        |c| c.overflow_policy = 5,
    ] {
        let mut cfg = good_ep_cfg();
        with_name(&mut cfg, b"ep-enum");
        set(&mut cfg);
        let (_e, rc) = create_ep(rt, &cfg);
        assert_eq!(rc, ErrorCode::InvalidArgument as i32);
    }
}

#[test]
fn create_invalid_name() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    // 空名。
    let cfg = good_ep_cfg(); // name_len 0
    let (_e, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, ErrorCode::InvalidArgument as i32);
    // 含空段 //。
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"a//b");
    let (_e, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, ErrorCode::InvalidArgument as i32);
    // 256 B。
    let mut cfg = good_ep_cfg();
    let long = vec![b'a'; 256];
    with_name(&mut cfg, &long);
    let (_e, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, ErrorCode::InvalidArgument as i32);
}

#[test]
fn create_name_length_boundaries() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    // 1 B（最小合法名）→ OK。
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"a");
    assert_eq!(create_ep(rt, &cfg).1, 0);
    // 255 B（最大合法名）→ OK。
    let max = vec![b'a'; 255];
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, &max);
    assert_eq!(create_ep(rt, &cfg).1, 0);
    // 256 B 已在 create_invalid_name 覆盖（非法上界）。
}

#[test]
fn create_bad_listen_grid_and_unknown_transport() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    // 只给 transport 不给 addr。
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"ep-grid");
    cfg.listen_transport = b"tcp".as_ptr() as *const c_char;
    cfg.listen_transport_len = 3;
    let (_e, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, ErrorCode::InvalidArgument as i32);
    // 未知 transport。
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"ep-udp");
    with_listen(&mut cfg, b"udp", b"0.0.0.0:0");
    let (_e, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, ErrorCode::NotSupported as i32);
}

#[test]
fn create_stale_runtime_is_stale_handle() {
    let _g = lock();
    let cfg = good_runtime_cfg();
    let mut rt = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    unsafe {
        assert_eq!(iocomm_runtime_create(&cfg, &mut rt, &mut err), 0);
        iocomm_runtime_destroy(rt);
    }
    let mut epc = good_ep_cfg();
    with_name(&mut epc, b"ep-stale");
    let (_e, rc) = create_ep(rt, &epc);
    assert_eq!(rc, ErrorCode::StaleHandle as i32);
}

// ───────────────────────── destroy / count ─────────────────────────

#[test]
fn destroy_then_non_idempotent() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"ep-d");
    let (ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, 0);
    assert_eq!(unsafe { iocomm_endpoint_count(rt) }, 1);
    let mut err = sentinel();
    // SAFETY: 句柄有效。
    assert_eq!(unsafe { iocomm_endpoint_destroy(rt, ep, &mut err) }, 0);
    assert_eq!(unsafe { iocomm_endpoint_count(rt) }, 0);
    // 重复销毁 → StaleHandle（非幂等）。
    assert_eq!(
        unsafe { iocomm_endpoint_destroy(rt, ep, &mut err) },
        ErrorCode::StaleHandle as i32
    );
}

#[test]
fn destroy_cross_runtime_is_stale() {
    let _g = lock();
    let (rt_a, _ga) = make_rt();
    let (rt_b, _gb) = make_rt();
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"ep-x");
    let (ep, rc) = create_ep(rt_a, &cfg);
    assert_eq!(rc, 0);
    let mut err = sentinel();
    // A 的 ep 句柄传给 B → StaleHandle（句柄含 A 标签）。
    // SAFETY: 句柄有效。
    assert_eq!(
        unsafe { iocomm_endpoint_destroy(rt_b, ep, &mut err) },
        ErrorCode::StaleHandle as i32
    );
    // 在 A 上仍可正常销毁。
    assert_eq!(unsafe { iocomm_endpoint_destroy(rt_a, ep, &mut err) }, 0);
}

#[test]
fn count_two_then_one_and_invalid_rt_zero() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut c1 = good_ep_cfg();
    with_name(&mut c1, b"ep-1");
    let (e1, r1) = create_ep(rt, &c1);
    assert_eq!(r1, 0);
    let mut c2 = good_ep_cfg();
    with_name(&mut c2, b"ep-2");
    let (_e2, r2) = create_ep(rt, &c2);
    assert_eq!(r2, 0);
    assert_eq!(unsafe { iocomm_endpoint_count(rt) }, 2);
    let mut err = sentinel();
    // SAFETY: 句柄有效。
    unsafe { assert_eq!(iocomm_endpoint_destroy(rt, e1, &mut err), 0) };
    assert_eq!(unsafe { iocomm_endpoint_count(rt) }, 1);
    // 无效 rt → 0（无 err 通道）。
    assert_eq!(unsafe { iocomm_endpoint_count(0) }, 0);
    assert_eq!(unsafe { iocomm_endpoint_count(u64::MAX) }, 0);
}

// ───────────────────────── reconfigure ─────────────────────────

#[test]
fn reconfigure_happy_and_repeatable() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut err = sentinel();
    let mut cfg = good_tune_cfg();
    cfg.send_queue_max = 2048;
    // SAFETY: 指针有效。
    unsafe {
        assert_eq!(iocomm_runtime_reconfigure(rt, &cfg, &mut err), 0);
        // 重复一次合法配置仍 OK。
        assert_eq!(iocomm_runtime_reconfigure(rt, &cfg, &mut err), 0);
    }
}

#[test]
fn reconfigure_range_and_enum_errors() {
    type Setter = fn(&mut TuneConfigC);
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut err = sentinel();
    let cases: [(Setter, i32); 5] = [
        (
            |c| c.max_message_size = 55,
            ErrorCode::InvalidArgument as i32,
        ),
        (
            |c| c.queue_budget_bytes = 1023,
            ErrorCode::InvalidArgument as i32,
        ),
        (
            |c| c.queue_total_bytes = 1023,
            ErrorCode::InvalidArgument as i32,
        ),
        (|c| c.overflow_policy = 5, ErrorCode::InvalidArgument as i32),
        (|c| c.tcp_nodelay = 3, ErrorCode::InvalidArgument as i32),
    ];
    for (set, want) in cases {
        let mut cfg = good_tune_cfg();
        set(&mut cfg);
        // SAFETY: 指针有效。
        assert_eq!(
            unsafe { iocomm_runtime_reconfigure(rt, &cfg, &mut err) },
            want
        );
    }
}

#[test]
fn reconfigure_max_message_size_boundaries() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut err = sentinel();
    // 56 B（最小合法）与 1 GiB（最大合法）→ OK。
    for v in [56u32, 1u32 << 30] {
        let mut cfg = good_tune_cfg();
        cfg.max_message_size = v;
        // SAFETY: 指针有效。
        assert_eq!(
            unsafe { iocomm_runtime_reconfigure(rt, &cfg, &mut err) },
            0,
            "max_message_size={v} 应合法"
        );
    }
    // 上界 +1 非法（55 已在 reconfigure_range_and_enum_errors 覆盖）。
    let mut cfg = good_tune_cfg();
    cfg.max_message_size = (1u32 << 30) + 1;
    // SAFETY: 指针有效。
    assert_eq!(
        unsafe { iocomm_runtime_reconfigure(rt, &cfg, &mut err) },
        ErrorCode::InvalidArgument as i32
    );
}

#[test]
fn reconfigure_null_cfg_and_stale_and_stopped() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut err = sentinel();
    // cfg NULL。
    // SAFETY: 被测输入是 NULL。
    unsafe {
        assert_eq!(
            iocomm_runtime_reconfigure(rt, std::ptr::null(), &mut err),
            ErrorCode::InvalidArgument as i32
        );
    }
    // Stopped → Closed。
    // SAFETY: 指针有效。
    unsafe {
        assert_eq!(iocomm_runtime_stop(rt, 0, &mut err), 0);
    }
    let cfg = good_tune_cfg();
    let mut cfg2 = cfg;
    cfg2.max_message_size = 2 << 20;
    // SAFETY: 指针有效。
    unsafe {
        assert_eq!(
            iocomm_runtime_reconfigure(rt, &cfg2, &mut err),
            ErrorCode::Closed as i32
        );
    }
    // stale runtime → StaleHandle。
    let mut rt2 = 0u64;
    let rcfg = good_runtime_cfg();
    // SAFETY: 指针有效。
    unsafe {
        assert_eq!(iocomm_runtime_create(&rcfg, &mut rt2, &mut err), 0);
        iocomm_runtime_destroy(rt2);
        assert_eq!(
            iocomm_runtime_reconfigure(rt2, &good_tune_cfg(), &mut err),
            ErrorCode::StaleHandle as i32
        );
    }
}

#[test]
fn reconfigure_ignores_unsupported_fields() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut err = sentinel();
    let mut cfg = good_tune_cfg();
    // 门面不收的字段设非零合法值 → 仍 OK（校验后忽略）。
    cfg.heartbeat_ms = 5000;
    cfg.heartbeat_miss_limit = 5;
    cfg.iface_index = 2;
    cfg.discovery_heartbeat_ms = 1000;
    cfg.discovery_lease_ms = 3000;
    cfg.listen_backlog = 256;
    // SAFETY: 指针有效。
    assert_eq!(unsafe { iocomm_runtime_reconfigure(rt, &cfg, &mut err) }, 0);
    let _ = &mut err;
}

// ───────────────────────── 查询 API：lookup / get / name_state ─────────────────────────

/// 用 (ptr,len) 调用 lookup，返回 (rc, out_ep)。
fn call_lookup(rt: u64, name: &[u8]) -> (i32, u64) {
    let mut ep = 0u64;
    let mut err = sentinel();
    // SAFETY: name 切片有效；指针有效。
    let rc = unsafe {
        iocomm_endpoint_lookup(
            rt,
            name.as_ptr() as *const c_char,
            name.len() as u64,
            &mut ep,
            &mut err,
        )
    };
    (rc, ep)
}

#[test]
fn lookup_hit_miss_invalid_null_and_stale() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"lk-ep");
    let (ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, 0);
    // 命中 → 同一句柄。
    let (rc, got) = call_lookup(rt, b"lk-ep");
    assert_eq!(rc, 0);
    assert_eq!(got, ep, "lookup 命中应回同一句柄");
    // 未命中 → NOT_FOUND。
    assert_eq!(call_lookup(rt, b"lk-miss").0, ErrorCode::NotFound as i32);
    // 非法名（空 / 空段）→ INVALID_ARGUMENT（非 NOT_FOUND）。
    assert_eq!(call_lookup(rt, b"").0, ErrorCode::InvalidArgument as i32);
    assert_eq!(
        call_lookup(rt, b"a//b").0,
        ErrorCode::InvalidArgument as i32
    );
    // NULL out_ep → INVALID_ARGUMENT。
    let mut err = sentinel();
    // SAFETY: out_ep 传 NULL（被测输入）。
    unsafe {
        assert_eq!(
            iocomm_endpoint_lookup(
                rt,
                b"lk-ep".as_ptr() as *const c_char,
                5,
                std::ptr::null_mut(),
                &mut err,
            ),
            ErrorCode::InvalidArgument as i32
        );
    }
    // stale rt → STALE_HANDLE。
    let stale = {
        let mut r = 0u64;
        let mut e = sentinel();
        // SAFETY: 指针有效。
        unsafe {
            assert_eq!(
                iocomm_runtime_create(&good_runtime_cfg(), &mut r, &mut e),
                0
            );
            iocomm_runtime_destroy(r);
        }
        r
    };
    assert_eq!(
        call_lookup(stale, b"lk-ep").0,
        ErrorCode::StaleHandle as i32
    );
}

#[test]
fn get_zero_based_enumeration_bounds_null_and_stale() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut c1 = good_ep_cfg();
    with_name(&mut c1, b"get-a");
    let (e1, r1) = create_ep(rt, &c1);
    assert_eq!(r1, 0);
    let mut c2 = good_ep_cfg();
    with_name(&mut c2, b"get-b");
    let (e2, r2) = create_ep(rt, &c2);
    assert_eq!(r2, 0);
    // 0 基：get(0)=e1、get(1)=e2。
    let mut out = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    unsafe {
        assert_eq!(iocomm_endpoint_get(rt, 0, &mut out, &mut err), 0);
        assert_eq!(out, e1);
        assert_eq!(iocomm_endpoint_get(rt, 1, &mut out, &mut err), 0);
        assert_eq!(out, e2);
    }
    // 越界 → NOT_FOUND。
    assert_eq!(
        unsafe { iocomm_endpoint_get(rt, 2, &mut out, &mut err) },
        ErrorCode::NotFound as i32
    );
    // NULL out_ep → INVALID_ARGUMENT。
    // SAFETY: out 传 NULL。
    unsafe {
        assert_eq!(
            iocomm_endpoint_get(rt, 0, std::ptr::null_mut(), &mut err),
            ErrorCode::InvalidArgument as i32
        );
    }
    // stale rt → STALE_HANDLE。
    let stale = {
        let mut r = 0u64;
        let mut e = sentinel();
        // SAFETY: 指针有效。
        unsafe {
            assert_eq!(
                iocomm_runtime_create(&good_runtime_cfg(), &mut r, &mut e),
                0
            );
            iocomm_runtime_destroy(r);
        }
        r
    };
    assert_eq!(
        unsafe { iocomm_endpoint_get(stale, 0, &mut out, &mut err) },
        ErrorCode::StaleHandle as i32
    );
}

fn call_name_state(rt: u64, name: &[u8], err: *mut AbiError) -> i32 {
    // SAFETY: name 切片有效。
    unsafe {
        iocomm_endpoint_name_state(rt, name.as_ptr() as *const c_char, name.len() as u64, err)
    }
}

#[test]
fn name_state_self_free_invalid_and_n89_ok_marker() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"ns-self");
    assert_eq!(create_ep(rt, &cfg).1, 0);
    // HELD_BY_SELF(1)：本 Runtime 持名。预置哨兵 err → 成功路径应被改写为 code=OK(0)（N-89）。
    let mut err = sentinel();
    assert_eq!(
        call_name_state(rt, b"ns-self", &mut err),
        1,
        "本进程持名 → 1"
    );
    assert_eq!(err.code, 0, "N-89：成功也写 err.code=ICOMM_OK（哨兵被改）");
    assert_ne!(err.size, 0xDEAD, "N-89：成功也写 err.size");
    // FREE(0)：未注册名。同样应写 err.code=OK，调用方可据此区分 FREE 与错误。
    let mut err = sentinel();
    assert_eq!(
        call_name_state(rt, b"ns-free-unused", &mut err),
        0,
        "空闲 → 0"
    );
    assert_eq!(err.code, 0, "N-89：FREE(0) 成功也写 code=OK");
    // 非法名 → 返 0 且 err.code=INVALID_ARGUMENT（调用方先查 err 区分）。
    let mut err = sentinel();
    assert_eq!(call_name_state(rt, b"", &mut err), 0, "错误时返回 0");
    assert_eq!(
        err.code,
        ErrorCode::InvalidArgument as i32,
        "非法名 → err 报告 INVALID_ARGUMENT"
    );
    // err == NULL 允许：成功时只返状态值、不写任何东西。
    // SAFETY: err 为 NULL（被测输入）。
    assert_eq!(call_name_state(rt, b"ns-self", std::ptr::null_mut()), 1);
}

#[test]
fn name_state_stale_runtime_is_stale_handle() {
    let _g = lock();
    let stale = {
        let mut r = 0u64;
        let mut e = sentinel();
        // SAFETY: 指针有效。
        unsafe {
            assert_eq!(
                iocomm_runtime_create(&good_runtime_cfg(), &mut r, &mut e),
                0
            );
            iocomm_runtime_destroy(r);
        }
        r
    };
    let mut err = sentinel();
    assert_eq!(call_name_state(stale, b"ns-x", &mut err), 0, "错误时返回 0");
    assert_eq!(err.code, ErrorCode::StaleHandle as i32);
}

// ───────────────────────── 查询 API：local_addr ─────────────────────────

#[test]
fn local_addr_inproc_and_buffer_contract() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let addr = b"la-ip-listener";
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"la-ip-ep");
    with_listen(&mut cfg, b"inproc", addr);
    let (ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, 0);

    // 1) 仅查长度：buf==NULL 且 buf_len==0 → OK，out_len = 名字字节长（不含 NUL）。
    let mut out_len = 0u64;
    let mut err = sentinel();
    // SAFETY: buf NULL 且 len 0（合法探测）。
    let rc = unsafe {
        iocomm_endpoint_local_addr(rt, ep, std::ptr::null_mut(), 0, &mut out_len, &mut err)
    };
    assert_eq!(rc, 0, "仅查长度应 OK");
    assert_eq!(out_len, addr.len() as u64);

    // 2) buf 太小 → RESOURCE_EXHAUSTED，out_len 仍写所需长度。
    let mut small = [0i8; 1];
    let mut out_len = 0u64;
    // SAFETY: buf 至少 buf_len 可写。
    let rc = unsafe {
        iocomm_endpoint_local_addr(
            rt,
            ep,
            small.as_mut_ptr() as *mut c_char,
            1,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(rc, ErrorCode::ResourceExhausted as i32);
    assert_eq!(
        out_len,
        addr.len() as u64,
        "RESOURCE_EXHAUSTED 仍写所需长度"
    );

    // 2b) 精确边界：need = len+1 = 15。buf_len=14（== len，少 NUL）→ RESOURCE_EXHAUSTED；
    //     buf_len=15（== need）→ OK。守护 need=len+1 的差一分支。
    let mut exact = [0i8; 15];
    let mut out_len = 0u64;
    // SAFETY: exact 至少 14 可写。
    let rc = unsafe {
        iocomm_endpoint_local_addr(
            rt,
            ep,
            exact.as_mut_ptr() as *mut c_char,
            addr.len() as u64,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(
        rc,
        ErrorCode::ResourceExhausted as i32,
        "buf_len==len 少 NUL → RE"
    );
    assert_eq!(out_len, addr.len() as u64);
    let rc = unsafe {
        iocomm_endpoint_local_addr(
            rt,
            ep,
            exact.as_mut_ptr() as *mut c_char,
            addr.len() as u64 + 1,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(rc, 0, "buf_len==need（含 NUL）→ OK");

    // 3) 缓冲充足 → OK，写入 NUL 结尾串，out_len = 不含 NUL 的长度。
    let mut buf = [0i8; 64];
    let mut out_len = 0u64;
    // SAFETY: buf 充足。
    let rc = unsafe {
        iocomm_endpoint_local_addr(
            rt,
            ep,
            buf.as_mut_ptr() as *mut c_char,
            64,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(out_len, addr.len() as u64);
    let got = unsafe { CStr::from_ptr(buf.as_ptr() as *const c_char) }
        .to_str()
        .unwrap();
    assert_eq!(got, "la-ip-listener", "inproc 返回进程内名字");
}

#[test]
fn local_addr_ok_does_not_write_err() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"la-ok-ep");
    with_listen(&mut cfg, b"inproc", b"la-ok-addr");
    let (ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, 0);
    let mut buf = [0i8; 64];
    let mut out_len = 0u64;
    let mut err = sentinel();
    // SAFETY: buf 充足。
    let rc = unsafe {
        iocomm_endpoint_local_addr(
            rt,
            ep,
            buf.as_mut_ptr() as *mut c_char,
            64,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(rc, 0);
    // §3.1：成功路径不写 err（哨兵保持）。
    assert_eq!(err.size, 0xDEAD, "成功路径不应写 err.size");
    assert_eq!(err.code, 0x7FFF, "成功路径不应改写 err.code");
}

#[test]
fn local_addr_outbound_is_invalid_state() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"la-out-only");
    let (ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, 0);
    let mut buf = [0i8; 64];
    let mut out_len = 0u64;
    let mut err = sentinel();
    // SAFETY: buf 充足。
    let rc = unsafe {
        iocomm_endpoint_local_addr(
            rt,
            ep,
            buf.as_mut_ptr() as *mut c_char,
            64,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(rc, ErrorCode::InvalidState as i32, "纯出站 → INVALID_STATE");
    assert_eq!(err.code, ErrorCode::InvalidState as i32);
}

#[test]
fn local_addr_tcp_returns_raw_config() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"la-tcp-ep");
    with_listen(&mut cfg, b"tcp", b"0.0.0.0:0");
    let (ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, 0);
    let mut buf = [0i8; 64];
    let mut out_len = 0u64;
    let mut err = sentinel();
    // SAFETY: buf 充足。
    let rc = unsafe {
        iocomm_endpoint_local_addr(
            rt,
            ep,
            buf.as_mut_ptr() as *mut c_char,
            64,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(rc, 0);
    let got = unsafe { CStr::from_ptr(buf.as_ptr() as *const c_char) }
        .to_str()
        .unwrap();
    // PARTIAL（bind 未落地）：原始配置值，端口 0 不做实际替换。
    assert_eq!(got, "0.0.0.0:0", "tcp 返回配置的原始监听值（M1 PARTIAL）");
}

#[test]
fn local_addr_null_outlen_stale_and_cross_runtime() {
    let _g = lock();
    let (rt, _rtg) = make_rt();
    let mut cfg = good_ep_cfg();
    with_name(&mut cfg, b"la-null-ep");
    with_listen(&mut cfg, b"inproc", b"la-null-addr");
    let (ep, rc) = create_ep(rt, &cfg);
    assert_eq!(rc, 0);
    let mut buf = [0i8; 64];
    let mut err = sentinel();
    // out_len == NULL → INVALID_ARGUMENT。
    // SAFETY: out_len 传 NULL（被测输入）。
    let rc = unsafe {
        iocomm_endpoint_local_addr(
            rt,
            ep,
            buf.as_mut_ptr() as *mut c_char,
            64,
            std::ptr::null_mut(),
            &mut err,
        )
    };
    assert_eq!(rc, ErrorCode::InvalidArgument as i32);

    // buf NULL 但 buf_len != 0 → INVALID_ARGUMENT（非法指针，非「仅查长度」；与 node_name 同口径）。
    let mut out_len = 0u64;
    // SAFETY: buf NULL、len 非 0（被测输入）。
    let rc = unsafe {
        iocomm_endpoint_local_addr(rt, ep, std::ptr::null_mut(), 8, &mut out_len, &mut err)
    };
    assert_eq!(rc, ErrorCode::InvalidArgument as i32);

    // 跨 Runtime：A 的端点句柄在 B 上 → STALE_HANDLE（AC-129①）。
    let (rt_b, _rtgb) = make_rt();
    let rc = unsafe {
        iocomm_endpoint_local_addr(
            rt_b,
            ep,
            buf.as_mut_ptr() as *mut c_char,
            64,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(rc, ErrorCode::StaleHandle as i32);

    // stale rt → STALE_HANDLE。
    let stale = {
        let mut r = 0u64;
        let mut e = sentinel();
        // SAFETY: 指针有效。
        unsafe {
            assert_eq!(
                iocomm_runtime_create(&good_runtime_cfg(), &mut r, &mut e),
                0
            );
            iocomm_runtime_destroy(r);
        }
        r
    };
    let rc = unsafe {
        iocomm_endpoint_local_addr(
            stale,
            ep,
            buf.as_mut_ptr() as *mut c_char,
            64,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(rc, ErrorCode::StaleHandle as i32);
}
