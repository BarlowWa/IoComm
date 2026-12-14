//! 跨进程端点名唯一性锁（FR-1.4 / AC-89 / 架构 §6.4）。
//!
//! 端点名（`endpoint_config.name`）是**远端可寻址身份**（`connect_node` 按名字精确匹配），必须是
//! **跨进程唯一**的资源。本模块提供该唯一性检查的原语：进程内先查本地表 → 再抢 OS 级命名对象。
//!
//! ## 语义（架构 §6.4 表，唯一口径）
//!
//! - **本进程（本 [`NameLock`] 实例）已持有同名** → [`ErrorCode::AlreadyExists`]（不注册）；
//! - **他进程已持有同名** → [`ErrorCode::Conflict`]（不注册、不自动改名）；
//! - 首次 → 成功，返回 RAII 凭据 [`NameLockGuard`]（drop 即释放）。
//!
//! 生产用 [`NameLock::global()`]（进程级单例）：其本地表覆盖**本进程全部 Runtime**，故「另一 Runtime
//! 已持同名」同样命中 `AlreadyExists`；OS 层（抽象 socket / 命名 mutex）负责跨进程的 `Conflict`。
//! 这与在proc `listen_addr` 的进程内 `name_table`（FR-3.6）是**两套独立命名空间**，互不干扰。
//!
//! ## 平台实现（三段式 cfg，照搬 `iocomm-core::clock` 先例）
//!
//! - **Linux**：抽象命名空间 socket（`std` 的 `SocketAddrExt::from_abstract_name` + `UnixDatagram::bind_addr`，
//!   `since 1.70.0` = MSRV）。bind 成功 = 抢到；`AddrInUse` = 他手持有；**零 safe/unsafe 风险、零新依赖**、
//!   内核在进程退出时自动回收（零残留）。
//! - **Windows**：命名 mutex（`Global\...`，`CreateMutexW` + `GetLastError()==ERROR_ALREADY_EXISTS`；
//!   创建失败回退 `Local\...`）。**只持句柄、`bInitialOwner=FALSE`、从不 wait**——命名 mutex 对象的存在性
//!   由「打开的句柄」维持，所有权只由 wait 产生；`CloseHandle` 与线程无关，故凭据可在任意线程 drop 而正确释放。
//!   手写 FFI（照 `clock.rs` 的 `#[link(name="kernel32")] extern "system"` 先例），零新依赖。
//! - **macOS 等（产品外，但 CI 必编）**：无跨进程命名对象 → 退化为**进程内唯一**（编译占位）。跨进程
//!   `CONFLICT` 在该平台**不成立**（见 `docs/platform-support.md`，macOS 不在产品范围）。
//!
//! **绝不用 `cfg(unix)` 区分**：macOS 也是 unix 但无抽象命名空间，故一律用 `cfg(target_os="linux")`。
//!
//! ## 锁名：稳定哈希
//!
//! OS 锁名 = `namespace_prefix + '/' + hex(FNV-1a-64(端点名))`。**不能用 `std` 的
//! `DefaultHasher`/`RandomState`**（`RandomState` 每进程随机播种、`DefaultHasher` 算法可随版本变化，均不保证
//! 跨进程/跨构建稳定）；FNV-1a 算法写死、零依赖、恒定。64 位碰撞在端点名数量级下概率可忽略（文档已接受
//! 「稳定哈希」隐含的碰撞）。OS 名字长度（Linux 抽象名 ≤108 B、Windows mutex 名上限 32767）远高于本方案。
//!
//! ## 命名空间前缀（测试隔离 vs 跨进程一致）
//!
//! - [`NameLock::global`]：固定前缀 `"iocomm"`——**所有进程必须用同一前缀**才能跨进程撞名，故生产固定。
//! - [`NameLock::new`]：每次分配**唯一**前缀（pid + 进程内计数）——供单个进程内的单元测试各自隔离，避免并行
//!   测试/同机多次运行在真实 OS 命名空间上互撞。
//! - [`NameLock::with_namespace`]：**原样使用**给定前缀——两个实例/两个进程传同一前缀即映射到同一 OS 锁名，
//!   用于「单进程内独立本地表两实例 → OS 层 Conflict」的可测 seam，以及**真子进程**跨进程测试。
//!
//! ## 三态探测（FR-1.5）
//!
//! [`NameLock::probe`] 返回 [`NameState`]（`Free` / `HeldBySelf` / `HeldByOther`），**非破坏性**（不占名、不改本地表）：
//! 先查本地表（命中 → `HeldBySelf`，覆盖本进程另一实例/运行时），再探 OS 命名对象（他进程 → `HeldByOther`）。
//! 仅用于注册前探测与诊断——`create` 的返回值才是权威（probe→create 间有 TOCTOU）。各平台 `probe`
//! 对「无法确证不存在」的情形按**安全侧保守判存在**（绝不错报 `Free`），平台实现见各 `linux.rs` / `windows.rs` / `stub.rs`。

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use iocomm_core::error::ErrorCode;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;

#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
#[path = "stub.rs"]
mod platform;

/// 64 位 FNV-1a（算法写死、跨进程/跨版本恒定）。用于把端点名映射为稳定的 OS 锁名片段。
pub fn stable_hash(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = OFFSET_BASIS;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(PRIME);
    }
    h
}

/// 一个进程内每次调用生成唯一前缀（pid + 原子计数），供 [`NameLock::new`] 的测试隔离。
fn unique_prefix() -> String {
    // Relaxed 足够：本计数只求「每次返回不同值」（原子 RMW 不返回相同旧值），不构成任何跨变量/跨线程
    // 的可见性依赖，故无需 SeqCst/Acquire 序。
    static N: AtomicU64 = AtomicU64::new(0);
    format!(
        "iocomm-t-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// 端点名唯一性三态（FR-1.5）。仅用于注册前探测与诊断；`create` 的返回值才是权威（架构 §6.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameState {
    /// 空闲：本进程与他进程都未持有。
    Free,
    /// 本进程（含本进程任一 [`NameLock`] 实例 / 运行时）已持有。
    HeldBySelf,
    /// 他进程已持有。
    HeldByOther,
}

struct Inner {
    /// OS 锁名前缀（见模块文档「命名空间前缀」）。
    prefix: String,
    /// 本实例已持有的端点名（本进程 / 本实例的本地表；acquire 先查此表）。
    held: Mutex<HashSet<String>>,
}

impl Inner {
    fn lock_held(&self) -> MutexGuard<'_, HashSet<String>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 端点名唯一性锁（可克隆式句柄，内部 `Arc`；仿 `inproc::name_table::InprocNameTable`）。
#[derive(Clone)]
pub struct NameLock {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for NameLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NameLock")
            .field("prefix", &self.inner.prefix)
            .field("held", &self.inner.lock_held().len())
            .finish_non_exhaustive()
    }
}

impl Default for NameLock {
    fn default() -> Self {
        Self::new()
    }
}

impl NameLock {
    /// 每次分配**唯一**前缀的独立实例（测试隔离用；不与他实例/进程共享 OS 命名空间）。
    pub fn new() -> Self {
        Self::with_namespace(&unique_prefix())
    }

    /// 用**给定**前缀构造（原样使用；两个实例/两个进程传同一前缀即共享同一 OS 锁名）。
    pub fn with_namespace(prefix: &str) -> Self {
        Self {
            inner: Arc::new(Inner {
                prefix: prefix.to_string(),
                held: Mutex::new(HashSet::new()),
            }),
        }
    }

    /// 进程级单例（生产用；固定前缀 `"iocomm"`，使所有进程映射到同一 OS 锁名）。
    pub fn global() -> &'static NameLock {
        static GLOBAL: OnceLock<NameLock> = OnceLock::new();
        GLOBAL.get_or_init(|| Self::with_namespace("iocomm"))
    }

    /// 尝试取得端点名 `name` 的唯一性锁。
    ///
    /// # Errors
    /// - [`ErrorCode::AlreadyExists`]：本实例（本进程）已持有同名；
    /// - [`ErrorCode::Conflict`]：同名被他进程持有（Linux `AddrInUse` / Windows `ERROR_ALREADY_EXISTS`）；
    /// - [`ErrorCode::InvalidArgument`]：`name` 为空（格式校验由门面负责，此处仅防御）；
    /// - [`ErrorCode::Internal`]：OS 调用意外失败。
    ///
    /// 成功返回的 [`NameLockGuard`] 在 drop 时释放 OS 锁并清除本地表项。
    pub fn acquire(&self, name: &str) -> Result<NameLockGuard, ErrorCode> {
        if name.is_empty() {
            return Err(ErrorCode::InvalidArgument);
        }
        // 持本地锁贯穿 OS 获取：使「本实例并发同名 acquire」不会因 OS 层串行而错误报成 Conflict。
        // （不同名的 acquire 仅在此处短暂串行，OS 获名是 syscall 级快操作。）
        let mut held = self.inner.lock_held();
        if held.contains(name) {
            return Err(ErrorCode::AlreadyExists);
        }
        let os_name = format!(
            "{}/{:016x}",
            self.inner.prefix,
            stable_hash(name.as_bytes())
        );
        let os = platform::OsLock::try_acquire(&os_name)?;
        // 只 to_string 一次，本地表与凭据各存一份 clone（消除原先两次 `name.to_string()` 表达式）。
        let owned = name.to_string();
        held.insert(owned.clone());
        drop(held);
        Ok(NameLockGuard {
            inner: Arc::clone(&self.inner),
            name: owned,
            os: Some(os),
        })
    }

    /// **非破坏性**三态探测（FR-1.5）：不占名、不改本地表；判定口径与 [`acquire`](Self::acquire) 一致。
    ///
    /// 先查本实例本地表（命中 → [`NameState::HeldBySelf`]，覆盖本进程的另一 [`NameLock`] 实例 / 运行时），
    /// 再非破坏性探 OS 命名对象（他进程 → [`NameState::HeldByOther`]，皆无 → [`NameState::Free`]）。
    ///
    /// # Errors
    /// - [`ErrorCode::InvalidArgument`]：`name` 为空（格式校验由门面负责，此处仅防御）；
    /// - [`ErrorCode::Internal`]：OS 探测本身失败（无法确证「不存在」时，平台实现按安全侧保守判存在，详见各平台 `probe`）。
    pub fn probe(&self, name: &str) -> Result<NameState, ErrorCode> {
        if name.is_empty() {
            return Err(ErrorCode::InvalidArgument);
        }
        // 持本地锁贯穿 OS 探测（与 acquire 同理）：避免本进程并发 acquire 在「已查本地 / 未探 OS」窗口插入，
        // 使我们误把他进程对象判成本进程。持锁期间本进程无人能 acquire ⇒ OS 被占必属他进程。
        let held = self.inner.lock_held();
        if held.contains(name) {
            return Ok(NameState::HeldBySelf);
        }
        let os_name = format!(
            "{}/{:016x}",
            self.inner.prefix,
            stable_hash(name.as_bytes())
        );
        platform::probe(&os_name)
    }
}

/// 一次成功 acquire 的 RAII 凭据：drop 释放 OS 锁 + 清除本地表项。
///
/// **必须 `Send`**：该凭据随端点对象存于门面 `Runtime`（经 capi 的 `unsafe impl Send for LoopPlane` 跨线程）。
pub struct NameLockGuard {
    inner: Arc<Inner>,
    name: String,
    /// `Option` 仅为 drop 时**先释放 OS、再清本地表**（避免本地表已清而 OS 仍持的瞬时窗口被误判 Conflict）。
    os: Option<platform::OsLock>,
}

impl std::fmt::Debug for NameLockGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NameLockGuard")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Drop for NameLockGuard {
    fn drop(&mut self) {
        // 先释放 OS 命名对象，再清本地表：若顺序相反，并发 acquire 会「本地无、OS 有」→ 误报 Conflict。
        if let Some(os) = self.os.take() {
            drop(os);
        }
        self.inner.lock_held().remove(&self.name);
    }
}

#[cfg(test)]
mod tests {
    //! 测试设计（test-author）：
    //! - CONTRACT（架构 §6.4 / AC-89）：本实例重复 acquire → AlreadyExists；独立本地表两实例同前缀 → OS 层
    //!   Conflict；drop 后可重 acquiring；空名 → InvalidArgument。
    //! - 期望值来源：hash 用 FNV-1a 官方已知向量；错误码可追溯 c-abi §3 + 架构 §6.4 表。
    //! - 平台门控：OS 真冲突仅在 Linux/Windows（stub 无跨进程语义），该用例 `cfg(any(linux,windows))` 排除
    //!   macOS；hash/同实例/空名逻辑全平台可跑。
    use super::*;
    use ErrorCode as E;

    /// 测试前缀唯一化（避免并行测试/同机多次运行在真实 OS 命名空间上互撞）。
    fn uniq(tag: &str) -> String {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        format!("iocomm-test-{}-{}-{}", tag, std::process::id(), n)
    }

    #[test]
    fn fnv1a_known_vectors() {
        // FNV-1a 64 官方已知向量。
        assert_eq!(stable_hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(stable_hash(b"a"), 0xaf63_dc4c_8601_ec8c);
        // 非空且随输入变化（区分度）。
        assert_ne!(stable_hash(b"a"), stable_hash(b"b"));
    }

    #[test]
    fn same_instance_duplicate_then_reusable() {
        let l = NameLock::with_namespace(&uniq("dup"));
        let g = l.acquire("svc").unwrap();
        // 同实例重复 → AlreadyExists（本进程持有）。
        assert_eq!(l.acquire("svc").err(), Some(E::AlreadyExists));
        // drop 后可重 acquiring。
        drop(g);
        assert!(l.acquire("svc").is_ok());
    }

    #[test]
    fn empty_name_is_invalid_argument() {
        let l = NameLock::new();
        assert_eq!(l.acquire("").err(), Some(E::InvalidArgument));
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn two_instances_shared_namespace_os_conflict() {
        // 关键 seam：两个独立本地表的实例共用同一前缀 → 映射到同一 OS 锁名 → 第二个被 OS 判他手持有。
        let prefix = uniq("conflict");
        let a = NameLock::with_namespace(&prefix);
        let b = NameLock::with_namespace(&prefix);
        let ga = a.acquire("svc").unwrap();
        // b 的本地表为空 → 真正走 OS → 他手持有 → Conflict（不是 AlreadyExists）。
        assert_eq!(b.acquire("svc").err(), Some(E::Conflict));
        // a 释放后 b 可获取（恢复）。
        drop(ga);
        assert!(b.acquire("svc").is_ok());
    }

    #[test]
    fn distinct_namespaces_do_not_collide() {
        // 不同前缀的实例互不干扰（测试隔离的保证）。
        let a = NameLock::with_namespace(&uniq("ns-a"));
        let b = NameLock::with_namespace(&uniq("ns-b"));
        let _ga = a.acquire("svc").unwrap();
        assert!(b.acquire("svc").is_ok(), "不同命名空间的同名应各自成功");
    }

    #[test]
    fn probe_empty_is_invalid_argument() {
        // 全平台：空名防御。非破坏性——不影响后续状态。
        let l = NameLock::new();
        assert_eq!(l.probe("").err(), Some(E::InvalidArgument));
    }

    #[test]
    fn probe_fresh_namespace_is_free() {
        // 全新唯一前缀：本进程无持、OS 无他持 → Free（全平台可跑；stub 恒 Free）。
        let l = NameLock::with_namespace(&uniq("probe-free"));
        assert_eq!(l.probe("svc"), Ok(NameState::Free));
    }

    #[test]
    fn probe_self_after_acquire_then_free_after_drop() {
        // 同实例持名 → HeldBySelf；drop → 回 Free。全平台（本地表逻辑）。
        let l = NameLock::with_namespace(&uniq("probe-self"));
        let g = l.acquire("svc").unwrap();
        assert_eq!(l.probe("svc"), Ok(NameState::HeldBySelf));
        // probe 非破坏性：再探仍是 Self（未误释放）。
        assert_eq!(l.probe("svc"), Ok(NameState::HeldBySelf));
        drop(g);
        assert_eq!(l.probe("svc"), Ok(NameState::Free));
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn probe_other_instance_shared_namespace_is_held_by_other() {
        // 关键 seam：a 持名，b（独立本地表、同前缀）的 probe 必须走 OS → HeldByOther（不是 Self）。
        let prefix = uniq("probe-other");
        let a = NameLock::with_namespace(&prefix);
        let b = NameLock::with_namespace(&prefix);
        let ga = a.acquire("svc").unwrap();
        assert_eq!(
            b.probe("svc"),
            Ok(NameState::HeldByOther),
            "他手（另一本地表实例）持名 → OS 探测判 HeldByOther"
        );
        // a 释放后 b 再探 → Free（恢复、非破坏性）。
        drop(ga);
        assert_eq!(b.probe("svc"), Ok(NameState::Free));
    }
}
