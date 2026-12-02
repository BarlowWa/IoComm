//! IoComm 传输实现。
//!
//! 职责（架构 §2）：tcp / unix / pipe / inproc 四种传输（udp 为 v1.1）。
//! 依赖 `core`、`net`。Windows 命名管道优先用 `mio::windows::NamedPipe`（M5）。
//!
//! M0 阶段：仅建立 crate 骨架。各传输在 M1（inproc）、M2（tcp）、M5（unix / pipe）落地。
//! 命名管道客户端需 `FromRawHandle` 等，届时在具体模块上显式 `#[allow(unsafe_code)]`。
#![deny(unsafe_code)]
