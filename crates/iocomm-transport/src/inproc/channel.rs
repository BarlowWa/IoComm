//! inproc 传输的**单向内存通道**（c-abi §5.1b / §6.0）。
//!
//! 一个 [`ChannelReceiver`] + 一个 [`ChannelSender`] 构成一条**单向**消息流：发送方 `try_send` 把
//! 已编解码的缓冲直接放进接收方的接收队列，接收方 `try_recv` 取出。一条 inproc **连接**是两个方向的
//! 组合（由门面层拼装），本模块只负责单方向。
//!
//! 忠实三条契约：
//!
//! 1. **有界且满时 `WouldBlock`**（§5.1b「投递」行）：队列达条数或字节上限时 `try_send` 返回
//!    [`ErrorCode::WouldBlock`]，**不写、不丢**——消息留在**发送方**的发送队列，由该端点的溢出策略处理。
//!    通道自身**从不丢弃**（丢弃是发送队列的职责，见 §6.1）。
//! 2. **写入成功唤醒接收方 loop**（§5.1b `runtime_wakeup` 同一机制）：从「空」变「非空」时调用注入的
//!    [`Waker`]，否则 manual 模式接收方不知道有新数据。已非空时的后续写入不重复唤醒——接收方本就落后，
//!    无须再次打断其等待。
//! 3. **断连感知**：发送端全部消失（`ChannelSender` drop）后，接收方**先排空残留**、再观测
//!    [`RecvOutcome::Disconnected`]（§5.1b「对端先断 → 已断开待排空」的传输层落点）；
//!    接收端消失后，发送方下一次 `try_send` 观测 [`ErrorCode::Disconnected`]。
//!
//! ## 容量口径（§6.0 三层约束在**单队列**上的落点）
//!
//! 条数上限 = `recv_queue_max`（端点队列受 `queue_limit` 覆盖）；字节上限 = `queue_budget_bytes`。
//! **空队列无条件接受一条消息**（§6.0「单条消息不可分割」）：字节判定只在队列非空时生效。
//! `max_message_size`（整帧口径）**不在本层校验**——出站 `TOO_LARGE` 是门面在入队前做的同步判定。
//!
//! **不引入额外的库内队列**（§5.1b）：本通道就是接收队列本身。

use std::collections::VecDeque;
use std::fmt;
use std::sync::Mutex;

use iocomm_core::error::ErrorCode;
use iocomm_core::message::Message;

/// 唤醒接收方 loop 的回调（属主 Runtime 注入，生产上包 [`RuntimeShared::wakeup`]）。
///
/// `Send + Sync` 使得通道两端可跨线程（inproc 的两端通常处在不同 Runtime 的 loop 线程）。
///
/// [`RuntimeShared::wakeup`]: ../../iocomm/runtime/struct.RuntimeShared.html
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync + 'static>;

/// 单队列容量上限（条数 + 字节），对应 §6.0 的 ① / ②。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    /// 条数上限（`recv_queue_max` / 端点 `queue_limit` 覆盖后的值）。应 ≥ 1。
    pub max_items: usize,
    /// 字节上限（`queue_budget_bytes`，payload 口径，不含帧头）。
    pub max_bytes: u64,
}

struct State {
    queue: VecDeque<Message>,
    /// 当前已占用 payload 字节（与 `queue` 同步增减）。信封标量头不计入（§6.0 字节预算指 payload）。
    bytes: u64,
    /// 发送端是否存活。仅有一个发送端（`ChannelSender` 不 `Clone`），故 drop 即置 false。
    sender_open: bool,
    /// 接收端是否存活。
    receiver_open: bool,
}

struct Inner {
    cap: Capacity,
    waker: Waker,
    state: Mutex<State>,
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // 临界区只做整数运算与 `VecDeque` 操作，不会 panic，故中毒不可能来自本锁；取回内部值继续。
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 接收端观测到的结果。
///
/// `#[non_exhaustive]`：跨 crate 公开枚举，未来追加变体（如错误承载）不应破坏下游 `match` 的编译；
/// 与 [`iocomm_core::error::ErrorCode`] 同口径。下游 `match` 须带 `_` 分支，比较用 `==` 不受影响。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecvOutcome {
    /// 取到一条消息（先进先出）。
    Item(Message),
    /// 暂无消息（**不是**故障；manual 模式下对应「本轮无事可做」）。
    Empty,
    /// 发送端已全部消失，且队列已排空。此后不会再出现 `Item`。
    Disconnected,
}

/// 发送端（连接的一端）。`try_send` 即 inproc `Transport::write`。
pub struct ChannelSender {
    inner: std::sync::Arc<Inner>,
}

/// 接收端（连接的另一端）。`try_recv` 即从接收队列取出。
pub struct ChannelReceiver {
    inner: std::sync::Arc<Inner>,
}

impl fmt::Debug for ChannelSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelSender")
            .field("queued", &self.inner.lock().queue.len())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ChannelReceiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelReceiver")
            .field("queued", &self.inner.lock().queue.len())
            .finish_non_exhaustive()
    }
}

impl ChannelSender {
    /// 尝试投递一条消息（已编解码的信封）。
    ///
    /// 字节记账按 **`payload.len()`**（信封标量头不计入 `max_bytes`，§6.0 字节预算指 payload）。
    ///
    /// # Errors
    /// - [`ErrorCode::WouldBlock`]：接收队列已达条数或字节上限（§5.1b）——**消息未写入**，由发送队列按策略处理；
    /// - [`ErrorCode::Disconnected`]：接收端已消失。
    pub fn try_send(&self, msg: Message) -> Result<(), ErrorCode> {
        let n = msg.payload.len() as u64;
        let was_empty = {
            let mut s = self.inner.lock();
            if !s.receiver_open {
                return Err(ErrorCode::Disconnected);
            }
            // ① 条数：达上限即拒。
            if s.queue.len() >= self.inner.cap.max_items {
                return Err(ErrorCode::WouldBlock);
            }
            // ② 字节：仅非空队列时约束（空队列无条件接受一条，§6.0）。
            if !s.queue.is_empty() && s.bytes.saturating_add(n) > self.inner.cap.max_bytes {
                return Err(ErrorCode::WouldBlock);
            }
            let was_empty = s.queue.is_empty();
            s.queue.push_back(msg);
            s.bytes = s.bytes.saturating_add(n);
            was_empty
        };
        // 锁已释放后再唤醒：避免与接收方取锁竞争（对齐 EventLoop 控制任务队列的同一口径）。
        if was_empty {
            (self.inner.waker)();
        }
        Ok(())
    }

    /// 当前待取消息数（诊断 / 测试用）。
    pub fn queued(&self) -> usize {
        self.inner.lock().queue.len()
    }
}

impl ChannelReceiver {
    /// 尝试取出一条消息。
    ///
    /// **先排空、后断连**：发送端消失后，队列中的残留仍逐条返回 `Item`，全部取空后才报
    /// [`RecvOutcome::Disconnected`]（§5.1b「已断开待排空」）。
    pub fn try_recv(&self) -> RecvOutcome {
        let mut s = self.inner.lock();
        if let Some(item) = s.queue.pop_front() {
            s.bytes = s.bytes.saturating_sub(item.payload.len() as u64);
            return RecvOutcome::Item(item);
        }
        if !s.sender_open {
            return RecvOutcome::Disconnected;
        }
        RecvOutcome::Empty
    }

    /// 当前待取消息数（诊断 / 测试用）。
    pub fn queued(&self) -> usize {
        self.inner.lock().queue.len()
    }

    /// 当前已占用 payload 字节（诊断 / 测试用；用于验证字节记账归还）。
    pub fn queued_bytes(&self) -> u64 {
        self.inner.lock().bytes
    }
}

impl Drop for ChannelSender {
    fn drop(&mut self) {
        self.inner.lock().sender_open = false;
    }
}

impl Drop for ChannelReceiver {
    fn drop(&mut self) {
        self.inner.lock().receiver_open = false;
    }
}

/// 新建一条单向通道，返回 `(发送端, 接收端)`。`waker` 在接收队列由空变非空时被调用。
pub fn channel(cap: Capacity, waker: Waker) -> (ChannelSender, ChannelReceiver) {
    debug_assert!(cap.max_items >= 1, "条数上限应 ≥ 1");
    let inner = std::sync::Arc::new(Inner {
        cap,
        waker,
        state: Mutex::new(State {
            queue: VecDeque::new(),
            bytes: 0,
            sender_open: true,
            receiver_open: true,
        }),
    });
    (
        ChannelSender {
            inner: std::sync::Arc::clone(&inner),
        },
        ChannelReceiver { inner },
    )
}

#[cfg(test)]
mod tests {
    //! 测试设计（test-author）：
    //! - CONTRACT：FIFO；满时 `WouldBlock` 不写不丢；写入成功（空→非空）唤醒；发送端消失→排空后 `Disconnected`；
    //!   接收端消失→`try_send` `Disconnected`。
    //! - BVA：条数上限（满→拒、取出后→收）；字节上限（空队列接受一条超大、非空后拒）；记账归还。
    //! - DIST：`ChannelSender` / `ChannelReceiver` 均为 `Send`（跨线程投递）。
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn counting_waker() -> (Waker, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = Arc::clone(&n);
        let w: Waker = Arc::new(move || {
            n2.fetch_add(1, Ordering::SeqCst);
        });
        (w, n)
    }

    fn cap(items: usize, bytes: u64) -> Capacity {
        Capacity {
            max_items: items,
            max_bytes: bytes,
        }
    }

    /// 构造一条仅带 payload 的信封（元数据留 0——通道层不关心元数据）。
    fn msg(payload: impl Into<Vec<u8>>) -> Message {
        Message {
            payload: payload.into(),
            ..Message::default()
        }
    }

    /// 从 `RecvOutcome` 取出 payload（仅 `Item`）。
    fn payload(o: RecvOutcome) -> Vec<u8> {
        match o {
            RecvOutcome::Item(m) => m.payload,
            other => panic!("期望 Item，实为 {other:?}"),
        }
    }

    #[test]
    fn empty_receiver_is_empty() {
        let (_tx, rx) = channel(cap(4, 1024), Arc::new(|| {}));
        assert_eq!(rx.try_recv(), RecvOutcome::Empty);
    }

    #[test]
    fn send_then_recv_is_fifo() {
        let (tx, rx) = channel(cap(8, 1024), Arc::new(|| {}));
        tx.try_send(msg(b"a".to_vec())).unwrap();
        tx.try_send(msg(b"bb".to_vec())).unwrap();
        assert_eq!(payload(rx.try_recv()), b"a".to_vec());
        assert_eq!(payload(rx.try_recv()), b"bb".to_vec());
        assert_eq!(rx.try_recv(), RecvOutcome::Empty);
    }

    #[test]
    fn count_cap_returns_wouldblock_then_recovers() {
        let (tx, rx) = channel(cap(2, 1 << 20), Arc::new(|| {}));
        tx.try_send(msg(vec![1])).unwrap();
        tx.try_send(msg(vec![2])).unwrap();
        // 满：第三条被拒，且**未写入**（队列仍 2）。
        assert_eq!(tx.try_send(msg(vec![3])), Err(ErrorCode::WouldBlock));
        assert_eq!(tx.queued(), 2);
        // 取出一条后有空位。
        assert_eq!(payload(rx.try_recv()), vec![1]);
        tx.try_send(msg(vec![4])).unwrap();
        assert_eq!(payload(rx.try_recv()), vec![2]);
        assert_eq!(payload(rx.try_recv()), vec![4]);
    }

    #[test]
    fn byte_cap_empty_accepts_one_then_rejects_when_nonempty() {
        // 字节上限 10：空队列无条件接受一条 100 字节（§6.0），此后非空时再发即拒。
        let (tx, rx) = channel(cap(16, 10), Arc::new(|| {}));
        tx.try_send(msg(vec![0u8; 100])).unwrap();
        assert_eq!(tx.try_send(msg(vec![0u8; 1])), Err(ErrorCode::WouldBlock));
        // 取出（空）后又能再接受一条超大消息。
        assert_eq!(payload(rx.try_recv()), vec![0u8; 100]);
        tx.try_send(msg(vec![0u8; 50])).unwrap();
    }

    #[test]
    fn bytes_are_accounted_and_returned() {
        let (tx, rx) = channel(cap(16, 64), Arc::new(|| {}));
        tx.try_send(msg(vec![0u8; 20])).unwrap();
        tx.try_send(msg(vec![0u8; 20])).unwrap();
        assert_eq!(rx.queued_bytes(), 40);
        // 再加 20（合计 60 ≤ 64）可入；再加 10（70 > 64）被拒。
        tx.try_send(msg(vec![0u8; 20])).unwrap();
        assert_eq!(tx.try_send(msg(vec![0u8; 10])), Err(ErrorCode::WouldBlock));
        // 取出一条 20 字节 → 记账归还，剩余 40。
        assert_eq!(payload(rx.try_recv()), vec![0u8; 20]);
        assert_eq!(rx.queued_bytes(), 40);
        // 释放出 20 字节后 10 字节可入（40 + 10 = 50 ≤ 64）。
        tx.try_send(msg(vec![0u8; 10])).unwrap();
        assert_eq!(rx.queued_bytes(), 50);
    }

    #[test]
    fn sender_drop_drains_then_disconnects() {
        let (tx, rx) = channel(cap(8, 1024), Arc::new(|| {}));
        tx.try_send(msg(b"x".to_vec())).unwrap();
        tx.try_send(msg(b"y".to_vec())).unwrap();
        drop(tx);
        // 先排空残留，再报断连。
        assert_eq!(payload(rx.try_recv()), b"x".to_vec());
        assert_eq!(payload(rx.try_recv()), b"y".to_vec());
        assert_eq!(rx.try_recv(), RecvOutcome::Disconnected);
        assert_eq!(rx.try_recv(), RecvOutcome::Disconnected, "断连是终止态");
    }

    #[test]
    fn receiver_drop_makes_send_disconnected() {
        let (tx, rx) = channel(cap(8, 1024), Arc::new(|| {}));
        drop(rx);
        assert_eq!(tx.try_send(msg(vec![1])), Err(ErrorCode::Disconnected));
    }

    #[test]
    fn write_wakes_only_on_empty_to_nonempty_transition() {
        let (w, n) = counting_waker();
        let (tx, rx) = channel(cap(8, 1024), w);
        tx.try_send(msg(vec![1])).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1, "首次写入（空→非空）应唤醒");
        tx.try_send(msg(vec![2])).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1, "已非空时后续写入不重复唤醒");
        // 取空后再写 → 再次唤醒。
        assert!(matches!(rx.try_recv(), RecvOutcome::Item(_)));
        assert!(matches!(rx.try_recv(), RecvOutcome::Item(_)));
        tx.try_send(msg(vec![3])).unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 2, "取空后再写入应再次唤醒");
    }

    #[test]
    fn endpoints_are_send() {
        // 线程模型硬约束：通道两端可跨线程（inproc 两端通常在不同 Runtime 的 loop 线程）。
        fn assert_send<T: Send>() {}
        assert_send::<ChannelSender>();
        assert_send::<ChannelReceiver>();
    }

    #[test]
    fn cross_thread_send_is_visible_to_receiver() {
        // DIST：sender 在子线程写入、main 线程接收端轮询取到（无固定 sleep，yield + 截止时刻兜底）。
        let (tx, rx) = channel(cap(8, 1024), Arc::new(|| {}));
        let producer = std::thread::spawn(move || {
            tx.try_send(msg(b"ping".to_vec())).unwrap();
            // 保持 tx 存活至 main 取到，避免调用方误读为断连（子线程返回即 drop tx）。
            tx
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let got = loop {
            match rx.try_recv() {
                RecvOutcome::Item(m) => break m.payload,
                RecvOutcome::Empty => {
                    assert!(std::time::Instant::now() <= deadline, "跨线程等待消息超时");
                    std::thread::yield_now();
                }
                RecvOutcome::Disconnected => panic!("tx 仍在子线程中存活，不应断连"),
            }
        };
        assert_eq!(got, b"ping".to_vec());
        drop(producer.join().unwrap());
        // 子线程返回（tx 被 drop）后，接收端排空并断连。
        assert_eq!(rx.try_recv(), RecvOutcome::Disconnected);
    }
}
