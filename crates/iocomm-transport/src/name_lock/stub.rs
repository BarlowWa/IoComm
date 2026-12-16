//! 其他平台（macOS 等，产品外但 CI 必编）的跨进程锁占位。
//!
//! 这些平台**无**跨进程命名对象（抽象 socket 仅 Linux/Android；命名 mutex 仅 Windows）。
//! 故退化为**进程内唯一**（本地表在父模块已保证同实例不重复）——`OsLock` 不额外占任何 OS 资源，
//! 跨进程 `CONFLICT` **在本平台不成立**。见 `docs/platform-support.md`（macOS 不在产品范围）。

use iocomm_core::error::ErrorCode;

use super::NameState;

/// 占位锁：无 OS 级占名；跨进程唯一性不在本平台成立。
///
/// 显式实现 `Drop`（空操作）：父模块 `NameLockGuard::drop` 无条件 `drop(os)`，而 clippy
/// `drop_non_drop`（`-D warnings`）会拒绝「对无 `Drop` 实现的值调用 `drop`」——macOS CI
/// 就因单元结构体没有 `Drop` 而挂。补空 `Drop` 让三平台的 `OsLock` 都有 `Drop`，父模块
/// 无需平台 `cfg` 或 `allow`。
#[derive(Debug)]
pub(crate) struct OsLock;

impl Drop for OsLock {
    fn drop(&mut self) {}
}

impl OsLock {
    /// 恒成功（唯一性仅由父模块本地表在单实例内保证）。`name` 不使用。
    pub(crate) fn try_acquire(_name: &str) -> Result<Self, ErrorCode> {
        Ok(Self)
    }
}

/// 本平台无跨进程命名对象：OS 层恒无他进程占用 → 恒 [`NameState::Free`]。
/// （本进程持名已由父模块本地表先行判定为 [`NameState::HeldBySelf`]。）
pub(crate) fn probe(_name: &str) -> Result<NameState, ErrorCode> {
    Ok(NameState::Free)
}
