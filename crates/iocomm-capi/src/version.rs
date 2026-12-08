//! 无 Runtime 句柄、静态存储期的元信息导出：`strerror` / `version_string` / `abi_version`。
//!
//! 三者均为「无错误通道」入口（c-abi.md §3.2.1 豁免 9 个），返回值恒有效、永不 NULL。

use std::ffi::c_char;

use crate::abi::AbiHeader;
use crate::error::strerror_ptr;

/// 库版本串（静态存储期，格式不作契约）。含尾 NUL，调用方不进 `free`。
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "\0");

/// 库自身 ABI 头（静态存储期）。`size` = sizeof(AbiHeader)，版本取 crate 常量，`features` = 支持位（本批 0）。
static ABI_VERSION: AbiHeader = AbiHeader::v1();

/// `const char* iocomm_strerror(int32_t code)` —— 错误码 → 静态串；未知码返回非 NULL（`"unknown error code"`）。
#[no_mangle]
pub extern "C" fn iocomm_strerror(code: i32) -> *const c_char {
    strerror_ptr(code)
}

/// `const char* iocomm_version_string(void)` —— 纯文本版本串（静态存储期）。任意线程、不依赖 Runtime。
#[no_mangle]
pub extern "C" fn iocomm_version_string() -> *const c_char {
    VERSION.as_ptr() as *const c_char
}

/// `const iocomm_abi_header* iocomm_abi_version(void)` —— 库自身 ABI 头（静态存储期）。恒非 NULL。
#[no_mangle]
pub extern "C" fn iocomm_abi_version() -> *const AbiHeader {
    &ABI_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn version_string_non_null() {
        let p = iocomm_version_string();
        assert!(!p.is_null());
        let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap();
        assert_eq!(s, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn abi_version_header() {
        let h = unsafe { &*iocomm_abi_version() };
        assert_eq!(h.size, std::mem::size_of::<AbiHeader>() as u32);
        assert_eq!(h.abi_major, crate::ABI_MAJOR);
        assert_eq!(h.abi_minor, crate::ABI_MINOR);
    }

    #[test]
    fn strerror_exports() {
        let p = iocomm_strerror(0);
        assert!(!p.is_null());
        assert_eq!(unsafe { CStr::from_ptr(p) }.to_str().unwrap(), "ok");
        // 未知码：非 NULL。
        assert!(!iocomm_strerror(31337).is_null());
    }
}
