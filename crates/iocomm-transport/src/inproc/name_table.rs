//! 进程内名字表（inproc `listen_addr` 的唯一性，FR-3.6 / AC-81）。
//!
//! inproc 的 `listen_addr` 是**进程内唯一**的任意 UTF-8 名字（≤255 B，必填），与端点名是**两套独立
//! 命名空间**。本表只负责这个 `listen_addr` 名字：注册时占用、查询、注销时释放。
//!
//! - **同进程重名 → `ALREADY_EXISTS`**（FR-3.6）；本表不做跨进程隔离——跨进程天然隔离（两个进程用同一
//!   名字互不相通），由「本表是进程内单例」这一事实保证。
//! - **端点名（`endpoint_config.name`）不在此表**：它参与跨进程名字锁（架构 §6.4，AC-89），由
//!   [`crate::name_lock`] 实现（[`NameLock`](crate::name_lock::NameLock)）。两者混用会让「端点名跨进程唯一」
//!   与「listen_addr 进程内唯一」两套语义纠缠。
//! - **仅 inproc 端点参与**：`"inproc"` 传输 + 非空 `listen_addr` 才注册。tcp / unix / pipe 的监听地址
//!   由操作系统绑定判重，不经本表。
//!
//! 名字上限 [`MAX_INPROC_NAME_BYTES`] 与端点名上限同值（c-abi §5.1b / §5.1a），按**字节**计。

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};

use iocomm_core::error::ErrorCode;

/// inproc `listen_addr` 长度上限（字节，§5.1b）。与端点名上限（§5.1a）同值。
pub const MAX_INPROC_NAME_BYTES: usize = 255;

/// 一次注册的凭据。**Drop 即注销**——把「名字锁」绑到 RAII 上，避免调用方忘记释放导致名字永久占用。
///
/// 同进程重名被 `register` 拒绝，故任一时刻一个名字至多对应一个凭据；drop 按名字移除是精确的。
pub struct InprocRegistration {
    table: Arc<InprocNameTableInner>,
    name: String,
}

impl std::fmt::Debug for InprocRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InprocRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Drop for InprocRegistration {
    fn drop(&mut self) {
        self.table.lock().remove(&self.name);
    }
}

struct InprocNameTableInner {
    held: Mutex<HashSet<String>>,
}

impl InprocNameTableInner {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 进程内名字表的句柄（`Arc` 包装，可跨线程克隆；生产上每进程一个 [`global`] 单例）。
#[derive(Clone)]
pub struct InprocNameTable {
    inner: Arc<InprocNameTableInner>,
}

impl std::fmt::Debug for InprocNameTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InprocNameTable")
            .field("held", &self.inner.lock().len())
            .finish_non_exhaustive()
    }
}

impl InprocNameTable {
    /// 新建空表（测试可各建各的，互不干扰）。
    pub fn new() -> Self {
        Self {
            inner: Arc::new(InprocNameTableInner {
                held: Mutex::new(HashSet::new()),
            }),
        }
    }

    /// 注册一个进程内名字。成功后返回凭据，drop 即注销。
    ///
    /// # Errors
    /// - [`ErrorCode::InvalidArgument`]：空名、超过 255 字节、含 NUL；
    /// - [`ErrorCode::AlreadyExists`]：本进程已持有同名。
    pub fn register(&self, name: &str) -> Result<InprocRegistration, ErrorCode> {
        validate_inproc_name(name)?;
        {
            let mut held = self.inner.lock();
            if !held.insert(name.to_string()) {
                return Err(ErrorCode::AlreadyExists);
            }
        }
        Ok(InprocRegistration {
            table: Arc::clone(&self.inner),
            name: name.to_string(),
        })
    }

    /// 查询某名字是否被本进程持有。
    pub fn is_held(&self, name: &str) -> bool {
        self.inner.lock().contains(name)
    }

    /// 当前已注册名字数（诊断 / 测试用）。
    pub fn len(&self) -> usize {
        self.inner.lock().len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for InprocNameTable {
    fn default() -> Self {
        Self::new()
    }
}

/// 校验 inproc `listen_addr`：1–255 **字节**、无 NUL（§5.1b）。
///
/// `listen_addr` 是**进程内唯一名字**，规则比端点名宽松——不以 `/` 为层级分隔（那是端点名的约束），
/// 故不校验 `/` 段。
///
/// # Errors
/// `InvalidArgument`：空名、超过 255 字节、含 NUL。
pub fn validate_inproc_name(name: &str) -> Result<(), ErrorCode> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_INPROC_NAME_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }
    if bytes.contains(&0) {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

/// 进程级全局名字表（`endpoint_create` 的 inproc 注册使用）。
static GLOBAL: OnceLock<InprocNameTable> = OnceLock::new();

/// 取得进程级全局名字表（首次调用惰性初始化）。
pub fn global() -> InprocNameTable {
    GLOBAL.get_or_init(InprocNameTable::new).clone()
}

#[cfg(test)]
mod tests {
    //! 测试设计（test-author）：
    //! - CONTRACT（FR-3.6 / AC-81）：首次注册成功、同进程重名 `ALREADY_EXISTS`、注销后可重注册；
    //!   丢凭据（RAII）自动注销；不同表实例互不可见（隔离）。
    //! - BVA：名字 0/1/255/256 字节、含 NUL。
    use super::*;
    use ErrorCode as E;

    #[test]
    fn name_length_and_nul() {
        assert_eq!(validate_inproc_name(""), Err(E::InvalidArgument));
        assert_eq!(validate_inproc_name("a"), Ok(()));
        assert_eq!(validate_inproc_name(&"a".repeat(255)), Ok(()));
        assert_eq!(
            validate_inproc_name(&"a".repeat(256)),
            Err(E::InvalidArgument)
        );
        assert_eq!(validate_inproc_name("a\0b"), Err(E::InvalidArgument));
        // 多字节按字节计：85 个 `€`(3B) = 255 合法。
        assert_eq!(validate_inproc_name(&"€".repeat(85)), Ok(()));
        assert_eq!(
            validate_inproc_name(&"€".repeat(86)),
            Err(E::InvalidArgument)
        );
        // inproc 名字不以 / 为层级分隔：`/` 开头的名字合法。
        assert_eq!(validate_inproc_name("/x"), Ok(()));
    }

    #[test]
    fn register_duplicate_is_already_exists() {
        let t = InprocNameTable::new();
        let _reg = t.register("svc").unwrap();
        assert!(t.is_held("svc"));
        assert_eq!(t.register("svc").err(), Some(E::AlreadyExists));
        // 被拒的注册不改变持有状态。
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn drop_unregisters_and_allows_reregister() {
        let t = InprocNameTable::new();
        {
            let _reg = t.register("svc").unwrap();
            assert!(t.is_held("svc"));
        }
        assert!(!t.is_held("svc"), "凭据 drop 应自动注销");
        // 可重新注册。
        let _reg2 = t.register("svc").unwrap();
        assert!(t.is_held("svc"));
    }

    #[test]
    fn invalid_name_not_registered() {
        let t = InprocNameTable::new();
        assert_eq!(t.register("").err(), Some(E::InvalidArgument));
        assert_eq!(t.register("a\0").err(), Some(E::InvalidArgument));
        assert!(t.is_empty());
    }

    #[test]
    fn tables_are_isolated() {
        // 两个独立表互不可见（测试隔离；生产的「进程内唯一」由 global() 单例保证）。
        let a = InprocNameTable::new();
        let b = InprocNameTable::new();
        let _ra = a.register("same").unwrap();
        assert!(a.is_held("same"));
        assert!(!b.is_held("same"));
        assert!(b.register("same").is_ok());
    }

    #[test]
    fn global_is_singleton() {
        let g1 = global();
        let g2 = global();
        let _r = g1.register("__global_test_name__").unwrap();
        assert!(g2.is_held("__global_test_name__"), "两处 global() 应同一表");
    }
}
