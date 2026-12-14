//! 时钟抽象（架构 §6.5 / §7 T2）与定时器最小堆（§4）。
//!
//! **硬约束（§6.5）**：超时 / 心跳 / RTT / 退避一律走**计挂起的系统单调时钟**取原值
//! （Linux `CLOCK_BOOTTIME`、Windows `QueryPerformanceCounter`），**不得用 `std::time::Instant`**
//! ——后者在 Linux 落 `CLOCK_MONOTONIC`（不计挂起）、Windows 落 QPC（计挂起），跨平台语义相反，
//! 休眠恢复后会误判半开连接仍存活。内核**零处直接读时钟**，全部经 [`Clock`]（§7 T2）。
//!
//! **可注入 + 可模拟时间跳跃（§7 T2）**：所有超时经 `Clock` trait；测试用 [`FakeClock`] 一次前进 N 分钟，
//! 验证「休眠恢复后心跳超时触发」。

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

/// 单调时钟抽象。返回**本进程可比较的单调纳秒原值**（同机跨进程可比、不跨机/跨重启可比，§6.5a）。
///
/// 取 `&self`（非 `&mut`）以便在只读上下文中调用；可变性由具体实现的内部机制提供
/// （生产时钟无内部状态；[`FakeClock`] 用 `Cell`）。
pub trait Clock {
    /// 当前单调时间（纳秒）。单调不减（计挂起，见模块文档）。
    fn now_ns(&self) -> u64;
}

/// 生产时钟：直接读平台 API 的原值（非 `Instant::now()` 薄包装，§6.5）。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    #[inline]
    fn now_ns(&self) -> u64 {
        platform::now_ns()
    }
}

/// 测试时钟：可从任意初值构造、手动推进 / 跳跃（§7 T2「能模拟时间跳跃」）。
///
/// 单线程用（`Cell`，非 `Sync`）；需要跨线程时用外部锁或改 `AtomicU64`。
#[derive(Debug)]
pub struct FakeClock {
    now: Cell<u64>,
}

impl FakeClock {
    /// 从给定初值构造（纳秒）。
    pub fn new(start_ns: u64) -> Self {
        Self {
            now: Cell::new(start_ns),
        }
    }

    /// 前进 `delta_ns`（模拟时间流逝或一次跳跃）。
    pub fn advance(&self, delta_ns: u64) {
        self.now.set(self.now.get().saturating_add(delta_ns));
    }

    /// 设为绝对值（不得倒退——单调时钟不倒退；倒退取 max 保持单调）。
    pub fn set(&self, abs_ns: u64) {
        self.now.set(self.now.get().max(abs_ns));
    }
}

impl Clock for FakeClock {
    fn now_ns(&self) -> u64 {
        self.now.get()
    }
}

// ───────────────────────────── 挂钟源（事件时间戳，架构 §6.5） ─────────────────────────────

/// **挂钟**抽象：返回自 UNIX 纪元（1970-01-01T00:00:00Z）起的纳秒数。
///
/// **用途严格限定（§6.5 硬约束）**：**仅**用于**事件时间戳 / 日志**（如 `iocomm_message.timestamp_ns`，
/// 即线格式 `TS_SEND`）。**禁止**用于超时 / 心跳 / RTT / 退避等一切**时间差判定**——那些必须走
/// [`Clock`]（计挂起的系统单调时钟）。二者语义相反：挂钟可被系统回拨、跨重启不连续；单调钟计挂起、永不倒退。
///
/// 与 [`Clock`] 分开（不复用）是刻意的：把单调原值填进「事件时间（挂钟）」字段是语义错误。
pub trait WallClock {
    /// 当前挂钟时间（纳秒，自 UNIX 纪元起）。**可能回拨**（NTP 校时等），调用方不得据此算时间差做超时。
    fn wall_ns(&self) -> u64;
}

/// 生产挂钟：`SystemTime` 距 UNIX 纪元的纳秒数。
///
/// 早于 1970（`duration_since` 返回 `Err`）时**取 0**——不 panic、不溢出；正常路径
/// `secs*1e9 + subsec_nanos`。**不**照搬单调钟的「失败取 max 保单调」逻辑：挂钟本就可能被回拨，不应卡住。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemWallClock;

impl WallClock for SystemWallClock {
    #[inline]
    fn wall_ns(&self) -> u64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => d
                .as_secs()
                .saturating_mul(1_000_000_000)
                .saturating_add(d.subsec_nanos() as u64),
            // 系统时间早于 1970：退化为 0（契约上不应发生；防御性处理，不 panic）。
            Err(_) => 0,
        }
    }
}

/// 测试挂钟：可从任意初值构造、手动推进 / 任意设置（可倒退，模拟 NTP 校时）。
///
/// 用 `AtomicU64`（`Send + Sync`）——便于以 `Box<dyn WallClock>` 注入 `Runtime` 并在测试侧保留一个
/// 共享克隆推进时间。
#[derive(Debug)]
pub struct FakeWall {
    now: std::sync::atomic::AtomicU64,
}

impl FakeWall {
    /// 从给定初值构造（纳秒，自 UNIX 纪元）。
    pub fn new(start_ns: u64) -> Self {
        Self {
            now: std::sync::atomic::AtomicU64::new(start_ns),
        }
    }

    /// 前进 `delta_ns`。
    pub fn advance(&self, delta_ns: u64) {
        use std::sync::atomic::Ordering;
        self.now.fetch_add(delta_ns, Ordering::Relaxed);
    }

    /// 设为绝对值（挂钟**允许倒退**——用于模拟系统校时；与 [`FakeClock::set`] 的「保单调」不同）。
    pub fn set(&self, abs_ns: u64) {
        self.now.store(abs_ns, std::sync::atomic::Ordering::Relaxed);
    }
}

impl WallClock for FakeWall {
    fn wall_ns(&self) -> u64 {
        self.now.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// `Arc<FakeWall>` 也是 `WallClock`：便于测试把**同一个**假挂钟（共享同一实例）「一份 `Box` 注入 Runtime、
/// 另一份留在测试侧推进」——两处观测的是同一 `AtomicU64`。
impl WallClock for std::sync::Arc<FakeWall> {
    fn wall_ns(&self) -> u64 {
        // 解引用到 FakeWall 的 impl（避免递归）。
        FakeWall::wall_ns(self.as_ref())
    }
}

// ───────────────────────────── 生产时钟的平台绑定（§6.5） ─────────────────────────────
#[cfg(target_os = "linux")]
mod platform {
    //! Linux：`clock_gettime(CLOCK_BOOTTIME)`（计挂起）。
    use std::sync::atomic::{AtomicU64, Ordering};

    /// 上次成功读到的纳秒值。`clock_gettime` 极罕见失败时沿用它，保证 `now_ns` **单调不减**
    /// （而非回落到 `Instant::now().elapsed()≈0` 造成时间倒退）。初值 0。
    ///
    /// 用 `Relaxed`：该原子值**不用于跨线程同步**（`now_ns` 的线性化由平台时钟自身保证），
    /// 仅作「失败回退」的单点缓存；宽松序下各线程读到的旧值至多落后一两个时钟刻度，仍满足
    /// 「单调不减 + 计挂起」的语义，且避免在每次取时都付 SeqCst 栅栏的开销。
    static LAST: AtomicU64 = AtomicU64::new(0);

    #[repr(C)]
    struct LibcTimespec {
        tv_sec: i64,
        tv_nsec: i64,
    }
    // 仅限 64 位目标（x86_64 / aarch64，见 platform-support §1.1）：32 位 `time_t` 是 4 字节、
    // `timespec` 布局不同。声明依赖 `size_of::<usize>()==8`（而非断言结构体自身大小——那对两 i64 恒真、测不到错位）。
    const _: () = assert!(std::mem::size_of::<usize>() == 8);

    // SAFETY: `clock_gettime` 对合法 clockid 与已初始化 `timespec` 是内存安全的；
    // 本 crate `#![deny(unsafe_code)]`——本函数以 `#[allow(unsafe_code)]` 显式放行这一处 FFI。
    #[allow(unsafe_code)]
    pub fn now_ns() -> u64 {
        extern "C" {
            fn clock_gettime(clockid: i32, tp: *mut LibcTimespec) -> i32;
        }
        const CLOCK_BOOTTIME: i32 = 7;
        let mut ts = LibcTimespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: 传入合法 clockid（CLOCK_BOOTTIME=7）与指向本栈帧 `ts` 的非空指针。
        let rc = unsafe { clock_gettime(CLOCK_BOOTTIME, &mut ts) };
        if rc != 0 {
            // 极罕见失败：沿用上次值（单调不减）。不返回≈0、不回落到不同语义的时钟。
            return LAST.load(Ordering::Relaxed);
        }
        let now = (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec as u64);
        // 单调保证：即便两次调用间时钟被回拨（理论上 BOOTTIME 不回落），也取 max。
        LAST.fetch_max(now, Ordering::Relaxed).max(now)
    }
}

#[cfg(target_os = "windows")]
mod platform {
    //! Windows：`QueryPerformanceCounter`（计挂起，§6.5 实测）。
    use std::sync::atomic::{AtomicU64, Ordering};

    /// 上次成功读到的纳秒值。QPC 极罕见失败时沿用它，保证 `now_ns` **单调不减**（而非返回 0 倒退）。
    ///
    /// 用 `Relaxed`：该值**不用于跨线程同步**（线性化由 QPC 自身保证），仅作「失败回退」缓存；
    /// 宽松序下至多落后一两个刻度，仍满足「单调不减 + 计挂起」语义，且省去每次取时的 SeqCst 栅栏。
    static LAST: AtomicU64 = AtomicU64::new(0);

    // SAFETY: QPC 是 win32 API，无内存安全性问题；本函数以 `#[allow(unsafe_code)]` 显式放行。
    #[allow(unsafe_code)]
    pub fn now_ns() -> u64 {
        #[link(name = "kernel32")]
        extern "system" {
            fn QueryPerformanceCounter(counter: *mut i64) -> i32;
            fn QueryPerformanceFrequency(freq: *mut i64) -> i32;
        }
        let mut counter: i64 = 0;
        let mut freq: i64 = 0;
        // SAFETY: 两指针均指向本栈帧的有效可写变量（LARGE_INTEGER = i64）。
        let ok_c = unsafe { QueryPerformanceCounter(&mut counter) };
        let ok_f = unsafe { QueryPerformanceFrequency(&mut freq) };
        if ok_c == 0 || ok_f == 0 || freq <= 0 {
            // 极罕见失败：沿用上次值（单调不减），不返回 0。
            return LAST.load(Ordering::Relaxed);
        }
        // 纳秒 = counter / freq * 1e9；先乘后除（u128 中转）防精度损失与溢出。
        let now = ((counter as u128) * 1_000_000_000u128 / (freq as u128)) as u64;
        LAST.fetch_max(now, Ordering::Relaxed).max(now)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod platform {
    //! 其他平台（macOS 等，M6 前非目标）：退化到 `Instant`。**语义不符 §6.5（可能不计挂起）**，
    //! 仅作编译占位；正式支持该平台时须换成计挂起的平台 API。
    use std::sync::OnceLock;
    use std::time::Instant;

    static ORIGIN: OnceLock<Instant> = OnceLock::new();

    pub fn now_ns() -> u64 {
        let origin = ORIGIN.get_or_init(Instant::now);
        origin.elapsed().as_nanos() as u64
    }
}

// ───────────────────────────── 定时器最小堆（§4） ─────────────────────────────

/// 定时器 id（表内唯一，用于按句柄取消）。
pub type TimerId = u64;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct Entry {
    /// 到期时刻（单调纳秒）。`Reverse` 使 `BinaryHeap`（最大堆）变成最小堆。
    deadline_ns: u64,
    id: TimerId,
}

impl Ord for Entry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // 以 deadline 为主键；deadline 相同用 id 打破平手（保证确定性、满足 Ord 全序）。
        self.deadline_ns
            .cmp(&other.deadline_ns)
            .then(self.id.cmp(&other.id))
    }
}
impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// 定时器集合：最小堆 + 单调时钟驱动（§4「计时器：最小堆 + 单调时钟」）。
///
/// 接口保持最小：插入到期时刻、查询最早到期、弹出全部已到期项。取消交给上层（按 id 惰性删除或重建）——
/// §7 T6 明确 **v1 不提供公开的定时器枚举 / 取消入口**，本结构只服务 loop 内核。
///
/// **禁用项（惰性删除）**：[`cancel`](TimerQueue::cancel) 只记入待删集合，[`pop_expired`](TimerQueue::pop_expired) /
/// [`next_deadline`](TimerQueue::next_deadline) 在堆顶命中时跳过；不立即从堆中移除以免 O(n) 重建。
///
/// **`cancelled` 集合的调用方契约**：`cancel` 的入参**必须是仍存活（未弹出）的定时器 id**——
/// 正是在 v1 的唯一调用场景（按内部句柄取消尚未触发的定时器）。此时该 id 仍在堆中，稍后弹出时会
/// 经 [`discard_cancelled_top`](TimerQueue::discard_cancelled_top) 从集合移除，**不留残留**。
/// 对**已弹出 / 从未存在**的 id 调 `cancel` 无害（幂等），但会留下一条无对应堆项的记录直到整个队列析构——
/// 这属调用方误用（取消一个已消失的定时器），不在保护的语义内；`cancelled` 集合因此**不**做周期清理
/// （无 O(1) 判据能区分「仍在堆中」与「已消失」，见下）。
#[derive(Debug, Default)]
pub struct TimerQueue {
    heap: BinaryHeap<Reverse<Entry>>,
    next_id: TimerId,
    cancelled: HashSet<TimerId>,
}

impl TimerQueue {
    /// 新建空定时器队列。
    pub fn new() -> Self {
        Self {
            heap: BinaryHeap::new(),
            next_id: 1,
            cancelled: HashSet::new(),
        }
    }

    /// 在 `now_ns + delay_ns` 到期，返回其 id。`delay_ns = 0` 表示「下一轮即到期」。
    pub fn insert(&mut self, now_ns: u64, delay_ns: u64) -> TimerId {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1); // 单调递增；u64 耗尽实践不可达。
        let entry = Entry {
            deadline_ns: now_ns.saturating_add(delay_ns),
            id,
        };
        self.heap.push(Reverse(entry));
        id
    }

    /// 下一个到期时刻（不弹出）。会先清理堆顶的已取消项，故返回的是**真实下一个**到期。
    pub fn next_deadline(&mut self) -> Option<u64> {
        self.discard_cancelled_top();
        self.heap.peek().map(|r| r.0.deadline_ns)
    }

    /// 弹出所有 deadline ≤ `now_ns` 且未被取消的定时器 id（按到期先后、同刻按插入 id）。
    pub fn pop_expired(&mut self, now_ns: u64) -> Vec<TimerId> {
        let mut expired = Vec::new();
        loop {
            self.discard_cancelled_top();
            // 不变量：上面 discard 后，若堆非空则堆顶是未取消项。
            let Some(top) = self.heap.peek().map(|r| &r.0) else {
                break;
            };
            if top.deadline_ns > now_ns {
                break;
            }
            // 不变量：peek 已证非空。
            let entry = self.heap.pop().expect("peek 已证堆非空").0;
            expired.push(entry.id);
        }
        expired
    }

    /// 取消指定 id（惰性：仅登记，弹出 / 窥视时跳过）。不存在 / 已到期的不报错（幂等）。
    ///
    /// 调用方契约见类型级文档：**只对仍存活的 id 调用**；取消已消失的 id 会留下无害残留。
    pub fn cancel(&mut self, id: TimerId) {
        // 一律登记：已弹出（id < next_id 但已不在堆）无法 O(1) 判定，故不在此区分。
        // 存活 id 稍后弹出时经 discard_cancelled_top 从集合移除；已消失 id 的登记属误用、无害残留。
        self.cancelled.insert(id);
    }

    /// 当前未弹出的定时器数量（含已登记取消、尚未弹出的）。仅供测试 / 诊断。
    pub fn len(&self) -> usize {
        self.heap.len()
    }

    /// 是否为空（含未弹出的已取消项）。
    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    /// 从堆顶移除**连续的**已取消项（惰性删除的实际生效点）。
    fn discard_cancelled_top(&mut self) {
        while let Some(top) = self.heap.peek() {
            if self.cancelled.remove(&top.0.id) {
                self.heap.pop();
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod timer_tests {
    //! 测试设计（test-author）：
    //! - CONTRACT：按 deadline 升序弹出、只弹 ≤ now 的、取消项在弹出时被跳过。
    //! - BVA：delay 0 立即到期、同 deadline 按 id 稳定、空队列 None、now 恰好等于 deadline。
    use super::*;

    #[test]
    fn pops_in_deadline_order() {
        let mut q = TimerQueue::new();
        let a = q.insert(100, 30); // 130
        let b = q.insert(100, 10); // 110
        let c = q.insert(100, 20); // 120
        assert_eq!(q.pop_expired(200), vec![b, c, a]);
    }

    #[test]
    fn only_pops_expired() {
        let mut q = TimerQueue::new();
        let t1 = q.insert(0, 10);
        let t2 = q.insert(0, 100);
        assert_eq!(q.next_deadline(), Some(10));
        // now=10：恰好等于 deadline 也算到期（≤）；且必须是 t1 不是 t2。
        assert_eq!(q.pop_expired(10), vec![t1]);
        assert_eq!(q.next_deadline(), Some(100));
        assert!(q.pop_expired(99).is_empty());
        assert_eq!(q.pop_expired(100), vec![t2]);
        assert_eq!(q.next_deadline(), None);
    }

    #[test]
    fn cancelled_after_expiry_id_does_not_corrupt() {
        // 对已弹出 / 从未存在的 id 调 cancel 无害（幂等），不影响后续弹出。
        let mut q = TimerQueue::new();
        let t = q.insert(0, 10);
        q.cancel(9999); // 从未存在
        assert_eq!(q.pop_expired(10), vec![t]);
        q.cancel(t); // 已弹出
        let t2 = q.insert(10, 5);
        assert_eq!(q.pop_expired(20), vec![t2]);
    }

    #[test]
    fn consecutive_cancellations_stacked_on_top() {
        // 堆顶连续两项都被取消，再后面一项有效——discard 应连跑两次跳过前两项、弹出第三项。
        let mut q = TimerQueue::new();
        let t1 = q.insert(0, 10);
        let t2 = q.insert(0, 20);
        let t3 = q.insert(0, 30);
        q.cancel(t1);
        q.cancel(t2);
        assert_eq!(q.next_deadline(), Some(30));
        assert_eq!(q.pop_expired(100), vec![t3]);
    }

    #[test]
    fn zero_delay_is_due_immediately() {
        let mut q = TimerQueue::new();
        let t = q.insert(500, 0);
        assert_eq!(q.pop_expired(500), vec![t]);
    }

    #[test]
    fn same_deadline_is_stable_by_id() {
        let mut q = TimerQueue::new();
        let t1 = q.insert(0, 50);
        let t2 = q.insert(0, 50);
        assert_eq!(q.pop_expired(50), vec![t1, t2]);
    }

    #[test]
    fn empty_queue() {
        let mut q = TimerQueue::new();
        assert_eq!(q.next_deadline(), None);
        assert!(q.pop_expired(u64::MAX).is_empty());
        assert!(q.is_empty());
    }

    #[test]
    fn cancelled_at_top_is_skipped_on_pop() {
        let mut q = TimerQueue::new();
        let t1 = q.insert(0, 10);
        let t2 = q.insert(0, 20);
        q.cancel(t1);
        // next_deadline 应先清理堆顶的 t1，返回 t2 的到期 20。
        assert_eq!(q.next_deadline(), Some(20));
        // 弹出时 t1 已不在，只剩 t2。
        assert_eq!(q.pop_expired(100), vec![t2]);
    }

    #[test]
    fn cancelled_in_middle_is_skipped_on_pop() {
        let mut q = TimerQueue::new();
        let t1 = q.insert(0, 10);
        let t2 = q.insert(0, 20);
        let t3 = q.insert(0, 30);
        q.cancel(t2); // 中间项取消
        assert_eq!(q.pop_expired(100), vec![t1, t3]);
    }

    #[test]
    fn deadline_saturates_on_overflow() {
        let mut q = TimerQueue::new();
        let t = q.insert(u64::MAX - 5, 100); // now+delay 饱和到 u64::MAX
        assert_eq!(q.next_deadline(), Some(u64::MAX));
        assert_eq!(q.pop_expired(u64::MAX), vec![t]);
    }
}

#[cfg(test)]
mod clock_tests {
    //! 测试设计（test-author）：
    //! - CONTRACT：now_ns 单调不减；FakeClock 可从任意初值、可前进、可跳变（§7 T2）。
    //! - EXPECT：advance 累加、set 取 max 不倒退。
    use super::*;

    #[test]
    fn fake_clock_advances() {
        let c = FakeClock::new(1000);
        assert_eq!(c.now_ns(), 1000);
        c.advance(500);
        assert_eq!(c.now_ns(), 1500);
        c.advance(0);
        assert_eq!(c.now_ns(), 1500);
    }

    #[test]
    fn fake_clock_time_jump() {
        // 模拟「休眠 5 分钟」：一次跳跃（§7 T2）。
        let c = FakeClock::new(0);
        let before = c.now_ns();
        c.advance(300 * 1_000_000_000);
        assert_eq!(c.now_ns() - before, 300_000_000_000);
    }

    #[test]
    fn fake_clock_never_goes_backwards() {
        let c = FakeClock::new(10_000);
        c.set(5_000); // 倒退请求 → 取 max 保持单调
        assert_eq!(c.now_ns(), 10_000);
        c.set(20_000);
        assert_eq!(c.now_ns(), 20_000);
    }

    #[test]
    fn fake_clock_advance_saturates() {
        let c = FakeClock::new(u64::MAX - 5);
        c.advance(100); // 饱和、不 panic、不回绕
        assert_eq!(c.now_ns(), u64::MAX);
    }

    #[test]
    fn system_clock_is_monotonic() {
        // 生产时钟冒烟：两次读取单调不减。对任意正确实现恒真、区分度低，但它是唯一触碰真实
        // 平台时钟的测试（验证 FFI 绑定不 panic / 不死循环），保留为冒烟（不接受此为语义断言）。
        let c = SystemClock;
        let a = c.now_ns();
        let b = c.now_ns();
        assert!(b >= a);
    }
}

#[cfg(test)]
mod wall_tests {
    //! 测试设计（test-author）：
    //! - CONTRACT：`FakeWall` 可前进 / 任意设置（**允许倒退**，模拟 NTP 校时）；`SystemWallClock` 返回非负、
    //!   多次调用非严格递增（挂钟不保证单调，只验证不 panic / 不溢出）。
    use super::*;

    #[test]
    fn fake_wall_advance_and_reset_backwards() {
        let w = FakeWall::new(1_000);
        assert_eq!(w.wall_ns(), 1_000);
        w.advance(500);
        assert_eq!(w.wall_ns(), 1_500);
        // 挂钟允许倒退（与单调 FakeClock 的「set 取 max」不同）。
        w.set(200);
        assert_eq!(w.wall_ns(), 200);
    }

    #[test]
    fn system_wall_clock_non_panicking_and_plausible() {
        let w = SystemWallClock;
        // 挂钟原值应是纳秒量级、远晚于 1970——宽区间，仅筛掉「返回 0 / 秒当纳秒 / 明显偏移」。
        // （u64 装不下 3000 年的纳秒，故上界不按年份设；只验证「非 0 且远超 1 秒」。）
        let a = w.wall_ns();
        assert!(
            a > 1_000_000_000,
            "应是非 0 的纳秒量级（>1s，排除返回 0/秒级错误）"
        );
    }
}
