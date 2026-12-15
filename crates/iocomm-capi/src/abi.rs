//! C ABI 公开类型（`#[repr(C)]`），与 `include/iocomm/iocomm.h` 逐字段对齐。
//!
//! 本模块只有**类型定义**，不含逻辑。每个结构与头文件的字段顺序 / 类型 / 尺寸必须一致——
//! [`tests`] 下的 `size_of` / `offset_of` 断言是防止静默布局漂移的机器护栏（c-abi.md §3.4
//! 「生产者看到的 sizeof」是版本协商的基准）。
//!
//! 不含泛型、无 trait 实现；`unsafe` 不在此处（类型本身无需 unsafe）。

use std::ffi::{c_char, c_void};

/// 版本 + 尺寸协商头（`iocomm.h:67-74`）。所有调用方→库的公开结构体首字段。
///
/// 32 字节：`size`(4)+`abi_major`(4)+`abi_minor`(4)+`reserved0`(4)+`features`(8)+`features_required`(8)。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AbiHeader {
    /// 生产者看到的 `sizeof(该结构体)`。
    pub size: u32,
    pub abi_major: u32,
    pub abi_minor: u32,
    pub reserved0: u32,
    /// 我支持的能力位。
    pub features: u64,
    /// 我要求对端必须懂的位（不满足则拒绝）。
    pub features_required: u64,
}

impl AbiHeader {
    /// 库侧 v1 ABI 头（`iocomm_abi_version` 返回）：`size` = 本结构尺寸，版本取 crate 常量。
    pub const fn v1() -> Self {
        Self {
            size: std::mem::size_of::<AbiHeader>() as u32,
            abi_major: crate::ABI_MAJOR,
            abi_minor: crate::ABI_MINOR,
            reserved0: 0,
            features: 0,
            features_required: 0,
        }
    }
}

/// 错误详情（`iocomm.h:114-118`）。固定缓冲，库写、调用方读，调用方无需释放。
///
/// 264 字节：`size`(4)+`code`(4)+`message[256]`。§3.1：仅非 OK 时库完整填充；`err==NULL` 允许（不写）。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AbiError {
    /// 库写入 `sizeof(AbiError)`；调用方无需预置，库不读取此字段。
    pub size: u32,
    /// `ICOMM_ERR_*`（= [`iocomm_core::error::ErrorCode`] 的 i32 值）。
    pub code: i32,
    /// UTF-8、NUL 结尾（截断到 255 B + NUL）。
    pub message: [c_char; 256],
}

/// 日志回调（`iocomm.h:203`）：`void fn(void* user, int32_t level, const char* msg, uint64_t len)`。
pub type LogFn = unsafe extern "C" fn(user: *mut c_void, level: i32, msg: *const c_char, len: u64);

/// 审计回调（`iocomm.h:156`）。参数 `iocomm_audit_record*` 本批不解引用，用 `*const c_void` 占位同宽。
/// （v1.1 才用；本批仅接受并忽略。）
pub type AuditFn = unsafe extern "C" fn(user: *mut c_void, rec: *const c_void);

/// 创建期 Runtime 配置（`iocomm.h:165-216`）。首字段 `hdr`。
///
/// 本批解码子集：`hdr` / `driver_mode` / `node_id` / `node_name`(+len) / 四个队列 + max_message_size /
/// `default_overflow_policy` / `queue_budget_bytes` / `queue_total_bytes`。
/// `state_dir` / `monitor_budget_bytes` / `log_fn` / `log_user` / `audit_fn` / `audit_user` **只读取、不解引用**（PARTIAL）。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RuntimeConfigC {
    pub hdr: AbiHeader,
    pub driver_mode: u8,
    pub reserved8: [u8; 7],
    pub node_id: u64,
    /// 自动 node_id 的落盘目录（本批不解引用；`node_id != 0` 时忽略）。
    pub state_dir: *const c_char,
    pub state_dir_len: u64,
    pub node_name: *const c_char,
    pub node_name_len: u64,
    pub send_queue_max: u32,
    pub recv_queue_max: u32,
    pub max_message_size: u32,
    pub max_handles: u32,
    pub default_overflow_policy: u8,
    pub reserved1: [u8; 7],
    pub monitor_budget_bytes: u64,
    pub log_fn: Option<LogFn>,
    pub log_user: *mut c_void,
    pub audit_fn: Option<AuditFn>,
    pub audit_user: *mut c_void,
    pub queue_budget_bytes: u64,
    pub queue_total_bytes: u64,
}

/// 端点创建配置（`iocomm.h:335-365`，`iocomm_endpoint_config`）。首字段 `hdr`。
///
/// 本批解码子集：`hdr` / `name`(+len) / `listen_transport`(+len) / `listen_addr`(+len) /
/// `flags` / `queue_limit` / `iface_index` / `overflow_policy` / `publish_local` /
/// `tcp_nodelay` / `listen_backlog` / `queue_budget_bytes`。
/// `flags` / `publish_local` / `overflow_policy` / `tcp_nodelay` 做枚举/保留位校验；
/// `iface_index` / `queue_limit` / `tcp_nodelay` / `listen_backlog` / `overflow_policy`
/// 校验后**接受并忽略**（门面 `EndpointConfig` 不收——队列 / 套接字子系统未落地，见 crate 文档 PARTIAL）。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct EndpointConfigC {
    pub hdr: AbiHeader,
    /// 端点名（§5.1a）：UTF-8 1–255 B、无 NUL、`/` 分层无空段。
    pub name: *const c_char,
    pub name_len: u64,
    /// 监听传输名（`"tcp"` / `"unix"` / `"pipe"` / `"inproc"`）；两者皆空 = 纯出站端点。
    pub listen_transport: *const c_char,
    pub listen_transport_len: u64,
    pub listen_addr: *const c_char,
    pub listen_addr_len: u64,
    /// v1 保留字段，无已定义位；任何非 0 位 → `INVALID_ARGUMENT`。
    pub flags: u32,
    /// `0` = 用 runtime 默认（门面不收、接受忽略）。
    pub queue_limit: u32,
    pub iface_index: u32,
    /// `ICOMM_OVERFLOW_*`（`0..=4`），`0` = 用 runtime 默认。
    pub overflow_policy: u8,
    /// `1` = 同时发布到本机注册表；`publish_local` + `"inproc"` → `INVALID_ARGUMENT`。
    pub publish_local: u8,
    pub reserved8: [u8; 2],
    /// `0` = 默认（开）/ `1` = 开 / `2` = 关；非 0/1/2 → `INVALID_ARGUMENT`。
    pub tcp_nodelay: u8,
    pub reserved9: [u8; 5],
    pub listen_backlog: u16,
    /// 端点队列字节预算：`0` = 用 runtime 值；非 0 且 < 1 KiB → `INVALID_ARGUMENT`。
    pub queue_budget_bytes: u64,
}

/// 运行时热重配置（`iocomm.h:256-284`，`iocomm_tune_config`）。首字段 `hdr`。
///
/// 门面 [`TuneConfig`] 只收 5 个字段（`send_queue_max` / `recv_queue_max` / `max_message_size` /
/// `queue_budget_bytes` / `queue_total_bytes`）；其余字段（心跳 / iface / overflow / discovery /
/// tcp_nodelay / backlog）**做枚举校验后接受并忽略**（未接线，见 crate 文档 PARTIAL）。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TuneConfigC {
    pub hdr: AbiHeader,
    /// `0` = 保持当前值。
    pub send_queue_max: u32,
    pub recv_queue_max: u32,
    pub max_message_size: u32,
    pub heartbeat_ms: u64,
    pub heartbeat_miss_limit: u64,
    pub iface_index: u32,
    /// `ICOMM_OVERFLOW_*`（`0..=4`），`0` = 保持。
    pub overflow_policy: u8,
    pub reserved8: [u8; 3],
    pub discovery_heartbeat_ms: u64,
    pub discovery_lease_ms: u64,
    pub tcp_nodelay: u8,
    pub reserved9: [u8; 5],
    pub listen_backlog: u16,
    pub queue_budget_bytes: u64,
    pub queue_total_bytes: u64,
}

/// 字节切片（`iocomm.h:61-64`，`iocomm_slice`）。`len == 0` 为空消息（`data` 可为 NULL）。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SliceC {
    pub data: *const u8,
    pub len: u64,
}

/// 发送选项（`iocomm.h:559-567`，`iocomm_send_options`）。首字段 `hdr`。
///
/// `flags` 仅 `ICOMM_SEND_CLOSE_AFTER = 0x01` 已定义（未定义位 → `INVALID_ARGUMENT`）；
/// `queue_timeout_ms` 仅异步用，同步路径忽略。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SendOptionsC {
    pub hdr: AbiHeader,
    pub flags: u8,
    pub reserved8: [u8; 7],
    pub correlation_id: u64,
    pub queue_timeout_ms: u64,
}

/// 接收到的消息（`iocomm.h:625-639`，`iocomm_message`，**冻结布局**）。
///
/// 72 字节：与 `ci/abi-freeze-baseline.json` 的字段序一致（`payload@8`、`from@24`、`source_node@32`、
/// `sequence@40`、`timestamp_ns@48`、`correlation_id@56`、`clock_synced@64`、`reserved1@65`）。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MessageC {
    pub size: u32,
    pub reserved0: u32,
    pub payload: SliceC,
    pub from: u64,
    pub source_node: u64,
    pub sequence: u64,
    pub timestamp_ns: u64,
    pub correlation_id: u64,
    pub clock_synced: u8,
    pub reserved1: [u8; 7],
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{size_of, MaybeUninit};

    /// 全零是 POD 结构的合法值（整数 0 / 空指针 / `Option<fn>` 的 None = 空指针）。
    fn zeroed<T>() -> T {
        // SAFETY: 这些类型的所有位模式都合法。
        unsafe { MaybeUninit::<T>::zeroed().assume_init() }
    }

    /// 字段相对结构体基址的字节偏移（用 `addr_of!`，避免依赖 1.77 才有的 `offset_of!`，尊重 MSRV 1.70）。
    fn offset<T>(base: &T, field: *const ()) -> usize {
        field as usize - (base as *const T as usize)
    }

    #[test]
    fn abi_header_layout() {
        assert_eq!(size_of::<AbiHeader>(), 32);
        let h = zeroed::<AbiHeader>();
        let b = &h as *const _;
        assert_eq!(offset(&h, std::ptr::addr_of!(h.size).cast()), 0);
        assert_eq!(offset(&h, std::ptr::addr_of!(h.features).cast()), 16);
        assert_eq!(
            offset(&h, std::ptr::addr_of!(h.features_required).cast()),
            24
        );
        let _ = b;
    }

    #[test]
    fn abi_header_v1_matches_consts() {
        let h = AbiHeader::v1();
        assert_eq!(h.size, 32);
        assert_eq!(h.abi_major, crate::ABI_MAJOR);
        assert_eq!(h.abi_minor, crate::ABI_MINOR);
        assert_eq!(h.features_required, 0);
    }

    #[test]
    fn abi_error_layout() {
        // uint32_t size + int32_t code + char message[256] = 264，无填充。
        assert_eq!(size_of::<AbiError>(), 264);
        let e = zeroed::<AbiError>();
        assert_eq!(offset(&e, std::ptr::addr_of!(e.code).cast()), 4);
        assert_eq!(offset(&e, std::ptr::addr_of!(e.message).cast()), 8);
    }

    #[test]
    fn runtime_config_layout_head() {
        // 首字段 hdr 必在偏移 0（版本协商依赖）。
        let c = zeroed::<RuntimeConfigC>();
        assert_eq!(offset(&c, std::ptr::addr_of!(c.hdr).cast()), 0);
        // driver_mode 紧随 hdr（偏移 32）。
        assert_eq!(offset(&c, std::ptr::addr_of!(c.driver_mode).cast()), 32);
        // node_id 因 reserved8[7] 对齐到偏移 40。
        assert_eq!(offset(&c, std::ptr::addr_of!(c.node_id).cast()), 40);
    }

    #[test]
    fn runtime_config_total_size() {
        // 总尺寸锁定（64 位平台）：头 32 + driver/reserved8 8 + node_id 8 + state_dir*2 16 + node_name*2 16
        // + 四个 u32 16 + overflow/reserved1 8 + monitor_budget 8 + log_fn/user 16 + audit_fn/user 16
        // + queue_budget/total 16 = 160。
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<RuntimeConfigC>(), 160);
        let c = zeroed::<RuntimeConfigC>();
        // state_dir 在偏移 48（头 32 + driver_mode 1 + reserved8 7 + node_id 8）。
        assert_eq!(offset(&c, std::ptr::addr_of!(c.state_dir).cast()), 48);
        // 末字段 queue_total_bytes 在 152。
        assert_eq!(
            offset(&c, std::ptr::addr_of!(c.queue_total_bytes).cast()),
            152
        );
    }

    #[test]
    fn runtime_config_ptr_fields_are_thin() {
        // 指针字段不得含 fat pointer（C ABI 只传瘦指针；Option<fn> 的 None 用 null 表示）。
        assert_eq!(size_of::<Option<LogFn>>(), size_of::<*const ()>());
        assert_eq!(size_of::<Option<AuditFn>>(), size_of::<*const ()>());
    }

    #[test]
    fn endpoint_config_layout() {
        // 首字段 hdr 必在偏移 0。
        let c = zeroed::<EndpointConfigC>();
        assert_eq!(offset(&c, std::ptr::addr_of!(c.hdr).cast()), 0);
        // 锁定关键字段偏移（64 位）；其余由总尺寸断言兜住。
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(offset(&c, std::ptr::addr_of!(c.name).cast()), 32);
            assert_eq!(offset(&c, std::ptr::addr_of!(c.name_len).cast()), 40);
            assert_eq!(offset(&c, std::ptr::addr_of!(c.flags).cast()), 80);
            assert_eq!(offset(&c, std::ptr::addr_of!(c.overflow_policy).cast()), 92);
            assert_eq!(offset(&c, std::ptr::addr_of!(c.tcp_nodelay).cast()), 96);
            assert_eq!(offset(&c, std::ptr::addr_of!(c.listen_backlog).cast()), 102);
            assert_eq!(
                offset(&c, std::ptr::addr_of!(c.queue_budget_bytes).cast()),
                104
            );
            assert_eq!(size_of::<EndpointConfigC>(), 112);
        }
    }

    #[test]
    fn slice_layout() {
        let s = zeroed::<SliceC>();
        assert_eq!(offset(&s, std::ptr::addr_of!(s.data).cast()), 0);
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(offset(&s, std::ptr::addr_of!(s.len).cast()), 8);
            assert_eq!(size_of::<SliceC>(), 16);
        }
    }

    #[test]
    fn send_options_layout() {
        let o = zeroed::<SendOptionsC>();
        assert_eq!(offset(&o, std::ptr::addr_of!(o.hdr).cast()), 0);
        assert_eq!(offset(&o, std::ptr::addr_of!(o.flags).cast()), 32);
        assert_eq!(offset(&o, std::ptr::addr_of!(o.reserved8).cast()), 33);
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(offset(&o, std::ptr::addr_of!(o.correlation_id).cast()), 40);
            assert_eq!(
                offset(&o, std::ptr::addr_of!(o.queue_timeout_ms).cast()),
                48
            );
            assert_eq!(size_of::<SendOptionsC>(), 56);
        }
    }

    #[test]
    fn message_layout_matches_frozen_baseline() {
        // 与 include/iocomm/iocomm.h:625-639 及 ci/abi-freeze-baseline.json 字段序一致（72 B，冻结）。
        let m = zeroed::<MessageC>();
        assert_eq!(offset(&m, std::ptr::addr_of!(m.size).cast()), 0);
        assert_eq!(offset(&m, std::ptr::addr_of!(m.reserved0).cast()), 4);
        assert_eq!(offset(&m, std::ptr::addr_of!(m.payload).cast()), 8);
        assert_eq!(offset(&m, std::ptr::addr_of!(m.from).cast()), 24);
        assert_eq!(offset(&m, std::ptr::addr_of!(m.source_node).cast()), 32);
        assert_eq!(offset(&m, std::ptr::addr_of!(m.sequence).cast()), 40);
        assert_eq!(offset(&m, std::ptr::addr_of!(m.timestamp_ns).cast()), 48);
        assert_eq!(offset(&m, std::ptr::addr_of!(m.correlation_id).cast()), 56);
        assert_eq!(offset(&m, std::ptr::addr_of!(m.clock_synced).cast()), 64);
        assert_eq!(offset(&m, std::ptr::addr_of!(m.reserved1).cast()), 65);
        assert_eq!(size_of::<MessageC>(), 72);
    }

    #[test]
    fn tune_config_layout() {
        let c = zeroed::<TuneConfigC>();
        assert_eq!(offset(&c, std::ptr::addr_of!(c.hdr).cast()), 0);
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(
                offset(&c, std::ptr::addr_of!(c.max_message_size).cast()),
                40
            );
            assert_eq!(offset(&c, std::ptr::addr_of!(c.heartbeat_ms).cast()), 48);
            assert_eq!(offset(&c, std::ptr::addr_of!(c.iface_index).cast()), 64);
            assert_eq!(offset(&c, std::ptr::addr_of!(c.overflow_policy).cast()), 68);
            assert_eq!(offset(&c, std::ptr::addr_of!(c.tcp_nodelay).cast()), 88);
            assert_eq!(offset(&c, std::ptr::addr_of!(c.listen_backlog).cast()), 94);
            assert_eq!(
                offset(&c, std::ptr::addr_of!(c.queue_total_bytes).cast()),
                104
            );
            assert_eq!(size_of::<TuneConfigC>(), 112);
        }
    }
}
