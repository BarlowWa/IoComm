//! IoComm 传输实现。
//!
//! 职责（架构 §2）：tcp / unix / pipe / inproc 四种传输（udp 为 v1.1）。
//! 依赖 `core`、`net`。Windows 命名管道优先用 `mio::windows::NamedPipe`（M5）。
//!
//! 落地进度：inproc（M1，见 [`inproc`]）；tcp（M2）、unix / pipe（M5）待落地。
//! 命名管道客户端需 `FromRawHandle` 等，届时在具体模块上显式 `#[allow(unsafe_code)]`。
#![deny(unsafe_code)]

pub mod inproc;
