//! 端到端集成测试：经真正的 `#[no_mangle] extern "C"` 入口驱动 Runtime 控制面。
//!
//! 设计要点：
//! - **全局串行**：所有跨用例共用一个进程级 255 标签池，故每个用例持 [`create`] 的串行锁 +
//!   [`Guard`]（Drop 时 `iocomm_runtime_destroy`，含断言 panic 路径），互不耗尽、互不串号。
//! - 经 capi 入口而非门面调用——覆盖 opaque 句柄、`err` 填充、线程规则的真实接线。

use std::ffi::{c_char, CStr};
use std::mem::size_of;
use std::sync::{Mutex, MutexGuard};

// 集成测试是独立 crate，库名是 `iocomm`（crate-type 含 rlib）。
use iocomm::abi::{AbiError, AbiHeader, RuntimeConfigC};
use iocomm_core::error::ErrorCode;

// 外部符号由 cdylib/capi crate 的 `#[no_mangle]` 提供；此处按 C 签名声明。
extern "C" {
    fn iocomm_runtime_create(
        cfg: *const RuntimeConfigC,
        out_rt: *mut u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_runtime_destroy(rt: u64);
    fn iocomm_runtime_start(rt: u64, err: *mut AbiError) -> i32;
    fn iocomm_runtime_stop(rt: u64, timeout_ms: u64, err: *mut AbiError) -> i32;
    fn iocomm_runtime_drain(rt: u64, timeout_ms: u64, err: *mut AbiError) -> i32;
    fn iocomm_runtime_run_once(rt: u64, timeout_ms: u64, err: *mut AbiError) -> i32;
    fn iocomm_runtime_run_for(rt: u64, duration_ms: u64, err: *mut AbiError) -> i32;
    fn iocomm_runtime_wakeup(rt: u64) -> i32;
    fn iocomm_runtime_node_id(rt: u64, out_node_id: *mut u64, err: *mut AbiError) -> i32;
    fn iocomm_runtime_node_name(
        rt: u64,
        buf: *mut c_char,
        buf_len: u64,
        out_len: *mut u64,
        err: *mut AbiError,
    ) -> i32;
    fn iocomm_strerror(code: i32) -> *const c_char;
    fn iocomm_version_string() -> *const c_char;
    fn iocomm_abi_version() -> *const AbiHeader;
}

/// 串行锁：整个测试套件一次只跑一个「建 Runtime」用例。
static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// 零化错误哨兵（用于断言「成功路径不写 err」）。
fn sentinel() -> AbiError {
    AbiError {
        size: 0xDEAD,
        code: 0x7FFF,
        message: [0x5A as c_char; 256],
    }
}

fn good_cfg(node_id: u64, name: Option<&[u8]>) -> RuntimeConfigC {
    let (ptr, len) = match name {
        Some(n) => (n.as_ptr() as *const c_char, n.len() as u64),
        None => (std::ptr::null(), 0),
    };
    RuntimeConfigC {
        hdr: AbiHeader {
            size: size_of::<RuntimeConfigC>() as u32,
            abi_major: 1,
            abi_minor: 0,
            reserved0: 0,
            features: 0,
            features_required: 0,
        },
        driver_mode: 1, // Manual
        reserved8: [0; 7],
        node_id,
        state_dir: std::ptr::null(),
        state_dir_len: 0,
        node_name: ptr,
        node_name_len: len,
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

/// 建一个 Runtime 并返回 (句柄, 守卫)。**调用方须先持 [`lock`]**。
fn make(cfg: &RuntimeConfigC) -> (u64, Guard) {
    let mut rt: u64 = 0;
    let mut err = sentinel();
    let cfg_ptr = cfg as *const RuntimeConfigC;
    // SAFETY: cfg 有效、out/err 有效。
    let rc = unsafe { iocomm_runtime_create(cfg_ptr, &mut rt, &mut err) };
    assert_eq!(rc, 0, "create 应成功");
    // 成功路径：err 不被写（哨兵保持）。
    assert_eq!(err.size, 0xDEAD, "成功路径不应写 err.size");
    assert_ne!(rt, 0, "句柄不应为 0");
    (rt, Guard { rt })
}

/// RAII：Drop 时销毁（含断言 panic 路径），确保标签归还。
struct Guard {
    rt: u64,
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: 句柄有效；destroy 幂等。
        unsafe { iocomm_runtime_destroy(self.rt) };
    }
}

fn msg_of(err: &AbiError) -> String {
    // SAFETY: message 是 NUL 结尾的固定缓冲。
    unsafe { CStr::from_ptr(err.message.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

#[test]
fn create_and_err_not_written_on_success() {
    let _g = lock();
    // make() 内部已断言 err 哨兵不被动。
    let cfg = good_cfg(7, Some(b"alpha"));
    let (rt, _guard) = make(&cfg);
    let mut id = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_runtime_node_id(rt, &mut id, &mut err) };
    assert_eq!(rc, 0);
    assert_eq!(id, 7);
}

#[test]
fn create_null_out_rt_is_invalid_argument() {
    let _g = lock();
    let cfg = good_cfg(1, None);
    let mut err = sentinel();
    // SAFETY: out_rt = NULL 是被测输入。
    let rc = unsafe { iocomm_runtime_create(&cfg, std::ptr::null_mut(), &mut err) };
    assert_eq!(rc, ErrorCode::InvalidArgument as i32);
    // 非 OK：err 被填。
    assert_eq!(err.code, ErrorCode::InvalidArgument as i32);
    assert_eq!(err.size, size_of::<AbiError>() as u32);
}

#[test]
fn create_bad_abi_is_not_supported() {
    let _g = lock();
    let mut cfg = good_cfg(1, None);
    cfg.hdr.abi_major = 2;
    let mut rt = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_runtime_create(&cfg, &mut rt, &mut err) };
    assert_eq!(rc, ErrorCode::NotSupported as i32);
    assert_eq!(rt, 0, "失败不应写 out_rt");
}

#[test]
fn create_owned_is_not_supported() {
    let _g = lock();
    let mut cfg = good_cfg(1, None);
    cfg.driver_mode = 0; // Owned（本批未实现）
    let mut rt = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_runtime_create(&cfg, &mut rt, &mut err) };
    assert_eq!(rc, ErrorCode::NotSupported as i32);
    assert_eq!(msg_of(&err), "not supported");
}

#[test]
fn create_node_id_zero_is_invalid_argument() {
    let _g = lock();
    let cfg = good_cfg(0, None);
    let mut rt = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    let rc = unsafe { iocomm_runtime_create(&cfg, &mut rt, &mut err) };
    assert_eq!(rc, ErrorCode::InvalidArgument as i32);
}

#[test]
fn identity_node_name_resource_exhausted_then_ok() {
    let _g = lock();
    let cfg = good_cfg(99, Some(b"node-x"));
    let (rt, _guard) = make(&cfg);

    // 缓冲不足：给 1 字节，需要 6+1=7 → RESOURCE_EXHAUSTED，out_len=6。
    let mut buf = [0i8; 1];
    let mut out_len = 0u64;
    let mut err = sentinel();
    // SAFETY: buf 至少 buf_len 可写。
    let rc = unsafe {
        iocomm_runtime_node_name(
            rt,
            buf.as_mut_ptr() as *mut c_char,
            1,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(rc, ErrorCode::ResourceExhausted as i32);
    assert_eq!(out_len, 6);

    // 充足缓冲：拷贝 + NUL。
    let mut buf2 = [0i8; 16];
    let rc2 = unsafe {
        iocomm_runtime_node_name(
            rt,
            buf2.as_mut_ptr() as *mut c_char,
            16,
            &mut out_len,
            &mut err,
        )
    };
    assert_eq!(rc2, 0);
    assert_eq!(out_len, 6);
    let s = unsafe { CStr::from_ptr(buf2.as_ptr() as *const c_char) }
        .to_str()
        .unwrap();
    assert_eq!(s, "node-x");
}

#[test]
fn lifecycle_start_idempotent_and_closed() {
    let _g = lock();
    let cfg = good_cfg(1, None);
    let (rt, _guard) = make(&cfg);
    let mut err = sentinel();
    // SAFETY: 指针有效。
    unsafe {
        assert_eq!(iocomm_runtime_start(rt, &mut err), 0);
        // Running 上再 start：幂等 OK。
        assert_eq!(iocomm_runtime_start(rt, &mut err), 0);
        // stop → Stopped。
        assert_eq!(iocomm_runtime_stop(rt, 0, &mut err), 0);
        // Stopped 上 start → CLOSED。
        assert_eq!(iocomm_runtime_start(rt, &mut err), ErrorCode::Closed as i32);
        assert_eq!(err.code, ErrorCode::Closed as i32);
    }
}

#[test]
fn run_once_idle_is_timeout_run_for_zero_ok() {
    let _g = lock();
    let cfg = good_cfg(1, None);
    let (rt, _guard) = make(&cfg);
    let mut err = sentinel();
    // SAFETY: 指针有效。空 loop + timeout 0 → 纯空闲 → TIMEOUT。
    unsafe {
        let rc = iocomm_runtime_run_once(rt, 0, &mut err);
        assert_eq!(rc, ErrorCode::Timeout as i32);
        assert_eq!(err.code, ErrorCode::Timeout as i32);
        // run_for(0) → OK，从不 TIMEOUT。
        assert_eq!(iocomm_runtime_run_for(rt, 0, &mut err), 0);
    }
}

#[test]
fn stop_after_run_once_from_loop_thread_would_deadlock() {
    let _g = lock();
    let cfg = good_cfg(1, None);
    let (rt, _guard) = make(&cfg);
    let mut err = sentinel();
    // SAFETY: 指针有效。本测试线程即 loop 线程（run_once 记录之）。
    unsafe {
        let _ = iocomm_runtime_run_once(rt, 0, &mut err);
        // 同线程 stop(timeout>0) → WOULD_DEADLOCK。
        let rc = iocomm_runtime_stop(rt, 1, &mut err);
        assert_eq!(rc, ErrorCode::WouldDeadlock as i32);
        // drain(timeout>0) 同理。
        let rc2 = iocomm_runtime_drain(rt, 1, &mut err);
        assert_eq!(rc2, ErrorCode::WouldDeadlock as i32);
        // timeout==0 不触发。
        assert_eq!(iocomm_runtime_stop(rt, 0, &mut err), 0);
    }
}

#[test]
fn wakeup_ok() {
    let _g = lock();
    let cfg = good_cfg(1, None);
    let (rt, _guard) = make(&cfg);
    // SAFETY: 句柄有效。
    assert_eq!(unsafe { iocomm_runtime_wakeup(rt) }, 0);
}

#[test]
fn all_entries_stale_after_destroy() {
    let _g = lock();
    let cfg = good_cfg(1, Some(b"n"));
    let mut rt = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    unsafe {
        assert_eq!(iocomm_runtime_create(&cfg, &mut rt, &mut err), 0);
        iocomm_runtime_destroy(rt);
        // 销毁后每个入口 → STALE_HANDLE。
        assert_eq!(
            iocomm_runtime_start(rt, &mut err),
            ErrorCode::StaleHandle as i32
        );
        assert_eq!(
            iocomm_runtime_stop(rt, 0, &mut err),
            ErrorCode::StaleHandle as i32
        );
        assert_eq!(
            iocomm_runtime_drain(rt, 0, &mut err),
            ErrorCode::StaleHandle as i32
        );
        assert_eq!(
            iocomm_runtime_run_once(rt, 0, &mut err),
            ErrorCode::StaleHandle as i32
        );
        assert_eq!(
            iocomm_runtime_run_for(rt, 0, &mut err),
            ErrorCode::StaleHandle as i32
        );
        assert_eq!(iocomm_runtime_wakeup(rt), ErrorCode::StaleHandle as i32);
        let mut id = 0u64;
        assert_eq!(
            iocomm_runtime_node_id(rt, &mut id, &mut err),
            ErrorCode::StaleHandle as i32
        );
        let mut buf = [0i8; 8];
        let mut ol = 0u64;
        assert_eq!(
            iocomm_runtime_node_name(rt, buf.as_mut_ptr() as *mut c_char, 8, &mut ol, &mut err),
            ErrorCode::StaleHandle as i32
        );
        // 重复 destroy 无崩溃（幂等）。
        iocomm_runtime_destroy(rt);
    }
}

#[test]
fn destroy_then_recreate_old_handle_stale() {
    let _g = lock();
    let cfg = good_cfg(1, None);
    // 建第一个 Runtime 并记下句柄，然后在 make 之外手工销毁（不经 Guard）。
    let mut h1 = 0u64;
    let mut err = sentinel();
    // SAFETY: 指针有效。
    unsafe {
        assert_eq!(iocomm_runtime_create(&cfg, &mut h1, &mut err), 0);
        iocomm_runtime_destroy(h1);
    }
    // 重建：复用 index/label，但代际应已递增 → 新句柄数值不同。
    let (h2, _guard) = make(&cfg);
    assert_ne!(h1, h2, "槽位复用时新句柄不得与旧句柄数值相同");
    // 旧句柄对任一入口 → STALE。
    let mut id = 0u64;
    // SAFETY: 指针有效。
    unsafe {
        assert_eq!(
            iocomm_runtime_node_id(h1, &mut id, &mut err),
            ErrorCode::StaleHandle as i32,
            "销毁后重建，旧句柄必须 STALE"
        );
        // 新句柄有效。
        assert_eq!(iocomm_runtime_node_id(h2, &mut id, &mut err), 0);
    }
}

#[test]
fn node_id_and_name_null_out_are_invalid_argument() {
    let _g = lock();
    let cfg = good_cfg(1, Some(b"nm"));
    let (rt, _guard) = make(&cfg);
    let mut err = sentinel();
    // SAFETY: 被测输入是 NULL out 指针。
    unsafe {
        assert_eq!(
            iocomm_runtime_node_id(rt, std::ptr::null_mut(), &mut err),
            ErrorCode::InvalidArgument as i32
        );
        let mut ol = 0u64;
        // buf NULL → INVALID_ARGUMENT。
        assert_eq!(
            iocomm_runtime_node_name(rt, std::ptr::null_mut(), 8, &mut ol, &mut err),
            ErrorCode::InvalidArgument as i32
        );
        // out_len NULL → INVALID_ARGUMENT。
        let mut buf = [0i8; 8];
        assert_eq!(
            iocomm_runtime_node_name(
                rt,
                buf.as_mut_ptr() as *mut c_char,
                8,
                std::ptr::null_mut(),
                &mut err
            ),
            ErrorCode::InvalidArgument as i32
        );
    }
}

#[test]
fn version_and_strerror() {
    // 不依赖 Runtime，无需串行锁。
    // SAFETY: 静态串。
    unsafe {
        let s = CStr::from_ptr(iocomm_version_string()).to_str().unwrap();
        assert!(!s.is_empty());
        let h = &*iocomm_abi_version();
        assert_eq!(h.size, size_of::<AbiHeader>() as u32);
        let m = CStr::from_ptr(iocomm_strerror(ErrorCode::StaleHandle as i32))
            .to_str()
            .unwrap();
        assert_eq!(m, "stale handle");
        // 未知码：非 NULL。
        assert!(!iocomm_strerror(12345).is_null());
    }
}
