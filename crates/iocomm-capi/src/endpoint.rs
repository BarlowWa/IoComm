//! 7 个端点对象层 C ABI 导出（`iocomm_endpoint_*`）：create / destroy / count + lookup / get / name_state
//! + local_addr。
//!
//! 端点句柄直接复用门面 `HandleTable` 产出的 `u64`（含 Runtime 标签 + 代际），capi **不设**第二套
//! endpoint 注册表——门面所有 endpoint 操作都在 `&mut Runtime`（loop 面）上，经 [`handle::with_loop`] 串行调用：
//! loop-plane 的 FIFO 公平锁保证与同线程 `run_once` 错开，跨线程调用者被串行化（强于契约、非放宽）。
//!
//! 模式：入口闭包返回 [`ErrorCode`]；`create` 对「成功才写 `out_ep`」先算 `Result`、**成功后才写**出参。
//! 无 `err` 通道的 `count` 经 [`crate::error::catch_u32`] 防 panic 穿越（panic → `0`）。
//! `name_state` 返回值本身是状态值（0/1/2）、且成功也须写 `err.code==OK`（N-89），故走专用的
//! [`crate::error::mark_ok`] 包裹而非通用 [`catch`]。
//! `local_addr` 走通用 [`catch`]（成功返回 `0`，非值可判别）；经 [`handle::with_loop`] 读本 Runtime 的端点表
//! （只读 `&Runtime`，与 `lookup`/`get` 同径）——`with_loop` 与状态无关，Stopped 下亦可用。

// `#[no_mangle]`/C 命名约定要求的函数名不符合 Rust snake_case；统一豁免。
#![allow(
    non_snake_case,
    reason = "C ABI 导出名须匹配 iocomm.h（iocomm_endpoint_*），Rust 侧刻意保留"
)]

use facade::endpoint::EndpointConfig;
use iocomm_core::error::ErrorCode;

use crate::abi::{AbiError, EndpointConfigC};
use crate::config;
use crate::error::{catch, catch_u32, mark_ok};
use crate::handle;

/// `int32_t iocomm_endpoint_create(iocomm_runtime_t, const iocomm_endpoint_config*, iocomm_endpoint_t*, iocomm_error*)`
/// —— 创建本地端点并写出不透明句柄（c-abi §5.1）。
///
/// # Safety
/// `cfg`/`out_ep`/`err` 为 NULL 或有效（NULL 由内部判定）。
#[no_mangle]
pub unsafe extern "C" fn iocomm_endpoint_create(
    rt: u64,
    cfg: *const EndpointConfigC,
    out_ep: *mut u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传各指针；调用方保证有效性。
    unsafe {
        catch(err, || {
            if out_ep.is_null() {
                return ErrorCode::InvalidArgument;
            }
            let ep_cfg: EndpointConfig = match config::decode_endpoint(cfg) {
                Ok(c) => c,
                Err(e) => return e,
            };
            // 门面返回 Result<u64,_>：with_loop 得嵌套 Result<Result<u64,_>,_>，逐层匹配（不可用 code()）。
            match handle::with_loop(rt, |r| r.endpoint_create(&ep_cfg)) {
                Ok(Ok(ep)) => {
                    // SAFETY: out_ep 非 NULL（上方已判）。
                    *out_ep = ep;
                    ErrorCode::Ok
                }
                Ok(Err(e)) => e,
                Err(e) => e,
            }
        })
    }
}

/// `int32_t iocomm_endpoint_destroy(iocomm_runtime_t, iocomm_endpoint_t, iocomm_error*)`
/// —— 销毁端点（c-abi §5.1）。**非幂等**：重复销毁 → `STALE_HANDLE`。
///
/// 实现口径（PARTIAL）：只摘对象、清关联表；**不**级联关闭连接（门面推迟，见 crate 文档）。
/// 回调内 `WOULD_DEADLOCK` 本批**不产生**（无回调通路）。
///
/// # Safety
/// `err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_endpoint_destroy(rt: u64, ep: u64, err: *mut AbiError) -> i32 {
    // SAFETY: 透传 err。
    // TODO(callback-slice): 回调落地后，回调内销毁须返回 WOULD_DEADLOCK 而非经 loop-plane 重入。
    unsafe {
        catch(err, || {
            match handle::with_loop(rt, |r| r.endpoint_destroy(ep)) {
                Ok(ErrorCode::Ok) => {
                    crate::data::clear_slot(rt, ep);
                    ErrorCode::Ok
                }
                Ok(e) => e,
                Err(e) => e,
            }
        })
    }
}

/// `uint32_t iocomm_endpoint_count(iocomm_runtime_t)` —— 存活端点数（按种计数，连接不计入）。
///
/// **无 `err`/错误通道**（AC-95 豁免）：`rt` 无效 / 已销毁 → `0`（与「无端点」不可区分，契约已接受）。
/// panic → `0`（不跨 `extern "C"`）。
///
/// # Safety
/// 经 FFI 原样接收 `rt`；不 deref 任何指针。
#[no_mangle]
pub extern "C" fn iocomm_endpoint_count(rt: u64) -> u32 {
    catch_u32(|| handle::with_loop(rt, |r| r.endpoint_count()).unwrap_or(0))
}

/// `int32_t iocomm_endpoint_lookup(iocomm_runtime_t, const char*, uint64_t, iocomm_endpoint_t*, iocomm_error*)`
/// —— 按名字查询本 Runtime 的端点句柄（c-abi §5.1）。未找到 → `NOT_FOUND`；名字格式非法 → `INVALID_ARGUMENT`。
///
/// # Safety
/// `name` 为 NULL 或指向 `name_len` 字节可读内存；`out_ep`/`err` 为 NULL 或有效（NULL 由内部判定）。
#[no_mangle]
pub unsafe extern "C" fn iocomm_endpoint_lookup(
    rt: u64,
    name: *const std::ffi::c_char,
    name_len: u64,
    out_ep: *mut u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传各指针；调用方保证有效性。
    unsafe {
        catch(err, || {
            if out_ep.is_null() {
                return ErrorCode::InvalidArgument;
            }
            let nm = match config::decode_str(name, name_len) {
                Ok(s) => s,
                Err(e) => return e,
            };
            // 门面返回 Result<u64,_>：with_loop 得嵌套 Result<Result<u64,_>,_>，逐层匹配（同 create）。
            match handle::with_loop(rt, |r| r.endpoint_lookup(&nm)) {
                Ok(Ok(ep)) => {
                    // SAFETY: out_ep 非 NULL（上方已判）。
                    *out_ep = ep;
                    ErrorCode::Ok
                }
                Ok(Err(e)) => e,
                Err(e) => e,
            }
        })
    }
}

/// `int32_t iocomm_endpoint_get(iocomm_runtime_t, uint32_t, iocomm_endpoint_t*, iocomm_error*)`
/// —— 按 0 基序号枚举本 Runtime 的端点句柄（c-abi §5.1）。越界 → `NOT_FOUND`。
///
/// # Safety
/// `out_ep`/`err` 为 NULL 或有效（NULL 由内部判定）。
#[no_mangle]
pub unsafe extern "C" fn iocomm_endpoint_get(
    rt: u64,
    index: u32,
    out_ep: *mut u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传各指针；调用方保证有效性。
    unsafe {
        catch(err, || {
            if out_ep.is_null() {
                return ErrorCode::InvalidArgument;
            }
            match handle::with_loop(rt, |r| r.endpoint_get(index)) {
                Ok(Ok(ep)) => {
                    // SAFETY: out_ep 非 NULL（上方已判）。
                    *out_ep = ep;
                    ErrorCode::Ok
                }
                Ok(Err(e)) => e,
                Err(e) => e,
            }
        })
    }
}

/// `int32_t iocomm_endpoint_local_addr(iocomm_runtime_t, iocomm_endpoint_t, char*, uint64_t, uint64_t*, iocomm_error*)`
/// —— 查询端点原始监听地址（c-abi §5.1 / FR-8.12）。纯出站端点 → `INVALID_STATE`。
///
/// **缓冲契约**（与 `runtime_node_name` 不同，下列取值**都是合法入参**，c-abi §5.1）：
/// - `out_len == NULL` → `INVALID_ARGUMENT`；
/// - `buf == NULL` 且 `buf_len == 0` → 仅查询所需长度：`*out_len = 地址字节长`（不含 NUL）、返回 `OK`；
///   （`buf == NULL` 但 `buf_len != 0` 属非法指针 → `INVALID_ARGUMENT`，与 `node_name` 同口径。）
/// - `buf` 非 NULL 但 `buf_len < 所需 + 1` → `RESOURCE_EXHAUSTED`，`*out_len` **仍写**所需长度；
/// - 成功：写入 **NUL 结尾** 串，`*out_len = 不含 NUL 的长度`。
///
/// **只读**、与 Runtime 状态无关（Stopped 下可用）——经 [`handle::with_loop`] 只读访问本 Runtime 的端点表
/// （与 `lookup`/`get` 同径，`with_loop` 与状态无关）。
/// **M1 实现口径（PARTIAL）**：tcp/unix/pipe 监听端点返回**配置的原始 `listen_addr`**（端口 0 不做实际替换，
/// bind 未落地）；inproc 返回进程内名字。详见门面 `Runtime::endpoint_local_addr`。
///
/// # Safety
/// `ep` 为端点句柄（不 deref）；`buf` 为 NULL 或指向至少 `buf_len` 字节可写；`out_len`/`err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_endpoint_local_addr(
    rt: u64,
    ep: u64,
    buf: *mut std::ffi::c_char,
    buf_len: u64,
    out_len: *mut u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传各指针；NULL 由内部判定。
    unsafe {
        catch(err, || {
            if out_len.is_null() {
                return ErrorCode::InvalidArgument;
            }
            // `buf == NULL 且 buf_len == 0` 是本函数独有、唯一合法的「仅查长度」调用（c-abi §5.1，
            // 与 `runtime_node_name` 的有意差异）；其余任何 NULL `buf`（如 NULL+len≠0）都是非法指针 →
            // INVALID_ARGUMENT（与 `node_name` 同口径）。
            let len_only = buf.is_null() && buf_len == 0;
            if buf.is_null() && !len_only {
                return ErrorCode::InvalidArgument;
            }
            // 门面返回 Result<&str,_>，其借用 `&Runtime` 不可逃出闭包 → 在闭包内 `to_owned`。
            let addr = match handle::with_loop(rt, |r| r.endpoint_local_addr(ep).map(str::to_owned))
            {
                Ok(Ok(a)) => a,
                Ok(Err(e)) => return e,
                Err(e) => return e,
            };
            let need = addr.len() as u64 + 1; // 含 NUL
                                              // SAFETY: out_len 非 NULL（上方已判）。
            *out_len = addr.len() as u64;
            // 仅查长度：不拷贝，直接 OK（*out_len 已写所需长度）。
            if len_only {
                return ErrorCode::Ok;
            }
            // buf 非 NULL 但容量不足 → RESOURCE_EXHAUSTED（*out_len 已写所需长度，调用方据此扩容重试）。
            if buf_len < need {
                return ErrorCode::ResourceExhausted;
            }
            // 拷地址 + NUL。
            // SAFETY: buf 至少 buf_len ≥ need 字节可写。
            let dst = std::slice::from_raw_parts_mut(buf as *mut u8, need as usize);
            dst[..addr.len()].copy_from_slice(addr.as_bytes());
            dst[addr.len()] = 0;
            ErrorCode::Ok
        })
    }
}

/// `int32_t iocomm_endpoint_name_state(iocomm_runtime_t, const char*, uint64_t, iocomm_error*)`
/// —— 三态查询端点名占用（c-abi §5.1 / FR-1.5）：返回 `ICOMM_NAME_*`（0/1/2）；错误时返回 `0` 并经 `err` 报告。
///
/// **不能复用 [`catch`]**：成功返回的是状态值（非 0），且 N-89 要求**成功也写** `err.code==ICOMM_OK`
/// （否则调用方无法区分「FREE(0)」与「出错(0)」）。故单独以 `catch_unwind` 包裹：成功 → [`mark_ok`]；
/// 出错/panic → [`crate::error::set_err`] 后返回 `0`。`rt` 经 [`handle::with_loop`] 解析（无效 → `STALE_HANDLE`）。
///
/// # Safety
/// `name` 为 NULL 或指向 `name_len` 字节可读内存；`err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_endpoint_name_state(
    rt: u64,
    name: *const std::ffi::c_char,
    name_len: u64,
    err: *mut AbiError,
) -> i32 {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    // SAFETY: 透传各指针；调用方保证有效性。
    let outcome = unsafe {
        catch_unwind(AssertUnwindSafe(|| -> Result<i32, ErrorCode> {
            let nm = config::decode_str(name, name_len)?;
            match handle::with_loop(rt, |r| r.endpoint_name_state(&nm)) {
                Ok(Ok(state)) => {
                    // 状态值映射为 C 枚举数值（FREE=0 / HELD_BY_SELF=1 / HELD_BY_OTHER=2）。
                    let code = match state {
                        facade::runtime::NameState::Free => 0,
                        facade::runtime::NameState::HeldBySelf => 1,
                        facade::runtime::NameState::HeldByOther => 2,
                    };
                    Ok(code)
                }
                Ok(Err(e)) => Err(e),
                Err(e) => Err(e),
            }
        }))
    };
    match outcome {
        Ok(Ok(state)) => {
            // 成功：显式把 err.code 置确定值（N-89 值可判别专条）。
            // SAFETY: err 为 NULL 或有效。
            unsafe { mark_ok(err) };
            state
        }
        Ok(Err(e)) => {
            // SAFETY: err 为 NULL 或有效。
            unsafe { crate::error::set_err(err, e, crate::error::error_msg(e)) };
            0
        }
        Err(_) => {
            // panic → INTERNAL，message 以 "panic" 开头（c-abi §3.1）；返回 0。
            // SAFETY: err 为 NULL 或有效。
            unsafe {
                crate::error::set_err(err, ErrorCode::Internal, "panic: caught at C ABI boundary")
            };
            0
        }
    }
}
