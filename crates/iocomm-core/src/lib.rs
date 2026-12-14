//! IoComm 核心。
//!
//! 职责（架构 §2）：事件循环（mio）· 计时器 · 缓冲 · 句柄表 · 错误码。
//! **另持共享消息信封类型** [`message::Message`]（门面 + transport 共用；非线格式帧，无网络语义）。
//! **本 crate 不依赖任何域 crate**（依赖方向单向向下，架构 §2）。
//!
//! M0 阶段：crate 骨架与错误码唯一内部定义。
//! M1 阶段：落地句柄表（§5.1）。事件循环 / 计时器 / 缓冲后续补。

#![deny(unsafe_code)]

pub mod clock;
pub mod error;
pub mod event_loop;
pub mod handle;
pub mod label;
pub mod message;

/// crate 版本（供诊断 / 日志）。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
