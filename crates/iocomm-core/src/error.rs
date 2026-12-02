//! 错误码的内部唯一权威定义（Rust 侧）。
//!
//! 与 C ABI 头文件的 `iocomm_error_code` **逐值映射**（c-abi.md §3「本枚举是唯一权威」的反向：
//! C 头为对外权威，Rust 侧内部名必须逐值对齐）。数值一旦确定即**只追加、永不改变**。

/// 内部错误码。数值与 `include/iocomm/iocomm.h` 的 `iocomm_error_code` 逐项一致。
///
/// `#[non_exhaustive]`：跨 crate 公开枚举，未来追加新码（C 侧允许「只追加」）不应强迫下游
/// 穷举匹配失效；下游 `match` 须带 `_` 分支。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
#[repr(i32)]
pub enum ErrorCode {
    /// 成功。
    Ok = 0,

    // 参数 / 状态
    /// 参数非法（NULL / 越界 / 枚举非法 等）。
    InvalidArgument = 1,
    /// 对象不存在（index 越界 / 未发现 等）。
    NotFound = 2,
    /// 同进程已持有同名对象。
    AlreadyExists = 3,
    /// 名字被他进程占用 / 同进程重复 `node_id`。
    Conflict = 4,
    /// 句柄已失效 / 非法 / 属于其他 Runtime。
    StaleHandle = 5,
    /// 在 loop 线程 / 回调内做阻塞型调用会自锁。
    WouldDeadlock = 6,
    /// 不支持（未知 transport / v1 未实现的能力 等）。
    NotSupported = 7,
    /// 当前状态不允许该操作。
    InvalidState = 8,

    // 运行期（预期事件，不是异常）
    /// 超时。
    Timeout = 10,
    /// 队列满且策略为 ERROR → 入队前被拒。
    WouldBlock = 11,
    /// Runtime 已停止接受写。
    Closed = 12,
    /// 连接已断开。
    Disconnected = 13,
    /// 操作被取消。
    Cancelled = 14,
    /// 扇出时没有成员连接。
    NoReceiver = 15,

    // 资源
    /// 资源耗尽（句柄 / 内存 / 配额 等）。
    ResourceExhausted = 20,
    /// 消息超过 `max_message_size`。
    TooLarge = 21,

    // 内部
    /// 内部错误（含 panic 被转码）。
    Internal = 100,
}

#[cfg(test)]
mod tests {
    use super::ErrorCode;

    /// 锁定内部 `ErrorCode` 与 C 头 `iocomm_error_code` 的逐值一致（c-abi.md §3）。
    /// 任一数值被误改即在此红。
    #[test]
    fn discriminants_match_c_abi() {
        let expect = [
            (ErrorCode::Ok, 0),
            (ErrorCode::InvalidArgument, 1),
            (ErrorCode::NotFound, 2),
            (ErrorCode::AlreadyExists, 3),
            (ErrorCode::Conflict, 4),
            (ErrorCode::StaleHandle, 5),
            (ErrorCode::WouldDeadlock, 6),
            (ErrorCode::NotSupported, 7),
            (ErrorCode::InvalidState, 8),
            (ErrorCode::Timeout, 10),
            (ErrorCode::WouldBlock, 11),
            (ErrorCode::Closed, 12),
            (ErrorCode::Disconnected, 13),
            (ErrorCode::Cancelled, 14),
            (ErrorCode::NoReceiver, 15),
            (ErrorCode::ResourceExhausted, 20),
            (ErrorCode::TooLarge, 21),
            (ErrorCode::Internal, 100),
        ];
        for (code, n) in expect {
            assert_eq!(code as i32, n, "{code:?} 的判别值与 C ABI 不一致");
        }
    }
}
