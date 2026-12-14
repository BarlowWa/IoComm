//! 用户消息及其元数据的传输无关信封（对应 C ABI `iocomm_message`，c-abi §6.3）。
//!
//! inproc 传输直接承载本结构；未来 tcp / unix / pipe 由帧编解码产生/消费**同一结构**
//! （[线格式 §7](../../docs/api/wire-format.md)「复用同一套消息抽象」：消息边界、`sequence`、
//! `correlation_id`、`original_len`、监控打点）。
//!
//! ## 字段来源（发送侧 vs 接收侧）
//!
//! 一条消息的字段分两段填写，职责正交：
//! - **发送侧**（`Runtime::conn_send` / `endpoint_send`）：`payload` / `sequence`（per-connection 单调序号，
//!   发送时分配）/ `timestamp_ns`（发送挂钟）/ `correlation_id`（调用方透传）。此时 `from = source_node = 0`。
//! - **接收侧**（投递点 `drain_recv` / `conn_recv` / `endpoint_recv`）：填 `from`（接收方该连接的句柄）与
//!   `source_node`（= `Conn.peer_node_id`，即对端发送方 node_id）。—— 这两个值**只有接收方知道**
//!   （`from` 是接收方句柄表分配的；发送侧不可知），故不在发送侧填。
//!
//! `clock_synced`（C ABI 有、本结构**无**）是契约规定的 v1 常量 0，由 C ABI 层写死，不进信封。
//!
//! ## 放置于 `iocomm-core` 的原因
//!
//! 门面（`iocomm`）与传输（`iocomm-transport`）都依赖 `iocomm-core`，放这里让通道元素类型与消费面共用同一
//! 类型，且不把 socket / 帧语义引入 core（core 仍无网络概念，只多一个 `Vec<u8>` + 计数的值类型）。
//! 不构成循环依赖（core 仍不依赖任何域 crate，架构 §2）。备选「独立 `iocomm-msg` crate」属过度拆分，未采用。

/// 一条用户消息及其元数据（传输无关信封）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Message {
    /// 用户负载字节。
    pub payload: Vec<u8>,
    /// 发送方 **per-connection** 单调序号（从 1 起；重连后的新连接从 1 重计，断开前后不可比）。
    /// **发送侧**在 `send` 时点分配；`try_send` 成功后才推进（失败/阻塞不消耗，避免空洞）。
    pub sequence: u64,
    /// 发送方事件时间（ns，**挂钟**；`CLOCK_SYNCED` 恒 0）。**发送侧**在 `send` 时点采集。
    pub timestamp_ns: u64,
    /// 关联 id，`0` = 无。**发送侧**原样透传（调用方给 → 接收方收）。
    pub correlation_id: u64,
    /// **来源连接句柄**（该消息所在连接的 `conn_h`）。**接收侧**投递时填；传输途中恒 `0`。
    /// `endpoint_recv` / 端点级推送聚合多成员时，消费方据此区分来源（C 层直接写入 `iocomm_message.from`）。
    pub from: u64,
    /// **来源 NodeId**（= `Conn.peer_node_id`，即对端发送方 `node_id`）。**接收侧**投递时填；传输途中恒 `0`。
    pub source_node: u64,
}

#[cfg(test)]
mod tests {
    //! 测试设计（test-author）：
    //! - CONTRACT：`Default` 全零（`payload` 空、元数据 0）；`Clone`/`PartialEq` 按值相等。
    //! - 本模块只定义值类型，字段语义的正确性由上层投递点测试覆盖（见 `iocomm::runtime` 测试）。
    use super::*;

    #[test]
    fn default_is_all_zero() {
        let m = Message::default();
        assert!(m.payload.is_empty());
        assert_eq!(m.sequence, 0);
        assert_eq!(m.timestamp_ns, 0);
        assert_eq!(m.correlation_id, 0);
        assert_eq!(m.from, 0);
        assert_eq!(m.source_node, 0);
    }

    #[test]
    fn clone_and_eq() {
        let m = Message {
            payload: b"hi".to_vec(),
            sequence: 3,
            timestamp_ns: 123,
            correlation_id: 9,
            from: 0x51,
            source_node: 7,
        };
        assert_eq!(m.clone(), m);
        let mut n = m.clone();
        n.sequence = 4;
        assert_ne!(m, n);
    }
}
