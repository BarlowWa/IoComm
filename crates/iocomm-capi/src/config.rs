//! 把 C 配置 `iocomm_runtime_config`（[`RuntimeConfigC`]）解码/校验为门面 [`RuntimeConfig`]。
//!
//! 校验顺序（任一失败即返回对应 [`ErrorCode`]，c-abi.md §3.2.1 / §3.4）：
//! `cfg` NULL → `hdr.size` 过小 → ABI 主版本不符 → 必需能力位不满足 → `driver_mode` 枚举 →
//! `default_overflow_policy` 枚举 → `node_name` 指针/UTF-8 → `RuntimeConfig` 字段。
//!
//! 本批**不解引用** `state_dir` / `log_fn` / `audit_fn`（PARTIAL）；`node_id == 0` 由门面拒绝（转发 `InvalidArgument`）。

use std::ffi::c_char;

use facade::endpoint::{EndpointConfig, MAX_ENDPOINT_NAME_BYTES};
use facade::runtime::{DriverMode, RuntimeConfig, TuneConfig};
use iocomm_core::error::ErrorCode;

use crate::abi::{EndpointConfigC, RuntimeConfigC, SendOptionsC, TuneConfigC};

/// 节点名 / 传输名 / 监听地址的软上限（头文件未规定；设 1 MiB 防误传超大 len 触发越界读）。超出 → `InvalidArgument`。
/// （端点**名**另有更严的 255 B 上限，见 [`MAX_ENDPOINT_NAME_BYTES`]。）
const MAX_STR_LEN: u64 = 1 << 20;

/// `ICOMM_OVERFLOW_*` 的合法范围：`0`（默认 DROP_OLDEST）..=`4`（ERROR）。见 `iocomm.h:545-550`。
const OVERFLOW_MAX: u8 = 4;

/// 端点 / 运行时队列字节预算下限：非 0 须 ≥ 1 KiB（c-abi §5.1 / §6.0）。
const MIN_QUEUE_BYTES: u64 = 1024;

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
    let node_name = unsafe { decode_str(cfg.node_name, cfg.node_name_len)? };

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

/// 从 (ptr, len) 拷贝字符串为 UTF-8 `String`（≤ [`MAX_STR_LEN`] 字节）。
///
/// `len == 0` → 空串（忽略 ptr）。`len > MAX_STR_LEN`、或 `len > 0` 且 ptr 为 NULL、
/// 或非法 UTF-8 → `InvalidArgument`。
///
/// # Safety
/// `ptr` 为 NULL 或指向至少 `len` 字节可读内存。
pub(crate) unsafe fn decode_str(ptr: *const c_char, len: u64) -> Result<String, ErrorCode> {
    if len == 0 {
        return Ok(String::new());
    }
    if ptr.is_null() || len > MAX_STR_LEN {
        return Err(ErrorCode::InvalidArgument);
    }
    // SAFETY: 调用方保证 ptr 处有 len 字节可读。
    let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| ErrorCode::InvalidArgument)
}

/// 同 [`decode_str`]，但空串折算为 `None`（对齐 c-abi「NULL 与 `len==0` 都算未给」）。
///
/// # Safety
/// 同 [`decode_str`]。
unsafe fn decode_str_opt(ptr: *const c_char, len: u64) -> Result<Option<String>, ErrorCode> {
    // SAFETY: 透传。
    let s = unsafe { decode_str(ptr, len)? };
    Ok(if s.is_empty() { None } else { Some(s) })
}

/// 解码并校验 C 端点配置为门面 [`EndpointConfig`]。
///
/// 校验顺序（c-abi §3.3 / §3.4 / §5.1）：`cfg` NULL → `hdr.size` 过小 → ABI 主版本不符 →
/// 必需能力位不满足 → `flags` 保留位 → `publish_local` / `tcp_nodelay` / `overflow_policy` 枚举 →
/// `name`（≤255 B）/ `listen_transport` / `listen_addr` 字符串 → `queue_budget_bytes`。
///
/// 名字内格式（无 NUL / 无空 `/` 段）、`listen_transport`/`listen_addr` 四格组合、`publish_local`+inproc
/// 由门面 `Endpoint::from_config` 兜底（此处不重复实现，避免两套口径漂移）。
/// `iface_index` / `queue_limit` / `tcp_nodelay` / `listen_backlog` / `overflow_policy` 校验后**接受并忽略**
/// （门面 `EndpointConfig` 不收）。
///
/// # Safety
/// `cfg` 为 NULL，或指向一个按头文件布局、**完整** `EndpointConfigC` 大小可读的内存（实现整体读取结构体后再校验
/// `hdr`；调用方须保证整个结构体可读，不可只保证 `hdr.size` 字节）。
pub unsafe fn decode_endpoint(cfg: *const EndpointConfigC) -> Result<EndpointConfig, ErrorCode> {
    if cfg.is_null() {
        return Err(ErrorCode::InvalidArgument);
    }
    // SAFETY: 调用方保证 cfg 指向有效 EndpointConfigC。
    let cfg = unsafe { &*cfg };

    if cfg.hdr.size < std::mem::size_of::<EndpointConfigC>() as u32 {
        return Err(ErrorCode::InvalidArgument);
    }
    if cfg.hdr.abi_major != crate::ABI_MAJOR {
        return Err(ErrorCode::NotSupported);
    }
    if cfg.hdr.features_required != 0 {
        return Err(ErrorCode::NotSupported);
    }
    // v1 保留字段：任何非 0 位拒（§3.3）。
    if cfg.flags != 0 {
        return Err(ErrorCode::InvalidArgument);
    }
    // publish_local 是布尔：>1 非法（§3.3 枚举）。
    if cfg.publish_local > 1 {
        return Err(ErrorCode::InvalidArgument);
    }
    // tcp_nodelay 三态：0/1/2（§3.3）。
    // TODO(socket-slice): 套接字参数当前接受并忽略；socket 落地时必须接线或显式 NotSupported。
    if cfg.tcp_nodelay > 2 {
        return Err(ErrorCode::InvalidArgument);
    }
    // overflow_policy：0..=4。
    // TODO(socket-slice): 端点级溢出策略当前接受并忽略；队列子系统落地后接线或显式 NotSupported。
    if cfg.overflow_policy > OVERFLOW_MAX {
        return Err(ErrorCode::InvalidArgument);
    }

    // name：≤255 B 直接拒（既守 §5.1a 上限，又防超大 len 越界读）；其余格式交门面。
    if cfg.name_len > MAX_ENDPOINT_NAME_BYTES as u64 {
        return Err(ErrorCode::InvalidArgument);
    }
    // SAFETY: 调用方保证指针/长度有效。
    let name = unsafe { decode_str(cfg.name, cfg.name_len)? };
    // SAFETY: 同上。
    let listen_transport =
        unsafe { decode_str_opt(cfg.listen_transport, cfg.listen_transport_len)? };
    // SAFETY: 同上。
    let listen_addr = unsafe { decode_str_opt(cfg.listen_addr, cfg.listen_addr_len)? };

    // 队列字节预算：非 0 且 < 1 KiB → InvalidArgument（门面亦校验一次，幂等）。
    if cfg.queue_budget_bytes != 0 && cfg.queue_budget_bytes < MIN_QUEUE_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }

    // EndpointConfig 是 #[non_exhaustive]：外部 crate 不能用任何结构体字面量（含 ..Default）——
    // 须 Default::default() 后逐字段赋值。
    let mut ep = EndpointConfig::default();
    ep.name = name;
    ep.listen_transport = listen_transport;
    ep.listen_addr = listen_addr;
    ep.queue_budget_bytes = cfg.queue_budget_bytes;
    ep.publish_local = cfg.publish_local != 0;
    Ok(ep)
}

/// 解码并校验 C 热重配置为门面 [`TuneConfig`]（仅取门面支持的 5 个字段）。
///
/// 校验顺序：`cfg` NULL → `hdr.size` 过小 → ABI 主版本不符 → 必需能力位不满足 →
/// `overflow_policy` / `tcp_nodelay` 枚举。范围校验（`max_message_size` 56 B–1 GiB、`queue_*`≥1KiB）
/// 由门面 `validate_tune` 兜底（capi 不重复；避免两套阈值漂移）。
///
/// 门面不支持的字段（`heartbeat_*` / `iface_index` / `discovery_*` / `tcp_nodelay` / `listen_backlog`）
/// **枚举校验后接受并忽略**。
///
/// # Safety
/// `cfg` 为 NULL，或指向一个按头文件布局、**完整** `TuneConfigC` 大小可读的内存（实现整体读取结构体后再校验
/// `hdr`；调用方须保证整个结构体可读，不可只保证 `hdr.size` 字节）。
pub unsafe fn decode_tune(cfg: *const TuneConfigC) -> Result<TuneConfig, ErrorCode> {
    if cfg.is_null() {
        return Err(ErrorCode::InvalidArgument);
    }
    // SAFETY: 调用方保证 cfg 指向有效 TuneConfigC。
    let cfg = unsafe { &*cfg };

    if cfg.hdr.size < std::mem::size_of::<TuneConfigC>() as u32 {
        return Err(ErrorCode::InvalidArgument);
    }
    if cfg.hdr.abi_major != crate::ABI_MAJOR {
        return Err(ErrorCode::NotSupported);
    }
    if cfg.hdr.features_required != 0 {
        return Err(ErrorCode::NotSupported);
    }
    // TODO(socket-slice): 全局 overflow / tcp_nodelay 当前接受并忽略；socket 子系统落地后接线。
    if cfg.overflow_policy > OVERFLOW_MAX {
        return Err(ErrorCode::InvalidArgument);
    }
    if cfg.tcp_nodelay > 2 {
        return Err(ErrorCode::InvalidArgument);
    }

    Ok(TuneConfig {
        send_queue_max: cfg.send_queue_max,
        recv_queue_max: cfg.recv_queue_max,
        max_message_size: cfg.max_message_size,
        queue_budget_bytes: cfg.queue_budget_bytes,
        queue_total_bytes: cfg.queue_total_bytes,
    })
}

/// 已解码的 `iocomm_send_options`：同步路径只关心 `CLOSE_AFTER` 与 `correlation_id`
/// （`queue_timeout_ms` 同步忽略、`reserved8` 不校验）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendFlags {
    pub close_after: bool,
    pub correlation_id: u64,
}

/// `ICOMM_SEND_CLOSE_AFTER`（`iocomm.h:575`）。
const SEND_CLOSE_AFTER: u8 = 0x01;

/// 解码并校验 C 发送选项（`iocomm_send_options`）。
///
/// 校验顺序（c-abi §3.4 / §3.2.1）：`opt` NULL → `hdr.size` 过小 → ABI 主版本不符 →
/// 必需能力位不满足 → `flags` 未定义位。`queue_timeout_ms` 同步路径忽略。
///
/// # Safety
/// `opt` 为 NULL，或指向一个按头文件布局、**完整** `SendOptionsC` 大小可读的内存
/// （实现整体读取结构体后再校验 `hdr`）。
pub unsafe fn decode_send_options(opt: *const SendOptionsC) -> Result<SendFlags, ErrorCode> {
    if opt.is_null() {
        return Err(ErrorCode::InvalidArgument);
    }
    // SAFETY: 调用方保证 opt 指向有效 SendOptionsC。
    let opt = unsafe { &*opt };

    if opt.hdr.size < std::mem::size_of::<SendOptionsC>() as u32 {
        return Err(ErrorCode::InvalidArgument);
    }
    if opt.hdr.abi_major != crate::ABI_MAJOR {
        return Err(ErrorCode::NotSupported);
    }
    if opt.hdr.features_required != 0 {
        return Err(ErrorCode::NotSupported);
    }
    // 只有 CLOSE_AFTER 一位已定义；其余位 → InvalidArgument（§3.3 枚举/保留位）。
    if opt.flags & !SEND_CLOSE_AFTER != 0 {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(SendFlags {
        close_after: opt.flags & SEND_CLOSE_AFTER != 0,
        correlation_id: opt.correlation_id,
    })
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

    // ── decode_endpoint ──

    fn good_ep() -> EndpointConfigC {
        EndpointConfigC {
            hdr: crate::abi::AbiHeader {
                size: size_of::<EndpointConfigC>() as u32,
                abi_major: crate::ABI_MAJOR,
                abi_minor: crate::ABI_MINOR,
                reserved0: 0,
                features: 0,
                features_required: 0,
            },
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

    fn ep_with_name(c: &mut EndpointConfigC, s: &[u8]) {
        c.name = s.as_ptr() as *const c_char;
        c.name_len = s.len() as u64;
    }

    #[test]
    fn ep_decode_happy_outbound() {
        let mut c = good_ep();
        ep_with_name(&mut c, b"ep");
        let e = unsafe { decode_endpoint(&c) }.unwrap();
        assert_eq!(e.name, "ep");
        assert_eq!(e.listen_transport, None);
        assert_eq!(e.listen_addr, None);
        assert!(!e.publish_local);
    }

    #[test]
    fn ep_decode_null_cfg() {
        assert_eq!(
            unsafe { decode_endpoint(std::ptr::null()) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
    }

    #[test]
    fn ep_decode_reserved_and_enum_fields() {
        let mut c = good_ep();
        c.flags = 1;
        assert_eq!(
            unsafe { decode_endpoint(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
        let mut c = good_ep();
        c.publish_local = 2;
        assert_eq!(
            unsafe { decode_endpoint(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
        let mut c = good_ep();
        c.tcp_nodelay = 3;
        assert_eq!(
            unsafe { decode_endpoint(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
        let mut c = good_ep();
        c.overflow_policy = 5;
        assert_eq!(
            unsafe { decode_endpoint(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
    }

    #[test]
    fn ep_decode_name_too_long() {
        let mut c = good_ep();
        // 只设 len 超限（不解引用 ptr）——在读取前即被拒。
        c.name_len = MAX_ENDPOINT_NAME_BYTES as u64 + 1;
        assert_eq!(
            unsafe { decode_endpoint(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
    }

    #[test]
    fn ep_decode_queue_budget_boundary() {
        let mut c = good_ep();
        c.queue_budget_bytes = 1023;
        assert_eq!(
            unsafe { decode_endpoint(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
        let mut c = good_ep();
        c.queue_budget_bytes = 1024;
        assert!(unsafe { decode_endpoint(&c) }.is_ok());
    }

    #[test]
    fn ep_decode_bad_major_not_supported() {
        let mut c = good_ep();
        c.hdr.abi_major = 2;
        assert_eq!(
            unsafe { decode_endpoint(&c) }.err(),
            Some(ErrorCode::NotSupported)
        );
    }

    // ── decode_tune ──

    fn good_tune() -> TuneConfigC {
        TuneConfigC {
            hdr: crate::abi::AbiHeader {
                size: size_of::<TuneConfigC>() as u32,
                abi_major: crate::ABI_MAJOR,
                abi_minor: crate::ABI_MINOR,
                reserved0: 0,
                features: 0,
                features_required: 0,
            },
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

    #[test]
    fn tune_decode_takes_five_fields() {
        let mut c = good_tune();
        c.send_queue_max = 2048;
        c.max_message_size = 2 << 20;
        c.heartbeat_ms = 5000; // 门面不收，校验后忽略。
        let t = unsafe { decode_tune(&c) }.unwrap();
        assert_eq!(t.send_queue_max, 2048);
        assert_eq!(t.max_message_size, 2 << 20);
    }

    #[test]
    fn tune_decode_rejects_bad_enums() {
        let mut c = good_tune();
        c.overflow_policy = 5;
        assert_eq!(
            unsafe { decode_tune(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
        let mut c = good_tune();
        c.tcp_nodelay = 3;
        assert_eq!(
            unsafe { decode_tune(&c) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
    }

    #[test]
    fn tune_decode_null_and_bad_major() {
        assert_eq!(
            unsafe { decode_tune(std::ptr::null()) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
        let mut c = good_tune();
        c.hdr.abi_major = 2;
        assert_eq!(
            unsafe { decode_tune(&c) }.err(),
            Some(ErrorCode::NotSupported)
        );
    }

    // ── decode_send_options ──

    fn good_opts() -> SendOptionsC {
        SendOptionsC {
            hdr: crate::abi::AbiHeader {
                size: size_of::<SendOptionsC>() as u32,
                abi_major: crate::ABI_MAJOR,
                abi_minor: crate::ABI_MINOR,
                reserved0: 0,
                features: 0,
                features_required: 0,
            },
            flags: 0,
            reserved8: [0; 7],
            correlation_id: 0,
            queue_timeout_ms: 0,
        }
    }

    #[test]
    fn send_options_decode_happy_and_flags() {
        let mut o = good_opts();
        o.correlation_id = 0x1234;
        let f = unsafe { decode_send_options(&o) }.unwrap();
        assert_eq!(
            f,
            SendFlags {
                close_after: false,
                correlation_id: 0x1234
            }
        );
        let mut o = good_opts();
        o.flags = 0x01;
        let f = unsafe { decode_send_options(&o) }.unwrap();
        assert!(f.close_after);
        // queue_timeout_ms 同步忽略（任意值不影响结果）。
        let mut o = good_opts();
        o.queue_timeout_ms = 9999;
        assert!(unsafe { decode_send_options(&o) }.is_ok());
    }

    #[test]
    fn send_options_decode_rejects_bad_inputs() {
        assert_eq!(
            unsafe { decode_send_options(std::ptr::null()) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
        let mut o = good_opts();
        o.hdr.size = 8;
        assert_eq!(
            unsafe { decode_send_options(&o) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
        let mut o = good_opts();
        o.hdr.abi_major = 2;
        assert_eq!(
            unsafe { decode_send_options(&o) }.err(),
            Some(ErrorCode::NotSupported)
        );
        let mut o = good_opts();
        o.hdr.features_required = 1;
        assert_eq!(
            unsafe { decode_send_options(&o) }.err(),
            Some(ErrorCode::NotSupported)
        );
        let mut o = good_opts();
        o.flags = 0x02;
        assert_eq!(
            unsafe { decode_send_options(&o) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
        let mut o = good_opts();
        o.flags = 0x03; // 已定义位 + 未定义位 → 仍拒。
        assert_eq!(
            unsafe { decode_send_options(&o) }.err(),
            Some(ErrorCode::InvalidArgument)
        );
    }
}
