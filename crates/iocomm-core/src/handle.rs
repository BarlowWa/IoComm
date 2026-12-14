//! 句柄表（架构 §5.1）：Runtime 标签 + 代际 + 索引。
//!
//! 句柄是对外稳定的 `u64` 不透明标识；本模块为其编解码与槽位管理提供唯一实现。
//!
//! 编码（§5.1，与 C ABI §2 一致）：
//! ```text
//! Handle = u64
//!   ├─ 高 32 位：代际 generation（从 1 起，0 保留）
//!   ├─ 中  8 位：Runtime 标签 label（从 1 起，0 保留；每进程至多 255 个 Runtime）
//!   └─ 低 24 位：索引 index（从 1 起，0 保留为无效句柄）
//! ```
//!
//! 查找顺序（§5.1）：先校验**种类** → 再比对 **Runtime 标签**（不等即 `StaleHandle`）→ 最后比对**代际**；
//! 任一不符 → `StaleHandle`。这样把 A 的句柄传给 B、或把 conn 句柄传给 endpoint 函数，都会确定性失败，
//! 而不是静默命中同号对象。
//!
//! **槽位按需增长、不按 `max_handles` 预分配**（§5.1 N-64）：销毁的槽位标记为空闲并**复用**（复用时代际 +1），
//! `max_handles` 是**准入上限**而非内存预留，超限 → `ResourceExhausted`。

use crate::error::ErrorCode;

/// 对象种类。**种类也是句柄语义的一部分**：把 `conn` 句柄传给 `endpoint_*` 被拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Runtime 是句柄表的主人，不占 `max_handles` 名额（本表不管理它）。
    Runtime,
    Endpoint,
    Conn,
    Subscription,
    Snapshot,
    Monitor,
}

/// 句柄校验失败原因（内部诊断用；对外统一映射为 `StaleHandle`，不暴露细分给调用方）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HandleError {
    /// Runtime 标签不符（典型的跨 Runtime 误用）。
    WrongLabel,
    /// 种类不符（把 conn 当 endpoint 用等）。
    WrongKind,
    /// 代际不符（句柄已销毁或槽位被复用）。
    StaleGeneration,
    /// 索引为 0 / 越界，或该槽位从未分配过。
    InvalidIndex,
}

impl From<HandleError> for ErrorCode {
    fn from(_: HandleError) -> Self {
        // 架构 §5.1：种类 / 标签 / 代际任一不符一律 STALE_HANDLE。
        ErrorCode::StaleHandle
    }
}

/// 低 24 位索引的位宽与掩码。
const INDEX_BITS: u32 = 24;
const INDEX_MASK: u64 = (1u64 << INDEX_BITS) - 1;
/// 中 8 位 Runtime 标签的位宽与掩码。
const LABEL_BITS: u32 = 8;
const LABEL_MASK: u64 = (1u64 << LABEL_BITS) - 1;
/// 代际左移位数（index + label 共 32 位）。
const GEN_SHIFT: u32 = INDEX_BITS + LABEL_BITS; // 32
/// 标签左移位数（index 占低 24 位）。
const LABEL_SHIFT: u32 = INDEX_BITS; // 24

/// 索引的合法上界（含）：`2^24 - 1`。
pub const MAX_INDEX: u32 = (1u32 << INDEX_BITS) - 1;
/// Runtime 标签的合法上界（含）：255（每进程至多 255 个存活 Runtime，§5.1）。
pub const MAX_LABEL: u32 = (1u32 << LABEL_BITS) - 1;
/// `max_handles` 允许的最大值（索引 24 位，§5.1 / C ABI §6.0）。
pub const MAX_HANDLES: u32 = MAX_INDEX;
/// `max_handles` 的契约默认值（§6.0）。
pub const DEFAULT_MAX_HANDLES: u32 = 4096;

/// 把 (generation, label, index) 编码为 `u64`。调用方保证三段均非 0 且在各自位宽内。
pub(crate) fn pack(generation: u32, label: u32, index: u32) -> u64 {
    debug_assert!(generation != 0, "代际 0 是保留值");
    debug_assert!(label != 0 && label <= MAX_LABEL, "标签越界");
    debug_assert!(index != 0 && index <= MAX_INDEX, "索引越界");
    ((generation as u64) << GEN_SHIFT) | ((label as u64) << LABEL_SHIFT) | (index as u64)
}

/// 解码句柄为 (generation, label, index)。
pub(crate) fn unpack(handle: u64) -> (u32, u32, u32) {
    let generation = (handle >> GEN_SHIFT) as u32;
    let label = ((handle >> LABEL_SHIFT) & LABEL_MASK) as u32;
    let index = (handle & INDEX_MASK) as u32;
    (generation, label, index)
}

/// 第一个合法句柄：`(1<<32)|(1<<24)|1`，绝不为 0（§5.1）。
pub const FIRST_HANDLE: u64 = (1u64 << GEN_SHIFT) | (1u64 << LABEL_SHIFT) | 1;

#[derive(Debug)]
struct Slot<O> {
    /// 当前代际（分配时从 1 起；每次释放 +1，故复用处代际只增不减）。
    generation: u32,
    kind: Kind,
    /// `Some` = 占用；`None` = 空闲（可复用）。
    object: Option<O>,
}

/// 句柄表：一种 Runtime 内五类对象（endpoint / conn / subscription / snapshot / monitor）共用。
///
/// Runtime 本身是表的主人、不占 `max_handles` 名额，**不由本表管理**。
#[derive(Debug)]
pub struct HandleTable<O> {
    /// Runtime 标签（创建期固定，从 1 起）。
    label: u32,
    /// `max_handles`：五类对象句柄的准入上限（且 ≤ `MAX_HANDLES`）。
    max_handles: u32,
    /// 槽位：`None` 仅作索引 0 的占位（使合法句柄非 0）；其余为 `Some(Slot{..})`，占用由 `object` 判别。
    slots: Vec<Option<Slot<O>>>,
    /// 当前存活对象数（用于 `max_handles` 准入判定）。
    live: u32,
}

impl<O> HandleTable<O> {
    /// 新建表。`label` 须在 1..=255；`max_handles == 0` 取默认 `DEFAULT_MAX_HANDLES`，且不得超过 `MAX_HANDLES`。
    ///
    /// # Errors
    /// - `InvalidArgument`：`label` 越界（0 或 > 255）、或 `max_handles > MAX_HANDLES`。
    pub fn new(label: u32, max_handles: u32) -> Result<Self, ErrorCode> {
        if label == 0 || label > MAX_LABEL {
            return Err(ErrorCode::InvalidArgument);
        }
        let max_handles = if max_handles == 0 {
            DEFAULT_MAX_HANDLES
        } else {
            max_handles
        };
        if max_handles > MAX_HANDLES {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(Self {
            label,
            max_handles,
            // 索引 0 占位（永不分配），使任何合法句柄非 0。
            slots: vec![None],
            live: 0,
        })
    }

    /// Runtime 标签。
    pub fn label(&self) -> u32 {
        self.label
    }

    /// 当前存活对象数。
    pub fn live(&self) -> u32 {
        self.live
    }

    /// 统计指定种类的存活对象数（按占用槽的 `kind` 过滤）。
    ///
    /// 用于「端点与连接共用一张表」时按种取数——例如 `endpoint_count` 不能直接返回 [`live`](Self::live)，
    /// 否则会把连接一并计入。
    pub fn count(&self, kind: Kind) -> u32 {
        // 窄化证明：结果 ≤ slots.len() ≤ max_handles+1 ≤ MAX_INDEX+1 < 2^32（`new` 已保证 max_handles ≤ MAX_HANDLES=MAX_INDEX），故 `as u32` 无损。
        self.slots
            .iter()
            .flatten()
            .filter(|s| s.object.is_some() && s.kind == kind)
            .count() as u32
    }

    /// 按**槽位下标升序**列出指定种类存活对象的句柄（枚举用，如 `endpoint_get` 的 0 基 `nth`）。
    ///
    /// 索引 0 的永久占位 `None` 被跳过；已释放（`object: None`）的槽不计入。与 [`count`](Self::count)
    /// 同款过滤——下标升序即槽位顺序，**跳过空洞**后仍保持升序（复用的空闲槽以新下标参与排序）。
    /// 句柄由当前代际重新编码，故对存活对象恒可 [`get`](Self::get)。
    pub fn handles_of(&self, kind: Kind) -> impl Iterator<Item = u64> + '_ {
        let label = self.label;
        self.slots.iter().enumerate().filter_map(move |(i, s)| {
            s.as_ref()
                .filter(|slot| slot.object.is_some() && slot.kind == kind)
                // 窄化证明：i ≤ slots.len()-1 ≤ max_handles ≤ MAX_HANDLES = MAX_INDEX < 2^32，故 `i as u32` 无损。
                .map(|slot| pack(slot.generation, label, i as u32))
        })
    }

    /// 插入对象，返回其句柄。超 `max_handles` → `ResourceExhausted`。
    ///
    /// 优先复用第一个空闲槽（代际沿用其「已 +1」的值）；否则追加新槽（代际从 1 起）。
    ///
    /// # Errors
    /// - `ResourceExhausted`：存活对象数已达 `max_handles`。
    pub fn insert(&mut self, kind: Kind, object: O) -> Result<u64, ErrorCode> {
        if self.live >= self.max_handles {
            return Err(ErrorCode::ResourceExhausted);
        }
        // 找一个「已存在但空闲」的槽（索引 0 的 None 不算，跳过）。
        if let Some(idx) = (1..self.slots.len())
            .find(|&i| self.slots[i].as_ref().is_some_and(|s| s.object.is_none()))
        {
            // 不变量：find 已确保该槽为 Some(Slot{object: None})，且 find 范围从 1 起。
            if let Some(slot) = self.slots[idx].as_mut() {
                debug_assert!(slot.generation >= 2, "复用的空闲槽代际应已 +1");
                slot.kind = kind;
                slot.object = Some(object);
                self.live += 1;
                return Ok(pack(slot.generation, self.label, idx as u32));
            }
        }
        // 追加新槽，代际从 1 起。
        let idx = self.slots.len();
        self.slots.push(Some(Slot {
            generation: 1,
            kind,
            object: Some(object),
        }));
        self.live += 1;
        Ok(pack(1, self.label, idx as u32))
    }

    /// 按句柄与期望种类查找对象（只读）。校验：索引 → 代际 → 种类 → 标签（§5.1）。
    ///
    /// # Errors
    /// 任意 `HandleError`（索引/代际/种类/标签不符）——对外统一 `StaleHandle`。
    pub fn get(&self, handle: u64, kind: Kind) -> Result<&O, HandleError> {
        let idx = self.locate(handle, kind)?;
        // 不变量：locate 通过 ⇒ 该槽为占用（object: Some），且索引在界内。
        self.slots[idx]
            .as_ref()
            .and_then(|s| s.object.as_ref())
            .ok_or(HandleError::InvalidIndex)
    }

    /// 按句柄与期望种类可变查找对象。
    ///
    /// # Errors
    /// 同 [`get`](Self::get)。
    pub fn get_mut(&mut self, handle: u64, kind: Kind) -> Result<&mut O, HandleError> {
        let idx = self.locate(handle, kind)?;
        self.slots[idx]
            .as_mut()
            .and_then(|s| s.object.as_mut())
            .ok_or(HandleError::InvalidIndex)
    }

    /// 销毁句柄对应对象：槽位置空闲（可复用）并**代际 +1**，返回被移除的对象。
    ///
    /// # Errors
    /// - `StaleHandle`：句柄已失效 / 种类 / 标签不符。
    pub fn remove(&mut self, handle: u64, kind: Kind) -> Result<O, ErrorCode> {
        let idx = self.locate(handle, kind).map_err(ErrorCode::from)?;
        // 不变量：locate 通过 ⇒ 该槽为占用（object: Some）。
        let slot = self.slots[idx].as_mut().ok_or(ErrorCode::StaleHandle)?;
        let object = slot.object.take().ok_or(ErrorCode::StaleHandle)?;
        // 代际 +1（0 保留；wrap 实践不可达但仍守不变量）。
        slot.generation = slot.generation.wrapping_add(1).max(1);
        self.live -= 1;
        Ok(object)
    }

    /// 校验句柄并返回槽位下标。顺序：索引 → 代际 → 种类 → 标签（§5.1）。
    fn locate(&self, handle: u64, kind: Kind) -> Result<usize, HandleError> {
        let (generation, label, index) = unpack(handle);
        if index == 0 || index > MAX_INDEX {
            return Err(HandleError::InvalidIndex);
        }
        let slot = self
            .slots
            .get(index as usize)
            .and_then(Option::as_ref)
            .ok_or(HandleError::InvalidIndex)?;
        // 代际不符（已销毁 / 槽位被复用）——先于「是否释放」，因释放后代际已 +1。
        if slot.object.is_none() || slot.generation != generation {
            return Err(HandleError::StaleGeneration);
        }
        if slot.kind != kind {
            return Err(HandleError::WrongKind);
        }
        if label != self.label {
            return Err(HandleError::WrongLabel);
        }
        Ok(index as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ErrorCode as E;

    fn table(label: u32, max: u32) -> HandleTable<u32> {
        HandleTable::new(label, max).unwrap()
    }

    #[test]
    fn pack_unpack_roundtrip_and_segments() {
        let h = pack(7, 3, 5);
        assert_eq!(unpack(h), (7, 3, 5));
        assert_eq!(h >> GEN_SHIFT, 7);
        assert_eq!((h >> LABEL_SHIFT) & LABEL_MASK, 3);
        assert_eq!(h & INDEX_MASK, 5);
    }

    #[test]
    fn first_handle_constant_is_nonzero() {
        assert_eq!(FIRST_HANDLE, (1u64 << 32) | (1u64 << 24) | 1);
        assert_ne!(FIRST_HANDLE, 0);
    }

    #[test]
    fn first_insert_yields_first_handle() {
        let mut t = table(1, 0);
        let h = t.insert(Kind::Endpoint, 42).unwrap();
        assert_eq!(h, FIRST_HANDLE);
        assert_eq!(*t.get(h, Kind::Endpoint).unwrap(), 42);
    }

    #[test]
    fn lookup_checks_kind() {
        let mut t = table(1, 0);
        let h = t.insert(Kind::Conn, 9).unwrap();
        assert_eq!(t.get(h, Kind::Endpoint), Err(HandleError::WrongKind));
        assert_eq!(ErrorCode::from(HandleError::WrongKind), E::StaleHandle);
        assert!(t.get(h, Kind::Conn).is_ok());
    }

    #[test]
    fn lookup_checks_label_across_runtimes() {
        let mut a = table(1, 0);
        let ha = a.insert(Kind::Endpoint, 1).unwrap();
        // B 也放一个同 index 的对象；把 A 的句柄传给 B 仍失败，不命中 B 同号对象。
        let mut b = table(2, 0);
        let _hb = b.insert(Kind::Endpoint, 2).unwrap();
        assert_eq!(b.get(ha, Kind::Endpoint), Err(HandleError::WrongLabel));
    }

    #[test]
    fn remove_invalidates_old_handle_and_bumps_generation() {
        let mut t = table(1, 0);
        let h = t.insert(Kind::Snapshot, 7).unwrap();
        let (gen1, _, idx) = unpack(h);
        assert_eq!(t.remove(h, Kind::Snapshot).unwrap(), 7);
        // 旧句柄失效。
        assert!(t.get(h, Kind::Snapshot).is_err());
        // 复用同一槽位：新句柄代际更高、索引相同；旧句柄（旧代际）仍失效。
        let h2 = t.insert(Kind::Snapshot, 8).unwrap();
        let (gen2, _, idx2) = unpack(h2);
        assert_eq!(idx2, idx);
        assert!(gen2 > gen1);
        assert!(t.get(h, Kind::Snapshot).is_err());
        assert_eq!(*t.get(h2, Kind::Snapshot).unwrap(), 8);
    }

    #[test]
    fn freed_slot_is_reused() {
        let mut t = table(1, 0);
        let h1 = t.insert(Kind::Monitor, 1).unwrap();
        let (_, _, idx1) = unpack(h1);
        t.remove(h1, Kind::Monitor).unwrap();
        // 再插入应复用同一槽位（索引相同），而非无限增长。
        let h2 = t.insert(Kind::Monitor, 2).unwrap();
        let (_, _, idx2) = unpack(h2);
        assert_eq!(idx1, idx2);
        assert_eq!(t.live(), 1);
    }

    #[test]
    fn max_handles_is_admission_limit() {
        let mut t = table(1, 2);
        let h1 = t.insert(Kind::Monitor, 1).unwrap();
        t.insert(Kind::Monitor, 2).unwrap();
        assert_eq!(t.insert(Kind::Monitor, 3), Err(E::ResourceExhausted));
        // 释放一个后可再插入。
        t.remove(h1, Kind::Monitor).unwrap();
        assert!(t.insert(Kind::Monitor, 4).is_ok());
    }

    #[test]
    fn default_max_handles_is_4096() {
        // max == 0 → 取契约默认 4096（§6.0）：插 4096 个成功、第 4097 个耗尽。
        let mut t = table(1, 0);
        for _ in 0..DEFAULT_MAX_HANDLES {
            t.insert(Kind::Monitor, 0).unwrap();
        }
        assert_eq!(t.live(), DEFAULT_MAX_HANDLES);
        assert_eq!(t.insert(Kind::Monitor, 0), Err(E::ResourceExhausted));
    }

    #[test]
    fn invalid_index_handles_are_rejected() {
        let t = table(1, 0);
        // 索引 0 永不分配（直接用位拼接：pack 只用于合法句柄、会 debug_assert 索引非 0）。
        let zero_idx = (1u64 << GEN_SHIFT) | (1u64 << LABEL_SHIFT);
        assert_eq!(
            t.get(zero_idx, Kind::Endpoint),
            Err(HandleError::InvalidIndex)
        );
        // 超出已分配范围的索引。
        let far = pack(1, 1, 999);
        assert_eq!(t.get(far, Kind::Endpoint), Err(HandleError::InvalidIndex));
    }

    #[test]
    fn get_mut_returns_mutable_ref() {
        let mut t = table(1, 0);
        let h = t.insert(Kind::Conn, 5).unwrap();
        *t.get_mut(h, Kind::Conn).unwrap() = 55;
        assert_eq!(*t.get(h, Kind::Conn).unwrap(), 55);
        // 种类不符下 get_mut 同样失败。
        assert_eq!(t.get_mut(h, Kind::Endpoint), Err(HandleError::WrongKind));
    }

    #[test]
    fn new_rejects_bad_args() {
        assert_eq!(
            HandleTable::<u32>::new(0, 0).err(),
            Some(E::InvalidArgument)
        );
        assert_eq!(
            HandleTable::<u32>::new(256, 0).err(),
            Some(E::InvalidArgument)
        );
        assert_eq!(
            HandleTable::<u32>::new(1, MAX_HANDLES + 1).err(),
            Some(E::InvalidArgument)
        );
    }

    #[test]
    fn count_filters_by_kind() {
        // 端点与连接同表时，按种取数互不串扰——live() 是总数，count(kind) 只数该种。
        let mut t = table(1, 0);
        t.insert(Kind::Endpoint, 1).unwrap();
        t.insert(Kind::Endpoint, 2).unwrap();
        let c = t.insert(Kind::Conn, 3).unwrap();
        assert_eq!(t.live(), 3);
        assert_eq!(t.count(Kind::Endpoint), 2);
        assert_eq!(t.count(Kind::Conn), 1);
        assert_eq!(t.count(Kind::Monitor), 0);
        // 销毁一个端点后，只该种的计数下降。
        let e = t.insert(Kind::Endpoint, 4).unwrap();
        t.remove(e, Kind::Endpoint).unwrap();
        assert_eq!(t.count(Kind::Endpoint), 2);
        assert_eq!(t.count(Kind::Conn), 1);
        let _ = c;
    }

    #[test]
    fn handles_of_filters_kind_and_is_slot_ascending() {
        // 端点与连接交错插入：handles_of(Endpoint) 只吐端点、且按槽位下标升序（= 插入序，因无空洞）。
        let mut t = table(1, 0);
        let e0 = t.insert(Kind::Endpoint, 10).unwrap();
        let _c = t.insert(Kind::Conn, 20).unwrap();
        let e1 = t.insert(Kind::Endpoint, 11).unwrap();
        let got: Vec<u64> = t.handles_of(Kind::Endpoint).collect();
        assert_eq!(got, vec![e0, e1], "只端点、按槽位升序");
        // 每个句柄都能 get 回原对象（代际编码正确）。
        assert_eq!(*t.get(got[0], Kind::Endpoint).unwrap(), 10);
        assert_eq!(*t.get(got[1], Kind::Endpoint).unwrap(), 11);
        // 连接种单列。
        assert_eq!(t.handles_of(Kind::Conn).count(), 1);
        assert_eq!(t.handles_of(Kind::Monitor).count(), 0);
    }

    #[test]
    fn handles_of_skips_holes_and_remove() {
        let mut t = table(1, 0);
        let e0 = t.insert(Kind::Endpoint, 10).unwrap();
        let e1 = t.insert(Kind::Endpoint, 11).unwrap();
        let e2 = t.insert(Kind::Endpoint, 12).unwrap();
        // 销毁中间槽：制造空槽。剩余仍按槽位升序、跳过空洞。
        t.remove(e1, Kind::Endpoint).unwrap();
        let got: Vec<u64> = t.handles_of(Kind::Endpoint).collect();
        assert_eq!(got, vec![e0, e2], "跳过被移除的空槽，余项仍升序");
        // 复用该空槽：新对象以新代际重新出现在中间下标处。
        let e1b = t.insert(Kind::Endpoint, 21).unwrap();
        let got2: Vec<u64> = t.handles_of(Kind::Endpoint).collect();
        assert_eq!(got2, vec![e0, e1b, e2], "复用槽以其中间下标参与排序");
        // nth(0 基) 语义与门面 endpoint_get 一致。
        assert_eq!(t.handles_of(Kind::Endpoint).nth(1), Some(e1b));
        assert_eq!(t.handles_of(Kind::Endpoint).nth(3), None, "越界 → None");
    }
}
