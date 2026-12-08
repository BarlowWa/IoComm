//! IoComm C ABI。
//!
//! 职责（架构 §2）：C ABI，产出 `staticlib` / `cdylib`。依赖 `iocomm`（门面）+ `core`（错误码）。
//! 对外契约是 `include/iocomm/iocomm.h`（C 头为权威，c-abi.md §3）。
//!
//! ## 本批：运行时控制面骨架（M1 首批）
//!
//! 导出 13 个 `iocomm_*` 符号：`runtime_{create,destroy,start,stop,drain,run_once,run_for,wakeup,node_id,node_name}`、
//! `strerror`、`version_string`、`abi_version`。建立后续所有 ABI 共用的地基：`iocomm_error` 填充、opaque 句柄
//! （`!Send` Runtime 的两平面注册表）、`catch_unwind` 包裹、ABI 头校验。
//!
//! ## 无 panic 穿越（c-abi.md §1）
//!
//! 每个 `#[no_mangle] extern "C"` 入口都在 [`error::catch`] 内：panic → `ICOMM_ERR_INTERNAL`、message 含 `"panic"`。
//! `destroy`/`strerror`/`version_string`/`abi_version` 无 `err` 通道，仍经 `catch` 包裹（捕获后仅丢弃 panic）。
//! release `panic = "unwind"` 是 ADR-001 硬约束，保证该承诺成立。
//!
//! ## 未覆盖（PARTIAL，调用方勿据本条认为已实现）
//! - `iocomm_runtime_reconfigure` 与端点 / 连接 / 收发 / 订阅 / 发现 / 监控全部函数——后续切片。
//! - owned 模式：门面 `Runtime::new` 对 `Owned` 返 `NotSupported`，C 层转发。
//! - `node_id == 0` 自动派生：门面拒 `node_id == 0`（`InvalidArgument`），C 层转发；`state_dir` 不解引用。
//! - `monitor_budget_bytes` / `log_fn` / `audit_fn` / `default_overflow_policy` 仅读取（overflow 做枚举校验），不接线。

#![deny(unsafe_op_in_unsafe_fn)]

/// C ABI 公开类型（`#[repr(C)]`），与 `iocomm.h` 逐字段对齐。集成测试亦经此引用以构造入参/断言布局。
pub mod abi;
mod config;
mod error;
mod handle;
mod runtime;
mod version;

/// C ABI 版本号（与 `iocomm.h` 的 `ICOMM_ABI_MAJOR` / `ICOMM_ABI_MINOR` 一致，c-abi.md §2）。
pub const ABI_MAJOR: u32 = 1;
pub const ABI_MINOR: u32 = 0;
