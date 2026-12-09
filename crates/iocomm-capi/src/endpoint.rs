//! 3 个端点对象层 C ABI 导出（`iocomm_endpoint_*`）。
//!
//! 端点句柄直接复用门面 `HandleTable` 产出的 `u64`（含 Runtime 标签 + 代际），capi **不设**第二套
//! endpoint 注册表——门面所有 endpoint 操作都在 `&mut Runtime`（loop 面）上，经 [`handle::with_loop`] 串行调用：
//! loop-plane 的 `Mutex` 保证与同线程 `run_once` 错开，跨线程调用者被串行化（强于契约、非放宽）。
//!
//! 模式：入口闭包返回 [`ErrorCode`]；`create` 对「成功才写 `out_ep`」先算 `Result`、**成功后才写**出参。
//! 无 `err` 通道的 `count` 经 [`crate::error::catch_u32`] 防 panic 穿越（panic → `0`）。

// `#[no_mangle]`/C 命名约定要求的函数名不符合 Rust snake_case；统一豁免。
#![allow(
    non_snake_case,
    reason = "C ABI 导出名须匹配 iocomm.h（iocomm_endpoint_*），Rust 侧刻意保留"
)]

use facade::endpoint::EndpointConfig;
use iocomm_core::error::ErrorCode;

use crate::abi::{AbiError, EndpointConfigC};
use crate::config;
use crate::error::{catch, catch_u32};
use crate::handle;
use crate::runtime::code;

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
            code(handle::with_loop(rt, |r| r.endpoint_destroy(ep)))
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
