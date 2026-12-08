//! 把 C 配置 `iocomm_runtime_config`（[`RuntimeConfigC`]）解码/校验为门面 [`RuntimeConfig`]。
//!
//! 校验顺序（任一失败即返回对应 [`ErrorCode`]，c-abi.md §3.2.1 / §3.4）：
//! `cfg` NULL → `hdr.size` 过小 → ABI 主版本不符 → 必需能力位不满足 → `driver_mode` 枚举 →
//! `default_overflow_policy` 枚举 → `node_name` 指针/UTF-8 → `RuntimeConfig` 字段。
//!
//! 本批**不解引用** `state_dir` / `log_fn` / `audit_fn`（PARTIAL）；`node_id == 0` 由门面拒绝（转发 `InvalidArgument`）。

use std::ffi::c_char;

use facade::runtime::{DriverMode, RuntimeConfig, TuneConfig};
use iocomm_core::error::ErrorCode;

use crate::abi::RuntimeConfigC;

/// `node_name` 长度上限（头文件未规定；设 1 MiB 防误传超大 len 触发越界读）。超出 → `InvalidArgument`。
const MAX_NODE_NAME_LEN: u64 = 1 << 20;

/// `ICOMM_OVERFLOW_*` 的合法范围：`0`（默认 DROP_OLDEST）..=`4`（ERROR）。见 `iocomm.h:520-523`。
const OVERFLOW_MAX: u8 = 4;

/// 解码并校验 C 配置。
///
/// # Safety
/// `cfg` 为 NULL，或指向一个按头文件布局、至少 `hdr.size` 字节可读的 [`RuntimeConfigC`]。
pub unsafe fn decode(cfg: *const RuntimeConfigC) -> Result<RuntimeConfig, ErrorCode> {
    if cfg.is_null() {
        return Err(ErrorCode::InvalidArgument);
    }
    // SAFETY: 调用方保证 cfg 指向有效 RuntimeConfigC。
    let cfg = unsafe { &*cfg };

    // ABI 头：size ≥ 本地结构尺寸（只读已知前缀；大于则忽略尾部）。
    if cfg.hdr.size < std::mem::size_of::<RuntimeConfigC>() as u32 {
        return Err(ErrorCode::InvalidArgument);
    }
    if cfg.hdr.abi_major != crate::ABI_MAJOR {
        return Err(ErrorCode::NotSupported);
    }
    // 本库不支持任何 feature 位（features=0），故任何 required 位都不满足。
    if cfg.hdr.features_required != 0 {
        return Err(ErrorCode::NotSupported);
    }
    // 驱动模式：0=Owned / 1=Manual；其他 → InvalidArgument。
    let driver_mode = match cfg.driver_mode {
        0 => DriverMode::Owned,
        1 => DriverMode::Manual,
        _ => return Err(ErrorCode::InvalidArgument),
    };
    // 溢出策略：0..=4。
    if cfg.default_overflow_policy > OVERFLOW_MAX {
        return Err(ErrorCode::InvalidArgument);
    }
    // node_name：ptr + len。
    let node_name = unsafe { copy_node_name(cfg.node_name, cfg.node_name_len)? };

    // 组装门面配置。队列把 0 透传（0 = 默认，门面 resolve）。
    Ok(RuntimeConfig {
        node_id: cfg.node_id,
        node_name,
        driver_mode,
        max_handles: cfg.max_handles,
        tune: TuneConfig {
            send_queue_max: cfg.send_queue_max,
            recv_queue_max: cfg.recv_queue_max,
            max_message_size: cfg.max_message_size,
            queue_budget_bytes: cfg.queue_budget_bytes,
            queue_total_bytes: cfg.queue_total_bytes,
        },
    })
}

/// 从 (ptr, len) 拷贝节点名为 UTF-8 `String`。
///
/// `len == 0` → 空串（忽略 ptr）。`len > 0` 且 ptr 为 NULL、或非法 UTF-8、或超上限 → `InvalidArgument`。
///
/// # Safety
/// `ptr` 为 NULL 或指向至少 `len` 字节可读内存。
unsafe fn copy_node_name(ptr: *const c_char, len: u64) -> Result<String, ErrorCode> {
    if len == 0 {
        return Ok(String::new());
    }
    if ptr.is_null() || len > MAX_NODE_NAME_LEN {
        return Err(ErrorCode::InvalidArgument);
    }
    // SAFETY: 调用方保证 ptr 处有 len 字节可读。
    let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| ErrorCode::InvalidArgument)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    fn good_cfg() -> RuntimeConfigC {
        RuntimeConfigC {
            hdr: crate::abi::AbiHeader {
                size: size_of::<RuntimeConfigC>() as u32,
                abi_major: crate::ABI_MAJOR,
                abi_minor: crate::ABI_MINOR,
                reserved0: 0,
                features: 0,
                features_required: 0,
            },
            driver_mode: 1, // Manual
            reserved8: [0; 7],
            node_id: 42,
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

    #[test]
    fn good_config_decodes() {
        let c = good_cfg();
        let r = unsafe { decode(&c) }.unwrap();
        assert_eq!(r.node_id, 42);
        assert_eq!(r.driver_mode, DriverMode::Manual);
    }

    #[test]
    fn null_cfg_is_invalid_argument() {
        assert_eq!(
            unsafe { decode(std::ptr::null()) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
    }

    #[test]
    fn small_hdr_size_is_invalid_argument() {
        let mut c = good_cfg();
        c.hdr.size = 8;
        assert_eq!(
            unsafe { decode(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
    }

    #[test]
    fn wrong_major_is_not_supported() {
        let mut c = good_cfg();
        c.hdr.abi_major = 2;
        assert_eq!(unsafe { decode(&c) }.err(), Some(ErrorCode::NotSupported));
    }

    #[test]
    fn required_features_is_not_supported() {
        let mut c = good_cfg();
        c.hdr.features_required = 1;
        assert_eq!(unsafe { decode(&c) }.err(), Some(ErrorCode::NotSupported));
    }

    #[test]
    fn bad_driver_mode_is_invalid_argument() {
        let mut c = good_cfg();
        c.driver_mode = 9;
        assert_eq!(
            unsafe { decode(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
    }

    #[test]
    fn bad_overflow_is_invalid_argument() {
        let mut c = good_cfg();
        c.default_overflow_policy = 5;
        assert_eq!(
            unsafe { decode(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
    }

    #[test]
    fn node_name_copied() {
        let name = b"svc-node";
        let mut c = good_cfg();
        c.node_name = name.as_ptr() as *const c_char;
        c.node_name_len = name.len() as u64;
        let r = unsafe { decode(&c) }.unwrap();
        assert_eq!(r.node_name, "svc-node");
    }

    #[test]
    fn null_name_with_len_is_invalid_argument() {
        let mut c = good_cfg();
        c.node_name = std::ptr::null();
        c.node_name_len = 5;
        assert_eq!(
            unsafe { decode(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
    }
}
