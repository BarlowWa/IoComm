//! 错误出参填充与 no-panic 包裹（c-abi.md §1 / §3.1）。
//!
//! 两个不变量：
//! 1. **仅非 OK 时写 `err`**（§3.1；`err==NULL` 允许且不写，库不读 `err->size`）。
//! 2. **无 panic 穿越**：每个 `extern "C"` 入口体经 [`catch`] 包裹——panic → 返回 `ICOMM_ERR_INTERNAL`、
//!    message 以 `"panic"` 开头（§1 / §3.1）。

use std::ffi::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};

use iocomm_core::error::ErrorCode;

use crate::abi::AbiError;

/// `message[256]` 的可写容量（含结尾 NUL 之外的最多字节数 = 255）。
const MSG_CAP: usize = 255;

/// 零值字节（`c_char` 在 x86 是 `i8`、在 aarch64 是 `u8`，用 `0 as c_char` 跨平台安全）。
const ZERO: c_char = 0 as c_char;

/// 填充 `err`：`code != 0` 才写（成功路径不写，§3.1）。`err` 为 NULL → 不写。不读 `err->size`。
///
/// 写入：`size = sizeof(AbiError)`、`code`、`message`（截断到 ≤255 B 且落在 UTF-8 字符边界、NUL 结尾）。
///
/// # Safety
/// `err` 为 NULL 或指向一个可写的 [`AbiError`]（调用方按头文件实例化）。
pub unsafe fn set_err(err: *mut AbiError, code: ErrorCode, msg: &str) {
    if err.is_null() || code == ErrorCode::Ok {
        return;
    }
    // SAFETY: 调用方保证 err 是有效可写的 AbiError（或 NULL，已提前返回）。
    let e = unsafe { &mut *err };
    e.size = std::mem::size_of::<AbiError>() as u32;
    e.code = code as i32;
    write_message(&mut e.message, msg);
}

/// **值可判别入口**的成功路径标记（c-abi.md §3.1 N-89）：当返回值本身可能是合法值、且与失败值同形
/// （如 `iocomm_endpoint_name_state` 返回值 `0` = `ICOMM_NAME_FREE`，错误时同样返回 `0`），调用方无法
/// 仅凭返回值区分「成功（含 0）」与「出错」。故成功时**显式**把 `err.code` 置为确定值 `ICOMM_OK`——
/// 调用方**无需预置 `err`** 即可据 `err.code` 判断成败（`size` / `message` 是否更新不限）。
///
/// `err` 为 NULL → 不写（同 [`set_err`]；此时调用方须改用「值 + 另一带 err 的探测入口」）。
///
/// # Safety
/// `err` 为 NULL 或指向一个可写的 [`AbiError`]。
pub unsafe fn mark_ok(err: *mut AbiError) {
    if err.is_null() {
        return;
    }
    // SAFETY: 调用方保证 err 是有效可写的 AbiError（或 NULL，已提前返回）。
    let e = unsafe { &mut *err };
    e.size = std::mem::size_of::<AbiError>() as u32;
    e.code = ErrorCode::Ok as i32;
}

/// 把 `msg` 截断（≤255 B 且在 UTF-8 字符边界）并 NUL 结尾写入固定缓冲。不 panic。
fn write_message(buf: &mut [c_char; 256], msg: &str) {
    let bytes = msg.as_bytes();
    let mut n = bytes.len().min(MSG_CAP);
    // 退到 UTF-8 字符边界：MSG_CAP 小于等于总长时，回退到不截断多字节序列的位置。
    while n > 0 && !msg.is_char_boundary(n) {
        n -= 1;
    }
    for (i, slot) in buf.iter_mut().enumerate().take(n) {
        *slot = bytes[i] as c_char;
    }
    buf[n] = ZERO;
}

/// 包裹一个入口体：`Ok`→`0`、`Err(code)`→`code as i32` 并填 `err`；panic→`INTERNAL` 并填 `err`（"panic"）。
///
/// `f` 返回 [`ErrorCode`]；通常内部用 `?` 串起，最外层 `Ok(())`。
///
/// # Safety
/// `err` 同 [`set_err`]。
pub unsafe fn catch(err: *mut AbiError, f: impl FnOnce() -> ErrorCode) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(ErrorCode::Ok) => 0,
        Ok(code) => {
            // SAFETY: 透传给 set_err，调用方保证 err 有效或 NULL。
            unsafe { set_err(err, code, error_msg(code)) };
            code as i32
        }
        Err(_) => {
            // SAFETY: 同上。
            unsafe { set_err(err, ErrorCode::Internal, "panic: caught at C ABI boundary") };
            ErrorCode::Internal as i32
        }
    }
}

/// 无 `err` 通道、返回 `u32` 的入口（如 `iocomm_endpoint_count`）的 no-panic 包裹：
/// panic → `0`（与「无对象」同值——COUNT 的无错误通道契约已接受这种不可区分，AC-95）。
pub fn catch_u32(f: impl FnOnce() -> u32) -> u32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(0)
}

/// 把 `ErrorCode` 映射为简短英文消息（写进 `err.message`）。
pub fn error_msg(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::Ok => "ok",
        ErrorCode::InvalidArgument => "invalid argument",
        ErrorCode::NotFound => "not found",
        ErrorCode::AlreadyExists => "already exists",
        ErrorCode::Conflict => "conflict",
        ErrorCode::StaleHandle => "stale handle",
        ErrorCode::WouldDeadlock => "would deadlock",
        ErrorCode::NotSupported => "not supported",
        ErrorCode::InvalidState => "invalid state",
        ErrorCode::Timeout => "timeout",
        ErrorCode::WouldBlock => "would block",
        ErrorCode::Closed => "closed",
        ErrorCode::Disconnected => "disconnected",
        ErrorCode::Cancelled => "cancelled",
        ErrorCode::NoReceiver => "no receiver",
        ErrorCode::ResourceExhausted => "resource exhausted",
        ErrorCode::TooLarge => "too large",
        ErrorCode::Internal => "internal error",
        // #[non_exhaustive]：未来追加的码走此臂。
        _ => "unknown error",
    }
}

/// 错误码 → 静态 C 串（`iocomm_strerror`）。静态存储期、永不返回 NULL；未知码回 `"unknown error code"`。
pub fn strerror_ptr(code: i32) -> *const c_char {
    // 每个串是带尾 NUL 的字节串，`'static` 字面量——返回指针指向静态数据，不分配、不 free。
    const MSGS: [&[u8]; 18] = [
        b"ok\0",
        b"invalid argument\0",
        b"not found\0",
        b"already exists\0",
        b"conflict\0",
        b"stale handle\0",
        b"would deadlock\0",
        b"not supported\0",
        b"invalid state\0",
        b"timeout\0",
        b"would block\0",
        b"closed\0",
        b"disconnected\0",
        b"cancelled\0",
        b"no receiver\0",
        b"resource exhausted\0",
        b"too large\0",
        b"internal error\0",
    ];
    const UNKNOWN: &[u8] = b"unknown error code\0";
    // 判别值 → MSGS 下标（与 ErrorCode 判别值一一对应；未知走 UNKNOWN）。
    let idx = match code {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 5,
        6 => 6,
        7 => 7,
        8 => 8,
        10 => 9,
        11 => 10,
        12 => 11,
        13 => 12,
        14 => 13,
        15 => 14,
        20 => 15,
        21 => 16,
        100 => 17,
        _ => return UNKNOWN.as_ptr() as *const c_char,
    };
    MSGS[idx].as_ptr() as *const c_char
}

/// `i32` → [`ErrorCode`]（未知值 → `None`）。与 [`ErrorCode`] 判别值一一对应（c-abi.md §3）。
#[cfg(test)]
pub fn code_from_i32(v: i32) -> Option<ErrorCode> {
    Some(match v {
        0 => ErrorCode::Ok,
        1 => ErrorCode::InvalidArgument,
        2 => ErrorCode::NotFound,
        3 => ErrorCode::AlreadyExists,
        4 => ErrorCode::Conflict,
        5 => ErrorCode::StaleHandle,
        6 => ErrorCode::WouldDeadlock,
        7 => ErrorCode::NotSupported,
        8 => ErrorCode::InvalidState,
        10 => ErrorCode::Timeout,
        11 => ErrorCode::WouldBlock,
        12 => ErrorCode::Closed,
        13 => ErrorCode::Disconnected,
        14 => ErrorCode::Cancelled,
        15 => ErrorCode::NoReceiver,
        20 => ErrorCode::ResourceExhausted,
        21 => ErrorCode::TooLarge,
        100 => ErrorCode::Internal,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    fn zeroed_err() -> AbiError {
        AbiError {
            size: 0xDEAD,
            code: 0x7FFF,
            message: [0x5A as c_char; 256],
        }
    }

    #[test]
    fn ok_does_not_write_err() {
        let mut err = zeroed_err();
        // SAFETY: 局部变量地址有效。
        let rc = unsafe { catch(&mut err, || ErrorCode::Ok) };
        assert_eq!(rc, 0);
        // 成功路径：err 完全未动（哨兵保持）。
        assert_eq!(err.size, 0xDEAD);
        assert_eq!(err.code, 0x7FFF);
    }

    #[test]
    fn error_fills_err() {
        let mut err = zeroed_err();
        // SAFETY: 局部变量地址有效。
        let rc = unsafe { catch(&mut err, || ErrorCode::InvalidArgument) };
        assert_eq!(rc, ErrorCode::InvalidArgument as i32);
        assert_eq!(err.size, 264);
        assert_eq!(err.code, ErrorCode::InvalidArgument as i32);
        let msg = unsafe { CStr::from_ptr(err.message.as_ptr()) }
            .to_str()
            .unwrap();
        assert_eq!(msg, "invalid argument");
    }

    #[test]
    fn null_err_is_allowed() {
        // SAFETY: NULL 被显式允许。
        let rc = unsafe { catch(std::ptr::null_mut(), || ErrorCode::StaleHandle) };
        assert_eq!(rc, ErrorCode::StaleHandle as i32);
    }

    #[test]
    fn panic_becomes_internal() {
        let mut err = zeroed_err();
        // SAFETY: 局部变量地址有效。
        let rc = unsafe { catch(&mut err, || panic!("boom")) };
        assert_eq!(rc, ErrorCode::Internal as i32);
        assert_eq!(err.code, ErrorCode::Internal as i32);
        let msg = unsafe { CStr::from_ptr(err.message.as_ptr()) }
            .to_str()
            .unwrap();
        assert!(msg.starts_with("panic"), "panic 消息须以 panic 开头: {msg}");
    }

    #[test]
    fn long_message_truncated_on_boundary() {
        let mut buf = [ZERO; 256];
        // 300 字节 ASCII：截断到 255 + NUL。
        let long = "a".repeat(300);
        write_message(&mut buf, &long);
        let s = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap();
        assert_eq!(s.len(), 255);
    }

    #[test]
    fn multibyte_message_not_split() {
        let mut buf = [ZERO; 256];
        // 每个 'é' 是 2 字节；254 个 'é' = 508 字节，截断须落在字符边界（偶数）。
        let msg = "é".repeat(254);
        write_message(&mut buf, &msg);
        let s = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap();
        assert!(s.len() <= 255);
        // 必须是合法 UTF-8（from_utf8 不报错即证明未在多字节中间截断）。
        assert!(std::str::from_utf8(s.as_bytes()).is_ok());
    }

    #[test]
    fn strerror_known_and_unknown() {
        // 已知码。
        let p = strerror_ptr(1);
        let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap();
        assert_eq!(s, "invalid argument");
        // 未知码：非 NULL 静态串。
        let p2 = strerror_ptr(9999);
        let s2 = unsafe { CStr::from_ptr(p2) }.to_str().unwrap();
        assert_eq!(s2, "unknown error code");
    }

    #[test]
    fn code_roundtrip() {
        for v in [
            0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15, 20, 21, 100,
        ] {
            let c = code_from_i32(v).expect("已知码");
            assert_eq!(c as i32, v);
        }
        assert!(code_from_i32(9).is_none());
        assert!(code_from_i32(16).is_none());
    }
}
