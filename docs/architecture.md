# IoComm 架构设计

> 状态：设计阶段 ｜ 相关：[需求](requirements.md) · [C ABI](api/c-abi.md) · [平台支持](platform-support.md) · [ADR-001](adr/ADR-001-language-and-platform.md)

---

## 1. 分层

```
┌──────────────────────────────────────────────────────────┐
│  应用（C / C++ / Python / Rust / 任意语言）                │
└───────────────────────┬──────────────────────────────────┘
                        │  纯 C ABI
┌───────────────────────▼──────────────────────────────────┐
│  iocomm-capi          C ABI 层：类型、版本协商、错误映射、  │
│                       panic 拦截、句柄翻译                  │
├──────────────────────────────────────────────────────────┤
│  iocomm               门面：Runtime / Handle / Subscription │
│                       同步壳 · 事件分发 · 生命周期           │
├──────────────┬──────────────┬────────────────────────────┤
│  iocomm-     │  iocomm-     │  iocomm-monitor             │
│  transport   │  discovery   │  心跳 · 指标 · 诊断快照       │
│  tcp/unix/   │  组播/单播    │                             │
│  pipe/inproc │  seed/本机    │                             │
├──────────────┴──────────────┴────────────────────────────┤
│  iocomm-core         事件循环（mio）· 计时器 · 缓冲区 ·     │
│                      句柄表 · 会话状态机 · 错误码            │
└──────────────────────────────────────────────────────────┘
```

**依赖方向单向向下**。`capi` 依赖 `iocomm`；`iocomm` 依赖各域 crate；所有域 crate 依赖 `core`。**`core` 不依赖任何域 crate。**

---

## 2. Crate 划分

| Crate | 职责 | 依赖 |
|---|---|---|
| `iocomm-core` | 事件循环、计时器、缓冲、句柄表、错误码；**共享消息信封类型 `Message`**（门面 + transport 共用的传输无关消息值类型，非线格式帧） | `mio ≥ 0.7.6`（Windows 命名管道需 `os-ext` feature；下限理由见[平台支持 §2.3](platform-support.md)，2026-11-24 固化，N-88） |
| `iocomm-net` | 传输抽象 trait（`Transport` / `Listener` / `Conn`）+ 地址模型 | `core` |
| `iocomm-transport` | 传输实现（tcp / unix / pipe / inproc；udp 为 v1.1）。Windows 管道优先用 `mio::windows::NamedPipe`，自研为备选。地址解析可直接用 `socket2`（ADR-001 依赖清单） | `core`, `net` |
| `iocomm-discovery` | 发现策略 trait + 实现（可复用 `net` 的 socket 封装） | `core`, `net` |
| `iocomm-monitor` | 心跳、指标、诊断、**消息监控环形缓冲**、审计事件产生点（纯回调 sink，无环、无句柄） | `core` |
| `iocomm` | 门面、会话、同步壳、事件分发、**远端寻址与连接管理** | 上面全部 |
| `iocomm-capi` | C ABI，产出 `staticlib` / `cdylib` | `iocomm` |

> **修正**：`discovery` 与 `monitor` 原先只依赖 `core`，不闭合。发现需要 socket 封装（`net`）；监控需要读取会话/传输计数，因此由 `iocomm` 在装配时注入一个 `MetricsSource` trait（定义在 `core`），`monitor` 只依赖 trait 而非具体传输。

### 2.1 监控子系统

```
消息路径（loop 线程）
  send/recv → 会话 → [信封事件打点] → 环形缓冲（每监控者一份）
                                      ↑ 无锁 SPSC，满则丢并计数
  DROP 路径  → [丢弃事件打点] ────────┘

poll（任意线程，同一 monitor 串行）→ 取记录 → 调用方消费
```

| 约束 | 实现 |
|---|---|
| 不反压主链路 | 入队用 `try_push`，失败只计数 |
| 零同步 I/O | 热路径只写定长记录 + 可选 memcpy 进 arena |
| 独立队列 | 每监控者一个 SPSC 环，生产端 loop 线程 |
| 载荷捕获 | 深拷贝进监控自有 arena（不共享传输缓冲） |
| 监控内存模型 | **逻辑配额 + 按需分配**：`max_bytes` 是**记账上限**，不是预留量；`monitor_budget_bytes` 是各 monitor **已提交配额之和**。记录与槽位按需分配、离开 `retain_window` 时归还（AC-72 的前提）。超预算（配额之和）返回 `RESOURCE_EXHAUSTED` |
| 环与槽位的预分配 | **环的存储**（`ring_capacity × sizeof(record)`）在 `monitor_open` 时**一次性分配**，不是逐条分配；热路径只做写槽位，**零分配** |
| 载荷 arena（v1.1） | 在 `monitor_open` 时按工作集预分配；热路径只做 memcpy |
| 事件来源 | `core` 定义 `MonitorSink` trait；会话/传输在打点处调用它，**`core` 不依赖域 crate** |
| poll 线程 | 只读私有环、不依赖 loop 推进，故 loop 线程也允许 `timeout_ms=0` 的非阻塞 poll |
| 视图保留 | 记录被 poll 取出后，其**槽位与 arena 块**在 `retain_window` 次 poll 内不复用（消费端持有引用计数） |
| TTL 释放 | `monitor_ttl_ms` 到期时 loop 线程**只置 expired 标志**；资源由消费线程在下次 `poll` 中释放 |
| 监控自监控 | 丢记录时 `stats.lost++`、`degraded=1`；每 1024 次由生产端聚合写一条 `LOST` |
| 审计 | **创建期固定的回调 sink**（`runtime_config.audit_fn`），事件产生点在各 API 入口，**在生产线程上同步调用**。无环、无句柄、无 poll；`audit_fn == NULL` 时回退 `log_fn` 的 AUDIT 类别。回调必须线程安全且不得阻塞、不得重入（见 C ABI §9.5） |

**可插拔点**（运行期 trait 对象）：

- `Transport`：tcp / unix-socket / named-pipe / inproc（udp 为 v1.1）
  > `inproc` 不参与发现：`publish_local = 1` 时 `endpoint_create` 返回 `INVALID_ARGUMENT`（见 [需求 FR-3.9](requirements.md)）
- `Discovery`：multicast / unicast-seed / local-registry（本机注册表的机制见 §6.4b）
- `Clock`：生产用**计挂起的单调时钟**（Linux `CLOCK_BOOTTIME` / Windows QPC，见 §6.5）——**不是** `Instant::now()` 的薄包装；测试用可注入的假时钟（须能模拟时间跳跃）
- `Transport` 的测试实现：`FakeTransport`（内存队列 + 故障注入）

---

## 3. 线程模型

### 3.1 两种运行模式

| 模式 | 谁驱动 | 适用 |
|---|---|---|
| **托管**（`Runner`） | 库自带 **1 个** IO 线程 | 普通应用、快速上手 |
| **调用方驱动**（`run_once` / `run_for`） | 宿主线程 | 工业单线程控制循环、确定性测试 |

两种模式**共享同一实现**。这是硬要求：只有托管模式的库写不出确定性测试。

> **IO 线程数固定为 1。** 所有 IO、定时器、回调都在该线程上执行。不做 work-stealing 多线程——那会让「回调无锁」的承诺失效（见 3.3）。
> **`iocomm_runtime_config.owned_threads` 已移除**：它允许多 IO 线程，与本节契约冲突。

> **「1 个线程」说的是「每个 Runtime 至多 1 个」，不是「每个进程只有 1 个 Runtime」（2026-11-18 澄清，N-64）**：
> **Runtime 是资源隔离的单位，不是线程单位。** 三件事要分开看：
>
> | 问题 | 答案 |
> |---|---|
> | 一个 Runtime 用几个线程？ | owned：**1**；manual：**0**（由调用方线程驱动） |
> | 一个线程能驱动几个 Runtime？ | **任意多个**——manual 模式下在同一个循环里依次 `run_once(rt_a)` / `run_once(rt_b)` 是合法形态 |
> | 一个进程能有几个 Runtime？ | **至多 255 个存活**（句柄编码的 8 位 Runtime 标签，见 §5.1；超出时 `runtime_create` 返回 `RESOURCE_EXHAUSTED`，2026-11-24 裁决 N-68——此前「不设上限」的表述随编码落地一并作废）。**Runtime 不占 `max_handles` 名额**（它是句柄表的主人） |
>
> 推论：**所有 per-Runtime 的资源上限（`max_handles` / `monitor_budget_bytes` / 队列预算）都会随 Runtime 个数叠加**，
> 库不做跨 Runtime 协调（见 C ABI §6.0）。部署侧核算进程内存时用
> `Runtime 数 × (queue_total_bytes + max_message_size)`，**不要**用「进程一份」去理解。默认值下每 Runtime 约 257 MiB 队列预算。

### 3.2 线程归属与「谁在驱动 loop」

- **一个事件循环线程**处理所有 IO、定时器、回调。
- 回调**只在事件循环线程**上执行 —— 用户无需在回调里加锁。
- 同步 API（`send`/`recv`/`unsubscribe`）阻塞**调用者线程**，**不占用事件循环线程**。

#### manual 模式的硬约束

manual 模式下**只有一个宿主线程**在驱动 loop。因此：

| 情形 | 行为 |
|---|---|
| 在 **loop 驱动线程**上调用**阻塞型**同步 API | **返回 `ICOMM_ERR_WOULD_DEADLOCK`**，不阻塞。**非阻塞的所有权 / 注册类调用不受此限**（`conn_retain` / `conn_subscribe` / `endpoint_accept` / 两个 `*_condition_subscribe` / `runtime_wakeup` 在 loop 线程上合法）——见 §3.3 与 C ABI §6.4 `@special` |
| 在**其他线程**上调用同步 API | 允许；该线程阻塞等待，loop 线程继续推进 |
| manual 模式下 `runtime_drain` | **不接受阻塞调用**——传入 `timeout_ms = 0`，在外部循环里交替调 `run_once` 与 `drain`，**直到 `drain` 返回 `ICOMM_OK`**（判据是 `drain` 的返回值；`run_once` 空闲返回 `TIMEOUT`，不能拿它当完成信号） |
| **manual 模式建连** | **必须用 `iocomm_connect_async` / `iocomm_connect_node_async`**；同步 `iocomm_connect` 在 loop 线程上会返回 `WOULD_DEADLOCK` |

> **`iocomm_runtime_drain` 的「返回时保证已排空」只对 owned 模式成立**；manual 模式改为「drain 返回 `ICOMM_ERR_WOULD_BLOCK` 表示仍有在途操作，调用方应交替 `run_once` 与 `drain`，**直到 `drain` 返回 `ICOMM_OK`**」。

> **尺寸协商与热更新的关系**：连接生效的 `max_frame_bytes` 在**握手完成时冻结**；之后 `tune_config.max_message_size`
> 只影响**新建连接**与**尚未握手完成**的连接。这与 §5.0「热更新作用于全部端点」是**显式例外**，理由：
> 中途改变已建连接的上限会让「同一连接上的前一条能发、后一条不能发」，且对端无从得知。

### 3.3 线程安全契约

| 对象 | 线程安全 |
|---|---|
| `Runtime` / 端点 / 连接 / 订阅的**创建与销毁** | 否（调用方串行化）。**注意**：本行指**对象生命周期**；下文单独列出的注册类入口（`endpoint_accept` / 两个 `*_condition_subscribe`）另有属性 |
| `run_once` / `run_for` | 否（仅 loop 线程）。**`run_once` 返回 `TIMEOUT` = 本轮空闲**（正常事件，非故障，C ABI §4） |
| 端点/连接/订阅的 `count/get` | 否（loop 线程或串行化）。**owned 模式下应用线程不在 loop 上、也无从「串行化」，故调用即违反本契约（UB）**；需要从任意线程枚举连接时用 `iocomm_diagnostic_dump`（跨线程安全，见下行），再对每个 `conn` 调 `conn_status`——2026-11-09，D-2 |
| `*_send_async` / `connect*_async` / `runtime_wakeup` | **是**（内部投递到 loop） |
| `conn_send` / `endpoint_send` / `*_recv` / `unsubscribe`（同步） | 否（一句柄一线程；loop 线程调用返回 `WOULD_DEADLOCK`。**唯一例外**：在**本订阅自己的回调内**用 `unsubscribe` 取消本订阅 → `ICOMM_OK`，见 C ABI §6.4 `@special` 与 AC-5） |
| `runtime_reconfigure` | **是**（内部投递到 loop，异步生效） |
| `subscribe` / `conn_subscribe` / `endpoint_accept` / `conn_condition_subscribe` / `endpoint_condition_subscribe` / `discovery_start` / `discovery_stop` | 否（调用方串行化，或经 `run_once` 线程调用——**含回调内**；见下方「注册类入口」）——2026-11-05，N-39。**例外**：`discovery_stop` 的 `timeout_ms > 0` 在 loop 线程 / 回调内会等在途 I/O 收敛而自锁 → `WOULD_DEADLOCK`，回调内须传 `timeout_ms == 0`（同 `runtime_stop`/`drain`；2026-12-02，N-103） |
| `conn_retain` | **是**（只改所有权表，不等待、不投递）——2026-11-05，N-36 |
| 指标快照 `iocomm_stats_snapshot` / `conn_status` / `monitor_get_stats` / `diagnostic_dump` | **是**（返回拷贝） |
| `monitor_poll` / 载荷查询 / `monitor_dump` / `monitor_close` | 否（同一 monitor 单线程串行；SPSC 消费端） |
| `monitor_open` / `capture_set` | **是**（内部加锁或投递到 loop） |

> **默认规则**（2026-11-05，N-39）：**本表未列出的入口默认非线程安全**（与 libuv 的惯例一致）。
> 「**是**」表示内部投递到 loop 或加锁，「否」表示须调用方串行化或仅在 loop 线程调用。
> **例外**：若某函数的头文件注释**明确写了**「任意线程可调用」（如 `runtime_node_id` / `conn_destroy` /
> `endpoint_destroy` / `monitor_get_stats`），**以注释为准**——本默认规则只覆盖「既未在本表、注释也没写」的入口。
>
> **注册类入口（`endpoint_accept` / 两个 `*_condition_subscribe`）为什么是「否」而不是「是」**（2026-11-05，N-39 复核）：
> 它们要求**同步生效**（返回时订阅已登记，随后的 `connect` 不会漏交付），这与「内部投递到 loop」矛盾。
> 若改为「内部加锁 + 同步生效」，则**在 loop 线程（含回调内）调用会自己取到自己持有的锁**——
> 要么自锁，要么返回矩阵未列的码。故归入与同族 `subscribe` / `conn_subscribe` **完全一致**的口径：
> **调用方串行化，或在 loop 线程上调用**（loop 线程调用合法且是内联执行，不会自锁）。
> 代价是「另一线程注册」不可用——与 `subscribe` 的既有代价相同，不是新增限制。
> `conn_count` / `conn_get` 属「否」——外部监控线程若需枚举连接，**用 `iocomm_diagnostic_dump`**（跨线程安全，逐条目含连接状态与队列水位，见 C ABI §8 注释），再按句柄调 `conn_status` 取完整 `peer_status`。**不要**把 `conn_count` / `conn_get` 放进「另一线程 + 投递到 loop」的绕法：本库没有「同步投递进 loop 并阻塞等待」的原语（业界同族库也都没有，见 `open-questions.md` N-46）。loop 线程上（manual 模式主循环、任一回调内）仍可直接用 `count` / `get`。（2026-11-09，D-2 裁决）

> **异步发送与句柄销毁的竞态**：异步发送只接收**连接句柄或端点句柄**，内部先做代际校验再入队；调用方必须保证「不再对某对象发起异步操作之后」才销毁它。文档写死这条顺序，**不做隐式同步**——与 ZeroMQ / Asio 的惯例一致。

> **线程检测的生产语义**：`WOULD_DEADLOCK` 是**生产行为**，不是调试断言。实现方式是：Runtime 在首次 `run_once`（manual）或启动 IO 线程（owned）时记录 loop 线程 ID；该 ID 在 `stop` 前保持不变。
> **比对范围 = 矩阵里列了 `WOULD_DEADLOCK` 的那些入口**（阻塞型同步 API：`conn_send` / `endpoint_send` / `*_recv` / `connect` / `conn_close_graceful` / `unsubscribe` / `monitor_poll` / `runtime_stop` / `runtime_drain`（后两者仅 `timeout_ms > 0`）/ `*_destroy` / `conn_abort` 等）。
> **不比对**的是非阻塞注册类入口（`endpoint_accept` / 两个 `*_condition_subscribe` / `conn_subscribe` / `subscribe`）与 `conn_retain`——
> 它们标「否」的含义是「**调用方须串行化**」：违反时行为**未定义**——库不保证检测、不保证崩溃、不保证返回某个码（与 libc 的非线程安全函数同口径）。
> 注意这与 FR-1.6「句柄失效绝不 UB」**不冲突**：那条讲的是**句柄有效性**（库必须返回 `STALE_HANDLE`），
> 这里讲的是**线程亲和性**（调用方违反了 `@thread` 约定，库无义务兜底）。
> 而不是「在 loop 线程外调用会返回 `WOULD_DEADLOCK`」。**本表未列 `WOULD_DEADLOCK` 的，就不要指望库替你检测。**
> 首次 `run_once` 之前 loop 线程未确定，同步 API 允许调用（此时不可能有在途操作）。

---

## 4. 事件循环

```
mio::Poll
  ├─ 注册的 socket（读/写就绪）
  ├─ 唤醒机制（eventfd / 跨线程 task 队列）
  └─ 最近到期时间（决定 poll 超时）

每轮 run_once：
  1. 从跨线程队列取出待执行任务，执行
  2. poll(timeout = min(下一计时器, 队列为空则阻塞))
  3. 处理就绪事件 → 会话状态机 → 分发
  4. 执行到期计时器
```

- **不绑 tokio**：tokio 会拥有线程与调度器，与本库「调用方驱动」的要求冲突。
- 跨线程投递用**无锁队列 + 唤醒 fd**（Windows 用 `IOCP` 的 post 机制或 event）。该队列**只承载控制任务**（唤醒、注册、重配置），**不承载数据消息**——数据消息的跨线程路径走 `Transport`：tcp / unix / pipe 写内核缓冲，**inproc 写接收方的接收队列**（`recv_queue_max` 有界，见 [C ABI §5.1b](api/c-abi.md)）。控制任务队列的容量不属契约，由实现选择。
- **计时器**：最小堆 + 单调时钟。所有超时经 `Clock` trait，测试可注入。
  **`Clock` 的生产实现不得是 `Instant::now()` 的薄包装**——Linux 上 `Instant` 落 `CLOCK_MONOTONIC`（不计挂起）、
  Windows 上落 `QueryPerformanceCounter`（计挂起），语义相反。生产实现须在 Linux 绑
  `clock_gettime(CLOCK_BOOTTIME)`、Windows 绑 `QueryPerformanceCounter`，见 §6.5。

---

## 5. 核心数据结构

### 5.1 句柄表（Runtime 标签 + 代际 + 索引）

```
Handle = u64
  ├─ 高 32 位：代际（从 1 起，0 保留）
  ├─ 中  8 位：Runtime 标签（从 1 起，0 保留；每进程至多 255 个 Runtime）
  └─ 低 24 位：索引（从 1 起，0 保留为无效句柄）
```

- **Runtime 标签（2026-11-24 裁决，N-68）**：每个 Runtime 在 `runtime_create` 时从**进程级原子计数器**取一个标签，
  同一时刻**存活 Runtime 两两不同**；销毁时归还、可被后续 Runtime 复用。
  它的唯一职责是让**跨 Runtime 的句柄误用变成确定性错误**：`A 的句柄` 传给以 `B` 为 `rt` 的调用，
  标签比较失败 → `STALE_HANDLE`。没有它时，两个 Runtime 都从 `(1,1)` 起编号，
  A 的句柄在 B 上会**静默命中同号对象**（发错端点、拆掉别人的连接），既不报错也不是 UB（FR-1.6 的洞）。
  - **上限 255 个存活 Runtime/进程**：超出 → `runtime_create` 返回 `RESOURCE_EXHAUSTED`。
    这与此前「库对 Runtime 个数不设上限」的表述冲突，**以本条为准**；255 相对工业部署（个位数 Runtime）余量充足，
    换来的是**无需进程级全局表**——查找只多一条掩码比较，Runtime 创建时多一次原子自增。
  - **标签 ≠ 身份**：销毁后复用意味着同一标签可先后属于两个 Runtime。跨 Runtime 误用的防护依赖
    「**同一时刻**两个存活 Runtime 标签不同」——一次调用期间源 Runtime 与目标 Runtime 都活着，故成立。
- 创建：索引从 1 分配、代际从 1 开始。**第一个合法句柄是 `(1<<32)|(1<<24)|1`，绝不为 0。**
- 销毁：`generation += 1`，对象释放。
- 查找：**先校验句柄种类** → **再比对 Runtime 标签**（不等即 `STALE_HANDLE`）→ 最后比对代际；任一不符 → `STALE_HANDLE`。
  > 六类对象（Runtime / endpoint / conn / subscription / snapshot / monitor）共用同一张表——其中 **Runtime 是表的主人，不占 `max_handles`**；计入名额的是**五类对象句柄**（endpoint / conn / subscription / snapshot / monitor）。**种类与 Runtime 标签都是句柄的一部分**：把 `conn` 句柄传给 `endpoint_*` 函数、或把 A 的句柄传给 B，都会被拒绝（`STALE_HANDLE`），而不是被当成同号对象误用。**审计没有句柄**（回调 sink）。
- **`max_handles` 的取值空间**：索引 24 位 → 单 Runtime 至多 `2^24-1 = 16777215` 个对象句柄；`max_handles` 超过该值 → `runtime_create` 返回 `INVALID_ARGUMENT`（C ABI §6.0）。默认 4096 远在范围内。
- **绝不传裸指针**，跨 FFI 只传 `u64`。

> 槽位记录 `{kind, generation, object}`；`kind` 区分 Runtime / endpoint / conn / subscription / snapshot / **monitor**。C ABI 中**不出现 `void*` 型的不透明对象**。

- **槽位的分配模型（2026-11-18 补，N-64 的连带项）**：**按需增长，不按 `max_handles` 预分配**。
  - 创建时只分配起始容量（实现可选，建议 ≤ 64 槽位），索引超出当前容量时**倍增扩容**并迁移；
    销毁时槽位**标记为空闲并可复用**，但已分配的表容量**不收缩**——收缩会让「高频创建—销毁」的
    场景反复分配，属无收益的抖动；
  - 理由：`max_handles` 默认 4096，按槽位 ~24 B 估算预分配约 96 KiB/Runtime。
    单看不大，但 Runtime 数可有多个（上限 255，见 §5.1），且绝大多数部署远用不到 4096——
    按需增长让「3 个小 Runtime」的实际占用是**几个槽位**而不是 3 × 96 KiB；
  - **`max_handles` 因此是「准入上限」而非「内存预留」**，与 `monitor_budget_bytes` / `queue_total_bytes`
    的「记账上限」同一口径；
  - **扩容失败**（`malloc`）→ 目标调用的既定失败码（`RESOURCE_EXHAUSTED`，见 C ABI §6.0 句柄超限行）；
    **已有句柄不受影响**（扩容是迁表，失败时保留旧表）。
  - 代价：扩容瞬间有一次 O(n) 迁移，摊还 O(1)；迁表期间新旧两份并存，**峰值 ≈ 2× 当前容量**。
    要避免这个峰值可实现为分段表（分段再倍增）——**不属契约，由实现选择**。

### 5.1b 节点身份（NodeId）

节点身份必须**跨进程重启保持稳定**，否则「重启后被识别为同一逻辑节点」（AC-9）无法成立。

```
NodeId = u64
  ├─ 显式配置：runtime_config.node_id != 0，原样使用（稳定性由调用方保证）
  └─ 自动：node_id == 0 时，在 state_dir 下持久化一个随机 64 位值
```

- 配置入口：`iocomm_runtime_config.node_id`（0 = 自动）。
- **自动模式要求 `state_dir` 非空（`state_dir != NULL` 且 `state_dir_len > 0`）且可写**。
  不满足（`state_dir` 为空、路径不存在、不是目录、创建/读取/写入文件失败）→
  `iocomm_runtime_create` 返回 `INVALID_ARGUMENT`，`err.message` 指明「自动 `node_id` 需要可写的 `state_dir`，
  或显式配置 `node_id`」。
- 落盘文件（两个，职责不同）：
  - **`<state_dir>/iocomm.nodeid`** —— 持久化的 NodeId，内容为 16 位小写十六进制 + `\n`。首次以**原子创建**
    （`O_CREAT | O_EXCL` / `CREATE_NEW`）写入；已存在则读取。文件内容不合法（长度/字符不符）→
    `INVALID_ARGUMENT`（**不自动重新生成**——静默换号会破坏 FR-9.1）。**重启后 NodeId 稳定靠它**。
  - **`<state_dir>/iocomm.owner`** —— 属主标记，内容为 `<node_id>` + `<pid>` + 进程启动时间（N-25）。
    同样以**独占创建**占住；用于判断「同一 `state_dir` 是否已被另一存活进程使用」。
    **与 `iocomm.nodeid` 分开是必须的**：前者要跨重启保持不变，后者每次 `runtime_create` 都要反映**当前**属主，
    两者的生命周期相反，合并会导致「重启后仍判旧 pid 存活」或「丢 NodeId」。
- **v1 不提供任何宿主级派生**（2026-11-04 定，N-04）：**不读** machine-id / `MachineGuid` / 主机名 / MAC。
  理由（两约束夹逼，唯一解）：
  - 主机级纯函数（machine-id / 主机名 / MAC 哈希）在**同机多进程必然同值**，直接违反本节 v1 语义；
  - 在派生值上掺「每进程随机盐」会让**重启后 `node_id` 变化**，违反 FR-9.1；
  - 因此「无持久化又要求跨重启稳定 + 每 Runtime 独立」不可能同时成立。v1 的结论是：
    **只读文件系统 / 无 `state_dir` 的场景一律要求调用方显式配置 `node_id`**（库拒绝自动模式，不猜测）。
  - **Windows 与 Linux 同规则**：v1 不做 Windows 派生，不存在「Windows 派生源」的规定。
- **v1 语义：`NodeId` 唯一标识一个 Runtime 实例**，同机多进程各自拥有独立 NodeId（不共享）。
  **含 `state_dir` 的情况也一样**：多个进程配置**同一个** `state_dir` 时，先创建者以独占创建占住目录内的
  **属主标记 `iocomm.owner`**（记 `<node_id>` + `<pid>` + 启动时间）；后创建者发现**属主进程仍存活** →
  `runtime_create` 返回 **`ICOMM_ERR_CONFLICT`**（`message` 指明目录），因此**不会**共享同一 NodeId。
  属主进程已退出（`destroy` 或崩溃）时目录可复用，残留标记按「进程不存在」判失效。
  **每个 Runtime 仍应使用独立的 `state_dir`**（这是推荐部署，不是唯一正确方式）。
  「同机多进程共享主机身份、用 `(NodeId, process_epoch)` 区分」是 **v1.1** 的扩展（FR-9.3），v1 不实现 `process_epoch`，任何 C 结构体里也没有这个字段。

> **N-04 的取舍（2026-11-05 已闭环，保留作决策记录）**：把「只读 / 无 `state_dir`」从「库自动派生」改为
> 「要求显式 `node_id`」是**产品取舍**——它把部署负担推给调用方，换取 v1 语义自洽。若产品要求
> 「无 `state_dir` 也能自动建号」，唯一自洽的替代是**放宽 v1「每 Runtime 独立」语义**（提前采用
> v1.1 的 `process_epoch` 方案），那属需求变更，不在本项处置范围内。

### 5.2 对象模型：端点 / 连接 / 订阅

这三个概念**必须分开**，否则「发给谁」无法表达：

```
                     ┌──────────────────────────────┐
   本地监听端点       │ iocomm_endpoint_t             │
   （具名、可发现）    │  name / listen_addr / flags   │
                     └───────┬──────────────┬────────┘
                             │ accept       │ connect
                             ▼              ▼
                     ┌──────────────────────────────┐
   连接（双向）        │ iocomm_conn_t                 │
   （入站 or 出站）    │  peer / 状态 / 收发队列        │
                     └───────┬──────────────────────┘
                             │ subscribe / recv
                             ▼
                     ┌──────────────────────────────┐
   订阅                │ iocomm_subscription_t         │
                     └──────────────────────────────┘
```

| 对象 | 语义 | 发送目标 | 接收来源 |
|---|---|---|---|
| **endpoint** | 本地具名监听者 | **扇出**到它的全部**成员连接**（入站 + `ep_owner == ep` 出站） | 它的所有入站连接（默认进入端点接收队列） |
| **conn** | 一条双向连接 | **点对点** | 该连接 |
| **subscription** | 推送回调的注册 | — | — |

**入站连接**由 `iocomm_endpoint_accept()` 注册的回调交付（tcp / unix / pipe 上为**双向 HELLO 完成后才触发**，见 §5.2b；**inproc 上为连接建立即交付**，见 FR-3.5 / 线格式 §7）。同一端点可注册**多个** accept 回调，按注册顺序各触发一次；持有动作只需在**任一**回调内完成，生命周期判定在**全部**回调跑完后进行（2026-11-05，N-37；见 C ABI §6.4 与 AC-33）。回调内的句柄是**借用**：只在回调期间有效。持有动作有**三种**——**显式 `conn_retain`**（拉取）、**隐式 `conn_subscribe`**（推送，订阅即所有权），以及**端点级持有**（该端点已启用 `iocomm_subscribe(ep)` / `endpoint_recv(ep)` 时，入站连接在**交付的同一时刻**由端点接管，回调内无需再表态）；三者都不做则回调返回时自动收回并以**优雅关闭**拒绝（tcp / unix / pipe 上为 FIN；inproc 上为断开通知，见 C ABI §5.1b）。「发完即关」用发送选项 `ICOMM_SEND_CLOSE_AFTER`，`conn_send_async` 本身不是所有权开关。完整契约见 C ABI §5.2 与 [ADR-002](adr/ADR-002-message-addressing-and-ownership.md)。

> **成员资格（2026-11-03，N-01 / N-03；2026-11-13 补 carve-out）**：入站连接**在交付时**被持有即成为监听端点的**成员**，参与 `endpoint_send` 扇出与 `conn_count(ep)`，与 `ep_owner == ep` 的出站成员连接地位相同。**唯一例外是 inproc 排空窗口内的连接**：它已断开但句柄未终结，**仍计入 `conn_count(ep)`、仍受条件订阅覆盖，但不再参与扇出**（`endpoint_send` 视其不存在，见 FR-5.2 carve-out 与 [C ABI §5.1b](api/c-abi.md)）。**握手期的内部会话不在此列**（无句柄、不计入扇出与计数）。**纯服务端（只 accept 不 connect）因此可以对全部入站连接做一次扇出广播。** 此前「入站连接不归属端点、不参与扇出」的规定已废止——它使服务端广播不可用，且与本节 `endpoint` 行自相矛盾。

> **连接句柄由 `connect*()`（出站成功）或 `accept`（入站交付）创建**；**句柄产生后**的状态迁移在 `iocomm_conn_t` 上发生。入站在交付前先经历内部 `Handshaking` 会话（无句柄，见 §5.2b）。关闭有四条路：`conn_destroy`（取消在途、丢弃缓冲、优雅关闭）、`conn_close_graceful(linger_ms)`（flush 后关）、`ICOMM_SEND_CLOSE_AFTER`（发完即关）、`conn_abort`（异常中止）。**传输差异**：tcp / unix / pipe 上优雅关闭 = FIN、异常中止 = RST；**inproc 既无 FIN 也无 RST**——优雅关闭 = 断开通知，异常中止的观测面与「对端断开」相同（见 C ABI §5.1b）。

### 5.2b 连接状态机

> 连接由 `connect*()`（出站）或 `accept`（入站交付）产生；**句柄产生后**的状态迁移在 `iocomm_conn_t` 上发生。**出站同样经历 `Handshaking`**：`iocomm_connect` 成功返回 / `connect_async` 的 `on_done(OK)` 都发生在双向 HELLO 完成之后，因此不存在「拿到句柄却还不能发 DATA」的半可用窗口（2026-11-03，N-03）。

```
   Disconnected ──首次 connect*()──► Connecting ──TCP 失败──► [仅首次调用] 返回 DISCONNECTED
                                       │ TCP 建立成功
                                       ▼
                                    Handshaking ──握手失败/超时──► [仅首次调用] 返回 DISCONNECTED / TIMEOUT
                                       │ 双向 HELLO 完成
                                       ▼
                                    Connected ──[仅首次调用] connect 返回 / on_done(OK)
                                       │ 心跳超时 / 断开
                                       ▼
                                    Reconnecting ──退避后重试──► Connecting
                                       ▲                         │
                                       └─────────────────────────┘（重试失败则继续退避）
```

> **图的读法（唯一口径，2026-11-03 N-03）**：`[仅首次调用]` 的三处出口（TCP 失败、握手失败/超时、成功）只发生在**调用方发起的那次 `connect*()`**；
> 自动重连再次走 `Connecting → Handshaking → Connected` 时**没有**返回值，也**不再触发** `on_done`（AC-27「恰好一次」）。
> **重连成功后复用同一个 `iocomm_conn_t` 句柄**（2026-11-04，N-06，见 §5.2c）——`Reconnecting → Connected`
> 期间句柄始终有效，`iocomm_conn_status` 可查询；应用不需要（也不能）重新 `connect*()` 再换句柄。


> **入站连接**不经 `Connecting`，但要经过 `Handshaking`（双向 HELLO）：
>
> ```
>   Disconnected ──监听 socket 接受──► Handshaking ──双向 HELLO 完成──► Connected
>                                          │                          （此刻交付：触发 accept 回调）
>                                          └──失败 / 超时 / 版本不兼容──► Disconnected（不产生 accept 回调）
> ```
>
> `Handshaking` 是**内部会话**：还没有 `iocomm_conn_t` 句柄、不占 `max_handles`、对应用不可见（§5.2、[线格式 §5](api/wire-format.md)）。
> 它只在**交付时**（双向 HELLO 完成后）进入 `Connected` 并触发 `accept` 回调——「`Connected` = 应用可见」对入站同样成立。
> **握手失败 / 超时路径不触发 `accept`**（只产生日志/计数）。重建由对端发起；inproc 没有握手，接受后直接 `Connected` 并交付（[线格式 §7](api/wire-format.md)）。

**状态是条件集，不是单一枚举**（见 [需求 FR-5.1](requirements.md)）：

| 条件 | 取值 |
|---|---|
| `Connected` | True / False / Unknown |
| `Lively` | True / False / Unknown |
| `Healthy` | True / False / Unknown —— **定义**：最近一次心跳判定周期（`heartbeat_ms × max(heartbeat_miss_limit, 1)`，**默认 `2000 ms × 3 = 6 s`**）内既**没有重连**、也**没有收到 `ERROR` 帧**；`Unknown` = 该连接尚未经历满一个周期 |
| `ConfigCurrent` | True / False |

> **`Lively` / `Healthy` 只对 tcp / unix / pipe 有判定语义**（2026-11-11，D-5 / N-58）。**为什么不包括 inproc**：心跳要解决两件事——「半开」（断了没人告诉你）与「对端卡死」（连着但对端不跑）。inproc 同地址空间里断开是直接可观测的事实，免掉前者；**免不掉后者**，但那一半**不靠心跳**去猜（见下条）。这三条传输保留心跳的理由不是「本机 IPC 没有半开」，而是它们**走线格式、零增量成本**——心跳帧与序号/双向确认机制本就存在。**inproc 上 `lively` / `healthy` 恒为 `TRUE`**，不存在 `Unknown`——没有心跳就没有「窗口未满」这回事。
> **inproc 的异常观测面是另两条**（[FR-3.11 / FR-3.12](requirements.md)）：① **对端 loop 卡死** → 本端持续发送、接收方不消费 → **接收队列满** → 发送方 `Transport::write` 返回 `WouldBlock` → 消息堆积在**发送方发送队列** → 按端点策略丢弃并计入**发送方** `queue_dropped`。**与 tcp 是同一段代码**：tcp 写内核缓冲满 → `WouldBlock` → 发送队列堆积；inproc 只是把「内核缓冲」换成了接收队列（`Lively` 表达不了这个，别去读它）。
> ② **对端 Runtime 销毁 / 连接被关** → 同地址空间**直接通知** → `Connected = False` + 断开事件（**经 loop 任务投递**；对端先断 → 本端收推送与事件；本端先销毁 → 不再对自己推事件、仅通知对端；两端同时销毁各自回收）；**不经 `Reconnecting`**（inproc 不适用 §5.2c）；连接对象**终结**——对端先断时先入排空窗口、队列取空后才终结并失效；本端销毁立即失效（此后调用 `STALE_HANDLE`）。重建须重新 `connect*` 拿新句柄。**定序**：断开通知走控制任务队列、数据走接收队列，**二者不是同一条通道**——故规定**断开事件延后到该连接「可交付残留」为 0 之后才推送**。**「可交付残留」按该连接当前路由所在的接收对象计**：连接级持有算它自己队列中的项；**端点级持有只算该连接在该端点队列中的项**（端点队列里其他存活连接的消息**不**拖延它）；**已取出但尚未完成交付的项仍计入**（订阅模式 = 回调未返回；拉取模式 = `conn_recv` 未写入 `*out`，两者跨线程）。推送模式先把这些残留回调完；拉取模式下**按该连接当前的路由取完**——连接级持有用 `conn_recv`，端点级持有用 `endpoint_recv`（此时 `conn_recv` 返回 `INVALID_STATE`，不能用来排空）。**本端主动销毁不排空**，按销毁语义立即丢弃剩余消息。`conn_status` 可先报 `connected = FALSE`。
> **盲区与 tcp 相同**：发送缓冲**尚未满**时无信号——这是所有传输共有的「缓冲未满前不可见窗口」，不是 inproc 特有缺陷；v1 不做 per-connection 卡死定时器（[需求 §4 非目标](requirements.md)）。

上层按需查询，新增条件不破坏既有判断。**状态变化通过 `iocomm_condition_fn` 回调推送**（见 C ABI §8），同时保留拉取式查询。

### 5.2c 自动重连语义（2026-11-04 定，N-06）

自动重连（FR-4.4）只适用于**出站连接**（`connect*` 产出）；入站连接断开后由对端重连，本端不主动重拨。**且在传输上仅限 tcp / unix / pipe**（2026-11-11，D-5 / N-58）——**inproc 不适用本条整体**：断开由同地址空间的直接通知驱动，不进入 `Reconnecting`；对端先断时连接先入排空窗口、队列取空后才终结失效（本端销毁立即失效）；且对端 Runtime 销毁后同一 `listen_addr` 已无监听者，自动重拨只会对空转。应用重建要重新 `connect*` 拿新句柄（[FR-3.12](requirements.md)、验收 AC-124）。
重连过程中确定四件事（对应的验收见 [需求 AC-105](requirements.md)）：

1. **句柄复用**：重连成功前后是**同一个 `iocomm_conn_t`**。`Connecting / Handshaking / Reconnecting` 期间句柄
   一直有效（可 `conn_status`、可查询条件集），应用不必观察重连过程。
   `conn_destroy` / `conn_abort` 在重连窗口内同样可用，取消重连并关闭。
2. **在途消息不跨重连保留**：连接断开的那一刻，该连接的发送队列中被摘除的项（`conn_send` 的点对点项、
   以及该连接的扇出项）**逐条产生 `DROPPED(PEER_GONE)`**（若有监控者），对应的异步 `on_done` 报
   `DISCONNECTED`（§5.2b 裁决表第 4 行）；**重连成功后不重放**。重连窗口内的新发送按 §6.1
   「入队**前**已断开」处理（立即失败、不入队、不排队等重连）。理由：本库无 ACK/重传/去重/会话恢复
   （§5.3），「跨重连保留」等于发明一套重放协议，且无法区分「对端已收到但没回 ACK」与「没收到」。
3. **`sequence` 随连接重置**：`sequence` 是**连接级**序号（不是 `(source_node)` 全局序号）。新连接从 1 重新开始，
   因此断开前后的序号**不可比**。跨重连的应用级顺序只能靠应用自己的 `correlation_id`（或 payload 内的业务序号）；
   本库不做 `SEQ` 空洞检测的跨连接推断。
4. **订阅保持、`peer_node_id` 更新**：订阅（`conn_subscribe` / `conn_retain` / `conn_condition_subscribe`）
   挂在**连接对象**上，不是挂在 socket 上，重连后**自动恢复**，应用无需重新订阅。`peer_node_id` 在新握手
   完成后**以对端 `HELLO` 的新值更新**（同一 `(addr, endpoint_name)` 可能被不同 `node_id` 的进程接管）；
   `conn_status.reconnect_count` 与 `stats.reconnects` 各递增一次。

> **为什么句柄复用而不是「重连后换新句柄 + 回调通知」**：换句柄会把「稳定句柄」变成一个需要应用维护
> 代际映射的易错对象，且与 AC-27 的 `on_done` 生命周期（句柄由首次 `connect*` 产出、销毁时回收）不自洽。
> 复用句柄的代价是：句柄在「断开→重连」窗口内仍可用，`connected` 条件必须能表达中间态（FR-5.1 的 `UNKNOWN/False`）。

### 5.3 消息

```
Message {
    from                // 来源连接 → C ABI: iocomm_conn_t
    source_node         // 来源节点 NodeId
    sequence            // per-connection 单调序号（排序与检漏的权威）；重连后从 1 重计（§5.2c）
    timestamp           // 发送方事件时间（附时钟同步状态；v1 恒不同步，见 §6.5）
    correlation_id      // 请求-应答关联
    payload             // 不透明字节
}

**发送成功 ≠ 对端收到**

`send` / `on_done(OK)` 的完成点统一定义为「**消息已完整交给传输层**」（OS 已接受），不是「对端已收到」。
本库没有 ACK / 重传 / 去重 / 会话恢复，端到端确认属于应用层。异步发送另有 `send_options.queue_timeout_ms`
约束「入队 → 开始写」这一段（超时产生 `DROPPED(TIMEOUT)`）；**开始写之后不再超时**——理由见 C ABI §6.2b（部分写出时放弃只能 RST；未写出时窗口不可观测）。
```

> **没有 per-message 路由键**：v1 删除 `key`（ADR-002）。「消息类型」不是通信层的概念——需要时放进 payload 或拆成不同端点；v2 若要做 pub/sub，走**接收侧层级过滤**（端点名按 `/` 分段，L2），不引入 per-message 键。

**头部定长 + TLV 扩展区**：实时路径一次定长解析即可决策，新字段前后兼容。

> **ABI 映射**：`from`、`sequence`、`timestamp`、`correlation_id` 必须全部出现在 `iocomm_message` 中，否则请求-应答与「收到后回发」无法跨越 FFI（见 C ABI §6）。

---

## 6. 关键机制

### 6.1 帧与背压

- 有界消息：长度前缀，库内分帧，**不暴露字节流**。
- **溢出策略按端点配置，不是全局一个开关**：一个端点 = 一条发送队列 + 一条接收队列 + 一个策略（ADR-002）。

| 业务类别 | 表达方式 | 典型策略 |
|---|---|---|
| 过程数据 | 一个专门端点 | 丢最旧（keep-latest） |
| 事件 / 报警 | 一个专门端点 | 阻塞（同步发送）/ 报错 |
| 命令 | 一个专门端点 | 报错 |

- **没有「投递类别」**：本库没有 ACK / 重传 / 去重 / 会话恢复，`send` 成功只表示**已完整交给传输层**（at-most-once）。`AT_LEAST_ONCE` / `RELIABLE` 这类名字会让上层误以为「不会丢」，已删除。队列满策略与投递保证是两回事（MQTT 的 QoS 与 Receive Maximum、DDS 的 RELIABILITY 与 HISTORY 也是分开的）。
- **`BLOCK` 只在同步发送上真阻塞**（至 `timeout_ms`）；异步发送与接收侧入队发生在「必须立即返回」或 loop 线程上，`BLOCK` 自动退化为 `ERROR` 并计数——否则唯一的事件循环线程会自锁。
- **丢弃必须计数并可读** ——「丢了但没人知道」比「丢了并报警」危险得多。

**队列内存模型（2026-11-18 定，N-62）——与监控侧同一模式**：

| 项 | 做法 |
|---|---|
| 分配时机 | **按需**。端点创建时**不**预分配字节预算（否则 4096 端点 × 64 MiB = 256 GiB 起不来）；队列项在入队时分配、出队时释放 |
| 上限语义 | **记账上限**，不是预留量。`queue_budget_bytes` 管**每队列**（**端点级可覆盖**）、`queue_total_bytes` 管**全部队列**（含在途入站帧缓冲；**无端点级、不按端点均分**，先到先得） |
| 三层关系（N-63） | ② 单队列字节是**准入阈值**（端点可放宽），③ 总量是**硬上限**（端点不能突破）——两者必须同时满足。这是 RabbitMQ 的「`x-max-length-bytes` + 全局内存水位」同构模型 |
| 三条约束 | 条数（`queue_max`）、单队列字节（`queue_budget_bytes + max_message_size`）、总字节（`queue_total_bytes + max_message_size`），先到者生效 |
| 单条不可分割 | **空队列无条件接受一条消息**——否则 `max_message_size > queue_budget_bytes` 时大消息永远进不了队列（Kafka 同口径）。故每队列内存上界 = 预算 + 一条最大消息 |
| 分配失败 | 按目标端点策略处理（与超预算同口径）+ `log_fn` ERROR；**不新增错误码** |
| 与 `max_message_size` 的关系 | **完全解耦**（旧公式 `queue_max × max_message_size` 已废止：它让调大单条上限意外放大队列内存，且反向把单条锁在 64 MiB） |

> 与监控的 `max_bytes` / `monitor_budget_bytes` 是同一套「逻辑配额 + 按需分配」思路（见 §2.1「监控子系统」的约束表）——
> 区别只在：监控环的**存储**是一次性预分配的（容量固定），而队列的项是逐条分配的。

### 6.2 心跳与存活

> **先分清四个别名的「心跳」**（2026-11-11，D-5 澄清；四个概念默认值撞在一起，读错一个就会算错窗口）：

| # | 是什么 | 配置字段 | 默认 | 管什么 |
|---|---|---|---|---|
| ① | **内核 TCP keepalive**（`SO_KEEPALIVE` / `TCP_KEEPIDLE` / `SIO_KEEPALIVE_VALS`） | **不暴露**（非目标，N-12） | 2 小时（OS 默认） | **本库不用**——由 ② 顶替 |
| ② | **应用层连接心跳**（线格式 `HEARTBEAT` / `HEARTBEAT_ACK`，§2 / §4） | `tune_config.heartbeat_ms` + `heartbeat_miss_limit` | **2000 × 3 = 6 s** | `Lively` / 链路是否还活着 |
| ③ | **发现信标**（UDP `BEACON`） | `discovery_config.heartbeat_ms` / `lease_ms` | 2000 / 6000 ms | 网段里**有没有谁**，与连接无关 |
| ④ | `tune_config.discovery_heartbeat_ms` | 运行期覆盖 ③ | — | 同上 |

> **① 与 ② 是替代关系，不是叠加**：内核 keepalive 的活全压在 ② 上（理由见下条）。**② 与 ③ 名字撞了但不是一件事**——② 测连接、③ 测节点；`discovery_config` 里那个裸名 `heartbeat_ms` 是历史遗留，`tune_config` 用 `discovery_heartbeat_ms` 区分。

- 应用层心跳（**不依赖内核 keepalive**，其默认 2 小时且 Windows Server 2016 缺 `TCP_KEEPIDLE`）。v1 **不暴露**内核 keepalive 开关（见 [c-abi §5.1](api/c-abi.md) 非目标口径）。
- 心跳带**序号 + 时间戳 + 双向确认**（消除单向故障盲区）。
- **默认值（唯一权威）**：`heartbeat_ms = 2000`、`heartbeat_miss_limit = 3`。两个字段都可配
  （`tune_config` 热更新），但**默认即 3**，不是「≥ 3」的下界。
- **判定（双向确认，2026-11-24 明确）**：判定窗口 = `heartbeat_ms × max(heartbeat_miss_limit, 1)`；**窗口内发出的每个 `hb_seq` 都没有收到回填它的 `HEARTBEAT_ACK`** → `Lively = False`；默认 3 次（= 6 s）。这同时覆盖「对端心跳到不了我」与「对端心跳到了、但我发的它收不到，ACK 回不来」——后一种单向故障下「收到过 `HEARTBEAT`」只证明半条链路，以它为判据会把故障连接误判为健康（[线格式 §4](api/wire-format.md)：「只收到 `HEARTBEAT` 而从未收到回填了自己序号的 `HEARTBEAT_ACK`，判为单向故障」）。**回填旧序号的 ACK 不续命**：回填值必须落在窗口内发出的 `hb_seq` 之中（ACK 晚一拍属正常，`hb_ack` 回填的是对端最近一次 `hb_seq`）。验收：**AC-123**（休眠恢复）与 **AC-132**（单向故障）。
- 重连：**Full jitter 退避**（`random(0, min(cap, base*2^n))`），cap 10–30s。
- **② 只适用于 tcp / unix / pipe**（2026-11-11，D-5 / N-58）：**inproc 不发心跳**——它是线格式帧，inproc 不走线格式（[线格式 §7](api/wire-format.md)）。inproc 的判据不是「离得近」，而是「**对端异常能不能被直接告知**」：能（→ 断开走直接通知），但对端**卡死**时不能——那一半改由**发送方发送队列**承载（接收方不消费 → 接收队列满 → `write` 返回 `WouldBlock` → 发送队列堆积 → 按端点策略处理并计 `queue_dropped`），**与 tcp 共用同一段「写不动回 `WouldBlock`」的代码**。缓冲未满前**无信号**，与 tcp 相同（见 §5.2b 注与 [FR-3.11](requirements.md)）。

### 6.3 发现

> **v1 是单发现域**（2026-11-05，N-44）：组播组 `239.255.73.77` + 端口块 `23100..23200` 硬编码（组播口 `23100`、单播 `23101..23200`），
> **同网段内所有启用发现的 Runtime 互相可见**。需要两个互不可见的通信域时，请在部署层用 **VLAN / 交换机 ACL / 独立网卡 / netns**，
> 不要依赖「分组播组」（不可配置）。**域 ≠ 安全边界**——v1 无认证无加密（需求 §4.1）。
> 本机名字锁（§6.4）是机器级的，同样不构成网络边界。DDS / ROS 2 的 `domain_id` 方案可作为 v2 的参考。
>
> **端口块为什么是 `23100..23200`**（2026-11-10，D-4 / N-48）：`47377..47477` 整段落在 Linux 默认
> `ip_local_port_range`（`32768–60999`）内，会同出站连接的源端口分配互相抢；迁出后 Linux 与 Windows
> 两个默认动态段都不覆盖它。**不加 `listen_port` 字段**——端口撞车是宿主机级问题，且端口**同时是发现域**，
> 配置入口等于半个 `domain_id`，与上段的 v1 单域裁决冲突。详见 [线格式 §8.1](api/wire-format.md)。

**两阶段**（借鉴 DDS）：

1. 阶段一：节点存在性（轻量心跳 + 地址）
2. **阶段二：端点能力**（事件驱动，单播）——节点上报自己**注册了哪些句柄**，供远端 `connect` 使用。
   上报的 `addr` 是**通告值**（通配监听地址 / 端口 0 已替换为可拨号值）；`connect_node` 的「`node_id` + 端点名 → 地址」解析规则见 [C ABI §5.2a](api/c-abi.md) 与 [FR-8.12](requirements.md)（2026-11-04，N-05）。

**seed 的 bootstrap 与稳态（2026-11-18 定，N-60）**：[线格式 §8.1](api/wire-format.md) 有完整规则，此处只记结构：

| 阶段 | 怎么找对端的单播端口 | 依据 |
|---|---|---|
| **稳态** | 读对端 `BEACON` 的**来源端口**（`BEACON` 只从单播 socket 发出，故 = 对端单播端口） | 线格式 §8 规则 9（N-67；2026-11-24 顺延） |
| **bootstrap** | 向 `host:23101..23200` **逐端口发 `CAP_Q`**（100 个 16 B 包），收到 `CAP_A` 后记录源端口并转入稳态 | 线格式 §8.1 的 7 条规则 |
| **重扫** | seed 派生的节点全过期后，按租约周期再来一轮 | 同上 |

> **为什么必须扫描**：单播端口由接收方从 `23101..23200` 取第一个可用（同机多 Runtime 各自不同、重启可能变化），
> 而 seed 是静态字符串——静态值无法表达动态端口。而「禁掉单播段的复用」是必需的（D-4 的端口块与
> 「单播 socket 不设 `SO_REUSEADDR`」），否则同机多 Runtime 会互相吞包。
> **代价**：`100 × seed 数` 个包的首扫（seed ≤ 16 时 ≤ 100 ms）；严格单向（配置方才能发现被配方）。
> **双 socket（N-67）**：组播 socket（绑 `23100`）**只收不发**；`BEACON` 一律从单播 socket（`23101..23200`）发出，
> 发往组地址或对端单播端口。稳态寻址记录的是**来源端口**——若让 `BEACON` 从组播 socket 发出，来源端口会是 `23100`，
> 而它不在单播池内，稳态 `CAP_Q` 将全部落空。

**三件套 + 一档**：

| 机制 | 用途 | 节点规模 |
|---|---|---|
| 组播信标 | 默认 | < 20 |
| 单播 seed 列表 | 组播不可用 / 跨网段兜底 | < 200 |
| **中心注册表（v2 评估项）** | 可配置的外部 discovery server | **≥ 200** |
| 本机注册表 | 同机进程 | 任意 |

> `inproc`（同一进程内的 Runtime 之间）**不进任何发现表**——它已经在同一地址空间里，没有「发现」可言。

> **20 节点是分水岭**（调研结论）。v1 **不提供**中心注册表，也不保留加载语义未定义的 `registry_plugin` 字段（D-11 / E-3：空操作字段会让调用方误以为生效）。v2 视需求引入，属新增入口而非 ABI 变更。

**必须做对**：出接口选择（`IP_MULTICAST_IF` / 接口索引）、源地址校验、幂等去重（元信息未变不触发事件）。

> **快照枚举**：除事件回调外，提供 `iocomm_discovery_snapshot_take/count/get/release` 四个函数，供晚加入者一次性获取当前节点表。

### 6.4 跨进程名表（FR-1.5 三态查询）

> **为什么是拒绝，而不是改名或接管**：与 ZeroMQ / nng 的「注册失败」、MQTT 的「会话接管」、mDNS 的「改名 + 持久化 + 告警」做过横向对照（Windows 命名管道作为「独占需显式声明」的旁证），结论见 [ADR-003](adr/ADR-003-endpoint-name-uniqueness.md)。

`iocomm_endpoint_name_state()` 要区分「空闲 / 本进程持有 / 他进程持有」，必须有**跨进程协调机制**：

| 平台 | 机制 |
|---|---|
| **Linux** | 以端点名派生一个**抽象命名空间 socket**（`@iocomm/<hash>`）。bind 成功 = 抢到；`EADDRINUSE` = 他进程持有。本进程自持的名字先查本地表。抽象命名空间**零残留**（进程死亡自动释放） |
| **Windows** | 默认 `Global\iocomm_<hash>`（`CreateMutexW` + `ERROR_ALREADY_EXISTS`，跨会话可见）；`Global\` 命名空间的 mutex **不需** `SeCreateGlobalPrivilege`（该特权只约束 Global 命名空间的 file mapping / symbolic link，2026-11-23 订正）；创建失败（权限 / 策略异常）时回退 `Local\iocomm_<hash>`（同会话可见，**同机跨会话的端点名唯一性不保证**），并在 `log_fn` 写 WARN。进程退出时内核自动回收句柄 |
| **本机 IPC（unix/pipe）** | 复用同一套名字锁。Unix socket **优先 abstract namespace（`@iocomm/<hash>`，零残留）**；需 pathname 时落**每用户目录** `$XDG_RUNTIME_DIR/iocomm/`（无该变量回退 `$HOME/.iocomm/`），**不用 `/run`**（系统级、需 root、与每用户口径冲突）；Windows 用命名管道。见 [平台支持 §3.2](platform-support.md)（2026-12-01，N-101：与 `platform-support.md` 统一，此前写 `/run/iocomm/` 与 abstract namespace 两处不一） |

**规则**：
- **所有具名端点都做跨进程唯一性检查**，**与传输后端无关**——inproc 端点同样参与（inproc 的「跨进程隔离」只针对它自己的 `listen_addr`，见 [FR-3.6](requirements.md)）。
- **注册判定（fail-fast，唯一口径）**：
  | 情形 | `endpoint_create` 结果 | 是否注册 |
  |---|---|---|
  | 首次注册 | `OK` | 是 |
  | 他进程已持有同名 | **`CONFLICT`** | **否**（不自动改名） |
  | 本进程已持有同名 | `ALREADY_EXISTS` | 否 |
  - 跨进程同名**一律拒绝**：端点名是远端寻址身份（`connect_node` 按 `name` 精确匹配，见 [C ABI §5.2a](api/c-abi.md)），若自动改名为 `<name>#<pid>`，远端无法预测该身份，`connect_node` 可能连到错误进程。与 [FR-1.4](requirements.md)（P0「重名注册被拒绝」）一致；见 [§6 演进记录](requirements.md#6-需求演进记录) 2026-11-04。
  - 没有「单实例 / 可多实例」的开关——所有端点名都按上表处理。
- 名字 → 锁的映射用**稳定哈希**（同一名字在同一机器上恒定）。
- **残留处理**：Linux 抽象命名空间与 Windows 命名对象都由内核在进程退出时回收，**不需要手工清理**；pathname socket 的残留清理见 [平台支持 §3.2](platform-support.md)。
- 判定结果不是原子的：`name_state()` 查询与随后 `create()` 之间存在 TOCTOU 窗口。**`create()` 的返回值才是权威**，`name_state()` 仅用于**注册前探测**与诊断/友好提示（三态：`FREE` / `HELD_BY_SELF` / `HELD_BY_OTHER`）。

### 6.4b 本机注册表（`publish_local`，FR-2.6）

> 2026-11-04 定（N-13）。§6.4 的名字锁只能回答「这个名字是否被占」，**承载不了端点能力表与上下线事件**，
> 因此本机发现需要独立机制。

**机制：每 Runtime 一个单元文件（unit file）+ 原子 rename**

| 项 | 规则 |
|---|---|
| 目录 | **本机固定的每用户目录**（**不是** `state_dir`）：Linux `$XDG_RUNTIME_DIR/iocomm/local/`，无该变量时 `$HOME/.iocomm/local/`；Windows `%LOCALAPPDATA%\iocomm\local\`。所有 Runtime 共用这一个目录——"互相发现"与"`state_dir` 各自独立"（[§5.1b](#51b-节点身份nodeid) 要求每个 Runtime 用自己的 `state_dir`）本来就不该绑在一起 |
| 文件名 | `<node_id>-<pid>.bin`（十六进制）。**不用 `process_epoch`**——它是 v1.1 的扩展（FR-9.3），v1 的任何 C 结构体里都没有；`pid` 在进程存活期内唯一，进程退出后的残留由租约清理。**同进程内两个 Runtime 被显式配成同一 `node_id`** 属配置错误：`runtime_create` 时查本进程已存活 Runtime 的 `node_id`，重复 → 返回 **`CONFLICT`**（与「跨进程共用 `state_dir`」由 §5.1b 属主标记检出返回 `CONFLICT` 同一类码；2026-12-01，N-100 由「后写者覆盖、库不检测」改为 fail-fast） |
| 内容 | **与 `BEACON` 的报文体同构**（[线格式 §8](api/wire-format.md)）：节点自述 TLV（`NODE_ID` / `NODE_NAME` / `WIRE_VERSION` / `LEASE_MS`）+ `ENDPOINTS` 条目（`name` + `transport` + **通告 `addr`**，取值规则与网络发现完全一致，见 [线格式 §8 规则 10](api/wire-format.md)）。**`NODE_NAME` 因此有明确来源**——就是 `runtime_config.node_name`，与组播路径的 `iocomm_node_info.name` 取值规则相同；不引入第二套格式 |
| 写入 | **整文件重写 + rename 原子替换**（读者永远看不到半个文件）。触发点：端点创建 / 销毁 / 地址变化、以及**每个发现心跳周期**（刷新 mtime） |
| 读取 | **每个发现心跳周期**扫描目录（不只启动时）：把每个**非本 Runtime** 的单元文件按 `BEACON` 的解析规则组装成**一条 `iocomm_node_info`**（`name` 取 `NODE_NAME` tag，`endpoints` 取 `ENDPOINTS` tag），并入同一节点表（与组播 / seed 的结果走同一条合并路径，`JOINED` / `UPDATED` / `LEFT` 语义不变）。**读取侧三道校验**：① 文件 ≤ `max_message_size`（防损坏或被恶意放大），超限视为无效并删除；② 文件内的 `NODE_ID` 必须与文件名中的 `<node_id>` 一致，不一致视为无效；③ **`NODE_ID` 相同的另一个单元文件**（**跨进程**显式 `node_id` 重复——不同 `pid` → 文件名为 `<node_id>-<pid>.bin` 不同）→ 只保留 **mtime 较新**的那条，并在 `log_fn` 写一条 WARN（否则 `connect_node` 按 `node_id` 查找会歧义）。**注（2026-12-01，N-100）**：**同进程**重复 `node_id` 已在 `runtime_create` 阶段以 `CONFLICT` 拒绝（见上方文件名行），到不了本校验，故 ③ 只剩「跨进程」这一触发来源 |
| 崩溃清理 | 进程 `kill -9` 后文件残留：**按 `lease_ms`（默认 6000 ms）判陈旧**——mtime 超过租约的文件被视作 `LEFT` 并删除（只由 `node_id` 最小的存活 Runtime 执行删除，避免多进程同时删同一文件的竞争；删失败无害）。与网络节点的租约语义同口径，不引入新概念 |
| 停止 | `discovery_stop` 删除本 Runtime 的单元文件（等价一次 `LEFT`） |
| 可见性 | **同一用户下的全部 Runtime 互相可见**，与各自的 `state_dir` 无关。跨用户不可见（目录在每用户命名空间内）——这与内核对命名管道的默认隔离同量级 |
| 前置条件 | 目录**可写**。目录创建 / 首次写失败 → `discovery_start` 返回 `INTERNAL`。**与 `state_dir` 无关**：显式 `node_id` 且 `state_dir == NULL` 的 Runtime 同样可以 `publish_local` |

**`discovery_start` 是不是前置条件：不是，但发布在它之后才开始**

- `publish_local = 1` 的端点可以**先于** `discovery_start` 创建。`endpoint_create` **不因此失败**，也**不静默丢失**：
  发布状态由 `discovery_start` 时**扫描现有端点**补齐（此后端点增删实时写文件）。
- 理由：启动顺序天然是「创建 Runtime → 创建端点 → 启动发现」，强制 `discovery_start` 在前会让最常见的顺序报错；
  而「本机发现」在 `discovery_start` 之前**本来就不存在**（没有发现就没有快照、没有事件），延迟发布于语义无损。
- `discovery_stop` 之后新建的 `publish_local` 端点同样只是「未发布」，直到下次 `discovery_start`。

**为什么是文件而不是共享内存段 / 命名对象**：

- 共享内存段需要跨进程的**生命周期与并发写**协调（谁是 owner、崩溃后谁回收、读者如何避免撕裂），
  而单元文件用 **rename 原子替换**把并发写问题直接消掉，生命周期由 mtime 租约兜底。
- 同机进程数是**十几到几十**量级（<200 的 seed 档位），每周期读几十个小文件的开销可忽略；
  发现本身已按 `heartbeat_ms`（默认 2000 ms）轮询，不需要额外引入 `inotify` / `ReadDirectoryChangesW` 两套平台事件 API。
- 失败面收敛：唯一的外部依赖是**单元文件目录可写**（`$XDG_RUNTIME_DIR/iocomm/local/` 等），
  与 `state_dir`（自动 `node_id` 的持久化目录）**互不依赖**——纯显式 `node_id` 部署同样能用本机发现。

**失败处理（不做静默空操作）**：

- `discovery_start` 无法创建目录 / 写入单元文件 → **返回 `INTERNAL`**（`message` 指明目录），发现不启动。
- `discovery_start` **之后**的写入失败（磁盘满等）→ `log_fn` 的 **ERROR** 级记录，并**继续尝试下一次心跳写**
  （瞬时失败可自愈）；此时持久失败会让本机对端看到该 Runtime 在 `lease_ms` 后 `LEFT`——这是可观测的正确降级。
- `publish_local = 0` 的端点**不进入**单元文件（本机对端也看不到它）——与网络中「不参与发现」一致。

### 6.5 时间

| 用途 | 时钟 |
|---|---|
| 超时 / 心跳 / RTT / 退避 | **单调时钟，且必须计入系统挂起时间**（见下方「为什么必须计挂起」） |
| 事件时间戳 / 日志 | 挂钟（附同步状态标志） |
| **结构体里供调用方算差值的时间戳**（`iocomm_peer_status.last_rx_ns` / `last_heartbeat_ns`、`iocomm_mon_record.ts_mono_ns`） | **同一种单调时钟原值**（系统级，**不归一化到 Runtime / 进程创建时刻**）——见 §6.5a |

**选用的具体时钟（2026-11-10 定）**：

| 平台 | API | 计挂起 | 跨进程可比 | 原点 |
|---|---|---|---|---|
| Linux | **`clock_gettime(CLOCK_BOOTTIME)`** | ✅ | ✅（system-wide） | 系统 boot |
| Windows | **`QueryPerformanceCounter`** | ✅ | ✅（本机两进程实测成立；MS Learn 亦明确「consistent across all processors in multi-core and multi-processor systems, even when measured on different threads or processes」，例外仅限 Pre-Windows Vista） | 系统 boot |

**为什么不直接写「单调时钟（`steady_clock` 语义）」**：这个措辞**不够**，因为它没排除「不计挂起」的实现，而这恰恰是默认行为。

**为什么必须计挂起**：

| 场景 | 计挂起的时钟 | 不计挂起的时钟 |
|---|---|---|
| 机器休眠 1 小时后恢复 | `now - last_rx` ≈ 1 小时 → **心跳超时、断开、重连** ✅ | `now - last_rx` ≈ 几秒 → **误判连接仍活着** ❌ |

休眠期间网络早已中断（对端可能已死，交换机老化表项）。**不计挂起 = 半开连接检测失效，连接会僵住。**

**两个平台的默认实现恰好相反，这是本项最危险的地方**：

- Linux `CLOCK_MONOTONIC` **不计**挂起；`CLOCK_BOOTTIME` 才计（`clock_gettime(2)` 原文：`CLOCK_BOOTTIME` "is identical to CLOCK_MONOTONIC, except that it also includes any time that the system is suspended"）。
- Windows `QueryPerformanceCounter` **计**挂起（2026-11-10 本机实测：QPC 与 `QueryUnbiasedInterruptTime` 相差 4940 秒，与事件日志记录的累计睡眠 83.6 分钟吻合）。

**因此不能直接用 Rust 的 `std::time::Instant`**：它在 Linux 上落 `CLOCK_MONOTONIC`（不计挂起）、在 Windows 上落 QPC（计挂起），**跨平台语义不一致**（`std` 文档明言「it is also not specified whether system suspends count as elapsed time or not. The behavior varies across platforms and Rust versions」）。库的 `Clock` trait（见 §5）必须在各平台绑到上表所列 API，**不得实现为 `Instant::now()` 的薄包装**。

> **与 Rust `Instant` 的另一处差异**：`Instant` 是 opaque 的（`std` 文档：「There is no method to get "the number of seconds" from an instant」），且 Windows 实现额外加了 `u64::MAX/4` 的固定偏移。而 `peer_status.last_rx_ns` 要暴露**可供调用方同源比较**的绝对值，故必须走平台 API 取原值。

### 6.5a 单调时间戳的**原点**——为什么不归一化到 Runtime / 进程创建时刻

> **术语澄清**：本节讨论的是「单调时钟的零点选在哪」，与分布式系统里的**向量时钟**（Lamport / vector clock，用于 happened-before 排序）**无关**——本库不提供跨节点因果序。

同一台机器上，`last_rx_ns` 有三个候选原点：

| | A. Runtime 创建时刻 | B. 进程启动时刻 | **C. 系统单调钟原值** |
|---|---|---|---|
| 调用方能否算出「多久以前」 | ❌ 拿不到 Runtime 的零点 | ❌ 拿不到进程启动时刻 | ✅ 调同一平台 API 即同源 |
| 多个 Runtime 并存（AC-80 允许） | 每 Runtime 一套零点，**不可互比** | 同进程一致 | ✅ 全一致 |
| 同机跨进程 | ❌ | ❌ | ✅ |
| 实现复杂度 | 每个 Runtime 存 epoch + 每次减法 | 全局存一次 epoch + 每次减法 | **零**（直接转纳秒） |

**决定性的是第一行**：归一化后调用方**永远拿不到那个零点**，于是 `last_rx_ns` 只剩「A < B 表示 A 更早」一种用法——而这正是同一份 dump 里 `last_rx_age_ms` 已经直接给出的信息。**字段本身会变成冗余。**

因此选 **C**。这也让 `peer_status.last_*_ns` 与 `mon_record.ts_mono_ns` **共享同一零点**，同一份诊断输出里不会出现两套不可比的单调值。

**排序以序号为权威，不以时间戳为权威**（跨机挂钟不可信）。

> **`clock_synced` 在 v1 恒为 0**（2026-11-04，N-11）：本库不提供时间同步——PTP / NTP 不在范围，
> 平台对 PTP 硬件时间戳的支持本身也在 [platform-support.md](platform-support.md) §7 的**待核实**清单里。
> 该标志与线格式 `CLOCK_SYNCED` tag **保留但恒发 0**（而不是删除）：`iocomm_message` 是库写出的
> 公开结构体，删字段要动 ABI 布局；而保留的成本只是一个恒 0 字节。线格式侧两种做法都合法
> （删 tag 后再在 v2 追加同号也符合「只追加」规则），此处置与 ABI 对齐，避免两处不一致。
> 调用方**必须**按 0 处理——「两端时间可比」在 v1 永远不成立。

---

## 7. 可测试性设计（反向约束接口）

这些不是测试技巧，而是**接口要求**：

| # | 要求 | 接口表现 |
|---|---|---|
| T1 | 事件循环可手动驱动 | `iocomm_runtime_run_once()` / `iocomm_runtime_run_for()`（**没有 `run_until`**，D-10） |
| T2 | 时间可注入 | 所有超时经 `Clock` trait；内核零处直接读时钟。**`Clock` 的注入须能模拟「时间跳跃」**——测试「休眠恢复后心跳超时触发」要求假时钟能一次前进 N 分钟（对应生产环境的计挂起单调钟，见 §6.5） |
| T3 | 传输可替换 | `Transport` trait；`FakeTransport` 做测试；`inproc` 让 M1 不碰 socket 也能验完整个模型 |
| T4 | 端口可协商 | `listen(0)` 后 `local_port()` 可读 |
| T5 | 线程归属可校验 | 调试构建下检查归属线程，违反返回错误 |
| T6 | 定时器可枚举 | **v1 不提供公开入口**（D-10：C ABI 无此函数）；测试用 `FakeClock` 推进行为断言 |
| T7 | 故障可注入 | 丢包 / 乱序 / 重复 / 分配失败 |
| T8 | 指标可读 | 从**公开** API 读，不做后门 |
| T9 | 无内部线程模式 | 与托管模式共享实现 |
| **T10** | **测试接缝清单（2026-11-24 补，N-86）** | 验收项依赖的进程内外观测手段，**须在 M0 建骨架时就位**：① **子进程探针**——崩溃 / 异常退出类断言（AC-E2 / AC-24）用「子进程跑 + 判退出码 ≠ 0」，不靠同进程 `catch`；② **线程数枚举**（AC-83）——Windows `GetProcessInformation` / Linux `/proc/self/task` 计数，只在测试构建暴露；③ **进程外 fd / RSS 采样**（AC-E3 / AC-E5）——`/proc/self/fd` + RSS、Windows `GetProcessMemoryInfo` / 句柄计数；④ **假时钟注入点**（T2）——全部超时经 `Clock` trait；⑤ **`FakeTransport` / 发现层注入口**（AC-90 / AC-92 / AC-133 / AC-135 / AC-136 / AC-137）——帧字节注入不经真实 socket；发现报文注入另需**可独立控制 `LEASE_MS` 上报值**与**可构造超长 `node_name`** 的测试配置钩子。这些**不是公开 ABI**，是测试基建；缺失任何一项都会让对应 AC 不可执行 |

---

## 8. 错误模型

```rust
// 内部名 → ABI 值映射。**`C ABI §3` 是唯一权威**，此处必须逐值对齐。
enum ErrorCode {
    Ok              = 0,
    InvalidArgument = 1,
    NotFound        = 2,
    AlreadyExists   = 3,
    Conflict        = 4,   // 端点名被其他进程占用
    StaleHandle     = 5,
    WouldDeadlock   = 6,
    NotSupported    = 7,
    InvalidState    = 8,
    Timeout         = 10,
    WouldBlock      = 11,
    Closed          = 12,
    Disconnected    = 13,
    Cancelled       = 14,
    NoReceiver      = 15,
    ResourceExhausted = 20,
    TooLarge        = 21,
    Internal        = 100,
}
```

- **超时是正常结果，不是错误**（独立码）。
- 运行期通信错误走返回码；构造/配置错误也走返回码（**C ABI 不抛异常**）。
- 错误码是 ABI 的一部分：**只追加，不改值**。

---

## 9. 已决问题（原未决项的处理）

下表八项（Q1–Q8）是历次收口累积的已决问题，在 API 冻结前必须定，否则会造成「先冻结接口、后讨论」的倒挂：

| # | 原问题 | 处理 |
|---|---|---|
| Q1 | 拉取式 `recv` 与推送式 `subscribe` 是否并存 | **并存，但同一接收对象上互斥**（C ABI §6.4） |
| Q2 | 零拷贝的借用期形态 | **v1 不提供**：`send_async` 立即拷贝入队。零拷贝留到 v2 作为 `loan` API |
| Q3 | 是否兼容 mDNS | **v1 不做**；作为独立 discovery 插件后置 |
| Q4 | 控制面是否独立通道 | **v1 不独立**；控制面与数据面共用按端点的队列。v2 视需要再分 |
| Q5 | 是否提供 per-message 路由键（`key`） | **v1 删除**（ADR-002）。控制用端点名；v2 若需过滤，走接收侧层级过滤 |
| Q6 | 溢出策略按「投递类别」还是按端点 | **按端点**（ADR-002）。三类业务用三个端点表达；删 `delivery_class` 三档 |
| Q7 | `accept` 的所有权模型 | **借用 + 持有动作三选一**：`conn_retain`（唯一显式）/ `conn_subscribe`（隐式）/ **端点级订阅（`iocomm_subscribe(ep)` / `endpoint_recv(ep)`，2026-11-03 增补）**；「发完即关」用 `CLOSE_AFTER`（**不是持有**）（ADR-002）。不用「四选一接管」，也不用返回值枚举 |
| Q8 | 审计是否给独立句柄 / 环 | **不**。创建期不可变的 `audit_fn` 回调 sink；计数并入 `stats.audit_events`（ADR-002） |

> **控制面落点**：`iocomm_runtime_start/stop/reconfigure/drain` 已在 C ABI §4 定义。

---

## 10. 实施顺序、里程碑与工作量

### 10.1 里程碑（每个里程碑都有可验收产出）

| # | 里程碑 | 产出 | 验收 |
|---|---|---|---|
| **M0** | 骨架 | C ABI 头（C99 可编译）+ crate 划分 + CI 三平台构建 | AC-P1 / AC-P5 / AC-18 / AC-24 / AC-35 / AC-95 / **AC-E7** / **AC-127**（输出结构体布局冻结基线，M0 门禁——见 requirements §AC-127 归属注） |
| **M1** | inproc 闭环 | 句柄表（**Runtime 标签 + 代际 + 索引**，§5.1）+ Runtime + 端点/连接模型 + **跨进程名字表（§6.4）** + **端点名格式/长度校验（§c-abi 5.1a）** + **手动驱动语义（`run_once` / `run_for`）** + `inproc` 传输（FR-3.5–3.12） | AC-4 / AC-11 / AC-25 / AC-32 / AC-33 / AC-36 / AC-40 / AC-80 / AC-81 / AC-82 / AC-83 / AC-84 / AC-89 / AC-100 / AC-102 / **AC-108** / **AC-109** / **AC-111** / **AC-114** / **AC-115** / **AC-116** / **AC-120** / **AC-129** / **AC-138** |
| **M2** | TCP + 双向 | tcp 传输 + accept + connect + send/recv/subscribe + 异步排队超时 + **[线格式](api/wire-format.md)（HELLO 握手 · ERROR 帧 · 尺寸协商）** + **端点级套接字参数（`TCP_NODELAY` / backlog）** | AC-1 / AC-2 / AC-10 / AC-29 / AC-30 / AC-31 / AC-33b / **AC-33c** / AC-39 / AC-73 / AC-74 / AC-75 / AC-76 / AC-77 / AC-78 / AC-90 / AC-92 / AC-99 / AC-103 / AC-104 / **AC-106** / **AC-110** / **AC-112** / **AC-113** / **AC-117 / AC-118 / AC-119** / **AC-122** / **AC-135** |
| **M3** | 状态与监控 | 心跳 + 条件集 + 指标 + 诊断（JSON 结构见 AC-94）+ **消息监控（信封级）** + **自动重连语义** | AC-3 / AC-5 / AC-6 / AC-12 / AC-13 / AC-15 / AC-20 / AC-27 / AC-28 / AC-37 / AC-41 / AC-42 / AC-43 / AC-44 / AC-45 / AC-53 / AC-55 / AC-57 / AC-59 / AC-64 / AC-68 / AC-71 / AC-72 / AC-86 / AC-91 / AC-94 / AC-101 / **AC-105** / **AC-121** / **AC-123** / **AC-124** / **AC-125** / **AC-126** / **AC-132** |
| **M4** | 发现 | 组播 + 单播 seed + 节点身份 + 阶段二端点能力 + **[发现线格式](api/wire-format.md#8-发现报文阶段一--阶段二)** + **`connect_node` 地址解析** | AC-7 / AC-9 / AC-14 / AC-16 / AC-21 / AC-22 / AC-23 / AC-34 / AC-38 / AC-79 / AC-85 / AC-87 / AC-93 / **AC-107** / **AC-131** / **AC-128** / **AC-133** / **AC-134** / **AC-136** / **AC-137** / **AC-139** |
| **M5** | 本机 IPC | Linux unix socket + Windows 命名管道 | AC-P3 / AC-8 / AC-17 / AC-19 / AC-26 / AC-88 / **AC-33d** / **AC-130** |
| **M6** | 平台与加固 | 麒麟/UOS 实机 + glibc 2.17 基线 + soak | AC-P1 / AC-P2 / AC-P3 / AC-P4 / AC-P5 / AC-E1 / AC-E2 / AC-E3 / AC-E4 / AC-E5 / AC-E6 |
| **M7** | **v1.1** 载荷捕获与审计 | arena / 限速 / 双 TTL / dump / 审计 sink 回调（`audit_fn`）/ SLOW / **UDP 传输** / 错误环（FR-5.5b）/ `process_epoch`（FR-9.3） | AC-46 / AC-47 / AC-48 / AC-49 / AC-50 / AC-51 / AC-52 / AC-54 / AC-56 / AC-60 / AC-61 / AC-62 / AC-63 / AC-65 / AC-67 / AC-69 / AC-58 / AC-70 / AC-71b / AC-96 / AC-97 / AC-98 |

> **M1 的关闭类 AC 按 inproc 观测口径验收**（2026-11-13）：M1 只实现 inproc，而 inproc 无 FIN / RST（见 c-abi §5.1b）。因此 **AC-33 / AC-114** 在 M1 上以「对端观测到断开通知驱动的 `connected = FALSE`」断言，**不**断言 FIN / RST。二者的 **tcp-FIN 观测**（连接被自动收回 / 无消费者端点 → FIN 而非 RST）由 **AC-33c** 在 **M2** 验收（AC-33b 测的是「回调内显式 `conn_destroy`」，触发路径不同，不能顶替）。

### 10.2 关键路径

```
M0 ──► M1 ──► M2 ──┬──► M3
                   └──► M4
                          └──► M5 ──► M6
```

**M2 是关键路径的瓶颈**：同时依赖「连接/端点模型」与「传输抽象」，任何一处返工都会顺延 M3–M6。

### 10.3 SPIKE（先于实现，用于消除不确定性）

| Spike | 目的 | 判据 | 失败则 |
|---|---|---|---|
| **S1 工具链** | x86_64 / aarch64 / WS2016 上编出 C ABI 的 staticlib + cdylib | 三平台跑通最小 TCP echo | 重评语言（ADR-001 翻转条件） |
| **S2 Windows 命名管道** | 验证 `mio::windows::NamedPipe` 的**实际行为**（IOCP→就绪转换、接入同一 `Poll`、字节模式；**不是**「模块是否存在」，存在性已核实——首选）或自研 overlapped IO（备选） | ① 能完成 pipe 收发并接入同一 loop；② **同一端点上 ≥2 个并发客户端**（`mio` 的 `NamedPipe::new` 写死 `FILE_FLAG_FIRST_PIPE_INSTANCE`，单实例名放不下第二个客户端——**②不过即判 mio 不可直接使用**，见[平台支持 §2.3](platform-support.md)） | 若①通过②不过：按「每连接唯一管道名 + 名字交换」或自研方案重估；两者均不可行才回退 loopback TCP（约 2× 延迟） |
| **S3 发现** | 组播/多网卡/单播兜底 | 1 s 内发现、无假阳性、切网卡能恢复 | 单播 seed 成为默认路径 |

### 10.4 工作量估算（人日，1 名熟悉 Rust 的工程师）

| 模块 | 估算 | 说明 |
|---|---|---|
| C ABI 层 + 版本协商 + 测试 | 8–12 | 含坏对端矩阵 |
| core（loop / 计时器 / 句柄表 / 缓冲） | 15–25 | mio 之上自研 |
| 端点 / 连接 / 会话状态机 | 20–30 | 含 accept、重连、条件集 |
| transport: inproc | 2–3 | 进程内名字表 + 队列投递；**复用消息抽象，不走线格式**（[线格式 §7](api/wire-format.md)） |
| **跨进程名字表（§6.4）** | **3–5** | Linux 抽象 socket / Windows 命名对象；归 M1 |
| transport: tcp | 8–12 | |
| transport: unix socket | 4–6 | |
| **transport: Windows 命名管道** | **2–5**（若 mio 可用）/ **10–18**（自研） | 风险项，S2 先验证 |
| discovery（组播 + seed + 节点身份） | 12–20 | |
| monitor（心跳 / 指标 / 诊断 / 环境指纹） | 7–12 | |
| **消息监控（信封级 P0）** | **4–6** | 环形缓冲 + 丢弃事件 + 隔离 |
| **载荷捕获（P1）** | **5–8** | arena / 限速 / 双 TTL / dump 格式 |
| **审计 sink（P1）** | **1–2** | `audit_fn` 回调 + 事件产生点（无环、无句柄） |
| **SLOW / 采样 / direction（P1）** | **1–2** | 配对表 + 采样 |
| 测试基建（fake clock / fake transport / 探针） | 8–12 | |
| 平台验证（麒麟 / UOS / WS2016 / ARM64） | 15–25 | |
| 小计：**v1（M0–M6）** | **108–173** | **已含**上表「transport: Windows 命名管道」的 2–5（mio 方案）；不含下一行「v1.1（M7）」列出的各项 |
| 小计：**v1.1（M7）** | **17–26** | 载荷捕获 5–8 + 审计 1–2 + SLOW/采样 1–2 + **UDP 4–6 + 错误环 2–3 + `process_epoch` 2–3 + 其余 2** |
| **合计（mio 提供命名管道）** | **125–199** | 不含 soak 与认证 |
| **合计（自研命名管道）** | **133–212** | 同上 |
| **小计：v1（自研命名管道）** | **116–186** | |

> 估算为**工程判断**，非实测。S1/S2 Spike 完成后应据此修正。
> **2026-11-24 已计入一项结构调整（S2 前置证据，不改变区间）：** `mio` 的 `NamedPipe::new` 写死 `FILE_FLAG_FIRST_PIPE_INSTANCE`，
> 无法直接用单个管道名服务多个客户端（[平台支持 §2.3](platform-support.md)）。若 S2 的「≥2 并发客户端」判据不过，
> 本表的「自研命名管道」区间（10–18 人日）即为该模块的落点；无需另设新行。
