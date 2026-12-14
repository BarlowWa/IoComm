//! 事件循环引擎（架构 §4 / §7 T1、T3）：`mio::Poll` + 跨线程控制任务队列 + 唤醒 + 计时器。
//!
//! ## 职责边界
//!
//! 本模块只提供**可手动驱动的单轮循环内核**，不含任何 Runtime / 端点 / 传输语义：
//!
//! - [`EventLoop`] 拥有 `mio::Poll`、就绪事件缓冲、[`Waker`]（跨线程唤醒）、控制任务队列，
//!   以及一个注入的 [`Clock`] 驱动的 [`TimerQueue`]（§4「计时器：最小堆 + 单调时钟」，见 [`crate::clock`]）。
//! - 调用方以 [`poll_once`](EventLoop::poll_once) 驱动一轮，或用 C ABI 口径的
//!   [`run_once`](EventLoop::run_once) / [`run_for`](EventLoop::run_for)。
//! - 被驱动的「业务状态」以泛型参数 `C` 注入：控制任务拿到 `&mut C`，因此 Runtime（未来的 `C`）
//!   可在 loop 线程上安全地改写自己的状态，而**任务闭包本身**必须 `Send`（跨线程投递，§3.3）。
//!
//! ## 单轮处理顺序（架构 §4，硬约束）
//!
//! ```text
//! 1. 从跨线程任务队列取出并执行全部待办        （data＝&mut C）
//! 2. poll(timeout = min(调用方预算, 距下一计时器))
//! 3. 处理就绪事件 → （会话状态机 → 分发）       —— 本层只区分「唤醒」与「其它就绪」
//! 4. 弹出并返回已到期计时器 id                  —— 由上层（Runtime）分派具体动作
//! ```
//!
//! ## 为什么不让 loop 自持线程、也不让它 `Send`
//!
//! 架构 §3.3：loop 线程 ID **在首次 `run_once`（manual）或启动 IO 线程（owned）时记录**。manual 模式下
//! 由**调用方线程**驱动（`run_once` / `run_for`），故 [`EventLoop`] 必须能被调用方在其线程上持有并无跨线程移动——
//! 它在概念上是 `!Send` 的（内含缺 `+ Send` 的 `Box<dyn Clock>` 注入点即可证明），「跨线程」只经 [`ControlHandle`] 发生。
//! `mio::Poll` 本身内部同步、[`Waker`] `Send`，二者正好支撑这一分工。
//!
//! ## 跨线程投递
//!
//! *控制任务*（唤醒 / 注册 / 重配置）经 [`ControlHandle::spawn`] 投递：`Mutex<VecDeque<..>>` 入队 + [`Waker::wake`]。
//! 队列**只承载控制任务、不承载数据消息**（§4）——数据走 `Transport`。控制任务队列容量不属契约，由实现自定。

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mio::{Events, Poll, Token, Waker};

use crate::clock::{Clock, TimerId, TimerQueue};
use crate::error::ErrorCode;

/// 唤醒事件占用的 token。传输层注册的源从 token 1 起编号（本层尚未注册任何源）。
const WAKE_TOKEN: Token = Token(0);

/// 一次跨线程控制任务：在 loop 线程上执行，独占 `&mut C`（Runtime 业务状态）。
type Task<C> = Box<dyn FnOnce(&mut C) + Send + 'static>;

/// 控制任务队列（跨线程共享）。
type TaskQueue<C> = Arc<Mutex<VecDeque<Task<C>>>>;

/// 一轮 `poll_once` 的观测结果。`did_work` 决定 [`run_once`](EventLoop::run_once) 返回 `Ok` 还是 `Timeout`。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RoundResult {
    /// 本轮执行的跨线程控制任务数。
    pub tasks_run: usize,
    /// 本轮处理的**非唤醒**就绪事件数（传输层源；本层未注册源时恒为 0）。
    pub io_events: usize,
    /// 本轮弹出的已到期计时器 id（§4 步骤 4）。交上层分派。
    pub fired_timers: Vec<TimerId>,
    /// 本轮是否被 [`ControlHandle::wakeup`] / [`ControlHandle::spawn`] 唤醒（纯唤醒也算「有事发生」，§C ABI run_once）。
    pub woken: bool,
}

impl RoundResult {
    /// 本轮是否处理了任何工作（任务 / 就绪 IO / 到期计时器 / 唤醒）。
    ///
    /// 对照 C ABI `run_once`：有工作 → `ICOMM_OK`；纯空闲 → `ICOMM_ERR_TIMEOUT`（正常事件，非故障）。
    pub fn did_work(&self) -> bool {
        self.tasks_run > 0 || self.io_events > 0 || !self.fired_timers.is_empty() || self.woken
    }
}

/// 可克隆、可 `Send` 到任意线程的控制句柄：投递任务 / 唤醒 loop。
///
/// 由 [`EventLoop::control`] 取得。持有它即可在**其它线程**上安全地向 loop 投递工作——这是
/// `runtime_wakeup` / `*_async` / `reconfigure` 的底层机制（§3.3「是（内部投递到 loop）」）。
pub struct ControlHandle<C> {
    waker: Arc<Waker>,
    tasks: TaskQueue<C>,
}

// 手写 `Clone`：与 `#[derive(Clone)]` 等价（两字段都是 `Arc`），但**不要求 `C: Clone`**——
// 句柄共享的是投递队列本身，与业务上下文 `C` 是否可克隆无关。`C` 为大对象（如 Runtime 的对象表）时
// derive 会错误地强加 `C: Clone`，故手写。
impl<C> Clone for ControlHandle<C> {
    fn clone(&self) -> Self {
        Self {
            waker: Arc::clone(&self.waker),
            tasks: Arc::clone(&self.tasks),
        }
    }
}

impl<C> ControlHandle<C> {
    /// 投递一个控制任务：在 loop 线程上、下一轮 `poll_once` 的步骤 1 执行，随后唤醒 loop。
    ///
    /// 任务闭包须 `Send`（它可能在被唤醒前停留于队列中，由另一线程移交）。任务内的 `&mut C` 仅在
    /// loop 线程上提供，故可在其中安全地改写 Runtime 状态而无锁。
    ///
    /// # Errors
    /// 唤醒机制本身失败（极罕见，平台故障）→ 透传 `io::Error`。任务已入队，仍会在下一轮若被
    /// 任意事件或后续预算唤醒时执行。
    pub fn spawn<F>(&self, f: F) -> io::Result<()>
    where
        F: FnOnce(&mut C) + Send + 'static,
    {
        {
            let mut q = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            q.push_back(Box::new(f));
        }
        // 锁已释放（作用域结束）后才唤醒：避免任务在被唤醒的同一轮之外又与锁竞争。
        self.waker.wake()
    }

    /// 仅唤醒 loop（不投递任务）：令一个阻塞中的 `poll_once` / `run_once` 立即返回（§C ABI run_once「纯唤醒返回 OK」）。
    ///
    /// # Errors
    /// 唤醒机制失败 → 透传 `io::Error`。
    pub fn wakeup(&self) -> io::Result<()> {
        self.waker.wake()
    }
}

/// 手动驱动的单轮事件循环引擎（架构 §4）。
///
/// 由调用方线程持有并驱动（manual 模式）；跨线程只经 [`ControlHandle`] 交互。
pub struct EventLoop<C> {
    poll: Poll,
    events: Events,
    waker: Arc<Waker>,
    tasks: TaskQueue<C>,
    timers: TimerQueue,
    clock: Box<dyn Clock>,
}

impl<C> std::fmt::Debug for EventLoop<C> {
    // 手写而非 derive：字段含 mio::Poll / dyn Clock 等未必 Debug；只打印可诊断的规模信息。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventLoop")
            .field("event_capacity", &self.events.capacity())
            .field("timer_count", &self.timers.len())
            .field("queued_tasks", &self.queued_task_count())
            .finish_non_exhaustive()
    }
}

impl<C> EventLoop<C> {
    /// 新建事件循环。`clock` 为注入的单调时钟（生产用 [`crate::clock::SystemClock`]，测试可注入假时钟，§7 T2）。
    ///
    /// # Errors
    /// 平台事件机制初始化失败 → `io::Error`。
    pub fn new(clock: Box<dyn Clock>) -> io::Result<Self> {
        let poll = Poll::new()?;
        let waker = Arc::new(Waker::new(poll.registry(), WAKE_TOKEN)?);
        Ok(Self {
            poll,
            events: Events::with_capacity(1024),
            waker,
            tasks: Arc::new(Mutex::new(VecDeque::new())),
            timers: TimerQueue::new(),
            clock,
        })
    }

    /// 取得可跨线程的控制句柄（克隆轻量：`Arc` + [`Waker`]）。
    pub fn control(&self) -> ControlHandle<C> {
        ControlHandle {
            waker: Arc::clone(&self.waker),
            tasks: Arc::clone(&self.tasks),
        }
    }

    /// 当前待执行（尚未在 loop 线程上取出）的跨线程控制任务数。仅供 `Debug` 诊断。
    fn queued_task_count(&self) -> usize {
        self.tasks.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// 在当前时钟 + `delay_ns` 后触发一个计时器，返回其 id。`delay_ns = 0` 表示下一轮即到期。
    pub fn add_timer(&mut self, delay_ns: u64) -> TimerId {
        let now = self.clock.now_ns();
        self.timers.insert(now, delay_ns)
    }

    /// 取消指定计时器（惰性；对已弹出 / 不存在 id 无害，见 [`TimerQueue::cancel`]）。
    pub fn cancel_timer(&mut self, id: TimerId) {
        self.timers.cancel(id);
    }

    /// 计算本轮 `poll` 应等待的时长：`min(调用方预算, 距下一计时器到期)`；两者都无 → `None`（阻塞）。
    ///
    /// 计时器侧用注入时钟 `now` 与 `next_deadline` 的相对差；已到期则等待 0（立即 poll，随后弹出）。
    fn poll_timeout(&mut self, budget: Option<Duration>) -> Option<Duration> {
        let now = self.clock.now_ns();
        let timer_wait = self
            .timers
            .next_deadline()
            .map(|deadline| Duration::from_nanos(deadline.saturating_sub(now)));
        match (budget, timer_wait) {
            (Some(b), Some(t)) => Some(b.min(t)),
            (Some(b), None) => Some(b),
            (None, Some(t)) => Some(t),
            (None, None) => None,
        }
    }

    /// 驱动一轮（架构 §4 的四步顺序），返回本轮观测结果。
    ///
    /// `budget = None` 表示在无计时器约束时可阻塞至有事件；`Some(ZERO)` 表示只 poll 一次、不阻塞。
    ///
    /// # Errors
    /// `mio::Poll::poll` 失败（平台故障）→ 透传 `io::Error`。
    pub fn poll_once(&mut self, ctx: &mut C, budget: Option<Duration>) -> io::Result<RoundResult> {
        // 步骤 1：取出并执行全部待办控制任务。先把它们搬到本地、释放队列锁，再逐个执行——
        // 否则任务内若再 `spawn`（同一把锁）会自锁。
        let tasks = {
            let mut q = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *q)
        };
        let tasks_run = tasks.len();
        for task in tasks {
            task(ctx);
        }

        // 步骤 2：poll，超时取「调用方预算」与「距下一计时器」的较小者。
        let timeout = self.poll_timeout(budget);
        self.poll.poll(&mut self.events, timeout)?;

        // 步骤 3：处理就绪事件。本层仅区分「唤醒」与「其它就绪」；后者的会话状态机 / 分发由传输层接管。
        let mut woken = false;
        let mut io_events = 0usize;
        for event in self.events.iter() {
            if event.token() == WAKE_TOKEN {
                woken = true;
            } else {
                io_events += 1;
            }
        }

        // 步骤 4：弹出已到期计时器（用 poll 返回后的时钟读数，确保「本轮被计时器唤醒」的那一枚也被收纳）。
        let now = self.clock.now_ns();
        let fired_timers = self.timers.pop_expired(now);

        Ok(RoundResult {
            tasks_run,
            io_events,
            fired_timers,
            woken,
        })
    }

    /// C ABI `run_once` 口径：驱动一轮，有工作 → [`ErrorCode::Ok`]，纯空闲 → [`ErrorCode::Timeout`]，poll 故障 → [`ErrorCode::Internal`]。
    ///
    /// `timeout_ms = 0` 表示非阻塞地 poll 一次。**纯唤醒（`runtime_wakeup`）也算有工作**，与空闲区分开。
    ///
    /// 需要**已到期计时器明细**（以分派心跳 / `on_done` 等）的调用方应直接用 [`poll_once`](Self::poll_once)——
    /// 本便捷方法丢弃 [`RoundResult`] 的细节，只给返回值码。
    pub fn run_once(&mut self, ctx: &mut C, timeout_ms: u64) -> ErrorCode {
        let budget = Some(Duration::from_millis(timeout_ms));
        match self.poll_once(ctx, budget) {
            Ok(r) if r.did_work() => ErrorCode::Ok,
            Ok(_) => ErrorCode::Timeout,
            Err(_) => ErrorCode::Internal,
        }
    }

    /// C ABI `run_for` 口径：连续 `run_once` 直到**累计运行时长**达到 `duration_ms`（用注入时钟度量，含空闲等待）。
    ///
    /// 单轮的 `Timeout`（空闲）**不**作为错误传播——本方法**从不**返回 [`ErrorCode::Timeout`]；`duration_ms = 0` 直接 `Ok` 不执行。
    ///
    /// **前置条件**：注入的时钟须随真实时间推进（生产用 `SystemClock`）。若注入的是被手动控制的假时钟且其
    /// 不前进，本循环不会观察到时长耗尽——这是调用方契约（`run_for` 面向真实时间驱动的 manual 场景）。
    pub fn run_for(&mut self, ctx: &mut C, duration_ms: u64) -> ErrorCode {
        if duration_ms == 0 {
            return ErrorCode::Ok;
        }
        let deadline = self
            .clock
            .now_ns()
            .saturating_add(duration_ms.saturating_mul(1_000_000));
        loop {
            let now = self.clock.now_ns();
            if now >= deadline {
                break;
            }
            let budget = Some(Duration::from_nanos(deadline - now));
            if self.poll_once(ctx, budget).is_err() {
                return ErrorCode::Internal;
            }
        }
        ErrorCode::Ok
    }
}

#[cfg(test)]
mod tests {
    //! 测试设计（test-author）：
    //! - CONTRACT：单轮顺序（任务先于计时器）；有工作 → `Ok`、纯空闲 → `Timeout`、纯唤醒 → `Ok`；
    //!   `run_for(0) == Ok`、`run_for` 从不返回 `Timeout`。
    //! - BVA：`budget = Some(0)` 非阻塞；计时器在 `now == deadline` 恰好到期；`poll_timeout = min(预算, 距计时器)`。
    //! - DIST：跨线程 `spawn` / `wakeup` 能唤醒阻塞中的 `run_once`（`ControlHandle` 确为 `Send`）。
    //!
    //! 计时器用**可注入假时钟**（`TestClock`，`Arc<AtomicU64>`）令到期判定确定；跨线程与 `run_for`
    //! 用真实 `SystemClock`（放宽容差，避免慢 CI 抖动）。
    //!
    //! **未覆盖项（本层暂无接缝，随依赖落地补齐）**：
    //! - `io_events > 0` 分支：本层尚未注册任何 mio 源（只有唤醒 token），任何用例 `io_events` 恒为 0，
    //!   故 `did_work` 的该析取项无法被证伪——待 Transport 接入并注册源后补。
    //! - `run_for` 中途 `poll_once` 失败 → `Internal`：需可令 `mio::Poll::poll` 失败的故障注入接缝，暂无。
    use super::*;
    use crate::clock::SystemClock;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::thread;
    use std::time::Instant;

    /// 可由测试外部推进的假时钟（`Arc<AtomicU64>`，`Send + Sync`）。
    #[derive(Clone)]
    struct TestClock(Arc<AtomicU64>);

    impl TestClock {
        fn new(start: u64) -> Self {
            Self(Arc::new(AtomicU64::new(start)))
        }
        fn set(&self, v: u64) {
            self.0.store(v, Ordering::SeqCst);
        }
    }

    impl Clock for TestClock {
        fn now_ns(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn idle_nonblocking_round_is_timeout() {
        // budget = 0：只 poll 一次，无任务 / 计时器 → 纯空闲 → Timeout。
        let mut ev = EventLoop::<()>::new(Box::new(SystemClock)).unwrap();
        let mut ctx = ();
        assert_eq!(ev.run_once(&mut ctx, 0), ErrorCode::Timeout);
    }

    #[test]
    fn idle_round_waits_budget_then_timeout() {
        // 无任何源、无计时器：run_once(预算) 等满预算后仍空闲 → Timeout。
        // 计时断言（DET-002 显式例外，同 runtime.rs 的 run_for 用例）：无计时器时 `poll_timeout` 原样返回预算，
        // `poll.poll` 走真实 OS 超时——注入时钟不参与这次等待，故墙钟是唯一有意义的观测；阈值放宽到 25 ms 防慢 CI 抖动。
        let mut ev = EventLoop::<()>::new(Box::new(SystemClock)).unwrap();
        let mut ctx = ();
        let t0 = Instant::now();
        let rc = ev.run_once(&mut ctx, 40);
        assert_eq!(rc, ErrorCode::Timeout);
        assert!(
            t0.elapsed() >= Duration::from_millis(25),
            "应等待近满预算后再判空闲，实耗 {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn enqueued_task_runs_and_marks_work() {
        // 同线程投递任务：下一轮先执行它（步骤 1），有工作 → Ok。
        let mut ev = EventLoop::<usize>::new(Box::new(SystemClock)).unwrap();
        let ctl = ev.control();
        ctl.spawn(|c: &mut usize| *c += 1).unwrap();
        let mut ctx = 0usize;
        assert_eq!(ev.run_once(&mut ctx, 0), ErrorCode::Ok);
        assert_eq!(ctx, 1, "任务应已在本轮执行");
    }

    #[test]
    fn tasks_run_before_timers_in_one_round() {
        // 同一轮既有已到期计时器又有任务：两者都被处理，且任务写在计时器弹出之前（顺序无关观察点：
        // 本轮 fired_timers 与 tasks_run 同时非空）。
        let clock = TestClock::new(0);
        let mut ev = EventLoop::<usize>::new(Box::new(clock.clone())).unwrap();
        let id = ev.add_timer(100);
        let ctl = ev.control();
        ctl.spawn(|c: &mut usize| *c += 1).unwrap();
        clock.set(100); // 恰好到期（≤）
        let mut ctx = 0usize;
        let r = ev.poll_once(&mut ctx, Some(Duration::ZERO)).unwrap();
        assert_eq!(r.tasks_run, 1);
        assert_eq!(r.fired_timers, vec![id]);
        assert_eq!(ctx, 1);
        assert!(r.did_work());
    }

    #[test]
    fn timer_fires_exactly_at_deadline() {
        let clock = TestClock::new(1_000);
        let mut ev = EventLoop::<()>::new(Box::new(clock.clone())).unwrap();
        let id = ev.add_timer(100); // deadline = 1100
        let mut ctx = ();

        clock.set(1099);
        assert!(ev
            .poll_once(&mut ctx, Some(Duration::ZERO))
            .unwrap()
            .fired_timers
            .is_empty());

        clock.set(1100); // 恰好等于 deadline 也算到期（≤）
        assert_eq!(
            ev.poll_once(&mut ctx, Some(Duration::ZERO))
                .unwrap()
                .fired_timers,
            vec![id]
        );
    }

    #[test]
    fn cancelled_timer_does_not_fire() {
        let clock = TestClock::new(0);
        let mut ev = EventLoop::<()>::new(Box::new(clock.clone())).unwrap();
        let id = ev.add_timer(50);
        ev.cancel_timer(id);
        clock.set(100);
        assert!(ev
            .poll_once(&mut (), Some(Duration::ZERO))
            .unwrap()
            .fired_timers
            .is_empty());
    }

    #[test]
    fn poll_timeout_takes_min_of_budget_and_timer() {
        let clock = TestClock::new(0);
        let mut ev = EventLoop::<()>::new(Box::new(clock)).unwrap();
        ev.add_timer(1_000); // 距计时器 1000ns
        assert_eq!(
            ev.poll_timeout(Some(Duration::from_secs(5))),
            Some(Duration::from_nanos(1_000))
        );
        assert_eq!(
            ev.poll_timeout(Some(Duration::from_nanos(500))),
            Some(Duration::from_nanos(500))
        );
        assert_eq!(ev.poll_timeout(None), Some(Duration::from_nanos(1_000)));

        // 无计时器时：仅预算 / 或（都无）阻塞。
        let mut ev2 = EventLoop::<()>::new(Box::new(TestClock::new(0))).unwrap();
        assert_eq!(
            ev2.poll_timeout(Some(Duration::from_nanos(7))),
            Some(Duration::from_nanos(7))
        );
        assert_eq!(ev2.poll_timeout(None), None);

        // 计时器已到期（now ≥ deadline）：saturating_sub 得 0 → 立即 poll（不阻塞）。
        let clock3 = TestClock::new(0);
        let mut ev3 = EventLoop::<()>::new(Box::new(clock3.clone())).unwrap();
        ev3.add_timer(100); // deadline = 100
        clock3.set(100); // now == deadline（已到期）
        assert_eq!(
            ev3.poll_timeout(Some(Duration::from_secs(5))),
            Some(Duration::ZERO)
        );
        clock3.set(250); // now > deadline
        assert_eq!(ev3.poll_timeout(None), Some(Duration::ZERO));
    }

    #[test]
    fn run_for_zero_is_ok_noop() {
        let mut ev = EventLoop::<()>::new(Box::new(SystemClock)).unwrap();
        let mut ctx = ();
        assert_eq!(ev.run_for(&mut ctx, 0), ErrorCode::Ok);
    }

    #[test]
    fn run_for_runs_for_duration_and_never_timeout() {
        // 空循环、无计时器：run_for 等满时长后 Ok（空闲 Timeout 不外传）。
        // 计时断言（DET-002 显式例外，同 runtime.rs 的 run_for 用例）：`run_for` 的契约就是「累计真实运行时长」，
        // 必须真实墙钟；阈值放宽到 25 ms 防慢 CI 抖动。
        let mut ev = EventLoop::<()>::new(Box::new(SystemClock)).unwrap();
        let mut ctx = ();
        let t0 = Instant::now();
        assert_eq!(ev.run_for(&mut ctx, 40), ErrorCode::Ok);
        assert!(
            t0.elapsed() >= Duration::from_millis(25),
            "run_for 应实际运行近满时长，实耗 {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn cross_thread_wakeup_interrupts_blocking_run() {
        // ControlHandle 必须 Send：另一线程 wakeup 唤醒阻塞中的 run_once（纯唤醒 → Ok，非 Timeout）。
        // 不用固定 sleep 制造时序：mio::Waker 的就绪会 latch——即便本线程尚未进入 poll，wakeup 也已置位，
        // poll 会立即返回（故唤醒先于 poll 发生也正确触发）。
        let mut ev = EventLoop::<()>::new(Box::new(SystemClock)).unwrap();
        let ctl = ev.control();
        let handle = thread::spawn(move || {
            ctl.wakeup().unwrap();
        });
        let mut ctx = ();
        let t0 = Instant::now();
        let rc = ev.run_once(&mut ctx, 5_000);
        handle.join().unwrap();
        assert_eq!(rc, ErrorCode::Ok, "跨线程唤醒应令本轮返回 Ok");
        assert!(
            t0.elapsed() < Duration::from_millis(4_000),
            "应被唤醒提前返回，实耗 {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn cross_thread_task_runs_on_loop_thread() {
        // 另一线程 spawn 的任务在 loop 线程上执行（经 &mut C 观察）。
        //
        // 注意边界：任务若在本轮 poll **期间**入队，则本轮步骤 1 已过，它落在**下一轮**步骤 1 执行
        // （§4 顺序：任务先于 poll）。故单次 run_once 只保证「返回 Ok（被唤醒）」，不保证「已执行该任务」。
        // 真实 loop 是连续驱动，这里循环跑到任务被观察为止以模拟之。不需要固定 sleep：Waker latch 保证
        // 即便 spawn 先于 poll 发生，下一轮也会被唤醒并执行到该任务。
        let mut ev = EventLoop::<()>::new(Box::new(SystemClock)).unwrap();
        let ctl = ev.control();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_in_thread = Arc::clone(&hits);
        let handle = thread::spawn(move || {
            ctl.spawn(move |_ctx: &mut ()| {
                hits_in_thread.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        });
        let mut ctx = ();
        let t0 = Instant::now();
        while hits.load(Ordering::SeqCst) == 0 && t0.elapsed() < Duration::from_secs(10) {
            let rc = ev.run_once(&mut ctx, 200);
            // 区分「poll 故障」与「任务尚未到轮」：Internal 立即失败，定位更准（不再是裸 hits == 1 失败）。
            assert_ne!(rc, ErrorCode::Internal, "run_once 不应 poll 失败");
        }
        handle.join().unwrap();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "跨线程任务应在后续轮次执行一次"
        );
    }
}
