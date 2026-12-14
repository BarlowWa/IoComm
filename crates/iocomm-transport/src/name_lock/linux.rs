//! Linux 跨进程锁原语：抽象命名空间 socket（`std`，零 unsafe）。
//!
//! 抽象 socket 的名字不以文件系统路径承载（首字节 `\0`），`bind` 成功即抢到；同名被（他进程）占用时
//! `bind` 失败 `EADDRINUSE`；最后一个绑定的 fd 关闭或进程退出即释放（内核回收，**零残留**）。
//! 用 `std` 的 `SocketAddrExt::from_abstract_name` + `UnixDatagram::bind_addr`（`since 1.70.0` = MSRV），
//! 全程安全代码、零新依赖。**不设 `SO_REUSEADDR`**（那会破坏排他）。

use std::io::ErrorKind;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

use iocomm_core::error::ErrorCode;

use super::NameState;

/// 一个已绑定抽象名字的 socket（RAII：drop 关闭 fd 即释放名字）。
#[derive(Debug)]
pub(crate) struct OsLock {
    /// 仅为持有 fd、占住名字；`Drop` 时关闭。
    _socket: UnixDatagram,
}

impl OsLock {
    /// 占名 `name`（抽象命名空间）。已被他手占用 → `Conflict`。
    pub(crate) fn try_acquire(name: &str) -> Result<Self, ErrorCode> {
        let addr =
            SocketAddr::from_abstract_name(name.as_bytes()).map_err(|_| ErrorCode::Internal)?;
        match UnixDatagram::bind_addr(&addr) {
            Ok(socket) => Ok(Self { _socket: socket }),
            // 名字已存在（他进程绑定）→ CONFLICT。
            Err(e) if e.kind() == ErrorKind::AddrInUse => Err(ErrorCode::Conflict),
            // 其他 OS 错误（权限 / 资源等）→ INTERNAL。
            Err(_) => Err(ErrorCode::Internal),
        }
    }
}

/// 非破坏性探测：试绑抽象名后**立即释放**，据结果判他手占用否。
///
/// 抽象名无「只查不占」的原子 syscall，故采用「bind 成功即空闲（随后 drop 释放）／`AddrInUse` 即他手持有」
/// 的瞬时占位语义——窗口在 `bind` 与 `drop` 之间（syscall 级、极短），契约承认 `probe→create` 的 TOCTOU
/// （FR-1.5，`create` 返回值权威）。
pub(crate) fn probe(name: &str) -> Result<NameState, ErrorCode> {
    let addr = SocketAddr::from_abstract_name(name.as_bytes()).map_err(|_| ErrorCode::Internal)?;
    match UnixDatagram::bind_addr(&addr) {
        // 绑上即无人持有；立即释放（drop），不残留。
        Ok(socket) => {
            drop(socket);
            Ok(NameState::Free)
        }
        // 他进程已绑定 → 他手持有。
        Err(e) if e.kind() == ErrorKind::AddrInUse => Ok(NameState::HeldByOther),
        // 其他 bind 错误 → 内部故障（Linux 无「无法推断存在性」的模糊态）。
        Err(_) => Err(ErrorCode::Internal),
    }
}
