//! IoComm 门面。
//!
//! 职责（架构 §2）：门面、会话、同步壳、事件分发、远端寻址与连接管理。
//! 依赖下方全部域 crate（core / net / transport / discovery / monitor）。
//!
//! M0 阶段：仅建立 crate 骨架。门面在 M1 起随 inproc 闭环逐步落地。
#![deny(unsafe_code)]

pub mod endpoint;
mod inproc_route;
pub mod runtime;
