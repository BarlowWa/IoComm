//! IoComm 发现。
//!
//! 职责（架构 §2）：发现策略 trait + 实现（可复用 `net` 的 socket 封装）。
//! 依赖 `core`、`net`。
//!
//! M0 阶段：仅建立 crate 骨架。发现机制（组播 + 单播 seed + 本机注册表）在 M4 落地（架构 §10.1）。
#![deny(unsafe_code)]
