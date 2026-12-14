//! inproc 的 listener 与连接配对（c-abi §5.1b / §5.2）。
//!
//! 一条 inproc **连接**是两条单向 [`channel`] 的组合：
//! - **出站 → 入站**方向：容量按**入站**端点的接收队列口径，写入时唤醒**入站** Runtime；
//! - **入站 → 出站**方向：容量按**出站**端点的接收队列口径，写入时唤醒**出站** Runtime。
//!
//! [`pair`] 把这两个方向拼好，并**切成两半**分别交给连接的双方：
//! [`OutboundHalf`] 给出站方（`connect` 发起方），[`InboundHalf`] 给被连的 listener 端点。
//! 这正是 inproc 连接「两端各持自己那一对端」的形态——门面层只需把两半塞进各自的连接对象。
//!
//! ## 与名字路由的分工
//!
//! 「`connect` 按 `listen_addr` 查到 listener → 配对 → 把 `InboundHalf` 投递给 listener 的 Runtime 并触发
//! accept」属于**门面层**（需要句柄、accept 回调、跨 Runtime 路由）。本模块只提供无策略的**配对原语**
//! 与「listener 持有监听名」的形态，`InboundHalf` 由门面在握手（inproc 无握手，连接即交付）后转交。
//!
//! [`channel`]: super::channel::channel

use super::channel::{channel, Capacity, ChannelReceiver, ChannelSender, Waker};

/// 出站端（`connect` 发起方）持有的两半之一：`send` 发往对端，`recv` 收对端回发。
pub struct OutboundHalf {
    /// 发往对端（写入对端的接收队列；对端消失后 `try_send` → `Disconnected`）。
    pub send: ChannelSender,
    /// 收对端回发（对端消失后先排空、再 `Disconnected`）。
    pub recv: ChannelReceiver,
}

/// 入站端（被连的 listener 端点）持有的两半之一：`recv` 收出站方消息，`send` 回发。
pub struct InboundHalf {
    /// 回发给出站方（写入出站端的接收队列）。
    pub send: ChannelSender,
    /// 收出站方消息（出站端消失后先排空、再 `Disconnected`）。
    pub recv: ChannelReceiver,
}

/// 拼装一条双向 inproc 连接，切成 `(出站半, 入站半)`。
///
/// 容量归属（§5.1b：写入**接收方**的接收队列，受该接收方 `recv_queue_max` / `queue_limit` 约束）：
/// - 出站→入站方向的通道 → `inbound_cap`，唤醒 `inbound_waker`（入站 Runtime）；
/// - 入站→出站方向的通道 → `outbound_cap`，唤醒 `outbound_waker`（出站 Runtime）。
pub fn pair(
    outbound_cap: Capacity,
    inbound_cap: Capacity,
    outbound_waker: Waker,
    inbound_waker: Waker,
) -> (OutboundHalf, InboundHalf) {
    // 出站 → 入站：写入的是入站端的接收队列。
    let (out_send, in_recv) = channel(inbound_cap, inbound_waker);
    // 入站 → 出站：写入的是出站端的接收队列。
    let (in_send, out_recv) = channel(outbound_cap, outbound_waker);
    (
        OutboundHalf {
            send: out_send,
            recv: out_recv,
        },
        InboundHalf {
            send: in_send,
            recv: in_recv,
        },
    )
}

/// inproc 监听端点持有的**名字凭据**：存活期间占用进程内名字（FR-3.6），drop 即释放。
///
/// 门面在 `endpoint_create`（`listen_transport == "inproc"`）时注册名字得到本对象，随端点句柄存活。
/// 连接路由（名字 → listener → 投递 `InboundHalf`）在门面层的 connect 流程，不在本模块。
pub struct InprocListener {
    name: String,
    _reg: super::name_table::InprocRegistration,
}

impl InprocListener {
    /// 由已注册的名字凭据构造。
    pub fn new(name: String, reg: super::name_table::InprocRegistration) -> Self {
        Self { name, _reg: reg }
    }

    /// 本 listener 注册的进程内名字（inproc 的 `endpoint_local_addr` 返回它，§5.1b）。
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl std::fmt::Debug for InprocListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InprocListener")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    //! 测试设计（test-author）：
    //! - CONTRACT（AC-80 传输层要点）：双向收发字节一致、方向隔离（出站发→入站收、反之）、
    //!   断开经两方向均可观测；两个方向的唤醒各戳各的 Runtime（接收方）。
    //! - DIST：两半可分别跨线程（模拟两个 Runtime 的 loop 线程各持自己所属端）。
    use super::*;
    use crate::inproc::channel::RecvOutcome;
    use crate::inproc::name_table::InprocNameTable;
    use iocomm_core::message::Message;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// 仅带 payload 的信封（通道层不关心元数据）。
    fn msg(payload: impl Into<Vec<u8>>) -> Message {
        Message {
            payload: payload.into(),
            ..Message::default()
        }
    }

    /// 从 `RecvOutcome` 取出 payload（仅 `Item`）。
    fn recv_payload(o: RecvOutcome) -> Vec<u8> {
        match o {
            RecvOutcome::Item(m) => m.payload,
            other => panic!("期望 Item，实为 {other:?}"),
        }
    }

    fn cap(n: usize) -> Capacity {
        Capacity {
            max_items: n,
            max_bytes: 1 << 20,
        }
    }

    fn waker() -> (Waker, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = Arc::clone(&n);
        let w: Waker = Arc::new(move || {
            n2.fetch_add(1, Ordering::SeqCst);
        });
        (w, n)
    }

    #[test]
    fn bidirectional_bytes_identical_and_direction_isolated() {
        let (w_out, out_woken) = waker();
        let (w_in, in_woken) = waker();
        let (out, inp) = pair(cap(8), cap(8), w_out, w_in);

        // 出站 → 入站。
        out.send.try_send(msg(b"hello".to_vec())).unwrap();
        assert_eq!(recv_payload(inp.recv.try_recv()), b"hello".to_vec());
        assert_eq!(
            out_woken.load(Ordering::SeqCst),
            0,
            "出站→入站方向不应唤醒出站 Runtime"
        );
        assert_eq!(in_woken.load(Ordering::SeqCst), 1, "应唤醒入站 Runtime");

        // 入站 → 出站（反方向隔离）。
        inp.send.try_send(msg(b"world".to_vec())).unwrap();
        assert_eq!(recv_payload(out.recv.try_recv()), b"world".to_vec());
        assert_eq!(out_woken.load(Ordering::SeqCst), 1, "应唤醒出站 Runtime");
    }

    #[test]
    fn caps_belong_to_receiver_side() {
        // 出站→入站方向的容量 = inbound_cap（1）：入站接收队列满 1 条后出站端 try_send → WouldBlock。
        let (w_out, _) = waker();
        let (w_in, _) = waker();
        let (out, _inp) = pair(cap(8), cap(1), w_out, w_in);
        out.send.try_send(msg(vec![1])).unwrap();
        assert_eq!(
            out.send.try_send(msg(vec![2])),
            Err(iocomm_core::error::ErrorCode::WouldBlock)
        );
    }

    #[test]
    fn halves_move_across_threads() {
        // DIST：出站半留在本线程、入站半移到子线程驱动（模拟两个 Runtime 的 loop 线程各持自己那半），
        // 跨线程写入可见、字节一致。接收方以「yield + 截止时刻」轮询（无固定 sleep，失败有 5s 兜底）。
        let (w1, _) = waker();
        let (w2, _) = waker();
        let (out, inp) = pair(cap(8), cap(8), w1, w2);
        let consumer = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match inp.recv.try_recv() {
                    RecvOutcome::Item(m) => return m.payload,
                    RecvOutcome::Empty => {
                        assert!(std::time::Instant::now() <= deadline, "跨线程等待消息超时");
                        std::thread::yield_now();
                    }
                    RecvOutcome::Disconnected => panic!("不应断连"),
                }
            }
        });
        out.send.try_send(msg(b"cross".to_vec())).unwrap();
        assert_eq!(consumer.join().unwrap(), b"cross".to_vec());
    }

    #[test]
    fn caps_belong_to_outbound_side_too() {
        // 反向对称：入站→出站方向的容量 = outbound_cap（1）：出站接收队列满 1 条后入站端 try_send → WouldBlock。
        let (w_out, _) = waker();
        let (w_in, _) = waker();
        let (_out, inp) = pair(cap(1), cap(8), w_out, w_in);
        inp.send.try_send(msg(vec![1])).unwrap();
        assert_eq!(
            inp.send.try_send(msg(vec![2])),
            Err(iocomm_core::error::ErrorCode::WouldBlock)
        );
    }

    #[test]
    fn disconnect_observable_on_both_sides() {
        let (w1, _) = waker();
        let (w2, _) = waker();
        let (out, inp) = pair(cap(8), cap(8), w1, w2);
        out.send.try_send(msg(b"x".to_vec())).unwrap();
        // 出站端整体消失（两半都 drop）。
        drop(out);
        // 入站端先排空，再观测断连。
        assert_eq!(recv_payload(inp.recv.try_recv()), b"x".to_vec());
        assert_eq!(inp.recv.try_recv(), RecvOutcome::Disconnected);
        // 入站端此时回发 → Disconnected。
        assert_eq!(
            inp.send.try_send(msg(vec![1])),
            Err(iocomm_core::error::ErrorCode::Disconnected)
        );
    }

    #[test]
    fn listener_holds_name_until_dropped() {
        let table = InprocNameTable::new();
        let reg = table.register("svc").unwrap();
        let listener = InprocListener::new("svc".to_string(), reg);
        assert_eq!(listener.name(), "svc");
        assert!(table.is_held("svc"));
        drop(listener);
        assert!(!table.is_held("svc"), "listener drop → 名字释放");
    }
}
