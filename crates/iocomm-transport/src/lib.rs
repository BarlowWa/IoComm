//! IoComm 传输实现。
//!
//! 职责（架构 §2）：tcp / unix / pipe / inproc 四种传输（udp 为 v1.1）。
//! 依赖 `core`、`net`。Windows 命名管道优先用 `mio::windows::NamedPipe`（M5）。
//!
//! 落地进度：inproc（M1，见 [`inproc`]）；tcp（M2）、unix / pipe（M5）待落地。
//! 命名管道客户端需 `FromRawHandle` 等，届时在具体模块上显式 `#[allow(unsafe_code)]`。
//!
//! [`name_lock`]（[`name_lock::NameLock`]）提供端点名的**跨进程**唯一性锁（FR-1.4 / 架构 §6.4），
//! 与 inproc `listen_addr` 的进程内 `name_table` 是两套独立命名空间。
#![deny(unsafe_code)]

pub mod inproc;
pub mod name_lock;
