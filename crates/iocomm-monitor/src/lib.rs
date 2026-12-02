//! IoComm 监控。
//!
//! 职责（架构 §2）：心跳、指标、诊断、消息监控环形缓冲、审计事件产生点（纯回调 sink）。
//! 依赖 `core`（通过 `core` 定义的 `MetricsSource` trait 读取计数，不依赖具体传输）。
//!
//! M0 阶段：仅建立 crate 骨架。状态监控在 M3、消息监控信封级在 M3、载荷捕获与审计在 M7 落地。
#![deny(unsafe_code)]
