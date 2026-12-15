//! 13 个 `iocomm_*` C ABI 导出（运行时控制面）。
//!
//! 每个入口体统一经 [`error::catch`]：panic → `INTERNAL`；错误填 `err`；成功不写 `err`。
//! 两个平面：状态面（start/stop/drain/wakeup/node_id/node_name）经 [`handle::with_state`] 任意线程；
//! loop 面（run_once/run_for）经 [`handle::with_loop`] 仅 loop 线程。destroy 特例（无错误通道）。
//!
//! 模式：入口闭包返回 [`ErrorCode`]；对「成功才写出参」的入口，先算出 `Result<T>`，**成功后才写**出参
//! （避免失败路径写脏调用方缓冲），再把 `Result` 收敛为 `ErrorCode` 交给 `catch` 处理 `err` 填充。

// `#[no_mangle]`/C 命名约定要求的函数名不符合 Rust snake_case；统一豁免。
#![allow(
    non_snake_case,
    reason = "C ABI 导出名须匹配 iocomm.h（iocomm_runtime_*），Rust 侧刻意保留"
)]

use std::ffi::c_char;

use facade::runtime::Runtime;
use iocomm_core::error::ErrorCode;

use crate::abi::{AbiError, RuntimeConfigC, TuneConfigC};
use crate::config;
use crate::error::catch;
use crate::handle;

/// 合并两路错误：`with_state`/`with_loop` 的 `Err` = 句柄查找失败；其 `Ok(inner)` = 操作自身的 [`ErrorCode`]。
/// 两者都必须上抛——**不可丢弃 inner**（否则 `start()` 的 `Closed`、`run_once` 的 `Timeout` 等会被吞成 `Ok`）。
///
/// 仅适用于「门面返回 `ErrorCode`」的入口（`start`/`stop`/`drain`/`run_once`/`run_for`/`reconfigure`/
/// `endpoint_destroy`/`wakeup`）。`endpoint_create`（返回 `Result<u64,_>`）与 `endpoint_count`（返回 `u32`）
/// 的返回形态不同，**不能**套用此 helper。
pub(crate) fn code(r: Result<ErrorCode, ErrorCode>) -> ErrorCode {
    match r {
        Ok(inner) => inner,
        Err(e) => e,
    }
}

/// `int32_t iocomm_runtime_create(const iocomm_runtime_config*, iocomm_runtime_t*, iocomm_error*)`
/// —— 创建 Runtime 并写出不透明句柄（c-abi.md §3.2.1 / §4）。
///
/// # Safety
/// `cfg`/`out_rt`/`err` 为 NULL 或有效（NULL 由内部判定）。
#[no_mangle]
pub unsafe extern "C" fn iocomm_runtime_create(
    cfg: *const RuntimeConfigC,
    out_rt: *mut u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传各指针；调用方保证有效性。
    unsafe {
        catch(err, || {
            if out_rt.is_null() {
                return ErrorCode::InvalidArgument;
            }
            let rc = match config::decode(cfg) {
                Ok(rc) => rc,
                Err(e) => return e,
            };
            let rt = match Runtime::new(rc) {
                Ok(rt) => rt,
                Err(e) => return e,
            };
            match handle::insert(rt) {
                Ok(h) => {
                    // SAFETY: out_rt 非 NULL（上方已判）。
                    *out_rt = h;
                    ErrorCode::Ok
                }
                Err(e) => e,
            }
        })
    }
}

/// `void iocomm_runtime_destroy(iocomm_runtime_t)` —— 销毁（无错误通道）。幂等；之后句柄失效。
///
/// 同样经 [`catch`] 包裹：`handle::destroy` 内 `drop(Runtime)` 若 panic（析构链 bug），在此捕获、不跨 `extern "C"` abort。
/// （无 `err` 通道，故捕获后仅丢弃 panic、正常返回——「绝不杀宿主」优先于「报告内部错误」。）
#[no_mangle]
pub extern "C" fn iocomm_runtime_destroy(rt: u64) {
    // SAFETY: NULL err 被显式允许；catch 保证不 panic 穿越。
    let _ = unsafe {
        catch(std::ptr::null_mut(), || {
            handle::destroy(rt);
            crate::data::clear_runtime_slots(rt);
            ErrorCode::Ok
        })
    };
}

/// `int32_t iocomm_runtime_start(iocomm_runtime_t, iocomm_error*)`
/// —— Created→Running；Running 幂等 OK；Stopped→CLOSED。
///
/// # Safety
/// `err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_runtime_start(rt: u64, err: *mut AbiError) -> i32 {
    // SAFETY: 透传 err。
    unsafe { catch(err, || code(handle::with_state(rt, |s| s.start()))) }
}

/// `int32_t iocomm_runtime_stop(iocomm_runtime_t, uint64_t, iocomm_error*)`
/// —— 迁移到 Stopped（幂等）；loop 线程上 `timeout_ms > 0` → WOULD_DEADLOCK。
///
/// # Safety
/// `err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_runtime_stop(rt: u64, timeout_ms: u64, err: *mut AbiError) -> i32 {
    // SAFETY: 透传 err。
    unsafe { catch(err, || code(handle::with_state(rt, |s| s.stop(timeout_ms)))) }
}

/// `int32_t iocomm_runtime_drain(iocomm_runtime_t, uint64_t, iocomm_error*)`
/// —— 排空（骨架语义：恒 OK；loop 线程上 `timeout_ms > 0` → WOULD_DEADLOCK）。
///
/// # Safety
/// `err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_runtime_drain(rt: u64, timeout_ms: u64, err: *mut AbiError) -> i32 {
    // SAFETY: 透传 err。
    unsafe {
        catch(err, || {
            code(handle::with_state(rt, |s| s.drain(timeout_ms)))
        })
    }
}

/// `int32_t iocomm_runtime_run_once(iocomm_runtime_t, uint64_t, iocomm_error*)`
/// —— 驱动一轮（manual）；处理了工作 → OK，纯空闲 → TIMEOUT（正常，置 err）。仅 loop 线程。
///
/// # Safety
/// `err` 为 NULL 或有效；调用方须在 loop 线程调用。
#[no_mangle]
pub unsafe extern "C" fn iocomm_runtime_run_once(
    rt: u64,
    timeout_ms: u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传 err。
    unsafe {
        catch(err, || {
            code(handle::with_loop(rt, |r| r.run_once(timeout_ms)))
        })
    }
}

/// `int32_t iocomm_runtime_run_for(iocomm_runtime_t, uint64_t, iocomm_error*)`
/// —— 循环 run_once 至累计时长；`duration_ms == 0` → OK；从不返回 TIMEOUT。仅 loop 线程。
///
/// # Safety
/// `err` 为 NULL 或有效；调用方须在 loop 线程调用。
#[no_mangle]
pub unsafe extern "C" fn iocomm_runtime_run_for(
    rt: u64,
    duration_ms: u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传 err。
    unsafe {
        catch(err, || {
            code(handle::with_loop(rt, |r| r.run_for(duration_ms)))
        })
    }
}

/// `int32_t iocomm_runtime_wakeup(iocomm_runtime_t)` —— 唤醒 loop（无 err 通道，返回值即错误码）。任意线程。
#[no_mangle]
pub extern "C" fn iocomm_runtime_wakeup(rt: u64) -> i32 {
    // SAFETY: NULL err 被显式允许。
    unsafe {
        catch(std::ptr::null_mut(), || {
            code(handle::with_state(rt, |s| s.wakeup()))
        })
    }
}

/// `int32_t iocomm_runtime_node_id(iocomm_runtime_t, uint64_t*, iocomm_error*)` —— 取本机 node_id。任意线程。
///
/// # Safety
/// `out_node_id` 为 NULL 或有效；`err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_runtime_node_id(
    rt: u64,
    out_node_id: *mut u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传指针；NULL 由内部判定。
    unsafe {
        catch(err, || {
            if out_node_id.is_null() {
                return ErrorCode::InvalidArgument;
            }
            match handle::with_state(rt, |s| s.node_id()) {
                Ok(id) => {
                    // SAFETY: out_node_id 非 NULL（上方已判）。
                    *out_node_id = id;
                    ErrorCode::Ok
                }
                Err(e) => e,
            }
        })
    }
}

/// `int32_t iocomm_runtime_node_name(iocomm_runtime_t, char*, uint64_t, uint64_t*, iocomm_error*)`
/// —— 取节点名拷贝。`buf_len < need`（need = len+1）→ RESOURCE_EXHAUSTED 且 `*out_len = len`（不含 NUL）。任意线程。
///
/// # Safety
/// `buf`/`out_len` 为 NULL 或有效；`buf` 指向至少 `buf_len` 字节可写；`err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_runtime_node_name(
    rt: u64,
    buf: *mut c_char,
    buf_len: u64,
    out_len: *mut u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传指针；NULL 由内部判定。
    unsafe {
        catch(err, || {
            if out_len.is_null() || buf.is_null() {
                return ErrorCode::InvalidArgument;
            }
            let name = match handle::with_state(rt, |s| s.node_name().to_owned()) {
                Ok(n) => n,
                Err(e) => return e,
            };
            let need = name.len() as u64 + 1; // 含 NUL
                                              // 缓冲不足：写 out_len = 名字字节长（不含 NUL），返回 RESOURCE_EXHAUSTED。
            if buf_len < need {
                // SAFETY: out_len 非 NULL（上方已判）。
                *out_len = name.len() as u64;
                return ErrorCode::ResourceExhausted;
            }
            // 拷名字 + NUL。
            // SAFETY: buf 至少 buf_len ≥ need 字节可写。
            let dst = std::slice::from_raw_parts_mut(buf as *mut u8, need as usize);
            dst[..name.len()].copy_from_slice(name.as_bytes());
            dst[name.len()] = 0;
            // SAFETY: out_len 非 NULL。
            *out_len = name.len() as u64;
            ErrorCode::Ok
        })
    }
}

/// `int32_t iocomm_runtime_reconfigure(iocomm_runtime_t, const iocomm_tune_config*, iocomm_error*)`
/// —— 热重配置通信参数（c-abi §4 / §5.0）。
///
/// 仅改门面 `TuneConfig` 的 5 个受支持字段（`0` = 保持当前）；范围校验由门面 `validate_tune` 兜底。
/// `Stopped` → `CLOSED`。门面不支持的字段（心跳 / iface / overflow / discovery / tcp_nodelay / backlog）
/// 在解码时做枚举校验后忽略。
///
/// **实现口径（PARTIAL，见 crate 文档）**：经 loop-plane（`with_loop`）**同步**执行——非 loop 线程调用可能
/// 阻塞至当前 `run_once` 结束（架构 §3.3 的「异步投递」为骨架期简化）。
///
/// # Safety
/// `cfg` 为 NULL 或有效；`err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_runtime_reconfigure(
    rt: u64,
    cfg: *const TuneConfigC,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传各指针；NULL 由内部判定。
    unsafe {
        catch(err, || {
            let tune = match config::decode_tune(cfg) {
                Ok(t) => t,
                Err(e) => return e,
            };
            // TODO(callback-slice): 回调落地后，回调内调用须返回 WOULD_DEADLOCK 而非经 loop-plane 重入。
            code(handle::with_loop(rt, |r| r.reconfigure(&tune)))
        })
    }
}
