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
//! `max_handles` 准入 AC-84、跨 Runtime 标签隔离 AC-129① —— Runtime 本身不占名额）。
//!
//! **未覆盖（推迟到后续增量，调用方勿据本条认为已实现）**：
//! - **owned 模式 IO 线程**（AC-83）：`driver_mode == Owned` 在本骨架返回 [`ErrorCode::NotSupported`]。
//! - **自动 `node_id` 文件派生**（AC-115）：`node_id == 0` 返回 `INVALID_ARGUMENT`（显式配置是唯一入口）。
//! - **端点的其余对象操作**：真正 bind 监听、`endpoint_local_addr`、`endpoint_lookup`/`get`/`name_state`（AC-89）、
//!   同进程同名 `ALREADY_EXISTS`、跨进程 `CONFLICT`、`publish_local`，以及 conn/subscription/snapshot/monitor
//!   其余四类对象——随传输与发现子系统落地（见 [`crate::endpoint`] 的未覆盖项）。
//! - **`stop` / `drain` 的在途等待**：现无异步在途操作，`stop` 不产生 `TIMEOUT`、`drain` 恒 `OK`
//!   （接入在途计数后：`stop` 超过 `timeout_ms` → `TIMEOUT`、manual `drain` 有在途 → `WOULD_BLOCK`）。
//! - **`reconfigure` 的跨线程异步生效**：骨架仅同步改本对象持有的 [`TuneConfig`]，未投递 loop。
//! - **`destroy` 的 loop 线程强制与 `on_done(CANCELLED)` 冲刷**：现无回调可冲刷。

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};

use iocomm_core::clock::{Clock, SystemClock};
use iocomm_core::error::ErrorCode;
use iocomm_core::event_loop::{ControlHandle, EventLoop};
use iocomm_core::handle::{HandleTable, Kind, MAX_HANDLES};
use iocomm_core::label::{self, LabelAllocator};

use crate::endpoint::{Endpoint, EndpointConfig};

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

/// 跨线程控制面（`Send + Sync`）：状态机、唤醒、按状态迁移、只读查询。
///
/// 经 [`Arc`] 与 [`Runtime`] 共享；`&self` 方法可在任意线程调用（c-abi §3.2.1）。
pub struct RuntimeShared {
    state: AtomicU8,
    destroyed: AtomicBool,
    /// 首次 `run_once` / `run_for` 时记录（manual 模式；架构 §3.3）。之后不变。
    loop_thread: Mutex<Option<ThreadId>>,
    /// 跨线程唤醒 / 任务投递（`wakeup` 的底层；数据/控制任务经此）。
    ctl: ControlHandle<()>,
    node_id: u64,
    node_name: Arc<str>,
    label: u32,
}

impl RuntimeShared {
    fn new(label: u32, node_id: u64, node_name: String, ctl: ControlHandle<()>) -> Self {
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
    fn is_loop_thread(&self) -> bool {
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
    ev: EventLoop<()>,
    tune: TuneConfig,
    alloc: &'static LabelAllocator,
    /// 五类对象句柄表（本骨架仅 endpoint 一类）。**Runtime 本身不占此表**（它是表的主人）。
    objects: HandleTable<Endpoint>,
}

impl Runtime {
    /// 生产构造：`SystemClock` + 进程级 label 分配器。
    ///
    /// # Errors
    /// 见 [`new_inner`](Self::new_inner)：`INVALID_ARGUMENT` / `NOT_SUPPORTED`（Owned）/ `RESOURCE_EXHAUSTED`（标签耗尽）/ `INTERNAL`。
    pub fn new(config: RuntimeConfig) -> Result<Self, ErrorCode> {
        Self::new_inner(config, Box::new(SystemClock), label::global())
    }

    /// 注入时钟构造（测试用；§7 T2）。label 仍取进程级分配器。
    ///
    /// # Errors
    /// 同 [`new`](Self::new)。
    pub fn with_clock(config: RuntimeConfig, clock: Box<dyn Clock>) -> Result<Self, ErrorCode> {
        Self::new_inner(config, clock, label::global())
    }

    /// 注入时钟 + 分配器（私有；测试用独立分配器隔离全局 label 状态）。
    fn new_inner(
        config: RuntimeConfig,
        clock: Box<dyn Clock>,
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
        let objects = HandleTable::new(label, config.max_handles)?;
        let shared = Arc::new(RuntimeShared::new(
            label,
            config.node_id,
            config.node_name,
            ev.control(),
        ));
        Ok(Self {
            shared,
            ev,
            tune,
            alloc,
            objects,
        })
    }

    /// 取得可跨线程共享的控制面（克隆 `Arc`）。
    pub fn shared(&self) -> Arc<RuntimeShared> {
        Arc::clone(&self.shared)
    }

    /// 取得控制句柄（克隆；用于从任意线程投递控制任务 / 唤醒）。
    pub fn control(&self) -> ControlHandle<()> {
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
    /// # Errors
    /// - `Closed`：`Stopped` 下（写操作）；
    /// - 端点配置校验失败：`InvalidArgument` / `NotSupported`（见 [`Endpoint::from_config`]）；
    /// - `ResourceExhausted`：句柄表已达 `max_handles`。
    pub fn endpoint_create(&mut self, cfg: &EndpointConfig) -> Result<u64, ErrorCode> {
        if self.shared.state() == RuntimeState::Stopped {
            return Err(ErrorCode::Closed);
        }
        let ep = Endpoint::from_config(cfg)?;
        self.objects.insert(Kind::Endpoint, ep)
    }

    /// 销毁端点（释放其句柄名额、代际 +1，旧句柄失效）。
    ///
    /// # Errors
    /// `StaleHandle`：句柄无效 / 已销毁 / 非本 Runtime / 种类非 endpoint。
    pub fn endpoint_destroy(&mut self, handle: u64) -> ErrorCode {
        match self.objects.remove(handle, Kind::Endpoint) {
            Ok(_) => ErrorCode::Ok,
            Err(e) => e,
        }
    }

    /// 当前存活端点数（无错误通道，对齐 c-abi `endpoint_count`）。
    pub fn endpoint_count(&self) -> u32 {
        self.objects.live()
    }

    /// 取端点名（按句柄与 `Kind::Endpoint` 校验）。
    ///
    /// # Errors
    /// `StaleHandle`：句柄无效 / 已销毁 / 非本 Runtime / 种类不符。
    pub fn endpoint_name(&self, handle: u64) -> Result<&str, ErrorCode> {
        self.objects
            .get(handle, Kind::Endpoint)
            .map(Endpoint::name)
            .map_err(ErrorCode::from)
    }

    /// 驱动一轮 loop（manual；首次调用记录 loop 线程）。语义对齐 C ABI `run_once`：
    /// 有工作（含纯唤醒）→ `OK`；纯空闲 → `TIMEOUT`（正常事件）；poll 故障 → `INTERNAL`。
    /// 不限状态（`Created` / `Running` / `Stopped` 均可，N-110）。
    pub fn run_once(&mut self, timeout_ms: u64) -> ErrorCode {
        self.shared.record_loop_thread();
        self.ev.run_once(&mut (), timeout_ms)
    }

    /// 循环 `run_once` 至累计时长达标（manual）。`duration_ms == 0` → `OK` 空操作；从不返回 `TIMEOUT`。
    pub fn run_for(&mut self, duration_ms: u64) -> ErrorCode {
        self.shared.record_loop_thread();
        self.ev.run_for(&mut (), duration_ms)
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
        Runtime::new_inner(config, Box::new(SystemClock), alloc)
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
        rt.control().spawn(|_: &mut ()| {}).unwrap();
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
        let ep = rt.endpoint_create(&ep_cfg("a")).expect("首个端点应成功");
        assert_eq!(rt.endpoint_count(), 1);
        assert_eq!(
            rt.endpoint_create(&ep_cfg("b")),
            Err(ErrorCode::ResourceExhausted),
            "第二个应 RESOURCE_EXHAUSTED"
        );
        // 销毁后释放名额，可再建。
        assert_eq!(rt.endpoint_destroy(ep), ErrorCode::Ok);
        assert_eq!(rt.endpoint_count(), 0);
        assert!(rt.endpoint_create(&ep_cfg("c")).is_ok());
    }

    #[test]
    fn handle_carries_runtime_label_enables_cross_runtime_isolation() {
        // AC-129①：A 的句柄带上 A 的标签；在 B 上校验一律失败、且 B 的状态不变。
        let a = leak_alloc();
        let mut ra = make(valid(), a).unwrap();
        let mut rb = make(valid(), a).unwrap();
        assert_ne!(ra.label(), rb.label());
        let ep = ra.endpoint_create(&ep_cfg("a-ep")).unwrap(); // A 的 index=1
                                                               // 关键：B 也建一个端点，使其 index=1 槽被占用（与 A 的句柄同 index、同代际、同种类）。
                                                               // 这样把 A 的句柄传给 B 时，索引/代际/种类三项都命中，**标签是唯一能拦下它的守卫**——
                                                               // 否则若 B 无同索引槽，`locate` 会先在 `slots.get()` 处返回，标签维度得不到检验（区分度缺口）。
        let _b_ep = rb.endpoint_create(&ep_cfg("b-ep")).unwrap();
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
        assert_eq!(ra.endpoint_name(ep), Ok("a-ep"));
        assert_eq!(rb.endpoint_name(_b_ep), Ok("b-ep"));
    }

    #[test]
    fn endpoint_lifecycle_and_errors() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        assert_eq!(rt.start(), ErrorCode::Ok);
        let ep = rt.endpoint_create(&ep_cfg("ep")).unwrap();
        assert_eq!(rt.endpoint_name(ep), Ok("ep"));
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
    fn endpoint_create_closed_when_stopped() {
        let mut rt = make(valid(), leak_alloc()).unwrap();
        assert_eq!(rt.stop(0), ErrorCode::Ok);
        assert_eq!(
            rt.endpoint_create(&ep_cfg("ep")),
            Err(ErrorCode::Closed),
            "Stopped 下创建端点是写操作 → CLOSED"
        );
    }
}
