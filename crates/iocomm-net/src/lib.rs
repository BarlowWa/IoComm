//! IoComm 网络抽象。
//!
//! 职责（架构 §2）：传输抽象 trait（`Transport` / `Listener` / `Conn`）+ 地址模型。
//! 依赖 `core`。
//!
//! M0 阶段：仅建立 crate 骨架与传输 trait 的占位声明；具体实现（tcp / unix / pipe /
//! inproc）在 M1–M5 落地。

#![deny(unsafe_code)]

/// 传输抽象：一种传输后端实现收发。
///
/// 具体方法签名在 M1（inproc 闭环）时随真实实现定型；M0 仅确立 trait 存在于本 crate。
pub trait Transport {
    /// 传输后端名（"tcp" / "unix" / "pipe" / "inproc"；"udp" 为 v1.1）。
    fn name(&self) -> &'static str;
}

/// 可监听一侧（服务端角色）。
pub trait Listener: Transport {}

/// 一条已建立连接（双向）。
pub trait Conn: Transport {}
