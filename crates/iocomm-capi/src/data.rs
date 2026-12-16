//! 7 个数据面 C ABI 导出（`iocomm_connect` / `conn_send` / `endpoint_send` / `conn_recv` /
//! `endpoint_recv` / `conn_destroy` / `message_release`，导出 21→28）。
//!
//! ## 口径（M1 实现状态，PARTIAL 显式登记）
//! - **仅 inproc 接线**：`connect` 非 `"inproc"` → `NOT_SUPPORTED`；连接/端点收发走门面 inproc 通道。
//! - **发送无队列**：`conn_send`/`endpoint_send` 的 `timeout_ms` 忽略（接收队列满直接 `WOULD_BLOCK`）；
//!   `queue_timeout_ms` 同步忽略。`conn_send` 支持 `CLOSE_AFTER`（成功即销毁连接并清槽）；
//!   扇出 `endpoint_send` + `CLOSE_AFTER` → `INVALID_ARGUMENT`（c-abi.md §6.2 ICOMM_SEND_CLOSE_AFTER 注释）。
//! - **错误优先序**（与门面同序）：外层参数校验（`out_*` NULL / `opt` 解码 / payload NULL /
//!   `CLOSE_AFTER` 扇出 / transport 空与未知 / addr 空）先于取锁；闭包内 `Stopped → CLOSED` →
//!   句柄 `STALE_HANDLE` → `is_loop_thread → WOULD_DEADLOCK` → `TOO_LARGE` → 运行期。
//!   `recv`：静态前置（`STALE_HANDLE`/`INVALID_STATE`）→ `is_loop_thread` → 门面读（c-abi §6.3 endpoint_recv 注释末段）。
//! - **recv 取锁与等待**：`timeout_ms == 0` 阻塞 `with_loop` 单次（保证静态前置与端点拉取模式启用必然执行）；
//!   `timeout_ms > 0` 用 `SystemClock` 判截止、`try_with_loop` 轮询（1 ms sleep），**到期无条件**再做一次
//!   阻塞 `with_loop` 终读（锁空闲时立即取锁；有消息即返回，空才 `TIMEOUT`；前置错误码原样返回）。
//!   **PARTIAL**：另一线程 `run_once(T)` 持 loop-plane 锁时，`timeout_ms==0` 可等待 ≤T 才返回；
//!   `timeout_ms>0` 的到期终读可令总等待超 `timeout_ms`（≤ 当前轮次）。`SystemClock` 直读（不经门面可注入
//!   `Clock`），故等待超时不可由测试假时钟推进。loop-plane 用 FIFO 公平锁（`handle::FairMutex`）：
//!   紧循环 `run_once` 不会饿死同步调用方（无跨轮次无界等待）。
//! - **`conn_destroy`**：经 loop-plane 同步互斥（同 `endpoint_destroy` 先例）；另一线程 `run_once(T)` 期间
//!   可等待 ≤T（**PARTIAL**，非严格「不阻塞」）。无 loop 线程检查（本切片无回调通路，`WOULD_DEADLOCK`
//!   不可触发）。
//! - **接收槽（`iocomm_message.payload` 有效期）**：见 [`RECV_SLOTS`]；`iocomm_message_release` 为幂等
//!   空操作（N-91：不是配对协议，不调用也安全；按裸指针匹配会因空消息无法命中与 ABA 误释在册槽）。

// `#[no_mangle]`/C 命名约定要求的函数名不符合 Rust snake_case；统一豁免。
#![allow(
    non_snake_case,
    reason = "C ABI 导出名须匹配 iocomm.h（iocomm_connect / iocomm_conn_send / …），Rust 侧刻意保留"
)]

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use facade::runtime::{Runtime, RuntimeState};
use iocomm_core::clock::{Clock, SystemClock};
use iocomm_core::error::ErrorCode;
use iocomm_core::message::Message;

use crate::abi::{AbiError, MessageC, SendOptionsC, SliceC};
use crate::config;
use crate::error::catch;
use crate::handle;

/// `iocomm_slice` 的软上限防护：`data==NULL && len>0` → `INVALID_ARGUMENT`；非空长度在构造切片前
/// 由 `max_message_size` 预检拦住（防止超大 `len` 触发越界读）。
fn payload_ptr_ok(payload: &SliceC) -> bool {
    !(payload.data.is_null() && payload.len > 0)
}

/// 由 `(&[u8], max_message_size)` 构造切片引用：`len==0` 取 `&[]`（**绝不** `from_raw_parts(NULL, 0)`——
/// 那是 Rust UB）；否则要求已通过 `max_message_size` 预检的 `(data, len)`。
///
/// # Safety
/// `len > 0` 时 `data` 必须指向至少 `len` 字节可读内存；`len == 0` 时不 deref `data`。
unsafe fn make_slice<'a>(payload: &SliceC) -> &'a [u8] {
    if payload.len == 0 {
        &[]
    } else {
        // SAFETY: 调用方保证 data/len 有效且已过 max_message_size 预检。
        unsafe { std::slice::from_raw_parts(payload.data, payload.len as usize) }
    }
}

// ── 接收槽（`iocomm_message.payload` 的有效期）──

/// 每个 `(rt, obj)` 一条接收槽：保存最近一次 recv 返回的 payload 字节（下一次同对象 recv 覆盖即失效）。
///
/// 清理只走四条路径：`iocomm_conn_destroy` 成功、`iocomm_endpoint_destroy` 成功、
/// `iocomm_conn_send` 的 `CLOSE_AFTER` 成功路径、`iocomm_runtime_destroy`（清该 rt 全部槽）。
/// `iocomm_message_release` 不释放槽（幂等空操作，见模块文档）。
/// 槽表类型别名：键 `(rt, obj)`，值 = 最近一次 recv 的 payload 字节。
type RecvSlots = Mutex<HashMap<(u64, u64), Vec<u8>>>;

static RECV_SLOTS: OnceLock<RecvSlots> = OnceLock::new();

fn slots() -> &'static RecvSlots {
    RECV_SLOTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 清一条 `(rt, obj)` 接收槽（对象销毁 / CLOSE_AFTER 成功时调用）。
pub(crate) fn clear_slot(rt: u64, obj: u64) {
    let mut map = slots().lock().unwrap_or_else(|e| e.into_inner());
    map.remove(&(rt, obj));
}

/// 清该 Runtime 的全部接收槽（`iocomm_runtime_destroy` 时调用）。
pub(crate) fn clear_runtime_slots(rt: u64) {
    let mut map = slots().lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|&(r, _), _| r != rt);
}

/// 把 `msg` 的 payload 移入 `(rt, obj)` 槽并填成 `MessageC`（成功才由调用方写 `*out`）。
///
/// `len==0` 时 `payload.data = NULL`，否则指向槽内 `Vec` 的堆缓冲（有效期到下一次同对象 recv）。
fn store_message(rt: u64, obj: u64, msg: Message) -> MessageC {
    let len = msg.payload.len() as u64;
    let data = if len == 0 {
        std::ptr::null()
    } else {
        msg.payload.as_ptr()
    };
    {
        let mut map = slots().lock().unwrap_or_else(|e| e.into_inner());
        map.insert((rt, obj), msg.payload);
    }
    MessageC {
        size: std::mem::size_of::<MessageC>() as u32,
        reserved0: 0,
        payload: SliceC { data, len },
        from: msg.from,
        source_node: msg.source_node,
        sequence: msg.sequence,
        timestamp_ns: msg.timestamp_ns,
        correlation_id: msg.correlation_id,
        clock_synced: 0,
        reserved1: [0; 7],
    }
}

// ── 发送闭包内共用前置（与门面同序）──

/// 闭包内 send 前置：`Stopped → Closed` → 句柄检查 → `is_loop_thread → WouldDeadlock` →
/// `len > max_message_size → TooLarge`（**在构造切片之前**判，防超大 len 越界读）。
/// 传入句柄校验函数由调用方给出（`conn_check` / `endpoint_check`）。
fn send_precheck(
    r: &Runtime,
    h: u64,
    check: fn(&Runtime, u64) -> Result<(), ErrorCode>,
    len: u64,
) -> Result<(), ErrorCode> {
    if r.state() == RuntimeState::Stopped {
        return Err(ErrorCode::Closed);
    }
    check(r, h)?;
    if r.shared().is_loop_thread() {
        return Err(ErrorCode::WouldDeadlock);
    }
    if len > r.tune().max_message_size as u64 {
        return Err(ErrorCode::TooLarge);
    }
    Ok(())
}

// ── 导出 ──

/// `int32_t iocomm_connect(iocomm_runtime_t, iocomm_endpoint_t ep_owner, const char* transport,
/// uint64_t transport_len, const char* addr, uint64_t addr_len, uint64_t connect_timeout_ms,
/// iocomm_conn_t* out_conn, iocomm_error* err)`
/// —— 建 inproc 出站连接（c-abi §5.1c / §5.2）。**仅 inproc**；`ep_owner == 0` = 不属任何端点；
/// `connect_timeout_ms` inproc 无等待（忽略）。
///
/// 顺序：`out_conn==NULL` → `transport` 空/非法 → `transport != "inproc"` → `NOT_SUPPORTED`
/// （**先于 `addr` 空校验**，c-abi §5.1c 补充规则）→ `addr` 空/非法 → `with_loop(r.connect(..))`。
///
/// # Safety
/// `transport`/`addr` 为 NULL 或指向 `len` 字节可读内存；`out_conn`/`err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_connect(
    rt: u64,
    ep_owner: u64,
    transport: *const std::ffi::c_char,
    transport_len: u64,
    addr: *const std::ffi::c_char,
    addr_len: u64,
    connect_timeout_ms: u64,
    out_conn: *mut u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传各指针；调用方保证有效性。
    unsafe {
        catch(err, || {
            if out_conn.is_null() {
                return ErrorCode::InvalidArgument;
            }
            let transport = match config::decode_str(transport, transport_len) {
                Ok(s) => s,
                Err(e) => return e,
            };
            if transport.is_empty() {
                return ErrorCode::InvalidArgument;
            }
            // 未知/不支持传输名优先于 addr 空校验（c-abi §5.1c 补充规则）。
            if transport != "inproc" {
                return ErrorCode::NotSupported;
            }
            let addr = match config::decode_str(addr, addr_len) {
                Ok(s) => s,
                Err(e) => return e,
            };
            if addr.is_empty() {
                return ErrorCode::InvalidArgument;
            }
            match handle::with_loop(rt, |r| {
                r.connect(ep_owner, "inproc", &addr, connect_timeout_ms)
            }) {
                Ok(Ok(conn)) => {
                    // SAFETY: out_conn 非 NULL（上方已判）。
                    *out_conn = conn;
                    ErrorCode::Ok
                }
                Ok(Err(e)) => e,
                Err(e) => e,
            }
        })
    }
}

/// `int32_t iocomm_conn_send(iocomm_runtime_t, iocomm_conn_t conn, const iocomm_send_options* opt,
/// iocomm_slice payload, uint64_t timeout_ms, iocomm_error* err)`
/// —— 点对点同步发送（inproc：写入对端接收队列）。`CLOSE_AFTER` 成功后销毁连接并清槽。
/// `timeout_ms` / `queue_timeout_ms` 本切片忽略（无发送队列，队列满直接 `WOULD_BLOCK`，PARTIAL）。
///
/// # Safety
/// `opt` 为 NULL 或有效；`payload.data` 为 NULL 或指向 `len` 字节可读；`err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_conn_send(
    rt: u64,
    conn: u64,
    opt: *const SendOptionsC,
    payload: SliceC,
    timeout_ms: u64,
    err: *mut AbiError,
) -> i32 {
    let _ = timeout_ms; // 同步路径忽略（无发送队列可等待）。
                        // SAFETY: 透传各指针；调用方保证有效性。
    unsafe {
        catch(err, || {
            let flags = match config::decode_send_options(opt) {
                Ok(f) => f,
                Err(e) => return e,
            };
            if !payload_ptr_ok(&payload) {
                return ErrorCode::InvalidArgument;
            }
            match handle::with_loop(rt, |r| {
                send_precheck(r, conn, |r, h| r.conn_check(h), payload.len)?;
                // SAFETY: 已过 max_message_size 预检；len==0 取 &[] 不 deref data。
                let slice = make_slice(&payload);
                r.conn_send_with(conn, slice, flags.correlation_id)
            }) {
                Ok(Ok(())) => {
                    if flags.close_after {
                        // 关闭发生在成功发送之后；同径清 (rt, conn) 接收槽。
                        // 连接此时仍存活（刚发送成功）；with_loop 重新取锁执行销毁。
                        // 销毁结果有意忽略：消息已写入对端接收队列（发送已 OK，不可回退），
                        // 而连接销毁是幂等清理——若并发调用方已销毁则 err=StaleHandle（无额外动作），
                        // 若 rt 句柄在两次取锁之间失效则连接随 Runtime 销毁而消失（槽已随 clear_slot 清）。
                        let _ = handle::with_loop(rt, |r| r.conn_destroy(conn));
                        clear_slot(rt, conn);
                    }
                    ErrorCode::Ok
                }
                Ok(Err(e)) => e,
                Err(e) => e,
            }
        })
    }
}

/// `int32_t iocomm_endpoint_send(iocomm_runtime_t, iocomm_endpoint_t ep, const iocomm_send_options* opt,
/// iocomm_slice payload, uint64_t timeout_ms, uint32_t* out_delivered, iocomm_error* err)`
/// —— 端点扇出同步发送（inproc）。`out_delivered` = 成功写入成员队列的连接数；N=0 → `NO_RECEIVER`。
/// 扇出 + `CLOSE_AFTER` → `INVALID_ARGUMENT`（c-abi.md §6.2 ICOMM_SEND_CLOSE_AFTER 注释）。
///
/// # Safety
/// `opt` 为 NULL 或有效；`payload.data` 为 NULL 或指向 `len` 字节可读；`out_delivered`/`err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_endpoint_send(
    rt: u64,
    ep: u64,
    opt: *const SendOptionsC,
    payload: SliceC,
    timeout_ms: u64,
    out_delivered: *mut u32,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传各指针；调用方保证有效性。
    unsafe {
        catch(err, || {
            if out_delivered.is_null() {
                return ErrorCode::InvalidArgument;
            }
            let flags = match config::decode_send_options(opt) {
                Ok(f) => f,
                Err(e) => return e,
            };
            if flags.close_after {
                return ErrorCode::InvalidArgument;
            }
            if !payload_ptr_ok(&payload) {
                return ErrorCode::InvalidArgument;
            }
            match handle::with_loop(rt, |r| {
                send_precheck(r, ep, |r, h| r.endpoint_check(h), payload.len)?;
                // SAFETY: 已过 max_message_size 预检；len==0 取 &[] 不 deref data。
                let slice = make_slice(&payload);
                r.endpoint_send_with(ep, slice, flags.correlation_id, timeout_ms)
            }) {
                Ok(Ok(n)) => {
                    // SAFETY: out_delivered 非 NULL（上方已判）。
                    *out_delivered = n;
                    ErrorCode::Ok
                }
                Ok(Err(e)) => e,
                Err(e) => e,
            }
        })
    }
}

// ── recv 共用等待逻辑 ──

/// recv 的「一次尝试」结果（闭包内跑完静态前置 + 线程检测 + 门面读）。
enum RecvStep {
    Got(Message),
    Empty,
}

/// recv 等待封装：`timeout_ms == 0` 阻塞 `with_loop` 单次；`>0` `try_with_loop` 轮询 + 到期无条件阻塞终读。
///
/// `attempt` 在取到 loop-plane 锁后的闭包内执行（`conn_recv_check` → `is_loop_thread` → 门面读）。
/// 返回 `Ok(Some(Message))` 取到；`Ok(None)` 空（超时 → 调用方按 `TIMEOUT` 返回）；`Err(e)` 透传。
///
/// **不变量**：
/// - 任何返回 `Ok(None)`（→ 调用方 `TIMEOUT`）的路径都至少成功执行过一次 `attempt` 闭包
///   （`timeout_ms==0` 阻塞单次 / 轮询取到锁 / 到期阻塞终读）；
/// - `TIMEOUT` 只在一次**取得 loop-plane 锁后**、队列检查返回空之后产生：到期终读在 `with_loop` 内
///   无超时地取锁并执行 `attempt`，`Got` 即返回消息、`Err(e)` 原样透传——不存在「跳过检查直接报
///   `TIMEOUT`」的路径（**不假超时**）。并发入队（发送方 `ChannelSender::try_send` 只取通道自身
///   锁）与终读天然按到达顺序竞争：终读空只说明它执行那一刻队列为空，不排除此后（或并发 recv
///   期间）有消息到达——这是「等待截止」的正常语义，与旧行为不限。此前「仅整窗未取到锁才兜底
///   终读」的写法会在「曾取到锁（空）→ 之后整段锁忙 → 期间消息入队」时跳过终读而报 `TIMEOUT`
///   （假超时丢消息），已删除。
fn recv_wait(
    rt: u64,
    timeout_ms: u64,
    attempt: impl Fn(&mut Runtime) -> Result<RecvStep, ErrorCode>,
) -> Result<Option<Message>, ErrorCode> {
    let finish = |step: RecvStep| match step {
        RecvStep::Got(m) => Ok(Some(m)),
        RecvStep::Empty => Ok(None),
    };
    if timeout_ms == 0 {
        // 阻塞单次：保证静态前置（STALE_HANDLE/INVALID_STATE/WOULD_DEADLOCK）必然被检出，
        // 且 endpoint_recv 首次调用必然执行门面（启用拉取模式）。
        return match handle::with_loop(rt, |r| attempt(r)) {
            Ok(Ok(step)) => finish(step),
            Ok(Err(e)) => Err(e),
            Err(e) => Err(e),
        };
    }

    let clock = SystemClock;
    let deadline = clock
        .now_ns()
        .saturating_add(timeout_ms.saturating_mul(1_000_000));
    loop {
        match handle::try_with_loop(rt, |r| attempt(r)) {
            Ok(Some(Ok(step))) => match step {
                RecvStep::Got(m) => return Ok(Some(m)),
                RecvStep::Empty => {}
            },
            Ok(Some(Err(e))) => return Err(e),
            Ok(None) => {}           // 锁忙（闭包未执行）
            Err(e) => return Err(e), // rt 句柄失效（lookup 不经 loop-plane）
        }
        if clock.now_ns() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    // 到期：无条件一次阻塞终读（保证空 → TIMEOUT 不覆盖已入队消息；前置/拉取模式语义不被锁忙掩盖）。
    match handle::with_loop(rt, |r| attempt(r)) {
        Ok(Ok(step)) => finish(step),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(e),
    }
}

/// recv 导出的共用骨架：`out==NULL` → `INVALID_ARGUMENT`；`recv_wait` 等待；取到则写入接收槽与 `*out`。
///
/// `attempt` 在 loop-plane 锁内执行（静态前置 → `is_loop_thread` → 门面读，见各导出文档）。
///
/// # Safety
/// `out` 为 NULL 或指向有效可写 [`MessageC`]；`err` 为 NULL 或有效（由调用方 [`catch`] 处理）。
unsafe fn recv_export(
    rt: u64,
    obj: u64,
    out: *mut MessageC,
    timeout_ms: u64,
    attempt: impl Fn(&mut Runtime) -> Result<RecvStep, ErrorCode>,
) -> ErrorCode {
    if out.is_null() {
        return ErrorCode::InvalidArgument;
    }
    match recv_wait(rt, timeout_ms, attempt) {
        Ok(Some(m)) => {
            let mc = store_message(rt, obj, m);
            // SAFETY: out 非 NULL（上方已判）。
            unsafe { *out = mc };
            ErrorCode::Ok
        }
        Ok(None) => ErrorCode::Timeout,
        Err(e) => e,
    }
}

/// `int32_t iocomm_conn_recv(iocomm_runtime_t, iocomm_conn_t conn, iocomm_message* out,
/// uint64_t timeout_ms, iocomm_error* err)` —— 连接级拉取接收（c-abi §6.3）。
///
/// 顺序（锁内）：`conn_recv_check`（`STALE_HANDLE`/`INVALID_STATE`，先于线程检测）→ `is_loop_thread`
/// → `WouldDeadlock` → 门面 `conn_recv`。`Disconnected` 透传（inproc 排空窗口）。
///
/// # Safety
/// `out`/`err` 为 NULL 或有效（NULL 由内部判定）。
#[no_mangle]
pub unsafe extern "C" fn iocomm_conn_recv(
    rt: u64,
    conn: u64,
    out: *mut MessageC,
    timeout_ms: u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传各指针；调用方保证有效性。
    unsafe {
        catch(err, || {
            // SAFETY: out 为 NULL 或有效，由 recv_export 判定。
            recv_export(rt, conn, out, timeout_ms, |r| {
                r.conn_recv_check(conn)?;
                if r.shared().is_loop_thread() {
                    return Err(ErrorCode::WouldDeadlock);
                }
                match r.conn_recv(conn)? {
                    Some(m) => Ok(RecvStep::Got(m)),
                    None => Ok(RecvStep::Empty),
                }
            })
        })
    }
}

/// `int32_t iocomm_endpoint_recv(iocomm_runtime_t, iocomm_endpoint_t ep, iocomm_message* out,
/// uint64_t timeout_ms, iocomm_error* err)` —— 端点级拉取接收（c-abi §6.3）。
///
/// 顺序（锁内）：`endpoint_recv_check`（`STALE_HANDLE`/`INVALID_STATE`）→ `is_loop_thread`
/// → `WouldDeadlock` → 门面 `endpoint_recv`（首调启用拉取模式）。**任何返回 `TIMEOUT` 的路径都至少
/// 成功执行过一次门面 `endpoint_recv`**（见 [`recv_wait`] 不变量），故首调必然启用拉取模式。
///
/// # Safety
/// `out`/`err` 为 NULL 或有效（NULL 由内部判定）。
#[no_mangle]
pub unsafe extern "C" fn iocomm_endpoint_recv(
    rt: u64,
    ep: u64,
    out: *mut MessageC,
    timeout_ms: u64,
    err: *mut AbiError,
) -> i32 {
    // SAFETY: 透传各指针；调用方保证有效性。
    unsafe {
        catch(err, || {
            // SAFETY: out 为 NULL 或有效，由 recv_export 判定。
            recv_export(rt, ep, out, timeout_ms, |r| {
                r.endpoint_recv_check(ep)?;
                if r.shared().is_loop_thread() {
                    return Err(ErrorCode::WouldDeadlock);
                }
                match r.endpoint_recv(ep)? {
                    Some(m) => Ok(RecvStep::Got(m)),
                    None => Ok(RecvStep::Empty),
                }
            })
        })
    }
}

/// `int32_t iocomm_conn_destroy(iocomm_runtime_t, iocomm_conn_t conn, iocomm_error* err)`
/// —— 销毁连接（c-abi §5.2）。成功清 `(rt, conn)` 接收槽；重复 → `STALE_HANDLE`。
/// 经 loop-plane 同步互斥（PARTIAL：另一线程 `run_once(T)` 期间可等待 ≤T）。无 loop 线程检查。
///
/// # Safety
/// `err` 为 NULL 或有效。
#[no_mangle]
pub unsafe extern "C" fn iocomm_conn_destroy(rt: u64, conn: u64, err: *mut AbiError) -> i32 {
    // SAFETY: 透传 err。
    unsafe {
        catch(err, || {
            match handle::with_loop(rt, |r| r.conn_destroy(conn)) {
                Ok(ErrorCode::Ok) => {
                    clear_slot(rt, conn);
                    ErrorCode::Ok
                }
                Ok(e) => e,
                Err(e) => e,
            }
        })
    }
}

/// `void iocomm_message_release(iocomm_message* msg)` —— 释放 recv 返回的消息（幂等空操作，N-91）。
///
/// 不按 `payload.data` 裸指针匹配释放接收槽（空消息 `data==NULL` 无法命中；分配器复用旧指针会造成
/// ABA 误释在册有效槽）。槽由下一次同对象 recv 覆盖 / 对象销毁 / 运行时销毁回收；不调用也安全。
/// 无错误通道：`catch_unwind` 吞 panic、安全返回（与 `iocomm_runtime_destroy` 同口径）。
///
/// # Safety
/// `msg` 为 NULL 或指向有效 `MessageC`（本实现完全不 deref `msg`——幂等空操作）。
#[no_mangle]
pub extern "C" fn iocomm_message_release(msg: *mut MessageC) {
    // 无 err 通道：走项目统一的 [`catch`]（err=NULL 被显式允许；catch_unwind 保证不跨 extern "C"，
    // 与 iocomm_runtime_destroy 同口径）。
    // SAFETY: NULL err 被显式允许；函数体不 deref msg（栈上自造 / 已释放 / NULL 均安全，幂等空操作）。
    let _ = unsafe {
        catch(std::ptr::null_mut(), || {
            let _ = msg;
            ErrorCode::Ok
        })
    };
}
