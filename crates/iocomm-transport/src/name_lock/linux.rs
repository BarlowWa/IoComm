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
