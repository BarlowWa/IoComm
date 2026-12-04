//! 进程级 inproc 路由表（门面层）。
//!
//! inproc 的 `connect` 按 `listen_addr` 找到**目标监听端点所在的 Runtime**，进而向**其 loop** 投递入站连接。
//! 名字的唯一性由传输层 [`iocomm_transport::inproc::name_table`] 持有（`InprocListener` 内部凭据）；本表只承载
//! 「名字 → 目标 Runtime 控制句柄」的路由信息，紧随名字注册之后插入（此时同名必不存在，插入不会失败）。
//!
//! 为什么路由表在门面层而非 `iocomm-transport`：目标 `ControlHandle<RuntimeObjects>` 是门面 crate 的类型，
//! transport 不依赖门面。故由门面维护本表，transport 只提供无策略的名字凭据与连接配对原语。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use iocomm_core::error::ErrorCode;
use iocomm_core::event_loop::ControlHandle;
use iocomm_transport::inproc::Capacity;

use crate::runtime::RuntimeObjects;

/// 一条 inproc 监听端点的路由。
#[derive(Clone)]
pub(crate) struct Route {
    /// 目标 Runtime 的 loop 控制句柄（向它投递「安装入站连接」任务）。
    pub target: ControlHandle<RuntimeObjects>,
    /// 目标端点在该 Runtime 内的句柄（入站连接挂到它上面）。
    pub ep_handle: u64,
    /// 目标 Runtime 的 node_id（连接方据此填写出站连接的 `peer_node_id`）。
    pub peer_node_id: u64,
    /// 目标端点的入站接收队列容量 = **注册时**目标 Runtime 的 `tune.recv_*` 快照（§5.1b per-connection 无独立覆盖项）。
    /// **是快照、非实时值**：该端点 Owner 此后 `reconfigure` 改 `recv_queue_max` 不影响已注册的 route（新连接仍取旧值），
    /// 直至该端点销毁重注册。
    pub recv_cap: Capacity,
}

fn table() -> &'static Mutex<HashMap<String, Route>> {
    static GLOBAL: OnceLock<Mutex<HashMap<String, Route>>> = OnceLock::new();
    GLOBAL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 注册一条路由，返回的凭据 **drop 即注销**。
///
/// # Errors
/// `AlreadyExists`：该名字已在路由表中（防御性；正常流程里名字在 transport 名字表注册成功后路由表必为空）。
pub(crate) fn register(name: &str, route: Route) -> Result<RouteGuard, ErrorCode> {
    let mut t = table().lock().unwrap_or_else(|e| e.into_inner());
    if t.contains_key(name) {
        return Err(ErrorCode::AlreadyExists);
    }
    t.insert(name.to_string(), route);
    Ok(RouteGuard {
        name: name.to_string(),
    })
}

/// 按名字查路由（克隆一份；**不在持锁期间**调用目标 Runtime 的 loop）。
pub(crate) fn lookup(name: &str) -> Option<Route> {
    table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
        .cloned()
}

/// 一次路由注册的凭据，**Drop 即从路由表注销**。
pub(crate) struct RouteGuard {
    name: String,
}

impl std::fmt::Debug for RouteGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouteGuard")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        table()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.name);
    }
}

#[cfg(test)]
mod tests {
    //! 测试设计（test-author）：注册可查、guard drop 注销、重名 `AlreadyExists`（隔离用唯一名）。
    use super::*;
    use iocomm_core::clock::SystemClock;
    use iocomm_core::event_loop::EventLoop;

    fn ctl() -> ControlHandle<RuntimeObjects> {
        // 只需一个可 `Send` 的控制句柄；EventLoop 随即 drop，句柄仍可克隆（本测试不 spawn/wake）。
        EventLoop::<RuntimeObjects>::new(Box::new(SystemClock))
            .unwrap()
            .control()
    }

    fn route() -> Route {
        Route {
            target: ctl(),
            ep_handle: 1,
            peer_node_id: 7,
            recv_cap: Capacity {
                max_items: 8,
                max_bytes: 1024,
            },
        }
    }

    /// 进程级路由表为单例，并行测试须用唯一名避免串扰。
    fn uniq(tag: &str) -> String {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        format!("__route_unit_{tag}_{}", N.fetch_add(1, Ordering::Relaxed))
    }

    #[test]
    fn register_lookup_and_guard_drop() {
        let name = uniq("register");
        let g = register(&name, route()).unwrap();
        let r = lookup(&name).expect("应能查到");
        assert_eq!(r.ep_handle, 1);
        assert_eq!(r.peer_node_id, 7);
        drop(g);
        assert!(lookup(&name).is_none(), "guard drop 应注销路由");
    }

    #[test]
    fn duplicate_register_is_already_exists() {
        let name = uniq("dup");
        let _g = register(&name, route()).unwrap();
        assert_eq!(
            register(&name, route()).err(),
            Some(ErrorCode::AlreadyExists)
        );
    }
}
