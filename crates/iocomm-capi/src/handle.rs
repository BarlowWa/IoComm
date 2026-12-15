//! 两平面句柄注册表：把 `!Send` 的 [`Runtime`] 安全地暴露为不透明 `u64`。
//!
//! ## 为什么要分两平面
//!
//! `Runtime` 独占 `EventLoop`（`Box<dyn Clock>` + `mio::Poll`）故 **`!Send`**——它必须留在 loop 线程。
//! 但它持有的 [`RuntimeShared`]（`Arc`）是 `Send + Sync`，状态面控制（start/stop/drain/wakeup）可在任意线程调用
//! （架构 §3.3）。因此本注册表把每个 Runtime 拆成两个平面：
//!
//! - **状态面**：`Entry.shared`（`Arc<RuntimeShared>`）——任意线程读、调控制方法。
//! - **loop 面**：`Entry.loop_plane`（`Mutex<LoopPlane(Option<Runtime>)>`）——仅 loop 线程操作（run_once/run_for/destroy）。
//!
//! ## 句柄编码与代际（与 `iocomm_core::handle` 同语义；core 的编解码是 `pub(crate)`，此处本地复制）
//!
//! `u64 = 代际(高32) | Runtime标签(中8) | 索引(低24)`，三段均从 1、0 保留。
//!
//! **槽位是持久的**：销毁时**不删除槽**，而是清空 `entry` 并 `generation += 1`；复用时沿用已递增的代际，
//! 故 `create→destroy→create` 复用同一 index/label 时，新句柄的代际不同 → 旧句柄数值不同、`lookup` 必 STALE
//! （c-abi §4「已销毁→任意入口 STALE_HANDLE」）。这与 `iocomm_core::handle::HandleTable` 一致。
//!
//! ## destroy 顺序（避免在持表锁时 drop Runtime）
//!
//! 持表锁：置 `destroyed=true`（SeqCst）→ 取走 `entry` → 代际 +1 → 释放表锁 → 再锁 `loop_plane`、
//! `take()` 出 `Runtime` 并 drop（标签在门面 `Drop` 中恰好释放一次）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use facade::runtime::{Runtime, RuntimeShared};
use iocomm_core::error::ErrorCode;

// ── 句柄编解码（与 iocomm_core::handle 同布局）──

const INDEX_BITS: u32 = 24;
const LABEL_BITS: u32 = 8;
const INDEX_MASK: u64 = (1u64 << INDEX_BITS) - 1;
const LABEL_MASK: u64 = (1u64 << LABEL_BITS) - 1;
const LABEL_SHIFT: u32 = INDEX_BITS; // 24
const GEN_SHIFT: u32 = INDEX_BITS + LABEL_BITS; // 32

/// 由 (代际, 标签, 索引) 编码为 `u64`。调用方保证三段非 0 且在位宽内。
fn pack(generation: u32, label: u32, index: u32) -> u64 {
    ((generation as u64) << GEN_SHIFT) | ((label as u64) << LABEL_SHIFT) | (index as u64)
}

/// 解码为 (代际, 标签, 索引)。
fn unpack(h: u64) -> (u32, u32, u32) {
    let generation = (h >> GEN_SHIFT) as u32;
    let label = ((h >> LABEL_SHIFT) & LABEL_MASK) as u32;
    let index = (h & INDEX_MASK) as u32;
    (generation, label, index)
}

// ── 注册表 ──

/// `!Send` 的 Runtime 的持有槽。仅经 `Entry.loop_plane` 的 Mutex 访问（架构 §3.3：loop 面仅 loop 线程）。
struct LoopPlane(Option<Runtime>);

// SAFETY: `LoopPlane` 内含 `!Send` 的 Runtime，但 run_once/run_for/destroy 只在 loop 线程操作它（架构 §3.3），
// 且所有访问都经 `Mutex<LoopPlane>`（互斥 + 内存序保证），跨线程传递 Box 引用本身不引入数据竞争。
// 「仅在 loop 线程调用」是调用方契约（§3.3：违反属 UB，库不检测），本层不做线程 ID 断言。
unsafe impl Send for LoopPlane {}

/// 一个存活 Runtime 的注册项（不含代际——代际在 [`Slot`] 上，销毁后仍保留以判定陈旧句柄）。
pub(crate) struct Entry {
    /// Runtime 标签（编码进句柄；与句柄中段一致）。
    label: u32,
    /// 状态面（Send+Sync，任意线程控制）。
    shared: Arc<RuntimeShared>,
    /// loop 面（!Send，仅 loop 线程经 Mutex 访问）。
    loop_plane: Mutex<LoopPlane>,
    /// 销毁标志。**每个 capi 入口都须先查**——`RuntimeShared` 的只读 getter 不查它，
    /// 故不能只依赖门面转发（见 destroy 注释）。
    destroyed: AtomicBool,
}

/// 注册表的持久槽：`generation` 在销毁时 +1、复用时沿用，`entry` 为当前占用（空闲为 `None`）。
/// 索引 0 为哨兵（`entry` 恒 `None`，永不用）。
struct Slot {
    generation: u32,
    entry: Option<Arc<Entry>>,
}

/// 进程级 Runtime 注册表。
static TABLE: Mutex<Vec<Slot>> = Mutex::new(Vec::new());

/// 锁表；中毒时取内部值（临界区不 panic 时不发生；取回继续用是安全的）。
fn lock_table() -> MutexGuard<'static, Vec<Slot>> {
    TABLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 登记一个 Runtime，返回其不透明句柄。索引满 → `ResourceExhausted`。
pub fn insert(rt: Runtime) -> Result<u64, ErrorCode> {
    let label = rt.label();
    let shared = rt.shared();
    let mut table = lock_table();
    // 找一个空闲槽（索引 0 哨兵除外）；到末尾则新增。
    let mut idx = 1usize;
    loop {
        if idx >= table.len() {
            if idx > INDEX_MASK as usize {
                return Err(ErrorCode::ResourceExhausted);
            }
            // 新槽代际从 1 起（resize 补齐中间空槽）。
            table.resize_with(idx + 1, || Slot {
                generation: 1,
                entry: None,
            });
            break;
        }
        if table[idx].entry.is_none() {
            break;
        }
        idx += 1;
    }
    // 复用空闲槽时沿用其「销毁时已 +1」的代际；新槽为 1。
    let generation = table[idx].generation.max(1);
    let entry = Arc::new(Entry {
        label,
        shared,
        loop_plane: Mutex::new(LoopPlane(Some(rt))),
        destroyed: AtomicBool::new(false),
    });
    table[idx].entry = Some(entry);
    Ok(pack(generation, label, idx as u32))
}

/// 按句柄查注册项：校验 index / 代际 / 标签 + 销毁标志。任一不符 → `StaleHandle`。
pub fn lookup(h: u64) -> Result<Arc<Entry>, ErrorCode> {
    let (generation, label, index) = unpack(h);
    if generation == 0 || label == 0 || index == 0 {
        return Err(ErrorCode::StaleHandle);
    }
    let table = lock_table();
    let slot = table.get(index as usize).ok_or(ErrorCode::StaleHandle)?;
    // 代际不符（已销毁 / 槽位被复用）——销毁后槽在表内但代际已 +1。
    if slot.generation != generation {
        return Err(ErrorCode::StaleHandle);
    }
    let entry = slot.entry.as_ref().ok_or(ErrorCode::StaleHandle)?;
    if entry.label != label || entry.destroyed.load(Ordering::SeqCst) {
        return Err(ErrorCode::StaleHandle);
    }
    Ok(Arc::clone(entry))
}

/// 在状态面上执行 `f`（任意线程）。句柄无效 / 已销毁 → `StaleHandle`。
///
/// 注：`lookup` 与 `f` 之间若另一线程并发 `destroy`，本调用仍可能完成一次 `f`（destroy 与「正在使用某句柄」
/// 并发属调用方误用——§3.3 销毁非线程安全、须调用方串行化；本层不引入额外全局锁窗口）。
pub fn with_state<R>(h: u64, f: impl FnOnce(&RuntimeShared) -> R) -> Result<R, ErrorCode> {
    let entry = lookup(h)?;
    Ok(f(&entry.shared))
}

/// 在 loop 面上执行 `f`（**仅 loop 线程**；调用方保证）。句柄无效 / 已销毁 → `StaleHandle`。
pub fn with_loop<R>(h: u64, f: impl FnOnce(&mut Runtime) -> R) -> Result<R, ErrorCode> {
    let entry = lookup(h)?;
    let mut plane = entry.loop_plane.lock().unwrap_or_else(|e| e.into_inner());
    let rt = plane.0.as_mut().ok_or(ErrorCode::StaleHandle)?;
    Ok(f(rt))
}

/// 同 [`with_loop`]，但**非阻塞取锁**：`loop_plane.try_lock()` 失败（另一线程正处 `run_once(T)` 内）
/// → `Ok(None)`（**锁忙**，闭包未执行、未做任何检查）；成功 → `Ok(Some(f(rt)))`；rt 句柄无效 → `Err(StaleHandle)`
/// （`lookup` 只取注册表锁、不经 loop-plane）。供 recv 轮询等待使用。
pub fn try_with_loop<R>(h: u64, f: impl FnOnce(&mut Runtime) -> R) -> Result<Option<R>, ErrorCode> {
    let entry = lookup(h)?;
    let mut plane = match entry.loop_plane.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
    };
    let rt = plane.0.as_mut().ok_or(ErrorCode::StaleHandle)?;
    Ok(Some(f(rt)))
}

/// 销毁：置 destroyed → 取走 entry → 代际 +1 → 释放表锁 → 取 loop_plane 中 Runtime 并 drop（释放标签）。
/// 幂等（无此句柄 / 代际不符即无操作）。**绝不持表锁 drop Runtime**。
pub fn destroy(h: u64) {
    let (generation, label, index) = unpack(h);
    if generation == 0 || label == 0 || index == 0 {
        return;
    }
    // 1) 持表锁：校验 + 置 destroyed + 取走 entry + 代际 +1（槽保留，供代际判定）。
    let entry = {
        let mut table = lock_table();
        let Some(slot) = table.get_mut(index as usize) else {
            return;
        };
        if slot.generation != generation {
            return;
        }
        let Some(entry) = slot.entry.as_ref() else {
            return;
        };
        if entry.label != label {
            return;
        }
        entry.destroyed.store(true, Ordering::SeqCst);
        let entry = slot.entry.take().expect("上面已判 entry 为 Some");
        // 代际 +1（0 保留；wrap 实践不可达）。
        slot.generation = slot.generation.wrapping_add(1).max(1);
        entry
    };
    // 2) 释放表锁后，再取 loop_plane 中的 Runtime 并 drop（标签经门面 Drop 释放一次）。
    let rt = entry
        .loop_plane
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .take();
    drop(rt);
}

#[cfg(test)]
mod tests {
    use super::*;
    use facade::runtime::{DriverMode, RuntimeConfig};
    use std::sync::Mutex as StdMutex;

    /// 串行锁：本模块用例共享进程级静态 [`TABLE`]，并行会互相抢槽/推进代际。集成测试另有一套但二者不并发
    /// （不同测试二进制）。本模块内所有「建 Runtime」用例都持此锁。
    static LOCK: StdMutex<()> = StdMutex::new(());

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn make_runtime() -> Runtime {
        Runtime::new(RuntimeConfig {
            node_id: 1,
            driver_mode: DriverMode::Manual,
            ..RuntimeConfig::default()
        })
        .unwrap()
    }

    #[test]
    fn pack_first_handle_is_gen1_label1_index1() {
        // 架构 §5.1: 首个合法句柄为 (1<<32)|(1<<24)|1。
        assert_eq!(pack(1, 1, 1), (1u64 << 32) | (1u64 << 24) | 1);
        assert_eq!(unpack(pack(2, 7, 100)), (2, 7, 100));
    }

    #[test]
    fn insert_lookup_destroy_roundtrip() {
        let _g = lock();
        let rt = make_runtime();
        let expected_label = rt.label();
        let h = insert(rt).unwrap();
        let (gen, label, index) = unpack(h);
        assert!(gen >= 1, "代际应 ≥ 1");
        assert_eq!(label, expected_label);
        assert!(index >= 1);
        with_state(h, |s| {
            assert_eq!(s.state(), facade::runtime::RuntimeState::Created)
        })
        .unwrap();
        destroy(h);
        assert_eq!(lookup(h).err(), Some(ErrorCode::StaleHandle));
    }

    #[test]
    fn destroy_then_recreate_old_handle_is_stale() {
        let _g = lock();
        // 关键：create→destroy→create 复用 index/label 时，新句柄代际不同 → 旧句柄 STALE。
        let h1 = insert(make_runtime()).unwrap();
        destroy(h1);
        let h2 = insert(make_runtime()).unwrap();
        assert_ne!(h1, h2, "槽位复用时新句柄不得与旧句柄数值相同");
        assert_eq!(
            lookup(h1).err(),
            Some(ErrorCode::StaleHandle),
            "旧句柄必须 STALE"
        );
        assert!(lookup(h2).is_ok(), "新句柄应有效");
        destroy(h2);
    }

    #[test]
    fn zero_and_garbage_handles_are_stale() {
        assert_eq!(lookup(0).err(), Some(ErrorCode::StaleHandle));
        assert_eq!(lookup(u64::MAX).err(), Some(ErrorCode::StaleHandle));
    }
}
