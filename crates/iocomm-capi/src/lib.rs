//! IoComm C ABI。
//!
//! 职责（架构 §2）：C ABI，产出 `staticlib` / `cdylib`。依赖 `iocomm`（门面）+ `core`（错误码）。
//! 对外契约是 `include/iocomm/iocomm.h`（C 头为权威，c-abi.md §3）。
//!
//! ## 已导出（28 个）：控制面 + 端点对象层 + 数据面收发（导出 21→28）
//!
//! - **运行时控制面**（10 + 版本/错误串 3）：`runtime_{create,destroy,start,stop,drain,run_once,run_for,wakeup,node_id,node_name}`
//!   + `strerror`、`version_string`、`abi_version`；加 `runtime_reconfigure`（第 11 个 `runtime_*`）——
//!     合计 `runtime_*` 11 + 版本/错误串 3 = **14**。
//!
//! - **端点对象层**（7）：`endpoint_{create,destroy,count,lookup,get,name_state,local_addr}`。
//! - **数据面**（7，2026-12-15 新增）：`iocomm_connect`、`iocomm_conn_send`、`iocomm_endpoint_send`、
//!   `iocomm_conn_recv`、`iocomm_endpoint_recv`、`iocomm_conn_destroy`、`iocomm_message_release`
//!   （inproc 已接线；口径与 PARTIAL 见 `data` 模块文档与 `iocomm.h` 各函数 M1 注释）。
//!
//! 合计 14 + 7 + 7 = **28**。
//!
//! 共用地基：`iocomm_error` 填充、opaque 句柄（`!Send` Runtime 的两平面注册表）、`catch_unwind` 包裹、ABI 头校验。
//!
//! ## 无 panic 穿越（c-abi.md §1）
//!
//! 每个 `#[no_mangle] extern "C"` 入口都在 [`error::catch`]（或 `count` 用的 [`error::catch_u32`]）内：
//! panic → `ICOMM_ERR_INTERNAL`、message 含 `"panic"`（无 err 通道者 panic → 安全默认值）。
//! release `panic = "unwind"` 是 ADR-001 硬约束，保证该承诺成立。
//!
//! ## 端点对象层实现口径（PARTIAL）
//! - **loop-plane 串行**：`endpoint_create/destroy/count` 与 `runtime_reconfigure` 经 `handle::with_loop` 在 loop 面上执行。
//!   非 loop 线程调用者被串行化（**强于**契约、非放宽），仅在「另一线程正处 `run_once` 内」时阻塞等待；`Stopped` 下仍可用。
//!   `reconfigure` 因此为**同步**执行（架构 §3.3 的「异步投递」为骨架期简化）。
//! - **端点句柄**直接复用门面 `HandleTable` 的 `u64`（含 Runtime 标签 + 代际），capi 不设第二套注册表。
//! - **`endpoint_destroy` 不级联关闭连接**（入站成员 / 出站独立队列迁移均门面推迟）；回调内 `WOULD_DEADLOCK` 本批不产生（无回调通路）。
//! - **套接字 / 队列 tunables 接受并忽略**：`endpoint_config` 的 `iface_index`/`queue_limit`/`tcp_nodelay`/`listen_backlog`/`overflow_policy`
//!   与 `tune_config` 的心跳/iface/overflow/discovery/tcp_nodelay/backlog 字段，仅做枚举/保留位校验后接受、**未接线**
//!   （见行内 `TODO(socket-slice)` / `TODO(callback-slice)`）。
//!
//! ## 未覆盖（PARTIAL，调用方勿据本条认为已实现）
//! - `endpoint_set_overflow`/`endpoint_accept`/`endpoint_condition_subscribe`、订阅面（`subscribe`/
//!   `conn_subscribe`/`unsubscribe`、`*_condition_subscribe`）、`*_send_async`/`send_cancel`、
//!   `conn_close_graceful`/`conn_abort`/`conn_retain`/`conn_count`/`conn_get`，以及发现 / 监控全部函数——后续切片
//!   （数据面同步收发 7 个已于 2026-12-15 接线，见上）。
//! - `endpoint_local_addr` 已接线，但 **tcp/unix/pipe 监听端点返回配置的原始 `listen_addr`**（bind 未落地，
//!   端口 0 不做实际替换）——FR-8.12 对该三类的完整语义随 bind 落地。
//! - owned 模式：门面 `Runtime::new` 对 `Owned` 返 `NotSupported`，C 层转发。
//! - `node_id == 0` 自动派生：门面拒 `node_id == 0`（`InvalidArgument`），C 层转发；`state_dir` 不解引用。

#![deny(unsafe_op_in_unsafe_fn)]

/// C ABI 公开类型（`#[repr(C)]`），与 `iocomm.h` 逐字段对齐。集成测试亦经此引用以构造入参/断言布局。
pub mod abi;
mod config;
mod data;
mod endpoint;
mod error;
mod handle;
mod runtime;
mod version;

/// C ABI 版本号（与 `iocomm.h` 的 `ICOMM_ABI_MAJOR` / `ICOMM_ABI_MINOR` 一致，c-abi.md §2）。
pub const ABI_MAJOR: u32 = 1;
pub const ABI_MINOR: u32 = 0;
