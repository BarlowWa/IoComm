//! inproc 传输（进程内，FR-3.5–3.12 / c-abi §5.1b）。
//!
//! inproc 连接**同一进程内的 Runtime**（也允许同一 Runtime 连自己的端点），不走 socket / 管道。
//! 本模块提供其传输层原语：
//!
//! - [`channel`]：**单向有界内存通道**——inproc `Transport::write` 的直接落点（满 `WouldBlock`、
//!   写入成功唤醒接收方 loop、断连可观测）。
//! - [`name_table`]：**进程内 `listen_addr` 名字表**（同进程重名 `ALREADY_EXISTS`，跨进程天然隔离，FR-3.6 / AC-81）。
//!   **端点名**的跨进程唯一性走 [`crate::name_lock`]（架构 §6.4），与 `listen_addr` 是两套独立命名空间。
//! - [`connect`]：listener 名字凭据与**双向连接配对**（出站 / 入站两半）。
//!
//! ## 范围
//!
//! **本模块不含**：`connect` 的名字路由（按 `listen_addr` 查 listener、触发 accept、跨 Runtime 投递）、
//! 端点队列与溢出策略、监控打点——这些属门面层的连接 / 端点对象（随其落地）。本模块只提供可独立测试的
//! 传输原语，`iocomm-transport` 因此**不依赖门面**，可先行验证。

pub mod channel;
pub mod connect;
pub mod name_table;

pub use channel::{channel, Capacity, ChannelReceiver, ChannelSender, RecvOutcome, Waker};
pub use connect::{pair, InboundHalf, InprocListener, OutboundHalf};
pub use name_table::{
    global as global_name_table, validate_inproc_name, InprocNameTable, InprocRegistration,
    MAX_INPROC_NAME_BYTES,
};
