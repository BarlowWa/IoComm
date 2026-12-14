//! Windows 跨进程锁原语：命名 mutex（`CreateMutexW`）。
//!
//! 采用「**只持句柄、从不 wait**」的占位语义（见父模块文档）：
//! - `CreateMutexW(NULL, bInitialOwner=FALSE, name)` 创建一个命名 mutex 并取得句柄；
//! - 随后 `GetLastError()==ERROR_ALREADY_EXISTS` ⇒ 同名对象已存在（他进程持有）⇒ 关掉新句柄、返回 `Conflict`；
//! - 否则新建成功 ⇒ 持有句柄直到 drop，期间名字被占；`CloseHandle`（与线程无关）即释放。
//!
//! 命名空间：默认 `Global\...`（跨会话可见，**不需** `SeCreateGlobalPrivilege`）；`CreateMutexW` 失败时回退
//! `Local\...`（同会话可见，不保证跨会话唯一）。FFI 手写，零新依赖，照 `iocomm-core::clock` 的 `#[link(name="kernel32")]`
//! 先例。

// SAFETY: 仅为 Win32 命名 mutex 的最小 FFI 契约；本 crate `#![deny(unsafe_code)]`——本模块以
// `#![allow(unsafe_code)]` 显式放行 kernel32 调用（与 `iocomm-core::clock` 同口径）。
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use iocomm_core::error::ErrorCode;

use super::NameState;

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        lp_mutex_attributes: *mut std::ffi::c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> *mut std::ffi::c_void;
    fn OpenMutexW(
        dw_desired_access: u32,
        b_inherit_handle: i32,
        lp_name: *const u16,
    ) -> *mut std::ffi::c_void;
    fn CloseHandle(h_object: *mut std::ffi::c_void) -> i32;
    fn GetLastError() -> u32;
}

/// `ERROR_ALREADY_EXISTS`（winerror.h 183）。
const ERROR_ALREADY_EXISTS: u32 = 183;
/// `ERROR_FILE_NOT_FOUND`（winerror.h 2）——`OpenMutexW` 对不存在的命名对象返回之。
const ERROR_FILE_NOT_FOUND: u32 = 2;
/// `SYNCHRONIZE`（winnt.h 0x0010_0000）——打开 mutex 仅需此访问权即可确认其存在，不触发所有权。
const SYNCHRONIZE: u32 = 0x0010_0000;

/// 一个已占用的命名 mutex 句柄（RAII：drop 即 `CloseHandle` 释放名字）。
#[derive(Debug)]
pub(crate) struct OsLock {
    handle: *mut std::ffi::c_void,
}

// SAFETY: `HANDLE` 是进程范围的内核对象引用；核对象句柄可安全跨线程传递/关闭（`CloseHandle` 与线程无关）。
// `OsLock` 只被 RAII 持有，不在多线程并发解引用（无内部状态被共享改写），故 `Send` 成立。
unsafe impl Send for OsLock {}

impl OsLock {
    /// 占名 `name`：先试 `Global\`，失败回退 `Local\`。已被他手占用 → `Conflict`。
    pub(crate) fn try_acquire(name: &str) -> Result<Self, ErrorCode> {
        match create_mutex(&format!("Global\\{name}")) {
            Ok(Some(h)) => Ok(Self { handle: h }),
            // 同名对象已存在（他手持有）。
            Ok(None) => Err(ErrorCode::Conflict),
            // Global 创建失败（权限 / 策略异常）→ 回退 Local。
            // TODO(log-slice): 架构 §6.4 要求回退 Local 时写 `log_fn` WARN；本层无日志句柄，待日志子系统落地接线。
            Err(()) => match create_mutex(&format!("Local\\{name}")) {
                Ok(Some(h)) => Ok(Self { handle: h }),
                Ok(None) => Err(ErrorCode::Conflict),
                Err(()) => Err(ErrorCode::Internal),
            },
        }
    }
}

impl Drop for OsLock {
    fn drop(&mut self) {
        // SAFETY: handle 由 CreateMutexW 合法返回、未被提前关闭；本类型唯一关闭点。
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// 非破坏性探测一个命名 mutex 是否存在（他手持有）。
///
/// 用 `OpenMutexW`——**只打开、非创建、非 wait**：句柄非 NULL 即对象存在（关句柄后返回他手持有）；
/// NULL 时按 `GetLastError()` 区分「不存在」（`ERROR_FILE_NOT_FOUND` → 空闲）与「其余失败」（含访问被拒
/// → 保守判**存在**，绝不误报空闲）。`Global\`→`Local\` 同口径：某命名空间空闲才继续试下一个。
fn probe_mutex(full_name: &str) -> Result<NameState, ErrorCode> {
    let wide: Vec<u16> = OsStr::new(full_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: 传入 SYNCHRONIZE、不继承句柄、指向 NUL 结尾宽串的非空指针。
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, wide.as_ptr()) };
    if handle.is_null() {
        // SAFETY: GetLastError 只读、无参数。
        let last = unsafe { GetLastError() };
        if last == ERROR_FILE_NOT_FOUND {
            return Ok(NameState::Free);
        }
        // 其余（含 ERROR_ACCESS_DENIED）：对象很可能存在，只是无权打开——保守判他手持有。
        return Ok(NameState::HeldByOther);
    }
    // 对象存在：关掉句柄（不占、不 wait），报告他手持有。
    // SAFETY: handle 非空、由 OpenMutexW 合法返回。
    unsafe {
        CloseHandle(handle);
    }
    Ok(NameState::HeldByOther)
}

/// 非破坏性三态探测（镜像 [`OsLock::try_acquire`] 的 `Global\`→`Local\` 命名空间顺序）。
pub(crate) fn probe(name: &str) -> Result<NameState, ErrorCode> {
    // Global\ 存在即他手持有；不存在再试 Local\（与 acquire 的命名空间顺序一致）。
    match probe_mutex(&format!("Global\\{name}"))? {
        NameState::Free => probe_mutex(&format!("Local\\{name}")),
        other => Ok(other),
    }
}

/// 创建一个命名 mutex（`bInitialOwner=FALSE`）。
///
/// - `Ok(Some(h))`：新建成功，持句柄 `h`；
/// - `Ok(None)`：同名对象已存在（`ERROR_ALREADY_EXISTS`），已关掉新句柄；
/// - `Err(())`：`CreateMutexW` 返回 NULL（权限 / 策略异常等），调用方可回退另一个命名空间。
fn create_mutex(full_name: &str) -> Result<Option<*mut std::ffi::c_void>, ()> {
    // Win32 名字以 NUL 结尾的 UTF-16。
    let wide: Vec<u16> = OsStr::new(full_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: 传入 NULL 安全属性、bInitialOwner=FALSE、指向 NUL 结尾宽串的非空指针。
    let handle = unsafe { CreateMutexW(std::ptr::null_mut(), 0, wide.as_ptr()) };
    if handle.is_null() {
        return Err(());
    }
    // SAFETY: GetLastError 只读、无参数。
    let last = unsafe { GetLastError() };
    if last == ERROR_ALREADY_EXISTS {
        // 同名已存在：关掉刚拿到的句柄（不占用），按他手持有处理。
        // SAFETY: handle 非空、由 CreateMutexW 合法返回。
        unsafe {
            CloseHandle(handle);
        }
        Ok(None)
    } else {
        Ok(Some(handle))
    }
}
