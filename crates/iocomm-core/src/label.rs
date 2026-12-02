//! 进程级 Runtime 标签分配器（架构 §5.1，N-68）。
//!
//! 每个 Runtime 在 `runtime_create` 时从进程级分配器取一个 **label（1..=255）**，
//! 同一时刻存活 Runtime 两两不同；销毁时归还、可被后续 Runtime 复用。
//!
//! label 的唯一职责是让跨 Runtime 的句柄误用变成确定性错误：把 A 的句柄传给 B 时，
//! 标签比对失败 → `STALE_HANDLE`（见 [`crate::handle`]）。无它时两个 Runtime 都从 `(1,1)` 起编号，
//! A 的句柄在 B 上会静默命中同号对象。
//!
//! **上限 255 个存活 Runtime/进程**：耗尽 → `acquire` 返回 `None`（调用方 `runtime_create`
//! 映射为 `RESOURCE_EXHAUSTED`）。label 0 保留（句柄中「0 标签」非法）。

use std::sync::{Mutex, OnceLock};

/// label 合法上界（含）：255（8 位 Runtime 标签）。与 [`crate::handle::MAX_LABEL`] 同值、单一来源。
pub use crate::handle::MAX_LABEL;

/// `u64` 的位宽（每个位图字容纳的 label 数）。命名以说明 `acquire` 里的字→label 换算。
const BITS_PER_WORD: u32 = 64;

/// label 位图：`bit i`（`1..=255`）置位 = 该 label 已被占用。`bit 0` 永不置位（0 保留）。
///
/// 用 `[u64; 4]` 表示 256 位（只用到 1..=255）。位运算定长、无 unsafe。
#[derive(Debug)]
struct Bitmap {
    words: [u64; 4],
    /// 当前已占用数量，用于快速判满。
    used: u32,
}

impl Bitmap {
    const fn new() -> Self {
        // bit 0 永久视为「已占用」：label 0 保留，让 `trailing_zeros` 自然从 label 1 起找空位。
        // 这不计入 `used`，故可用容量仍是 255（label 1..=255）。
        Self {
            words: [1u64, 0, 0, 0],
            used: 0,
        }
    }

    /// 找出最小的空闲 label（`1..=255`）。无空闲 → `None`。
    fn acquire(&mut self) -> Option<u32> {
        if self.used >= MAX_LABEL {
            return None;
        }
        for (wi, word) in self.words.iter_mut().enumerate() {
            // 跳过已占满的字（含 word[0] 的 bit0 哨兵之外的满字）。
            if *word == u64::MAX {
                continue;
            }
            // 最低位的 0 = 最小空闲位；label 0 因 bit0 哨兵而不会被选中。
            // trailing_zeros 范围 0..=63。
            let free_bit = (!*word).trailing_zeros();
            // 证明 `wi as u32` 不截断：wi 来自对长度 4 数组的 enumerate ⇒ wi ≤ 3，label 最大 3*64+63=255。
            let label = (wi as u32) * BITS_PER_WORD + free_bit;
            if label == 0 || label > MAX_LABEL {
                // 不可达：bit0 哨兵排除 label 0；最高位 255 受 `*word == u64::MAX` 跳过保护。
                continue;
            }
            *word |= 1u64 << free_bit;
            self.used += 1;
            return Some(label);
        }
        None
    }

    /// 归还 label。越界 / 0 / 未占用 → 静默忽略（幂等、不 panic）。
    fn release(&mut self, label: u32) {
        if label == 0 || label > MAX_LABEL {
            return;
        }
        let (wi, bi) = ((label / BITS_PER_WORD) as usize, label % BITS_PER_WORD);
        let mask = 1u64 << bi;
        if self.words[wi] & mask != 0 {
            self.words[wi] &= !mask;
            self.used -= 1;
        }
    }
}

/// 进程级标签分配器（`Mutex<Bitmap>` 包裹，提供 `Send + Sync` 的内部可变性）。
#[derive(Debug)]
pub struct LabelAllocator {
    inner: Mutex<Bitmap>,
}

impl LabelAllocator {
    /// 新建空分配器。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Bitmap::new()),
        }
    }

    /// 取最小空闲 label。耗尽（255 个都在用）→ `None`。
    ///
    /// label 0 永不返回；并发安全（内部互斥）。
    pub fn acquire(&self) -> Option<u32> {
        // Mutex 中毒时仍取内部值：临界区（`Bitmap::acquire`）只做整数位运算、不会 panic，
        // 故中毒不可能来自本锁；位图状态始终自洽，取回后继续用是安全的。
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.acquire()
    }

    /// 归还 label（幂等；越界 / 0 / 未占用静默忽略）。
    pub fn release(&self, label: u32) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.release(label);
    }
}

impl Default for LabelAllocator {
    fn default() -> Self {
        Self::new()
    }
}

/// 进程级全局分配器（`runtime_create` 使用）。
static GLOBAL: OnceLock<LabelAllocator> = OnceLock::new();

/// 取得进程级全局分配器的引用（首次调用惰性初始化）。
pub fn global() -> &'static LabelAllocator {
    GLOBAL.get_or_init(LabelAllocator::new)
}

#[cfg(test)]
mod tests {
    //! 测试设计清单（test-author）：
    //! - CONTRACT：label ∈ 1..=255、0 保留、同时存活两两不同、释放可复用、耗尽→None。
    //! - EXPECT：最小空闲优先（first_acquire_is_one）、归还即复取（released_label_is_reused）。
    //! - BVA：下界 0 永不分配（never_returns_zero / release 0 忽略）、上界 255（exhausts_at_255
    //!   取满 + 第 256 次 None + 边界 255 释后复取）、越界释放（release_out_of_range_is_noop）。
    //! - DIST：并发互异（concurrent_acquire_yields_distinct_labels，8 线程耗尽后无重复且恰好 255 个）。
    use super::*;

    #[test]
    fn first_acquire_is_one() {
        // 最小空闲优先 ⇒ 第一个拿到的是 1（0 保留）。
        let a = LabelAllocator::new();
        assert_eq!(a.acquire(), Some(1));
        assert_eq!(a.acquire(), Some(2));
    }

    #[test]
    fn released_label_is_reused() {
        let a = LabelAllocator::new();
        let l1 = a.acquire().unwrap();
        let _l2 = a.acquire().unwrap();
        a.release(l1);
        // 最小的空闲（1）被重新分配。
        assert_eq!(a.acquire(), Some(l1));
    }

    #[test]
    fn never_returns_zero() {
        let a = LabelAllocator::new();
        for _ in 0..MAX_LABEL {
            assert_ne!(a.acquire().unwrap(), 0);
        }
    }

    #[test]
    fn exhausts_at_255() {
        let a = LabelAllocator::new();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..MAX_LABEL {
            let l = a.acquire().expect("应有空闲 label");
            assert!(seen.insert(l), "label {l} 重复分配");
        }
        // 255 个都占用后再取 → None。
        assert_eq!(a.acquire(), None);
        // 归还上界 label 255 后可再取到 255（边界复取）。
        a.release(MAX_LABEL);
        assert_eq!(a.acquire(), Some(MAX_LABEL));
        assert_eq!(a.acquire(), None);
        // 归还一个低位 label 后可再取。
        a.release(1);
        assert_eq!(a.acquire(), Some(1));
    }

    #[test]
    fn release_out_of_range_is_noop() {
        let a = LabelAllocator::new();
        let l = a.acquire().unwrap();
        // 越界 / 0 / 未占用：静默忽略，不影响已占用。
        a.release(0);
        a.release(256);
        a.release(999);
        a.release(200); // 未占用
                        // 已占用的 l 未受影响：取满后仍 None（若误释放会多一个空位）。
        let total = 1 + (0..MAX_LABEL - 1).filter(|_| a.acquire().is_some()).count();
        assert_eq!(total, MAX_LABEL as usize);
        assert_eq!(a.acquire(), None);
        let _ = l;
    }

    #[test]
    fn concurrent_acquire_yields_distinct_labels() {
        use std::collections::HashSet;
        use std::sync::Arc;
        let a = Arc::new(LabelAllocator::new());
        let mut handles = Vec::new();
        for _ in 0..8 {
            let a = Arc::clone(&a);
            handles.push(std::thread::spawn(move || {
                let mut got = Vec::new();
                while let Some(l) = a.acquire() {
                    got.push(l);
                }
                got
            }));
        }
        let mut all = Vec::new();
        for h in handles {
            all.extend(h.join().unwrap());
        }
        let set: HashSet<u32> = all.iter().copied().collect();
        assert_eq!(all.len(), set.len(), "并发下出现重复 label");
        assert_eq!(set.len(), MAX_LABEL as usize, "应恰好分完 255 个");
    }

    #[test]
    fn global_is_singleton() {
        // 两次取到同一引用（OnceLock）。
        let p1 = global() as *const LabelAllocator;
        let p2 = global() as *const LabelAllocator;
        assert_eq!(p1, p2);
    }
}
