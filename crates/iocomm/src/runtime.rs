//! Runtime 对象——生命周期骨架（manual 驱动，M1）。
//!
//! 把已落地的 [`iocomm_core::event_loop::EventLoop`]、进程级 [`iocomm_core::label`] 分配器、状态机与线程归属
//! 串成本库的核心生命周期对象（架构 §3.1 / §3.3 / §4、c-abi §4）。
//!
//! ## 两种句柄/线程分工
//!
//! - [`Runtime`] **独占** [`EventLoop`]（内含 `mio::Poll` 与 `!Send` 的 `Box<dyn Clock>`），因此它 **`!Send`**，
//!   由 loop 线程持有并驱动。`run_once` / `run_for` / `reconfigure` / `destroy` 都在它上。
//! - [`RuntimeShared`]（经 `Arc` 共享）承载**任意线程可调**的控制面：状态机、`wakeup`、`stop` / `drain`、
//!   只读查询。这是 c-abi §3.2.1 矩阵的直接要求——`stop`/`drain(timeout>0)` 可由**另一线程**调用、
//!   `wakeup`/`node_id`/`state` 任意线程可调用；`Runtime` 若 `!Send` 就表达不了，故拆出 `Send + Sync` 的 `RuntimeShared`。
//!
//! ## 状态机（c-abi §4，唯一权威）
//!
//! ```text
//! Created ──start()──► Running ──stop()──► Stopped ──(drop/destroy)──► 失效
//! ```
//! `start` 在 Running 上幂等 `OK`、在 Stopped 上 → `CLOSED`（不可重启）；`stop` 幂等。销毁后：
//! [`Runtime`] 自身被 `destroy(self)` 消费（结构上不可能再调用）；经 `Arc` 外传的 [`RuntimeShared`] 上、
//! **带错误通道的控制入口**（`start`/`stop`/`drain`/`wakeup`）→ `STALE_HANDLE`（`destroyed` 标志），
//! 只读 getter（`state`/`node_id`/`node_name`/`label`）取字段快照、无错误通道故不在此列。
//!
//! ## 本增量范围（用户裁定的切片）
//!
//! **已实现**：配置校验 / 默认值、三态状态机、manual 下 loop 线程记录与 `WOULD_DEADLOCK`、集成 `EventLoop` 的
//! `run_once` / `run_for` / `wakeup`、label 申请/释放、显式 `node_id`/`node_name`、`reconfigure`（骨架语义）、`destroy`、
//! **端点对象句柄表**（`endpoint_create` / `endpoint_destroy` / `endpoint_count` / `endpoint_name`；
//! `max_handles` 准入 AC-84、跨 Runtime 标签隔离 AC-129① —— Runtime 本身不占名额）、
//! **端点名跨进程唯一性锁**（`endpoint_create` 经 `iocomm_transport::name_lock` 抢名：同进程任一 Runtime
//! 已持同名 → `AlreadyExists`、他进程持有 → `Conflict`；架构 §6.4 / FR-1.4 / AC-89）、
//! **inproc 建连 / 连接收发**（`connect` / `endpoint_accept` / `conn_subscribe` / `conn_send` / `conn_recv` /
//! `conn_destroy`；AC-80/81/82/129①）、**端点发送扇出**（`endpoint_send` + 连接成员归属；AC-30）、
//! **端点级拉取接收 + 入站路由冻结 + 无消费者即关**（`endpoint_recv` / `conn_count`；
//! `to_endpoint` 交付时点冻结、N-38；`conn_recv`/`conn_subscribe` 对端点级持有连接返 `INVALID_STATE`；
//! 无消费者端点入站连接交付即关 N-24 / AC-114 ①②④）、**端点级推送接收**（`endpoint_subscribe`：端点层接管入站
//! 成员消息经 `on_msg` 回调，与 `endpoint_recv` 共用 `to_endpoint` 路由；同端点 push/pull 二选一 §6.4；AC-104 推送投递）、
//! **C 数据面接线所需的只读前置**（`conn_check`/`endpoint_check`/`conn_recv_check`/`endpoint_recv_check`；
//! `RuntimeShared::is_loop_thread` 公开给 capi 实现 `WOULD_DEADLOCK`；`connect` 支持 `ep_owner == 0` 无主连接并补
//! `Stopped → Closed` 第一检查；`conn_recv`/`endpoint_recv` 复用各自 check 单一实现）。
//!
//! **未覆盖（推迟到后续增量，调用方勿据本条认为已实现）**：
//! - **owned 模式 IO 线程**（AC-83）：`driver_mode == Owned` 在本骨架返回 [`ErrorCode::NotSupported`]。
//! - **自动 `node_id` 文件派生**（AC-115）：`node_id == 0` 返回 `INVALID_ARGUMENT`（显式配置是唯一入口）。
//! - **端点与连接的其余对象**：tcp/unix/pipe 传输（`connect` → `NOT_SUPPORTED`；`endpoint_local_addr` 对这三类
//!   监听端点仅返回**配置的原始 `listen_addr`**——bind 未落地、不做端口 0→实际替换，PARTIAL，见该方法文档）、
//!   **订阅句柄体系**
//!   （`iocomm_subscription_t` + `iocomm_unsubscribe` + 父对象销毁级联失效，§6.4）——`endpoint_subscribe` 现返
//!   `ErrorCode`、C 侧 `*out_sub` 写 0；`conn_retain`/inbound 借用句柄/自动回收（§5.2）、`connect_async`、以及
//!   conn/subscription/snapshot/monitor 其余对象——随各自子系统落地。
//! - **完整 AC-104（C 级）= PARTIAL**：本骨架交付的是**投递语义**（Rust `endpoint_subscribe` 回调收到 N 条 +
//!   `conn_count`），可判 PASS；但 C 级「`iocomm_subscribe(ep)` 返回订阅句柄 + `iocomm_unsubscribe` 释放」随订阅句柄
//!   体系推迟而**未交付**——故相对完整 AC-104 记 PARTIAL（与 AC-114 的 log_fn WARN 同口径，不把 PARTIAL 当 PASS）。
//! - **端点级接收的全局到达序**：`endpoint_recv` / 推送均从各成员连接通道**逐成员**拉取/排空（per-member FIFO 保序），
//!   非 §6.1「单一共享端点接收队列」的跨成员全局到达序；M1 单客户端 AC 不涉及跨成员序，跨成员序随队列子系统落地。
//! - **成员资格 / 级联销毁语义**（§6.1 / §5.2 / FR-8.10）：连接成员按「交付即成员」近似（无持有可能）；
//!   端点销毁**不**级联关闭其入站成员（**含** `to_endpoint` 成员——这些孤儿连接仍占 `max_handles`、通道仍存活，
//!   须由调用方逐个 `conn_destroy` 释放）、**不**把 `ep_owner == ep` 出站连接转独立队列——随 `conn_retain` 与销毁语义增量。
//! - **发送队列 / 溢出策略**（§6.1）：`conn_send` / `endpoint_send` 直接写对端接收队列（完成点 = 写入接收队列，§5.1b）；
//!   接收队列满时 `WouldBlock` 直接上抛调用方，**无发送方发送队列暂存**。端点共享发送队列、四种溢出策略、
//!   `queue_dropped` 打点随「队列子系统」增量落地。
//! - **断开排空窗口 / 事件 / 重连**（FR-3.12 / §5.1b）：仅由通道 `Disconnected` 自然传播（一侧 drop → 另一侧
//!   `conn_recv`/排空后观测）；不实现 `connected=FALSE` 推送、条件事件、`conn_destroy` 精确取消。
//! - **单条消息分帧 / 整帧大小校验**：`conn_send` 以 **payload 长度**对 `max_message_size` 判定（AC-82 的
//!   `TOO_LARGE`），帧头 56 B 的「整帧」口径随 wire-format 落地。
//! - **`stop` / `drain` 的在途等待**：现无异步在途操作，`stop` 不产生 `TIMEOUT`、`drain` 恒 `OK`。
//! - **`reconfigure` 的跨线程异步生效**：骨架仅同步改本对象持有的 [`TuneConfig`]，未投递 loop。
//! - **`destroy` 的 loop 线程强制与 `on_done(CANCELLED)` 冲刷**：现无回调可冲刷。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};

use iocomm_core::clock::{Clock, SystemClock, SystemWallClock, WallClock};
use iocomm_core::error::ErrorCode;
use iocomm_core::event_loop::{ControlHandle, EventLoop};
use iocomm_core::handle::{HandleTable, Kind, MAX_HANDLES};
use iocomm_core::label::{self, LabelAllocator};
use iocomm_core::message::Message;
use iocomm_transport::inproc::{
    self, Capacity, ChannelReceiver, ChannelSender, InprocListener, RecvOutcome, Waker,
};
use iocomm_transport::name_lock::NameLock;
pub use iocomm_transport::name_lock::NameState;

use crate::endpoint::{validate_endpoint_name, Endpoint, EndpointConfig, InprocEndpoint};
use crate::inproc_route;

/// 端点级推送接收回调（`endpoint_subscribe` 安装）：在端点所属 Runtime 的 loop 线程上逐条投递入站成员消息。
/// 消息已由投递点填好 `from`/`source_node`（见 `drain_recv`）。
type EndpointMsgCb = Box<dyn Fn(Message) + Send>;

// ── loop 上下文：对象表 + 收发排空（`EventLoop<RuntimeObjects>` 的 `C`）──
//
// 对象表迁入 loop 上下文，使**跨 Runtime 投递的任务**（经对方 `ControlHandle::spawn`）在**目标 loop 线程**
// 上安全访问其对象表、无锁——这是 inproc「接收回调绝不在发送者调用栈内」（AC-80）的落点。

/// 一条连接在本 Runtime 内的收发两半（持有通道两端 + 接收回调）。
struct Conn {
    /// 发往对端（写入对端接收队列；对端消失后 `try_send` → `Disconnected`）。
    send: ChannelSender,
    /// 收对端回发（对端消失后先排空、再 `Disconnected`）。
    recv: ChannelReceiver,
    /// 本连接接收队列在本 Runtime 的排空标识（`recv_index` 的反向键）。
    recv_id: u64,
    /// 接收回调（`conn_subscribe` 设置）；`Some` 时排空任务逐条回调，`None` 时留给 `conn_recv`。
    recv_cb: Option<Box<dyn Fn(Message) + Send>>,
    /// 对端 Runtime 的 node_id（inproc 同地址空间直接读取；供将来 `conn_peer`/诊断读取）。
    #[allow(dead_code)]
    peer_node_id: u64,
    /// 本连接所属端点（出站=`ep_owner`；入站=被连的监听端点）。`endpoint_send` 据此扇出。
    owner_ep: Option<u64>,
    /// 接收路由是否冻结到**端点**（N-38）。`true`：端点级接收启用时交付的入站成员——消息留在本连接通道、
    /// 但只能由 `endpoint_recv` 从端点侧拉取；`conn_recv` / `conn_subscribe` 返 `INVALID_STATE`（不双投）。
    /// `false`：消息由本连接的 `conn_recv` / `conn_subscribe` 消费（端点级接收未启用时的默认）。
    /// 在**交付时点**按当时端点是否启用端点级接收决定并冻结，此后不变。
    to_endpoint: bool,
    /// 本连接**发送**侧的 per-connection 单调序号（从 0 起，每次成功发送 +1；`Message.sequence` 取 +1 后的值）。
    /// `try_send` 成功后推进（失败/阻塞不消耗，避免序号空洞）。重连=新 `Conn` → 从 1 重新计，符合 wire-format §3。
    send_seq: u64,
}

/// 句柄表元素：端点 + 连接（五类对象合计准入，AC-84）。
enum Object {
    Endpoint(Endpoint),
    Conn(Conn),
}

/// 一个 Runtime 的对象状态，作为其 [`EventLoop`] 的上下文 `C`。
pub(crate) struct RuntimeObjects {
    objects: HandleTable<Object>,
    /// `recv_id → conn 句柄`：排空任务据此定位「该排空谁的接收队列」。
    recv_index: HashMap<u64, u64>,
    /// `recv_id` 自增分配器（仅本 Runtime 内定位，跨 Runtime 不混用编号）。
    next_recv_id: u64,
    /// `ep 句柄 → 该端点扇出集合中的 conn 句柄`（`endpoint_send` 扇出用；已断开成员在扇出时即时剪枝）。
    members: HashMap<u64, Vec<u64>>,
    /// 已启用**端点级接收**（拉取 `endpoint_recv` **或**推送 `endpoint_subscribe`）的端点句柄集合。
    /// `install_inbound` 据此在**入站连接交付时**冻结路由（`to_endpoint`）——启用前交付的走连接队列、启用后交付的走端点。
    ep_recv_mode: HashSet<u64>,
    /// 已启用**拉取**（`endpoint_recv`）的端点集合——仅用于 push/pull 互斥判定（§6.4 同一端点二选一）。
    ep_pull_mode: HashSet<u64>,
    /// 已启用**推送**的端点 → `on_msg` 回调。`contains_key` 即「推送已启用」；重复 `endpoint_subscribe` 覆盖旧值（不累积）。
    ep_on_msg: HashMap<u64, EndpointMsgCb>,
}

impl RuntimeObjects {
    fn new(label: u32, max_handles: u32) -> Result<Self, ErrorCode> {
        Ok(Self {
            objects: HandleTable::new(label, max_handles)?,
            recv_index: HashMap::new(),
            next_recv_id: 1,
            members: HashMap::new(),
            ep_recv_mode: HashSet::new(),
            ep_pull_mode: HashSet::new(),
            ep_on_msg: HashMap::new(),
        })
    }

    fn alloc_recv_id(&mut self) -> u64 {
        let id = self.next_recv_id;
        self.next_recv_id = self.next_recv_id.wrapping_add(1).max(1);
        id
    }

    /// 按句柄取连接（`&`）。句柄非 conn / 失效 → `StaleHandle`。
    ///
    /// `HandleTable::get(h, Kind::Conn)` 已按 Kind 守卫（槽 kind 不符先返回 `WrongKind`），故成功分支
    /// 必为 `Object::Conn`；`_` 臂同时兜住「（不可达的）种类不符」与表错误。
    fn conn(&self, handle: u64) -> Result<&Conn, ErrorCode> {
        match self.objects.get(handle, Kind::Conn) {
            Ok(Object::Conn(c)) => Ok(c),
            _ => Err(ErrorCode::StaleHandle),
        }
    }

    /// 按句柄取连接（`&mut`）。语义同 [`conn`](Self::conn)。
    fn conn_mut(&mut self, handle: u64) -> Result<&mut Conn, ErrorCode> {
        match self.objects.get_mut(handle, Kind::Conn) {
            Ok(Object::Conn(c)) => Ok(c),
            _ => Err(ErrorCode::StaleHandle),
        }
    }

    /// 排空某连接的接收队列并按**接收对象**分派交付：连接级订阅 → 该连接 `recv_cb`；端点级推送 →
    /// 该端点 `on_msg`（仅 `to_endpoint` 且端点已有 `on_msg` 的成员）。
    ///
    /// **无接收对象时不动队列**——拉取成员（`to_endpoint=true` 但端点无 `on_msg`）与普通未订阅连接均属此列，
    /// 消息留给 `conn_recv` / `endpoint_recv` 拉取（避免「取出又放回」的保序难题）。在 init 登记之前的早期唤醒会
    /// 查不到 `recv_id`，此时静默返回（`install_inbound` 末尾会再 drain 一次）。先取尽到本地、再逐条交付
    /// （交付期间不持 `objects` 可变借用）。
    pub(crate) fn drain_recv(&mut self, recv_id: u64) {
        let Some(&conn_h) = self.recv_index.get(&recv_id) else {
            return;
        };
        // 接收对象判定（不可变读）：连接级订阅回调 vs 端点级推送目标。回调为 `Fn`，可经不可变借用读取。
        let (has_cb, push_target, peer_node_id) = match self.objects.get(conn_h, Kind::Conn) {
            Ok(Object::Conn(c)) => {
                let push_target = if c.to_endpoint {
                    c.owner_ep.filter(|ep| self.ep_on_msg.contains_key(ep))
                } else {
                    None
                };
                (c.recv_cb.is_some(), push_target, c.peer_node_id)
            }
            _ => (false, None, 0),
        };
        // 无接收对象：不消费（留给拉取）。
        if !has_cb && push_target.is_none() {
            return;
        }
        // 先取尽到本地（仅不可变借用通道：内部 `Arc+Mutex`）。交付前填 `from`/`source_node`（接收侧职责）。
        let mut drained = Vec::new();
        if let Ok(Object::Conn(conn)) = self.objects.get(conn_h, Kind::Conn) {
            loop {
                match conn.recv.try_recv() {
                    RecvOutcome::Item(mut m) => {
                        m.from = conn_h;
                        m.source_node = peer_node_id;
                        drained.push(m);
                    }
                    RecvOutcome::Empty | RecvOutcome::Disconnected => break,
                    // `RecvOutcome` 为 `#[non_exhaustive]`：未来变体按「停止排空」处理（保守，不丢已取的）。
                    _ => break,
                }
            }
        }
        if has_cb {
            // 连接级订阅：可变借用仅持续「取回调」+「调用」；回调为 `Fn`，无法在此再调用其它 `&mut self` 方法。
            for m in drained {
                if let Ok(Object::Conn(c)) = self.objects.get_mut(conn_h, Kind::Conn) {
                    if let Some(cb) = c.recv_cb.as_ref() {
                        cb(m);
                    }
                }
            }
        } else if let Some(ep) = push_target {
            // 端点级推送：回调落 `ep_on_msg`，经不可变借用读取（`Fn`），全程不与 `&mut self` 冲突。
            if let Some(cb) = self.ep_on_msg.get(&ep) {
                for m in drained {
                    cb(m);
                }
            }
        }
    }

    /// 安装被连端的入站半：分配 `recv_id` → 登记 → `cell.store(recv_id)` → **立即 drain 一次** → 触发 accept。
    ///
    /// `cell.store` 先于内联 `drain`，二者构成「安装-数据」竞态的完整覆盖：写入方 waker 在 `store` 之后读 cell 即投
    /// drain 接住；在 `store` 之前到达的数据则由内联 `drain` 接住。由连接方经本端 `ControlHandle::spawn` 在
    /// **本 loop 线程**上调用。
    pub(crate) fn install_inbound(
        &mut self,
        ep_handle: u64,
        half: inproc::InboundHalf,
        peer_node_id: u64,
        cell: Arc<AtomicU64>,
    ) {
        // 端点已销毁（install 任务到达时其 owner 端点已不在）：拒绝——丢弃入站半（对端经 Disconnected 感知），
        // 不插入句柄表（否则生成不入 members、无 accept、永不释放的孤儿 Conn）。
        if self.objects.get(ep_handle, Kind::Endpoint).is_err() {
            return;
        }
        // 消费者判定（N-24）：端点既无 accept 回调、也未启用端点级接收 → 无消费者，
        // 交付时点即关（丢弃入站半 → 对端经通道 `Disconnected` 感知「断开」），不产生成员、不计入 conn_count。
        let has_accept_cb = matches!(
            self.objects.get(ep_handle, Kind::Endpoint),
            Ok(Object::Endpoint(ep)) if ep.inproc().and_then(|ip| ip.accept_cb.as_ref()).is_some()
        );
        // 路由冻结（N-38）：启用端点级接收时**此刻交付**的入站成员走端点队列，此后不变。
        let to_endpoint = self.ep_recv_mode.contains(&ep_handle);
        if !has_accept_cb && !to_endpoint {
            return;
        }
        let recv_id = self.alloc_recv_id();
        let conn = Conn {
            send: half.send,
            recv: half.recv,
            recv_id,
            recv_cb: None,
            peer_node_id,
            owner_ep: Some(ep_handle),
            to_endpoint,
            send_seq: 0,
        };
        let conn_h = match self.objects.insert(Kind::Conn, Object::Conn(conn)) {
            Ok(h) => h,
            // 句柄表满（N-19）：拒绝——丢弃入站半，连接方经通道 `Disconnected` 感知。
            Err(_) => return,
        };
        self.recv_index.insert(recv_id, conn_h);
        self.members.entry(ep_handle).or_default().push(conn_h);
        cell.store(recv_id, Ordering::SeqCst);
        // 接住「安装前已到达」的数据（若已订阅则回调，否则留存）。
        self.drain_recv(recv_id);
        // 触发该端点的 accept 回调（在**本端点所属 Runtime 的 loop 线程**上）。
        if let Ok(Object::Endpoint(ep)) = self.objects.get(ep_handle, Kind::Endpoint) {
            if let Some(cb) = ep.inproc().and_then(|ip| ip.accept_cb.as_ref()) {
                cb(ep_handle, conn_h, peer_node_id);
            }
        }
    }

    /// 端点发送（扇出）。三态逐成员计数：`Ok`→交付+有效；`WouldBlock`→有效不交付；`Disconnected`/已销毁→
    /// 视作不存在并即时剪枝、不计入有效成员（FR-5.2 carve-out）。**`&mut self`**：需摘除已断开成员。
    ///
    /// `timestamp_ns` / `correlation_id` 由外层 [`Runtime::endpoint_send`] 取一次后传入（同批事件共享同一发送时刻；
    /// `RuntimeObjects` 本身无挂钟）。每条成员各自构造 `Message`、成功 `try_send` 后才推进其 `send_seq`
    /// （失败/阻塞不消耗 → 序号无空洞）。
    ///
    /// 返回已写入成员接收队列的连接数；无有效成员 → `NoReceiver`（含全员断开）；有成员但全满 → `WouldBlock`。
    pub(crate) fn fan_out(
        &mut self,
        ep: u64,
        payload: &[u8],
        timestamp_ns: u64,
        correlation_id: u64,
    ) -> Result<u32, ErrorCode> {
        self.objects
            .get(ep, Kind::Endpoint)
            .map_err(ErrorCode::from)?;
        let Some(handles) = self.members.get(&ep).cloned() else {
            return Err(ErrorCode::NoReceiver);
        };
        if handles.is_empty() {
            return Err(ErrorCode::NoReceiver);
        }
        let mut delivered = 0u32;
        let mut alive = 0u32;
        let mut dead: Vec<u64> = Vec::new();
        for h in handles {
            // 单次 `get_mut`：读 `send_seq`（不可变）、`try_send`（对 `c.send` 不可变借用，调用后即释放），
            // 成功后写 `c.send_seq`（可变）——三者在 NLL 下不重叠。`ChannelSender` 不 Clone，故不得克隆。
            match self.objects.get_mut(h, Kind::Conn) {
                Ok(Object::Conn(c)) => {
                    // 本端「下一个序号」= send_seq + 1；仅成功后提交（失败/阻塞不推进，避免空洞）。
                    let next_seq = c.send_seq + 1;
                    let msg = Message {
                        payload: payload.to_vec(),
                        sequence: next_seq,
                        timestamp_ns,
                        correlation_id,
                        from: 0,
                        source_node: 0,
                    };
                    match c.send.try_send(msg) {
                        Ok(()) => {
                            c.send_seq = next_seq; // 仅此成员推进
                            delivered += 1;
                            alive += 1;
                        }
                        Err(ErrorCode::WouldBlock) => alive += 1, // 计入 N 但不交付（不消耗 seq）
                        // `Disconnected`（及未来变体）：对端已失效，视作不存在。
                        Err(_) => dead.push(h),
                    }
                }
                // 句柄已失效（不应发生——conn_destroy 会摘除；防御性剪枝）。
                _ => dead.push(h),
            }
        }
        if !dead.is_empty() {
            if let Some(v) = self.members.get_mut(&ep) {
                v.retain(|h| !dead.contains(h));
            }
            // 与 `conn_destroy` 口径一致：剪枝后为空则移除该 entry。
            if self.members.get(&ep).is_some_and(Vec::is_empty) {
                self.members.remove(&ep);
            }
        }
        if alive == 0 {
            Err(ErrorCode::NoReceiver)
        } else if delivered == 0 {
            Err(ErrorCode::WouldBlock)
        } else {
            Ok(delivered)
        }
    }
}

// ── 默认值与界限（c-abi §6.0；0 = 用默认值，非 0 须落在给定区间）──
const DEFAULT_SEND_QUEUE_MAX: u32 = 1024;
const DEFAULT_RECV_QUEUE_MAX: u32 = 1024;
const DEFAULT_MAX_MESSAGE_SIZE: u32 = 1 << 20; // 1 MiB
const MIN_MAX_MESSAGE_SIZE: u32 = 56;
const MAX_MAX_MESSAGE_SIZE: u32 = 1 << 30; // 1 GiB
const DEFAULT_QUEUE_BUDGET_BYTES: u64 = 64 << 20; // 64 MiB
const DEFAULT_QUEUE_TOTAL_BYTES: u64 = 256 << 20; // 256 MiB
const MIN_QUEUE_BYTES: u64 = 1024; // 非 0 队列预算的下限（1 KiB）

/// 驱动模式（c-abi `iocomm_driver_mode`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverMode {
    /// 库自带 1 个 IO 线程。**本骨架未实现**（`new` 返回 `NOT_SUPPORTED`）。
    Owned,
    /// 调用方驱动（`run_once` / `run_for`）。
    Manual,
}

/// Runtime 生命周期状态（c-abi §4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeState {
    Created,
    Running,
    Stopped,
}

impl RuntimeState {
    fn as_u8(self) -> u8 {
        match self {
            RuntimeState::Created => 0,
            RuntimeState::Running => 1,
            RuntimeState::Stopped => 2,
        }
    }
    fn from_u8(v: u8) -> Self {
        match v {
            1 => RuntimeState::Running,
            2 => RuntimeState::Stopped,
            _ => RuntimeState::Created,
        }
    }
}

/// 创建期可调参数（`iocomm_runtime_config` 的通信子集）。
///
/// 语义：字段为 `0` = 用默认值（c-abi §6.0），非 `0` 须落在给定区间；`Default` 给出一套合法最小值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeConfig {
    /// 必须显式、非 0（自动派生推迟）。`Default` 取 `1` 作占位。
    pub node_id: u64,
    /// 展示用节点名（创建期不可变）。
    pub node_name: String,
    /// 驱动模式。本骨架仅 `Manual`。
    pub driver_mode: DriverMode,
    /// 五类对象句柄上限；`0` = 默认 4096，上限 [`MAX_HANDLES`]。**Runtime 本身不占此名额**（它是句柄表的主人）。
    pub max_handles: u32,
    /// 初始可调值（队列 / 消息尺寸）。`0` 成员按默认值解析。
    pub tune: TuneConfig,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            node_id: 1,
            node_name: String::new(),
            driver_mode: DriverMode::Manual,
            max_handles: 0,
            tune: TuneConfig::default(),
        }
    }
}

/// 可热更新的通信参数（`iocomm_tune_config` 的通信子集）。
///
/// **两种 0 语义**（对齐 C ABI）：
/// - 作 [`RuntimeConfig::tune`] 传入构造：`0` = 用默认值。
/// - 作 [`Runtime::reconfigure`] 的入参：`0` = 保持当前值（c-abi tune_config「0 = 保持当前」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TuneConfig {
    pub send_queue_max: u32,
    pub recv_queue_max: u32,
    pub max_message_size: u32,
    /// 每队列字节上限（`0` = 默认 64 MiB；非 0 须 ≥ 1 KiB）。
    pub queue_budget_bytes: u64,
    /// 全部队列字节总预算（`0` = 默认 256 MiB；非 0 须 ≥ 1 KiB）。
    pub queue_total_bytes: u64,
}

impl TuneConfig {
    /// 把 `0` 成员解析为默认值（构造期用）。
    fn resolve(self) -> Self {
        fn or32(v: u32, default: u32) -> u32 {
            if v == 0 {
                default
            } else {
                v
            }
        }
        fn or64(v: u64, default: u64) -> u64 {
            if v == 0 {
                default
            } else {
                v
            }
        }
        Self {
            send_queue_max: or32(self.send_queue_max, DEFAULT_SEND_QUEUE_MAX),
            recv_queue_max: or32(self.recv_queue_max, DEFAULT_RECV_QUEUE_MAX),
            max_message_size: or32(self.max_message_size, DEFAULT_MAX_MESSAGE_SIZE),
            queue_budget_bytes: or64(self.queue_budget_bytes, DEFAULT_QUEUE_BUDGET_BYTES),
            queue_total_bytes: or64(self.queue_total_bytes, DEFAULT_QUEUE_TOTAL_BYTES),
        }
    }
}

/// 校验 `TuneConfig` 中**非 0** 字段的区间（`0` 视为合法，代表默认 / 保持当前）。
fn validate_tune(t: &TuneConfig) -> Result<(), ErrorCode> {
    if t.max_message_size != 0
        && !(MIN_MAX_MESSAGE_SIZE..=MAX_MAX_MESSAGE_SIZE).contains(&t.max_message_size)
    {
        return Err(ErrorCode::InvalidArgument);
    }
    if t.queue_budget_bytes != 0 && t.queue_budget_bytes < MIN_QUEUE_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }
    if t.queue_total_bytes != 0 && t.queue_total_bytes < MIN_QUEUE_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

// ── 通道 waker：接收队列「空→非空」时在目标 Runtime 的 loop 上投一个排空任务 ──

/// 出站半接收队列的 waker：`recv_id` 已知，直接向 `ctl` 投 `drain_recv(recv_id)`。
fn drain_waker(ctl: ControlHandle<RuntimeObjects>, recv_id: u64) -> Waker {
    Arc::new(move || {
        // 有意忽略 `spawn` 的 `io::Result`：唤醒仅为优化——任务已入队，manual 模式下下一轮 `poll_once`
        // 步骤 1 仍会清空并执行它，故唤醒失败不丢数据。
        let _ = ctl.spawn(move |ctx: &mut RuntimeObjects| ctx.drain_recv(recv_id));
    })
}

/// 入站半接收队列的 waker：`recv_id` 由被连端在 `install_inbound` 内才分配，经共享 cell 解耦。
///
/// cell 未初始化（仍为 0）时不投——此时 `install_inbound` 末尾的内联 `drain_recv` 会接住已到达的数据。
fn cell_drain_waker(ctl: ControlHandle<RuntimeObjects>, cell: Arc<AtomicU64>) -> Waker {
    Arc::new(move || {
        let id = cell.load(Ordering::SeqCst);
        if id != 0 {
            // 同 `drain_waker`：唤醒失败不影响数据（任务已入队，下一轮仍执行）。
            let _ = ctl.spawn(move |ctx: &mut RuntimeObjects| ctx.drain_recv(id));
        }
    })
}

/// 跨线程控制面（`Send + Sync`）：状态机、唤醒、按状态迁移、只读查询。
///
/// 经 [`Arc`] 与 [`Runtime`] 共享；`&self` 方法可在任意线程调用（c-abi §3.2.1）。
pub struct RuntimeShared {
    state: AtomicU8,
    destroyed: AtomicBool,
    /// 首次 `run_once` / `run_for` 时记录（manual 模式；架构 §3.3）。之后不变。
    loop_thread: Mutex<Option<ThreadId>>,
    /// 跨线程唤醒 / 任务投递（`wakeup` 的底层；数据/控制任务经此）。
    ctl: ControlHandle<RuntimeObjects>,
    node_id: u64,
    node_name: Arc<str>,
    label: u32,
}

impl RuntimeShared {
    fn new(
        label: u32,
        node_id: u64,
        node_name: String,
        ctl: ControlHandle<RuntimeObjects>,
    ) -> Self {
        Self {
            state: AtomicU8::new(RuntimeState::Created.as_u8()),
            destroyed: AtomicBool::new(false),
            loop_thread: Mutex::new(None),
            ctl,
            node_id,
            node_name: Arc::from(node_name),
            label,
        }
    }

    fn check_alive(&self) -> Result<(), ErrorCode> {
        if self.destroyed.load(Ordering::SeqCst) {
            Err(ErrorCode::StaleHandle)
        } else {
            Ok(())
        }
    }

    /// 当前状态。
    pub fn state(&self) -> RuntimeState {
        RuntimeState::from_u8(self.state.load(Ordering::SeqCst))
    }

    /// 本机节点 id。
    pub fn node_id(&self) -> u64 {
        self.node_id
    }

    /// 节点名（未配置时为空串）。
    pub fn node_name(&self) -> &str {
        &self.node_name
    }

    /// 进程内 Runtime 标签（1..=255）。
    pub fn label(&self) -> u32 {
        self.label
    }

    /// 记录 loop 线程（仅首次；manual 模式由 `run_once`/`run_for` 触发，架构 §3.3）。
    fn record_loop_thread(&self) {
        let mut g = self.loop_thread.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(thread::current().id());
        }
    }

    /// 当前线程是否为记录的 loop 线程（未记录前恒 `false`——此时同步 API 允许调用）。
    ///
    /// `pub`：capi 层据此实现 C 契约的 `WOULD_DEADLOCK`（loop 线程上调用同步收发 → 自锁）。
    pub fn is_loop_thread(&self) -> bool {
        let g = self.loop_thread.lock().unwrap_or_else(|e| e.into_inner());
        *g == Some(thread::current().id())
    }

    /// `Created`→`Running`；`Running` 幂等 `OK`；`Stopped`→`CLOSED`（不可重启）。任意线程。
    pub fn start(&self) -> ErrorCode {
        if let Err(e) = self.check_alive() {
            return e;
        }
        match self.state() {
            RuntimeState::Running => ErrorCode::Ok,
            RuntimeState::Stopped => ErrorCode::Closed,
            RuntimeState::Created => {
                self.state
                    .store(RuntimeState::Running.as_u8(), Ordering::SeqCst);
                ErrorCode::Ok
            }
        }
    }

    /// 停止：迁移到 `Stopped`（幂等）。**loop 线程上 `timeout_ms > 0` → `WOULD_DEADLOCK`**（等待即自锁）。
    /// 骨架无在途操作，故不产生 `TIMEOUT`（接入在途计数后补）。
    pub fn stop(&self, timeout_ms: u64) -> ErrorCode {
        if let Err(e) = self.check_alive() {
            return e;
        }
        if timeout_ms > 0 && self.is_loop_thread() {
            return ErrorCode::WouldDeadlock;
        }
        self.state
            .store(RuntimeState::Stopped.as_u8(), Ordering::SeqCst);
        ErrorCode::Ok
    }

    /// 排空。**loop 线程上 `timeout_ms > 0` → `WOULD_DEADLOCK`**。骨架无在途操作，故恒 `OK`
    /// （接入在途计数后：manual 下有在途 → `WOULD_BLOCK`）。
    pub fn drain(&self, timeout_ms: u64) -> ErrorCode {
        if let Err(e) = self.check_alive() {
            return e;
        }
        if timeout_ms > 0 && self.is_loop_thread() {
            return ErrorCode::WouldDeadlock;
        }
        ErrorCode::Ok
    }

    /// 唤醒 loop 使其从等待返回（任意线程）。无 `err` 通道，返回值即错误码。
    pub fn wakeup(&self) -> ErrorCode {
        if let Err(e) = self.check_alive() {
            return e;
        }
        match self.ctl.wakeup() {
            Ok(()) => ErrorCode::Ok,
            Err(_) => ErrorCode::Internal,
        }
    }
}

/// Runtime 对象（manual 驱动骨架）。
///
/// **`!Send`**：独占 [`EventLoop`]。由 loop 线程持有并驱动；跨线程控制经 [`shared`](Self::shared) /
/// [`control`](Self::control)。所有 `&self` 控制方法委托到 [`RuntimeShared`]。
pub struct Runtime {
    shared: Arc<RuntimeShared>,
    ev: EventLoop<RuntimeObjects>,
    /// loop 上下文：端点 + 连接对象表（由 `EventLoop` 在驱动时以 `&mut` 交给投递任务）。
    ctx: RuntimeObjects,
    /// **挂钟**（事件时间戳，`iocomm_message.timestamp_ns` / wire `TS_SEND`）。与 `ev` 内的单调 `Clock`
    /// **分轨**：挂钟可回拨、用于消息时间戳；单调钟计挂起、用于超时判定（架构 §6.5）。发送时会读取。
    wall: Box<dyn WallClock>,
    tune: TuneConfig,
    alloc: &'static LabelAllocator,
}

impl Runtime {
    /// 生产构造：`SystemClock` + `SystemWallClock` + 进程级 label 分配器。
    ///
    /// # Errors
    /// 见 [`new_inner`](Self::new_inner)：`INVALID_ARGUMENT` / `NOT_SUPPORTED`（Owned）/ `RESOURCE_EXHAUSTED`（标签耗尽）/ `INTERNAL`。
    pub fn new(config: RuntimeConfig) -> Result<Self, ErrorCode> {
        Self::new_inner(
            config,
            Box::new(SystemClock),
            Box::new(SystemWallClock),
            label::global(),
        )
    }

    /// 注入单调时钟构造（测试用；§7 T2）。挂钟取默认 [`SystemWallClock`]、label 仍取进程级分配器。
    ///
    /// # Errors
    /// 同 [`new`](Self::new)。
    pub fn with_clock(config: RuntimeConfig, clock: Box<dyn Clock>) -> Result<Self, ErrorCode> {
        Self::new_inner(config, clock, Box::new(SystemWallClock), label::global())
    }

    /// 同时注入单调时钟与挂钟（测试用；§7 T2）——用于断言 `timestamp_ns` 随注入的挂钟推进。
    ///
    /// # Errors
    /// 同 [`new`](Self::new)。
    pub fn with_clocks(
        config: RuntimeConfig,
        clock: Box<dyn Clock>,
        wall: Box<dyn WallClock>,
    ) -> Result<Self, ErrorCode> {
        Self::new_inner(config, clock, wall, label::global())
    }

    /// 注入单调时钟 + 挂钟 + 分配器（私有；测试用独立分配器隔离全局 label 状态）。
    fn new_inner(
        config: RuntimeConfig,
        clock: Box<dyn Clock>,
        wall: Box<dyn WallClock>,
        alloc: &'static LabelAllocator,
    ) -> Result<Self, ErrorCode> {
        if config.driver_mode == DriverMode::Owned {
            return Err(ErrorCode::NotSupported);
        }
        if config.node_id == 0 {
            return Err(ErrorCode::InvalidArgument);
        }
        if config.max_handles != 0 && config.max_handles > MAX_HANDLES {
            return Err(ErrorCode::InvalidArgument);
        }
        validate_tune(&config.tune)?;
        let tune = config.tune.resolve();

        let ev = EventLoop::new(clock).map_err(|_| ErrorCode::Internal)?;
        let label = alloc.acquire().ok_or(ErrorCode::ResourceExhausted)?;
        // max_handles：0 → HandleTable 默认（4096），已校验 ≤ MAX_HANDLES。
        let ctx = RuntimeObjects::new(label, config.max_handles)?;
        let shared = Arc::new(RuntimeShared::new(
            label,
            config.node_id,
            config.node_name,
            ev.control(),
        ));
        Ok(Self {
            shared,
            ev,
            ctx,
            wall,
            tune,
            alloc,
        })
    }

    /// 取得可跨线程共享的控制面（克隆 `Arc`）。
    pub fn shared(&self) -> Arc<RuntimeShared> {
        Arc::clone(&self.shared)
    }

    /// 取得控制句柄（克隆；用于从任意线程投递控制任务 / 唤醒）。`pub(crate)`：仅供 crate 内 / 测试用。
    #[allow(dead_code)] // 测试经它验证「任务投递 → 本轮 OK」「跨线程唤醒」
    pub(crate) fn control(&self) -> ControlHandle<RuntimeObjects> {
        self.shared.ctl.clone()
    }

    /// 当前状态。
    pub fn state(&self) -> RuntimeState {
        self.shared.state()
    }

    /// 进程内 Runtime 标签。
    pub fn label(&self) -> u32 {
        self.shared.label()
    }

    /// 节点 id。
    pub fn node_id(&self) -> u64 {
        self.shared.node_id()
    }

    /// 节点名。
    pub fn node_name(&self) -> &str {
        self.shared.node_name()
    }

    /// 当前可调参数（解析默认值后的快照）。
    pub fn tune(&self) -> &TuneConfig {
        &self.tune
    }

    /// 启动：`Created`→`Running`；`Running` 幂等 `OK`；`Stopped`→`CLOSED`。
    pub fn start(&self) -> ErrorCode {
        self.shared.start()
    }

    /// 停止（参见 [`RuntimeShared::stop`]）。
    pub fn stop(&self, timeout_ms: u64) -> ErrorCode {
        self.shared.stop(timeout_ms)
    }

    /// 排空（参见 [`RuntimeShared::drain`]）。
    pub fn drain(&self, timeout_ms: u64) -> ErrorCode {
        self.shared.drain(timeout_ms)
    }

    /// 唤醒 loop（参见 [`RuntimeShared::wakeup`]）。
    pub fn wakeup(&self) -> ErrorCode {
        self.shared.wakeup()
    }

    /// 创建本地端点，返回其句柄。
    ///
    /// 句柄由本 Runtime 的句柄表分配（含本 Runtime 标签）；`max_handles` 是**五类对象合计**的准入上限，
    /// **不占 Runtime 名额**（AC-84）。
    ///
    /// `transport == "inproc"` 的监听端点会**注册进程内 `listen_addr` 名字与路由**（同进程重名 → `AlreadyExists`，
    /// AC-81），随后可被 `connect` 解析。所有判定在注册之前完成，失败不留半登记（§5.1c）。
    ///
    /// **端点名跨进程唯一**（架构 §6.4 / FR-1.4 / AC-89）：经 [`NameLock::global`] 取得名字唯一性凭据
    /// （同进程任一 Runtime 已持同名 → `AlreadyExists`；他进程持有 → `Conflict`），凭据随端点存活、Drop 即释放。
    /// 所有失败路径（`ResourceExhausted` / inproc 名字或路由注册失败）都先释放名字锁再返回，保持「失败不留半登记」。
    ///
    /// # Errors
    /// - `Closed`：`Stopped` 下（写操作）；
    /// - `InvalidArgument` / `NotSupported`：端点配置校验失败（见 [`Endpoint::from_config`]），
    ///   或 `publish_local` + `inproc`、inproc 名字非法；
    /// - `AlreadyExists`：**本进程**（含另一 Runtime）已持有同名端点名（FR-1.4），或同进程已有同名 inproc
    ///   `listen_addr`（AC-81）；
    /// - `Conflict`：端点名已被**他进程**占用（FR-1.4 / AC-89）；
    /// - `ResourceExhausted`：句柄表已达 `max_handles`。
    pub fn endpoint_create(&mut self, cfg: &EndpointConfig) -> Result<u64, ErrorCode> {
        if self.shared.state() == RuntimeState::Stopped {
            return Err(ErrorCode::Closed);
        }
        let ep = Endpoint::from_config(cfg)?;
        // 端点名的跨进程唯一性（架构 §6.4）：在占句柄名额之前先抢名字锁，失败直接返回、不占名额。
        // guard 在对象登记 + inproc 路由全部成功后才移入 Endpoint；任一步失败时随作用域 drop 释放名字。
        let name_lock = NameLock::global().acquire(ep.name())?;
        // 监听规格（由 from_config 校验过四格组合；这里只看 inproc）。
        let listen = ep.listen().map(|l| (l.transport.clone(), l.addr.clone()));

        // 先插入对象（占句柄名额；`?` 早退时 `name_lock` 随作用域 drop 释放名字），再为 inproc 监听挂接名字/路由。
        let handle = self
            .ctx
            .objects
            .insert(Kind::Endpoint, Object::Endpoint(ep))?;

        if let Some((transport, addr)) = listen {
            if transport == crate::endpoint::TRANSPORT_INPROC {
                if let Err(e) = self.attach_inproc(handle, &addr) {
                    // 回滚已插入的对象，保持 §5.1c「失败不留半登记」；`name_lock` 随作用域 drop 释放名字。
                    // 有意忽略 remove 的 Result：句柄刚插入、此处以同 Kind 移除必成功。
                    let _ = self.ctx.objects.remove(handle, Kind::Endpoint);
                    return Err(e);
                }
            }
        }
        // 全部登记成功：把名字锁凭据挂到端点对象上（随端点存活；端点析构即释放）。
        // 不变量：handle 刚插入且为本端点，get_mut 必成功。
        if let Ok(Object::Endpoint(ep)) = self.ctx.objects.get_mut(handle, Kind::Endpoint) {
            ep.set_name_lock(name_lock);
        }
        Ok(handle)
    }

    /// 为 inproc 监听端点注册名字与路由并挂接运行期状态；失败时回滚（名字随之释放）。
    fn attach_inproc(&mut self, handle: u64, addr: &str) -> Result<(), ErrorCode> {
        inproc::validate_inproc_name(addr)?;
        // 名字唯一性（同进程重名 → AlreadyExists，AC-81）。
        let registration = inproc::global_name_table().register(addr)?;
        let listener = InprocListener::new(addr.to_string(), registration);
        // 随后注册路由（此时同名必不存在）。失败 → drop listener 释放名字。
        let route = inproc_route::Route {
            target: self.shared.ctl.clone(),
            ep_handle: handle,
            peer_node_id: self.shared.node_id(),
            recv_cap: self.recv_capacity(),
        };
        let route_guard = match inproc_route::register(addr, route) {
            Ok(g) => g,
            Err(e) => {
                drop(listener);
                return Err(e);
            }
        };
        let ip = InprocEndpoint {
            listener,
            addr: addr.to_string(),
            accept_cb: None,
            route_guard,
        };
        if let Ok(Object::Endpoint(ep)) = self.ctx.objects.get_mut(handle, Kind::Endpoint) {
            ep.set_inproc(ip);
            Ok(())
        } else {
            // 不可达：句柄刚分配、仍为本端点。防御性回滚。
            Err(ErrorCode::Internal)
        }
    }

    /// 本 Runtime 的「单连接接收队列」容量（= `tune.recv_*`；§5.1b per-connection 无独立覆盖项）。
    fn recv_capacity(&self) -> Capacity {
        Capacity {
            max_items: self.tune.recv_queue_max.max(1) as usize,
            max_bytes: self.tune.queue_budget_bytes,
        }
    }

    /// 安装 inproc 端点的 accept 回调（入站连接交付时在**本端点所属 Runtime 的 loop 线程**上调用）。
    ///
    /// 回调参数：`(local_ep 句柄, inbound conn 句柄, peer_node_id)`。
    ///
    /// # Errors
    /// `StaleHandle`：端点句柄无效；`InvalidArgument`：非 inproc 监听端点——纯出站端点（无监听地址，`listen()`
    /// 返回 `None`，c-abi :224，**无 `INVALID_STATE`**：accept 与端点级收消息是正交的两条轴），或 tcp/unix/pipe
    /// 监听端点（accept 随各自传输落地）。
    pub fn endpoint_accept(
        &mut self,
        ep: u64,
        cb: impl Fn(u64, u64, u64) + Send + 'static,
    ) -> ErrorCode {
        match self.ctx.objects.get_mut(ep, Kind::Endpoint) {
            Ok(Object::Endpoint(e)) => match e.inproc_mut() {
                Some(ip) => {
                    ip.accept_cb = Some(Box::new(cb));
                    ErrorCode::Ok
                }
                None => ErrorCode::InvalidArgument,
            },
            // `locate` 已按 Kind 守卫（槽 kind 非 Endpoint → WrongKind），此臂实际不可达。
            _ => ErrorCode::StaleHandle,
        }
    }

    /// 连接句柄的只读前置校验：非本 Runtime 存活连接 → `StaleHandle`。无副作用。
    ///
    /// # Errors
    /// `StaleHandle`：句柄无效 / 已销毁 / 非本 Runtime / 种类非 conn。
    pub fn conn_check(&self, conn: u64) -> Result<(), ErrorCode> {
        self.ctx.conn(conn).map(|_| ())
    }

    /// 端点句柄的只读前置校验：非本 Runtime 存活端点 → `StaleHandle`。无副作用。
    ///
    /// # Errors
    /// `StaleHandle`：句柄无效 / 已销毁 / 非本 Runtime / 种类非 endpoint。
    pub fn endpoint_check(&self, ep: u64) -> Result<(), ErrorCode> {
        self.ctx
            .objects
            .get(ep, Kind::Endpoint)
            .map(|_| ())
            .map_err(ErrorCode::from)
    }

    /// `conn_recv` 的只读静态前置校验（c-abi §6.3 endpoint_recv 注释末段：静态前置先于线程检测）：
    /// `StaleHandle`｜`InvalidState`（`to_endpoint` 或 `recv_cb` 已设）。无副作用。
    ///
    /// # Errors
    /// `StaleHandle`：非 conn 句柄/已失效；`InvalidState`：该连接已由端点级接收持有或已 `conn_subscribe`。
    pub fn conn_recv_check(&self, conn: u64) -> Result<(), ErrorCode> {
        let c = self.ctx.conn(conn)?;
        if c.to_endpoint || c.recv_cb.is_some() {
            return Err(ErrorCode::InvalidState);
        }
        Ok(())
    }

    /// `endpoint_recv` 的只读静态前置校验：`StaleHandle`｜`InvalidState`（该端点已启用推送
    /// `endpoint_subscribe`，推/拉二选一 §6.4）。无副作用（不启用拉取模式）。
    ///
    /// # Errors
    /// `StaleHandle`：非本 Runtime 存活端点；`InvalidState`：该端点已启用推送。
    pub fn endpoint_recv_check(&self, ep: u64) -> Result<(), ErrorCode> {
        self.ctx
            .objects
            .get(ep, Kind::Endpoint)
            .map_err(ErrorCode::from)?;
        if self.ctx.ep_on_msg.contains_key(&ep) {
            return Err(ErrorCode::InvalidState);
        }
        Ok(())
    }

    /// 建立 inproc 出站连接并返回连接句柄。
    ///
    /// **manual 约束**：`connect` 在该 Runtime 首次 `run_once` / `run_for` 之前调用（否则当前线程已是 loop
    /// 线程 → `WouldDeadlock`，§5.2 manual 建连建议用 `connect_async`，本增量未实现）。
    ///
    /// `ep_owner == 0`：连接不属于任何端点（c-abi:942；`Conn.owner_ep = None`，不进入任何端点扇出集合）；
    /// 非 0 时须为本 Runtime 的存活端点并登记为该端点的扇出成员。
    ///
    /// # Errors
    /// - `Closed`：Runtime 已 `Stopped`（§3.2.1 写操作封闭列举含 `connect`；第一检查，先于下列各条）；
    /// - `NotSupported`：`transport != "inproc"`（其余传输随各自子系统落地）；
    /// - `StaleHandle`：`ep_owner` 非 0 且非本 Runtime 的存活端点；
    /// - `WouldDeadlock`：在 loop 线程上调用；
    /// - `Disconnected`：`addr` 无对应监听端点；
    /// - `ResourceExhausted`：句柄表已达 `max_handles`（无法分配连接句柄）；
    /// - `Internal`：向目标 loop 投递安装任务失败。
    pub fn connect(
        &mut self,
        ep_owner: u64,
        transport: &str,
        addr: &str,
        _timeout_ms: u64,
    ) -> Result<u64, ErrorCode> {
        if self.shared.state() == RuntimeState::Stopped {
            return Err(ErrorCode::Closed);
        }
        if transport != crate::endpoint::TRANSPORT_INPROC {
            return Err(ErrorCode::NotSupported);
        }
        // ep_owner != 0 时必须是本 Runtime 的存活端点（§5.2 归属本地端点）；0 = 不属于任何端点。
        let owner_ep = if ep_owner == 0 {
            None
        } else {
            self.ctx
                .objects
                .get(ep_owner, Kind::Endpoint)
                .map_err(ErrorCode::from)?;
            Some(ep_owner)
        };
        if self.shared.is_loop_thread() {
            return Err(ErrorCode::WouldDeadlock);
        }
        let route = inproc_route::lookup(addr).ok_or(ErrorCode::Disconnected)?;

        let out_recv_id = self.ctx.alloc_recv_id();
        let out_cap = self.recv_capacity();
        let inbound_id_cell = Arc::new(AtomicU64::new(0));
        let out_waker = drain_waker(self.shared.ctl.clone(), out_recv_id);
        let in_waker = cell_drain_waker(route.target.clone(), Arc::clone(&inbound_id_cell));
        let (out_half, in_half) = inproc::pair(out_cap, route.recv_cap, out_waker, in_waker);

        // 出站半先登记（已知 recv_id，无竞态）。
        let conn = Conn {
            send: out_half.send,
            recv: out_half.recv,
            recv_cb: None,
            peer_node_id: route.peer_node_id,
            recv_id: out_recv_id,
            owner_ep,
            // 出站连接的入站消息永远由本连接的 conn_recv/conn_subscribe 消费（端点级接收只覆盖入站成员）。
            to_endpoint: false,
            send_seq: 0,
        };
        let conn_h = self.ctx.objects.insert(Kind::Conn, Object::Conn(conn))?;
        self.ctx.recv_index.insert(out_recv_id, conn_h);

        // 向目标 loop 投递「安装入站半」任务；失败则回滚本端出站半。
        let node_id = self.shared.node_id();
        let ep_handle = route.ep_handle;
        let spawn = route.target.spawn(move |ctx: &mut RuntimeObjects| {
            ctx.install_inbound(ep_handle, in_half, node_id, inbound_id_cell);
        });
        if spawn.is_err() {
            self.ctx.recv_index.remove(&out_recv_id);
            // 有意忽略 remove 的 Result：句柄刚插入、此处以同 Kind 移除必成功。
            let _ = self.ctx.objects.remove(conn_h, Kind::Conn);
            return Err(ErrorCode::Internal);
        }
        // spawn 成功后登记为所属端点（ep_owner != 0）的成员（扇出集合）。失败回滚时尚未登记，无需回滚 members。
        // `ep_owner == 0`（无主连接）不进入任何端点扇出集合。
        if let Some(ep) = owner_ep {
            self.ctx.members.entry(ep).or_default().push(conn_h);
        }
        Ok(conn_h)
    }

    /// 为连接设置接收回调（设置后由排空任务逐条回调，与 `conn_recv` 二选一，§6.4）。
    ///
    /// 设置后**立即同步排空一次**，补交订阅前已到达的消息。
    ///
    /// # Errors
    /// - `Closed`：Runtime 已 `Stopped`（§3.2.1 写操作封闭列举含 `conn_subscribe`）；
    /// - `InvalidState`：该连接已由端点级接收持有（`to_endpoint`，N-38 路由冻结 → 连接级不可用）；
    /// - `StaleHandle`：非 conn 句柄/已失效。
    pub fn conn_subscribe(
        &mut self,
        conn: u64,
        cb: impl Fn(Message) + Send + 'static,
    ) -> ErrorCode {
        if self.shared.state() == RuntimeState::Stopped {
            return ErrorCode::Closed;
        }
        let rid = match self.ctx.conn_mut(conn) {
            Ok(c) => {
                // 端点级持有（N-38）：路由已冻结到端点队列，连接级订阅返 INVALID_STATE（不双投）。
                if c.to_endpoint {
                    return ErrorCode::InvalidState;
                }
                c.recv_cb = Some(Box::new(cb));
                c.recv_id
            }
            Err(e) => return e,
        };
        // 补交订阅前已到达的滞留消息。
        self.ctx.drain_recv(rid);
        ErrorCode::Ok
    }

    /// 在连接上发送一条消息（inproc：写入**对端接收队列**，完成点 = 已写入，§5.1b）。等价于
    /// [`conn_send_with`](Self::conn_send_with) 传 `correlation_id = 0`。
    ///
    /// # Errors
    /// - `Closed`：Runtime 已 `Stopped`（§3.2.1 写操作封闭列举含 `conn_send`）；
    /// - `StaleHandle`：非 conn 句柄/已失效（**优先于** `TooLarge`）；
    /// - `TooLarge`：`payload.len() > max_message_size`（同步，AC-82）；
    /// - `WouldBlock`：对端接收队列已满（消息未写入、未丢，§5.1b；本增量不做发送队列暂存）；
    /// - `Disconnected`：对端连接已消失。
    pub fn conn_send(&mut self, conn: u64, payload: &[u8]) -> Result<(), ErrorCode> {
        self.conn_send_with(conn, payload, 0)
    }

    /// 带相关 id 的连接发送。发送侧填写 `sequence`（per-conn 单调，成功才推进）/`timestamp_ns`（挂钟）/
    /// `correlation_id`（透传）；`from`/`source_node` 留 0（由接收侧投递时填）。
    ///
    /// # Errors
    /// 同 [`conn_send`](Self::conn_send)。
    pub fn conn_send_with(
        &mut self,
        conn: u64,
        payload: &[u8],
        correlation_id: u64,
    ) -> Result<(), ErrorCode> {
        if self.shared.state() == RuntimeState::Stopped {
            return Err(ErrorCode::Closed);
        }
        // 句柄校验先于长度校验（§3.2.1 / §9.3：句柄参数 → TOO_LARGE）。
        let max = self.tune.max_message_size as u64;
        match self.ctx.objects.get_mut(conn, Kind::Conn) {
            Ok(Object::Conn(c)) => {
                if payload.len() as u64 > max {
                    return Err(ErrorCode::TooLarge);
                }
                // next_seq = send_seq + 1；仅成功后才提交（失败/阻塞不推进，避免空洞）。
                let next_seq = c.send_seq + 1;
                let msg = Message {
                    payload: payload.to_vec(),
                    sequence: next_seq,
                    timestamp_ns: self.wall.wall_ns(),
                    correlation_id,
                    from: 0,
                    source_node: 0,
                };
                c.send.try_send(msg)?;
                c.send_seq = next_seq;
                Ok(())
            }
            // locate 已按 Kind 守卫（非 Conn → WrongKind），此臂实际不可达。
            _ => Err(ErrorCode::StaleHandle),
        }
    }

    /// 从连接拉取一条消息（与 `conn_subscribe` 二选一，§6.4）。
    ///
    /// # Returns
    /// `Ok(Some(msg))` 取到（`msg.from` = 本连接句柄、`msg.source_node` = 对端 node_id，均已填）；
    /// `Ok(None)` 暂无消息。
    ///
    /// # Errors
    /// - `InvalidState`：该连接已 `conn_subscribe`，或已由端点级接收持有（`to_endpoint`，N-38）；
    /// - `Disconnected`：对端已消失且接收队列已排空；
    /// - `StaleHandle`：非 conn 句柄/已失效。
    pub fn conn_recv(&mut self, conn: u64) -> Result<Option<Message>, ErrorCode> {
        // 静态前置（单一实现：与 capi 共用 `conn_recv_check`）。
        self.conn_recv_check(conn)?;
        let (item, peer_node_id) = {
            let c = self.ctx.conn(conn)?;
            (c.recv.try_recv(), c.peer_node_id)
        };
        match item {
            RecvOutcome::Item(mut m) => {
                // 接收侧投递点填来源上下文。
                m.from = conn;
                m.source_node = peer_node_id;
                Ok(Some(m))
            }
            RecvOutcome::Empty => Ok(None),
            RecvOutcome::Disconnected => Err(ErrorCode::Disconnected),
            // `#[non_exhaustive]`：未来变体按「暂无」处理（保守）。
            _ => Ok(None),
        }
    }

    /// 端点发送（扇出到该端点全部**参与扇出的**成员连接：入站成员 + `ep_owner == ep` 的出站成员）。
    /// 等价于 [`endpoint_send_with`](Self::endpoint_send_with) 传 `correlation_id = 0`。
    ///
    /// # Errors
    /// - `Closed`：Runtime 已 `Stopped`（§3.2.1 写操作封闭列举含 `endpoint_send`）；
    /// - `StaleHandle`：`ep` 非本 Runtime 存活端点（**优先于** `TooLarge`，错误优先级见 §9.3「句柄/参数 → TOO_LARGE」）；
    /// - `TooLarge`：payload 超 `max_message_size`（同步，未写入任何成员）；
    /// - `NoReceiver`：该端点当前无有效成员连接（N=0，含全员已断开）；
    /// - `WouldBlock`：有成员但全部入队失败（对端接收队列满）。
    ///
    /// 返回 `Ok(out_delivered)`：成功写入成员接收队列的连接数（`0 < delivered ≤ N`；`delivered < N` 表部分成功仍 `Ok`）。
    /// `timeout_ms` 与 `conn_send` 同口径**忽略**（无发送队列可等待；保留以对齐 c-abi）。
    pub fn endpoint_send(
        &mut self,
        ep: u64,
        payload: &[u8],
        timeout_ms: u64,
    ) -> Result<u32, ErrorCode> {
        self.endpoint_send_with(ep, payload, 0, timeout_ms)
    }

    /// 带相关 id 的端点扇出。同一次调用只取一次挂钟 → 各成员共享同一 `timestamp_ns`（同批事件）；
    /// 各成员各自分配自己的 per-conn `sequence`（成功才推进）。
    ///
    /// # Errors
    /// 同 [`endpoint_send`](Self::endpoint_send)。
    pub fn endpoint_send_with(
        &mut self,
        ep: u64,
        payload: &[u8],
        correlation_id: u64,
        _timeout_ms: u64,
    ) -> Result<u32, ErrorCode> {
        if self.shared.state() == RuntimeState::Stopped {
            return Err(ErrorCode::Closed);
        }
        // 错误优先级（§9.3）：句柄/参数先于 TOO_LARGE。
        self.ctx
            .objects
            .get(ep, Kind::Endpoint)
            .map_err(ErrorCode::from)?;
        if payload.len() as u64 > self.tune.max_message_size as u64 {
            return Err(ErrorCode::TooLarge);
        }
        // 同批事件：一次采样挂钟，传给 fan_out 由各成员共享。
        let timestamp_ns = self.wall.wall_ns();
        self.ctx.fan_out(ep, payload, timestamp_ns, correlation_id)
    }

    /// 端点级拉取接收（§6.4 / FR-8.11）。**首次调用**启用该端点的端点级接收模式（幂等），此后交付的入站
    /// 成员消息进入端点；本次返回队列中一条（无则 `None`）。
    ///
    /// 只投递**启用后**交付的入站成员（`to_endpoint`）；启用前已交付、路由冻结到连接队列的旧连接不进端点队列
    /// （对其用 `conn_recv`）。
    ///
    /// # Returns
    /// `Ok(Some(msg))` 取到一条（`msg.from` = 来源成员连接句柄、`msg.source_node` = 对端 node_id，均已填）；
    /// `Ok(None)` 端点无成员或当前无可取消息。
    ///
    /// # Errors
    /// - `StaleHandle`：`ep` 非本 Runtime 存活端点；
    /// - `InvalidState`：该端点已启用**推送**（`endpoint_subscribe`）——同一端点推送/拉取二选一（§6.4）。
    ///
    /// `endpoint_recv` 属只读白名单（§3.2.1 :210），Stopped 下**不**返回 `Closed`（用于排空）。
    pub fn endpoint_recv(&mut self, ep: u64) -> Result<Option<Message>, ErrorCode> {
        // 静态前置（单一实现：与 capi 共用 `endpoint_recv_check`；推/拉二选一 §6.4）。
        self.endpoint_recv_check(ep)?;
        // 启用端点级拉取接收（幂等）：此后交付的入站成员路由到端点（install_inbound 据此冻结 to_endpoint）。
        self.ctx.ep_recv_mode.insert(ep);
        self.ctx.ep_pull_mode.insert(ep);
        let Some(handles) = self.ctx.members.get(&ep).cloned() else {
            return Ok(None);
        };
        // 从各 `to_endpoint` 成员通道逐条拉取（per-member FIFO 保序；跨成员到达序不保证——见模块文档）。
        for h in handles {
            if let Ok(Object::Conn(c)) = self.ctx.objects.get(h, Kind::Conn) {
                if c.to_endpoint && c.recv_cb.is_none() {
                    match c.recv.try_recv() {
                        RecvOutcome::Item(mut m) => {
                            // 接收侧投递点填来源上下文（循环变量 h 即该消息来源连接）。
                            m.from = h;
                            m.source_node = c.peer_node_id;
                            return Ok(Some(m));
                        }
                        RecvOutcome::Empty => continue,
                        // 本增量不剪枝、不实现排空窗口：断开成员静默跳过（残留已随通道丢弃）。
                        RecvOutcome::Disconnected => continue,
                        // `#[non_exhaustive]`：未来变体按「暂无」处理（保守）。
                        _ => continue,
                    }
                }
            }
        }
        Ok(None)
    }

    /// 端点级推送接收（§6.4 / FR-8.11 / N-02 / AC-104）。启用该端点的端点级推送：此后交付的入站成员消息经
    /// `on_msg` 回调（在**本 Runtime 的 loop 线程**上，由 `run_once` 驱动）。首调即在端点层接管入站连接
    /// （交付时点冻结 `to_endpoint`，N-38）；无需 accept、也无需逐连接 retain。重复调用 = 替换 `on_msg`（不泄漏）。
    ///
    /// # Errors
    /// - `Closed`：Runtime 已 `Stopped`（§3.2.1 写操作封闭列举含 `subscribe`）；
    /// - `StaleHandle`：`ep` 非本 Runtime 存活端点；
    /// - `InvalidArgument`：纯出站端点（无监听地址，`listen()` 返回 `None`）——没有可接管的入站连接（c-abi :225）；
    /// - `InvalidState`：该端点已启用**拉取**（`endpoint_recv`），推送与拉取二选一（§6.4）。
    ///
    /// 错误优先级：句柄 → 纯出站 → 互斥。
    ///
    /// **订阅句柄（`iocomm_subscription_t`）推迟**：本层返回 `ErrorCode`（安装成功 = `Ok`）；C ABI 的
    /// `*out_sub` 写 `0`、`iocomm_unsubscribe` 对接随订阅句柄子系统落地（见模块文档「未覆盖」）。
    pub fn endpoint_subscribe(
        &mut self,
        ep: u64,
        on_msg: impl Fn(Message) + Send + 'static,
    ) -> ErrorCode {
        if self.shared.state() == RuntimeState::Stopped {
            return ErrorCode::Closed;
        }
        // 句柄校验 + 纯出站端点判定（无监听地址 → 无可接管入站连接 → INVALID_ARGUMENT，c-abi :225）。
        match self.ctx.objects.get(ep, Kind::Endpoint) {
            Ok(Object::Endpoint(e)) => {
                if e.listen().is_none() {
                    return ErrorCode::InvalidArgument;
                }
            }
            _ => return ErrorCode::StaleHandle,
        }
        // 推/拉二选一（§6.4）：本端点已启用拉取 → 订阅不可用（先 recv 再 subscribe）。
        if self.ctx.ep_pull_mode.contains(&ep) {
            return ErrorCode::InvalidState;
        }
        // 端点级持有（N-38）：此后交付的入站成员 to_endpoint=true 并路由到端点；安装回调。
        self.ctx.ep_recv_mode.insert(ep);
        self.ctx.ep_on_msg.insert(ep, Box::new(on_msg));
        // 补交订阅前已到达的滞留消息（通常空跑——首订阅时端点无 to_endpoint 成员）。
        self.drain_endpoint_members(ep);
        ErrorCode::Ok
    }

    /// 端点级推送补排空：对端点既有 `to_endpoint` 成员的接收队列各 drain 一次（与 `conn_subscribe` 的
    /// sync-drain 对称）。首订阅时端点无 `to_endpoint` 成员，通常空跑；重订阅时补交滞留消息。
    fn drain_endpoint_members(&mut self, ep: u64) {
        let Some(handles) = self.ctx.members.get(&ep).cloned() else {
            return;
        };
        // 先收集需要排空的 recv_id（避免「借 objects 调用 drain_recv 需 &mut self」的借用冲突）。
        let mut rids = Vec::new();
        for h in handles {
            if let Ok(Object::Conn(c)) = self.ctx.objects.get(h, Kind::Conn) {
                if c.to_endpoint {
                    rids.push(c.recv_id);
                }
            }
        }
        for rid in rids {
            self.ctx.drain_recv(rid);
        }
    }

    /// 端点的成员连接数（入站成员 + `ep_owner == ep` 出站成员；供 AC-104 / AC-39 / N-24 断言）。
    ///
    /// # Errors
    /// `StaleHandle`：`ep` 非本 Runtime 存活端点。
    pub fn conn_count(&self, ep: u64) -> Result<u32, ErrorCode> {
        self.ctx
            .objects
            .get(ep, Kind::Endpoint)
            .map_err(ErrorCode::from)?;
        // 窄化：members[ep] 只收集 `insert` 成功的连接句柄，故 len ≤ 存活连接数 ≤ max_handles（准入上限）；
        // `HandleTable::new` 已保证 max_handles ≤ MAX_HANDLES = MAX_INDEX < 2^32，故 `as u32` 无损。
        Ok(self.ctx.members.get(&ep).map_or(0, |v| v.len()) as u32)
    }

    /// 销毁连接（摘除对象、排空索引与成员成员资格；drop 两端 → 对端经通道 `Disconnected` 自然感知）。
    ///
    /// # Errors
    /// `StaleHandle`：非 conn 句柄/已失效。
    pub fn conn_destroy(&mut self, conn: u64) -> ErrorCode {
        match self.ctx.objects.remove(conn, Kind::Conn) {
            Ok(Object::Conn(c)) => {
                self.ctx.recv_index.remove(&c.recv_id);
                // 从所属端点的扇出集合摘除；端点可能已先销毁（`members` 无该项）——安全 no-op。
                if let Some(ep) = c.owner_ep {
                    if let Some(v) = self.ctx.members.get_mut(&ep) {
                        v.retain(|&h| h != conn);
                        if v.is_empty() {
                            self.ctx.members.remove(&ep);
                        }
                    }
                }
                ErrorCode::Ok
            }
            // `remove` 已按 Kind 守卫，此臂实际不可达。
            _ => ErrorCode::StaleHandle,
        }
    }

    /// 销毁端点（释放其句柄名额、代际 +1，旧句柄失效）。
    ///
    /// inproc 监听端点的名字与路由随对象 `Drop` 释放（`InprocListener` + `RouteGuard`），**同名可随后重建**。
    /// 移除其成员索引项（**不**级联关闭其上连接——级联语义见模块文档「未覆盖」）。
    ///
    /// # Errors
    /// `StaleHandle`：句柄无效 / 已销毁 / 非本 Runtime / 种类非 endpoint。
    pub fn endpoint_destroy(&mut self, handle: u64) -> ErrorCode {
        match self.ctx.objects.remove(handle, Kind::Endpoint) {
            Ok(_) => {
                self.ctx.members.remove(&handle);
                self.ctx.ep_recv_mode.remove(&handle);
                self.ctx.ep_pull_mode.remove(&handle);
                self.ctx.ep_on_msg.remove(&handle);
                ErrorCode::Ok
            }
            Err(e) => e,
        }
    }

    /// 当前存活端点数（按种计数，连接不计入；对齐 c-abi `endpoint_count`）。
    pub fn endpoint_count(&self) -> u32 {
        self.ctx.objects.count(Kind::Endpoint)
    }

    /// 取端点名（按句柄与 `Kind::Endpoint` 校验）。
    ///
    /// # Errors
    /// `StaleHandle`：句柄无效 / 已销毁 / 非本 Runtime / 种类不符。
    pub fn endpoint_name(&self, handle: u64) -> Result<&str, ErrorCode> {
        match self.ctx.objects.get(handle, Kind::Endpoint) {
            Ok(Object::Endpoint(ep)) => Ok(ep.name()),
            Ok(Object::Conn(_)) => Err(ErrorCode::StaleHandle),
            Err(e) => Err(e.into()),
        }
    }

    /// 按名字查询本地端点句柄（FR-1.3 / C ABI `endpoint_lookup`）。
    ///
    /// **只查本 Runtime 的端点表**（远端可寻址身份按名精确匹配）；名字格式非法 → `InvalidArgument`
    /// （与「查无此名」是两类事）；未找到 → `NotFound`。只读、与 Runtime 状态无关（Stopped 下可用）。
    ///
    /// # Errors
    /// `InvalidArgument`：名字格式非法（空 / 超 255 B / 含 NUL / 空 `/` 段）；`NotFound`：本 Runtime 无此名端点。
    pub fn endpoint_lookup(&self, name: &str) -> Result<u64, ErrorCode> {
        validate_endpoint_name(name)?;
        for h in self.ctx.objects.handles_of(Kind::Endpoint) {
            if let Ok(Object::Endpoint(ep)) = self.ctx.objects.get(h, Kind::Endpoint) {
                if ep.name() == name {
                    return Ok(h);
                }
            }
        }
        Err(ErrorCode::NotFound)
    }

    /// 按序号枚举本地端点句柄（FR-1.3 / C ABI `endpoint_get`）。
    ///
    /// `index` **0 基**，按句柄表**槽位下标升序**（跳过空槽）取第 `index` 个存活端点；越界 → `NotFound`。
    /// 只读、与 Runtime 状态无关（Stopped 下可用）。
    ///
    /// # Errors
    /// `NotFound`：`index` ≥ 存活端点数（越界）。
    pub fn endpoint_get(&self, index: u32) -> Result<u64, ErrorCode> {
        self.ctx
            .objects
            .handles_of(Kind::Endpoint)
            .nth(index as usize)
            .ok_or(ErrorCode::NotFound)
    }

    /// 三态查询端点名占用情况（空闲 / 本进程持有 / 他进程持有；FR-1.5 / C ABI `endpoint_name_state`）。
    ///
    /// 经进程级 [`NameLock::global`] 探测：本地表（覆盖本进程**全部 Runtime**）命中 → `HeldBySelf`；
    /// 否则非破坏性探 OS 命名对象 → `HeldByOther` / `Free`。名字格式非法 → `InvalidArgument`。
    /// **仅用于注册前探测与诊断**——`create` 的返回值才是权威（架构 §6.4，probe→create 间有 TOCTOU）。
    /// 只读、与 Runtime 状态无关（Stopped 下可用）。
    ///
    /// **`&self` 不使用运行时句柄**——该查询只关心名字的跨进程占用，与具体 Runtime 的端点表无关。
    ///
    /// # Errors
    /// `InvalidArgument`：名字格式非法；`Internal`：OS 探测本身确证失败（Linux 非 `AddrInUse` 的 bind 失败）；
    /// 无法确证「不存在」的情形（如 Windows 访问被拒）按安全侧保守判 `HeldByOther`、不报错。
    pub fn endpoint_name_state(&self, name: &str) -> Result<NameState, ErrorCode> {
        validate_endpoint_name(name)?;
        NameLock::global().probe(name)
    }

    /// 查询端点实际监听的地址（C ABI `endpoint_local_addr`；FR-8.12）。
    ///
    /// 返回**原始监听值**（不是发现表的通告值）：inproc 监听端点返回进程内 `listen_addr` 名字；
    /// tcp/unix/pipe 监听端点返回其**配置的原始 `listen_addr`**。纯出站端点（无 `listen`）→ `InvalidState`。
    ///
    /// **M1 实现口径（PARTIAL）**：tcp/unix/pipe 的 bind 尚未落地（见 [`crate::endpoint`] 模块文档），故这三类
    /// 仅**登记**监听配置、不真正打开 socket——本函数对其返回**原样配置值**（如 `"0.0.0.0:0"`，端口 0 **不**被替换为
    /// 实际端口）。待 bind 落地后，本函数改为返回「端口 0 → 实际端口、通配地址原样保留」以完整满足 FR-8.12；
    /// 届时为本函数唯一需改动的实现点。inproc 无 socket、「名字即地址」，已是完整语义。
    ///
    /// 只读、与 Runtime 状态无关（Stopped 下可用；c-abi §4 只读白名单含 `endpoint_local_addr`）。
    ///
    /// # Errors
    /// `StaleHandle`：句柄无效 / 已销毁 / 非本 Runtime / 种类不符；`InvalidState`：纯出站端点无监听地址
    /// （c-abi §5.1c 规则 1 / AC-110①）。
    pub fn endpoint_local_addr(&self, handle: u64) -> Result<&str, ErrorCode> {
        let ep = match self.ctx.objects.get(handle, Kind::Endpoint) {
            Ok(Object::Endpoint(ep)) => ep,
            Ok(Object::Conn(_)) => return Err(ErrorCode::StaleHandle),
            Err(e) => return Err(e.into()),
        };
        // inproc 监听：运行时状态里持有实际名字（`§5.1b`：inproc 的 local_addr 返回名字）。
        if let Some(ip) = ep.inproc() {
            return Ok(ip.addr.as_str());
        }
        // 其余监听（tcp/unix/pipe，bind 未落地）：返回配置的原始 listen_addr（PARTIAL，见方法文档）。
        // 纯出站端点（listen == None）→ 无监听地址可报。
        ep.listen()
            .map(|l| l.addr.as_str())
            .ok_or(ErrorCode::InvalidState)
    }

    /// 驱动一轮 loop（manual；首次调用记录 loop 线程）。语义对齐 C ABI `run_once`：
    /// 有工作（含纯唤醒）→ `OK`；纯空闲 → `TIMEOUT`（正常事件）；poll 故障 → `INTERNAL`。
    /// 不限状态（`Created` / `Running` / `Stopped` 均可，N-110）。
    pub fn run_once(&mut self, timeout_ms: u64) -> ErrorCode {
        self.shared.record_loop_thread();
        self.ev.run_once(&mut self.ctx, timeout_ms)
    }

    /// 循环 `run_once` 至累计时长达标（manual）。`duration_ms == 0` → `OK` 空操作；从不返回 `TIMEOUT`。
    pub fn run_for(&mut self, duration_ms: u64) -> ErrorCode {
        self.shared.record_loop_thread();
        self.ev.run_for(&mut self.ctx, duration_ms)
    }

    /// 热重配置（**骨架语义**：仅同步更新本对象持有的 [`TuneConfig`]，未投递 loop）。
    ///
    /// `update` 中 `0` 字段 = 保持当前值；非 `0` 须落在区间否则 `INVALID_ARGUMENT`；`Stopped` → `CLOSED`。
    pub fn reconfigure(&mut self, update: &TuneConfig) -> ErrorCode {
        if self.shared.state() == RuntimeState::Stopped {
            return ErrorCode::Closed;
        }
        if let Err(e) = validate_tune(update) {
            return e;
        }
        if update.send_queue_max != 0 {
            self.tune.send_queue_max = update.send_queue_max;
        }
        if update.recv_queue_max != 0 {
            self.tune.recv_queue_max = update.recv_queue_max;
        }
        if update.max_message_size != 0 {
            self.tune.max_message_size = update.max_message_size;
        }
        if update.queue_budget_bytes != 0 {
            self.tune.queue_budget_bytes = update.queue_budget_bytes;
        }
        if update.queue_total_bytes != 0 {
            self.tune.queue_total_bytes = update.queue_total_bytes;
        }
        ErrorCode::Ok
    }

    /// 销毁（消费 `self`）：置 `destroyed`（此后共享句柄 → `STALE_HANDLE`）、归还 label。经 [`Drop`]。
    pub fn destroy(self) {
        // 实际清理在 Drop：置 destroyed + release label。
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.shared.destroyed.store(true, Ordering::SeqCst);
        self.alloc.release(self.shared.label);
    }
}

#[cfg(test)]
mod tests {
    //! 测试设计（test-author）：
    //! - CONTRACT：三态状态机（Created→Running→Stopped、start 幂等、Stopped 上 start→CLOSED）；
    //!   loop 线程上 `stop`/`drain(>0)`→WOULD_DEADLOCK；`run_once` 空闲→TIMEOUT / 有任务→OK / 跨线程唤醒→OK 及时；
    //!   `run_for(0)`→OK、`run_for(40)` 空闲→OK 且实耗≈满；label 两存活不同、drop 后复用、耗尽→RESOURCE_EXHAUSTED。
    //! - BVA：构造校验各越界→INVALID_ARGUMENT；Owned→NOT_SUPPORTED；node_id==0→INVALID_ARGUMENT；默认值解析。
    //! - DIST：`RuntimeShared` 为 Send（跨线程调 stop/wakeup/state 验证）；任务投递后本轮 OK。
    use super::*;
    use iocomm_core::handle::MAX_LABEL;
    use std::time::{Duration, Instant};

    /// 线程模型硬约束：`RuntimeShared` 必须 `Send + Sync`（跨线程控制面）。
    /// 这是编译期判定——若 `RuntimeShared` 未来引入非 `Send`/`Sync` 字段即在此 fail。
    /// （`Runtime: !Send` 是结构事实：它含 `Box<dyn Clock>`，无法被 `Send`，无需也无可静态「断言」。）
    const _: fn() = || {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<RuntimeShared>();
    };

    fn leak_alloc() -> &'static LabelAllocator {
        Box::leak(Box::new(LabelAllocator::new()))
    }

    fn make(config: RuntimeConfig, alloc: &'static LabelAllocator) -> Result<Runtime, ErrorCode> {
        Runtime::new_inner(
            config,
            Box::new(SystemClock),
            Box::new(SystemWallClock),
            alloc,
        )
    }

    /// 同 [`make`]，但注入指定挂钟（用于断言 `timestamp_ns` 随注入的挂钟推进，§7 T2）。
    fn make_with_wall(
        config: RuntimeConfig,
        wall: Box<dyn WallClock>,
        alloc: &'static LabelAllocator,
    ) -> Result<Runtime, ErrorCode> {
        Runtime::new_inner(config, Box::new(SystemClock), wall, alloc)
    }

    /// 仅取消息 payload（测试辅助：多数断言只关心字节）。
    fn body(m: &Message) -> &[u8] {
        &m.payload
    }

    /// 从 `Result<Option<Message>, _>` 取出 `Some(payload)` 用于比较；非 `Some` 时返回可读 panic。
    fn payload_of(r: Result<Option<Message>, ErrorCode>) -> Vec<u8> {
        match r {
            Ok(Some(m)) => m.payload,
            other => panic!("期望 Ok(Some(_))，实为 {:?}", other.err()),
        }
    }

    fn valid() -> RuntimeConfig {
        RuntimeConfig::default()
    }

    #[test]
    fn defaults_are_resolved() {
        let rt = make(valid(), leak_alloc()).unwrap();
        let t = rt.tune();
        assert_eq!(t.send_queue_max, DEFAULT_SEND_QUEUE_MAX);
        assert_eq!(t.recv_queue_max, DEFAULT_RECV_QUEUE_MAX);
        assert_eq!(t.max_message_size, DEFAULT_MAX_MESSAGE_SIZE);
        assert_eq!(t.queue_budget_bytes, DEFAULT_QUEUE_BUDGET_BYTES);
        assert_eq!(t.queue_total_bytes, DEFAULT_QUEUE_TOTAL_BYTES);
        assert_eq!(rt.node_id(), 1);
        assert_eq!(rt.node_name(), "");
        assert_eq!(rt.state(), RuntimeState::Created);
    }

    #[test]
    fn rejects_bad_config() {
        let a = leak_alloc();
        let mut c = valid();
        c.node_id = 0;
        assert_eq!(make(c, a).err(), Some(ErrorCode::InvalidArgument));

        let mut c = valid();
        c.driver_mode = DriverMode::Owned;
        assert_eq!(make(c, a).err(), Some(ErrorCode::NotSupported));

        let mut c = valid();
        c.max_handles = MAX_HANDLES + 1;
        assert_eq!(make(c, a).err(), Some(ErrorCode::InvalidArgument));

        let mut c = valid();
        c.tune.max_message_size = MIN_MAX_MESSAGE_SIZE - 1; // 55 < 56
        assert_eq!(make(c, a).err(), Some(ErrorCode::InvalidArgument));

        let mut c = valid();
        c.tune.max_message_size = MAX_MAX_MESSAGE_SIZE + 1; // > 1 GiB
        assert_eq!(make(c, a).err(), Some(ErrorCode::InvalidArgument));

        let mut c = valid();
        c.tune.queue_budget_bytes = MIN_QUEUE_BYTES - 1; // < 1 KiB
        assert_eq!(make(c, a).err(), Some(ErrorCode::InvalidArgument));

        let mut c = valid();
        c.tune.queue_total_bytes = MIN_QUEUE_BYTES - 1; // < 1 KiB
        assert_eq!(make(c, a).err(), Some(ErrorCode::InvalidArgument));

        // 边界恰好合法：max_message_size = 56 / 恰好 1 GiB、队列预算 = 1 KiB。
        let mut c = valid();
        c.tune.max_message_size = MIN_MAX_MESSAGE_SIZE;
        assert!(make(c, a).is_ok());
        let mut c = valid();
        c.tune.max_message_size = MAX_MAX_MESSAGE_SIZE; // 恰好 1 GiB（含）
        assert!(make(c, a).is_ok());
        let mut c = valid();
        c.tune.queue_budget_bytes = MIN_QUEUE_BYTES;
        assert!(make(c, a).is_ok());
    }

    #[test]
    fn state_machine_transitions() {
        let rt = make(valid(), leak_alloc()).unwrap();
        assert_eq!(rt.state(), RuntimeState::Created);
        assert_eq!(rt.start(), ErrorCode::Ok);
        assert_eq!(rt.state(), RuntimeState::Running);
        assert_eq!(rt.start(), ErrorCode::Ok, "Running 上 start 幂等");
        assert_eq!(rt.stop(0), ErrorCode::Ok);
        assert_eq!(rt.state(), RuntimeState::Stopped);
        assert_eq!(rt.stop(0), ErrorCode::Ok, "stop 幂等");
        assert_eq!(rt.start(), ErrorCode::Closed, "Stopped 不可重启");
    }

    #[test]
    fn stop_and_drain_deadlock_on_loop_thread() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        // 首次 run_once 把当前线程记为 loop 线程（timeout=0 不阻塞）。
        let _ = rt.run_once(0);
        assert_eq!(rt.stop(1_000), ErrorCode::WouldDeadlock);
        assert_eq!(rt.drain(1_000), ErrorCode::WouldDeadlock);
        // timeout_ms = 0 不等待，不返回 WOULD_DEADLOCK。
        assert_eq!(rt.stop(0), ErrorCode::Ok);
        assert_eq!(rt.drain(0), ErrorCode::Ok);
    }

    #[test]
    fn shared_is_send_control_from_other_thread() {
        // 证明 RuntimeShared: Send——克隆到子线程调 stop(0) / wakeup() / 读 state。
        let rt = make(valid(), leak_alloc()).unwrap();
        let shared = rt.shared();
        let h = thread::spawn(move || {
            assert_eq!(shared.wakeup(), ErrorCode::Ok);
            assert_eq!(shared.stop(0), ErrorCode::Ok);
            shared.state()
        });
        let st = h.join().unwrap();
        assert_eq!(st, RuntimeState::Stopped, "子线程 stop(0) 后应为 Stopped");
        assert_eq!(rt.state(), RuntimeState::Stopped);
    }

    #[test]
    fn run_once_idle_is_timeout_then_task_is_ok() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        assert_eq!(
            rt.run_once(0),
            ErrorCode::Timeout,
            "空循环非阻塞一轮 = 空闲"
        );
        // 同线程先投递任务，再驱动一轮：步骤 1 执行任务 → OK。
        rt.control().spawn(|_ctx: &mut RuntimeObjects| {}).unwrap();
        assert_eq!(rt.run_once(0), ErrorCode::Ok);
    }

    #[test]
    fn cross_thread_wakeup_makes_run_once_ok() {
        // 计时断言（DET-002 显式例外）：本用例验证的是**真实墙钟时长**（唤醒须在远小于阻塞预算内返回），
        // 必须用真实 `Instant` 而非注入时钟——注入假时钟不会随真实等待推进，无法测「提前返回」。放宽阈值防 CI 抖动。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let shared = rt.shared();
        let h = thread::spawn(move || {
            assert_eq!(shared.wakeup(), ErrorCode::Ok);
        });
        let t0 = Instant::now();
        let rc = rt.run_once(5_000);
        h.join().unwrap();
        assert_eq!(rc, ErrorCode::Ok, "跨线程唤醒应令本轮返回 OK");
        assert!(
            t0.elapsed() < Duration::from_millis(4_000),
            "应被唤醒提前返回，实耗 {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn run_for_zero_is_ok_and_runs_for_duration() {
        // 计时断言（DET-002 显式例外）：`run_for` 的契约就是「累计真实运行时长」，故这是它唯一有意义的观测——
        // 必须真实墙钟；阈值放宽到 25 ms 防慢 CI 抖动。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        assert_eq!(rt.run_for(0), ErrorCode::Ok);
        let t0 = Instant::now();
        assert_eq!(rt.run_for(40), ErrorCode::Ok, "run_for 从不返回 TIMEOUT");
        assert!(
            t0.elapsed() >= Duration::from_millis(25),
            "应实际运行近满时长，实耗 {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn reconfigure_updates_nonzero_fields_and_validates() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        assert_eq!(rt.start(), ErrorCode::Ok);
        // 0 字段保持当前；非 0 生效。
        let upd = TuneConfig {
            max_message_size: 2 << 20, // 2 MiB
            ..TuneConfig::default()
        };
        assert_eq!(rt.reconfigure(&upd), ErrorCode::Ok);
        assert_eq!(rt.tune().max_message_size, 2 << 20);
        assert_eq!(
            rt.tune().send_queue_max,
            DEFAULT_SEND_QUEUE_MAX,
            "0 字段保持不变"
        );
        // 越界 → INVALID_ARGUMENT，且不改变原值。
        let bad = TuneConfig {
            max_message_size: 10,
            ..TuneConfig::default()
        };
        assert_eq!(rt.reconfigure(&bad), ErrorCode::InvalidArgument);
        assert_eq!(rt.tune().max_message_size, 2 << 20);
        // Stopped 后 → CLOSED。
        assert_eq!(rt.stop(0), ErrorCode::Ok);
        assert_eq!(rt.reconfigure(&upd), ErrorCode::Closed);
    }

    #[test]
    fn labels_distinct_and_reused_after_drop() {
        let a = leak_alloc();
        let rt1 = make(valid(), a).unwrap();
        let rt2 = make(valid(), a).unwrap();
        assert_ne!(rt1.label(), rt2.label(), "两存活 Runtime 标签应不同");
        let freed = rt1.label();
        drop(rt1);
        let rt3 = make(valid(), a).unwrap();
        assert_eq!(rt3.label(), freed, "销毁后标签应可被复用");
        let _ = rt2;
        let _ = rt3;
    }

    #[test]
    fn label_exhaustion_returns_resource_exhausted() {
        let a = leak_alloc();
        // 预填至仅剩 1 个空闲 label（总容量 255）。
        let held: Vec<u32> = (0..(MAX_LABEL - 1)).map(|_| a.acquire().unwrap()).collect();
        assert_eq!(held.len(), (MAX_LABEL - 1) as usize);
        let first = make(valid(), a);
        assert!(first.is_ok(), "还剩 1 个标签，首个应成功");
        let second = make(valid(), a);
        assert_eq!(
            second.err(),
            Some(ErrorCode::ResourceExhausted),
            "耗尽后应 RESOURCE_EXHAUSTED"
        );
    }

    #[test]
    fn destroy_marks_shared_stale() {
        let rt = make(valid(), leak_alloc()).unwrap();
        let shared = rt.shared();
        assert_eq!(shared.wakeup(), ErrorCode::Ok, "销毁前可用");
        rt.destroy();
        // 销毁后经共享句柄的任意入口 → STALE_HANDLE（此处以 wakeup 为代表）。
        assert_eq!(shared.wakeup(), ErrorCode::StaleHandle);
        assert_eq!(shared.stop(0), ErrorCode::StaleHandle);
        assert_eq!(shared.start(), ErrorCode::StaleHandle);
    }

    // ── 句柄表集成：端点对象管理（AC-84 / AC-129①）──

    fn ep_cfg(name: &str) -> EndpointConfig {
        EndpointConfig {
            name: name.to_string(),
            ..EndpointConfig::default()
        }
    }

    #[test]
    fn max_handles_admission_runtime_not_counted() {
        // AC-84：max_handles = 1 时首个 endpoint_create 成功、第二个 RESOURCE_EXHAUSTED；
        // Runtime 本身不占名额（否则首个就会失败）。
        let mut c = valid();
        c.max_handles = 1;
        let mut rt = make(c, leak_alloc()).unwrap();
        assert_eq!(rt.endpoint_count(), 0);
        let ep = rt
            .endpoint_create(&ep_cfg(&uniq("a")))
            .expect("首个端点应成功");
        assert_eq!(rt.endpoint_count(), 1);
        assert_eq!(
            rt.endpoint_create(&ep_cfg(&uniq("b"))),
            Err(ErrorCode::ResourceExhausted),
            "第二个应 RESOURCE_EXHAUSTED"
        );
        // 销毁后释放名额，可再建。
        assert_eq!(rt.endpoint_destroy(ep), ErrorCode::Ok);
        assert_eq!(rt.endpoint_count(), 0);
        assert!(rt.endpoint_create(&ep_cfg(&uniq("c"))).is_ok());
    }

    #[test]
    fn handle_carries_runtime_label_enables_cross_runtime_isolation() {
        // AC-129①：A 的句柄带上 A 的标签；在 B 上校验一律失败、且 B 的状态不变。
        let a = leak_alloc();
        let mut ra = make(valid(), a).unwrap();
        let mut rb = make(valid(), a).unwrap();
        assert_ne!(ra.label(), rb.label());
        let a_name = uniq("a-ep");
        let b_name = uniq("b-ep");
        let ep = ra.endpoint_create(&ep_cfg(&a_name)).unwrap(); // A 的 index=1
                                                                // 关键：B 也建一个端点，使其 index=1 槽被占用（与 A 的句柄同 index、同代际、同种类）。
                                                                // 这样把 A 的句柄传给 B 时，索引/代际/种类三项都命中，**标签是唯一能拦下它的守卫**——
                                                                // 否则若 B 无同索引槽，`locate` 会先在 `slots.get()` 处返回，标签维度得不到检验（区分度缺口）。
        let _b_ep = rb.endpoint_create(&ep_cfg(&b_name)).unwrap();
        let b_before = rb.endpoint_count();

        // 在 B 上：销毁 / 取名对 A 的句柄都应 STALE_HANDLE（仅标签不符能触发），且 B 状态不变。
        assert_eq!(rb.endpoint_destroy(ep), ErrorCode::StaleHandle);
        assert_eq!(rb.endpoint_name(ep), Err(ErrorCode::StaleHandle));
        assert_eq!(
            rb.endpoint_count(),
            b_before,
            "B 的对象状态不应被 A 的句柄改变"
        );

        // 对照：同一句柄在 A 上正常工作；B 自己的句柄在 B 上也正常。
        assert_eq!(ra.endpoint_name(ep), Ok(a_name.as_str()));
        assert_eq!(rb.endpoint_name(_b_ep), Ok(b_name.as_str()));
    }

    #[test]
    fn endpoint_lifecycle_and_errors() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        assert_eq!(rt.start(), ErrorCode::Ok);
        let nm = uniq("ep");
        let ep = rt.endpoint_create(&ep_cfg(&nm)).unwrap();
        assert_eq!(rt.endpoint_name(ep), Ok(nm.as_str()));
        // 销毁后旧句柄失效；重复销毁 → STALE_HANDLE。
        assert_eq!(rt.endpoint_destroy(ep), ErrorCode::Ok);
        assert_eq!(rt.endpoint_name(ep), Err(ErrorCode::StaleHandle));
        assert_eq!(rt.endpoint_destroy(ep), ErrorCode::StaleHandle);
        // 非法配置 → INVALID_ARGUMENT，不占名额。
        assert_eq!(
            rt.endpoint_create(&EndpointConfig::default()), // 空名
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(rt.endpoint_count(), 0);
    }

    #[test]
    fn endpoint_create_duplicate_name_is_already_exists() {
        // FR-1.4 / 架构 §6.4：**本进程**已持有同名端点 → AlreadyExists，不注册（第二个不占名额）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let nm = uniq("dup-name");
        let ep = rt.endpoint_create(&ep_cfg(&nm)).unwrap();
        assert_eq!(rt.endpoint_count(), 1);
        assert_eq!(
            rt.endpoint_create(&ep_cfg(&nm)),
            Err(ErrorCode::AlreadyExists),
            "同名第二次 → AlreadyExists（不注册）"
        );
        assert_eq!(rt.endpoint_count(), 1, "失败的第二次不占名额");
        // 销毁首个后名字锁随之释放 → 同名可重建。
        assert_eq!(rt.endpoint_destroy(ep), ErrorCode::Ok);
        assert!(rt.endpoint_create(&ep_cfg(&nm)).is_ok(), "释放后可重建同名");
    }

    #[test]
    fn endpoint_create_closed_when_stopped() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        assert_eq!(rt.stop(0), ErrorCode::Ok);
        assert_eq!(
            rt.endpoint_create(&ep_cfg(&uniq("ep"))),
            Err(ErrorCode::Closed),
            "Stopped 下创建端点是写操作 → CLOSED"
        );
    }

    #[test]
    fn endpoint_lookup_hit_then_not_found_and_invalid() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let nm = uniq("lk");
        let ep = rt.endpoint_create(&ep_cfg(&nm)).unwrap();
        // 命中 → 同一句柄。
        assert_eq!(rt.endpoint_lookup(&nm), Ok(ep));
        // 未建名 → NotFound。
        let other = uniq("lk-miss");
        assert_eq!(rt.endpoint_lookup(&other), Err(ErrorCode::NotFound));
        // 非法名 → InvalidArgument（非 NotFound）。
        assert_eq!(rt.endpoint_lookup(""), Err(ErrorCode::InvalidArgument));
        assert_eq!(rt.endpoint_lookup("a//b"), Err(ErrorCode::InvalidArgument));
        // 销毁后查不到。
        assert_eq!(rt.endpoint_destroy(ep), ErrorCode::Ok);
        assert_eq!(rt.endpoint_lookup(&nm), Err(ErrorCode::NotFound));
    }

    #[test]
    fn endpoint_get_enumeration_zero_based_and_bounds() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let n1 = uniq("get1");
        let n2 = uniq("get2");
        let e1 = rt.endpoint_create(&ep_cfg(&n1)).unwrap();
        let e2 = rt.endpoint_create(&ep_cfg(&n2)).unwrap();
        // 0 基按槽位升序：get(0) 先建、get(1) 后建。
        assert_eq!(rt.endpoint_get(0), Ok(e1));
        assert_eq!(rt.endpoint_get(1), Ok(e2));
        // 越界 → NotFound（2 个端点时 get(2) 越界）。
        assert_eq!(rt.endpoint_get(2), Err(ErrorCode::NotFound));
        // 销毁首个后：get(0) 现为 e2、get(1) 越界。
        assert_eq!(rt.endpoint_destroy(e1), ErrorCode::Ok);
        assert_eq!(rt.endpoint_get(0), Ok(e2));
        assert_eq!(rt.endpoint_get(1), Err(ErrorCode::NotFound));
    }

    #[test]
    fn endpoint_name_state_self_free_other_and_another_runtime() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        // 未用名 → Free。
        let free = uniq("state-free");
        assert_eq!(rt.endpoint_name_state(&free), Ok(NameState::Free));
        // 本 Runtime 建端点 → HeldBySelf。
        let nm = uniq("state");
        let _ep = rt.endpoint_create(&ep_cfg(&nm)).unwrap();
        assert_eq!(rt.endpoint_name_state(&nm), Ok(NameState::HeldBySelf));
        // 非法名 → InvalidArgument。
        assert_eq!(rt.endpoint_name_state(""), Err(ErrorCode::InvalidArgument));
        // 另一 Runtime 持名 → 仍是 HeldBySelf（NameLock::global 本地表覆盖本进程全部 Runtime），
        // 而非 HeldByOther（后者只表示他进程）。
        let mut rt_b = make(valid(), leak_alloc()).unwrap();
        let nm_b = uniq("state-b");
        let _ep_b = rt_b.endpoint_create(&ep_cfg(&nm_b)).unwrap();
        assert_eq!(
            rt.endpoint_name_state(&nm_b),
            Ok(NameState::HeldBySelf),
            "另一 Runtime 持名属本进程 → HeldBySelf，非 HeldByOther"
        );
    }

    #[test]
    fn endpoint_local_addr_inproc_tcp_outbound_and_stale() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        // inproc 监听：返回进程内 listen_addr 名字（§5.1b）。
        let ip_addr = uniq("la-ip");
        let ip = rt
            .endpoint_create(&inproc_cfg(&uniq("la-ip-ep"), &ip_addr))
            .unwrap();
        assert_eq!(rt.endpoint_local_addr(ip), Ok(ip_addr.as_str()));

        // tcp 监听（bind 未落地）：返回配置的原始 listen_addr，端口 0 不做实际替换（PARTIAL，见方法文档）。
        let tcp = rt
            .endpoint_create(&EndpointConfig {
                name: uniq("la-tcp-ep"),
                listen_transport: Some("tcp".to_string()),
                listen_addr: Some("0.0.0.0:0".to_string()),
                ..EndpointConfig::default()
            })
            .unwrap();
        assert_eq!(rt.endpoint_local_addr(tcp), Ok("0.0.0.0:0"));

        // 纯出站端点（无 listen）→ InvalidState（无监听地址，AC-110①）。
        let out = rt.endpoint_create(&ep_cfg(&uniq("la-out"))).unwrap();
        assert_eq!(rt.endpoint_local_addr(out), Err(ErrorCode::InvalidState));

        // 销毁后 → StaleHandle。
        assert_eq!(rt.endpoint_destroy(ip), ErrorCode::Ok);
        assert_eq!(rt.endpoint_local_addr(ip), Err(ErrorCode::StaleHandle));

        // 跨 Runtime：A 的端点句柄在 B 上 → StaleHandle（AC-129①，标签校验先于对象访问）。
        let rt_b = make(valid(), leak_alloc()).unwrap();
        assert_eq!(rt_b.endpoint_local_addr(tcp), Err(ErrorCode::StaleHandle));
    }

    // ── inproc connect/accept 闭环（AC-80 / AC-81 / AC-82 / AC-129①）──
    //
    // 测试设计（test-author）：
    // - CONTRACT（外部规格为期望来源，非实现自证）：
    //   * AC-80：两 Runtime 双向收发字节一致；接收回调不在发送者栈——以「回调线程 id == 本端 loop 线程、
    //     ≠ 对端线程」断言（规格 FR-3.7「回调只在接收方 loop 线程、绝不在 send 调用栈内」）。单 Runtime 自连
    //     `self_loopback_bidirectional_bytes` 覆盖同一收发热路径（同线程，无需跨线程协调）。
    //   * AC-81：同进程重名 inproc listen_addr → AlreadyExists；销毁后同名可重建（名字随 InprocEndpoint Drop 释放）。
    //   * AC-82：conn_send 超 max_message_size → 同步 TooLarge（边界两侧：max+1 拒 / ==max 过）；publish_local+inproc
    //     → InvalidArgument 且名字未占用（随后同名合法创建成功）。
    //   * AC-129①（连接维度）：同 index/代际/种类的连接句柄在两 Runtime 间仅标签可区分 → 跨端一律 StaleHandle。
    // - BVA：conn_send 背压（recv_queue_max=2：满→WouldBlock、已写两条不丢且保序）；§6.4 subscribe/recv 二选一。
    // - 期望值来源：错误码可追溯 c-abi §5.1b / §5.2 / §6.4 与 AC-80/81/82/129 条目。
    // - 未覆盖（推迟项，见模块文档）：发送队列/溢出策略、断开排空窗口与事件、端点级推送/扇出、分帧。
    // - DIST/确定性：全局 name_table/route 为单例，用例一律用 `uniq()` 唯一名；跨线程 wait 用 mpsc / run_once+yield+截止
    //   时刻（无固定 sleep）。

    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    /// 进程内唯一名字（全局 name_table / route 为单例，并行测试需唯一）。
    fn uniq(tag: &str) -> String {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        format!("{tag}-{pid}-{n}")
    }

    fn inproc_cfg(name: &str, addr: &str) -> EndpointConfig {
        EndpointConfig {
            name: name.to_string(),
            listen_transport: Some("inproc".to_string()),
            listen_addr: Some(addr.to_string()),
            ..EndpointConfig::default()
        }
    }

    /// 驱动 `rt` 的 loop 直到 `done()` 为真（yield + 截止时刻；无固定 sleep）。
    fn drive_until(rt: &mut Runtime, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            let _ = rt.run_once(10);
            assert!(Instant::now() < deadline, "驱动超时：条件未在 10s 内满足");
        }
    }

    /// 同 [`drive_until`]，但判据需要 `&mut rt`（谓词直接读写同一 Runtime，顺序借用）。
    fn drive_until_rt(rt: &mut Runtime, mut done: impl FnMut(&mut Runtime) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(rt) {
            let _ = rt.run_once(10);
            assert!(Instant::now() < deadline, "驱动超时：条件未在 10s 内满足");
        }
    }

    /// 单 Runtime 自连（FR-3.5）：建 inproc 端点 `addr` + accept 回调 + 纯出站宿主端点，`connect` 自己的端点，
    /// 驱动直到 accept 回调交付入站连接。返回 `(outbound_conn, inbound_conn)`。
    ///
    /// 端点名用 [`uniq`] 唯一化：端点名受跨进程唯一性锁约束（架构 §6.4），并行测试共享固定名会在
    /// `endpoint_create` 报 `AlreadyExists`。
    fn self_connected(rt: &mut Runtime, addr: &str) -> (u64, u64) {
        let ep = rt.endpoint_create(&inproc_cfg(&uniq("svc"), addr)).unwrap();
        let owner = rt.endpoint_create(&ep_cfg(&uniq("owner"))).unwrap();
        let inbound = Arc::new(Mutex::new(None::<u64>));
        let inbound_cb = Arc::clone(&inbound);
        assert_eq!(
            rt.endpoint_accept(ep, move |_local, conn, _peer| {
                *inbound_cb.lock().unwrap() = Some(conn);
            }),
            ErrorCode::Ok
        );
        // connect 必须先于首次 run_once（否则 WouldDeadlock）。
        let out = rt.connect(owner, "inproc", addr, 0).unwrap();
        drive_until(rt, || inbound.lock().unwrap().is_some());
        let inp = inbound.lock().unwrap().unwrap();
        (out, inp)
    }

    #[test]
    fn endpoint_accept_outbound_only_is_invalid_argument() {
        // 纯出站端点（无监听地址）没有可交付的入站连接 → endpoint_accept 返 InvalidArgument
        // （c-abi §3.2.1:224，明写「无 INVALID_STATE」）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let out_only = rt.endpoint_create(&ep_cfg(&uniq("accept-o-only"))).unwrap();
        assert_eq!(
            rt.endpoint_accept(out_only, |_l, _c, _p| {}),
            ErrorCode::InvalidArgument,
            "纯出站端点 → InvalidArgument（c-abi :224）"
        );
    }

    #[test]
    fn ac81_duplicate_inproc_name_is_already_exists_then_reusable() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("dup");
        // 端点名与 listen_addr 是两套命名空间：两端点**名字不同**、**listen_addr 相同** → 由 inproc 名字表判重。
        let ep = rt
            .endpoint_create(&inproc_cfg(&uniq("svc"), &addr))
            .unwrap();
        // 同 listen_addr（不同端点名）→ AlreadyExists（AC-81）。
        assert_eq!(
            rt.endpoint_create(&inproc_cfg(&uniq("other"), &addr)),
            Err(ErrorCode::AlreadyExists)
        );
        // 销毁首个 → 同名可重建（名字随 InprocEndpoint 的 Drop 释放）。
        assert_eq!(rt.endpoint_destroy(ep), ErrorCode::Ok);
        assert!(rt
            .endpoint_create(&inproc_cfg(&uniq("again"), &addr))
            .is_ok());
    }

    #[test]
    fn ac82_too_large_synchronous() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (out, _inp) = self_connected(&mut rt, &uniq("tl"));
        let too_big = rt.tune().max_message_size as usize + 1;
        assert_eq!(
            rt.conn_send(out, &vec![0u8; too_big]),
            Err(ErrorCode::TooLarge),
            "超 max_message_size → 同步 TOO_LARGE"
        );
        // 恰好等于上限可通过（不强求对端消费）。
        let at_limit = rt.tune().max_message_size as usize;
        assert!(rt.conn_send(out, &vec![0u8; at_limit]).is_ok());
    }

    #[test]
    fn ac82_publish_local_inproc_is_invalid_argument() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("pub");
        let cfg = EndpointConfig {
            name: uniq("svc"),
            listen_transport: Some("inproc".to_string()),
            listen_addr: Some(addr.clone()),
            publish_local: true,
            ..EndpointConfig::default()
        };
        assert_eq!(rt.endpoint_create(&cfg), Err(ErrorCode::InvalidArgument));
        // 名字未被占用：随后合法创建应成功（违 §5.1c「失败不留半登记」）。端点名须与上面不同（跨进程名字锁）。
        assert!(rt
            .endpoint_create(&inproc_cfg(&uniq("svc2"), &addr))
            .is_ok());
    }

    #[test]
    fn self_loopback_bidirectional_bytes() {
        // 同一 Runtime 自连：出站半发 → 入站半收，入站半发 → 出站半收。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (out, inp) = self_connected(&mut rt, &uniq("loop"));
        let got_in = Arc::new(Mutex::new(None::<Vec<u8>>));
        let got_in2 = Arc::clone(&got_in);
        assert_eq!(
            rt.conn_subscribe(inp, move |m| *got_in2.lock().unwrap() = Some(m.payload)),
            ErrorCode::Ok
        );
        let got_out = Arc::new(Mutex::new(None::<Vec<u8>>));
        let got_out2 = Arc::clone(&got_out);
        assert_eq!(
            rt.conn_subscribe(out, move |m| *got_out2.lock().unwrap() = Some(m.payload)),
            ErrorCode::Ok
        );
        rt.conn_send(out, b"hello").unwrap();
        rt.conn_send(inp, b"world").unwrap();
        drive_until(&mut rt, || {
            got_in.lock().unwrap().is_some() && got_out.lock().unwrap().is_some()
        });
        assert_eq!(got_in.lock().unwrap().as_deref(), Some(&b"hello"[..]));
        assert_eq!(got_out.lock().unwrap().as_deref(), Some(&b"world"[..]));
    }

    // ── 消息信封元数据（Message: sequence / timestamp_ns / correlation_id / from / source_node）──
    // 测试设计（test-author）：
    // - CONTRACT（wire-format §3 / c-abi §6.3）：sequence per-conn 单调从 1 起、重连重置；
    //   timestamp_ns 取**挂钟**（非单调钟）；correlation_id 透传；from/source_node 接收侧投递点填；
    //   source_node == 发送方 node_id（inproc 经 peer_node_id）；扇出 WouldBlock 成员不消耗 seq（无空洞）。

    #[test]
    fn message_sequence_advances_per_conn_and_from_source_node_set() {
        // 本 Runtime 自连：from = 接收侧连接句柄、source_node = 自身 node_id（自连对端即本 Runtime）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let node = rt.node_id();
        let (out, inp) = self_connected(&mut rt, &uniq("meta"));
        // inp 是 B 侧入站连接；从 out 发出的消息到达 inp 的接收队列，conn_recv(inp) 取出。
        rt.conn_send(out, b"a").unwrap();
        rt.conn_send(out, b"b").unwrap();
        let m1 = rt.conn_recv(inp).unwrap().unwrap();
        let m2 = rt.conn_recv(inp).unwrap().unwrap();
        assert_eq!(
            (body(&m1), m1.sequence),
            (b"a".as_ref(), 1),
            "第 1 条 sequence=1"
        );
        assert_eq!(
            (body(&m2), m2.sequence),
            (b"b".as_ref(), 2),
            "第 2 条 sequence=2"
        );
        assert_eq!(m1.from, inp, "from = 接收侧连接句柄");
        assert_eq!(
            m1.source_node, node,
            "source_node = 发送方 node_id（自连即本 Runtime）"
        );
        assert_eq!(m2.from, inp);
        assert_eq!(m2.source_node, node);
    }

    #[test]
    fn message_sequence_resets_on_new_connection() {
        // per-connection sequence：两条独立连接各自从 1 起计数（互不影响）——证明序号是 per-conn 而非全局。
        // 两条连接须在首次 run_once 前都建好（connect 在 loop 线程上 → WouldDeadlock）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr1 = uniq("reset1");
        let addr2 = uniq("reset2");
        // 端点 1：监听 + accept + connect（self_connected 内部 connect 后即 drive_until，故第二套不能用 self_connected —
        // 那把 loop 线程定住后再 connect 会 WouldDeadlock。故两套 connect 都先于任何 driving）。
        let b1 = rt
            .endpoint_create(&inproc_cfg(&uniq("svc1"), &addr1))
            .unwrap();
        let b2 = rt
            .endpoint_create(&inproc_cfg(&uniq("svc2"), &addr2))
            .unwrap();
        let inb1 = Arc::new(Mutex::new(None::<u64>));
        let inb2 = Arc::new(Mutex::new(None::<u64>));
        {
            let s = Arc::clone(&inb1);
            rt.endpoint_accept(b1, move |_l, c, _p| *s.lock().unwrap() = Some(c));
        }
        {
            let s = Arc::clone(&inb2);
            rt.endpoint_accept(b2, move |_l, c, _p| *s.lock().unwrap() = Some(c));
        }
        let o1 = rt.endpoint_create(&ep_cfg(&uniq("o1"))).unwrap();
        let o2 = rt.endpoint_create(&ep_cfg(&uniq("o2"))).unwrap();
        let out1 = rt.connect(o1, "inproc", &addr1, 0).unwrap();
        let out2 = rt.connect(o2, "inproc", &addr2, 0).unwrap();
        drive_until(&mut rt, || {
            inb1.lock().unwrap().is_some() && inb2.lock().unwrap().is_some()
        });
        let inp1 = inb1.lock().unwrap().unwrap();
        let inp2 = inb2.lock().unwrap().unwrap();
        // 各发两条：两条连接各自 sequence 1,2（per-conn）。
        rt.conn_send(out1, b"a1").unwrap();
        rt.conn_send(out1, b"a2").unwrap();
        rt.conn_send(out2, b"b1").unwrap();
        assert_eq!(rt.conn_recv(inp1).unwrap().unwrap().sequence, 1);
        assert_eq!(rt.conn_recv(inp1).unwrap().unwrap().sequence, 2);
        assert_eq!(
            rt.conn_recv(inp2).unwrap().unwrap().sequence,
            1,
            "另一条连接 sequence 独立，从 1 起"
        );
    }

    #[test]
    fn message_timestamp_tracks_injected_wall_clock() {
        // 注入 FakeWall：timestamp_ns 取挂钟原值、随推进变化（证明取的是挂钟，而非 EventLoop 的单调 Clock）。
        // FakeWall 为 AtomicU64（Send+Sync）；`Arc<FakeWall>: WallClock`，故一份 `Box` 注入、一份留测试侧推进。
        let wall = Arc::new(iocomm_core::clock::FakeWall::new(1_000_000));
        let mut rt = make_with_wall(valid(), Box::new(Arc::clone(&wall)), leak_alloc()).unwrap();
        let (out, inp) = self_connected(&mut rt, &uniq("ts"));
        rt.conn_send(out, b"a").unwrap();
        let m1 = rt.conn_recv(inp).unwrap().unwrap();
        assert_eq!(m1.timestamp_ns, 1_000_000, "取注入挂钟原值");
        wall.advance(500);
        rt.conn_send(out, b"b").unwrap();
        let m2 = rt.conn_recv(inp).unwrap().unwrap();
        assert_eq!(m2.timestamp_ns, 1_000_500, "随挂钟推进");
    }

    #[test]
    fn message_correlation_id_passthrough() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (out, inp) = self_connected(&mut rt, &uniq("corr"));
        rt.conn_send_with(out, b"a", 42).unwrap();
        assert_eq!(rt.conn_recv(inp).unwrap().unwrap().correlation_id, 42);
        // 旧 conn_send = correlation_id 0。
        rt.conn_send(out, b"b").unwrap();
        assert_eq!(rt.conn_recv(inp).unwrap().unwrap().correlation_id, 0);
    }

    #[test]
    fn message_endpoint_send_with_correlation_fanout() {
        // endpoint_send_with 扇出：correlation_id 原样透传到**每个**成员的接收侧；同批共享同一 timestamp。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (_b, _o1, _o2, out1, out2, _in1, _in2) = two_member_setup(&mut rt);
        // 从端点 B 扇出（两入站成员 → 各自对端 out1/out2）。
        assert_eq!(rt.endpoint_send_with(_b, b"fan", 99, 0), Ok(2));
        let r1 = rt.conn_recv(out1).unwrap().unwrap();
        let r2 = rt.conn_recv(out2).unwrap().unwrap();
        assert_eq!(r1.correlation_id, 99, "成员 1 收到 correlation");
        assert_eq!(r2.correlation_id, 99, "成员 2 收到 correlation");
        assert_eq!(
            r1.timestamp_ns, r2.timestamp_ns,
            "同批共享同一 timestamp（一次采样）"
        );
        // 旧 endpoint_send = correlation_id 0。
        assert_eq!(rt.endpoint_send(_b, b"fan2", 0), Ok(2));
        assert_eq!(rt.conn_recv(out1).unwrap().unwrap().correlation_id, 0);
        assert_eq!(rt.conn_recv(out2).unwrap().unwrap().correlation_id, 0);
    }

    #[test]
    fn message_endpoint_recv_fills_from_per_member() {
        // endpoint_recv 聚合多成员：每条 from == 来源成员连接句柄（消除来源丢失）、source_node == 对端 node_id。
        // **跨 Runtime**（发送方 node_id=7、接收方 node_id=1）以真正区分「填对端」与「误填本端」自证。
        // 须**先**启用端点级拉取再 connect（首次 endpoint_recv 调用启用 ep_recv_mode；否则路由冻结到连接队列，N-38）。
        let alloc = leak_alloc();
        let addr = uniq("erecv");
        // 接收方 Runtime（node_id=1，默认）在子线程驱动。
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (res_tx, res_rx) = mpsc::channel::<Vec<Message>>();
        let addr_b = addr.clone();
        let b_thread = thread::spawn(move || {
            let mut b = make(valid(), alloc).unwrap(); // node_id = 1
            let bep = b.endpoint_create(&inproc_cfg(&uniq("B"), &addr_b)).unwrap();
            // 启用端点级拉取（先于 connect）。
            assert_eq!(b.endpoint_recv(bep), Ok(None));
            ready_tx.send(()).unwrap();
            // 驱动直到取满 2 条（来源由不同 owner 连接发出）。
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut got = Vec::new();
            while got.len() < 2 {
                let _ = b.run_once(20);
                while let Ok(Some(m)) = b.endpoint_recv(bep) {
                    got.push(m);
                    if got.len() >= 2 {
                        break;
                    }
                }
                assert!(Instant::now() < deadline, "B 取端点消息超时");
            }
            let _ = res_tx.send(got);
        });
        ready_rx.recv().unwrap(); // B 已监听并启用端点级接收

        // 发送方 Runtime（node_id=7）在主线程。
        let mut sender = {
            let mut c = valid();
            c.node_id = 7;
            make(c, alloc).unwrap()
        };
        let o1 = sender.endpoint_create(&ep_cfg(&uniq("o1"))).unwrap();
        let o2 = sender.endpoint_create(&ep_cfg(&uniq("o2"))).unwrap();
        let out1 = sender.connect(o1, "inproc", &addr, 0).unwrap();
        let out2 = sender.connect(o2, "inproc", &addr, 0).unwrap();
        sender.conn_send(out1, b"from1").unwrap();
        sender.conn_send(out2, b"from2").unwrap();
        let got = res_rx.recv().unwrap();
        b_thread.join().unwrap();

        // 每条 source_node == 发送方 node_id(7)，**非**接收方 node_id(1)——区分度证明。
        assert_eq!(got.len(), 2);
        for m in &got {
            assert_eq!(
                m.source_node, 7,
                "source_node = 发送方 node_id(7)，非接收方(1)"
            );
            assert_ne!(m.from, 0, "from 已填（非 0 占位）");
        }
        assert_ne!(got[0].from, got[1].from, "两条来自不同成员 → from 不同");
    }

    #[test]
    fn facade_push_callback_fills_from_and_source_node() {
        // 连接级推送：回调收到的 Message.from == 该连接句柄、source_node == 对端 node_id。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let node = rt.node_id();
        let (out, inp) = self_connected(&mut rt, &uniq("push"));
        let got = Arc::new(Mutex::new(None::<Message>));
        let g = Arc::clone(&got);
        assert_eq!(
            rt.conn_subscribe(inp, move |m| *g.lock().unwrap() = Some(m)),
            ErrorCode::Ok
        );
        rt.conn_send(out, b"hi").unwrap();
        drive_until(&mut rt, || got.lock().unwrap().is_some());
        let m = got.lock().unwrap().clone().unwrap();
        assert_eq!(m.payload, b"hi".to_vec());
        assert_eq!(m.from, inp, "推送回调 from = 接收侧连接句柄");
        assert_eq!(m.source_node, node);
    }

    #[test]
    fn facade_endpoint_push_callback_fills_from() {
        // 端点级推送（iocomm_subscribe 路径）：回调收到的 from == 来源成员连接句柄（C 回调 (ep,msg) 拿不到 conn，
        // 故必须由 Message.from 携带）。须**先**启用端点级接收再 connect（否则路由冻结到连接队列，N-38）。
        // accept 回调与 endpoint_subscribe 正交（N-37），用于捕获入站成员句柄做对照。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("epush");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        let inbound = Arc::new(Mutex::new(Vec::<u64>::new()));
        {
            let s = Arc::clone(&inbound);
            rt.endpoint_accept(b, move |_l, c, _p| s.lock().unwrap().push(c));
        }
        let got = Arc::new(Mutex::new(Vec::<Message>::new()));
        {
            let g = Arc::clone(&got);
            assert_eq!(
                rt.endpoint_subscribe(b, move |m| g.lock().unwrap().push(m)),
                ErrorCode::Ok
            );
        }
        let o1 = rt.endpoint_create(&ep_cfg(&uniq("o1"))).unwrap();
        let o2 = rt.endpoint_create(&ep_cfg(&uniq("o2"))).unwrap();
        let out1 = rt.connect(o1, "inproc", &addr, 0).unwrap();
        let out2 = rt.connect(o2, "inproc", &addr, 0).unwrap();
        drive_until(&mut rt, || inbound.lock().unwrap().len() == 2);
        let members = inbound.lock().unwrap().clone();
        rt.conn_send(out1, b"p1").unwrap();
        rt.conn_send(out2, b"p2").unwrap();
        drive_until(&mut rt, || got.lock().unwrap().len() == 2);
        let v = got.lock().unwrap().clone();
        for m in &v {
            // from 必须落在捕获的入站成员句柄中（成员序不定，故只断言「是合法成员之一」）。
            assert!(
                members.contains(&m.from),
                "端点级推送 from={} 应为某入站成员句柄（{:?}）",
                m.from,
                members
            );
            // source_node 也须被填：自连时 == 本 Runtime node_id。
            assert_eq!(
                m.source_node,
                rt.node_id(),
                "端点级推送 source_node = 对端 node_id"
            );
        }
        assert_ne!(v[0].from, v[1].from, "两条来自不同成员 → from 不同");
        let _ = (out1, out2);
    }

    #[test]
    fn fanout_wouldblock_member_does_not_consume_sequence() {
        // 扇出部分失败：某成员接收队列满（WouldBlock）时不消耗其 seq → 后续成功消息序号连续（无空洞）。
        let mut c = valid();
        c.tune.recv_queue_max = 1; // 每成员接收队列容量 1
        let mut rt = make(c, leak_alloc()).unwrap();
        let (b, _o1, _o2, out1, _out2, in1, _in2) = two_member_setup(&mut rt);
        // 首轮：两成员各成功 1 条（序列 1）。
        assert_eq!(rt.endpoint_send(b, b"a", 0), Ok(2));
        // 次轮：两成员均已满 → WouldBlock（不交付、不消耗 seq）。
        assert_eq!(rt.endpoint_send(b, b"b", 0), Err(ErrorCode::WouldBlock));
        // 取空 out1（in1 侧队列空出来），再发 → 仅 out1 成功（Ok(1)），其 seq 应为 2（非 3——"b" 未消耗）。
        assert_eq!(payload_of(rt.conn_recv(out1)), b"a".to_vec()); // 首条 "a" (seq 1)
        assert_eq!(rt.endpoint_send(b, b"c", 0), Ok(1));
        let m = rt.conn_recv(out1).unwrap().unwrap();
        assert_eq!(m.payload, b"c".to_vec());
        assert_eq!(
            m.sequence, 2,
            "WouldBlock 的 'b' 未消耗 out1 的 seq → 'c' 为 2，无空洞"
        );
        let _ = in1;
    }

    #[test]
    fn conn_send_backpressure_wouldblock_no_loss() {
        // 小容量：入站接收队列容量 = recv_queue_max(2)。不驱动时第 3 次发送 → WouldBlock；
        // 此前成功写入的 2 条在驱动后原样收到（try_send 不写不丢）。
        let mut c = valid();
        c.tune.recv_queue_max = 2;
        let mut rt = make(c, leak_alloc()).unwrap();
        let (out, inp) = self_connected(&mut rt, &uniq("bp"));
        let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let got2 = Arc::clone(&got);
        assert_eq!(
            rt.conn_subscribe(inp, move |m| got2.lock().unwrap().push(m.payload)),
            ErrorCode::Ok
        );
        assert!(rt.conn_send(out, b"a").is_ok());
        assert!(rt.conn_send(out, b"b").is_ok());
        assert_eq!(
            rt.conn_send(out, b"c"),
            Err(ErrorCode::WouldBlock),
            "接收队列满 → WouldBlock"
        );
        drive_until(&mut rt, || got.lock().unwrap().len() == 2);
        assert_eq!(
            *got.lock().unwrap(),
            vec![b"a".to_vec(), b"b".to_vec()],
            "已写入的两条不丢且保序"
        );
    }

    #[test]
    fn conn_recv_vs_subscribe_exclusive() {
        // §6.4：同一连接 subscribe 与 recv 二选一。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (out, inp) = self_connected(&mut rt, &uniq("excl"));
        // 未订阅时可拉取（空 → None）。
        assert_eq!(rt.conn_recv(inp), Ok(None));
        // 订阅后拉取 → InvalidState。
        assert_eq!(rt.conn_subscribe(inp, |_m| {}), ErrorCode::Ok);
        assert_eq!(rt.conn_recv(inp), Err(ErrorCode::InvalidState));
        let _ = out;
    }

    #[test]
    fn endpoint_count_excludes_conns() {
        // AC-84 口径：endpoint_count 只数端点；自连会同时产生端点 + 2 条连接。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (out, inp) = self_connected(&mut rt, &uniq("cnt"));
        assert_eq!(rt.endpoint_count(), 2, "svc + owner 两个端点，不含连接");
        assert_eq!(rt.conn_destroy(out), ErrorCode::Ok);
        assert_eq!(rt.conn_destroy(inp), ErrorCode::Ok);
        assert_eq!(rt.endpoint_count(), 2, "销毁连接不改变端点计数");
    }

    #[test]
    fn connect_errors() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let owner = rt.endpoint_create(&ep_cfg(&uniq("owner"))).unwrap();
        // 非 inproc → NotSupported。
        assert_eq!(
            rt.connect(owner, "tcp", "0.0.0.0:0", 0),
            Err(ErrorCode::NotSupported)
        );
        // 未知名字 → Disconnected。
        assert_eq!(
            rt.connect(owner, "inproc", &uniq("nope"), 0),
            Err(ErrorCode::Disconnected)
        );
        // ep_owner 非本 Runtime 存活端点 → StaleHandle。
        assert_eq!(
            rt.connect(0xDEAD_BEEF, "inproc", "x", 0),
            Err(ErrorCode::StaleHandle)
        );
        // loop 线程上 → WouldDeadlock（先 run_once(0) 记录 loop 线程）。
        let _ = rt.run_once(0);
        assert_eq!(
            rt.connect(owner, "inproc", "x", 0),
            Err(ErrorCode::WouldDeadlock)
        );
    }

    #[test]
    fn connect_ep_owner_zero_is_ownerless_and_not_fanned_out() {
        // ep_owner == 0：无主连接（c-abi:942）——成功建连、不属任何端点扇出集合；
        // 端点内其他已归属连接仍正常扇出（out_delivered 不因无主连接变化）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("own0");
        let svc = rt
            .endpoint_create(&inproc_cfg(&uniq("svc"), &addr))
            .unwrap();
        let owner = rt.endpoint_create(&ep_cfg(&uniq("owner"))).unwrap();
        let inbound = Arc::new(Mutex::new(None::<u64>));
        let cb = Arc::clone(&inbound);
        assert_eq!(
            rt.endpoint_accept(svc, move |_local, conn, _peer| {
                *cb.lock().unwrap() = Some(conn);
            }),
            ErrorCode::Ok
        );
        // 建连先于首次 run_once。
        let owned = rt.connect(owner, "inproc", &addr, 0).unwrap();
        let ownerless = rt.connect(0, "inproc", &addr, 0).unwrap();
        drive_until(&mut rt, || inbound.lock().unwrap().is_some());
        // 无主连接能发送（对端经端点接收队列收）。
        assert_eq!(rt.conn_send(ownerless, b"hi"), Ok(()));
        // owner 端点扇出集合只有 owned 连接（1 条），不因无主连接增加。
        assert_eq!(rt.endpoint_send(owner, b"fan", 0), Ok(1));
        // 无主连接不属于任何端点：销毁 owner 后成员数 0。
        assert_eq!(rt.conn_destroy(owned), ErrorCode::Ok);
        assert_eq!(rt.conn_count(owner), Ok(0));
        // 无主连接自身仍可被销毁（正常句柄）。
        assert_eq!(rt.conn_destroy(ownerless), ErrorCode::Ok);
    }

    #[test]
    fn connect_on_stopped_is_closed_first() {
        // Stopped → Closed，且为第一检查（先于 NotSupported / StaleHandle / WouldDeadlock）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let owner = rt.endpoint_create(&ep_cfg(&uniq("owner"))).unwrap();
        assert_eq!(rt.stop(0), ErrorCode::Ok);
        assert_eq!(rt.connect(owner, "inproc", "x", 0), Err(ErrorCode::Closed));
        assert_eq!(rt.connect(0, "inproc", "x", 0), Err(ErrorCode::Closed));
        assert_eq!(rt.connect(0, "tcp", "x", 0), Err(ErrorCode::Closed));
        assert_eq!(
            rt.connect(0xDEAD_BEEF, "inproc", "x", 0),
            Err(ErrorCode::Closed)
        );
    }

    #[test]
    fn recv_checks_report_stale_and_invalid_state() {
        // conn_recv_check / endpoint_recv_check 的只读前置（无副作用：endpoint_recv_check 不启用拉取模式）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (out, _inp) = self_connected(&mut rt, &uniq("chk"));
        assert_eq!(rt.conn_recv_check(out), Ok(()));
        assert_eq!(rt.conn_check(out), Ok(()));
        assert_eq!(rt.endpoint_check(out), Err(ErrorCode::StaleHandle));
        assert_eq!(rt.conn_recv_check(0xDEAD_BEEF), Err(ErrorCode::StaleHandle));
        assert_eq!(
            rt.endpoint_recv_check(0xDEAD_BEEF),
            Err(ErrorCode::StaleHandle)
        );
        // 端点：存活 → Ok；endpoint_recv_check 不置 ep_recv_mode。
        let svc = rt
            .endpoint_create(&inproc_cfg(&uniq("svc2"), &uniq("chk2")))
            .unwrap();
        assert_eq!(rt.endpoint_recv_check(svc), Ok(()));
        // check 不得有副作用（若误启用了拉取模式，随后 endpoint_subscribe 会因推/拉互斥 → InvalidState）。
        assert_eq!(
            rt.endpoint_subscribe(svc, |_m| {}),
            ErrorCode::Ok,
            "check 不得启用拉取模式"
        );
        // 推送已启用 → endpoint_recv_check / endpoint_recv → InvalidState。
        let push_ep = rt
            .endpoint_create(&inproc_cfg(&uniq("svc3"), &uniq("chk3")))
            .unwrap();
        assert_eq!(rt.endpoint_subscribe(push_ep, |_m| {}), ErrorCode::Ok);
        assert_eq!(
            rt.endpoint_recv_check(push_ep),
            Err(ErrorCode::InvalidState)
        );
        assert_eq!(
            rt.endpoint_recv(push_ep).err(),
            Some(ErrorCode::InvalidState)
        );
        // conn_recv_check：to_endpoint → InvalidState（入站成员经公开 API endpoint_accept 捕获）。
        // 端点级拉取启用后交付的入站成员（to_endpoint = true）；独立 Runtime：connect 须先于首次 run_once。
        let mut rt2 = make(valid(), leak_alloc()).unwrap();
        let addr4 = uniq("chk4");
        let listener = rt2
            .endpoint_create(&inproc_cfg(&uniq("svc4"), &addr4))
            .unwrap();
        let inbound = Arc::new(Mutex::new(None::<u64>));
        let cb = Arc::clone(&inbound);
        assert_eq!(
            rt2.endpoint_accept(listener, move |_local, conn, _peer| {
                *cb.lock().unwrap() = Some(conn);
            }),
            ErrorCode::Ok
        );
        assert_eq!(rt2.endpoint_recv(listener).unwrap(), None, "首调启用拉取");
        let owner4 = rt2.endpoint_create(&ep_cfg(&uniq("owner4"))).unwrap();
        let _child = rt2.connect(owner4, "inproc", &addr4, 0).unwrap();
        drive_until(&mut rt2, || inbound.lock().unwrap().is_some());
        let m = inbound.lock().unwrap().unwrap();
        assert_eq!(rt2.conn_recv_check(m), Err(ErrorCode::InvalidState));
        assert_eq!(rt2.conn_recv(m).err(), Some(ErrorCode::InvalidState));
    }

    #[test]
    fn conn_recv_disconnected_after_peer_drop() {
        // 对端先消失：先排空残留、再 Disconnected。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (out, inp) = self_connected(&mut rt, &uniq("dc"));
        // 从 inp 发一条到 out 的接收队列（out 未订阅，拉取路径）。
        rt.conn_send(inp, b"x").unwrap();
        // 销毁 inp（该连接的 send 端）→ 对 out 而言其 sender 已全部消失。
        assert_eq!(rt.conn_destroy(inp), ErrorCode::Ok);
        // out 先排空残留，再 Disconnected。
        assert_eq!(payload_of(rt.conn_recv(out)), b"x".to_vec());
        assert_eq!(rt.conn_recv(out), Err(ErrorCode::Disconnected));
    }

    #[test]
    fn ac80_two_runtimes_bidirectional_callbacks_off_sender_stack() {
        // 两个 Runtime（各自 loop 线程）经 inproc 建连并双向收发：字节一致，且接收回调**不在发送者栈/线程**上。
        let alloc = leak_alloc();
        let mut a = make(valid(), alloc).unwrap();
        let addr = uniq("ac80");
        let main_id = thread::current().id();

        // B（!Send）在子线程内创建并驱动：建监听端点 + accept，把入站连接订阅后回发 "world"。
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<(ThreadId, ThreadId, Option<Vec<u8>>)>();
        let addr_b = addr.clone();
        let b_thread = thread::spawn(move || {
            let mut b = make(valid(), alloc).unwrap();
            let child_id = thread::current().id();
            let ep = b
                .endpoint_create(&inproc_cfg(&uniq("svc"), &addr_b))
                .unwrap();
            let inbound = Arc::new(Mutex::new(None::<u64>));
            b.endpoint_accept(ep, {
                let s = Arc::clone(&inbound);
                move |_local, conn, _peer| *s.lock().unwrap() = Some(conn)
            });
            ready_tx.send(()).unwrap();
            // B 用 accept 交付的入站连接订阅 A 发来的消息；记录 (msg, 回调线程 id)。
            let got = Arc::new(Mutex::new(None::<(Vec<u8>, ThreadId)>));
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut inp = None;
            loop {
                let _ = b.run_once(20);
                if inp.is_none() {
                    if let Some(c) = *inbound.lock().unwrap() {
                        inp = Some(c);
                        let g = Arc::clone(&got);
                        b.conn_subscribe(c, move |m| {
                            *g.lock().unwrap() = Some((m.payload, thread::current().id()))
                        });
                    }
                }
                if let Some(c) = inp {
                    if got.lock().unwrap().is_some() {
                        // 收到 A 的 hello → 回发 world，然后收尾。
                        b.conn_send(c, b"world").unwrap();
                        break;
                    }
                }
                assert!(Instant::now() < deadline, "B 驱动超时");
            }
            let (msg, cb_id) = got.lock().unwrap().clone().unwrap();
            let _ = done_tx.send((child_id, cb_id, Some(msg)));
        });

        ready_rx.recv().unwrap(); // B 已注册 route

        // A：connect 必须先于 A 首次 run_once（否则 WouldDeadlock）。
        let owner_a = a.endpoint_create(&ep_cfg(&uniq("owner-a"))).unwrap();
        let out = a.connect(owner_a, "inproc", &addr, 0).unwrap();
        let a_got = Arc::new(Mutex::new(None::<(Vec<u8>, ThreadId)>));
        {
            let g = Arc::clone(&a_got);
            a.conn_subscribe(out, move |m| {
                *g.lock().unwrap() = Some((m.payload, thread::current().id()))
            });
        }
        a.conn_send(out, b"hello").unwrap();
        // 驱动 A 直到收到 B 的 world。
        drive_until(&mut a, || a_got.lock().unwrap().is_some());

        let (child_id, b_cb_id, b_msg) = done_rx.recv().unwrap();
        b_thread.join().unwrap();

        // 双向字节一致。
        assert_eq!(b_msg.as_deref(), Some(&b"hello"[..]), "B 应收到 hello");
        let (a_msg, a_cb_id) = a_got.lock().unwrap().clone().unwrap();
        assert_eq!(a_msg, b"world".to_vec(), "A 应收到 world");

        // 回调线程判定（AC-80）：各回调在该 Runtime 的 loop 线程执行，绝不在发送者线程。
        assert_eq!(a_cb_id, main_id, "A 回调应在 A 的 loop 线程（main）");
        assert_ne!(a_cb_id, child_id, "A 回调不应在发送者 B 的线程");
        assert_eq!(b_cb_id, child_id, "B 回调应在 B 的 loop 线程（子线程）");
        assert_ne!(b_cb_id, main_id, "B 回调不应在发送者 A 的线程");
    }

    #[test]
    fn ac129_conn_handle_cross_runtime_is_stale() {
        // AC-129①（连接维度）：两个 Runtime 各自自连同构，产生**同 index/代际/种类**的连接句柄——
        // 唯标签可区分。把 A 的连接句柄传给 B 的 conn_* → STALE_HANDLE，且 B 的状态不受影响。
        let alloc = leak_alloc();
        let mut a = make(valid(), alloc).unwrap();
        let mut b = make(valid(), alloc).unwrap();
        let (out_a, _in_a) = self_connected(&mut a, &uniq("a129"));
        let (out_b, _in_b) = self_connected(&mut b, &uniq("b129"));

        // 区分度：两个连接句柄的 index 相同（构造使之均在第 3 槽）、标签不同。
        // 位布局取 handle.rs 模块文档的编码：低 24 位 index、中 8 位 Runtime 标签（高 32 位代际）。
        // 这是解码「公开 u64 句柄格式」做区分度前置，非镜像被测逻辑。
        let idx = |h: u64| h & 0xFF_FFFF; // 低 24 位 index
        let lab = |h: u64| (h >> 24) & 0xFF; // 中 8 位 label
        assert_eq!(idx(out_a), idx(out_b), "构造上二者应同 index 槽");
        assert_ne!(lab(out_a), lab(out_b), "两 Runtime 标签应不同");

        // 在 B 上：对 A 的连接句柄，各种 conn 操作一律 STALE_HANDLE。
        assert_eq!(b.conn_send(out_a, b"x"), Err(ErrorCode::StaleHandle));
        assert_eq!(b.conn_recv(out_a), Err(ErrorCode::StaleHandle));
        assert_eq!(b.conn_subscribe(out_a, |_m| {}), ErrorCode::StaleHandle);
        assert_eq!(b.conn_destroy(out_a), ErrorCode::StaleHandle);
        // B 自己的连接正常工作（状态未被 A 的句柄改变）。
        assert!(b.conn_send(out_b, b"y").is_ok());
    }

    // ── 端点发送扇出（AC-30）──
    // 测试设计（test-author）：
    // - CONTRACT（外部规格为来源）：`endpoint_send` 扇出到该端点全部参与扇出的成员（入站成员 + ep_owner==ep 出站成员），
    //   返回 out_delivered == N；无有效成员（N=0，含全员断开）→ NO_RECEIVER；部分满 → OK（delivered<N）；
    //   全满 → WOULD_BLOCK；超 max_message_size → TOO_LARGE（句柄优先，§9.3）。carve-out：已断开成员不计入 N（FR-5.2）。
    // - 未覆盖项（记账）：同端点混合入站+出站成员的合并 N；端点先毁后 install 任务的 early-return 守护路径（防御分支，
    //   单线程难以确定性触发）。
    // - BVA：无成员 / 一个成员 / 两成员；队列满(cap=1) 的全满与部分；断开一个、全断开。
    // - 未覆盖（推迟项）：发送队列/溢出、持有语义、级联销毁（端点级接收见本文件末尾「端点级拉取接收」段）。

    /// 造「一个监听端点 B + 两个 `ep_owner` 各连一次」→ B 的业务端有 2 条入站成员连接。
    /// 返回 `(B, owner1, owner2, out1, out2, in1, in2)`（out=出站连接，in=accept 交付的入站连接）。
    fn two_member_setup(rt: &mut Runtime) -> (u64, u64, u64, u64, u64, u64, u64) {
        let addr = uniq("fan");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        let owner1 = rt.endpoint_create(&ep_cfg(&uniq("o1"))).unwrap();
        let owner2 = rt.endpoint_create(&ep_cfg(&uniq("o2"))).unwrap();
        let inbound = Arc::new(Mutex::new(Vec::<u64>::new()));
        {
            let s = Arc::clone(&inbound);
            rt.endpoint_accept(b, move |_l, conn, _p| s.lock().unwrap().push(conn));
        }
        // connect 必须先于首次 run_once（否则 WouldDeadlock）。
        let out1 = rt.connect(owner1, "inproc", &addr, 0).unwrap();
        let out2 = rt.connect(owner2, "inproc", &addr, 0).unwrap();
        drive_until(rt, || inbound.lock().unwrap().len() == 2);
        let v = inbound.lock().unwrap().clone();
        (b, owner1, owner2, out1, out2, v[0], v[1])
    }

    #[test]
    fn ac30_multi_member_fanout_bytes() {
        // endpoint_send(B) 扇给 B 的 2 条入站成员 → 各自对端（A 侧出站连接）收到同一字节，out_delivered == N。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (b, _o1, _o2, out1, out2, _in1, _in2) = two_member_setup(&mut rt);
        let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        {
            let g = Arc::clone(&got);
            rt.conn_subscribe(out1, move |m| g.lock().unwrap().push(m.payload));
        }
        {
            let g = Arc::clone(&got);
            rt.conn_subscribe(out2, move |m| g.lock().unwrap().push(m.payload));
        }
        assert_eq!(rt.endpoint_send(b, b"x", 0), Ok(2), "两成员全交付");
        drive_until(&mut rt, || got.lock().unwrap().len() == 2);
        assert_eq!(*got.lock().unwrap(), vec![b"x".to_vec(), b"x".to_vec()]);
    }

    #[test]
    fn ac30_outbound_host_fanout() {
        // endpoint_send(owner1) 扇给 owner1 名下唯一出站连接 → 其配对的 B 侧入站收到，out_delivered == 1。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (_b, owner1, _o2, _out1, _out2, in1, in2) = two_member_setup(&mut rt);
        let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        {
            let g = Arc::clone(&got);
            rt.conn_subscribe(in1, move |m| g.lock().unwrap().push(m.payload));
        }
        {
            let g = Arc::clone(&got);
            rt.conn_subscribe(in2, move |m| g.lock().unwrap().push(m.payload));
        }
        assert_eq!(rt.endpoint_send(owner1, b"z", 0), Ok(1));
        drive_until(&mut rt, || got.lock().unwrap().len() == 1);
        assert_eq!(*got.lock().unwrap(), vec![b"z".to_vec()], "恰一条入站收到");
    }

    #[test]
    fn ac30_no_receiver() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let empty_listen = rt
            .endpoint_create(&inproc_cfg(&uniq("B"), &uniq("nr")))
            .unwrap();
        let empty_out = rt.endpoint_create(&ep_cfg(&uniq("o"))).unwrap();
        assert_eq!(
            rt.endpoint_send(empty_listen, b"x", 0),
            Err(ErrorCode::NoReceiver)
        );
        assert_eq!(
            rt.endpoint_send(empty_out, b"x", 0),
            Err(ErrorCode::NoReceiver)
        );
    }

    #[test]
    fn ac30_partial_and_full() {
        // cap=1：首轮填满两对端队（Ok(2)）；再发全满（WouldBlock）；取空其一后部分成功（Ok(1)）。
        let mut c = valid();
        c.tune.recv_queue_max = 1;
        let mut rt = make(c, leak_alloc()).unwrap();
        let (b, _o1, _o2, out1, _out2, _in1, _in2) = two_member_setup(&mut rt);
        assert_eq!(rt.endpoint_send(b, b"a", 0), Ok(2));
        assert_eq!(
            rt.endpoint_send(b, b"b", 0),
            Err(ErrorCode::WouldBlock),
            "两成员全满"
        );
        assert_eq!(payload_of(rt.conn_recv(out1)), b"a".to_vec(), "取空其一");
        assert_eq!(rt.endpoint_send(b, b"c", 0), Ok(1), "部分成功");
    }

    #[test]
    fn ac30_carveout_disconnected_members() {
        // carve-out：对端（owner 出站连接）销毁 → B 侧对应入站成员的 try_send 得 Disconnected → 即时剪枝、不计 N。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (b, _o1, _o2, out1, out2, _in1, _in2) = two_member_setup(&mut rt);
        assert_eq!(rt.conn_destroy(out1), ErrorCode::Ok);
        assert_eq!(rt.endpoint_send(b, b"x", 0), Ok(1), "断开者不计入 N");
        assert_eq!(rt.conn_destroy(out2), ErrorCode::Ok);
        assert_eq!(
            rt.endpoint_send(b, b"y", 0),
            Err(ErrorCode::NoReceiver),
            "全员断开 ≡ N=0 → NoReceiver（非 WouldBlock）"
        );
    }

    #[test]
    fn ac30_member_prune_on_conn_destroy() {
        // 成员索引在 conn_destroy 时摘除：销毁一个入站成员 → members[B] 缩为 1 → 仍可扇给余下者；
        // 端点销毁后对同句柄 endpoint_send → StaleHandle。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (b, _o1, _o2, _out1, _out2, in1, _in2) = two_member_setup(&mut rt);
        assert_eq!(rt.conn_destroy(in1), ErrorCode::Ok);
        assert_eq!(rt.endpoint_send(b, b"x", 0), Ok(1), "余下一名成员仍收");
        assert_eq!(rt.endpoint_destroy(b), ErrorCode::Ok);
        assert_eq!(rt.endpoint_send(b, b"x", 0), Err(ErrorCode::StaleHandle));
    }

    #[test]
    fn ac30_too_large_and_handle_priority() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let b = rt
            .endpoint_create(&inproc_cfg(&uniq("B"), &uniq("tl2")))
            .unwrap();
        let big = vec![0u8; rt.tune().max_message_size as usize + 1];
        // 合法句柄 + 超长（空端点）→ TooLarge 先于 NoReceiver。
        assert_eq!(rt.endpoint_send(b, &big, 0), Err(ErrorCode::TooLarge));
        // 失效句柄 + 超长 → StaleHandle 优先（§9.3：句柄/参数先于 TOO_LARGE）。
        assert_eq!(
            rt.endpoint_send(0xDEAD_BEEF, &big, 0),
            Err(ErrorCode::StaleHandle)
        );
    }

    // ── 端点级拉取接收 + 入站路由冻结 + 无消费者即关（AC-104 拉取侧 / N-24 / N-37 / N-38）──
    // 测试设计（test-author）：
    // - CONTRACT（外部规格为来源）：`endpoint_recv(ep)` 首次启用端点级接收，此后交付的入站成员消息进入端点队列
    //   （`conn_recv`/`conn_subscribe` 对它们返 INVALID_STATE，N-38）；启用前已交付的连接路由冻结到连接队列；
    //   无消费者端点（无 accept、未启用）入站连接交付即关（N-24 / AC-114）；endpoint_accept 与端点级接收正交（N-37）；
    //   `endpoint_recv`/`conn_recv` 属只读白名单、Stopped 下不返 CLOSED（§3.2.1 :210），`conn_subscribe` Stopped→CLOSED。
    //   来源：c-abi §6.4（:1617 / :1650 / :1655 / :1658）、§5.2（:1143 / :1158）、§3.2.1（:210）；AC-104 / AC-114 / AC-117 / AC-118。
    // - 已知边界（未断言）：跨成员到达序（逐成员通道拉取，非全局 FIFO）；AC-117「connect 进行中并发注册第二个 accept」变体；
    //   N-24 的 ③ log_fn WARN（日志子系统未落地）——故 N-24 用例记为 PARTIAL；AC-118 的 `conn_retain` 前段
    //   （端点已持有时 retain 不改路由）随 `conn_retain` 增量补——本段只断言「端点持有 → 连接级不可用 + 路由冻结」这一半。
    // - BVA：一成员/两成员；启用前后交付（路由冻结两侧）；无消费者 vs 有 accept vs 有端点级接收三态。
    // - 未覆盖（推迟项）：推送 subscribe(ep)（已落于本文件末尾「端点级推送接收」段）、conn_retain、断开排空窗口、级联销毁（见模块文档）。

    /// 单 Runtime 自连但**不注册 accept、不启用端点级接收**：返回一个裸监听端点（无消费者）。
    /// `owner.connect` 到它后，驱动一轮让 install 任务执行（触发 N-24 丢弃）。
    fn bare_listen(rt: &mut Runtime) -> (u64, u64, String) {
        let addr = uniq("bare");
        let b = rt
            .endpoint_create(&inproc_cfg(&uniq("bare"), &addr))
            .unwrap();
        let owner = rt.endpoint_create(&ep_cfg(&uniq("o-bare"))).unwrap();
        let out = rt.connect(owner, "inproc", &addr, 0).unwrap();
        // 驱动直至安装任务执行（对端已断则 conn_send 得 Disconnected）。
        drive_until_rt(rt, |rt| {
            matches!(rt.conn_send(out, b"x"), Err(ErrorCode::Disconnected))
        });
        (b, out, addr)
    }

    #[test]
    fn ep_recv_main_path_ac104() {
        // AC-104 拉取侧：B 先启用端点级接收 → 客户端 connect 发 3 条 → endpoint_recv(B) 逐条取回、保序；conn_count(B)==1。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("erx");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        let owner = rt.endpoint_create(&ep_cfg(&uniq("o-erx"))).unwrap();
        // 首次调用即启用（返回 None：尚无成员）；再调用幂等。
        assert_eq!(rt.endpoint_recv(b), Ok(None), "启用时无成员");
        assert_eq!(rt.endpoint_recv(b), Ok(None), "重复调用幂等、不报错");
        let out = rt.connect(owner, "inproc", &addr, 0).unwrap();
        // 驱动至安装任务执行（入站成员登记、路由冻结到端点）。
        drive_until_rt(&mut rt, |rt| rt.conn_count(b) == Ok(1));
        for m in [&b"m0"[..], b"m1", b"m2"] {
            out_send(&mut rt, out, m);
        }
        // inproc 通道直投：三条已在对端接收队列，逐条拉取即可（保序）。
        let got = collect_endpoint(&mut rt, b, 3);
        assert_eq!(got, vec![b"m0".to_vec(), b"m1".to_vec(), b"m2".to_vec()]);
        // 连接级持有下 conn_count(B)==1；连接级 recv 不可用（端点级持有）。
        assert_eq!(rt.conn_count(b), Ok(1), "连接级持有下 conn_count(B)==1");
    }

    /// `out` 发送一条（忽略背压——测试用小队列宽松）。
    fn out_send(rt: &mut Runtime, out: u64, m: &[u8]) {
        let _ = rt.conn_send(out, m);
    }

    /// 从端点连续拉取**至少** `n` 条（必要时驱动 loop；inproc 通道直投，通常无需驱动）。
    /// **不截断**：返回全部已取条数——调用方以 `assert_eq!` 断言精确内容，多取出的条目会使断言失败（而非被静默丢弃）。
    fn collect_endpoint(rt: &mut Runtime, ep: u64, n: usize) -> Vec<Vec<u8>> {
        let mut got: Vec<Vec<u8>> = rt_gather(rt, ep);
        let deadline = Instant::now() + Duration::from_secs(10);
        while got.len() < n {
            let _ = rt.run_once(10);
            for m in rt_gather(rt, ep) {
                got.push(m);
            }
            assert!(Instant::now() < deadline, "端点拉取超时");
        }
        got
    }

    /// 排空端点当前可取的全部消息（不驱动 loop）。
    fn rt_gather(rt: &mut Runtime, ep: u64) -> Vec<Vec<u8>> {
        let mut v = Vec::new();
        while let Ok(Some(m)) = rt.endpoint_recv(ep) {
            v.push(m.payload);
        }
        v
    }

    #[test]
    fn ep_held_conn_is_not_connection_level_ac118() {
        // N-38 / AC-118：端点级接收启用后交付的入站成员，conn_recv / conn_subscribe 返 INVALID_STATE。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("hold");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        assert_eq!(rt.endpoint_recv(b), Ok(None)); // 先启用
        let owner = rt.endpoint_create(&ep_cfg(&uniq("o-hold"))).unwrap();
        // accept 用于**取到入站会话句柄**（观测交付）；正交（N-37），不影响路由。
        let inbound = Arc::new(Mutex::new(None::<u64>));
        {
            let s = Arc::clone(&inbound);
            rt.endpoint_accept(b, move |_l, c, _p| *s.lock().unwrap() = Some(c));
        }
        let out = rt.connect(owner, "inproc", &addr, 0).unwrap();
        drive_until(&mut rt, || inbound.lock().unwrap().is_some());
        let inp = inbound.lock().unwrap().unwrap();
        // 端点级持有 → 连接级不可用。
        assert_eq!(
            rt.conn_recv(inp),
            Err(ErrorCode::InvalidState),
            "端点持有→conn_recv INVALID_STATE"
        );
        assert_eq!(
            rt.conn_subscribe(inp, |_m| {}),
            ErrorCode::InvalidState,
            "端点持有→conn_subscribe INVALID_STATE"
        );
        let _ = out;
    }

    #[test]
    fn routing_frozen_at_delivery_ac118() {
        // N-38 路由冻结：启用前交付的连接走连接队列（conn_recv 可取，端点拿不到）；
        // 启用后交付的新连接走端点队列（conn_recv INVALID_STATE，endpoint_recv 可取）。
        // 用两个 Runtime：客户端 A（从不驱动 loop，故可在任意时刻 connect）连服务端 B（驱动 loop 交付）。
        let alloc = leak_alloc();
        let mut a = make(valid(), alloc).unwrap();
        let mut b = make(valid(), alloc).unwrap();
        let addr = uniq("frz");
        let bep = b.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        // B 挂 accept 让首条连接**有消费者、存活**（否则 N-24 在交付时即丢弃）。
        let inbound = Arc::new(Mutex::new(Vec::<u64>::new()));
        {
            let s = Arc::clone(&inbound);
            b.endpoint_accept(bep, move |_l, c, _p| s.lock().unwrap().push(c));
        }
        // 连接①：B 尚未启用端点级接收 → 交付时冻结到连接队列。
        let o1 = a.endpoint_create(&ep_cfg(&uniq("o-frz1"))).unwrap();
        let out1 = a.connect(o1, "inproc", &addr, 0).unwrap();
        drive_until(&mut b, || inbound.lock().unwrap().len() == 1);
        let in1 = inbound.lock().unwrap()[0];
        // 之后启用端点级接收（此时成员只有连接①、尚无 to_endpoint 连接）。
        assert_eq!(b.endpoint_recv(bep), Ok(None));
        // 连接①的路由不变：对端发 → in1 的连接队列 conn_recv 仍可取（inproc 直投，无需驱动）。
        a.conn_send(out1, b"old").unwrap();
        assert_eq!(
            payload_of(b.conn_recv(in1)),
            b"old".to_vec(),
            "旧连接路由冻结到连接队列"
        );
        // 连接②：B 已启用 → 新交付成员路由到端点。
        let o2 = a.endpoint_create(&ep_cfg(&uniq("o-frz2"))).unwrap();
        let out2 = a.connect(o2, "inproc", &addr, 0).unwrap();
        drive_until(&mut b, || inbound.lock().unwrap().len() == 2);
        let in2 = inbound.lock().unwrap()[1];
        a.conn_send(out2, b"new").unwrap();
        // 新连接：conn_recv 不可用、endpoint_recv 可取。
        let got = collect_endpoint(&mut b, bep, 1);
        assert_eq!(got, vec![b"new".to_vec()], "新连接路由到端点队列");
        assert_eq!(
            b.conn_recv(in2),
            Err(ErrorCode::InvalidState),
            "新连接端点级持有"
        );
    }

    #[test]
    fn no_consumer_closes_inbound_ac114() {
        // N-24 / AC-114 ①②④（PARTIAL：③ log_fn WARN 不覆盖）：裸端点无 accept、未启用 → 入站交付即关。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let (b, out, _addr) = bare_listen(&mut rt);
        // ① inproc「断开通知」观测面：对端 conn_send 得 Disconnected。
        assert_eq!(
            rt.conn_send(out, b"x"),
            Err(ErrorCode::Disconnected),
            "无消费者端点入站即关"
        );
        // ② 不计入成员。
        assert_eq!(rt.conn_count(b), Ok(0), "无消费者端点 conn_count==0");
    }

    #[test]
    fn accept_and_ep_recv_orthogonal_n37() {
        // N-37：端点同时注册 accept 且启用端点级接收 → accept 仍触发一次，消息仍可由端点拉取。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("orth");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        assert_eq!(rt.endpoint_recv(b), Ok(None)); // 先启用
        let accepts = Arc::new(AtomicUsize::new(0));
        {
            let s = Arc::clone(&accepts);
            rt.endpoint_accept(b, move |_l, _c, _p| {
                s.fetch_add(1, Ordering::SeqCst);
            });
        }
        let owner = rt.endpoint_create(&ep_cfg(&uniq("o-orth"))).unwrap();
        let out = rt.connect(owner, "inproc", &addr, 0).unwrap();
        drive_until(&mut rt, || accepts.load(Ordering::SeqCst) == 1);
        out_send(&mut rt, out, b"hi");
        let got = collect_endpoint(&mut rt, b, 1);
        assert_eq!(got, vec![b"hi".to_vec()], "accept 触发的同时端点仍可拉取");
        assert_eq!(accepts.load(Ordering::SeqCst), 1, "accept 仍触发一次");
    }

    #[test]
    fn stopped_recv_allowed_subscribe_closed() {
        // §3.2.1 :210：endpoint_recv / conn_recv 属只读白名单（Stopped 不返 CLOSED）；conn_subscribe Stopped→CLOSED。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("stop");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        let owner = rt.endpoint_create(&ep_cfg(&uniq("o-stop"))).unwrap();
        let out = rt.connect(owner, "inproc", &addr, 0).unwrap();
        assert_eq!(rt.stop(0), ErrorCode::Ok);
        // 只读白名单：不返回 Closed。
        assert!(
            rt.endpoint_recv(b).is_ok(),
            "endpoint_recv Stopped 下不返 Closed"
        );
        assert_ne!(
            rt.conn_recv(out),
            Err(ErrorCode::Closed),
            "conn_recv Stopped 下不返 Closed"
        );
        // 写操作：conn_subscribe → Closed。
        assert_eq!(rt.conn_subscribe(out, |_m| {}), ErrorCode::Closed);
    }

    #[test]
    fn endpoint_recv_and_conn_count_negative_and_idempotent() {
        // 负向：无效句柄 → StaleHandle；幂等：重复启用不报错、conn_count 对空端点 == 0。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let b = rt
            .endpoint_create(&inproc_cfg(&uniq("B"), &uniq("neg")))
            .unwrap();
        assert_eq!(rt.endpoint_recv(0xDEAD_BEEF), Err(ErrorCode::StaleHandle));
        assert_eq!(rt.conn_count(0xDEAD_BEEF), Err(ErrorCode::StaleHandle));
        assert_eq!(rt.conn_count(b), Ok(0));
        assert_eq!(rt.endpoint_recv(b), Ok(None));
        assert_eq!(rt.endpoint_recv(b), Ok(None), "重复启用幂等");
        // 端点销毁后：同句柄 StaleHandle；重建同名端点不受残留 ep_recv_mode 影响。
        assert_eq!(rt.endpoint_destroy(b), ErrorCode::Ok);
        assert_eq!(rt.conn_count(b), Err(ErrorCode::StaleHandle));
    }

    // ── 端点级推送接收 `endpoint_subscribe`（AC-104 推送投递 / §6.4 / N-38 / N-37）──
    //
    // 测试设计（test-author）：
    // - CONTRACT（外部规格为来源）：`iocomm_subscribe(ep)` 在端点层接管入站连接、消息经 `on_msg` 回调（N-02），
    //   与 `endpoint_recv` 共用 `to_endpoint` 路由（N-38）；同端点 push/pull 二选一（§6.4 :1646-1647 双向）；
    //   端点级持有 → 成员 `conn_recv`/`conn_subscribe` 返 `INVALID_STATE`；与 accept 正交（N-37）；
    //   `subscribe` 属 Stopped 写封闭列举 → `CLOSED`；纯出站端点无可接管入站 → `INVALID_ARGUMENT`（c-abi :225）。
    //   来源：c-abi §6.4（:1615-1675）、§3.2.1（:210/:224/:225）、§5.2；AC-104 / AC-118 / N-37 / N-38。
    // - **PARTIAL 登记**：本段覆盖 AC-104 的**投递语义**（回调收到 N 条 + `conn_count`），可判 PASS；但 C 级
    //   「`iocomm_subscribe(ep)` 返回订阅句柄 + `iocomm_unsubscribe` 释放」随订阅句柄体系推迟而**未交付**——
    //   故本条相对**完整 AC-104** 记 **PARTIAL**（N-24 用例的 log_fn WARN 同口径）。不得把 PARTIAL 当 PASS。
    // - BVA：单成员/多成员；push 先于/拉取先于（互斥两侧）；首条（订阅先于 connect 的内联 drain 路径）。
    // - DIST/确定性：唯一名 `uniq()`；驱动用 `drive_until` + 截止时刻（无固定 sleep）。
    // - 已知边界（未断言）：跨成员到达序（逐成员通道排空，非全局 FIFO）；订阅句柄/`unsubscribe`；`conn_retain`。

    /// 从 `got` 中驱动 `rt` 直到累计 ≥ `n` 条（inproc 通道直投，通常很快）；返回 `got` 的克隆快照由调用方断言。
    fn drive_until_count(rt: &mut Runtime, got: &Arc<Mutex<Vec<Vec<u8>>>>, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while got.lock().unwrap().len() < n {
            let _ = rt.run_once(10);
            assert!(
                Instant::now() < deadline,
                "端点推送超时：未在 10s 内收齐 {n} 条"
            );
        }
    }

    #[test]
    fn endpoint_subscribe_push_main_path_ac104() {
        // AC-104 推送侧：B 只 endpoint_subscribe（无 accept）→ connect → 3 条 → on_msg 收到 3 条、保序、conn_count==1。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("psub");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        {
            let g = Arc::clone(&got);
            assert_eq!(
                rt.endpoint_subscribe(b, move |m| g.lock().unwrap().push(m.payload)),
                ErrorCode::Ok
            );
        }
        let owner = rt.endpoint_create(&ep_cfg(&uniq("o-psub"))).unwrap();
        let out = rt.connect(owner, "inproc", &addr, 0).unwrap();
        drive_until_rt(&mut rt, |rt| rt.conn_count(b) == Ok(1));
        for m in [&b"m0"[..], b"m1", b"m2"] {
            out_send(&mut rt, out, m);
        }
        drive_until_count(&mut rt, &got, 3);
        assert_eq!(
            *got.lock().unwrap(),
            vec![b"m0".to_vec(), b"m1".to_vec(), b"m2".to_vec()],
            "on_msg 收到 3 条且保序"
        );
        assert_eq!(rt.conn_count(b), Ok(1), "入站连接被端点隐式持有");
    }

    #[test]
    fn subscribe_recv_mutually_exclusive_s6_4() {
        // §6.4 双向互斥：先 recv 再 subscribe → InvalidState；先 subscribe 再 recv → InvalidState。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        // ① 先拉取后推送。
        let b = rt
            .endpoint_create(&inproc_cfg(&uniq("B"), &uniq("mx-a")))
            .unwrap();
        assert_eq!(rt.endpoint_recv(b), Ok(None), "先启用拉取");
        assert_eq!(
            rt.endpoint_subscribe(b, |_m| {}),
            ErrorCode::InvalidState,
            "先 recv 再 subscribe → InvalidState"
        );
        // ② 先推送后拉取。
        let c = rt
            .endpoint_create(&inproc_cfg(&uniq("C"), &uniq("mx-b")))
            .unwrap();
        assert_eq!(
            rt.endpoint_subscribe(c, |_m| {}),
            ErrorCode::Ok,
            "先启用推送"
        );
        assert_eq!(
            rt.endpoint_recv(c),
            Err(ErrorCode::InvalidState),
            "先 subscribe 再 recv → InvalidState"
        );
        // 拉取端点的幂等仍成立（本端点已是 pull 态，ep_on_msg 无它 → 不触发互斥）。
        assert_eq!(rt.endpoint_recv(b), Ok(None), "pull 态重复 recv 幂等");
    }

    #[test]
    fn push_held_conn_is_not_connection_level_n38() {
        // N-38：订阅 + accept（取入站句柄）→ 对入站成员 conn_recv/conn_subscribe 均 InvalidState，on_msg 仍收消息。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("phold");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        {
            let g = Arc::clone(&got);
            assert_eq!(
                rt.endpoint_subscribe(b, move |m| g.lock().unwrap().push(m.payload)),
                ErrorCode::Ok
            );
        }
        let inbound = Arc::new(Mutex::new(None::<u64>));
        {
            let s = Arc::clone(&inbound);
            rt.endpoint_accept(b, move |_l, c, _p| *s.lock().unwrap() = Some(c));
        }
        let owner = rt.endpoint_create(&ep_cfg(&uniq("o-phold"))).unwrap();
        let out = rt.connect(owner, "inproc", &addr, 0).unwrap();
        drive_until(&mut rt, || inbound.lock().unwrap().is_some());
        let inp = inbound.lock().unwrap().unwrap();
        // 连接级不可用（端点级持有）。
        assert_eq!(
            rt.conn_recv(inp),
            Err(ErrorCode::InvalidState),
            "订阅持有→conn_recv INVALID_STATE"
        );
        assert_eq!(
            rt.conn_subscribe(inp, |_m| {}),
            ErrorCode::InvalidState,
            "订阅持有→conn_subscribe INVALID_STATE"
        );
        // 消息仍由 on_msg 收到。
        out_send(&mut rt, out, b"hi");
        drive_until_count(&mut rt, &got, 1);
        assert_eq!(
            *got.lock().unwrap(),
            vec![b"hi".to_vec()],
            "订阅持有下 on_msg 仍收"
        );
    }

    #[test]
    fn push_multi_member_ac104() {
        // 多成员推送：两条入站连接各发一条 → on_msg 收到 2 条（集合比较，不断言跨成员序）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("pmulti");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        {
            let g = Arc::clone(&got);
            assert_eq!(
                rt.endpoint_subscribe(b, move |m| g.lock().unwrap().push(m.payload)),
                ErrorCode::Ok
            );
        }
        let owner1 = rt.endpoint_create(&ep_cfg(&uniq("o-m1"))).unwrap();
        let owner2 = rt.endpoint_create(&ep_cfg(&uniq("o-m2"))).unwrap();
        let out1 = rt.connect(owner1, "inproc", &addr, 0).unwrap();
        let out2 = rt.connect(owner2, "inproc", &addr, 0).unwrap();
        drive_until_rt(&mut rt, |rt| rt.conn_count(b) == Ok(2));
        out_send(&mut rt, out1, b"a");
        out_send(&mut rt, out2, b"b");
        drive_until_count(&mut rt, &got, 2);
        let mut msgs = got.lock().unwrap().clone();
        msgs.sort();
        assert_eq!(
            msgs,
            vec![b"a".to_vec(), b"b".to_vec()],
            "两成员各一条均收到"
        );
        assert_eq!(rt.conn_count(b), Ok(2));
    }

    #[test]
    fn subscribe_and_accept_orthogonal_n37() {
        // N-37：订阅 + accept 共存 → accept 触发一次、on_msg 同时收到消息、conn_count(B)==1。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("porth");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        {
            let g = Arc::clone(&got);
            assert_eq!(
                rt.endpoint_subscribe(b, move |m| g.lock().unwrap().push(m.payload)),
                ErrorCode::Ok
            );
        }
        let accepts = Arc::new(AtomicUsize::new(0));
        {
            let s = Arc::clone(&accepts);
            rt.endpoint_accept(b, move |_l, _c, _p| {
                s.fetch_add(1, Ordering::SeqCst);
            });
        }
        let owner = rt.endpoint_create(&ep_cfg(&uniq("o-porth"))).unwrap();
        let out = rt.connect(owner, "inproc", &addr, 0).unwrap();
        drive_until(&mut rt, || accepts.load(Ordering::SeqCst) == 1);
        out_send(&mut rt, out, b"z");
        drive_until_count(&mut rt, &got, 1);
        assert_eq!(
            *got.lock().unwrap(),
            vec![b"z".to_vec()],
            "accept 触发的同时 on_msg 仍收"
        );
        assert_eq!(accepts.load(Ordering::SeqCst), 1, "accept 仍触发一次");
        assert_eq!(rt.conn_count(b), Ok(1));
    }

    #[test]
    fn push_first_message_not_lost_inline_drain() {
        // 首条不丢：订阅**先于** connect 完成 → connect 后只发 1 条 → on_msg 收到 1 条
        // （覆盖 install_inbound 内联 drain_recv 的交付路径，非仅默认 waker 路径）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("pfirst");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        {
            let g = Arc::clone(&got);
            assert_eq!(
                rt.endpoint_subscribe(b, move |m| g.lock().unwrap().push(m.payload)),
                ErrorCode::Ok
            );
        }
        let owner = rt.endpoint_create(&ep_cfg(&uniq("o-pfirst"))).unwrap();
        let out = rt.connect(owner, "inproc", &addr, 0).unwrap();
        // 等安装完成（成员登记）后立刻发一条（此时端点已订阅）。
        drive_until_rt(&mut rt, |rt| rt.conn_count(b) == Ok(1));
        out_send(&mut rt, out, b"only");
        drive_until_count(&mut rt, &got, 1);
        assert_eq!(*got.lock().unwrap(), vec![b"only".to_vec()], "首条不丢");
    }

    #[test]
    fn subscribe_outbound_only_endpoint_is_invalid_argument() {
        // 纯出站端点（无监听地址）无可接管入站连接 → endpoint_subscribe 返 InvalidArgument（c-abi :225）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let out_only = rt.endpoint_create(&ep_cfg(&uniq("o-only"))).unwrap();
        assert_eq!(
            rt.endpoint_subscribe(out_only, |_m| {}),
            ErrorCode::InvalidArgument,
            "纯出站端点 → InvalidArgument"
        );
        // 无半登记：`InvalidArgument` 在 ep_recv_mode/ep_on_msg 插入之前返回，故端点未被登记。
        // 可观测代理 = 再次 subscribe 仍 InvalidArgument；并验证正常监听端点不受影响。
        assert_eq!(
            rt.endpoint_subscribe(out_only, |_m| {}),
            ErrorCode::InvalidArgument,
            "失败后重试仍 InvalidArgument（无半登记）"
        );
        let listen = rt
            .endpoint_create(&inproc_cfg(&uniq("L"), &uniq("ponly")))
            .unwrap();
        assert_eq!(rt.endpoint_subscribe(listen, |_m| {}), ErrorCode::Ok);
    }

    #[test]
    fn subscribe_negative_and_stopped_and_resubscribe() {
        // 负向：无效句柄 → StaleHandle；Stopped → Closed；重订阅替换（仅新回调收后续消息）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("pneg");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        assert_eq!(
            rt.endpoint_subscribe(0xDEAD_BEEF, |_m| {}),
            ErrorCode::StaleHandle
        );
        assert_eq!(rt.endpoint_subscribe(b, |_m| {}), ErrorCode::Ok);
        // Stopped → Closed（subscribe 属写封闭列举）。
        let b2 = rt
            .endpoint_create(&inproc_cfg(&uniq("B2"), &uniq("pneg2")))
            .unwrap();
        assert_eq!(rt.stop(0), ErrorCode::Ok);
        assert_eq!(
            rt.endpoint_subscribe(b2, |_m| {}),
            ErrorCode::Closed,
            "Stopped→Closed"
        );
    }

    #[test]
    fn resubscribe_replaces_callback() {
        // 重订阅替换：连续订阅两次（不同回调）→ 仅新回调收后续消息（旧回调不再触发）。
        let mut rt = make(valid(), leak_alloc()).unwrap();
        let addr = uniq("presub");
        let b = rt.endpoint_create(&inproc_cfg(&uniq("B"), &addr)).unwrap();
        let old = Arc::new(Mutex::new(0usize));
        let new = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        {
            let o = Arc::clone(&old);
            assert_eq!(
                rt.endpoint_subscribe(b, move |_m| *o.lock().unwrap() += 1),
                ErrorCode::Ok
            );
        }
        // 重新订阅：替换回调（在端点交付任何消息前）。
        {
            let n = Arc::clone(&new);
            assert_eq!(
                rt.endpoint_subscribe(b, move |m| n.lock().unwrap().push(m.payload)),
                ErrorCode::Ok
            );
        }
        let owner = rt.endpoint_create(&ep_cfg(&uniq("o-presub"))).unwrap();
        let out = rt.connect(owner, "inproc", &addr, 0).unwrap();
        drive_until_rt(&mut rt, |rt| rt.conn_count(b) == Ok(1));
        out_send(&mut rt, out, b"x");
        drive_until_count(&mut rt, &new, 1);
        assert_eq!(*new.lock().unwrap(), vec![b"x".to_vec()], "新回调收到消息");
        assert_eq!(*old.lock().unwrap(), 0, "旧回调不再触发（已被替换）");
    }
}
