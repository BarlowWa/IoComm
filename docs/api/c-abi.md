# IoComm C ABI 契约

> 状态：设计阶段 ｜ 相关：[架构](../architecture.md) · [需求](../requirements.md)
>
> **这份头文件的规则一旦发布就不能随意更改。** 它是跨语言、跨编译器、跨架构的唯一稳定边界。

---

## 1. 总原则

| 原则 | 说明 |
|---|---|
| **只用 C 类型** | 不出现 Rust 类型、C++ 类型、STL、异常 |
| **C99 可编译** | 头文件必须能被纯 C 编译器编译（CI 守卫） |
| **不透明整数句柄** | 所有对象（Runtime / 端点 / 连接 / 订阅 / 快照 / 监控者，共六类）都是 `uint64_t`；**每个 Runtime 一张句柄表，六类对象在该表内共用表结构**，跨 Runtime 的句柄一律拒绝（见 §2 编码、§6.0）；**Runtime 是表的主人，不占 `max_handles`**（名额只计五类对象句柄，见 §6.0）。**C ABI 中不出现任何 `void*` 型对象** |
| **定宽整数** | `int32_t` / `uint64_t`；**禁止** `long` / `size_t` / `bool` 上 ABI |
| **枚举只提供符号名** | C 枚举的底层宽度是**实现定义**的（MSVC/GCC 默认 4 字节，`-fshort-enums` 下可变），不能上 ABI。**公开结构体字段与函数出参/入参一律用定宽整数承载枚举值**（`uint8_t` / `uint32_t` / `int32_t`），枚举类型本身只用于定义常量名。0 一律保留为「默认 / 保持当前值」（见 §5.0、§6.1） |
| **版本协商** | 结构体首字段 `size` + 版本号；**输入**结构体只允许尾部追加；**输出**结构体布局冻结（§2 末注、§10） |
| **无 panic 穿越** | 所有入口 `catch_unwind`，转成错误码 |
| **谁分配谁释放** | 跨边界一律走库提供的 release 函数或 allocator 回调 |
| **显式长度** | 字符串与二进制都是 `(ptr, len)`，不依赖 NUL |

---

## 2. 基础类型

```c
#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ICOMM_ABI_MAJOR 1
#define ICOMM_ABI_MINOR 0

/* 所有句柄的统一编码（2026-11-24 裁决，N-68）：
 *   高 32 位：代际（从 1 起）
 *   中  8 位：Runtime 标签（由进程级计数器分配，从 1 起；每进程至多 255 个 Runtime）
 *   低 24 位：索引（从 1 起，0 保留为无效句柄）
 * 三段的 0 都是保留值，故任何合法句柄都非 0。
 * 标签的作用：把 A 的句柄传给 B 时**必然**返回 STALE_HANDLE，而不是命中 B 同号对象。
 * 库在每次查找时校验 种类 → Runtime 标签 → 代际，任一不符即 STALE_HANDLE（架构 §5.1）。 */
typedef uint64_t iocomm_handle_t;

typedef iocomm_handle_t iocomm_runtime_t;     /* Runtime */
typedef iocomm_handle_t iocomm_endpoint_t;    /* 本地端点（监听 / 具名） */
typedef iocomm_handle_t iocomm_conn_t;        /* 连接（入站或出站，双向） */
typedef iocomm_handle_t iocomm_subscription_t;/* 订阅 */
typedef iocomm_handle_t iocomm_snapshot_t;    /* 发现快照 */
typedef iocomm_handle_t iocomm_monitor_t;     /* 消息监控者 */
/* 审计没有句柄：v1.1 用创建期固定的 audit_fn 回调（见 §9.5，ADR-002）。 */

/* 前向声明（§5.2 / §9 的签名先用到 §8 的类型）。
 * 正确写法：此处 `typedef struct X X;`，后面的**定义处只写 `struct X { ... };`**
 * （不再带尾部 typedef）——否则 C99 `-pedantic-errors` 报 `redefinition of typedef`（已实测）。
 * 注意：`struct X;` + `typedef struct X X;` 与 `typedef struct X X;` + `typedef struct X {…} X;`
 * **两种写法都会报错**，唯一通过的是「typedef 一次 + struct 定义不带 typedef」。 */
typedef struct iocomm_peer_status iocomm_peer_status;
typedef struct iocomm_stats       iocomm_stats;
typedef struct iocomm_audit_record iocomm_audit_record;

/* 字节视图：库不拥有这块内存。 */
typedef struct iocomm_slice {
    const uint8_t* data;
    uint64_t       len;      /* u64 而非 size_t：避免 32/64 位差异 */
} iocomm_slice;

/* 版本 + 尺寸协商头。所有「调用方传给库」的公开结构体首字段必须是它。 */
typedef struct iocomm_abi_header {
    uint32_t size;              /* 生产者看到的 sizeof(该结构体) */
    uint32_t abi_major;
    uint32_t abi_minor;
    uint32_t reserved0;
    uint64_t features;          /* 我支持的能力位（可被对端忽略） */
    uint64_t features_required; /* 我要求对端必须懂的位（不满足则拒绝） */
} iocomm_abi_header;
```

> **首字段规则的例外**：**库写、调用方读**的输出结构体用裸 `uint32_t size` 开头即可（输入结构体必须用 `iocomm_abi_header`）。**3 个不带 `size`**（不是「例外于本规则」，而是**没有**该字段）：`iocomm_node_info`（首字段 `node_id`）、`iocomm_endpoint_info`（首字段 `name`）、`iocomm_discovery_event`（首字段 `kind`）。三者的出现位置：`node_info` / `endpoint_info` 在**发现快照数组**里，`node_info` **另以 `discovery_event.node` 的形式出现在回调里**；`discovery_event` 只在回调期间可见；三者都不单独做版本协商。**冻结清单是 10 个**（见下方末注），其中**以 `size` 开头 7 个、不带 `size` 3 个**——`iocomm_error` 虽以 `size` 开头（故 `size` 开头的输出结构体共 8 个），但**不在冻结清单内**（AC-127③ 豁免），不要把它数进 10（2026-11-24 补全，同日经两轮审查订正计数，mi1）。
> **调用方无需预置 `size`**——库无条件写完整结构体（见 §3.1）。该例外**仅限输出方向**；输入结构体必须用 `iocomm_abi_header`。
>
> **输出结构体一律冻结（2026-11-20 裁决，N-66 / B1·B2）**：**库写、调用方读**方向的结构体，
> 无论由调用方分配缓冲区（`iocomm_message` / `iocomm_peer_status` / `iocomm_stats` /
> `iocomm_monitor_stats` / `iocomm_mon_record` / `iocomm_node_info` / `iocomm_endpoint_info`）
> 还是仅在回调期间可见（`iocomm_peer_info` / `iocomm_discovery_event` / `iocomm_audit_record`），
> **首次发布后布局不得变化**——不追加、不重排、不删除字段，也不改变字段宽度。
> **唯一例外 `iocomm_error`**：它的 `message[256]` 固定，C 语义上不可能增长，且 `n_err` 等调用点按 `{0}` 零初始化后再传入
> （§3.1 规定库无条件写完整结构体）；把它列入静态冻结清单会与该既有用法冲突，故豁免（AC-127③）。
> **为什么**：输出结构体的 `size` 是库**事后**写入的，调用方在分配缓冲区时无法把「我只有这么多字节」告诉库；
> 若靠「尾部追加 + `abi_minor + 1`」扩展，新库会写越按旧头文件编译的宿主缓冲区——数组出参
> （`iocomm_monitor_poll`、`snapshot_get` 的 `endpoints[]`）还会因两侧 `sizeof` 不同而逐条错位，且不崩溃。
> 「由调用方分配缓冲区」的是上表 7 个；「仅在回调期间可见」的 3 个虽由库持有，也一并冻结——理由相同（旧宿主按旧布局读）。
> **需要新数据时新增入口**：`iocomm_stats_snapshot_v2` / `iocomm_monitor_poll_v2` 等，配新的输出结构体；
> 旧入口与旧结构体原样保留（可标记 deprecated，不得改布局）。发现侧新增字段同理走 `iocomm_node_info_v2`。
> **`abi_minor` 的尾部追加只适用于输入结构体**（`iocomm_abi_header` 前缀保证旧库只读已知前缀）；见 §10 版本动作表。
> **发布前窗口**：v1 尚未发布，输出结构体布局可在发布前一次性定型（含把 v1.1 能预见的字段一次加足），
> 不升 `abi_minor`——口径与 §10 的「发布前一次性布局调整」各段相同；**首次发布后**按本条冻结。

---

## 3. 错误

```c
typedef enum iocomm_error_code {
    ICOMM_OK = 0,

    /* 参数/状态 */
    ICOMM_ERR_INVALID_ARGUMENT  = 1,
    ICOMM_ERR_NOT_FOUND         = 2,
    ICOMM_ERR_ALREADY_EXISTS    = 3,
    ICOMM_ERR_CONFLICT          = 4,   /* 名字被其他进程占用 */
    ICOMM_ERR_STALE_HANDLE      = 5,
    ICOMM_ERR_WOULD_DEADLOCK    = 6,
    ICOMM_ERR_NOT_SUPPORTED     = 7,
    ICOMM_ERR_INVALID_STATE     = 8,

    /* 运行期（预期事件，不是异常） */
    ICOMM_ERR_TIMEOUT           = 10,
    ICOMM_ERR_WOULD_BLOCK       = 11,
    ICOMM_ERR_CLOSED            = 12,
    ICOMM_ERR_DISCONNECTED      = 13,
    ICOMM_ERR_CANCELLED         = 14,
    ICOMM_ERR_NO_RECEIVER       = 15,   /* 扇出时没有任何连接 */

    /* 资源 */
    ICOMM_ERR_RESOURCE_EXHAUSTED = 20,
    ICOMM_ERR_TOO_LARGE          = 21,

    /* 内部 */
    ICOMM_ERR_INTERNAL          = 100,
} iocomm_error_code;

/* 错误详情：固定缓冲，调用方无需释放。 */
typedef struct iocomm_error {
    uint32_t size;               /* 库写入 sizeof(iocomm_error)；调用方**无需预置**（见 §3.1） */
    int32_t  code;               /* iocomm_error_code */
    char     message[256];       /* UTF-8，NUL 结尾 */
} iocomm_error;

#define ICOMM_ERROR_INIT { 0, 0, {0} }   /* 全部置零即可；size 由库写 */

const char* iocomm_strerror(int32_t code);  /* 静态存储期，不要 free。
                                              * 未知 / 未定义的 code → 返回非 NULL 的静态串（如 "unknown error code"），
                                              * **绝不返回 NULL**（调用方无需判空；2026-11-24 补，mi5） */
```

**规则**：
- **本枚举是唯一权威**；`architecture.md` 中的 Rust `ErrorCode` 是内部名，必须逐值映射到本枚举。
- **超时是正常结果**，独立码，不折进「失败」。
- 错误码**只追加**，已有值永不改变。
- 错误详情走**出参**，不使用跨模块的 thread-local。
- **函数签名里的错误码一律用 `int32_t`**（返回值与 `iocomm_error.code` 都是），不用 `iocomm_error_code`——它是策略枚举（定宽承载，见 §1）。

### 3.1 错误出参的通用契约（**对全部 `iocomm_error* err` 参数生效**）

| 情形 | 行为 |
|---|---|
| 调用返回 `ICOMM_OK` | 对**以返回码判成败**的入口，`err` **不被写入**（调用方不应读取 `code` / `message`）——**但可用返回值区分成功的入口（`count` 族、`endpoint_name_state` 等「值本身可能是 0 / 与失败值同形」者）例外，见下方专条** |
| 调用返回非 `OK` | `err` **必然被完整填充**：`code` = 返回值、`message` = 非空且 NUL 结尾的 UTF-8（截断到 255 B）、`size` = 库写入的 `sizeof(iocomm_error)` |
| `err == NULL` | 允许。库**不写**任何内容，只返回错误码；调用方拿不到 `message` |
| `err != NULL` 但 `err->size < sizeof(iocomm_error)` | **不读取 `size`**（本结构体不做版本协商），按完整结构体写入 |
| 库捕获到 panic | 返回值 `ICOMM_ERR_INTERNAL`，`message` 含 `"panic"` 前缀 |

> **值的可判别性专条（2026-12-01，N-89）**：有一组入口的**返回值本身可能是合法值、且与失败值同形**——
> `iocomm_conn_count` / `iocomm_discovery_snapshot_count`（返回值 `0` 既是「空」也可是错误码位置），
> `iocomm_endpoint_name_state`（返回值 `0` = `ICOMM_NAME_FREE`，错误时同样给 `0`）。
> 对这类入口，**成功路径也必须使 `err.code` 成为确定值（`ICOMM_OK`）**——库在 OK 时写 `code = ICOMM_OK`
> （`size` 与 `message` 是否更新不限，调用方据 `code` 判断）。调用方据此**无需预置 `err`** 即可读 `err.code` 区分「合法值（含空）」与「出错」。
> （否则「读到未初始化的 `err`」是必然结果：调用方拿不到「成功」信号，只能读 `err`。）
> **`err == NULL` 时照常不写**（上行第三行不受影响）——此时调用方须改用「值 + 另一带 `err` 的探测入口」模式（见各函数注释）。

> **其余无功能性例外**（2026-11-05，N-38 复核）：上表「非 OK 必填 `err`」对本表全部 `iocomm_error*` 参数无一例外地生效。上条「值可判别性」只要求成功时 `code = ICOMM_OK` 这笔一个确定值，不减损任何一条既有规则（非 OK 仍必填 `message`/`size`）。
> 曾经考虑过让「端点级持有后的 `conn_recv`」返回 `TIMEOUT` 且不写 `err`，**已否决**——
> 那会给全库开一个先例，并迫使调用方同时检查返回值与 `err.code` 才能区分「真超时」与「路由在别处」。
> **现口径**：该情形返回 **`ICOMM_ERR_INVALID_STATE`**（与 §6.4「先 subscribe 再 recv」同码，`err` 照常填充），见 §5.2 与矩阵 `iocomm_conn_recv` 行。

> **凡带 `size` 的输出结构体都不做尺寸协商**：它们是库写、调用方读（§2 首字段规则的例外），
> 且（在冻结清单内的）布局冻结（§2 末注）。调用方**不必**预置 `size`；库无条件写完整结构体。
> **不带 `size` 的三个**（`node_info` / `endpoint_info` / `discovery_event`，见 §2）不存在协商问题。
> 因为布局不增长，`size` 只是信息性字段——调用方不得据此推断「库版本更新 ⇒ 有更多字段可读」。

### 3.2 错误码集合的书写规则

每个公开函数**必须**在其头文件注释中以 `@errors` 列出**全部可能返回码**（`ICOMM_OK` 除外），例如：

```c
 * @errors ICOMM_ERR_INVALID_ARGUMENT  ep == 0 / cfg 为 NULL / 端点名格式或长度非法（§5.1a）
 * @errors ICOMM_ERR_ALREADY_EXISTS    同进程已有同名端点
 * @errors ICOMM_ERR_CONFLICT          端点名已被他进程占用（不注册、不自动改名）
 * @errors ICOMM_ERR_RESOURCE_EXHAUSTED 句柄数已达 max_handles
```

- **未列入 `@errors` 的码视为实现缺陷**，由 AC-95 静态检查。

#### 3.2.1 函数族 × 错误码矩阵（**权威**，优先于逐函数注释）

**本表取代 §3.2 首段的「每个函数必须逐条 `@errors`」要求**——只需在头文件中注明
`/* @errors 见 c-abi.md §3.2.1 */`，无需逐函数重复。AC-95 检查的是：
**每个导出函数都能在本表中找到对应行**（按函数族匹配），且表中列出的码都在 `iocomm_error_code` 内定义。
**本表一律用全限定名**（`iocomm_` 前缀），不用简称——避免「`snapshot_get` 到底是哪个函数」的歧义。

| 函数族 | 可能的错误码（`OK` 除外） |
|---|---|
| `iocomm_runtime_create` | `INVALID_ARGUMENT`（`cfg` 为 NULL / `max_message_size > 1 GiB` 或 **< 56 B**（见 §6.0）/ `queue_budget_bytes` 或 `queue_total_bytes` 非 0 且 **< 1 KiB** / **`max_handles > 16777215`**（句柄索引 24 位，见 §6.0）/ 枚举非法 / **`node_id == 0`——当前实现（M1 骨架）尚未落自动派生，一律 `INVALID_ARGUMENT`**（契约终态：`state_dir` 为空/不可写或派生失败才是 `INVALID_ARGUMENT`，见 § 配置结构）、`CONFLICT`（**两种**：① `node_id == 0` 时 `state_dir` 的名字文件已被**另一存活进程**占用；② **同进程**已存活 Runtime 配成相同 `node_id`——**不论 `node_id` 是否显式**（含两个 `node_id == 0` 共用 `state_dir` 派生撞车）。均见 `runtime_config.node_id` 注释；②为 2026-12-02 N-116 补，与 N-100 fail-fast 裁决一致）、`RESOURCE_EXHAUSTED`（**本进程存活 Runtime 已达 255 个**，Runtime 标签耗尽，见架构 §5.1）、`NOT_SUPPORTED`（**`hdr.abi_major` 不符 / `hdr.features_required` 不满足**（§3.4 通用规则；2026-12-08 补登）/ **`driver_mode == OWNED`——当前实现（M1 骨架）尚无托管 IO 线程，返回 `NOT_SUPPORTED`**（owned 完整语义见 §4/§5；随 IO 线程子系统落地后移除本条，**属临时实现缺口、非契约变更**；2026-12-08 补登））、`INTERNAL` |
| `iocomm_runtime_start` | `STALE_HANDLE`、`INTERNAL`（Running 上重复调用幂等 `OK`）；**Stopped 下见下行**（`CLOSED`）。**无 `WOULD_DEADLOCK`、无 `TIMEOUT`、无 `WOULD_BLOCK`**——它不等待任何东西（manual 下只做状态迁移、不启动线程，见 §4） |
| `iocomm_runtime_drain` | `STALE_HANDLE`、`WOULD_BLOCK`（**manual 模式**下仍有在途操作，见下方注释）、`TIMEOUT`（**owned 模式**等满 `timeout_ms` 仍未收敛；此时**不保证已排空**）、`WOULD_DEADLOCK`（**`timeout_ms > 0` 且在 loop 线程或回调内**——owned 下它要等 IO 线程收敛，等待即自锁；`timeout_ms == 0` 不等待，**不返回此码**）、`INTERNAL`（Stopped 下合法） |
| `iocomm_runtime_stop` | `STALE_HANDLE`、`TIMEOUT`、`WOULD_DEADLOCK`（**loop 线程或回调内**且 `timeout_ms > 0`——它要等 IO 收敛，等待即自锁；`timeout_ms == 0` 不等待，**不返回此码**）、`INTERNAL`（Stopped 下幂等） |
| **Stopped 下的其余写操作**（**封闭列举**：`runtime_start` / `runtime_reconfigure` / `endpoint_create` / `connect` / `connect_node` / `connect_async` / `connect_node_async` / `subscribe` / `conn_subscribe` / `conn_condition_subscribe` / `endpoint_condition_subscribe` / `endpoint_accept` / `conn_retain` / `conn_send` / `endpoint_send` / `conn_send_async` / `endpoint_send_async` / `send_cancel` / `discovery_start` / `monitor_open` / `monitor_capture_set` / **`endpoint_set_overflow`**） | `CLOSED`（Runtime 已停止接受写；Stopped 不可重启，恢复需重建 Runtime；见 §4 状态机）。**不在此列的即不返回 `CLOSED`**——除 `stop` / `drain` / `destroy` / `run_once` / `run_for` 与 §4 只读白名单（含 `monitor_poll` / `*_recv`）外，**对象释放类**（`endpoint_destroy` / `conn_destroy` / `conn_abort` / `conn_close_graceful` / `unsubscribe` / `monitor_close`）在 Stopped 下**同样合法**——停止不关闭连接，清理必须仍可做。完整白名单见 §4 状态机（2026-11-18，N-57；2026-12-01，N-94 封闭列举并纳入释放类） |
| `iocomm_runtime_run_once` / `iocomm_runtime_run_for` | `STALE_HANDLE`、`INVALID_STATE`（**owned 模式**下调用）、`INTERNAL`；**`run_once` 另有 `TIMEOUT` = 本轮空闲**（正常事件，非故障，见下方注释）。**与 Runtime 状态无关**——manual 模式下 Created / Running / Stopped 均可调用（Stopped 下用于排空） |
| `iocomm_runtime_reconfigure` | `STALE_HANDLE`、`INVALID_ARGUMENT`（含 `max_message_size` 非 0 时越出 56 B–**1 GiB**、`queue_budget_bytes` / `queue_total_bytes` 非 0 时 < 1 KiB）、`CLOSED`（Stopped 后）、`INTERNAL`。**M1 实现状态（2026-12-09）**：门面仅接线 5 字段（`send/recv_queue_max` / `max_message_size` / `queue_budget_bytes` / `queue_total_bytes`）；`overflow_policy` / `tcp_nodelay` 经枚举校验后**接受忽略**，其余字段（心跳两字段 / `iface_index` / discovery 两字段 / `listen_backlog`）原样**接受并直接丢弃、不校验**（均未接线）；经 loop-plane 互斥**同步串行**执行（契约措辞「异步投递（架构 §3.3）」在本骨架实现中为同步串行），非 loop 线程调用可能阻塞至当前 `run_once` 结束 |
| `iocomm_runtime_node_id` | `STALE_HANDLE`、`INVALID_ARGUMENT`（`out_node_id` 为 NULL，按 §3.2 通用出参规则）、`INTERNAL`。**无 `CLOSED`**——它是只读查询，Stopped 下照常可用（2026-11-18，N-57；与状态机的只读白名单一致） |
| `iocomm_runtime_node_name` | `STALE_HANDLE`、`INVALID_ARGUMENT`（`buf` / `out_len` 为 NULL）、`RESOURCE_EXHAUSTED`（缓冲不足，`out_len` 给所需长度）、`INTERNAL` |
| `iocomm_endpoint_create` | `STALE_HANDLE`、`INVALID_ARGUMENT`（含 **`queue_budget_bytes` 非 0 且 < 1 KiB**）、`ALREADY_EXISTS`（**本进程**已持有同名端点——含另一 Runtime，FR-1.4；或同进程已有同名 inproc `listen_addr`，AC-81 / §5.1b）、`CONFLICT`（端点名已被**他进程**占用，FR-1.4）、`RESOURCE_EXHAUSTED`、`NOT_SUPPORTED`（未知 transport / 平台不支持）、`INTERNAL`。**M1 实现状态（2026-12-10）**：**端点名跨进程唯一性锁已接线**（架构 §6.4：Linux 抽象命名空间 socket / Windows 命名 mutex，macOS 退化为进程内、跨进程不成立）——同进程重名 `ALREADY_EXISTS`、他进程重名 `CONFLICT`，两者均不注册；**查询 API `endpoint_lookup` / `endpoint_get` / `endpoint_name_state` 已接线**（见对应行）。`tcp_nodelay` / `overflow_policy` 经枚举校验后**接受忽略**；`iface_index` / `listen_backlog` 原样**接受并直接丢弃、不校验**；`queue_limit` 门面 `EndpointConfig` 有该字段但骨架期不校验、不保存。套接字 / 队列参数均未接线 |
| `iocomm_endpoint_destroy` / `iocomm_conn_destroy` / `iocomm_conn_abort` | `STALE_HANDLE`、`WOULD_DEADLOCK`（**两种情况**：① 回调内调 **`iocomm_endpoint_destroy`**——`@forbid` 无条件禁止，`@special` 无对应例外；② 回调内销毁**非本回调交付的**连接 / 订阅。销毁**本回调交付的**连接是 `@special` 允许的，不返回此码。见 §6.4 回调规则）、`INTERNAL`。**M1 实现状态（2026-12-09）**：`iocomm_endpoint_destroy` 的 `WOULD_DEADLOCK` **当前不产生**（无回调通路，临时缺口）；**跨进程名字锁（契约第 1 条）已随端点析构释放**（`Endpoint` 持有的名字锁凭据 Drop），其他进程/本 Runtime 可随即注册同名端点；但本实现**不级联关闭**入站成员 / 出站连接，契约第 2–7 条（入站/出站级联关闭、出站连接迁移为独立队列、在途异步发送整组取消、`DROPPED(PEER_GONE)` 记录等）**均未落地**（仅摘对象、清关联表并释放名字锁，其余门面推迟）。**M1 实现状态（2026-12-15）**：`iocomm_conn_destroy` 已接线（摘连接对象、清 `recv_index`/`members` 关联与接收槽）；`WOULD_DEADLOCK` 本切片不可触发（无回调通路）；经 loop-plane 互斥**同步串行**（同 `endpoint_destroy` 先例）——另一线程正处 `run_once(T)` 时可能等待该轮结束（≤T），与「不阻塞」的偏差登记为 PARTIAL |
| `iocomm_runtime_wakeup` | **无错误通道**（AC-95 豁免）；返回值为错误码，无 `err` 出参 |
| `iocomm_endpoint_lookup` / `iocomm_endpoint_get` / `iocomm_conn_get` / `iocomm_discovery_snapshot_get` | `STALE_HANDLE`、`NOT_FOUND`、`INVALID_ARGUMENT`、`INTERNAL`（`lookup`：名字不存在的本地端点 → `NOT_FOUND`，名字格式非法 → `INVALID_ARGUMENT`；`get`：`index` 0 基、越界 → `NOT_FOUND`；`snapshot_get` 另有 `NOT_FOUND` = index 越界）。**M1 实现状态（2026-12-10）**：`endpoint_lookup` / `endpoint_get` 已接线 |
| `iocomm_conn_count` / `iocomm_discovery_snapshot_count` | `STALE_HANDLE`、`INTERNAL`（**count 族：成功与出错都写 `err`**——成功 `code = ICOMM_OK`，出错置码并返回 0；调用方**无需预置 `err`** 即可读 `err.code` 区分「0 条」与「出错」，见 §3.1 count 族例外，2026-12-01 N-89） |
| `iocomm_endpoint_count` | **无错误通道**（AC-95 豁免）：签名无 `err`；`rt` 无效时返回 **0**，与「该 Runtime 没有端点」不可区分——调用方若需区分，用 `iocomm_endpoint_get` 或任何带 `err` 的入口探测 |
| `iocomm_endpoint_name_state` | `STALE_HANDLE`、`INVALID_ARGUMENT`、`INTERNAL`（错误码仍走 `err`，返回值恒为 0）。**M1 实现状态（2026-12-10）**：已接线；三态经进程级名字锁探测（本进程本地表含全部 Runtime → `HELD_BY_SELF`，OS 命名对象 → `HELD_BY_OTHER`，皆无 → `FREE`）；成功也写 `err.code=ICOMM_OK`（N-89 值可判别）。**Stopped 下可用**（只读查询） |
| `iocomm_endpoint_local_addr` | `STALE_HANDLE`、`INVALID_ARGUMENT`、`INVALID_STATE`（**纯出站端点**没有监听地址，见 §5.1c 规则 1）、`RESOURCE_EXHAUSTED`、`INTERNAL`。**M1 实现状态（2026-12-14）**：已接线；inproc 返回进程内名字；**tcp/unix/pipe 的 bind 未落地**，这三类监听端点返回**配置的原始 `listen_addr`**（端口 0 暂不替换为实际端口，PARTIAL，随 bind 补全 FR-8.12）。Stopped 下可用（只读，见 §4 白名单） |
| `iocomm_endpoint_set_overflow` | `STALE_HANDLE`（含**句柄属于其他 Runtime**）、`INVALID_ARGUMENT`（枚举非法）、`INTERNAL` |
| `iocomm_endpoint_accept` | `STALE_HANDLE`、`INVALID_ARGUMENT`（**纯出站端点**——`listen_transport` 与 `listen_addr` 均空，§5.1c 规则 1——没有可交付的入站连接）、`RESOURCE_EXHAUSTED`、`INTERNAL`。**无 `INVALID_STATE`**——它与端点级收消息（`iocomm_subscribe(ep)` / `iocomm_endpoint_recv(ep)`）是**两条正交的轴**，可任意顺序注册（2026-11-05，N-37，见 §6.4 开头的「正交性」段） |
| `iocomm_subscribe` / `iocomm_conn_subscribe` | `STALE_HANDLE`、`INVALID_ARGUMENT`、`INVALID_STATE`（`recv` 已启用，§6.4 二选一；`conn_subscribe` 另有「该连接已由端点级订阅 / 拉取持有」，见 §5.2）、`RESOURCE_EXHAUSTED`、`INTERNAL` |
| `iocomm_conn_condition_subscribe` / `iocomm_endpoint_condition_subscribe` | `STALE_HANDLE`、`INVALID_ARGUMENT`、`RESOURCE_EXHAUSTED`、`INTERNAL`。**无 `INVALID_STATE`**——状态订阅与消息接收是两条独立的通道，不受 §6.4 的 `subscribe` / `recv` 二选一约束 |
| `iocomm_unsubscribe` | `STALE_HANDLE`（句柄已释放 / 父对象已销毁 / **重复 unsubscribe**，见 §6.4 订阅句柄状态表）、`WOULD_DEADLOCK`（loop 线程；本订阅回调内除外）、`TIMEOUT`、`INTERNAL`。**无 `INVALID_STATE`**——订阅句柄只有活跃 / 失效两态（2026-12-01，N-92） |
| `iocomm_conn_close_graceful` | `STALE_HANDLE`、`WOULD_DEADLOCK`（loop 线程 / 回调内）、`TIMEOUT`、`INTERNAL`。**无 `INVALID_STATE`**——句柄有效的任意状态都可优雅关闭（Stopped 下亦合法，见 §4 状态机；已断开的连接照常 flush 残留后关闭；重复调用命中失效句柄 → `STALE_HANDLE`），此前列了但无触发定义（2026-12-02 N-107 删） |
| `iocomm_conn_retain` | `STALE_HANDLE`、`INTERNAL`。**任意线程可调**（含 loop 线程与 accept 回调内）——它只改所有权表，不等待、不投递、不阻塞，因此**没有 `WOULD_DEADLOCK`、没有 `TIMEOUT`**（2026-11-05，N-36：此前与 `unsubscribe` 同行的写法会使 AC-29 / AC-40 的用法直接失败） |
| `iocomm_connect`（**点对点**） | `STALE_HANDLE`、`INVALID_ARGUMENT`、`NOT_SUPPORTED`、`TIMEOUT`、`DISCONNECTED`、`WOULD_DEADLOCK`、`RESOURCE_EXHAUSTED`、`INTERNAL`。**无 `NO_RECEIVER`**——它是点对点建连，不存在「无接收者」（2026-11-24，mi3）。**M1 实现状态（2026-12-15）**：仅 inproc 已接线；`transport != "inproc"` → `NOT_SUPPORTED`（未知传输名优先于 `addr` 空校验，§5.1c 补充规则）；`ep_owner == 0` 支持（无主连接不进入任何端点扇出）；`connect_timeout_ms` 忽略（inproc 无握手段，PARTIAL）；`Stopped` → `CLOSED` 为门面第一检查（「Stopped + 非 inproc」组合由 capi 外层先给 `NOT_SUPPORTED`，登记于头文件 M1 注释）；`TIMEOUT` 本切片不可触发 |
| `iocomm_connect_node` | 同 `iocomm_connect`，另加 `NOT_FOUND`（节点或端点成员不在发现表中，见 §5.2a） |
| `iocomm_connect_async` / `iocomm_connect_node_async` | 同步返回：`STALE_HANDLE`、`INVALID_ARGUMENT`、`NOT_SUPPORTED`、`NOT_FOUND`（仅 `connect_node_async`，见 §5.2a）、`RESOURCE_EXHAUSTED`、`INTERNAL`；其余结果走 `on_done`。**无 `WOULD_DEADLOCK`**——异步入口只做代际校验并入队、内部投递到 loop，不等待、不阻塞 loop，故在 loop 线程 / 回调内调用合法（它是 manual 单线程建连的唯一合法路径；照矩阵字面加检测会直接毁掉 manual 建连，2026-12-02 N-102，与 N-36 `conn_retain` 同类缺陷） |
| `iocomm_conn_send`（**点对点**） | `STALE_HANDLE`、`INVALID_ARGUMENT`、`INVALID_STATE`、`TOO_LARGE`、`WOULD_BLOCK`、`DISCONNECTED`、`TIMEOUT`、`WOULD_DEADLOCK`、`CLOSED`、`INTERNAL`。**无 `NO_RECEIVER`**（点对点，同上）。**M1 实现状态（2026-12-15）**：inproc 已接线（写入对端接收队列）；`correlation_id` 透传、`CLOSE_AFTER` 支持（成功即销毁连接并清槽）；无发送队列/溢出策略——接收队列满直接 `WOULD_BLOCK`，`timeout_ms` 与 `queue_timeout_ms` 忽略（PARTIAL）；错误序与门面同序：外层参数校验 → `Stopped`(`CLOSED`) → 句柄(`STALE_HANDLE`) → `WOULD_DEADLOCK` → `TOO_LARGE` → 运行期；`INVALID_STATE` 本切片不可触发（无回调/借用通路）；`TIMEOUT` 不可触发（无发送队列等待） |
| `iocomm_endpoint_send`（**扇出**） | 同上，另加 `NO_RECEIVER`（该端点当前无成员连接，见 §6.1）。**M1 实现状态（2026-12-15）**：inproc 已接线；`CLOSE_AFTER` → `INVALID_ARGUMENT`（§6.2 `ICOMM_SEND_CLOSE_AFTER` 注释）；`correlation_id` 透传；无发送队列、`timeout_ms` 忽略（PARTIAL）；`INVALID_STATE` 不可触发 |
| `iocomm_conn_send_async` / `iocomm_endpoint_send_async` | 同步返回：`STALE_HANDLE`、`INVALID_ARGUMENT`、`INVALID_STATE`、`TOO_LARGE`、`CLOSED`、`RESOURCE_EXHAUSTED`（`op_id` 空间耗尽，见 §6.2）、`INTERNAL`；其余走 `on_done`。**无 `WOULD_DEADLOCK`**——同 `connect_async`，异步入口只入队、不阻塞 loop（2026-12-02 N-102） |
| `iocomm_send_cancel` | `STALE_HANDLE`、`NOT_FOUND`（op 已完成）、`INVALID_ARGUMENT`、`INTERNAL` |
| `iocomm_endpoint_recv` / `iocomm_conn_recv` | `STALE_HANDLE`、`INVALID_ARGUMENT`、`INVALID_STATE`（已 subscribe；**`conn_recv` 另有「该连接已由端点级订阅 / 拉取持有」——此时路由在端点队列，且该情形 `err` 照常填充**，见 §6.4）、**`DISCONNECTED`（仅 `conn_recv` 的返回码，且仅 inproc 排空窗口：连接已断开且可交付残留已取空——先取空、再报此码，2026-11-13；tcp 上 `conn_recv` 不返回它，重连期间句柄有效、`conn_recv` 按 FIFO 正常返回；与 `on_done(DISCONNECTED)` 是不同通道，后者见 §5.2 取消表）**、`TIMEOUT`、`WOULD_DEADLOCK`、`INTERNAL`。**无 `CLOSED`**——`*_recv` 在 Stopped 下仍可用（属 §4 只读白名单，用于排空在途入站，2026-12-01 N-94）。**M1 实现状态（2026-12-15）**：inproc 已接线（拉取）；静态前置（`STALE_HANDLE`/`INVALID_STATE`）先于 `WOULD_DEADLOCK`；等待为轮询等待（`SystemClock` 判截止、1 ms 间隔）——**PARTIAL**：`timeout_ms == 0` 走阻塞单次，另一线程 `run_once(T)` 持 loop-plane 锁时可等待 ≤T 才返回；`timeout_ms > 0` 到期无条件做一次阻塞终读（锁空闲时立即取锁；有消息即返回，空才 TIMEOUT），同情形可超 `timeout_ms`（≤ 当前轮次；`TIMEOUT` 仅当终读时队列为空，不因锁忙假超时）；`endpoint_recv` 首调/任何 `TIMEOUT` 路径都已成功执行过门面 `endpoint_recv`（拉取模式必然启用）；`conn_recv` 的 `INVALID_STATE`（`to_endpoint` 连接）经 C ABI 本切片不可达（无 accept 回调/`conn_get`）；`SystemClock` 直读，不可注入假时钟 |
| `iocomm_discovery_start` | `STALE_HANDLE`、`INVALID_ARGUMENT`（含 **seed 格式非法**——非 0 port / 空 host / 解析失败 / 长度 > 255 B / `seed_count > 0` 而 `seeds` 为 NULL，见 `discovery_config.seeds` 注释）、`ALREADY_EXISTS`（已启动）、`NOT_SUPPORTED`、`RESOURCE_EXHAUSTED`、`INTERNAL` |
| `iocomm_discovery_stop` | `STALE_HANDLE`、`INVALID_STATE`（未启动）、`TIMEOUT`（`timeout_ms > 0` 等满仍未收敛）、`WOULD_DEADLOCK`（**`timeout_ms > 0` 且在 loop 线程 / 回调内**——它要等在途发现 I/O 收敛，等待即自锁；`timeout_ms == 0` 不等待、**不返回此码**，口径同 `runtime_stop`/`drain`）、`INTERNAL`。**无 `WOULD_BLOCK`**——此前列了但全文无触发定义（2026-12-02 N-106 删）；`WOULD_DEADLOCK` 由 2026-12-02 N-103 补 |
| `iocomm_discovery_snapshot_take` | `STALE_HANDLE`、`RESOURCE_EXHAUSTED`、`INTERNAL` |
| `iocomm_discovery_snapshot_release` | **无错误通道**（AC-95 豁免）：返回值承载——`0` = 成功，`ICOMM_ERR_STALE_HANDLE` = 重复释放或快照句柄已失效，`ICOMM_ERR_INTERNAL` = 内部错误 |
| `iocomm_monitor_open` | `STALE_HANDLE`、`INVALID_ARGUMENT`、`RESOURCE_EXHAUSTED`、`INTERNAL` |
| `iocomm_monitor_poll` | `STALE_HANDLE`、`INVALID_ARGUMENT`、`CLOSED`（ttl 到期）、`WOULD_DEADLOCK`（loop 线程 `timeout_ms > 0`）、`INTERNAL`。**无 `TIMEOUT`**：超时以 `ICOMM_OK` + `out_n == 0` 报告（见 §9.4 注释；2026-11-05 修正此前矩阵与注释的矛盾） |
| `iocomm_monitor_close` | `STALE_HANDLE`、`INTERNAL`。**无 `INVALID_STATE`**（重复 close / 已失效 → `STALE_HANDLE`）；**无 `WOULD_BLOCK`**（不获取会竞争的锁，按 §3.3 同一 monitor 单线程串行）——两者此前列了但无触发定义（2026-12-02 N-108 删） |
| `iocomm_monitor_capture_set` / `iocomm_mon_record_payload` / `iocomm_monitor_dump` | `STALE_HANDLE`、`NOT_SUPPORTED`（v1）、`INTERNAL`；**分函数看其余码**：`capture_set` 另有 `INVALID_STATE`（`max_payload_bytes == 0` 时 `capture_set(on=1)`，见 §9.4 状态机）、`WOULD_BLOCK`（内部锁不可即时取得）、`RESOURCE_EXHAUSTED`（`max_total_bytes` 达上限）；`mon_record_payload`（v1.1）另有 `INVALID_STATE`（捕获未启用）、`RESOURCE_EXHAUSTED`（配额）、**`NOT_FOUND`（`capture_id` 对应的环槽位已被提前回收，载荷视图失效，见 §9.3 `retain_window` 规模约束）**；`monitor_dump` 另有 `RESOURCE_EXHAUSTED`，**无 `INVALID_STATE` / `WOULD_BLOCK` / `NOT_FOUND`**（只读导出当前快照，不按 id 定位，不会 NOT_FOUND）。此前三函数共用「INVALID_STATE / WOULD_BLOCK」，`dump` 无触发定义（2026-12-02 N-108 澄清，`NOT_FOUND` 归属 `mon_record_payload` 而非 `dump`） |
| `iocomm_monitor_get_stats` / `iocomm_stats_snapshot` / `iocomm_conn_status` | `STALE_HANDLE`、`INVALID_ARGUMENT`、`INTERNAL` |
| `iocomm_diagnostic_dump` | `STALE_HANDLE`、`RESOURCE_EXHAUSTED`、`INTERNAL`。**线程属性**：与 `stats_snapshot` 同属「返回拷贝的安全入口」，**可跨线程**（2026-11-05；此前未在架构 §3.3 列出，已补） |
| `iocomm_message_release` / `iocomm_free_text` / `iocomm_strerror` / `iocomm_version_string` / `iocomm_abi_version` / `iocomm_runtime_destroy` | **无错误通道**（AC-95 豁免）。**M1 实现状态（2026-12-15）**：`iocomm_message_release` 已实现为幂等空操作（N-91：不是配对协议，不调用也安全；接收槽由下一次同对象 recv / 对象销毁回收） |

> **AC-95 的判定口径**：头文件注释中的 `@errors` **或**其指向的本表，二者取其一即可。
> 这样既保证「调用方知道可能返回什么」，又不强制逐函数重复同一张表。
- **出参（`out_*` 指针）不得为 NULL**：所有 `out_*` / `err` 之外的输出指针传入 NULL → `INVALID_ARGUMENT`，
  唯一的例外是 `err`（可 NULL，见 §3.1）。
- **豁免**：**没有错误通道**的函数不要求 `@errors`——`iocomm_runtime_destroy`、`iocomm_message_release`、
  `iocomm_free_text`、`iocomm_strerror`、`iocomm_version_string`、`iocomm_abi_version`、
  `iocomm_runtime_wakeup`、`iocomm_endpoint_count`、`iocomm_discovery_snapshot_release`（共 **9** 个；
  签名中都没有 `iocomm_error*`，失败只以返回值体现。见 §3.2.1 对应行的「无错误通道」标注）。
  AC-95 的检查范围**排除这九个函数**（见 requirements.md AC-95 正文）。
- 通用的「句柄无效」路径（`ICOMM_ERR_STALE_HANDLE`）与「参数为 NULL / 0」（`ICOMM_ERR_INVALID_ARGUMENT`）对**所有**接受句柄的函数默认成立，可在注释中统一省略，由本节兜底。
- **回调函数指针为 NULL**（2026-11-24 补，mi12）：**注册类入口**（`iocomm_subscribe` / `iocomm_conn_subscribe` / `iocomm_endpoint_accept` / `iocomm_conn_condition_subscribe` / `iocomm_endpoint_condition_subscribe` / `iocomm_discovery_start` 的 `fn`）传 `NULL` → `INVALID_ARGUMENT`，**不**做「静默退化为无回调」。
  唯一的例外是 `audit_fn == NULL`（创建期参数，表示不注册审计，见 §9.6）。
  同理，**异步入口的 `on_done == NULL`**（`conn_send_async` / `endpoint_send_async` / `connect_async` / `connect_node_async`）
  也 → `INVALID_ARGUMENT`——否则操作已登记却没有任何完成通知，违反「`on_done` 恰好一次」。

### 3.3 枚举与配置值的合法性

| 输入类别 | 非法值时的行为 |
|---|---|
| 定宽整数承载的枚举（`driver_mode` / `overflow_policy` / `direction` / `flags` 等） | 返回 `ICOMM_ERR_INVALID_ARGUMENT`，**不静默截断、不取默认值** |
| **三态开关**（`tcp_nodelay`：0 = 默认/保持、1 = 开、2 = 关；`discovery_config.enable_multicast` 同构） | 非 0/1/2 → `INVALID_ARGUMENT`。**注意 0 不是 1 的同义词**——0 的含义是「用默认/保持」，本库默认值是「开」，因此 0 与 1 生效结果相同但语义不同；tune_config 里 0 = 保持当前（可能是 2 = 关） |
| `listen_backlog` | `0` = 默认 / 保持；非 0 且 ≥ 1 合法；负数在 `uint16_t` 上不可表示 |
| `flags` 中的**未定义位** | 同上：`INVALID_ARGUMENT`（未知位无法安全忽略——它可能改变语义） |
| 数值字段超出范围（如 `max_message_size` 小于 56 B——`20` 帧头 + `SEQ`/`TS_SEND`/`SOURCE_NODE` 三项必填 TLV 共 36 B；低于此值则**任何 `DATA` 帧都无法通过校验**） | `INVALID_ARGUMENT` |
| 0 值 | 按该字段注释的约定（默认 / 保持 / 关闭 / 无截止），**不是错误** |

### 3.4 结构体尺寸（`hdr.size`）的读写规则

| 方向 | 规则 |
|---|---|
| **调用方 → 库**（输入结构体） | `hdr.size < offsetof(末个必填字段)+sizeof` → `ICOMM_ERR_INVALID_ARGUMENT`；`hdr.size` 大于本端 `sizeof` 时**只读本端已知的前缀**，忽略尾部 |
| **库 → 调用方**（带 `size` 的输出结构体） | 库写入 `sizeof(本端结构体)`——即**本版本冻结布局**的唯一尺寸；调用方按此值判断可读字段（它**不用于版本判断**，因为输出结构体布局冻结，见 §2 末注） |
| `hdr.abi_major != ICOMM_ABI_MAJOR` | `ICOMM_ERR_NOT_SUPPORTED`（不做尽力兼容） |
| `(hdr.features_required & ~支持的位) != 0` | `ICOMM_ERR_NOT_SUPPORTED`，`message` 列出缺失位的十六进制掩码 |

---

## 4. 运行时

```c
typedef enum iocomm_driver_mode {
    ICOMM_DRIVER_OWNED  = 0,   /* 库自带 1 个 IO 线程 */
    ICOMM_DRIVER_MANUAL = 1,   /* 调用方驱动 */
} iocomm_driver_mode;

/* 审计 sink：创建期设定、运行期不可改（见 §9.5）。 */
typedef void (*iocomm_audit_fn)(void* user, const iocomm_audit_record* rec);

/* 日志级别（log_fn 的 level 参数）。0 保留；非法值不产生日志。 */
#define ICOMM_LOG_ERROR 1
#define ICOMM_LOG_WARN  2
#define ICOMM_LOG_INFO  3
#define ICOMM_LOG_DEBUG 4
#define ICOMM_LOG_AUDIT 5   /* audit_fn 为 NULL 时的审计回退类别 */

typedef struct iocomm_runtime_config {
    iocomm_abi_header hdr;

    uint8_t  driver_mode;          /* ICOMM_DRIVER_* */
    uint8_t  reserved8[7];

    /* 节点身份（2026-11-04，N-04，见架构 §5.1b）：
     *  node_id != 0 → 显式配置，原样使用（稳定性由调用方保证）；
     *  node_id == 0 → 自动：在 state_dir 下原子创建/读取 `<state_dir>/iocomm.nodeid`
     *    （16 位小写十六进制）；**要求 state_dir 非空且可写**；为空 / 路径不可用 /
     *    文件内容不合法 → runtime_create 返回 INVALID_ARGUMENT。
     *    另以独占创建占住 `<state_dir>/iocomm.owner`（记 `<node_id>` + `<pid>` + 启动时间）：
     *    若已被**另一个仍存活的进程**占用（属主 pid 存活、启动时间相符），
     *    runtime_create 返回 **CONFLICT**，message 指明该 state_dir；属主已退出则接管并重写。
     *  **同进程查重**（2026-12-02，N-116 / 与 N-100 一致）：不论 node_id 是否显式，
     *    runtime_create 都查本进程已存活 Runtime 的 node_id——与既有 Runtime 重复 → **CONFLICT**
     *    （两个 node_id == 0 共用同一 state_dir 派生撞车亦属此类）。见架构 §6.4b 文件名行。
     *  **v1 不做任何主机级派生**（machine-id / MachineGuid / 主机名 / MAC 均不参与）：
     *  主机级纯函数会让同机多进程得到同一 NodeId（违反「每 Runtime 独立」），
     *  掺随机盐又会让重启后 NodeId 变化（违反 FR-9.1）。只读文件系统请显式配置 node_id。
     *  **M1 实现状态（2026-12-08）**：当前实现尚未落 `node_id == 0` 的自动派生——一律返回
     *    `INVALID_ARGUMENT`（显式配置是唯一可用入口）。派生落地后，本节描述的自动模式方生效；派生逻辑随独立子系统补齐。 */
    uint64_t node_id;
    const char* state_dir;         /* 自动 node_id 的落盘目录；node_id == 0 时**不可为 NULL**（见上） */
    uint64_t    state_dir_len;

    /* 节点名：展示用，随发现上报（FR-9.4）。NULL 或 len=0 = 不设名，
     * 对端看到空串。**创建期不可变**（改名字请重建 Runtime）。 */
    const char* node_name;
    uint64_t    node_name_len;

    /* 默认队列与溢出策略；端点级覆盖见 endpoint_config */
    uint32_t send_queue_max;       /* 0 = 默认（1024 **条**） */
    uint32_t recv_queue_max;       /* 0 = 默认（1024 **条**） */
    uint32_t max_message_size;     /* 0 = 默认（1 MiB）；**上限 1 GiB**、下限 56 B（见 §6.0） */
    uint32_t max_handles;          /* 0 = 默认（4096）；本 Runtime 内**五类对象句柄合计**上限（不含 Runtime 自身，见 §6.0） */

    /* ICOMM_OVERFLOW_*；0 = DROP_OLDEST（见 §6.1） */
    uint8_t  default_overflow_policy;
    uint8_t  reserved1[7];

    /* 监控的全局**已提交配额**上限（字节），0 = 默认 64 MiB；不是预分配量，见 §9.3 */
    uint64_t monitor_budget_bytes;

    /* level 取值见下方 ICOMM_LOG_* 常量 */
    void (*log_fn)(void* user, int32_t level, const char* msg, uint64_t len);
    void* log_user;

    /* 审计 sink（可选；v1.1）。见 §9.5 */
    iocomm_audit_fn audit_fn;
    void* audit_user;

    /* ── 队列字节预算（2026-11-18 尾部追加，N-62；0 = 默认值）──
     * 两层，**互相独立**，且**都不再与 `max_message_size` 相乘**：
     *  - `queue_budget_bytes`：**每条**收发队列的字节上限，默认 **64 MiB**；
     *  - `queue_total_bytes` ：本 Runtime **全部**收发队列的字节总预算，默认 **256 MiB**，
     *    含**在途入站帧缓冲**（已分配、尚未入队的接收缓冲，见 §6.0）。
     * 「队列」的计数口径见 §6.1「队列归属规则」：端点发送队列 / 端点接收队列 /
     * 每连接接收队列 / 无主出站连接的发送与接收队列，各算一条。
     * **按需分配**：两者都是**记账上限**，不是预留量——空队列不占内存（见架构 §6.1「队列内存模型」）。
     * **实际内存上界 = `queue_budget_bytes + max_message_size`**（空队列无条件接受一条消息，
     * 见 §6.0 规则），总预算同口径。
     * 非 0 且小于 1 KiB → `INVALID_ARGUMENT`；`0` = 用默认值。可经 `tune_config` 热更新。
     * **端点级覆盖**：`endpoint_config.queue_budget_bytes` 可放宽/收紧单个端点（2026-11-18，N-63）；
     * `queue_total_bytes` **没有**端点级对应字段，且**不按端点均分**。 */
    uint64_t queue_budget_bytes;
    uint64_t queue_total_bytes;
} iocomm_runtime_config;

/* C99 分部初始化：未列出的成员自动置零。 */
#define ICOMM_RUNTIME_CONFIG_INIT \
  { { sizeof(iocomm_runtime_config), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 } }

int32_t iocomm_runtime_create(const iocomm_runtime_config* cfg,
                              iocomm_runtime_t* out_rt,
                              iocomm_error* err);

/* ── Runtime 状态机（唯一权威） ──
 *
 *   Created ──start()──► Running ──stop()──► Stopped ──destroy()──► (无效)
 *
 * | 状态 | 允许的操作 |
 * |---|---|
 * | **Created**（create 后、start 前） | 创建端点 / 连接 / 订阅 / 监控者 / 启动发现；消息可入队但**不会发出**。**`run_once` / `run_for` 亦可用**（manual 模式下驱动 loop 的唯一手段，Created 起即可驱动——与下方「manual 下 `start` 只做状态迁移」一致，2026-12-02 N-110） |
 * | **Running** | 全部操作 |
 * | **Stopped**（stop 后） | 只能 `stop`（幂等）/ `drain` / `destroy` / **`run_once` / `run_for`** / **对象释放类**（`endpoint_destroy` / `conn_destroy` / `conn_abort` / `conn_close_graceful` / `unsubscribe` / `monitor_close`——停止不关闭连接，清理仍须可做）/ 只读查询；**其余写操作**返回 `ICOMM_ERR_CLOSED`；句柄仍然有效。**自动重连属于写操作 → 停止**；已登记的 `on_done` 仍会触发。**`run_once` 在 Stopped 下合法**——manual 模式的 `drain` 正需要继续驱动 loop 才能排空。**只读查询的完整白名单**（2026-11-18，N-57 补全；2026-12-01 N-94 补 `monitor_poll` / `*_recv`）：`conn_status` / `stats_snapshot` / `endpoint_count` / `endpoint_get` / `endpoint_lookup` / **`endpoint_name_state`**（2026-12-10 补：纯探测、只读、无副作用；探测非原子、与 create 间有 TOCTOU，仅诊断用——停止后诊断名字占用）/ `conn_get` / `conn_count` / `discovery_snapshot_take/count/get/release` / `diagnostic_dump` / `runtime_node_id` / `runtime_node_name` / `endpoint_local_addr` / `monitor_get_stats` / **`monitor_poll`**（读已产生记录，不写新数据）/ **`endpoint_recv` / `conn_recv`**（排空在途入站，只读语义；Stopped 下 `stop` 不关闭连接、只停止接受新写，残留可读）——**凡是只读的都在此列**，不受 `CLOSED` 影响 |
 * | 已销毁 | 任意入口返回 `ICOMM_ERR_STALE_HANDLE` |
 *
 * - `start` 在 Running 上重复调用返回 `ICOMM_OK`（幂等）；在 Stopped 上调用返回 **`ICOMM_ERR_CLOSED`**
 *   （Stopped 不可重启，恢复需重建 Runtime）。`stop` 仍**幂等**（重复调用返回 `ICOMM_OK`）。
 * - manual 模式下 `start` 只做状态迁移，**不启动线程**；loop 由 `run_once` 驱动。
 * - manual 模式下 loop 从未被驱动时，同步 `connect` / `send` 会等满各自的超时后返回
 *   `ICOMM_ERR_TIMEOUT`（它们等的是 loop 推进，不是对端）。`connect` 的超时口径见 §5.2：
 *   `connect_timeout_ms` 管 TCP 建立，握手段固定 5000 ms 窗口。
 * - `destroy` 在任意状态可用；销毁后所有句柄失效。 */

/* ── 控制面 ── */

int32_t iocomm_runtime_start(iocomm_runtime_t rt, iocomm_error* err);
/* `runtime_stop(timeout_ms)` 等待在途操作完成至多 `timeout_ms` 后返回；
 * 超时返回 `ICOMM_ERR_TIMEOUT` 且 **Runtime 已进入 Stopped**（不再接受新写）。
 * **在途操作不被取消**（与 `runtime_destroy` 不同，见 §5.2 的取消表与 `on_done` 码表）：已登记的 `on_done` 仍会在
 * `run_once` / IO 线程上触发，manual 模式须继续驱动 loop 排空。
 * `timeout_ms = 0` = 不等待，立即进入 Stopped。
 * **manual 模式怎么等**（2026-11-05）：`timeout_ms > 0` 时要等 loop 收敛，因此在 **loop 线程上调用会自锁** ——
 *   返回 `WOULD_DEADLOCK`（矩阵见 §3.2.1）。两种正确用法：① loop 线程上 `stop(rt, 0)`，随后用 `run_once` / `drain` 排空；
 *   ② **另一线程** `stop(rt, timeout_ms > 0)`，loop 线程同时继续驱动 `run_once`。
 *   **`drain` 同受此限**（`timeout_ms > 0` 且 loop 线程 → `WOULD_DEADLOCK`）；但 manual 模式本就要求
 *   传 `timeout_ms = 0` 在 loop 线程上交替 `run_once` 调用（见下），故 `drain(0)` 正常可用。 */
int32_t iocomm_runtime_stop (iocomm_runtime_t rt, uint64_t timeout_ms, iocomm_error* err);

/* 优雅关闭：owned 模式返回时保证已排空；
 * manual 模式返回 ICOMM_ERR_WOULD_BLOCK 表示仍有在途操作——
 * 调用方在**外部循环**里交替调 `run_once` 与 `drain`，**直到 `drain` 返回 `ICOMM_OK`**
 * （判据是 `drain` 的返回值，不是 `run_once` 的——`run_once` 空闲时返回 `TIMEOUT`，见 §4）。
 *
 * **`timeout_ms` 的两种口径**（2026-11-05，N-53）：
 *  - **owned 模式**：等待至多在途操作完成，等满仍不收敛返回 `ICOMM_ERR_TIMEOUT`（此时**不保证已排空**）。
 *    在 loop 线程 / 回调内且 `timeout_ms > 0` 会自锁，返回 `WOULD_DEADLOCK`（矩阵见 §3.2.1）。
 *  - **manual 模式**：`timeout_ms` **不推进 loop**——loop 只由调用方的 `run_once` 推进，
 *    `drain` 无法自己让它前进。**按架构 §3.2 传 `0`**，由调用方的外部循环决定总时长；传非 0 不报错
 *    （不返回 `INVALID_ARGUMENT`）。
 *    **注意（2026-11-09 复核）**：`timeout_ms > 0` 在 loop 线程上**仍按矩阵返回 `WOULD_DEADLOCK`**
 *    （统一口径：等待即自锁；库不区分「等待能否产生效果」）。故 manual 模式的唯一可行形态是
 *    **`drain(0)` + loop 线程**。 */
int32_t iocomm_runtime_drain(iocomm_runtime_t rt, uint64_t timeout_ms, iocomm_error* err);

/* 热重配置：只接受**通信参数**，不接受业务参数。
 * 入参为 iocomm_tune_config；创建期参数（driver_mode / node_id / state_dir /
 * node_name / log_fn / audit_fn / max_handles / monitor_budget_bytes）不可热更新。
 * **`max_message_size` 与创建期同口径校验**：非 0 时须落在 **56 B – 1 GiB**，越界 →
 * `INVALID_ARGUMENT`（**整次调用被拒，其余字段不生效**；热改只影响此后新建的连接，
 * 已握手连接保持握手时冻结的值，见架构 §3.2）。
 * 字段优先级与作用域见 §5.0「配置优先级」。 */
typedef struct iocomm_tune_config {
    iocomm_abi_header hdr;

    /* 0 = 保持当前值；非 0 才生效 */
    uint32_t send_queue_max;
    uint32_t recv_queue_max;
    uint32_t max_message_size;

    uint64_t heartbeat_ms;         /* 0 = 保持当前；默认 **2000 ms**（架构 §6.2 同一权威值） */
    uint64_t heartbeat_miss_limit; /* 判定窗口内发出的 hb_seq 无一被 ACK 回填即判死；0 = 保持当前；默认 **3** */

    uint32_t iface_index;          /* 0 = 保持；否则改为指定网卡 */
    uint8_t  overflow_policy;      /* ICOMM_OVERFLOW_*；0 = 保持；作用于全部端点 */
    uint8_t  reserved8[3];

    /* 发现侧参数（0/NULL = 保持） */
    uint64_t discovery_heartbeat_ms;
    uint64_t discovery_lease_ms;

    /* ── 套接字参数（2026-11-04 尾部追加，N-12 / FR-4.8；0 = 保持当前）──
     * 与 endpoint_config 同义，但 0 表示「保持当前值」（tune 的统一口径），
     * **不是**「默认开」——端点未显式设置时，tune 的值成为它的生效值。
     * **生效边界（避免误读）**：
     *  - `tcp_nodelay`：可对**已建立连接与已监听 socket**立即 `setsockopt`，热更新当场生效；
     *  - `listen_backlog`：`listen()` 已调用后**无法再改**。tune 值只对**此后新建**的监听 socket
     *    （端点重建 / 新端点）生效；已监听端点保持创建时的 backlog（与 `max_message_size`
     *    对已握手连接的冻结属同类「热更新例外」，见 §5.0 规则 5）。 */
    uint8_t  tcp_nodelay;        /* 0 = 保持；1 = 开；2 = 关；非 0/1/2 → INVALID_ARGUMENT */
    uint8_t  reserved9[5];       /* 补齐 8 B 尾块（1 + 5 + 2），避免隐式尾填充 */
    uint16_t listen_backlog;     /* 0 = 保持；否则 ≥ 1 的 backlog（仅对新建监听 socket 生效） */

    /* ── 队列字节预算（2026-11-18 尾部追加，N-62；0 = 保持当前）──
     * 与 `runtime_config` 的同名字段同义（见那里）。热更新**立即生效**于
     * 「此后入队 / 分配」的判定；**已在队列中的消息不回溯驱逐**——
     * 调小后新占用受限、旧占用自然消化，直到降到新预算以下。
     * `queue_total_bytes` 的记账因此可能**短暂高于**新设值。
     * **端点级优先级**：`endpoint_config.queue_budget_bytes` 非 0 时**压过**本字段（N-63）。 */
    uint64_t queue_budget_bytes;
    uint64_t queue_total_bytes;
} iocomm_tune_config;

/* C99 分部初始化：未列出的成员自动置零 → 套接字与预算字段均为 0 = 保持当前值。 */
#define ICOMM_TUNE_CONFIG_INIT \
  { { sizeof(iocomm_tune_config), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 } }

int32_t iocomm_runtime_reconfigure(iocomm_runtime_t rt,
                                   const iocomm_tune_config* cfg,
                                   iocomm_error* err);

void    iocomm_runtime_destroy(iocomm_runtime_t rt);  /* 强制关闭，取消在途 */
/* **`runtime_destroy` 的线程与时序（2026-12-01，N-90，唯一口径）**：
 * 它**不是**「发个信号就返回」——**返回前**所有尚未触发的 `on_done` / 回调**已在 loop 线程上以
 * `CANCELLED` 跑完一次**，且所有句柄失效。分两种模式兑现该不变量：
 *  - **owned 模式**：destroy 通知 IO 线程把剩余 CANCELLED 跑完后 **join**，再返回——调用方（任意应用线程）返回即完成，
 *    且回调始终在 IO 线程（loop）上执行，符合 `@thread`。
 *  - **manual 模式**：调用线程**必须就是 loop 驱动线程**，且必须在**两轮 `run_once` 之间**调用
 *    （即**当前不在 `run_once` 执行中、也不在任何回调内**）。满足时 destroy 在**调用线程上同步内联**跑完剩余 CANCELLED 后返回；
 *    这正是「回调在 loop 线程」成立（manual 的 loop 线程即驱动线程）。
 *  **禁止在 loop 正在执行时调用**：在 `run_once` 体内、或任何回调体内调 `runtime_destroy` 属**未定义行为**
 *    （要等自己跑完 = 自锁）——这与 `@forbid`「不得在回调内调用」一致，并把它扩展到「manual 下 `run_once` 执行中」。
 *  需要「loop 停止后再销毁」时，请在 `run_once` 返回之后、下一轮之前调用。
 *  **不改变的既有语义**：返回 void、无错误通道；重复调用无意义（首个 destroy 已使句柄失效）。 */

/* ── 事件循环（manual 模式） ──
 *
 * 两者都**只能在 manual 模式**下调用（owned 模式有 IO 线程 → `INVALID_STATE`），
 * 且都**必须在 loop 线程上调用**（与 `run_once` 同属非线程安全入口，架构 §3.3）。
 *
 * `iocomm_runtime_run_once(rt, timeout_ms)`：驱动一轮 loop，等待至多 `timeout_ms`。
 *   - 本轮处理了至少一件事（就绪 IO / 到期定时器 / 内部任务 / **被 `runtime_wakeup` 唤醒**）→ `ICOMM_OK`；
 *     **唤醒的处理优先级低于就绪 IO 与到期定时器**——若同一轮既有唤醒又有 IO，仍按「处理了事件」计；
 *     只有当唤醒是本轮**唯一**的处理对象时才因唤醒返回 `OK`。
 *     **纯唤醒也返回 `OK`**（2026-11-05，N-50）：`runtime_wakeup` 存在的意义就是「有外部状态需要本轮立刻看一眼」，
 *     若返回 `TIMEOUT` 则调用方无法把它与「真的空闲」区分，`while (rc == OK)` 型的循环也无法在唤醒后重新进入工作态。
 *     注意这与「唤醒不携带数据」并不矛盾——唤醒只保证本轮**从等待中返回**，数据仍由调用方自己的数据结构承载。
 *   - `timeout_ms` 内一件事都没有 → `ICOMM_ERR_TIMEOUT`，并**置 `err`**
 *     （与本文件其余函数「非 OK 必置 err」一致，§3.1）。
 *     **这是正常的空闲，不是故障**：不写日志、不计数、不产生审计事件。
 *   - `timeout_ms = 0` = **只轮询一次不等待**：有就绪事件返回 `OK`，否则立即 `TIMEOUT`。
 *   - 因此「本轮是否干了活」是**可观测的**——典型的单线程控制循环是
 *       for (;;) {
 *           (void)iocomm_runtime_run_once(rt, 100);   /* 空闲返回 TIMEOUT，无害 */
 *           do_my_work();                             /* 空闲也要执行，故不能用 while(rc == OK) */
 *           if (my_shutdown_requested) break;
 *       }
 *
 * **没有 `post`，怎么把回调里的事推到下一轮？**（2026-11-05，N-43 —— v1 的推荐形态）
 * 本库 v1 **不提供**「投递一段代码到 loop 下一轮」的入口（§9.8）。正确做法是**回调内只做三件事**：
 *   ① 把要保留的数据**拷贝出来**（`msg->payload` 只在本轮回调内有效）；
 *   ② 置一个**由应用自己拥有**的标志位；
 *   ③ 需要立刻回应的，用**异步**发送（内部投递到 loop，回调内合法）。
 * 数据处理放到 `run_once` 返回之后：
 *
 *     static void on_message(void* user, iocomm_endpoint_t ep, const iocomm_message* m) {
 *         app* a = user;
 *         memcpy(a->buf, m->payload.data, m->payload.len);  /* ① 拷贝出来（iocomm_slice 字段是 data/len） */
 *         a->len = m->payload.len;
 *         a->pending = 1;                                   /* ② 置标志 */
 *     }
 *     for (;;) {
 *         (void)iocomm_runtime_run_once(rt, 5);             /* 至多 5 ms */
 *         if (a->pending) { a->pending = 0; do_app_work(a->buf, a->len); }   /* ③ 在此做业务 */
 *         do_periodic_control();                            /* 控制周期本体 */
 *     }
 *
 * 需要句柄的（例如「新连接来了要记下来」）：在 accept 回调内 `conn_retain`，下一轮用 `conn_get` 枚举。
 * **唯一做不到的是「在回调内延迟 N ms」**——而 `post` 同样做不到：v1 本就没有定时器公开入口
 * （架构 §7 T6）。需要在应用侧延迟，就用你自己的控制周期计数器。
 *
 * `iocomm_runtime_run_for(rt, duration_ms)`：**循环 `run_once`**，直到**累计**运行时长达到 `duration_ms`。
 *   - 它不是新的等待语义，只是 `run_once` 的循环外壳：单次 `run_once` 的等待不超过剩余时长。
 *   - `duration_ms == 0` → **一次都不跑**，直接返回 `ICOMM_OK`（空操作）。
 *   - 正常跑满 → `ICOMM_OK`；**单次 `run_once` 的空闲 `TIMEOUT` 不向外传播**
 *     （它只用来决定「继续循环」，否则空闲 Runtime 上 `run_for` 永远返回 `TIMEOUT`）。
 *   - 中途出错（`STALE_HANDLE` / `INVALID_STATE` / `INTERNAL`）→ 立即返回该错误码，
 *     不再跑满剩余时长。**`run_for` 从不返回 `TIMEOUT`**。
 *   - `duration_ms` 用**单调时钟**累计（含 `run_once` 内部的空闲等待），不是墙钟差。
 *
 * 两者在 Runtime 为 **Stopped** 时同样合法（manual 模式的 `drain` 要靠它们排空，见上方状态机）。 */

int32_t iocomm_runtime_run_once(iocomm_runtime_t rt, uint64_t timeout_ms, iocomm_error* err);
int32_t iocomm_runtime_run_for (iocomm_runtime_t rt, uint64_t duration_ms, iocomm_error* err);
/* 唤醒 loop 使其从等待中返回（用于跨线程投递后促成立即处理）。
 * **无错误通道**：返回 0 = 成功，非 0 即错误码（`STALE_HANDLE` / `INTERNAL`），
 * 没有 `err` 出参——因为调用方（任意线程）只需要「有没有生效」这一个事实（AC-95 豁免）。 */
int32_t iocomm_runtime_wakeup  (iocomm_runtime_t rt);   /* 任意线程可调用 */

/* ── 本机身份（FR-9.4） ── */

/* 返回本机实际使用的 node_id（自动模式下在 create/start 后才有值）。
 * 任意线程可调用，返回拷贝。AC-9 用它观测「重启后不变」。 */
int32_t iocomm_runtime_node_id(iocomm_runtime_t rt, uint64_t* out_node_id,
                               iocomm_error* err);

/* 取回本机节点名（来自 runtime_config.node_name）。buf 不足时返回
 * ICOMM_ERR_RESOURCE_EXHAUSTED，并由 out_len 给出所需长度（不含 NUL）；
 * 未配置名字时 out_len = 0。**任意线程可调用，返回拷贝**（创建期不可变，
 * 与 runtime_node_id 同理；2026-12-02 N-111）。 */
int32_t iocomm_runtime_node_name(iocomm_runtime_t rt, char* buf, uint64_t buf_len,
                                 uint64_t* out_len, iocomm_error* err);

/* ── 版本 ── */

const char* iocomm_version_string(void);
const iocomm_abi_header* iocomm_abi_version(void);
/* 两者均为静态存储期、任意线程可调、不依赖 Runtime 句柄。
 *   version_string: 纯文本版本串，格式不作契约（供日志 / 现场排查）。
 *   abi_version:    返回**库自身**的 ABI 头——size = sizeof(iocomm_abi_header)；
 *                   abi_major / abi_minor = 库实现的版本（不是宿主头文件的 ICOMM_ABI_* 宏）；
 *                   features = **库侧支持**的能力位，features_required = **库要求宿主**必须懂的能力位；
 *                   返回值恒非 NULL，不区分成功失败（无错误通道）。
 *   2026-11-24 补，mi6。 */
```

> **manual 模式的硬约束**：手动模式下只有一个线程在驱动 loop。在该线程上调用**阻塞型**同步 API 会返回 `ICOMM_ERR_WOULD_DEADLOCK`（见 §6）。**非阻塞的所有权 / 注册类调用不受此限**——`conn_retain` / `conn_subscribe` / `endpoint_accept` / 两个 `*_condition_subscribe` / `runtime_wakeup` 在该线程上**合法**（见 §3.2.1 矩阵与 §6.4 `@special`）。`runtime_drain` 在 manual 模式下不做阻塞排空。

---

## 5. 端点与句柄

### 5.0 配置优先级（**唯一的权威定义**）

同一个通信参数出现在多个结构体里时，按以下优先级生效。**总规则：越具体的作用域优先**
（端点级 > runtime 默认），运行期 `tune_config` 是**作用域最宽的覆盖**：
它作用于「未被端点级显式设置」的全部端点。

| 参数 | 创建期（runtime_config） | 端点级（endpoint_config） | 运行期热更新（tune_config） | 作用域 |
|---|---|---|---|---|
| `send_queue_max` / `recv_queue_max` | ✅ 默认值 | ✅ `queue_limit` 覆盖 | ✅ 只改**未被子端点级显式设置**的端点 | 端点级 > tune |
| `overflow_policy` | ✅ `default_overflow_policy` | ✅ `overflow_policy` 覆盖 | ✅ 只改**未被端点级显式设置**的端点 | 端点级 > tune |
| `max_message_size` | ✅ 默认值 | — | ✅ 全部端点 | runtime → tune |
| `queue_budget_bytes` / `queue_total_bytes` | ✅ 默认值 | ✅ `queue_budget_bytes` 覆盖 | ✅ 全部队列 | 端点级 > tune（**仅** `queue_budget_bytes`；`queue_total_bytes` 无端点级） |
| `max_handles` | ✅ 仅创建期 | — | ❌ | 不可热更新 |
| `heartbeat_ms` / `heartbeat_miss_limit` | — | — | ✅ 仅运行期 | 热更新 |
| `iface_index` | — | ✅ 作用：**端点监听 + 该端点的发送/组播** | ✅ 作用：**全部端点 + 发现** | 见下 |
| `tcp_nodelay` | — | ✅ `tcp_nodelay`（0 = 默认**开**） | ✅ `tcp_nodelay`（0 = 保持）只改**未被端点级显式设置**的端点 | 端点级 > tune |
| `listen_backlog` | — | ✅（0 = 默认 **128**） | ✅（0 = 保持）只改**未被端点级显式设置**的端点 | 端点级 > tune |
| `discovery_heartbeat_ms` / `discovery_lease_ms` | — | — | ✅ | 热更新（**发现配置的单一权威**） |

**规则**：
1. `tune_config` 的 `iface_index` 作用于**全部端点与发现**；`endpoint_config.iface_index` 与 `discovery_config.iface_index` 只作用于各自对象。**若同时设置，以更具体的那个为准**（端点 > 全局）。
2. **发现的心跳/租约的生效顺序**：`iocomm_discovery_start` 时以 `discovery_config.heartbeat_ms/lease_ms` 为**初值**；之后 `tune_config.discovery_heartbeat_ms/lease_ms` 覆盖它（0 = 保持）。`discovery_config` 的这两个字段**只在 `discovery_start` 这一刻生效**，不参与运行期的后续覆盖判断。
3. `tune_config` 中值为 0 表示「保持当前值」；**没有「恢复默认」的语义**（要恢复请重建 Runtime）。**本条只约束 `tune_config`**：`iocomm_endpoint_set_overflow(…, 0)` 的 0 是「**撤销端点级覆盖**」，见该函数注释与 [FR-4.5](../requirements.md)——两处 0 不冲突（2026-11-24 裁决，N-71）。
4. `runtime_config` 中 `driver_mode` / `node_id` / `state_dir` / `node_name` / `log_fn` / `audit_fn` / `max_handles` / `monitor_budget_bytes` 是**创建期参数**，传给 `iocomm_runtime_reconfigure` 不适用（它只收 `iocomm_tune_config`）。
5. **热更新的作用对象**：`tcp_nodelay` 对已建立连接与已监听 socket 立即生效；`listen_backlog`
   **只对新建监听 socket 生效**（`listen()` 之后不可改）——与「`max_message_size` 对已握手连接冻结」
   （架构 §3.2）同属显式例外，理由相同：已生效的参数不可能追溯修改。

### 5.1 本地端点

```c
typedef struct iocomm_endpoint_config {
    iocomm_abi_header hdr;

    const char* name;            /* 端点名。格式与长度见 §5.1a：UTF-8 编码后 **1–255 B**、
                                  * 不得含 NUL、不含空段（`/` 为层级分隔符，不以 `/` 开头/结尾、无 `//`）；
                                  * 违反任一项 → INVALID_ARGUMENT */
    uint64_t    name_len;

    /* 监听地址。**`listen_transport` 与 `listen_addr` 的四格组合（唯一口径）见 §5.1c**：
     * 只填 addr 不填 transport → INVALID_ARGUMENT（不猜默认传输）；两者都不填 = 纯出站端点（不监听）。 */
    const char* listen_transport;  /* "tcp" / "unix" / "pipe" / "inproc"（v1）；"udp" 为 v1.1 */
    uint64_t    listen_transport_len;
    const char* listen_addr;       /* "0.0.0.0:0" / "/run/x.sock" / "\\\\.\\pipe\\x" / inproc 名 */
    uint64_t    listen_addr_len;

    uint32_t flags;              /* v1 **保留字段，无已定义位**；任何非 0 位 → INVALID_ARGUMENT
                                  * （与 §3.3「flags 中的未定义位」同口径）。原 ICOMM_ENDPOINT_UNIQUE 已删除 */
    uint32_t queue_limit;        /* 0 = 用 runtime 默认；同时作用于该端点的发送与接收队列 */

    uint32_t iface_index;        /* 0 = 自动；否则只在该网卡监听/发送 */
    uint8_t  overflow_policy;    /* ICOMM_OVERFLOW_*；0 = 用 runtime 默认 */
    uint8_t  publish_local;      /* 1 = 同时发布到本机注册表（FR-2.6） */
    uint8_t  reserved8[2];

    /* ── 套接字参数（2026-11-04 尾部追加，N-12 / FR-4.8）──
     * 语义按传输：tcp 上两者均生效；unix 上仅 `listen_backlog` 有意义（`TCP_NODELAY` 忽略）；
     * 其余传输（pipe / inproc）上两者均忽略、不报错。 */
    uint8_t  tcp_nodelay;        /* 0 = 用默认（**开**，不是「关」）；1 = 明确开；2 = 明确关；
                                  * 非 0/1/2 → INVALID_ARGUMENT。默认开的理由：工业 IO 是小消息低延迟，
                                  * Nagle 会引入数十毫秒。0 与其它字段一样表「默认」，而本字段的默认值是开 */
    uint8_t  reserved9[5];       /* 补齐 8 B 尾块（1 + 5 + 2），避免隐式尾填充 */
    uint16_t listen_backlog;     /* 0 = 默认 **128**；否则为该监听 socket 的 backlog。
                                  * backlog 溢出表现为连接被拒（对端 connect 超时/被拒），本端无计数可观测 */

    /* ── 队列字节预算（2026-11-18 尾部追加，N-63；0 = 用 runtime 值；
     * **非 0 且 < 1 KiB → INVALID_ARGUMENT**（与 runtime_config 同口径，见 §6.0 / 错误矩阵；2026-11-24 补 mi10）──
     * 覆盖 `runtime_config.queue_budget_bytes`，作用于**该端点的全部队列**
     * （端点发送队列 + 端点接收队列；无主出站连接不受影响，仍用 runtime 值）。
     * **两个方向各算各的**——发送队列与接收队列**各自**受这个上限约束，
     * **不是**两者合计（合计由 `queue_total_bytes` 管，且**不**按端点均分）。 */
    uint64_t queue_budget_bytes;
} iocomm_endpoint_config;

/* C99 分部初始化：未列出的成员自动置零
 * → tcp_nodelay = 0（默认开）、listen_backlog = 0（默认 128）、queue_budget_bytes = 0（用 runtime 值）。 */
#define ICOMM_ENDPOINT_CONFIG_INIT \
  { { sizeof(iocomm_endpoint_config), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 } }

/* **端点级套接字参数的非目标（2026-11-04，N-12）**：v1 **不暴露**内核 TCP keepalive 开关
 * （`SO_KEEPALIVE` / `TCP_KEEPIDLE` / `SIO_KEEPALIVE_VALS`）。半开检测由**应用层心跳**承担
 * （FR-5.3，默认 2000 ms × 3）：内核 keepalive 默认 2 小时，且 WS2016 缺 `TCP_KEEPIDLE`，
 * 把它做成配置项只会给调用方一个「以为是快速检测」的假旋钮。**范围**：应用层心跳只覆盖
 * tcp / unix / pipe；**inproc 两者都不需要**（2026-11-11，D-5 / N-58，见 §5.1b）。需要内核级保活时不在本库范围：
 * 本库不向调用方暴露 fd，无法逐连接设置。 */

/* （原 ICOMM_ENDPOINT_UNIQUE 已移除：跨进程同名一律 CONFLICT，同进程同名 ALREADY_EXISTS，
 *   见架构 §6.4 与 FR-1.4；不再有「可多实例 + 自动改名」的开关。
 *   决策依据见 [ADR-003](../adr/ADR-003-endpoint-name-uniqueness.md)。
 *   原 ICOMM_ENDPOINT_SECRET 已移除：监控改为独立的 iocomm_monitor_*，见 §9） */

int32_t iocomm_endpoint_create(iocomm_runtime_t rt,
                               const iocomm_endpoint_config* cfg,
                               iocomm_endpoint_t* out_ep,
                               iocomm_error* err);

/* 销毁本地端点。语义完整定义如下（此前为空缺）：
 *  1. **名字锁**：立即释放跨进程名字锁（§architecture 6.4），其他进程可马上注册同名端点；
 *     本 Runtime 内同名端点也可立即重建。
 *  2. **入站连接**（本端点的**成员连接**）：全部以**优雅关闭**终止（tcp / unix / pipe 上为 FIN，不是 RST；
 *     inproc 上为断开通知，见 §5.1b）；这些连接上的订阅失效，
 *     **接收队列**中未取走的消息直接丢弃（**不产生 `DROPPED` 记录**——它们在入站时已记过
 *     `RECEIVED`，且销毁端点不是「丢弃事件」）。正在执行的 `accept` 回调会先跑完，之后不再触发。
 *     仍在**握手期**（尚未交付、因而尚无 `accept` 回调）的入站会话一并以 FIN 关闭，不产生回调。
 *     （**inproc 无握手期**，本句只适用于 tcp / unix / pipe。）
 *  3. **出站连接**（`ep_owner == ep` 的连接）：**转为独立队列后继续存活**。销毁时把它们的未发项
 *     迁入各自的连接队列（容量取 runtime 默认），之后照常发出；它们不再计入本端点扇出与
 *     `conn_count(ep)`。要一并关闭请先 `conn_destroy`。
 *     **迁移后其 `ep_owner` 归 0**（成为无主出站连接，2026-12-01 N-97）——此后 `diagnostic_dump` 的
 *     `connections[].ep` 报 `0`、`conn_status` 等凡按端点归属读 `ep` 处一律为 0，溢出策略随之改取 runtime 级（§6.1）。
 *     迁移是**原子**完成的，调用方无感知，不会出现「有连接无队列」的中间态。
 *     **迁移瞬间的队列满**（迁移项数 > 默认容量）：超出部分按**该连接迁移前所属端点**的溢出策略处理
 *     （即 `endpoint_destroy` 时的原端点策略，此点之后才切到 runtime 级）；在返回前完成——`endpoint_destroy` 不因迁移而阻塞。
 *  4. **在途异步发送**：该端点扇出的 `endpoint_send_async` **按 op_id 整组取消**
 *     （与 `send_cancel` 同口径，见 §6.2）：每组 `on_done(code = ICOMM_ERR_CANCELLED)` 恰好一次。
 *     **第 3 条的迁移与取消的先后（唯一口径）**：先迁移、后取消——
 *     已迁到出站连接独立队列的项**不取消**（它们会照常发出）；仍在端点队列里的项整组取消。
 *     一个组同时含两类项时，`on_done` 仍**只触发一次**（整组计）：
 *     **只要有项仍会发出 → `OK`**（部分成功，丢失数见 `queue_dropped`）；**全部项都被取消 → `CANCELLED`**。
 *     这与 §6.1「部分失败报 `OK`」一致，不构成两套口径。
 *  5. **阻塞中的同步发送**（`BLOCK` 策略，§6.1）：被唤醒并返回 `ICOMM_ERR_CLOSED`。
 *  6. **订阅 / 监控者**：挂在**本端点**上的订阅与监控者一并回收（等同 unsubscribe / monitor_close，
 *     但**不产生**审计事件）。连接到它们的回调不再触发。
 *  7. **发送队列**：**未被第 3 条迁移的**剩余消息（即属于**入站成员连接**或已无法投递的项）丢弃，
 *     逐条产生 `DROPPED(PEER_GONE)`（若有监控者）。出站成员连接的消息已随第 3 条迁移，**不在此列**。
 *  8. 函数返回后句柄立即失效；重复调用返回 `STALE_HANDLE`。
 *  **不阻塞**；线程要求与 `conn_destroy` 相同——任意线程可调用，但同一对象的创建/销毁
 *  由调用方串行化（架构 §3.3）。
 *  **「任意线程」不含回调内**（2026-11-09 复核）：回调内调用返回 `WOULD_DEADLOCK`（`@forbid`
 *  无条件禁止销毁端点，见 §6.4）。二者不冲突——前者讲**线程**，后者讲**回调上下文**。 */
int32_t iocomm_endpoint_destroy(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                                iocomm_error* err);

/* 按名字查询本地端点（FR-1.3）。未找到 → NOT_FOUND；名字格式非法 → INVALID_ARGUMENT（非 NOT_FOUND）。 */
int32_t iocomm_endpoint_lookup(iocomm_runtime_t rt,
                               const char* name, uint64_t name_len,
                               iocomm_endpoint_t* out_ep, iocomm_error* err);

/* 枚举本地端点。
 * `iocomm_endpoint_count` **无错误通道**（AC-95 豁免）：`rt` 无效时返回 **0**，
 * 与「没有端点」不可区分——需要区分时改用带 `err` 的 `iocomm_endpoint_get` 探测。
 * `iocomm_endpoint_get` 的 `index` **0 基**，按句柄表**槽位下标升序**（跳过空槽）取第 index 个存活端点；
 * 越界 → NOT_FOUND。 */
uint32_t iocomm_endpoint_count(iocomm_runtime_t rt);
int32_t  iocomm_endpoint_get  (iocomm_runtime_t rt, uint32_t index,
                               iocomm_endpoint_t* out_ep, iocomm_error* err);

/* 唯一性三态（FR-1.5）：区分「空闲 / 本进程持有 / 他进程持有」。
 * **仅用于注册前探测与诊断**——`create()` 的返回值才是权威（架构 §6.4）。 */
typedef enum iocomm_name_state {
    ICOMM_NAME_FREE           = 0,
    ICOMM_NAME_HELD_BY_SELF   = 1,
    ICOMM_NAME_HELD_BY_OTHER  = 2,
} iocomm_name_state;

/* 返回值为 iocomm_name_state（0/1/2）；用 int32_t 承载（见 §1）。
 * **错误时不返回负数**：错误码全部为正（`INVALID_ARGUMENT = 1` …），负数会与之混淆。
 * 因此错误一律通过 `err` 出参报告，返回值为 `0`（= `ICOMM_NAME_FREE`），调用方**必须先检查 err**。
 * **`err` 传 NULL 时无法区分错误与 `NAME_FREE`** —— 传 NULL 前请确认参数已校验。 */
int32_t iocomm_endpoint_name_state(iocomm_runtime_t rt,
                                   const char* name, uint64_t name_len,
                                   iocomm_error* err);

/* 查询本端点实际监听的地址（端口 0 时用于取回系统分配的端口）。
 * inproc 端点返回它的进程内名字。
 *
 * **返回的是「原始监听值」，不是发现表里的「通告值」**（2026-11-04，N-05 口径统一）：
 *  - 通配地址原样保留（`0.0.0.0:<实际端口>`）；端口 0 替换为实际分配端口；
 *  - 发现表 `endpoint_info.addr` 上报的是**可拨号通告值**（通配地址已替换为具体地址，见 FR-8.12 与 §5.2a「地址解析」）。
 * 两者用途不同：排障/自检用本函数，`connect_node` 用通告值。
 * **纯出站端点**（`listen_transport` / `listen_addr` 均空，§5.1c 规则 1）没有监听地址 → `INVALID_STATE`。
 * **缓冲契约**（下列取值**都是合法入参**，与节点名查询不同——后者的 `buf` / `out_len` 传 NULL 是 `INVALID_ARGUMENT`）：
 *   - `buf == NULL` 且 `buf_len == 0` → 仅查询所需长度：`*out_len` 写入所需字节数（不含 NUL）、返回 `OK`；
 *   - `buf` 非 NULL 但 `buf_len < 所需长度 + 1` → `RESOURCE_EXHAUSTED`，`*out_len` **仍写**所需长度（调用方据此扩容重试）；
 *   - 成功时写入 **NUL 结尾**字符串，`*out_len` = 不含 NUL 的长度；
 *   - `out_len == NULL` → `INVALID_ARGUMENT`。
 *   （2026-11-24 补，mi4；「是否允许只查询长度」是本函数与 `runtime_node_name` 的**有意差异**，不是笔误。）
 * **M1 实现状态（2026-12-14）**：已接线。inproc 返回进程内名字；**tcp/unix/pipe 的 bind 尚未落地**，
 *   这三类监听端点返回**配置的原始 `listen_addr`**（如 `"0.0.0.0:0"`，端口 0 **暂不**替换为实际端口）——
 *   PARTIAL，随 bind 落地补全「端口 0 → 实际端口」。纯出站 → `INVALID_STATE` 已生效；Stopped 下可用（只读）。 */
int32_t iocomm_endpoint_local_addr(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                                   char* buf, uint64_t buf_len,
                                   uint64_t* out_len, iocomm_error* err);
```

### 5.1a 端点名格式与长度上限（2026-11-04 定，N-17）

`endpoint_config.name` 是**远端可寻址的身份**（`connect_node` 按 `name` 精确匹配，§5.2a），
也是发现报文 `ENDPOINTS` 的条目内容（[线格式 §8](wire-format.md)）。因此必须给死上限：

| 规则 | 判定 |
|---|---|
| 长度 | **1–255 字节**（`name_len` 计**UTF-8 编码后的字节数**，不是字符数）。`name_len == 0` 或 > 255 → `INVALID_ARGUMENT` |
| NUL 字节 | **不得包含**（`name_len` 范围内出现 `0x00` → `INVALID_ARGUMENT`）。调用方用 `name_len` 定界，库不依赖 `name` 的 NUL 结尾 |
| 层级分隔符 | `/` 供 v2 的层级过滤（ADR-002）预留；**不允许空段**——不得以 `/` 开头或结尾、不得出现 `//` → 否则 `INVALID_ARGUMENT` |
| 编码 | 必须是**合法 UTF-8**（过长编码 / 代理项等非法序列 → 拒绝）→ 否则 `INVALID_ARGUMENT` |
| 大小写 / 规范化 | **不做**：名字按**字节**比较，不做 Unicode NFC/NFD 归一化、不做大小写折叠。由调用方保证一致 |

**为什么是 255 B**：

- 发现线格式 `ENDPOINTS` 的条目用 `name_len(u16)` 编码（[线格式 §8](wire-format.md)），`u16` 上限 65535 远大于 255；255 B 让 `name_len` 永不逼近 `u16` 上限。
- 发现报文单包 ≤ **1400 B**、按条目边界分页（[线格式 §8.1](wire-format.md)）。255 B 的名字 + 传输名（≤ 8 B）+ 可拨号地址（IPv6 字面量 ≤ 45 B；unix socket 路径与 Windows 管道名通常更短，若超长则由 §8.1「单条条目超限不发送」的既有降级路径处理）组成的**单条端点条目远小于 1400 B**，不会触发「单条条目超限 → 不发送并计入 `stats.discovery_oversize`」的降级路径。
- 与 `inproc` 的 `listen_addr`（≤ 255 B，§5.1b）取同一上限，避免调用方在两套命名空间间来回换算。

> **适用范围**：本节的字节规则同时适用于 `iocomm_connect_node*` 的 `endpoint_name` 参数与
> `iocomm_endpoint_lookup` / `iocomm_endpoint_name_state` 的 `name` 参数（它们引用同一个名字空间）。
> 查询类函数收到不合规名字时同样返回 `INVALID_ARGUMENT`（而不是 `NOT_FOUND`）——格式错误与「查无此名」是两类事。

### 5.1b inproc 传输（进程内）

`"inproc"` 连接**同一进程内的 Runtime**（也允许同一 Runtime 连自己的端点），不走 socket / 管道。

| 维度 | 契约 |
|---|---|
| `listen_addr` | 进程内唯一的任意 UTF-8 名字，≤ 255 B，**必填**。与端点名是**两套独立命名空间** |
| 冲突 | 同进程内重名 → `ALREADY_EXISTS`；**跨进程天然隔离**（两个进程可用同一名字而互不相通） |
| 投递 | inproc 是 `Transport` 实现：发送方 loop 从**发送方端点发送队列**取出后，**写入接收方的接收队列**（端点级或连接级，按 §6.1 归属；上限 `recv_queue_max`——端点队列受 `queue_limit` 覆盖，**per-connection 接收队列无独立覆盖项，固定取 Runtime 默认 / 全局 tune 值**，见 §5.0）。**接收队列满 → 写入返回 `WouldBlock`**，消息留在发送队列（与 tcp「内核写缓冲满 → `WouldBlock`」同义）。**写入成功后库必须唤醒接收方 loop**（与 `runtime_wakeup` 同一机制）——否则 manual 模式下接收方不知道有新数据，消息会滞留。回调只在接收方 loop 线程执行，**绝不在 `send` 调用栈内同步回调**；**不引入额外的库内队列** |
| 与 tcp 一致 | 帧结构（消息边界、`sequence`、`original_len`）、**出站大小校验**（`TOO_LARGE`）、端点队列与溢出策略、监控打点 |
| 有意不同 | ① 没有网络地址，`endpoint_local_addr` 返回名字；② **不参与发现**：`publish_local = 1` 时 `endpoint_create` 返回 `INVALID_ARGUMENT`（不做静默空操作）；③ **不跑心跳、不自动重连**（2026-11-11，D-5 / N-58）：不发 `HEARTBEAT` 帧，故 `lively` / `healthy` **恒 `TRUE`**（不读心跳，无从翻转）、`last_heartbeat_ns` **恒 0**、`reconnect_count` 恒 0；`stats.rtt_*` **不产生 inproc 样本**（仅当本 Runtime 只有 inproc 连接时为 0）、`stats.heartbeat_timeouts` / `stats.reconnects` 同理；`connected` / `config_current` 语义与其他传输**完全一致**。**对端卡死**看**发送方发送队列**（接收方不消费 → 接收队列满 → 写入 `WouldBlock` → 发送队列堆积 → 发送方按端点策略丢弃并计 `queue_dropped`；与 tcp「对端不读 → 内核写缓冲满」同一段代码）；**对端 Runtime 销毁 / 连接被关**走直接通知的 `connected = FALSE` + 断开事件（经 loop 任务投递；对端先断→本端收推送与事件，本端先销毁→不再对自己推事件、仅通知对端），连接对象**终结**——**对端先断**时先进入排空窗口、**接收队列取空后**才终结并失效；**本端销毁**时立即终结。此后对旧句柄的调用返回 `STALE_HANDLE`（FR-1.6 兜底），在途异步发送按 §5.2 取消表按触发源报码（本端销毁 → `CANCELLED`，对端断开 → `DISCONNECTED`）；**定序与排空窗口（2026-11-13）**：断开通知经 loop 任务到达，而数据在接收队列——二者**不在同一条 FIFO**。裁定如下：<br>**对端先断** → 连接进入「**已断开、待排空**」窗口：`conn_status` **立即**报 `connected = FALSE`，但**断开事件**推迟到**该连接在当前路由所在接收对象中的「可交付残留」为 0** 之后才推送。**「可交付残留」的唯一定义**：连接级持有（`conn_subscribe` / `conn_recv`）= 该连接自己接收队列中的项；**端点级持有 = 只算该连接在该端点队列中的项**（端点队列里其他存活连接的消息**不**拖延它）；**无论哪级，已从队列取出、但尚未完成交付的项仍计入残留**（订阅模式 = 回调尚未返回；拉取模式 = `conn_recv` 尚未把消息写入 `*out`）——`conn_recv` 与条件回调**跨线程**（前者应用线程、后者 loop 线程），若不把在途项计入，会出现「先推断开事件、后交付数据」的倒序。拉取模式下 `conn_recv` 在残留取空后报 `ICOMM_ERR_DISCONNECTED`；**端点级持有**时路由在端点队列、`conn_recv` 返回 `INVALID_STATE`，该连接的残留取空后断开事件即推送（`endpoint_recv` **不**报断开码——它是聚合视图，连接生死以条件事件为准）。窗口内**句柄仍有效**、**仍计入 `conn_count(ep)`**；事件推送**先于**从成员集合摘除。**谓词一律按「该连接当前路由所在的接收对象」判定**（连接级或端点级，见 §6.1 队列归属）。**窗口内 `endpoint_send` 扇出视窗口内连接为不存在**（暂不计入扇出集合）：若端点内无其他扇出成员 → 按「无成员连接」返回 `NO_RECEIVER` 并产生 `DROPPED(NO_SUBSCRIBER)`；否则只投向其余成员。**窗口无时限**：应用若永不取走残留，该连接与 `conn_count` 计数长期不回收（已知限制，由应用负责消费）。<br>**本端主动销毁**（`conn_destroy` / `conn_abort` / `*_close_graceful`）→ **不进入窗口**：按 [§5.2 子对象随父对象销毁](c-abi.md) 立即丢弃剩余消息、句柄立即失效、不向自己推 `connected = FALSE`。<br>事件推送前的 `connected = FALSE` 与**事件**的时序是两件事（条件值先变、事件后到），与 tcp「socket 已断但仍可读出缓冲数据」同理。见 [线格式 §7](wire-format.md)、需求 FR-3.11 / FR-3.12 |
| 分配 | 编解码后的缓冲**可以移动代替拷贝**交给接收方（零拷贝的主要收益） |
| 完成点 | inproc 的「传输层」就是接收方接收队列：**同步发送成功 / `on_done(OK)` 的完成点 = 消息已写入接收方接收队列**（与 tcp 的「已完整交给传输层」同义；`queue_timeout_ms` 的区间「入队 → 开始写」在 inproc 上是「入队 → 写入接收队列」，**语义不变**） |

> **大小校验为什么不在 inproc 上放宽**：nng 在 inproc 上忽略 `NNG_OPT_RECVMAXSZ`（理由是同地址空间「implicitly trusted」）。
> 本库**有意不同**——保留校验的理由不是安全，而是 ① 有界队列（FR-4.6）要求队列占用有上界，否则「有界」只在部分传输上成立；
> ② 同一 payload 在 tcp / inproc 上行为一致。代价只是每消息一次比较。
> **出站强制；入站超限分支保留同一代码路径**（在 inproc 上不可达），不为 inproc 单独增加分叉。

### 5.1c `listen_transport` / `listen_addr` 的组合语义（2026-11-04 定，N-14）

两个字段是**成对**的。「空」的口径与 §1「显式长度」原则一致：**`NULL` 与 `len == 0` 都算空**
（库一律用 `len` 定界，不看 NUL；`ptr != NULL && len == 0` 视同 `NULL`）。

| # | `listen_transport` | `listen_addr` | `endpoint_create` 结果 |
|---|---|---|---|
| 1 | **空** | **空** | **成功，纯出站端点**——只作 `connect*` 的 `ep_owner` 与 `endpoint_send` 扇出宿主，不监听。`endpoint_local_addr()` 返回 `INVALID_STATE`（没有监听地址可报） |
| 2 | **空** | 非空 | `INVALID_ARGUMENT`——**不猜默认传输**。`listen_addr` 的语法随 transport 而变（`"0.0.0.0:0"` / `/run/x.sock` / `\\.\pipe\x` / inproc 名），无法从字符串可靠推断 |
| 3 | 非空 | **空** | `INVALID_ARGUMENT`——监听地址必填，没有「监听任意地址」的简写；要监听全部网卡就显式写 `"0.0.0.0:0"`。`"inproc"` 同样必填（§5.1b），规则一致 |
| 4 | 非空 | 非空 | 按 transport 校验 `listen_addr` 格式 → 合法则监听；**未知传输名**（不是 v1 的四种）→ `NOT_SUPPORTED`；传输名合法但地址格式非法 → `INVALID_ARGUMENT` |

补充规则：

- 规则 4 中「未知传输名」优先于地址格式校验：非法传输名 + 非法地址 → `NOT_SUPPORTED`，不报 `INVALID_ARGUMENT`。
- 规则 1 的纯出站端点**仍然注册端点名**（参与[架构 §6.4](../architecture.md) 的跨进程唯一性），也仍然可被 `endpoint_lookup` 查到、
  可被 `endpoint_send` 扇出到其 `ep_owner` 连接；只是**不监听**，因此 `connect_node` 解析到它时无 `addr` 可用 →
  发现报文里**不上报**（没有可拨号地址的端点不进入 `ENDPOINTS`）。
- 上述判定全部发生在**注册之前**：任何一格返回错误时，端点名**不会被占用**（与[架构 §6.4](../architecture.md) 的 fail-fast 一致——
  参数非法不会留下需要清理的半个注册）。调用方修正参数后可直接重试。
- `iocomm_connect*` 的 `transport` / `addr` **都是必填**（没有「不监听」的对偶概念）：
  任一为空 → `INVALID_ARGUMENT`；未知传输名 → `NOT_SUPPORTED`。
- inproc 的 `publish_local = 1` → `INVALID_ARGUMENT`（§5.1b）与本表正交：规则 2/3 失败时 `publish_local` 不参与判定。

### 5.2 连接（入站与出站）

**连接与端点分离**：`iocomm_endpoint_t` 是本地具名端点（监听者）；`iocomm_conn_t` 是一条**双向连接**，可能来自 `accept`（入站）或 `connect`（出站）。两者是**独立的句柄空间**。

```c
/* 入站连接回调。在 loop 线程上调用。
 *
 * **交付时点（唯一口径，2026-11-03 N-03）：双向 HELLO 完成后才触发本回调**（tcp / unix / pipe）。
 *   因此：
 *   - peer->peer_node_id 必有真实值（HELLO 携带的对端 node_id），不会为 0；
 *   - 回调内用 conn_send_async(CLOSE_AFTER) 发出的首条 DATA 一定落在双方「可发 DATA」之后，
 *     不会被对端按「未握手 DATA」断链；
 *   - 握手期的连接是库的**内部会话占位**：不分配 iocomm_conn_t 句柄、不占 max_handles 名额、
 *     对应用完全不可见（conn_count / conn_get / 扇出都看不到它）；
 *   - **以下路径不产生 `accept` 回调**：
 *     | 原因 | 连接被关闭 | 是否计入 `protocol_errors` |
 *     |---|---|---|
 *     | **握手层**：握手超时 | 是 | 本端判定：否 |
 *     | **握手层**：版本不兼容 | 是 | 本端判定：否 |
 *     | **握手层**：帧损坏（`MALFORMED`） | 是 | **是**（§2.1） |
 *     | **握手层**：整帧超限（`FRAME_TOO_LARGE`，线格式 §5 规则 3 的长度检查先于帧类型判断） | 是 | 否（本端发出 `ERROR`，§2.1）；入站丢弃计入 `queue_dropped` |
 *     | **握手层**：每端点握手会话数超限（§6.0，N-18） | 是（接受即关） | 否（WARN 日志） |
 *     | **交付层**：交付时句柄表已满（§6.0，N-19） | 是（FIN） | 否（ERROR 日志） |
 *     | **本地动作**：`endpoint_destroy` 关掉仍在握手期的会话（`endpoint_destroy` 规则 2） | 是（FIN） | 否 |
 *     前六行是**对端的连接尝试**被拒；最后一行是**本端主动拆掉自己的端点**，与对端行为无关。
 *     **`protocol_errors` 一律按线格式 §2.1 的唯一口径**：**收到** `ERROR`，或**判定收到的帧**损坏，才计入；
 *     本端**发出** `ERROR` 不计入。因此「握手超时 / 版本不兼容」两行写「本端判定：否」只描述本端先判定并
 *     发送 `ERROR` 的情形；对端先判定并回 `ERROR` 时，本端收到即计入——同一连接两端**各自**计数，不算重复。
 *     日志级别以各出处为准：握手层见 [线格式 §2.1](wire-format.md) / §5 规则 7，交付层与本地动作见 §6.0 与本文 `endpoint_destroy` 规则 2。
 *     **计数口径**：本表「是否计入 `protocol_errors`」一列之外，入站帧被判**超限 / 畸形 / 长度校验失败**一律同时计入
 *     `queue_dropped`（见 §8 `iocomm_stats.queue_dropped`）；本地资源保护（握手表满、句柄表满）两个计数**都不计**。
 *   inproc **不跑 HELLO**，交付时点 = 连接建立即交付；peer_node_id 取对端 Runtime 的 node_id
 *   （同地址空间直接读取，仅在对端 Runtime 已销毁的竞态下为 0）。详见 [线格式 §5 / §7](wire-format.md)。
 *
 * **inbound 是借用句柄，只在本次回调期间有效**（借用语义，见 ADR-002）：
 *   - 什么都不做              → **全部** accept 回调返回后若仍无任何持有动作，库自动收回并以**优雅关闭**拒绝
 *                               （tcp / unix / pipe 上为 FIN；inproc 上为断开通知，见 §5.1b）
 *                               （多次注册时「任一回调完成持有即保留」，见 AC-33；2026-11-05，N-37）
 *   - iocomm_conn_subscribe   → **隐式持有**（订阅即所有权），连接保持打开
 *   - iocomm_conn_retain      → 显式持有。**对未被端点级收消息持有的连接**：用于拉取模式
 *                               （之后可在别的线程 conn_recv），并把投递切到该连接的接收队列；
 *                               **对已由端点级推送/拉取持有的连接**：只做所有权确认（见下方「端点级持有」）。
 *                               **可在回调内调用**，不返回 WOULD_DEADLOCK（矩阵见 §3.2.1）。
 *   - iocomm_conn_send_async  → **仅在 send_options.flags 含 ICOMM_SEND_CLOSE_AFTER 时合法**：
 *                               数据 flush 后优雅关闭，on_done 之后句柄失效；
 *                               未设 CLOSE_AFTER 且未 subscribe/retain → ICOMM_ERR_INVALID_STATE
 *                               （**例外**：本端点已启用端点级订阅/拉取时连接已被持有，不返回该错误）
 *   - iocomm_conn_destroy     → 立即关闭（= 显式拒绝），重复调用返回 STALE_HANDLE
 *
 * **端点级持有**（2026-11-03，N-02）：该端点上已启用 `iocomm_subscribe(ep)` 或
 * `endpoint_recv(ep)` 时，端点在**交付的同一时刻**接管入站连接（交付前它是库的内部会话，
 * 无句柄、不计入扇出与 `conn_count(ep)`——见下方交付时点），回调内无需再调任何持有动作；
 * 此时回调仍会触发（用于观测新连接，**2026-11-05 N-37：这与端点级收消息正交，不构成互斥**），
 * 但回调内对该连接调 `conn_subscribe` 返回 `INVALID_STATE`（已由端点持有）。
 *
 * **此时 `conn_retain` 只做所有权确认、不改投递路由**（2026-11-05，N-38）：返回 `OK`（幂等），
 * 消息**继续进入端点接收队列**，对该连接调 `conn_recv` 返回 **`ICOMM_ERR_INVALID_STATE`**
 * （与 §6.4「先 subscribe 再 recv」同码：这条连接已被端点订阅持有，连接级拉取不可用）。
 * 路由在「端点级持有」成立的那一刻就已定死——若需要连接级拉取，应在端点持有**之前**就选定，
 * 或另开一个不启用端点级收消息的端点（§6.4 末段）。
 *
 * 「什么都不做」与「保存句柄」都会导致回调返回后回收——库无法观测外部变量。
 * 同步 iocomm_conn_send 在回调内会返回 WOULD_DEADLOCK，需在别的线程调用。 */
typedef struct iocomm_peer_info {
    uint32_t size;                 /* 库填写实际 sizeof；调用方读取。结构体**冻结**（§2 末注） */
    uint32_t reserved0;
    uint64_t peer_node_id;         /* tcp/unix/pipe：必有真实值（HELLO 后交付）；inproc：见 §5.2；仅竞态下为 0 = 未知 */
    iocomm_slice address;          /* 对端地址文本，回调期间有效 */
} iocomm_peer_info;

typedef void (*iocomm_accept_fn)(void* user, iocomm_endpoint_t local_ep,
                                 iocomm_conn_t inbound,
                                 const iocomm_peer_info* peer);

int32_t iocomm_endpoint_accept(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                               iocomm_accept_fn fn, void* user,
                               iocomm_subscription_t* out_sub,
                               iocomm_error* err);

/* 出站连接（同步）：阻塞调用者线程；loop 线程上返回 WOULD_DEADLOCK。
 * **返回时点与入站交付对称（2026-11-03，N-03）**：成功返回时**双向 HELLO 已完成**——
 * `out_conn` 立即可收可发（含首条 DATA），`peer_node_id` 必有真实值。**超时口径（唯一）——两段相加**：
 * TCP 建立段最多 `connect_timeout_ms`，握手段固定 5000 ms
 * （线格式 §5 规则 5），**总等待上限 = `connect_timeout_ms + 5000`**。因此调用方设的短超时
 * 只会缩短 TCP 段，**不会**掐断一个可能成功的握手。任一段超时 → 返回 `ICOMM_ERR_TIMEOUT`；
 * 握手失败 / 版本不兼容 → `ICOMM_ERR_DISCONNECTED`。
 * **`connect_timeout_ms = 0` 的含义（2026-12-01，N-98）**：**不设额外的 TCP 建立截止**（与本库「0 = 无截止」的通用约定一致，对照 async 的 `queue_timeout_ms = 0`）——
 * 此时 TCP 段只受**操作系统**的 TCP 连接超时约束（平台相关：Linux 约 2 min、Windows 约 21 s）；
 * 握手段的固定 5000 ms **恒生效、不受本参数影响**，故即便 TCP 段拖长，握手失败仍会在 5000 ms 内收敛。
 * 需要确定上限的调用方应显式传入非 0 值；同步 `connect` 传 0 可能长时间阻塞，**manual 模式建连推荐用 `connect_async`**（见 §5.2 及架构 §3.2）。
 * 因此不存在「返回了但不能用」的半可用连接。
 * ep_owner 指定该连接归属哪个本地端点（用于 endpoint_send 扇出与
 * iocomm_conn_count 过滤）；传 0 表示不属于任何端点（只能点对点使用）。
 * **入站连接不需要（也无法）指定 ep_owner**：被持有后自动归属监听它的端点，见 §5.2 成员资格。
 * **自动重连（2026-11-04，N-06，见架构 §5.2c）**：断开后库按退避重连，**复用同一 `iocomm_conn_t` 句柄**；
 * 断开时在途未发项逐条 `DROPPED(PEER_GONE)`（异步 `on_done(DISCONNECTED)`），**重连不重放**；
 * `sequence` 随新连接从 1 重置；已登记的订阅保持，`peer_node_id` 以新握手结果更新。 */
int32_t iocomm_connect(iocomm_runtime_t rt, iocomm_endpoint_t ep_owner,
                       const char* transport, uint64_t transport_len,
                       const char* addr, uint64_t addr_len,
                       uint64_t connect_timeout_ms,
                       iocomm_conn_t* out_conn, iocomm_error* err);

/* 出站连接（异步）：**manual 模式的唯一建连路径**。
 * 立即返回；连接建立（**双向 HELLO 完成后**，与同步版同口径）、失败、超时、或 Runtime **销毁**时，
 * on_done **恰好触发一次**（`runtime_destroy` 路径下 code = `ICOMM_ERR_CANCELLED`）。
 * **`runtime_stop` 不取消在途建连**（见 §5.2 取消表）：on_done 仍会在建连完成/失败/超时时照常触发一次，
 * 调用方在 stop 后须继续驱动 loop 才能收到它（manual 模式）。
 * `on_done(OK)` 时交付的 conn 立即可收可发，`peer_node_id` 必有真实值。
 * **超时码以 on_done 为载体**：超时走 `on_done(ICOMM_ERR_TIMEOUT)`，版本不兼容/畸形走
 * `on_done(ICOMM_ERR_DISCONNECTED)`——**不是** [线格式 §2.1](wire-format.md)「接收方的观测面」中的 `on_done(DISCONNECTED)`：
 * 那一条描述的是**已建立连接**上的在途发送被协议错误终止，不覆盖建连阶段。
 * 成功时连接经 `on_done(OK)` 的 `conn` 参数交付；其余情况 `conn` 为 0，库内已回收所有资源。 */
int32_t iocomm_connect_async(iocomm_runtime_t rt, iocomm_endpoint_t ep_owner,
                             const char* transport, uint64_t transport_len,
                             const char* addr, uint64_t addr_len,
                             uint64_t connect_timeout_ms,
                             void (*on_done)(void* user, int32_t code,
                                             iocomm_conn_t conn),
                             void* user,
                             iocomm_error* err);

/* 通过发现信息连接（同步 / 异步），语义同上。 */
int32_t iocomm_connect_node(iocomm_runtime_t rt, iocomm_endpoint_t ep_owner,
                            uint64_t node_id,
                            const char* endpoint_name, uint64_t name_len,
                            uint64_t connect_timeout_ms,
                            iocomm_conn_t* out_conn, iocomm_error* err);

int32_t iocomm_connect_node_async(iocomm_runtime_t rt,
                                  iocomm_endpoint_t ep_owner,
                                  uint64_t node_id,
                                  const char* endpoint_name, uint64_t name_len,
                                  uint64_t connect_timeout_ms,
                                  void (*on_done)(void* user, int32_t code,
                                                  iocomm_conn_t conn),
                                  void* user, iocomm_error* err);
```

#### 5.2a `connect_node` 的地址解析规则（2026-11-04 定，N-05）

`iocomm_connect_node*` 只收 `node_id` + 端点名，**不直接接收地址**。由库完成「发现结果 → 可拨号地址」的解析：

| 步骤 | 规则 |
|---|---|
| **0** | **先按 [§5.1a](#51a-端点名格式与长度上限2026-11-04-定n-17) 校验 `endpoint_name`**（1–255 B、合法 UTF-8、无 NUL、`/` 层级无空段）。不合规 → `INVALID_ARGUMENT`，**不进入发现表查找**——格式错误优先于「查无此名」 |
| 1 | 在 discovery 节点表中按 `node_id` 精确查找 `iocomm_node_info`。找不到（未发现 / 已 `LEFT`）→ `NOT_FOUND` |
| 2 | 在该节点的 `endpoints` 数组中按 `name` **精确字节匹配**（区分大小写；不含层级前缀匹配）找成员。没有同名成员 → `NOT_FOUND` |
| 3 | 取该 `iocomm_endpoint_info` 的 `transport` + `addr` 作为拨号目标，等价于调用 `iocomm_connect(ep_owner, transport, addr, …)` |
| 4 | `transport` 是本端未实现的传输（如 v2 对端上报 `"udp"` 而本端为 v1）→ `NOT_SUPPORTED` |
| 5 | 发现条目里的 `addr` **必须是通告值**（见下），库不得在此处再做通配地址替换——替换发生在**发送发现报文的一端**，接收端只使用 |

**`addr` 的语义（唯一口径）**：

- **`iocomm_endpoint_info.addr` = 通告值（可拨号）**，**不是**原始监听值。
  发布端点能力时：若 `listen_addr` 的地址是通配地址（`0.0.0.0` / `[::]`），替换为本端在该报文出口网卡上的具体地址；
  若端口为 0，替换为实际监听端口。组播信标的出口地址取决于 `iface_index`；因此**同一端点在不同网卡上可能通告不同地址**——**优先级为单播路径（`CAP_A` / 单播 `BEACON`）> 组播 `BEACON`**，只有从未收到过单播路径时才用组播值；路径切换写 DEBUG 日志（唯一口径见[线格式 §8](wire-format.md)「同一端点的通告地址」，验收 AC-133；2026-11-24 由「以最近一次收到的报文为准」改为按路径定优先级，避免地址抖动——F-02）。
- **`iocomm_endpoint_local_addr()` = 原始监听值**（通配地址原样保留，端口 0 换成实际端口），供本端排障使用。
- 理由：接收端不知道发送端的监听网卡，只有发送端知道「哪些地址能拨通自己」。在接收端做替换需要猜测源地址并额外记录「信标源 IP」，而 `ENDPOINTS` 是多端点共享一个源地址——发送端替换更简单且唯一。

**失败码汇总**（与 §3.2.1 的 `iocomm_connect_node` 行一致）：节点不存在 / 成员不存在 → `NOT_FOUND`；
transport 不支持 → `NOT_SUPPORTED`；其余同 `iocomm_connect`（`INVALID_ARGUMENT` / `TIMEOUT` / `DISCONNECTED` / `WOULD_DEADLOCK` / `RESOURCE_EXHAUSTED` / `INTERNAL`）。**无 `NO_RECEIVER`**——与矩阵 §3.2.1 的 `iocomm_connect` 行一致：点对点建连不存在「无接收者」（2026-11-24 订正，消除此处与矩阵的假一致）。

> **异步版的一致性**：`iocomm_connect_node_async` 的同步返回只报「参数/句柄/资源」类错误；
> `NOT_FOUND` / `NOT_SUPPORTED` 若在**查找阶段**就能判定，走同步返回（不入队）；一旦开始拨号，
> 后续结果（`TIMEOUT` / `DISCONNECTED`）走 `on_done`。

```c
/* 接管一条连接但**不安排任何收发**（拉取模式）。
 * 这是**单条连接层面**唯一的显式持有动作（subscribe 是推送侧的等价持有；
 * 端点级 `iocomm_subscribe(ep)` / `endpoint_recv(ep)` 是无须逐连接调用的等价持有，见 §5.2）：
 * 在 accept 回调内调用后，该连接不再被自动回收，调用方可在其他线程
 * 对它调用 iocomm_conn_recv。**幂等**：对同一连接重复调用返回 ICOMM_OK，
 * 连接只有一个「C 侧所有权」。持有不与订阅冲突——但订阅与 recv 的
 * 二选一规则（§6.4）照常适用。
 *
 * **可在任意线程调用，含 accept 回调内**（2026-11-05，N-36）：它只改所有权表，
 * 不等待、不投递、不阻塞 ⇒ 矩阵（§3.2.1）里**没有** WOULD_DEADLOCK / TIMEOUT。
 * **retain 之后在回调外调 `conn_subscribe` 合法**（2026-11-05，N-41，与 ADR-002 的
 * 「`retain` 之后订阅是合法需求」一致）——两者是不同通道：retain 决定「谁持有」，
 * subscribe 决定「消息怎么送」，互不取消；但**订阅与 recv 的二选一照常适用**。
 *
 * **已由端点级推送/拉取持有的连接**（2026-11-05，N-38）：本函数只做所有权确认，
 * 返回 OK，**不改变投递路由**——消息仍在端点接收队列，`conn_recv` 对该连接返回
 * `INVALID_STATE`。详见 §5.2「端点级持有」。
 * **并发**：同一连接并发调 `conn_retain` 是安全的（幂等，内部串行化），返回码只取决于该连接是否有效。 */
int32_t iocomm_conn_retain(iocomm_runtime_t rt, iocomm_conn_t conn,
                           iocomm_error* err);

/* 立即关闭一条连接（入站或出站均可）。
 * **子对象随父对象销毁（总表）**：
 *
 * | 销毁 | 受影响 | 不受影响 |
 * |---|---|---|
 * | Runtime | 全部（端点 / 连接 / 订阅 / 监控者 / 快照），逐条 `on_done(CANCELLED)` | — |
 * | endpoint | 挂在它上面的订阅 / 监控者 / **入站连接**（优雅关闭：tcp / unix / pipe 为 FIN，inproc 为断开通知）；名字锁释放 | 出站连接（`ep_owner == ep` 的仍存活，只是不再计入扇出） |
 * | conn | 该连接上的订阅、接收队列剩余消息、在途异步发送 | 端点、其他连接 |
 * | subscription | 只是停止回调；**已入队的消息保留在端点/连接的接收队列里** | 端点、连接、消息 |
 * | monitor | 环与 arena 释放（v1.1）；之后的 `poll` 返回 `CLOSED` | 被监控的连接/端点 |
 *
 * 每条的详细语义见各函数注释；本表只给「谁受谁影响」。
 *
 * **同时触发时的裁决顺序（唯一口径）**：
 * 当多条终止规则命中同一条在途操作时，按下列优先级取**第一条命中的**：
 * **`on_done` 码只取一条**（不同时报告两个码）；**监控记录按该条规则给的那一格**——
 * 「不叠加」指码不叠加，不指监控记录。
 *
 * | 优先级 | 触发 | `on_done` 码 | 监控记录 |
 * |---|---|---|---|
 * | 1 | `runtime_destroy` | `CANCELLED` | 不产生（幂等销毁路径） |
 * | 2 | `endpoint_destroy`（扇出组） | **全部项被取消 → `CANCELLED`；有项迁移到出站连接继续发出 → `OK`**（部分成功，丢失数见 `queue_dropped`；见 `endpoint_destroy` 第 4 条） | 被取消项不产生；**未迁移**的剩余项 `DROPPED(PEER_GONE)`（见 `endpoint_destroy` 第 7 条） |
 * | 3 | `conn_destroy` / `conn_abort` | `CANCELLED` | `DROPPED(PEER_GONE)`（若已入队） |
 * | 4 | `conn_close_graceful`（linger 到期仍未 flush） | `CANCELLED`（本端发起；**已成功写出的项走「正常完成」`OK`、flush 中写失败（对端已断）走规则 6 的 `DISCONNECTED`**——故本行只裁「linger 到期仍未写出」的那部分） | 未发出项 `DROPPED(PEER_GONE)` |
 * | 5 | `CLOSE_AFTER` 触发的关闭（其余在途项） | `CANCELLED`（本端发起；**带 `CLOSE_AFTER` 的那条消息本身 `OK`**，关闭发生在它 `on_done` 之后，见 `iocomm_send_options` CLOSE_AFTER 注释） | — |
 * | 6 | 连接断开（含 `PEER_GONE`） | `DISCONNECTED` | `DROPPED(PEER_GONE)` |
 * | 7 | `send_cancel`（显式取消） | `CANCELLED` | **不产生**（用户主动取消不是丢弃） |
 * | 8 | `queue_timeout_ms` 到期 | `TIMEOUT` | `DROPPED(TIMEOUT)` |
 * | 9 | 正常完成 | `OK` | 无 |
 *
 * **规则 4 / 5 与「正常完成」的关系（2026-12-01，N-93）**：`close_graceful` 与 `CLOSE_AFTER` 都是**先 flush 再关**——
 * 能写出的项按**正常完成**（`OK`）结算、不因「连接随后关闭」被改判；只有**没写出去**的项落到本表的 `CANCELLED`。
 * 这与 `conn_destroy`（规则 3，立即取消、不 flush）的区别正是「能否写完」。
 *
 * **非扇出组的 `endpoint_destroy`（2026-12-01，N-93）**：`endpoint_destroy` 关闭其**入站成员连接**时，这些连接上**各自的**
 * `conn_send_async` 在途项按规则 3（`conn_destroy` 同口径）报 `CANCELLED` + `DROPPED(PEER_GONE)`；
 * 而 `ep_owner == ep` 的**出站连接**的项已按 `endpoint_destroy` 第 3 条迁移到独立队列继续发出，**不在此列**。
 * 本表规则 2 只裁「`endpoint_send_async` 扇出组」，二者不要混。
 *
 * **`runtime_drain` 也不终止在途操作**：它只是等待；manual 模式下返回 `WOULD_BLOCK` 表示还需继续 `run_once`。
 *
 * **`runtime_stop` 不在此表**：它**不终止在途操作**——已登记的 `on_done` 会继续在
 * `run_once` / IO 线程上触发（stop 后不再接收新操作，但已登记的要跑完）。
 * 若 stop 后不再驱动 loop，这些回调**永远不触发**；这是调用方的责任，不是未定义行为。
 *
 * **在途异步发送一律取消**：每条未完成的 send_async 仍恰好触发一次
 * on_done(code = ICOMM_ERR_CANCELLED)（与 AC-27 的 Runtime 销毁路径一致）。
 * 发送缓冲中尚未交给传输层的数据直接丢弃；随后以**优雅关闭**终止（tcp / unix / pipe 上为 FIN，见下方前提；inproc 上为断开通知，见 §5.1b）。
 * **FIN 而不是 RST 的前提**（仅 tcp / unix / pipe）：实现必须先 `shutdown(SHUT_WR)`，再**有界**读完接收缓冲
 * （上限 64 KiB 或 100 ms，先到者）后 `close()`——否则内核因「接收缓冲有未读数据」发 RST，
 * 对端看到的就不是 FIN（AC-33 / AC-33b 会失败）。
 * 不阻塞；任意线程可调用（同一连接的创建/销毁由调用方串行化，架构 §3.3）。重复调用返回 STALE_HANDLE。
 * 「先把缓冲 flush 出去再关」用 conn_close_graceful；
 * 「发完这一条就关」用 ICOMM_SEND_CLOSE_AFTER；
 * 「异常中止」用 conn_abort。
 * M1 实现状态（2026-12-15）：经 loop-plane 互斥同步串行——另一线程正处 run_once(T) 时可等待 ≤T
 * （非严格「不阻塞」，PARTIAL，同 endpoint_destroy 先例）；WOULD_DEADLOCK 本切片不可触发。 */
int32_t iocomm_conn_destroy(iocomm_runtime_t rt, iocomm_conn_t conn,
                            iocomm_error* err);

/* 优雅关闭：先把发送队列里的数据 flush 给传输层，再以 FIN 关闭；
 * 最多等待 linger_ms。**在 loop 线程/回调内调用返回 WOULD_DEADLOCK**。
 * **`linger_ms = 0`（2026-12-01，N-98）**：**不等待 flush 完成**——立即 `shutdown(SHUT_WR)` 并关闭
 * （发送队列里尚未交给传输层的项按 §5.2 取消表规则 4 报 `CANCELLED`）。语义上接近「立即失败但尽量发」，
 * 区别同 `conn_destroy` 的地方仅在于**仍尝试把已在传输层缓冲的字节以 FIN 送出**（而非 RST）。
 * 需要给慢 peer 留 flush 时间的，传 > 0 的值（典型 `5000`）。
 * 返回时句柄失效；在途异步发送的 on_done 按实际结果或 CANCELLED 报告。
 * **inproc 上**：没有内核缓冲，「flush」= 由**发送方 loop** 把发送队列中属于该连接的项全部
 * `write` 进接收方接收队列。**线程归属与 tcp 相同**——flush 由本 Runtime 自己的 loop 推进：
 * owned 模式等 IO 线程收敛；manual 模式下**本函数在 loop 线程上返回 `WOULD_DEADLOCK`**（它是阻塞型 API），
 * 故 manual 应用应在 loop 线程之外调用、并同时有其他线程继续驱动 `run_once`，直到本函数返回。
 * `linger_ms` 在 inproc 上**不作为内核 flush 的等待量**，但仍作为**等待 loop 推进的上限**（因此 `TIMEOUT` 有来源）。
 * **`TIMEOUT` 仍可能出现**：等待 loop 推进的时间超时（manual 模式另一方停止驱动时）。
 * **返回值以 §3.2.1 矩阵为准**（`STALE_HANDLE` / `WOULD_DEADLOCK` / `TIMEOUT` / `INTERNAL`，
 * **无 `INVALID_STATE`、无 `WOULD_BLOCK`**）——句柄有效即任意状态可关闭（2026-12-02 N-107 删 `INVALID_STATE`）；`WOULD_BLOCK` 是 `runtime_drain` 的码，不是本函数的。 */
int32_t iocomm_conn_close_graceful(iocomm_runtime_t rt, iocomm_conn_t conn,
                                   uint64_t linger_ms, iocomm_error* err);

/* 立即断开（RST）：取消在途发送、丢弃全部缓冲、不等 FIN 握手。
 * **异常中止专用**（例如协议层已无法恢复）；正常拒绝入站连接请用
 * conn_destroy（同是立即取消，但以**优雅关闭**终止——tcp / unix / pipe 为 FIN；inproc 为断开通知），避免对端把 RST 误判为网络故障。
 * **inproc 上**：没有 RST 可区分——丢弃发送队列中属于该连接的项并断开。
 * **对端**观测到的是普通断开：对端自身在途异步发送的 `on_done` 报 `DISCONNECTED`
 * （这是**对端**的 on_done 通道；调用方自己的 on_done 按 §5.2 取消表报 `CANCELLED`，两者不要混淆）。 */
int32_t iocomm_conn_abort(iocomm_runtime_t rt, iocomm_conn_t conn,
                          iocomm_error* err);

/* 连接状态（条件集）。
 * **inproc 断开后（2026-11-11，D-5 / N-58）**：**对端先断**时进入「已断开、待排空」窗口
 * （2026-11-13）——`connected` 立即为 `FALSE`，但本函数在**窗口内仍返回 `OK`**、句柄有效，
 * 接收队列取空后才终结句柄；**本端主动销毁**则立即终结、本函数随即返回 `STALE_HANDLE`。
 * 判空口径 = 「该连接在当前路由所在接收对象中的**可交付残留**为 0」（见 §5.1b；已取出但尚未完成交付的项仍计入）。
 * 断开当下在途异步发送**按 §5.2 取消表按触发源报码**
 * （本端销毁 → `CANCELLED`，对端断开 → `DISCONNECTED`）。应用已在断开事件中拿到结论；
 * 重建须重新 `connect*` 拿新句柄。 */
int32_t iocomm_conn_status(iocomm_runtime_t rt, iocomm_conn_t conn,
                           iocomm_peer_status* out, iocomm_error* err);

/* 枚举当前存活连接（可选：按端点过滤，ep=0 表示全部）。
 * **仅能由 loop 线程调用**（架构 §3.3；owned 模式下应用线程调用属 UB）——
 * 任意线程要枚举连接请用 `iocomm_diagnostic_dump`（§8）。 */
uint32_t iocomm_conn_count(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                           iocomm_error* err);  /* count 族：成功与出错都写 err——成功 code=ICOMM_OK 并返回实数，出错置码并返回 0；调用方无需预置 err（§3.1，2026-12-02 N-105） */
int32_t  iocomm_conn_get  (iocomm_runtime_t rt, iocomm_endpoint_t ep,
                           uint32_t index, iocomm_conn_t* out_conn,
                           iocomm_error* err);
```

**发送目标的语义**（消除歧义）：

| 目标 | 语义 |
|---|---|
| `iocomm_conn_t` | **点对点**，发给这一条连接 |
| `iocomm_endpoint_t`（本地监听端点） | **扇出**：发给该端点的全部**成员连接**（它的全部入站连接 + `ep_owner == ep` 的出站连接）；没有成员连接时返回 `NO_RECEIVER` |

> **入站连接的所有权：借用语义**（完整理由见 [ADR-002](../adr/ADR-002-message-addressing-and-ownership.md)）。
> **交付时点**：本借用的起点是「双向 HELLO 完成」，不是「TCP 建立」——握手期的连接由库内部持有，
> 无 `iocomm_conn_t` 句柄、不占 `max_handles`、对应用不可见（见上方 `iocomm_accept_fn` 注释与 [线格式 §5](wire-format.md)）。
> 这与借用语义自洽：回调返回即收回的是**已经完成握手、可以正常收发的连接**，不存在「借出一个还不能用的连接」的窗口。
> `accept` 回调拿到的 `inbound` **只在回调期间有效**；**全部** `accept` 回调返回后若库仍没有观测到任何持有动作，
> 连接被自动收回并以**优雅关闭**拒绝（tcp / unix / pipe 上为 FIN；inproc 上为断开通知，见 §5.1b）（**任一**回调完成持有即保留——同一端点可注册多个 accept 回调，
> 它们按注册顺序各触发一次，生命周期判定在全部跑完后进行；见 AC-33）。持有动作有**三种**：**显式 `conn_retain`**、**隐式
> `conn_subscribe`**、以及**端点级持有**——该监听端点已注册 `iocomm_subscribe(ep)` 或
> `endpoint_recv(ep)` 时，端点在**交付的同一时刻**接管它接入的入站连接（交付前是库的内部会话，见下方交付时点；机制见 §6.4）。
> `conn_send_async` 不是所有权开关——「发一条拒绝就走」用
> `send_options.flags = ICOMM_SEND_CLOSE_AFTER` 表达；不带 `CLOSE_AFTER` 的 `send_async`
> 若同时未持有，返回 `INVALID_STATE`，强制在回调内表态。
> **仅保存句柄不算持有**（库无法观测外部变量），该连接会被回收并返回 `STALE_HANDLE`。
> **无消费者端点（N-24）**：端点既未注册 `endpoint_accept`、也未启用 `iocomm_subscribe(ep)` /
> `endpoint_recv(ep)` 时，入站连接在交付时点**立即关闭**（tcp / unix / pipe 上为 FIN；inproc 上为断开通知，见 §5.1b），不产生 `accept` 回调、
> 不产生任何监控记录/计数，写 `log_fn` 的 **WARN**（含端点名）。
>
> **成员资格**：入站连接被持有后即成为该监听端点的**成员**，参与 `endpoint_send` 扇出与
> `conn_count(ep)`；语义与 `ep_owner == ep` 的出站成员连接相同。**唯一例外是 inproc 排空窗口内的连接**：
> 它仍计入 `conn_count(ep)`、仍受条件订阅覆盖，但**不参与扇出**（见 §5.1b 与需求 FR-5.2 / FR-8.6）。（2026-11-03 修正 N-01：
> 此前「入站连接不归属端点、不参与扇出」的规定已废止——它使纯服务端无法广播。）

> **manual 模式的建连路径**：`iocomm_connect_async` / `iocomm_connect_node_async`。同步版本在 loop 驱动线程上一律返回 `WOULD_DEADLOCK`。
> **`endpoint` 与 `conn` 是两个独立句柄空间**，不能互相替代。

---

## 6. 发送与接收

### 6.0 队列与句柄的默认值（**唯一权威**）

| 参数 | 默认 | 单位 | 说明 |
|---|---|---|---|
| `send_queue_max` | **1024** | 条 | 每个端点的发送队列上限（**条数方向**的约束，不是保证深度） |
| `recv_queue_max` | **1024** | 条 | 每个端点的接收队列上限 |
| `max_message_size` | **1 MiB** | 字节 | 见 §9.3；**上限 1 GiB**；**下限 56 B**（`20` 帧头 + `SEQ`/`TS_SEND`/`SOURCE_NODE` 三项必填 TLV 共 36 B，低于此值则任何 `DATA` 帧都无法通过校验） |
| `queue_budget_bytes` | **64 MiB** | 字节 | **每条**收发队列的字节上限（**与 `max_message_size` 无关**，不与之相乘）。**可被 `endpoint_config.queue_budget_bytes` 覆盖**（N-63） |
| `queue_total_bytes` | **256 MiB** | 字节 | 本 Runtime **全部**收发队列的字节总预算，含在途入站帧缓冲。**无端点级覆盖、不按端点均分**（N-63） |
| `max_handles` | **4096** | 个 | 本 Runtime 内**五类对象句柄合计**（endpoint / conn / subscription / snapshot / monitor），**不含 Runtime 自身**（Runtime 是句柄表的主人，不占名额）；**入站连接只在交付时计入**——双向 HELLO 完成后 `accept` 分配 conn 句柄时才占用；**握手期的内部会话占位不分配句柄、不占名额**（§5.2、线格式 §5）。**槽位按需增长、不按本值预分配**（架构 §5.1），故它是**准入上限**而非内存预留。**上限 `16777215`**（句柄索引 24 位，2026-11-24 N-68）——超过 → `INVALID_ARGUMENT` |

**队列的三层约束（唯一口径，2026-11-18 定，N-62 / N-63）**：

队列上限**同时**受三条独立约束，**全部生效、任一不满足即按端点策略处理**：

```
① 条数          ≤ send_queue_max / recv_queue_max                       （默认 1024 条）
② 单队列字节    ≤ queue_budget_bytes + max_message_size                  （默认 64 MiB + 1 MiB）
                  queue_budget_bytes 取值链：endpoint_config > tune_config > runtime_config
③ 全部队列字节  ≤ queue_total_bytes + max_message_size                   （默认 256 MiB + 1 MiB，无端点级覆盖）
```

**② 是「准入阈值」，③ 是「硬上限」——两者必须都满足才放行**（2026-11-18，N-63）：

| 场景 | ② 单队列预算 | ③ 总量预算 | 结果 |
|---|---|---|---|
| 默认 | 队列 A 已达 64 MiB | 总量 100 MiB / 256 MiB | A 拒收（撞 ②），其他队列不受影响 |
| 端点放宽 | A 的 `queue_budget_bytes = 200 MiB`，已用 200 MiB | 总量 200 MiB / 256 MiB | A 拒收（撞 ②）；其他队列仍可用剩下的 56 MiB |
| 总量先到 | A 预算 200 MiB、仅用 30 MiB | 全部队列合计已达 256 MiB | **A 也拒收**（撞 ③）——任何端点都不能突破总量 |

> **不做「按端点均分」**（N-63）：`queue_total_bytes` 是**先到先得**的水位，不切成每端点固定额度。
> 理由：均分需要知道端点总数，而端点是动态创建的，`max_handles` 只给上界（4096）——
> 均分后每端点只有 `256 MiB / 4096 = 64 KiB`，比一条默认消息还小，设计立刻失效。
> 这与 RabbitMQ 同构：每队列 `x-max-length-bytes`（可选、宽松）+ 全局内存水位（硬顶）。

> **为什么字节上限有两个 `+ max_message_size`**：单条消息不可分割。若一条消息大于当前队列的剩余字节，
> 而队列**为空**，它仍然**无条件入队**（②，见下）；③ 同理。这与 Kafka 的口径一致
> （*"If the first record batch … is larger than this limit, the batch will still be returned to ensure that
> the consumer can make progress."*）。**所以「每队列实际内存上界 = `queue_budget_bytes + max_message_size`」
> 是设计的一部分，不是估算误差。** 队列**非空**时，本条消息必须满足 `已用字节 + 本条 ≤ queue_budget_bytes`。

- **字节上限不再由 `max_message_size` 推导**（2026-11-18 废止旧公式 `min(queue_max × max_message_size, 64 MiB)`）。
  旧公式让「调大单条上限」意外放大队列内存，且使调大单条上限受队列预算反锁（`max_message_size > 64 MiB` 被拒绝）。
  新口径下两者**各自独立可配**：`max_message_size` 最大 **1 GiB**，与队列预算无交叉校验。
  **否决的备选**：保留「创建时校验 `queue_budget_bytes ≥ max_message_size`」——`tune_config` 与端点级覆盖会让
  交叉校验成矩阵，且仍需处理「配置变了之后已有大消息在途」的边界。
- `max_message_size > 1 GiB` → `runtime_create` / `reconfigure` 返回 `INVALID_ARGUMENT`（**上限 1 GiB 而非
  `uint32_t` 满值**：`20 + tlv_len + payload_len` 的求和若逼近 4 GiB 会在实现里越过 `uint32_t`；
  且 1 GiB 单条在千兆网上传输已需 8 秒以上，超出「IO 通信」语义）。
- 触发 ② / ③ 时**按该端点策略处理**（与条数满同口径，见 §6.1）：`DROP_OLDEST` / `DROP_NEWEST` 丢弃并计
  `queue_dropped`；`ERROR` 返回 / 回调 `WOULD_BLOCK`。**不新增错误码**——调用方看到的语义与「队列满」完全一致。
- **在途入站帧缓冲计入 ③**（2026-11-18）：接收方在「已读满 20 B 帧头、判定未超限」到「整帧收完、入队」之间
  持有的缓冲，按已分配字节记入 `queue_total_bytes`。**不单设计数器**——理由见 §9.3（`max_message_size` 放宽到
  1 GiB 后，若不在途计入总量，N 条连接同时建帧可占 `N × max_message_size`）。
- **按需分配**：以上三条都是**记账上限**，不是预留量。端点创建时**不**分配 64 MiB（否则 4096 端点会占 256 GiB），
  队列项按入队时分配、出队时释放（与 §9.3 监控环的「逻辑配额 + 按需分配」同一模式，见架构 §6.1「队列内存模型」）。
- **分配失败**（`malloc` 失败）：按目标端点策略处理，与 ② / ③ 超限同口径；另写 `log_fn` 的 **ERROR**
  （含端点名）。这是唯一不改变 ABI 的处理方式——不新增「内存不足」错误码。
- **默认值下的实际容量**：1 MiB 消息填满队列时是 **64 条**（`queue_budget_bytes = 64 MiB`，无余量），
  下一条消息**只有在队列被取空后才进得去**——即「空队列无条件接受」只覆盖「队列为空」的情形，
  **不**额外增加一条余量。小消息（≤ 64 KiB）时是 **1024 条**（条数先到）。
  **`send_queue_max` 是条数方向的上限，不是保证深度**；`send_queue_max × max_message_size` 也不再是内存上界。
- 内存上界（便于部署侧核算）：**每队列 ≤ `queue_budget_bytes + max_message_size`**，
  全部队列 ≤ `queue_total_bytes + max_message_size`。默认下分别是 65 MiB 与 257 MiB。
  **端点放宽单队列预算不会抬高总量上限**——③ 恒定封顶，所以最坏内存仍受 `queue_total_bytes` 约束。
- 句柄超限：`endpoint_create` / `connect*` / `subscribe` / `conn_subscribe` / `discovery_snapshot_take` / `monitor_open` 一律返回 `ICOMM_ERR_RESOURCE_EXHAUSTED`。
- **握手期内部会话的上限（2026-11-03 定，2026-11-04 补口径 N-18）**：交付前（双向 HELLO 完成前）的入站会话不占 `max_handles`，但**并非无界**——**每端点**并发握手会话数 ≤ `max_handles`（**独立计数器**，与五类对象句柄表互不占用，AC-84 不受影响），超出时**直接关闭新接受的 socket**（不触发 `accept` 回调）。
  **总上限因此是 `端点数 × max_handles`**（默认 4096 × 4096 ≈ 1.7e7）——它是一个**软上界**，不等于「Runtime 全局 fd 上限」。因此：
  - 这条保护真正防的是「**单个端点**被大量半开会话淹没」——被拒的 socket 立刻关闭，不占用任何持续资源；
    它不是句柄名额保护（握手会话本来就不进五类对象句柄表，见上一条），
    **也不是**「Runtime 全局 fd 不会耗尽」——全局 fd 耗尽仍由部署侧的 `ulimit -n` / 系统上限兜底。
  - 若要全局上限，`max_handles` 已经约束了**已交付**连接的总数；握手期会话没有对应的全局旋钮是 v1 的已知取舍（见 `open-questions.md` N-18），v1.1 可按需在 `runtime_config` 尾部追加（尾部追加不破坏 ABI）。
  该拒绝是**本地资源保护**，不是协议错误：**不**计入 `stats.protocol_errors`（该计数只统计接收侧收到 `ERROR` / 判定帧损坏），也**不**计入 `queue_dropped`（被拒 socket 从未入队）；可见性只靠 `log_fn` 的 **WARN**（文本含**端点名**、当前握手会话数与上限，便于按端点聚合），不新增计数——理由是要给这两个既有计数保留唯一含义，宁可少一个可观测量也不让它们变成第二种口径。
- **交付时句柄表已满（2026-11-04 定，N-19）**：双向 HELLO 已完成、但 `accept` 需要新 conn 句柄而句柄表已满时：
  **不交付、不触发 `accept` 回调、立即 FIN 关闭该连接**（不留内部会话，避免长期占 fd），并写 `log_fn` 的 **ERROR**（含端点名与对端地址）。
  与握手表满同口径——**不**计入 `protocol_errors` / `queue_dropped`。选择关闭而不是「排队等句柄」的理由：排队会无限期占用一条已可用的 socket，且在内存压力下（表满往往正是内存/资源紧张）把问题放大。
  **调用方如何自查容量**：`iocomm_conn_count(rt, 0)` 返回**实时存活连接数**（含 `ep_owner == 0` 的连接），但**仅限 loop 线程调用**（架构 §3.3 线程安全契约；owned 模式下应用线程调用属 UB，见 §5.2 函数原型注释与 §8 dump 注释）——应用线程要数连接请用 `iocomm_diagnostic_dump` 的 `"connections"` 数组；**五类对象句柄合计（Runtime 不占）的占用没有公开计数**——调用方须据 `max_handles` 与自己创建的端点 / 订阅 / 快照 / 监控者数量自行估算。两者之差（如"连接数远小于 `max_handles` 却仍被拒"）说明名额被非连接类句柄占住。验收：**AC-113**。
- **每个 Runtime 有独立的句柄表与计数**（AC-80 允许多个 Runtime 并存）。**句柄编码含 Runtime 标签**（§2；架构 §5.1）——把 A 的句柄传给 B 的任何入口**一律返回 `STALE_HANDLE`**，绝不命中 B 的同号对象（2026-11-24 裁决，N-68）；**每进程至多 255 个存活 Runtime**，超出时 `runtime_create` 返回 `RESOURCE_EXHAUSTED`。验收：**AC-129**。

- **Runtime 是「资源隔离的单位」，不是「线程单位」（2026-11-18 澄清，N-64）**：
  - Runtime 持有**自己的**句柄表、队列、连接、订阅、监控者，以及**至多一个**事件循环线程
    （owned 模式自带 1 个；manual 模式**一个都没有**，loop 由调用方线程驱动——见架构 §3.1 / §3.2）；
  - **多个 Runtime 可以跑在同一个线程上**：manual 模式下在同一个循环里依次 `run_once` 多个 Runtime 是合法且
    被支持的形态（AC-80 的「同进程两个 Runtime 互发 inproc」就是它）；owned 模式下每个 Runtime **各占**一个线程；
  - 因此 `max_handles` / `monitor_budget_bytes` / `queue_budget_bytes` / `queue_total_bytes` **全部是 per-Runtime 的**，
    作用域严格等于**一个 Runtime 实例**，**库不做跨 Runtime 的协调**——同进程 N 个 Runtime 就是 N 份独立预算。
  - **部署侧必须自己核算总量**：进程内上界 = `Runtime 数 × (queue_total_bytes + max_message_size)`，再乘进程数；
    括号内默认值 = 257 MiB。**线程数不参与这个算式**——决定因素只有 Runtime 实例个数。
  - 这与 `state_dir` 属主标记（§5.1b，强制「每 Runtime 独立」）是同一取向：v1 不提供进程级 / 主机级的共享配额。

### 6.1 溢出策略（每端点一个队列）

```c
/*
 * **队列归属规则（唯一口径）**：
 *   - **成员连接**（`ep_owner == ep` 的出站连接，以及被监听端点持有的入站连接——见 §5.2）
 *     共用该端点的**一条发送队列**——这是 FR-4.6 的有界资源，
 *     容量 `send_queue_max` **条**，且字节总量 ≤ `queue_budget_bytes + max_message_size`
 *     （`queue_budget_bytes` 可按端点覆盖，默认 64 MiB；§6.0）——**发送队列**的占用上界与连接数无关；
 *     接收方向则是「端点一条 + 每连接各一条」，总数随连接数增长（上界 = `(1 + N) × recv_queue_max`）；
 *   - **每个队列项都携带目标连接句柄**（`conn_send` 填该连接；`endpoint_send` 扇出时为 N 个独立项）；
 *   - **入站连接**：在**交付时点（双向 HELLO 完成）**才可能进入 `accept` 回调，回调内即确定为「拒绝」还是「持有」——
 *     拒绝时**不分配**发送队列；握手期的内部会话占位从不分配 conn 句柄、不占队列与 `max_handles` 名额。
 *     持有后（`conn_retain` / `conn_subscribe` / 端点级订阅）即成为**监听端点的成员**，
 *     与 `ep_owner == ep` 的出站连接**共用该端点的发送队列**，参与 `endpoint_send` 扇出与 `conn_count(ep)`。
 *     **`CLOSE_AFTER` 不是持有动作**（FR-8.8「发送不是所有权开关」）：它只把连接保持到数据 flush
 *     完毕并立即关闭，因此**不产生成员资格**、不参与扇出、不分配发送队列。
 *     > 2026-11-03 修正 N-01：此前「按不归属端点处理、各自一条队列、不参与扇出」的规定已废止——它使纯服务端无法广播。
 *   - 不归属任何端点的连接（`ep_owner == 0` 的出站连接）各自有一条**发送队列 + 接收队列**，
 *     条数容量取 runtime 默认，字节预算同 §6.0（`queue_budget_bytes` / `queue_total_bytes` 一视同仁）；
 *   - 接收方向：端点一条接收队列，连接一条接收队列（同样带归属）；
 *   - 溢出策略按端点取一个值，作用于该端点队列及其连接队列（ADR-002）。
 *     **无主连接（`ep_owner == 0`）没有所属端点**，其溢出策略取 **runtime 级 `default_overflow_policy`**
 *     （创建期），并受 `tune_config.overflow_policy` 热更新——即与「未被 `endpoint_set_overflow` 显式覆盖的端点」
 *     完全同源（§5.0 优先级链的 runtime/tune 两级）；`endpoint_set_overflow` 对它**不适用**（无端点句柄可传）。
 *     （2026-12-01，N-96：此前只说容量、未定策略。）
 *
 * **字节记账口径（2026-11-18，N-62）**：
 *   - 每项按**入队时的 payload 字节**记账（`iocomm_slice.len`，**不含**帧头与 TLV），出队时全额归还；
 *   - 扇出的 N 个独立项**各记一份**（它们各自持有 payload，不是共享的）；
 *   - 在途入站帧缓冲（已分配、未入队）记入 `queue_total_bytes`，**不**记入 `queue_budget_bytes`
 *     （它不属于任何一条队列，也就没有「这条队列」可归）；
 *   - `max_message_size` 是**整帧**口径（§9.3），与本处的 payload 口径**不同**——两者不可混算。
 *
 * **`connect_async` 未完成时 `conn_destroy`**：此时尚无 conn 句柄可供销毁——
 *   只能用 `runtime_destroy` 或 `runtime_stop`（后者不终止，见下节裁决表）。
 *   `conn_destroy` 只接受已建立的连接句柄。
 *
 * **`conn_destroy` 如何精确取消**：扫描该连接所属队列，摘除 `target == conn` 的项。
 * 因此「每条未完成的 send_async 恰好触发一次 CANCELLED」（AC-76）可实现，且代价只与队列长度相关。
 *
 * **代价一：慢 peer 挤占共享容量**（与 ZeroMQ 的 per-peer HWM 相反，属有意取舍）。
 * 一条连接写不动时，它的项会占满共享队列，**其他连接的新消息因此遭遇溢出策略**——
 * 这是真正的跨连接影响，且与策略有关：
 *   - `DROP_OLDEST`：被丢的是**队头**（通常是慢 peer 自己的旧项），其他连接的新消息能进队；
 *   - `DROP_NEWEST`：被丢的是**其他连接的新消息**——跨连接影响最直接；
 *   - `ERROR`：其他连接的新消息被拒（`BACKPRESSURE`）。
 * 与 FR-4「慢消费者不阻塞发布者」一致，但**不等价于**「不影响其他连接」。
 * 需要几何隔离时把它们拆成不同端点；严格 per-peer 隔离不在 v1 范围。
 *
 * **代价二：队头阻塞**。队列严格 FIFO、不分连接轮转——队头项所属连接写不动时，
 * 后续项**不会**跳过（跳过会破坏同一连接内的顺序，而顺序是 per-connection `sequence` 的前提；2026-11-24 订正术语，F-15）。
 * 这是共享队列模型的必然结果，不是实现缺陷。
 *
 * 一个端点 = 一条发送队列 + 一条接收队列 + 一个策略（ADR-002）。
 * 「过程数据 / 报警 / 命令」需要不同策略时，用**三个端点**表达。
 * 枚举从 1 开始：0 表示「用默认 / 保持当前值」，zero-init 不会静默变成 BLOCK。
 * 值在 ABI 上由 uint8_t 承载（见 §1），枚举本身只提供符号名。 */
typedef enum iocomm_overflow_policy {
    ICOMM_OVERFLOW_BLOCK       = 1,  /* 同步发送真阻塞至 timeout_ms；异步/接收路径退化为 ERROR 策略（返回/回调 WOULD_BLOCK） */
    ICOMM_OVERFLOW_DROP_OLDEST = 2,  /* 丢最旧（keep-latest，过程数据常用） */
    ICOMM_OVERFLOW_DROP_NEWEST = 3,  /* 丢最新 */
    ICOMM_OVERFLOW_ERROR       = 4,  /* 报错 / 丢弃并计数（命令、报警常用） */
} iocomm_overflow_policy;

/* 运行期设置某端点的策略（等价于 endpoint_config.overflow_policy，用于创建后调整）。
 *
 * `policy` 取 1–4（ICOMM_OVERFLOW_*）。设置成功后该端点进入「端点级显式设置」状态，
 * 此后 `tune_config.overflow_policy` 的热更新**不再作用于它**（§5.0 优先级表）。
 *
 * `policy = 0` = **撤销端点级覆盖**（2026-11-24 裁决，N-71）：清除该端点的「显式设置」标志，
 * 使其回落到**当前生效的 runtime 级值**——`tune_config.overflow_policy` 设置过则用它，
 * 否则用创建期 `runtime_config.default_overflow_policy`；之后 tune 的热更新重新作用于该端点。
 * 这是 `set_overflow` 专有的语义，**不改变 §5.0 规则 3**（那条约束的是 `tune_config` 的 0）。
 *
 * 其余值 → INVALID_ARGUMENT；句柄失效 / 属于其他 Runtime → STALE_HANDLE。
 * 只影响此后入队判定的策略，**已在队列中的消息不追溯处理**。验收：AC-130。 */
int32_t iocomm_endpoint_set_overflow(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                                     uint8_t policy, iocomm_error* err);
```

> **心跳不走端点发送队列**：心跳是**连接级控制帧**，直接由连接自己的发送路径发出，
> 不经过端点队列、不受端点溢出策略影响、也不产生 `SENT` / `DROPPED` 记录。
> 否则慢 peer 会让心跳排在其数据后面 → `Lively` 误判为 False。
>
> **心跳的背压**：对端不读时心跳**最多缓存 1 条**（只保留最新序号），覆盖旧的——心跳是「最新状态」，
> 丢旧的没有语义损失。连续 `heartbeat_miss_limit` 次**发送失败**只计数、**不单独判死**——
> `Lively` 的唯一判据是「判定窗口内发出的 `hb_seq` 没有被 `HEARTBEAT_ACK` 回填」（见架构 §6.2；
> 即**双向确认**：只看「有没有收到对端心跳」会漏掉单向故障），发送失败会自然导致对端收不到、
> 进而触发该判据。两者不要混用。
> **计数口径**：心跳**计入** `stats.bytes_sent` / `bytes_received`，**不计入** `messages_sent` / `messages_received`。
>
> **`BLOCK` 只在同步发送的调用者线程上真阻塞**（最多到发送的 `timeout_ms`，超时返回 `ICOMM_ERR_TIMEOUT`，见下方 §6.2b）。
> 在**异步发送**与**接收侧入队**上，`BLOCK` 一律自动退化为 `ERROR`：本库的异步卖点是「立即返回」，
> 在调用方线程阻塞等于把异步用成同步；接收侧入队发生在 loop 线程，真阻塞会让唯一的事件循环自锁。
> 这是**运行时保护**，不是配置错误。
>
> **`ERROR` 的返回码与计数**：入队失败返回 `ICOMM_ERR_WOULD_BLOCK`；本表所列的运行期丢弃/拒绝都计入 `iocomm_stats.queue_dropped`（值定义见 §8 `iocomm_stats.queue_dropped`）。
> 同步发送直接返回该码；异步发送通过 `on_done(code = ICOMM_ERR_WOULD_BLOCK)` 报告。
>
> **接收侧**共用同一端点的策略；`BLOCK` 永不生效，`ERROR` 的语义固定为「丢弃 + 计数 + 产生
> `DROPPED(reason = QUEUE_FULL)`」，**不关闭连接**（接收侧没有可返回失败的调用方）。
> **限定（2026-11-13，D-5 / N-58）**：这句话默认「接收侧的数据由 socket 读事件产生」。**inproc 不同**——
> 写入接收队列的是**发送方 loop**（`Transport::write` 直接写接收队列），它**有**一个可返回失败的位置：
> 队列满时 `write` 返回 `WouldBlock`，**不写、不丢**，由**发送方**的发送队列按端点策略处理。
> 故 inproc 上「接收侧丢弃」不可达；`BLOCK` 在 inproc 发送队列上的表现与 tcp **完全一致**——**同步发送真阻塞至
> `timeout_ms`（超时 `ICOMM_ERR_TIMEOUT`）**、**异步发送退化为 `ERROR`（`on_done(WOULD_BLOCK)`）**，
> 即「退化为 `ERROR`」这一步才产生 `WouldBlock`，`BLOCK` 本身在同步路径上不会以 `WouldBlock` 返回。
> 接收队列满时**由发送方的发送队列承担溢出与计数**。
>
> **两个 reason 的分界（唯一口径）**：分界依据是**策略**，不是方向。
> - 队列满 + `DROP_OLDEST`：旧项**曾被接受**、后被挤出 → `QUEUE_FULL`（发送侧、接收侧都适用）
> - 队列满 + `DROP_NEWEST`：**新消息从未被接受** → **仍记 `QUEUE_FULL`**（理由：按**策略**分界而非方向，见 §6.1；实现者不要因「未被接受」改记为 `BACKPRESSURE`）
> - 队列满 + `ERROR` → 消息**未被接受** → `BACKPRESSURE`；接收侧没有可返回失败的调用方，
>   按 §6.1 固定为「丢弃 + 计数 + `DROPPED(QUEUE_FULL)`」，因此 `BACKPRESSURE` 实际只出现在发送侧。
>   **inproc 限定（2026-11-13）**：inproc 的接收队列由发送方 `write` 写入，满时 `WouldBlock` 回到发送侧，
>   故「接收侧丢弃」不可达、`BACKPRESSURE` 仍只出在发送侧——**结论不变，但理由不同**（见本节开头的 inproc 限定）。
>
> **失败源的优先顺序**见上方「入队前失败」表：连接已断优先于队列满。

> **扇出的部分失败**：`iocomm_endpoint_send` 若只有部分连接入队成功，**返回 `ICOMM_OK`**，
> 由 `out_delivered < N` 表达部分成功；若全部失败则返回 `ICOMM_ERR_WOULD_BLOCK`。
> 异步 `endpoint_send_async` 同样以 `on_done(ICOMM_OK)` + 计数表达部分失败。

### 6.2 发送

```c
typedef struct iocomm_send_options {
    iocomm_abi_header hdr;
    uint8_t  flags;              /* ICOMM_SEND_* */
    uint8_t  reserved8[7];
    uint64_t correlation_id;     /* 可选，0 = 无 */
    /* 排队超时（**仅异步发送**）：从入队成功到开始写传输层的上限。
     * 0 = 无截止（默认；**异步特有**，与同步 `timeout_ms` 的 0 义不同，见 §6.2b）。
     * 开始写之后不再受此超时约束——
     * 字节流中途截断只能 RST 掉整条连接，那属于 conn_abort 的职责。
     * 超时 → 消息出队 → on_done(ICOMM_ERR_TIMEOUT) + DROPPED(TIMEOUT)。
     * 同步发送的截止时间由函数参数 timeout_ms 给出，本字段被忽略。 */
    uint64_t queue_timeout_ms;
} iocomm_send_options;

#define ICOMM_SEND_OPTIONS_INIT \
    { { sizeof(iocomm_send_options), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 }, \
      0, {0}, 0, 0 }

/* 全部数据交给传输层后以 FIN 优雅关闭连接。
 * 只对 conn_send / conn_send_async 有效：扇出（endpoint_send*）返回 INVALID_ARGUMENT。
 * 与 conn_retain 冲突时**关闭优先**：数据 flush 后连接即关闭，持有者随后拿到 STALE_HANDLE。
 * 关闭发生在 on_done 之后——on_done 报告的是「数据已交给传输层」，不等待对端确认。 */
#define ICOMM_SEND_CLOSE_AFTER 0x01u
/* **inproc 上的等价物（2026-11-13）**：inproc 没有 FIN / RST，关闭由库直接通知对端——
 *   关闭动作 = **数据全部 `write` 进接收方接收队列之后**发断开通知，语义与 tcp 的「flush 后 FIN」
 *   相同（链路层顺序：先数据、后断开）。
 * **`conn_close_graceful(linger_ms)` 在 inproc 上**：flush 边界 = 发送队列中属于该连接的项；
 *   `linger_ms` 的「等内核 flush」含义只对 tcp / unix / pipe 适用；inproc 上不等待内核，
 *   **仍作为等待 loop 推进的上限**（`TIMEOUT` 的来源，见 `iocomm_conn_close_graceful` 注释）。
 * **`conn_abort` 在 inproc 上**：立即丢弃发送队列中该连接的项并断开，对端观测面与「对端断开」相同
 *   （`DISCONNECTED`）——inproc 没有 RST 可区分。 */
/* CLOSE_AFTER 与失败路径的裁决：
 *   - 消息**成功交给传输层** → on_done(OK) **之后**发 FIN；
 *   - 消息**入队前失败**（TOO_LARGE）→ 同同步返回报告，**连接保持打开**（没有数据要「发完」）；
 *   - 消息**入队前因连接已断/队列满失败** → 连接本就要断或该 op 被拒，**不改变连接状态**；
 *   - 消息**入队后被丢弃**（DROP_OLDEST 丢中它 / 排队超时）→ 该 op 报对应码，连接保持打开；
 *   - **`accept` 回调内**用 CLOSE_AFTER 时：**入队前的失败仍走同步返回**（该连接随后关闭，
 *     因为回调返回后无人持有）；**入队后**的失败（被丢弃 / 排队超时）走 `on_done`，随后 FIN。 */

/* 异步发送到一条连接（点对点）。
 * payload 在调用返回时立即拷贝入队，调用方可在返回后释放。
 * **完成点**：on_done(OK) 表示该消息**已完整交给传输层**（OS 已接受），
 * 不表示对端已收到。同步发送的成功返回是同一含义（FR-6.1）。 */
int32_t iocomm_conn_send_async(iocomm_runtime_t rt, iocomm_conn_t conn,
                               const iocomm_send_options* opt,
                               iocomm_slice payload,
                               void (*on_done)(void* user, int32_t code,
                                               uint64_t op_id),
                               void* user, uint64_t* out_op_id,
                               iocomm_error* err);

/* 异步扇出到一个本地端点当前的所有连接。
 * 无连接时：on_done(code = ICOMM_ERR_NO_RECEIVER)，且若该端点有监控者，
 * 产生一条 DROPPED(NO_SUBSCRIBER)（FR-10.3 的 no_subscriber 原因）。
 * 码与记录是同一事件的两种视图，不互相替代。
 *
 * **部分失败**：`on_done` 只有单个 `code`，无法表达「7 条成功 3 条失败」。因此：
 *   - `code = ICOMM_OK` ⇔ **全部**目标连接都成功入队；
 *   - `code = ICOMM_ERR_WOULD_BLOCK` ⇔ **全部**失败（部分失败不会报这个码）；
 *   - 部分失败报 `ICOMM_OK` + 通过 `iocomm_stats.queue_dropped` 反映丢失数；
 *   - 需要逐连接结果时用 **`conn_send_async` 逐条发**，或用监控环的 `DROPPED` 记录。
 * 这与同步版（`out_delivered < N`）的信息量**不等价**——这是异步扇出的已知取舍。 */
int32_t iocomm_endpoint_send_async(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                                   const iocomm_send_options* opt,
                                   iocomm_slice payload,
                                   void (*on_done)(void* user, int32_t code,
                                                   uint64_t op_id),
                                   void* user, uint64_t* out_op_id,
                                   iocomm_error* err);

/* 取消一个未完成的异步发送。on_done 仍会被调用一次，code = CANCELLED。
 * `op_id` 对 `conn_send_async` 是「一条消息」；对 `endpoint_send_async` 是**整组**：
 * 取消会移除该组中尚未开始写的全部队列项，`on_done` 仍只触发**一次**（整组计）。
 * 已经开始写的项不取消（与排队超时同口径，见 §6.2b）。
 *
 * **`op_id` 的唯一性（2026-11-04，N-10）**：
 *  - **作用域 = 每个 Runtime**（不是每连接 / 每端点）。两路 `send_async` 产出的 `op_id` 互不相同；
 *  - **单调分配、永不回绕**（与 `capture_id` 同口径）：从 1 起递增，`send_cancel` 因此不会误伤
 *    一个复用了同一 ID 的历史操作；
 *  - **耗尽**（64 位空间用完）→ `send_async` 返回 `RESOURCE_EXHAUSTED`，不静默回绕。
 *    按 10 万条/秒估算需约 580 万年，实际不可达，但语义必须唯一。
 *
 * **`send_cancel` 对各类 `op_id` 的返回**：
 *  | `op_id` 状态 | 返回 |
 *  |---|---|
 *  | 未完成、已成功取消 | `ICOMM_OK`；该 op 的 `on_done(CANCELLED)` **仍会触发**（恰好一次） |
 *  | 已完成（`on_done` 已触发） | `ICOMM_ERR_NOT_FOUND`，**不再**触发 `on_done` |
 *  | 已被取消过 | `ICOMM_ERR_NOT_FOUND`，**不再**触发 `on_done`（幂等失败） |
 *  | 从未在此 Runtime 分配过 | `ICOMM_ERR_NOT_FOUND` |
 *
 *  **作用域是本 Runtime**：`op_id` 里不含 Runtime 标识，两个 Runtime 各自从 1 编号必然重号。
 *  因此 `send_cancel(rt, op_id)` 的**唯一判据是「rt 自己的操作表里有没有这个 id、处于什么状态」**，
 *  完全由上表决定；「这个数值原本属于哪个 Runtime」不是判据。所以把 A 的 `op_id` 传给 B **不在契约内**：
 *  若 B 恰好有同号操作，就会真的取消 B 的那个操作——这正是 `op_id` 不可跨 Runtime 使用的原因。
 *  实现上不额外编码 Runtime 标识：那会让 `op_id` 不再是简单计数器，且对正确用法毫无收益。 */
int32_t iocomm_send_cancel(iocomm_runtime_t rt, uint64_t op_id,
                           iocomm_error* err);

/* 同步发送（点对点）：阻塞调用者线程；loop 线程上返回 WOULD_DEADLOCK。
 * M1 实现状态（2026-12-15）：inproc 已接线；无发送队列/溢出策略——接收队列满直接 WOULD_BLOCK，
 * timeout_ms 与 queue_timeout_ms 忽略（PARTIAL）；CLOSE_AFTER 成功即关闭并清接收槽。 */
int32_t iocomm_conn_send(iocomm_runtime_t rt, iocomm_conn_t conn,
                         const iocomm_send_options* opt,
                         iocomm_slice payload,
                         uint64_t timeout_ms,   /* 0 = 只尝试一次 */
                         iocomm_error* err);

/* 同步扇出。out_delivered = **已完整交给传输层**的连接数（不等于对端已收到）；
 * N=0 时返回 ICOMM_ERR_NO_RECEIVER。
 * M1 实现状态（2026-12-15）：inproc 已接线；CLOSE_AFTER → INVALID_ARGUMENT；timeout_ms 忽略（PARTIAL）。 */
int32_t iocomm_endpoint_send(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                             const iocomm_send_options* opt,
                             iocomm_slice payload,
                             uint64_t timeout_ms,
                             uint32_t* out_delivered, iocomm_error* err);
```

### 6.2b 超时口径（同步 / 异步）

| 路径 | 计时起点 | 计时终点 | 超时结果 |
|---|---|---|---|
| **同步**（`conn_send` / `endpoint_send`） | 调用进入 | 数据**完整交给传输层**（或返回） | 返回 `ICOMM_ERR_TIMEOUT` |
| **异步**（`*_send_async`） | 入队成功 | **开始写**传输层 | `DROPPED(TIMEOUT)` + `on_done(ICOMM_ERR_TIMEOUT)` |

- `opt->queue_timeout_ms` **只对异步生效**；同步的截止时间只由参数 `timeout_ms` 给出（`0` = 只尝试一次）。
- **开始写之后不再超时**：从「帧的第一个字节交给传输层」起就不再受 `queue_timeout_ms` 约束。
  ① **若已写出部分字节**，中途放弃只能 RST 整条连接（帧已残缺），那属于 `conn_abort`；
  ② **若一个字节都还没写出**，取消本可允许，但「开始写」与「写出首字节」之间的窗口不可观测，
  为保持唯一口径统一以「开始写」为界。超时只用于「排队等不到写机会」，不用于「写得太慢」。
- **两个 `timeout_ms` 不同名**：同步参数 `timeout_ms = 0` 是「只尝试一次」，异步字段 0 是「无截止」。所以字段叫 `queue_timeout_ms`，不叫 `timeout_ms`。
- `on_done(OK)` 的完成点与同步成功返回**相同**——都是「已交给传输层」，不是「对端已收到」。
  **inproc 的「交给传输层」= 已写入接收方接收队列**（§5.1b「完成点」），与 tcp 的「OS 已接受」对位。

### 6.3 接收

```c
typedef struct iocomm_message {
    uint32_t size;               /* 库填写实际 sizeof；调用方读取。结构体**冻结**（§2 末注，2026-11-20 N-66） */
    uint32_t reserved0;

    iocomm_slice payload;        /* 仅在回调期间 / 下一次 recv 前有效 */

    iocomm_conn_t from;          /* **来源连接**（可用来回复） */
    uint64_t source_node;        /* 来源 NodeId */
    uint64_t sequence;           /* **每来源连接**的单调序号（不是 node 级全局序号）；重连后新连接从 1 重计，
                                  * 断开前后不可比——跨重连顺序靠 `correlation_id`（N-06，架构 §5.2c） */
    uint64_t timestamp_ns;       /* 发送方事件时间 */
    uint64_t correlation_id;     /* 0 = 无 */

    uint8_t  clock_synced;       /* 时间戳所在时钟是否已同步。**v1 恒为 0**——本库不做时间同步
                                  * （PTP/NTP 不在范围内），因此没有任何路径会把它置 1。
                                  * 字段与线格式 `CLOCK_SYNCED` tag 保留给 v2；调用方必须按 0 处理，
                                  * 不得据此认为「两端的 timestamp_ns 可比」（跨机比较本就不可信，
                                  * 见架构 §6.5）。排序以 `sequence` 为权威，不以时间为权威。 */
    uint8_t  reserved1[7];
} iocomm_message;

#define ICOMM_MESSAGE_INIT { sizeof(iocomm_message), 0, {NULL,0}, \
                             0, 0, 0, 0, 0, 0, {0} }

/* 订阅推送。ep 是**本地监听端点**，接收其**全部入站成员连接**的消息。
 * **端点级持有（唯一口径，2026-11-03 N-02）**：在该端点启用本订阅（或 `endpoint_recv(ep)`）后，
 * 该端点接入的入站连接在**交付的同一时刻**由端点接管，**不再需要**在 accept 回调内
 * 调 `conn_retain` / `conn_subscribe`——**但调了也不报错**：`conn_retain` 返回 `OK`（只确认所有权，
 * 不改路由），`conn_subscribe` 返回 `INVALID_STATE`（已由端点持有）。见 §6.4 `@special` 与 AC-119；`accept` 回调本身仍会触发，仅用于观测新连接。
 * 未注册 `endpoint_accept` 时，入站连接同样由本订阅隐式持有并正常投递——
 * 这是「只读端点、不关心单条连接」的服务端主用法。
 * 与 `conn_subscribe` 的关系：端点级订阅对**此后接入**的成员连接生效；
 * 已存在的入站连接需按 §6.4 的端点/连接互斥规则另行判定。 */
typedef void (*iocomm_message_fn)(void* user, iocomm_endpoint_t ep,
                                  const iocomm_message* msg);

int32_t iocomm_subscribe(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                         iocomm_message_fn fn, void* user,
                         iocomm_subscription_t* out_sub, iocomm_error* err);

/* 订阅**单条连接**的入站数据（入站或出站均可；双向通信）。 */
int32_t iocomm_conn_subscribe(iocomm_runtime_t rt, iocomm_conn_t conn,
                              iocomm_message_fn fn, void* user,
                              iocomm_subscription_t* out_sub,
                              iocomm_error* err);

/* 取消订阅：带超时（FR-6.3）。**返回时该订阅的回调不再执行（join 语义）**。
 * loop 线程（含回调内）调用返回 WOULD_DEADLOCK——**唯一例外**：在**本订阅自己的回调内**
 * 取消本订阅返回 ICOMM_OK，语义为「本次回调跑完后不再触发」（见 §6.4 @special）。
 * 该例外是 AC-5 的显式豁免，不适用于取消其他订阅。
 * **`timeout_ms = 0`（2026-12-01，N-98）**：**不等待正在执行的回调跑完**——把句柄标记为失效后立即返回
 * （非本订阅回调内时）；若此刻恰有该订阅的回调在跑，它**跑完**才真正停（不强制中断）。要在返回时**保证**
 * 已无该订阅回调在跑（严格 join），必须传 > 0 的值，等满仍不收敛 → `ICOMM_ERR_TIMEOUT`、订阅仍标记失效。 */
int32_t iocomm_unsubscribe(iocomm_runtime_t rt, iocomm_subscription_t sub,
                           uint64_t timeout_ms, iocomm_error* err);

/* 拉取式接收（与 subscribe 二选一，见 §6.4）。
 * 端点级 recv 的隐式持有规则与 `iocomm_subscribe(ep)` 相同（见上）：
 * 启用后，该端点的入站连接在**交付时**由端点接管，消息进入**端点接收队列**。
 * **成员连接的 `conn_recv` 不可用**（2026-11-05，N-38）：这些连接的消息在端点队列里，
 * 对它们调 `conn_recv` **立即返回** `ICOMM_ERR_INVALID_STATE`（**不等待** `timeout_ms`；与 §6.4
 * 「先 subscribe 再 recv」同码）；`conn_retain` 对此**不改变路由**。
 * **与 `WOULD_DEADLOCK` 的优先级**：两者同时成立时（loop 线程 + 已由端点持有）**返回 `INVALID_STATE`**——
 * 它是**静态前置条件**检查，先于线程检测（与 §3.2.1「参数校验先于其它」同序）。
 * M1 实现状态（2026-12-15）：inproc 已接线（首次调用启用端点拉取模式）；等待为轮询等待
 * （SystemClock 判截止、1 ms 间隔）——**PARTIAL**：timeout_ms == 0 走阻塞单次，他线程 run_once(T)
 * 持锁时可等待 ≤T 才返回；timeout_ms > 0 到期无条件做一次阻塞终读（锁空闲时立即取锁；有消息即返回，
 * 空才 TIMEOUT），同情形下终读可令总等待超 timeout_ms（≤ 当前轮次）；未取到消息返回 TIMEOUT 仅当
 * 终读时队列确为空（不因锁忙假超时）；任何返回 TIMEOUT 的路径都已成功执行过门面 endpoint_recv
 * （拉取模式必然启用）。 */
int32_t iocomm_endpoint_recv(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                             iocomm_message* out, uint64_t timeout_ms,
                             iocomm_error* err);
/* `conn_recv` 的**前置条件**：该连接尚未启用 `conn_subscribe`、且**未由端点级收消息持有**
 * （否则返回 `INVALID_STATE`，见上方与 §6.4）。它**等待至多 `timeout_ms`**，超时返回 `TIMEOUT`；
 * 在 loop 线程调用返回 `WOULD_DEADLOCK`。
 * **inproc 排空窗口（2026-11-13）**：对端先断后，句柄在窗口内仍有效——本函数**先返回队列中全部残留消息**，
 * 取空后才返回 `ICOMM_ERR_DISCONNECTED`（**不是** `STALE_HANDLE`）；窗口结束、句柄终结后才变 `STALE_HANDLE`。
 * **空队列的裁决**：窗口内队列为空时**立即返回 `ICOMM_ERR_DISCONNECTED`**（不等 `timeout_ms`）——连接已确定
 * 不会再有新消息，等待没有意义。该码**粘滞**：窗口内与终结前重复调用一致返回它，不会变回 `TIMEOUT`。
 * M1 实现状态（2026-12-15）：inproc 已接线；等待口径与锁竞争 PARTIAL 同 iocomm_endpoint_recv
 * （到期无条件阻塞终读；TIMEOUT 仅当终读时队列为空）；
 * INVALID_STATE（to_endpoint 连接）经 C ABI 本切片不可达。 */
int32_t iocomm_conn_recv(iocomm_runtime_t rt, iocomm_conn_t conn,
                         iocomm_message* out, uint64_t timeout_ms,
                         iocomm_error* err);

/* 释放 recv 返回的消息。可重复调用（幂等）。 */
/* **语义（2026-12-01，N-91）**：`iocomm_message_release` 只作用于 `iocomm_endpoint_recv` / `iocomm_conn_recv`
 * 写入 `*out` 的消息。recv 返回的 `payload` 指向**库内该接收对象（端点 / 连接）的接收槽**，
 * 其有效期本就到「同一对象上的下一次 recv」为止（见 `iocomm_message.payload` 注释）——
 * `release` 只是**提前告知库可以回收 / 复用该槽**，**不是**「调用方必须调一次、否则泄漏」的配对协议。
 * 不调用也安全：下一次 recv（或该连接 / 端点销毁）时自动覆盖。
 * 因此：① `release` 后 `msg->payload.data` 立即失效，**不得再读**；`iocomm_message` 结构体本身由调用方拥有，可复用作下一次 recv 的 `*out`；
 * ② 对**回调参数**调用属**未定义行为**——订阅 / 接受回调里的 `msg`、`payload` 只在本次回调期间有效（`@lifetime`），
 * 回调返回后由库自动回收，回调代码**不得** `release`；③ 对栈上自造或已 `release` 过的 `iocomm_message` 调用是安全的空操作（幂等）。
 * 本函数不分配内存、不归还「arena」——监控载荷 arena（§9，v1.1）与消息接收是两套机制，勿混。
 * M1 实现状态（2026-12-15）：已实现为幂等空操作（N-91：不是配对协议，不调用也安全；
 * 接收槽由下一次同对象 recv / 对象销毁回收）。 */
void iocomm_message_release(iocomm_message* msg);
```

### 6.4 拉取与推送的互斥规则

> **正交性：`endpoint_accept` 不受本节约束**（2026-11-05，N-37）。
> `iocomm_endpoint_accept` 只注册「**新入站连接的交付**」回调，与「**已建立的连接怎么收消息**」
> （`iocomm_subscribe(ep)` / `iocomm_endpoint_recv(ep)` / `conn_subscribe` / `conn_recv`）是**两条正交的轴**，
> **没有互斥关系，可任意顺序注册**。行业口径一致：Asio 的 `async_accept` + `async_read`、Netty 的
> `ChannelInboundHandler` + `read()`、OPC UA 的 Publish 与 Read 都分成两条轴，而非二选一。
>
> **对同一端点重复注册 `endpoint_accept` 合法**：每次返回各自的订阅句柄，交付时全部回调
> **按注册顺序各触发一次**。
>
> 本节下面的「二选一」**只约束接收对象本身**（同一个端点的推送与拉取、同一条连接的推送与拉取）。
>
> **后启用端点级 `subscribe` 时，已被逐连接接管的连接怎么办（2026-11-24 补，mi11）**：
> 若某些入站连接此前已经由 `conn_subscribe` / `conn_retain` 单独接管（消息走**该连接的**接收队列 / 回调），
> 之后再对端点调 `iocomm_subscribe(ep)`：
> - **新接入**的成员连接 → 进端点接收队列（端点级投递生效）；
> - **已被逐连接接管**的连接 → **保持原路由不变**（已有的 `conn_subscribe` / `conn_retain` 继续生效），
>   `iocomm_subscribe(ep)` 返回 `ICOMM_OK`；
> - 若某条已接管连接随后 `unsubscribe` / `conn_destroy` 了它自己的订阅，该连接**不自动**回落到端点级投递——
>   它在端点视角下仍是「已交付但无消费者」，按「路由在『端点级持有』成立那一刻即定死」处理（见本表下方同名段）。
> - **不会回落**：被逐连接接管过的连接，**永不**因端点后来启用了端点级投递而改路由，也**不会**因为该连接自己的订阅被释放而"回流"到端点队列——
>   路由一旦定死就不变；需要该连接改走端点投递，只能在**重新交付**时（即重连产生新连接）才可能发生（2026-11-24 明确，mi11）。
> 对照：反过来「先端点级后 `conn_subscribe`」返回 `INVALID_STATE`（连接已由端点持有，见矩阵）。
> 历史注记：矩阵曾把 `endpoint_accept` 与 `iocomm_subscribe` 写在同一条错误码行内，
> 该写法已废止——`endpoint_accept` 不再返回 `INVALID_STATE`（§3.2.1）。

同一个接收对象（端点或连接）上，`subscribe` 与 `recv` **二选一**：

| 情形 | 行为 |
|---|---|
| 先 `subscribe` 再 `recv` | `recv` 返回 `ICOMM_ERR_INVALID_STATE` |
| 先 `recv` 再 `subscribe` | `subscribe` 返回 `ICOMM_ERR_INVALID_STATE` |
| 两者都未设置 | 消息进入**端点/连接的接收队列**，直到队列满后按溢出策略处理 |

> **端点级与连接级是两套独立的接收对象**（2026-11-03 N-15）：
> 入站成员连接的消息默认进入**端点接收队列**（这是 `endpoint_recv` / `iocomm_subscribe(ep)` 的来源）；
> 只有通过 `conn_subscribe` / `conn_retain` **单独接管**的连接，其消息才改进入**该连接的接收队列**
> （由 `conn_recv` 消费），且该连接不再参与端点级投递。二者互斥，不会双投。
>
> **路由在「端点级持有」成立那一刻即定死**（2026-11-05，N-38）：该端点已启用
> `iocomm_subscribe(ep)` / `endpoint_recv(ep)` 时，其入站连接在交付时点就由端点接管，
> 此后对该连接调 `conn_retain` **只确认所有权、不改路由**（返回 `OK`，消息仍进端点队列，
> `conn_recv` 返回 `INVALID_STATE`）；调 `conn_subscribe` 同样返回 `INVALID_STATE`。
> 上表「单独接管」指的是**端点级收消息未启用**时的 `conn_subscribe` / `conn_retain`——
> 那种情况下由它们把连接从「无消费者」状态接出来并绑定到连接接收队列。

**订阅句柄的生命周期（2026-12-01，N-92；与 FR-1.2「重复注销 → STALE_HANDLE」统一）**：

| 产出入口 | 句柄性质 | 唯一释放手段 | 关闭后（重复 `unsubscribe` / 父对象已销毁） |
|---|---|---|---|
| `iocomm_subscribe(ep)` | 端点级**消息**订阅 | `iocomm_unsubscribe(sub)` | `STALE_HANDLE` |
| `iocomm_conn_subscribe(conn)` | 连接级**消息**订阅 | `iocomm_unsubscribe(sub)` | `STALE_HANDLE` |
| `iocomm_endpoint_accept(ep)` | 端点**连接交付**订阅（返回独立句柄） | `iocomm_unsubscribe(sub)` | `STALE_HANDLE` |
| `iocomm_conn_condition_subscribe(conn)` | 连接级**状态**订阅 | `iocomm_unsubscribe(sub)` | `STALE_HANDLE` |
| `iocomm_endpoint_condition_subscribe(ep)` | 端点级**状态**订阅（覆盖全部成员，一柄统管） | `iocomm_unsubscribe(sub)` | `STALE_HANDLE` |

- **全部五种产出的 `iocomm_subscription_t` 用同一个 `iocomm_unsubscribe` 释放**——没有「按种类分函数」的释放入口。
- **父对象（端点 / 连接）被销毁时，挂在其上的订阅句柄一并失效**（§5.2「子对象随父对象销毁」）；此后对它的 `unsubscribe` 返回 `STALE_HANDLE`。
- **重复 `unsubscribe`**（同一订阅句柄第二次）返回 `STALE_HANDLE`（不是 `INVALID_STATE`，与 FR-1.2 一致）。
- `unsubscribe` 的 `timeout_ms` 语义见函数注释（0 = 不等待在跑回调）。

> 这条规则消除了「谁消费、是否双投、背压如何合并」的歧义。若确实需要两种消费方式，请使用**两个不同的端点/连接**。

**回调规则（**对所有回调类型**通用，必须写进头文件注释）**：

适用于：`iocomm_message_fn`、`iocomm_accept_fn`、`iocomm_condition_fn`、`iocomm_discovery_fn`、`iocomm_connect_async.on_done`、`iocomm_conn_send_async.on_done`、`iocomm_endpoint_send_async.on_done`。

```
@thread  在 Runtime 的事件循环线程上调用（不是调用方线程）。
         loop 线程 ID 在**首次 `run_once`（manual）/ 启动 IO 线程（owned）时确定，`stop` 前不变**；
         同步入口据此判别 `WOULD_DEADLOCK`（见 [架构 §3.3](../architecture.md)）。
@default 回调内「未在下面 `@forbid`/`@special`/`@allow` 显式点名的入口」按**性质**判定（2026-12-01，N-95）：
         - **非阻塞的所有权 / 注册 / 只读类**（不等待 loop 推进、不改被回调对象之外的状态）→ **允许**；
           依据就是 [架构 §3.3](../architecture.md) 线程安全表里标「是」/「任意线程」的那些入口
           （如 `stats_snapshot` / `diagnostic_dump` / `node_id` / `node_name` /
           `monitor_get_stats` / `runtime_reconfigure`(内部投递到 loop) 等）。
         - **阻塞型**（等待 loop 推进 / 等到有数据 / 等对端）与**销毁本回调的父对象** → **禁止**（返回 `WOULD_DEADLOCK`）。
         - **无法判定**（实现者拿不准它是否阻塞、是否与 loop 竞争、是否改父对象）→ **按禁止处理**（保守兜底），
           宁可让调用方挪到回调外，也不静默自锁。
         `@forbid` 列举的是较危险/易错的代表项，不要求穷举；上面的性质判定对未列举项同样生效。
         **典型「拿不准 / 按禁止」例子**：`endpoint_set_overflow`——它不在架构 §3.3 线程表、也未声明线程属性；
           若实现为「内部加锁」则与 loop 线程改策略竞争，故**在回调内调用按禁止处理**，需在回调外调用
           （除非将来把它明确定义为「内部投递到 loop 的异步入口」，届时再升为允许）。
@lifetime 回调参数中的指针/切片只在本次回调期间有效
         （例外：明确标注「静态存储期」的字符串可长期缓存）。
@forbid  阻塞型调用；销毁**非本回调交付的**连接/订阅；**销毁端点**（`endpoint_destroy`）。
         违反一律返回 ICOMM_ERR_WOULD_DEADLOCK，**而不是死锁**。
         **`timeout_ms == 0` 的 `runtime_stop` / `runtime_drain` 不返回该码**——它们不等待，不会自锁
         （矩阵见 §3.2.1；`drain(0)` 在 manual 模式下本就是正常用法）。**是否**在回调内这么做由调用方自行判断，
         本条只消除「矩阵说不返回、本段说一律返回」的矛盾。
         **`timeout_ms > 0` 时两者仍属本项**：等待即自锁。
         **`runtime_destroy` 返回 void、没有错误通道**——它不属「返回某个码」的情形，而是
         **不得在回调内调用**（行为未定义）；请在回调返回后再销毁 Runtime。
@special 以下调用**允许**，但语义特殊：
         - `unsubscribe(本订阅)`         → ICOMM_OK；本次回调跑完后不再触发
         - `conn_destroy(本回调的 conn)` → ICOMM_OK（accept 回调内为拒绝；订阅回调内为关闭）。
                                           **多次 accept 注册时**：若 A 回调内 destroy 了连接，**其后尚未执行的
                                           accept 回调不再触发**（连接已不在，交付序列终止）；已触发的回调不受影响。
                                           2026-11-05，N-37
         - `send_cancel`                 → 允许；**取消已完成的 op 返回 `NOT_FOUND`，不会再触发 `on_done`**
                                           （「恰好一次」是硬约束，不允许在 on_done 内取消自己导致第二次回调）
         - `monitor_close`               → 允许（监控回调不存在，故仅 on_done 场景）
         - `discovery_stop`              → 允许；本次 discovery 回调跑完后停止。
                                           **`timeout_ms > 0` 时在 loop 线程 / 回调内返回 `WOULD_DEADLOCK`**
                                           （要等在途发现 I/O 收敛，等待即自锁；同 `runtime_stop`/`drain`）——
                                           回调内请传 `timeout_ms == 0`（不等待、不会自锁）。2026-12-02 N-103
         - `runtime_wakeup`              → 允许
         - `conn_retain` / `conn_subscribe` → 允许，**不返回** `WOULD_DEADLOCK`。
                                           **若该端点已启用端点级收消息**，两者的行为**不同**：
                                           `conn_retain` **只做所有权确认、返回 `OK`、不改投递路由**（消息留端点队列）；
                                           `conn_subscribe` **返回 `INVALID_STATE`**（该连接已由端点持有，见矩阵与 §5.2）。
                                           **若未启用**，`conn_retain` 把投递切到**该连接的**接收队列、`conn_subscribe` 把消息改走订阅回调——
                                           这是「接管」的正常语义。
         - `endpoint_accept` / `conn_condition_subscribe` / `endpoint_condition_subscribe`
                                         → 允许（注册类入口，非阻塞、同步生效；同样**不返回** `WOULD_DEADLOCK`。
                                            线程口径见架构 §3.3——它们与 `subscribe` 同级，须串行化或经 loop 线程调用）
         - `subscribe`（端点级 `iocomm_subscribe(ep)`）/ `discovery_start`
                                         → 允许（非阻塞注册类入口，同步生效、不返回 `WOULD_DEADLOCK`；
                                            架构 §3.3 线程表明确标「含回调内」，2026-12-02 N-112 显式补入本清单）
         - `conn_abort`（本回调交付的 conn）→ 允许（异常路径：若协议层已无法恢复，在回调内直接 RST 关闭；
                                            与 `conn_destroy(本回调 conn)` 同为豁免，**仅限本回调交付的连接**——
                                            销毁**非本回调**的连接仍属 `@forbid` 返回 `WOULD_DEADLOCK`。2026-12-02 N-113）
         - 任何**异步**发送 / 连接            → 允许（内部投递到 loop）
@except  `iocomm_accept_fn` 的 inbound 句柄**可以**在回调内 conn_destroy
         （用于拒绝入站连接），不返回 WOULD_DEADLOCK
@allow   回调内允许：读取快照、发起异步操作、**创建端点与异步连接**（`endpoint_create` / `iocomm_connect_async` / `iocomm_connect_node_async`）。
         **同步 `iocomm_connect` / `iocomm_connect_node` 不在其列**——它们是阻塞型调用，属上面的 `@forbid`（返回 `WOULD_DEADLOCK`）。
         **为什么允许在回调内建端点**（2026-11-05，N-49）：曾被收窄为「仅连接」，理由是
         「回调内建的端点在本轮内无合法销毁途径、会泄漏」——**该理由不成立**：`@forbid` 只约束
         **回调执行期间**，回调返回后随时可 `endpoint_destroy`，没有泄漏。收窄反而制造了
         「不在 `@forbid`、矩阵也无对应码」的三不管状态，故**维持允许**。
         **注意**：`endpoint_create` 是**非阻塞型**调用，在 loop 线程**合法**（不受 FR-6.7 约束）。
         **可重入**：同一回调内连调两次 `endpoint_create` 合法；**但在本回调内新建的端点不能在本回调内销毁**
         （`endpoint_destroy` 属 `@forbid`）——请在本轮回调返回之后再销毁。
@on_destroy
         Runtime 销毁时，所有尚未触发的异步回调**恰好以 CANCELLED 触发一次**。
         已在执行中的回调会先跑完，再销毁。
         **线程与时序（2026-12-01，N-90）**：CANCELLED 恒在 loop 线程上执行；`runtime_destroy`
         **返回前**它们已全部跑完（owned = IO 线程 flush 后 join；manual = 调用线程两轮 `run_once` 之间内联 flush）——
         详见 `iocomm_runtime_destroy` 注释。**在 `run_once` 体内 / 回调体内调 destroy 属未定义行为**（自锁）。
```

> **`on_done` 的触发语义**（`send_async` / `connect_async`）：**对已登记的操作恰好一次**——成功、失败、超时、取消、Runtime 销毁，五种路径都算。
> **登记失败的调用不产生回调**（见下条）。

> **「谁负责报告」的分界**（`send_async`）：同步返回值只报告**不可能再回调**的错误——句柄无效 / 参数非法 / 在 accept 回调内未表态 / 端点未监听等。
> 一旦操作已登记（返回 `ICOMM_OK`），**后续一切结果都走 `on_done`**：`OK` / `WOULD_BLOCK` / `TIMEOUT` / `CANCELLED` / `DISCONNECTED`。
> **`TOO_LARGE` 不在此列**——它在入队前检查，走同步返回（§9.3、AC-78）。
> 因此 **`on_done` 恰好一次**只对「登记成功」成立；同步返回非 `OK` 时 `on_done` **不会**被调用。

---

## 7. 发现

> **v1 是单发现域**（2026-11-05，N-44）：组播组地址与 UDP 端口**不可配置**（见 [线格式 §8.1](wire-format.md)），
> 因此同网段内所有启用发现的 Runtime 互相可见。**本结构体没有、v1 也不会加入** `domain_id` / `multicast_addr` /
> `listen_port` 字段。需要互不可见的通信域请在部署层用 **VLAN / 交换机 ACL / 独立网卡 / netns**；**域 ≠ 安全边界**（v1 无认证无加密，需求 §4.1）。
> 关闭组播（`enable_multicast = 2`）+ 配置 seed **不是**分域手段——对端仍可单播找到本端。
>
> **`listen_port` 为什么不做**（2026-11-10，D-4）：发现端口块固定在 `23100..23200`（组播 `23100`、单播 `23101..23200`），
> 该段在 Linux 与 Windows 两个默认动态端口段之外，**默认配置下不与出站连接抢端口**。端口**同时就是发现域**——
> 两台机器配成不同端口会**静默**互相看不见（唯一症状是 `discovery_snapshot` 空表），等价于引入半个 `domain_id`，
> 与上段 N-44 的 v1 单域裁决冲突。**v1 无端口配置入口**；v2 与 `domain_id` / TLS 同批评估。
> 运维侧需要核对的是 `ip_local_port_range` 未被调宽覆盖该段；同机第三方显式 `bind` 段内固定端口属另一类冲突，端口选择本身管不了（见 [平台支持 §3.3](../platform-support.md)）。

```c
typedef struct iocomm_discovery_config {
    iocomm_abi_header hdr;

    uint8_t  enable_multicast;     /* 0 = 用默认（**开**）；1 = 明确开启；2 = 明确关闭。
                                    * 关闭组播后**必须配置 seed 列表**（`seeds`），否则只能靠本机注册表发现。
                                    * 非 0/1/2 → INVALID_ARGUMENT */
    uint8_t  reserved8[3];
    uint32_t iface_index;          /* 0 = 自动；否则只在该网卡上收发组播 */
    uint32_t reserved0;

    uint64_t heartbeat_ms;         /* 0 = 默认 2000 ms */
    uint64_t lease_ms;             /* 0 = 默认 6000 ms（= 3 个心跳周期）；超时即判定离线 */

    /* 单播 seed 列表（组播不可用/跨网段兜底）。
     * 每项格式 `"<host>:0"` —— **port 必须为 0**（= 对端单播端口未知，由库扫描发现；
     * 2026-11-18，N-60）。host 为 IPv4 字面量或主机名，解析出多个地址时逐个按 seed 处理。
     * 非 0 port / 空 host / 解析失败 / 长度 > 255 B → `discovery_start` 返回 `INVALID_ARGUMENT`
     * （且发现**不启动**）。完整 bootstrap / 稳态 / 重扫规则见 [线格式 §8.1](wire-format.md)。 */
    const char* const* seeds;
    const uint64_t*    seed_lens;
    uint32_t           seed_count;
} iocomm_discovery_config;

#define ICOMM_DISCOVERY_CONFIG_INIT \
  { { sizeof(iocomm_discovery_config), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 } }

/* 阶段二：节点上报的端点能力
 * **布局冻结**（§2 末注，2026-11-20）：首次发布后不得追加 / 重排字段。
 * 数组步长 = `sizeof(iocomm_endpoint_info)`（不含 `size` 字段，见下注）。 */
typedef struct iocomm_endpoint_info {
    const char* name;          /* 端点名，**静态存储期**，可长期缓存 */
    uint64_t    name_len;
    const char* transport;     /* **静态存储期** */
    uint64_t    transport_len;
    const char* addr;          /* **静态存储期**；**通告值（可拨号）**，不是原始监听值——
                                * 通配地址 / 端口 0 已由发送端替换，见 §5.2a 与 FR-8.12 */
    uint64_t    addr_len;
} iocomm_endpoint_info;

typedef struct iocomm_node_info {
    uint64_t node_id;
    const char* name;              /* 对端的 runtime_config.node_name；未配置时为空串 */
    uint64_t    name_len;          /* 均为 **静态存储期** */
    uint32_t endpoint_count;
    const iocomm_endpoint_info* endpoints;  /* 数组：快照路径有效至 `snapshot_release`；
                                              * `discovery_event` 路径**仅本次回调**（见 `@lifetime`）。
                                              * 数组元素由库持有（静态存储期），**不是**库写入调用方缓冲区；
                                              * 步长 = `sizeof(iocomm_endpoint_info)` */
} iocomm_node_info;
/* `iocomm_node_info` **布局冻结**（§2 末注，2026-11-20）。两条路径的分配责任不同：
 * - `discovery_event` 回调：`iocomm_node_info` 由**库持有**（仅本次回调可见，无 `size`，见下注）；
 * - `iocomm_discovery_snapshot_get`：`iocomm_node_info` 由**调用方**分配并传入 `out`，
 *   库按**本版本冻结布局**写入整个 `sizeof(iocomm_node_info)`——调用方必须以按同一头文件编译的尺寸分配。
 *   两个「不带 `size`」的结构体因此只靠**冻结**保证安全；它们**永不增长**，需要新字段时新增 `iocomm_node_info_v2`
 *   与 `snapshot_get_v2`（旧入口原样保留）。 */

typedef enum iocomm_discovery_event_kind {
    ICOMM_DISCOVERY_JOINED  = 0,
    ICOMM_DISCOVERY_LEFT    = 1,
    ICOMM_DISCOVERY_UPDATED = 2,
} iocomm_discovery_event_kind;

typedef struct iocomm_discovery_event {
    uint32_t kind;                 /* iocomm_discovery_event_kind */
    uint32_t reserved0;
    iocomm_node_info node;
} iocomm_discovery_event;
/* 生命周期：**仅本次回调**；布局**冻结**（§2 末注，2026-11-20）。本结构体**不带 `size`** 并非「可以靠协商演进」，
 * 而是因为它只在回调期间可见、且布局永不增长；需要新字段时新增 `iocomm_discovery_event_v2` 与对应的回调注册入口。 */

typedef void (*iocomm_discovery_fn)(void* user, const iocomm_discovery_event* ev);

int32_t iocomm_discovery_start(iocomm_runtime_t rt,
                               const iocomm_discovery_config* cfg,
                               iocomm_discovery_fn fn, void* user,
                               iocomm_error* err);
/* 本机发现的发布范围（FR-2.6，机制见架构 §6.4b）：
 *   - 发布的是 `publish_local = 1` 的全部端点；**先于 discovery_start 创建的端点也会被扫描补发布**
 *     （不需要保证 discovery_start 在端点创建之前）；
 *   - 单元文件放在**每用户的固定目录**（`$XDG_RUNTIME_DIR/iocomm/local/` 等），**与本 Runtime 的 `state_dir` 无关**；
 *     同一用户下的 Runtime 互相可见，跨用户不可见；
 *   - `discovery_start` 无法写单元文件 → `INTERNAL`（不静默降级）；启动后写失败 → ERROR 日志并重试。 */
/* `discovery_stop(timeout_ms)`：停止发现、释放组播/单播发现 socket、停止 seed 扫描、**删除本 Runtime 的单元文件（等价一次 `LEFT`）**；已收节点按租约自然过期（立即清表见 N-99 落笔后的 FR）。
 * **`timeout_ms = 0`（2026-12-01，N-98）**：**不等待在途发现 I/O 收敛**——标记停止后立即返回；
 * 需要确认发现 socket 已释放、在途报文处理完毕的，传 > 0 等满，超时 → `ICOMM_ERR_TIMEOUT`（此时已进入停止态、socket 释放不保证完成）。
 * **`timeout_ms > 0` 在 loop 线程 / 回调内返回 `ICOMM_ERR_WOULD_DEADLOCK`**（要等在途 I/O 收敛，等待即自锁；`timeout_ms == 0` 不返回此码，2026-12-02 N-103）。
 * 同一 Runtime 再次 `discovery_start` 不受旧停止的影响（新 socket 重新绑定）。 */
int32_t iocomm_discovery_stop(iocomm_runtime_t rt, uint64_t timeout_ms, iocomm_error* err);

/* 快照：晚加入者一次性获取当前节点表（含跨机组播/seed 与**本机注册表**条目）。
 * 快照对象也是代际句柄（iocomm_snapshot_t，定义见 §2），
 * release 后再次使用返回 STALE_HANDLE。 */

int32_t iocomm_discovery_snapshot_take(iocomm_runtime_t rt,
                                       iocomm_snapshot_t* out,
                                       iocomm_error* err);
/* 出错返回 0 并置 err；空快照也返回 0——**count 族，成功写 `code = ICOMM_OK`、出错置码**，
 * 调用方**无需预置 `err`** 即可据 `err.code` 区分「空」与「出错」（§3.1 count 族例外，2026-12-01 N-89）。 */
uint32_t iocomm_discovery_snapshot_count(iocomm_runtime_t rt,
                                         iocomm_snapshot_t s,
                                         iocomm_error* err);
int32_t  iocomm_discovery_snapshot_get(iocomm_runtime_t rt,
                                       iocomm_snapshot_t s,
                                       uint32_t index, iocomm_node_info* out,
                                       iocomm_error* err);
/* 非幂等：重复释放返回 STALE_HANDLE（与 FR-1.2 一致）。
 * **无错误通道**（AC-95 豁免）：`0` = 成功，非 0 = 错误码（`STALE_HANDLE` / `INTERNAL`）。 */
int32_t  iocomm_discovery_snapshot_release(iocomm_runtime_t rt, iocomm_snapshot_t s);
```

> **所有字符串均为静态存储期**（库持有），**不使用「紧随其后的变长区」**——那会破坏 `hdr.size` 的版本模型。

> **入参字符串的所有权（唯一口径）**：所有 `const char*` 入参（`state_dir` / `node_name` / 端点 `name` /
> `listen_transport` / `listen_addr` / `connect` 的 `transport` / `addr` / `seeds[]`）**库一律在调用返回前深拷贝**，
> 调用方可在返回后立即释放。**唯一例外**：**输出**字符串（`node_info.name` /
> `endpoint_info.*` / `strerror`）由库持有，生命周期见各自注释。
> **不要**依赖「库保留指针」——那是未定义行为，且未来版本可能改为引用计数。

---

## 8. 状态与指标

```c
typedef enum iocomm_condition_status {
    ICOMM_COND_UNKNOWN = 0,
    ICOMM_COND_TRUE    = 1,
    ICOMM_COND_FALSE   = 2,
} iocomm_condition_status;

struct iocomm_peer_status {
    uint32_t size;                 /* 库写入 sizeof(iocomm_peer_status)；调用方无需预置（§3.1）。
                                    * 结构体**冻结**（§2 末注，2026-11-20 N-66） */
    uint32_t reserved0;

    uint64_t peer_node_id;
    /* 条件集（FR-5.1）：值为 iocomm_condition_status。
     * 自动重连期间（N-06）：句柄不变，`connected` = FALSE（确知未连通）→ 重连成功后 TRUE；
     * `lively` / `healthy` 在重连后的心跳窗口未满前为 UNKNOWN。AC-105 观测该序列。
     * **inproc 例外（2026-11-11，D-5 / N-58）**：inproc 不发心跳（线格式 §7），故 `lively` / `healthy`
     *   **恒为 TRUE**、不存在 UNKNOWN（**这不表示「健康探测通过」或「无协议错误」**——该列对 inproc 无判定语义；
     *   inproc 无握手、无线格式帧，故也不存在 `ERROR` 帧）；
     *   对端 loop 卡死改看**发送方发送队列**（接收方不消费 → 接收队列满 → 写入 `WouldBlock` →
     *   发送队列堆积 → 按端点策略丢弃并计发送方 `queue_dropped`），对端 Runtime 销毁走 `connected = FALSE` + 断开事件、
     *   不经重连；对端先断时进入排空窗口、**队列取空后**句柄才失效（本端销毁则立即失效）。见需求 FR-3.11 / FR-3.12。 */
    uint8_t connected;
    uint8_t lively;
    uint8_t healthy;             /* 最近一个判定窗口内无重连 / 无协议错误；见架构 §5.2b。**inproc 恒 TRUE** */
    uint8_t config_current;
    uint32_t reserved1;

    /* 时间戳：**系统单调时钟原值**（2026-11-10 定，架构 §6.5）。
     * 具体时钟：Linux `CLOCK_BOOTTIME`（计挂起）/ Windows `QueryPerformanceCounter`（计挂起）。
     * 原点为**系统 boot**，**不归一化到 Runtime / 进程创建时刻**——故**同机跨进程可比**
     * （调用方调同一平台 API 即可算差值），但**不跨机、跨重启不可比**。
     * 用途是算差值（`now_mono - last_rx_ns` = 距上次收到多久），**不是**给人当日期读。
     * **计挂起是刻意的**：休眠期间网络已断，不计挂起会让恢复后的心跳超时检测失效。
     * 从未收到过（或从未收到过心跳）时为 **0**——这是「未发生」的唯一判据。
     * **0 不会被合法时间值撞上**：Linux `CLOCK_BOOTTIME` 自 boot 起即非 0；Windows `QueryPerformanceCounter`
     *   按 MS Learn 在 Windows XP 及之后不返回 0。故 0 作哨兵是安全的。
     * 需要人读口径请看 `iocomm_diagnostic_dump` 的 `last_rx_age_ms` / `last_heartbeat_age_ms`（库已算好差值）。
     * **inproc 上 `last_heartbeat_ns` 恒为 0**（2026-11-11，D-5 / N-58：inproc 不发心跳，见线格式 §7）；
     *   `last_rx_ns` 照常更新（它记的是**收到消息**的时刻，与心跳无关）。dump 里 `last_heartbeat_age_ms` 因此被省略。 */
    uint64_t last_rx_ns;
    uint64_t last_heartbeat_ns;
    uint64_t reconnect_count;    /* **inproc 恒为 0**（不适用自动重连，见 FR-3.12 / AC-124） */
};

#define ICOMM_PEER_STATUS_INIT { sizeof(iocomm_peer_status), 0 }

/* FR-5.2：状态变化可订阅（适用于 conn 或 endpoint）。
 *
 * **连接级**（`iocomm_conn_condition_subscribe`）：只报该连接自身的
 * 条件集变化。**本端主动销毁例外**（与端点级同一口径）：`conn_destroy` / `conn_abort` / `*_close_graceful`
 * 时**不向自己推送最后那次 `connected = FALSE`**——调用方正是发起方；对端侧照常收到。
 *
 * **端点级**（`iocomm_endpoint_condition_subscribe`，2026-11-05 定，N-45 / AC-121）：
 * = 对「**当前与未来全部计数成员连接**」条件集变化的聚合（**计数成员** = 计入 `conn_count(ep)` 的连接；
 * 它与「扇出集合」的唯一差别是 **inproc 排空窗口内的连接**——仍受本订阅覆盖，但不参与扇出，见下方「成员定义」），
 * 语义等价于对每个计数成员连接各订阅一次，但**只产生一个订阅句柄**（`unsubscribe` 一次即覆盖全部）。
 *   - **新成员自动纳入**：交付时点之后接入的成员连接自动进入订阅范围，
 *     **不需要**在 `endpoint_accept` 回调里补订阅；
 *   - **成员离开**（2026-11-05 补全，N-45）：该连接的**状态变化本身照常推送**——包括最后一次
 *     `connected = FALSE`（与逐连接订阅完全等价），**推送先于**它从成员集合中摘除；
 *     摘除之后不再为它投递。**不额外推送**「成员离开」这种**独立事件**——上线由 `endpoint_accept` 观测、
 *     节点上下线由 `discovery` 的 JOINED/LEFT 观测，这里再推一遍会形成第三套重复通道。
 *     **本端主动销毁例外（通用语义，不只 inproc）**：「最后一次 `connected = FALSE`」指**对端先断**
 *     的情形。**本端主动销毁**（`conn_destroy` / `conn_abort` / `*_close_graceful`）时不再对自己推送
 *     ——调用方正是发起方，已知道结果，属「调用方主动取消」而非「成员离开」；对端侧照常收到推送。
 *     这也与 §5.2 取消表「本端销毁 → `CANCELLED`」同口径。
 *     **注意「上线」的观测渠道按成员类型分**：**入站**成员上线由 `endpoint_accept` 观测；
 *     **`ep_owner == ep` 的出站成员**不经过 accept，其上线由 `iocomm_connect*` 的返回 / `on_done(OK)` 观测；
 *   - **成员定义**：本订阅覆盖的是**计数成员** = 该端点的全部入站成员连接 + `ep_owner == ep` 的出站连接，
 *     **外加 inproc 排空窗口内的连接**（它已断开但句柄未终结，仍计入 `conn_count(ep)`）。
 *     「计数成员」与「扇出集合（FR-8.6）」的**唯一差别**就是后者**不含**窗口内连接（见 §5.1b）；
 *   - **端点没有自身状态**：回调的 `conn` 与 `ep` **恒非 0**，永不以 `conn == 0` 触发；
 *   - 与消息接收通道**无关**：不受 §6.4 的 `subscribe` / `recv` 二选一约束（矩阵见 §3.2.1）。
 *
 * **订阅建立时不补推当前值（2026-11-18 定，N-61；两级同一口径）**：
 *   `fn` **只在条件集发生变化时**触发；`*_condition_subscribe` 返回前与返回时都**不会**调用 `fn`。
 *   - **为什么不补推**：① 回调若在注册函数返回前触发，此时 `out_sub` **尚未写出**，回调内无法使用该句柄
 *     （例如取消自己的订阅）——行业里没有任何库做到「注册函数内同步回调」且「输出句柄在回调期间可用」
 *     （Boost.Asio 明文禁止：*"the completion handler will not be invoked from within this function"*）；
 *     ② 端点级订阅的成员是**动态集合**，补推意味着订阅瞬间对全部现有成员各推一次，这不是「变化」语义，
 *     且成员多时会在订阅点打出一次尖峰。
 *   - **调用方的正确顺序是「先订阅、后取初值」**（2026-11-18 修正——此前注释建议的是相反顺序，那是错的）：
 *       1. `*_condition_subscribe(...)`——**保证此后不再漏任何变化**；
 *       2. 用 `iocomm_conn_status`（或 `diagnostic_dump` 的 `connections[]`）取一次当前值作为基线。
 *     两步之间发生的变化会**多推一次**（既在初值里、又作为变化推送）。`iocomm_peer_status` 是**全量条件集**，
 *     重复投递**天然幂等**，无害；反之「先取初值、后订阅」会**永久漏掉**那个窗口内的变化，且本结构体
 *     **没有序号**可用来去重（见 `open-questions.md` N-61 的「无序号时点」分析）。
 *     这与 PostgreSQL `LISTEN` 的官方建议同构：*"The first few received notifications might refer to updates
 *     already observed in the initial database inspection, but this is usually harmless."*
 *   - AC-12 / AC-121 只断言「变化被推送」，与本口径一致。
 */
typedef void (*iocomm_condition_fn)(void* user, iocomm_conn_t conn,
                                    iocomm_endpoint_t ep,
                                    const iocomm_peer_status* st);

int32_t iocomm_conn_condition_subscribe(iocomm_runtime_t rt, iocomm_conn_t conn,
                                        iocomm_condition_fn fn, void* user,
                                        iocomm_subscription_t* out_sub,
                                        iocomm_error* err);
int32_t iocomm_endpoint_condition_subscribe(iocomm_runtime_t rt,
                                            iocomm_endpoint_t ep,
                                            iocomm_condition_fn fn, void* user,
                                            iocomm_subscription_t* out_sub,
                                            iocomm_error* err);

struct iocomm_stats {
    uint32_t size;                 /* 库写入 sizeof(iocomm_stats)；调用方无需预置（§3.1） */
    uint32_t reserved0;

    uint64_t bytes_sent, bytes_received;
    uint64_t messages_sent, messages_received;
    uint64_t queue_dropped;        /* 该 Runtime 内「入队失败 / 被策略丢弃 / 入站帧被判超限或畸形」的累计条数；
                                    * 运行期事件都计；调用方编程错误（发送侧 `TOO_LARGE`、句柄无效）不计（见 §6.1） */
    uint64_t retransmits;          /* TCP 层重传（可读时）；否则 0 */
    uint64_t heartbeat_timeouts;   /* **inproc 连接不产生超时**（无心跳，2026-11-11，D-5 / N-58）；
                                    * 仅当本 Runtime 只有 inproc 连接时恒 0，混合传输时只累计 tcp / unix / pipe 的超时 */
    uint64_t reconnects;           /* **inproc 连接不产生重连**（2026-11-11，D-5 / N-58：不适用 FR-4.4）；
                                    * 仅当本 Runtime 只有 inproc 连接时恒 0 */
    uint64_t discovery_oversize;   /* 因单条超过 1400 B、或节点名超过 255 B 而未发送的发现条目数（FR-2.9）；
                                    * **在发送侧计数**——接收方只是收不到，无从计数（2026-11-24，F-17 / N-70） */
    uint64_t protocol_errors;      /* 收到 ERROR 帧或判定帧损坏的次数（v1） */
    uint64_t audit_events;         /* 已送交 audit_fn（v1：已写 log_fn 的 AUDIT 类别）的事件数 */

    /* 队列水位（2026-11-18，N-55）。**两组都是「瞬时快照」，不是累计值**——
     * 与同结构体的 `queue_dropped`（累计条数）性质相反，不要混用。
     *
     * 四个值都取「**最满的那一条队列**」，**不做跨队列求和**。理由（调研依据见
     * `open-questions.md` N-55）：本库的发送队列由成员连接**共享**，逐连接读数若是求和
     * 会把同一队列重复计入；而 `diagnostic_dump` 的 `connections[]` 正是逐连接读数，
     * 调用方若对它求和就会被放大到 `成员数` 倍。取 max 对共享队列天然幂等。 */
    int64_t  send_queue_depth;     /* 待发**条数**（不含正在写的项）的最大值，单位 = 条。
                                    * 队列集合 = 全部端点发送队列 + `ep_owner == 0` 的出站连接各自队列。 */
    int64_t  recv_queue_depth;     /* 待取**条数**的最大值，单位 = 条。
                                    * 队列集合 = 全部端点接收队列 + 每连接接收队列 + 无主连接的接收队列。 */
    int64_t  send_queue_bytes;     /* 待发 **payload 字节**（不含帧头与 TLV，见 §6.1 记账口径）的最大值。
                                    * 队列集合同 `send_queue_depth`。 */
    int64_t  recv_queue_bytes;     /* 待取 payload 字节的最大值，集合同 `recv_queue_depth`。 */

    /* ⚠️ **分母不随这些值返回**：四个值来自**可能不同的四条队列**（独立取 max），
     * 且调用方不知道「最满的那条队列」的 `send_queue_max` / `queue_budget_bytes` 各是多少
     * （端点的 `queue_limit` 可覆盖全局）。因此**不要**把它们与全局默认值相除算「填充率」。
     * 需要精确的「某条队列用了多少」时，用 `iocomm_diagnostic_dump` 的 `endpoints[]`（那里逐端点给出
     * 深度与预算，分母可知）。本组字段的用途是**粗粒度信号**（「现在大概忙不忙」），不是精确分位。
     *
     * **条数指标在大消息下会低估压力**：字节上限（`queue_budget_bytes`，默认 64 MiB）先于条数上限
     * （1024 条）触发时——即**平均消息 > 64 KiB** 时——队列已满而 `*_depth` 仍显示很小的值。
     * 例：1 MiB 消息填满队列时 `send_queue_depth` 约为 **64**（不是 1024），看起来只用了 6%。判断是否接近满**必须看 `*_bytes`**。 */

    int64_t  open_endpoints;       /* 本 Runtime 当前存活的端点句柄数（含纯出站端点）。 */
    int64_t  discovered_peers;     /* 当前发现表中**其他 Runtime** 的节点数（不含自己）；混合来源
                                    * （组播 / seed / 本机注册表）去重后计。 */

    /* 延迟（FR-5.4）：基于心跳 RTT 的直方图分位。
     * **inproc 连接不产生样本**（2026-11-11，D-5 / N-58：无心跳即无 RTT）；只有 inproc 连接时三项为 0。 */
    uint64_t rtt_p50_ns, rtt_p99_ns, rtt_max_ns;
};

#define ICOMM_STATS_INIT { sizeof(iocomm_stats), 0 }

/* 快照非原子一致：各值可能来自不同时刻。
 * 本结构体为**输出**结构体，布局**冻结**（§2 末注，2026-11-20 N-66）：发布后新增指标须走
 * `iocomm_stats_snapshot_v2` + `iocomm_stats_v2`，不得在本结构体尾部追加。 */
int32_t iocomm_stats_snapshot(iocomm_runtime_t rt, iocomm_stats* out,
                              iocomm_error* err);

/* 诊断 dump：返回 JSON 文本，调用方用 iocomm_free_text 释放。
 * v1 结构（FR-5.5；验收 AC-94）：
 *   { "version": 2,
 *     "connections": [ {
 *         "conn": <u64>, "ep": <u64>, "peer_node_id": <u64>,
 *         "connected": <bool>, "lively": <bool|null>, "healthy": <bool|null>,
 *         "config_current": <bool>,
 *         "last_rx_ns": <u64>, "last_heartbeat_ns": <u64>,
 *         "last_rx_age_ms": <u64>, "last_heartbeat_age_ms": <u64>,   /* 可选键，见下方口径 */
 *         "reconnect_count": <u64>,
 *         "send_queue_depth": <i64>, "recv_queue_depth": <i64>,
 *         "send_queue_bytes": <i64>, "recv_queue_bytes": <i64>
 *     }, ... ],
 *     "endpoints":   [ { "ep": <u64>, "name": <string>, "conn_count": <u32>,
 *                        "send_queue_depth": <i64>, "send_queue_bytes": <i64>,
 *                        "send_queue_max": <u32>, "queue_budget_bytes": <u64> }, ... ] }
 *
 * **本 dump 是 v1 唯一的「线程安全连接枚举」入口**（2026-11-09，D-2 裁决）：
 *   `conn_count` / `conn_get` 仅限 loop 线程（**架构 §3.3** 线程安全契约；此处原写的「§3.3、§7」是引用漂移——本文件 §3.3 是「枚举与配置值的合法性」、§3.4 才是结构体尺寸、§7 是发现，均与线程无关，2026-11-24 订正 mi7），owned 模式下应用线程不可调用；
 *   需要从任意线程取「当前全部连接」时，**用本 dump**（`@errors` 见 §3.2.1，线程属性见 §3.2.1）。
 *   逐连接的更细信息（`peer_status` 全部字段）可再对每个 `conn` 调 `iocomm_conn_status`。
 * 不提供 `conn_snapshot_*` 系列的快照句柄 API：业界同族库（libuv / Asio / ZeroMQ /
 *   NNG / DDS / iceoryx / ROS 2）均未提供「从任意线程同步枚举**连接**」的专用入口，而是「事件流 + 值快照」
 *   （libevent 有 `event_base_foreach_event` 可持锁枚举 **event**，非连接，不构成本项先例；2026-11-23 订正）；
 *   本库已两者兼备（monitor 事件流 / 本 dump），故不新增导出函数。取舍理由见 `open-questions.md` §9.4 N-46。
 *
 * **字段口径**：
 * - `ep`：连接所属端点；`ep_owner == 0` 的**无主出站连接**为 `0`。
 * - `lively` / `healthy`：`<bool>` 或 `null`；**`null` = `ICOMM_COND_UNKNOWN`**（如自动重连后的心跳窗口未满，
 *   见 `iocomm_peer_status` 注释）。`connected` 不用 `null`——它只在有句柄时才可观测，`false` 即确知未连通。
 *   **inproc 连接上二者恒为 `true`**（2026-11-11，D-5 / N-58；不是 `null`——见 `iocomm_peer_status` 注释）。
 * - `last_rx_ns` / `last_heartbeat_ns`：**原样转发** `iocomm_peer_status` 的同名字段——**系统单调时钟原值**
 *   （Linux `CLOCK_BOOTTIME` / Windows QPC，**计挂起**，原点 = 系统 boot），**同机跨进程可比**，
 *   不跨机、跨重启不可比。保留原始值是为了让调用方能拿同一平台 API 自己做阈值判断。
 * - `last_rx_age_ms` / `last_heartbeat_age_ms`：库在**本次 dump 时刻**算好的差值 `now_mono - last_*_ns`
 *   （毫秒）。这是**给人读的口径**——直接回答「多久没收到消息了」，**不需要**调用方持有同源时钟。
 *   **对应的 `last_*_ns == 0`（从未发生）时该键省略**，而不是写 0——否则「从未」与
 *   「刚刚」无法区分。**`*_age_ms` 与 `last_*_ns` 冗余**，读取方选其一即可。
 * - `send_queue_depth`：**成员连接报其所属端点共享队列的深度**（§6.1「队列归属规则」）——
 *   同一端点的所有成员连接报**同一个值**，聚合时**不可相加**；`ep_owner == 0` 的出站连接报**自己**队列的深度。
 *   （2026-11-09，D-2：后一情形此前是观测盲区，随本次补全关闭，见 `open-questions.md` N-47。）
 * - `recv_queue_depth`：**每连接一条**（§6.1），可直接按连接读。
 * - `send_queue_bytes` / `recv_queue_bytes`（2026-11-18，N-55）：与同名 `*_depth` **一一对应**的
 *   **payload 字节**读数（不含帧头与 TLV，见 §6.1 记账口径）——同一队列 / 同一连接，`*_bytes` 是 `*_depth` 的字节版。
 *   与 `*_depth` 的区别只在单位：`connections[]` 里的成员连接同样报其端点共享队列的字节数（**不可相加**）。
 *   **为什么两者都给**：队列是「条数 + 字节」双约束（§6.0），大消息下条数会严重低估压力——单看 `*_depth`
 *   会把「已满」读成「6%」。需要判断是否接近上限时**看 `*_bytes` 对 `queue_budget_bytes`**。
 * - `send_queue_max` / `queue_budget_bytes`（`endpoints[]` 专有，2026-11-18 追加）：该端点发送队列的
 *   **两个分母**——条数上限与**生效的**字节上限（已按 `endpoint_config.queue_budget_bytes` >
 *   `tune_config` > `runtime_config` 的优先级解析，N-63）。**这是 `iocomm_stats` 那组取 max 值所缺的分母**
 *   （见 §8 `iocomm_stats` 注释的「分母不随这些值返回」）——要算某端点的精确填充率，用本 dump。
 *   **两个值都是该端点的生效值**，不是全局默认值——所以**不要**用 `queue_budget_bytes` 的默认值去算填充率。
 *
 * 键名与类型属**契约**；新增键只允许在顶层与对象内追加（读取方忽略未知键）。
 * **例外（2026-11-05，N-40；2026-11-09，D-2 部分回退）**：`send_queue_depth` 曾从 `connections[]` **移到** `endpoints[]`（属一次性的破坏性字段搬移，本库尚未发布故无兼容负担）；D-2 裁决后在 `connections[]` **恢复同名字段**，两处并存——`endpoints[]` 的仍为端点级唯一值，`connections[]` 的仅是同一队列的逐连接读数（见上方字段口径）。
 * 「最后 N 条错误」属 v1.1（FR-5.5b）。 */
int32_t iocomm_diagnostic_dump(iocomm_runtime_t rt, char** out_text,
                               uint64_t* out_len, iocomm_error* err);
void    iocomm_free_text(char* text, uint64_t len);
```

---

---

## 9. 消息监控（信封级 + 可选载荷）

> **定位**：状态监控回答「链路健康吗」，消息监控回答「**这一条消息去哪了**」。
> 默认只记**信封元数据**；载荷捕获是显式、限时、限速、限量的调试能力。

### 9.0 v1 / v1.1 归属（**唯一权威**）

| 成员 | 所属 |
|---|---|
| `monitor_open` / `monitor_poll` / `monitor_close` / `monitor_get_stats` | v1 |
| `iocomm_mon_record` 全部**信封**字段（`capture_id` / `seq` / 时间 / 来源 / 连接 / `original_len` / `correlation_id` / `drop_reason` / `kind`） | v1 |
| `ring_capacity` / `retain_window` / `max_bytes` / `sample_per_mille` / `monitor_ttl_ms` | v1 |
| `max_payload_bytes` / `capture_per_mille` / `max_bytes_per_sec` / `max_total_bytes` / `capture_ttl_ms` | **v1.1**（v1 传非 0 视为 0） |
| `monitor_capture_set` | **v1.1**（v1 恒返回 `NOT_SUPPORTED`）。**v1 也导出该符号**——只是恒返回 `NOT_SUPPORTED`，保证同一份头文件可跨版本链接 |
| `iocomm_mon_record_payload` / 载荷视图 / `retained_*` | **v1.1** |
| `monitor_dump` 家族 | **v1.1** |
| `iocomm_mon_record.captured_len` / `flags` 的 `TRUNCATED` / `SAMPLED_OUT` | **v1.1**（v1 恒 0） |
| `iocomm_monitor_stats.capture_bytes` / `capture_throttled` / `capture_truncated` | **v1.1**（v1 恒 0；载荷捕获整体属 v1.1） |
| `iocomm_mon_record.lost_count` | **v1**（`kind == LOST` 时的聚合条数；其余 kind 恒 0）——2026-11-24 补，mi9 |
| `SLOW` 事件（`slow_threshold_ms`） | **v1.1** |
| `audit_fn` / `iocomm_audit_record` | **v1.1**（v1 走 `log_fn` 的 AUDIT 类别） |
| `stats.audit_events` | **v1**——计「已写 `log_fn` 的 AUDIT 类别」的事件数；v1.1 起改为计「已送交 `audit_fn`」 |
| `stats.protocol_errors` | **v1**（FR-5.4） |
| `stats.discovery_oversize` | **v1**（FR-2.9） |
| `process_epoch`（FR-9.3） | **v1.1**（v1 无此字段） |

> 这张表是**版本归属的唯一权威**；各节里的〔v1.1〕标注若与它冲突，以本表为准。
>
> **`INIT` 宏与非 0 默认（2026-11-24 补，mi8）**：`ICOMM_MONITOR_CONFIG_INIT` 给 v1.1 字段填的**并非全零**
> （`capture_per_mille = 1000`，其余四项为 0）。v1 库**同样忽略**这些字段——「传非 0 视为 0」的规则对 INIT 值一视同仁，
> 调用方用 INIT 宏后**无需**再手动清零 v1.1 字段。

### 9.0b 多个监控者的重叠作用域（**唯一口径**）

| 情形 | 规则 |
|---|---|
| 同一消息被 **N 个 monitor** 看到 | 每个 monitor **各记一条**（各自独立的环、独立配额、独立 `capture_id` 序列）；`stats` 按 monitor 独立统计，**不跨 monitor 去重** |
| **端点级 + 连接级** monitor 同时覆盖同一连接 | 同样**各记一条**——作用域重叠不合并 |
| 配额 | `monitor_budget_bytes` 按**每个 monitor 的 `max_bytes` 之和**计，重叠不减免（两个 monitor 各占一份配额） |
| `seq` | **每 monitor 独立单调**，不保证跨 monitor 可比 |

### 9.1 事件与丢弃原因

```c
typedef enum iocomm_mon_kind {
    ICOMM_MON_SENT      = 1,   /* **成功入队**后才产生（同步/异步同口径）；不等于已送达 */
    ICOMM_MON_RECEIVED  = 2,   /* 从传输收到（帧解码完成） */
    ICOMM_MON_DELIVERED = 3,   /* 已交付应用（推给回调 / 进入 recv 队列） */
    ICOMM_MON_DROPPED   = 4,   /* 被丢弃，原因见 drop_reason */
    ICOMM_MON_SLOW      = 5,   /* 见下方「SLOW 的配对规则」 */
    ICOMM_MON_LOST      = 6,   /* **聚合**：监控环满导致的丢失（见 C4） */
} iocomm_mon_kind;

typedef enum iocomm_drop_reason {
    ICOMM_DROP_NONE          = 0,  /* 非 DROPPED 记录使用（`kind != DROPPED` 时 drop_reason 恒为 0） */
    ICOMM_DROP_QUEUE_FULL    = 1,  /* 队列满且策略为 DROP_OLDEST / DROP_NEWEST → **被策略丢弃**（发送侧或接收侧） */
    ICOMM_DROP_NO_SUBSCRIBER = 2,  /* 端点扇出时无已建立连接 */
    ICOMM_DROP_TIMEOUT       = 3,  /* 异步发送排队超过 send_options.queue_timeout_ms */
    ICOMM_DROP_PEER_GONE     = 4,  /* 连接已断开时仍有待发消息 */
    ICOMM_DROP_BACKPRESSURE  = 5,  /* 队列满且策略为 ERROR → **入队前被拒绝**（发送侧；接收侧无返回方，见 §6.1。
                                    * **inproc 上接收队列由发送方 write 填充、满即 WouldBlock，故接收侧同样无此记录**） */
    ICOMM_DROP_TOO_LARGE     = 6,  /* 帧超过 max_message_size（入站关闭连接） */
} iocomm_drop_reason;
```

> **枚举值约定（本条枚举与 `iocomm_overflow_policy` 同口径）**：0 一律保留为哨兵（「无 / 默认 /
> 保持当前值」），**合法取值在 C 与 Rust 两侧都写显式 discriminant**，并由静态断言锁死
> （C 侧 `_Static_assert`；Rust 侧 `const _: () = assert!(...)`；C99 下用负数组尺寸的等价技巧）。`drop_reason` 不进入**节点间的帧格式**，
> 只作为监控记录字段出现（dump 快照按 `sizeof(iocomm_mon_record)` 原样导出，该格式同样未发布）；
> 因此值可以整体更换。**首次发布后**本枚举按「只追加、不复用、不重排」执行。

> **SLOW 的配对规则（唯一权威）**：只有当 ① `direction == BOTH`、② 该消息 `correlation_id != 0`、
> ③ SENT 与 RECEIVED 落在**同一连接** 时，才计算 `RECEIVED.ts_mono - SENT.ts_mono`；
> 超过 `slow_threshold_ms` 则产生**一条** `SLOW` 记录（携带 `correlation_id`，`ts_mono_ns` 取 RECEIVED 的值）。
> **无法配对的消息不产生 SLOW**（宁可少报，不可错配）。`direction` 为 `IN` 或 `OUT` 时不产生 SLOW。
>
> **`DROPPED` 是「业务消息被丢」**，与 `LOST`（**监控自己的记录**没写进去）是两回事。
> **环满时的规则**：业务消息的 `DROPPED` 记录**只在环有空位时写入**；环满时业务丢弃仍计入
> `stats.business_dropped`，监控自身的丢失由**一条聚合的 `LOST` 记录**表达（见 C4），**不递归**。

### 9.2 记录

```c
typedef struct iocomm_mon_record {
    uint32_t size;              /* 库写入 = sizeof(iocomm_mon_record)；调用方无需预置（§3.1）。
                                 * **结构体冻结**（§2 末注，2026-11-20 N-66）——`monitor_poll` 是数组出参，
                                 * 两侧 `sizeof` 一旦不同会逐条错位；新增字段须走 `iocomm_monitor_poll_v2` */
    uint16_t kind;              /* iocomm_mon_kind */
    uint16_t drop_reason;       /* iocomm_drop_reason；非 DROPPED 时为 0 */

    uint64_t capture_id;        /* **本记录在监控环中的唯一 ID，永不复用** */
    uint64_t seq;               /* 每来源发送操作单调（扇出时同一 send 的多条记录共享该 seq） */
    uint64_t ts_mono_ns;        /* 单调时钟：时延与排序。**与本进程内 `iocomm_peer_status.last_*_ns` 同一零点**
                                 * （系统 boot，Linux `CLOCK_BOOTTIME` / Windows QPC；**计挂起**），
                                 * 故同一 Runtime 内的两者可直接相减（架构 §6.5 / §6.5a）。
                                 * **同机不同 Runtime 的相减不在契约内**——`last_*_ns` 来自**对被监控连接**的观测
                                 * （可能是远端节点），与本进程的 `ts_mono_ns` 不同源；跨节点时间比较一律不可信。
                                 * **不跨机、跨重启不可比**。 */
    uint64_t ts_wall_ns;        /* 墙钟：仅用于人读与本地对齐，**不可跨机比较** */

    uint64_t src_node;
    iocomm_conn_t conn;

    uint32_t original_len;      /* 原始载荷长度 */
    uint32_t captured_len;      /* 实际捕获字节数；0 = 未捕获。区分看 flags：
                                 * SAMPLED_OUT 置位 = 未捕获；未置位且 original_len==0 = 捕获了空载荷 */
    uint64_t correlation_id;

    uint8_t  flags;             /* ICOMM_MON_FLAG_* */
    uint8_t  reserved[7];
    uint32_t lost_count;        /* **仅 kind==LOST**：本批聚合条数（≤1024）；其余为 0 */
} iocomm_mon_record;

#define ICOMM_MON_FLAG_TRUNCATED   0x01  /* captured_len > 0 且 < original_len */
#define ICOMM_MON_FLAG_SAMPLED_OUT 0x02  /* 未捕获：捕获关闭 / 采样略过 / capture_ttl 到期 */
```

**`flags` 的判定规则（唯一权威）**：

| 情形 | `captured_len` | `TRUNCATED` | `SAMPLED_OUT` |
|---|---|---|---|
| 捕获关闭（`max_payload_bytes == 0`） | 0 | ❌ | ✅ |
| 采样略过 | 0 | ❌ | ✅ |
| 完整捕获 | == `original_len` | ❌ | ❌ |
| 截断捕获 | 0 < `captured_len` < `original_len` | ✅ | ❌ |
| 零长载荷 | 0 且 `original_len == 0` | ❌ | ❌ |

> **`TRUNCATED` 只在 `captured_len > 0` 时才可能置位。** 未捕获一律用 `SAMPLED_OUT`。

**载荷不在记录内**：库在记录产生时把捕获的载荷**深拷贝进 arena**，
通过 §9.4 的 `iocomm_mon_record_payload()` 取得视图（生命周期见 `retain_window`）。
**arena 保留规则**：载荷的 arena 块与所属记录同寿命——记录离开 `retain_window` 时一并释放并回收。

### 9.3 监控者配置

```c
/* 〔v1.1〕载荷捕获相关字段（max_payload_bytes 及以下四项）在 v1 中恒按「捕获关闭」处理：
 * 即使传入非 0 也视为 0。`iocomm_monitor_capture_set` 在 v1 下恒返回 `NOT_SUPPORTED`（§9.0）。 */
typedef struct iocomm_monitor_config {
    iocomm_abi_header hdr;

    /* 作用域（0 = 全部） */
    iocomm_endpoint_t ep;
    iocomm_conn_t     conn;
    uint8_t  direction;          /* **0 = 保持 §1 的「默认」哨兵含义** = BOTH（本字段的默认值）。
                                  * 1 = IN、2 = OUT；> 2 → INVALID_ARGUMENT（§9.3 校验）。
                                  * 与 `iocomm_overflow_policy` 「1 起、0 为默认」同构——本字段的默认值**恰好是** BOTH，
                                  * 因此 0 既不歧义也不需要第二个枚举值（2026-11-24 澄清 mi2） */
    uint8_t  reserved8[7];

    /* 环形缓冲 */
    uint32_t ring_capacity;      /* 条数上限，默认 1024 */
    uint32_t retain_window;      /* 记录被 poll 取出后仍可查视图的 poll 次数，默认 64 */
    uint64_t max_bytes;          /* 字节上限，统计口径见下 */

    /* 采样与阈值 0–1000 / ms */
    uint32_t sample_per_mille;   /* 元数据采样，默认 1000 */
    uint32_t slow_threshold_ms;  /* 端到端时延阈值，0 = 关闭 SLOW 事件 */

    /* 载荷捕获 —— max_payload_bytes == 0 表示完全关闭 */
    uint32_t max_payload_bytes;  /* 单条截断上限 */
    uint32_t capture_per_mille;  /* 载荷采样，默认 1000 */
    uint64_t max_bytes_per_sec;  /* 速率上限，0 = 不限 */
    uint64_t max_total_bytes;    /* 累计上限，0 = 不限 */
    uint64_t capture_ttl_ms;     /* **仅**结束载荷捕获；0 = 不自动结束；到期后 SAMPLED_OUT。
                                    * 再次 capture_set(on=1) 会重新开始捕获并重置该 TTL */

    uint64_t monitor_ttl_ms;     /* 整个监控者的寿命；0 = 不自动关闭 */
    uint8_t  reserved1[7];
} iocomm_monitor_config;

#define ICOMM_MONITOR_CONFIG_INIT \
  { { sizeof(iocomm_monitor_config), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 }, \
    0, 0, 0, {0}, 1024, 64, 4u << 20, 1000, 0, \
    0, 1000, 0, 0, 0, 0, {0} }
```

**默认值与语义**

| 字段 | 默认 | 语义 |
|---|---|---|
| `ring_capacity` | 1024 | 条数上限 |
| `retain_window` | 64 | 记录被 poll 取出后，其载荷视图在接下来多少次 poll 内仍有效；期间对应槽位不被复用。**0 = 视图立即失效**（相当于不保留，仅返回记录本身） |
| `max_bytes` | 4 MiB | 0 = 使用默认 4 MiB（与 `ring_capacity` 不同，0 不报错）。**口径 = 该监控者的监控内存总量**：`现存记录数 × sizeof(iocomm_mon_record) + 已捕获载荷字节`。**记录离开 `retain_window` 后一并释放**，字节归还；**实际生效的是与 `ring_capacity` 中先到者** |
| `sample_per_mille` | 1000 | 元数据全量进环 |
| `slow_threshold_ms` | 0 | 关闭 `SLOW` 事件 |
| `max_payload_bytes` | **0** | **载荷捕获关闭** |
| `capture_per_mille` | 1000 | 仅捕获开启时生效 |
| `max_bytes_per_sec` | 0 | 不限速（不推荐）。>0 时按 **1 秒滑动窗口**限速：窗口内捕获字节达上限后，**本次消息不捕获载荷**（仍记元数据，置 `SAMPLED_OUT`，`capture_throttled++`），窗口滚动后恢复 |
| `max_total_bytes` | 0 | 不设累计上限（不推荐） |
| **`capture_ttl_ms`** | 0 | 到期后**停止捕获载荷**，元数据继续记录 |
| **`monitor_ttl_ms`** | 0 | 到期后**关闭整个监控者**；上限 24 h |

> **内存模型**（D-09 / B-09 定稿）：**环的存储一次性预分配**（`ring_capacity × sizeof(record)`，在 `monitor_open` 时分配）；
> **记录槽位按需占用**，离开 `retain_window` 时归还（AC-72）；`max_bytes` 是**记账上限**，不是预留量。
> 另有 1 条 LOST 槽在 `max_bytes` 之外单独计。
> **`max_bytes` 覆盖记录 + 载荷**，见上表；`max_total_bytes` 是**累计**配额，不参与任何配额计算。
> **v1（载荷捕获关闭）**：`max_bytes` 只计记录，**默认固定 4 MiB**（约 4 万条），不随 `ring_capacity` 自动收紧——
> 默认值只允许一个，避免「同一配置在两种口径下得到不同上限」。要更小的占用请显式设置 `max_bytes`。
> **预分配失败** → `RESOURCE_EXHAUSTED`。
> 所有监控者的 **`max_bytes` 之和**（已提交配额，**不是实际占用**）不得超过全局预算 `runtime_config.monitor_budget_bytes`（0 = 默认 64 MiB）；
> 超预算（`monitor_open` 时即检查）或实际分配失败 → `RESOURCE_EXHAUSTED`。
> **`max_total_bytes` 不受预算限制**：它是累计配额，可在远大于工作集时配置（如 512 MiB），
> 达到后按 §9.4 的 `RESOURCE_EXHAUSTED` 规则停止捕获。
>
> **消息尺寸上限**：`max_message_size`（默认 1 MiB）约束**整帧**——`20 + tlv_len + payload_len`
> （见 [线格式 §1](wire-format.md)），即**发送方可见的 payload 上限比该值小约 20–80 B**。
> 该值**下限 56 B**（`20` 帧头 + `SEQ`/`TS_SEND`/`SOURCE_NODE` 三项必填 TLV 共 36 B）：低于此值则任何 `DATA` 帧都无法通过校验，`runtime_create` 返回 `INVALID_ARGUMENT`（见 §6.0）。
> **该值上限 1 GiB**（2026-11-18，N-62）：`runtime_create` / `reconfigure` 越界返回 `INVALID_ARGUMENT`。
> 它与**队列字节预算完全解耦**——`queue_budget_bytes` 可以小于 `max_message_size`，此时大消息仍能进入**空队列**
> （见 §6.0「空队列无条件接受一条消息」）。这与线上「本端能收多大帧」（`max_frame_bytes` 协商，[线格式 §5](wire-format.md)）
> 是同一件事的两种表述：**尺寸协商只受 `max_message_size` 约束，不受队列预算影响**。
> 在发送侧**先于入队**检查——
> **同步返回**（`TOO_LARGE` 属于「不可能再回调」的入队前失败，见 §6.2）：
> 同步 `conn_send` / `endpoint_send` 与异步 `*_send_async` **一律同步返回 `ICOMM_ERR_TOO_LARGE`**，
> 异步**不会**再触发 `on_done`（AC-78）。**不入队**。
> 接收侧超限：关闭该连接（`DISCONNECTED`）并产生一条 `DROPPED(reason=TOO_LARGE)` 记录。
> **发送侧超限不产生 DROPPED**（消息从未入队，只返回错误码）。
>
> **入队前失败是否产生监控记录（唯一口径）**：
>
> | 情形 | `SENT` | `DROPPED` |
> |---|---|---|
> | 发送队列满且策略为 `ERROR` | ❌ | ✅ `BACKPRESSURE` |
> | 扇出时**无连接** | ❌ | ✅ `NO_SUBSCRIBER` |
> | 连接在**入队前**已断开 | ❌ | ✅ `PEER_GONE` |
> | `TOO_LARGE`（超过 `max_message_size`） | ❌ | ❌（编程错误，不是运行期事件） |
> | 句柄无效 / 参数非法 / 未持有连接 | ❌ | ❌ |
>
> 前三行是**运行期事件**，正是监控要回答的「这条消息为什么没发出去」；后两行是调用方的编程错误，
> 只走返回值 / `on_done`，不进监控环（否则误用会污染监控）。
>
> **多条同时命中时的优先顺序**（高 → 低）：**句柄/参数 → `TOO_LARGE` → `PEER_GONE` → `BACKPRESSURE` → `NO_SUBSCRIBER`**。
> 只报**第一条**命中的：例如连接已断开且队列也满，报 `PEER_GONE`，不报 `BACKPRESSURE`。
> **同步与异步在这一点上完全一致**——异步被拒同样不产生 `SENT`，同样产生对应的 `DROPPED`。
>
> **`PEER_GONE` 的两种形态**（二者语义不同，都应实现）：
> - 入队**前**已知连接已断开 → 入队失败，返回 `DISCONNECTED`，产生 `DROPPED(PEER_GONE)`；
> - 消息已**入队**（已产生 `SENT`）后连接断开 → 队列清空，逐条产生 `DROPPED(PEER_GONE)`，
>   异步的 `on_done(code = ICOMM_ERR_DISCONNECTED)`。
> **自动重连不改变这两条**（2026-11-04，N-06）：断开即结算，重连成功后**不重放**；重连窗口内的新发送
> 走「入队前已断开」形态（见架构 §5.2c）。
>
> 已产生 `SENT` 的消息，其后续结局是 `DROPPED(TIMEOUT / PEER_GONE)`、`DELIVERED` 或取消——
> **`SENT` 之后出现 `DROPPED` 是正常序列**（SENT = 已入队，不是「已送达」）。
> 监控记录中 `original_len` 仍为实际长度。
>
> **参数校验**：`max_bytes` 非 0 时须 ≥ `sizeof(iocomm_mon_record)`；`sample_per_mille` / `capture_per_mille` > 1000、`ep` 与 `conn` 同时非 0、
> `direction > 2`、`ring_capacity == 0`、`max_bytes` 非 0 时小于 `sizeof(iocomm_mon_record)` 均返回 `INVALID_ARGUMENT`。
> **`retain_window` 的规模约束**：它按 poll 次数计，但其实际占用 = `retain_window × 单次 poll 的最大条数`。
> 实现须保证「被保留的记录数」不超过 `ring_capacity`，超出时**提前回收最旧的保留记录**（视图随之失效，返回 `NOT_FOUND`）。
> 这是资源保护，不是配置错误。
> `iocomm_monitor_poll` 的 `cap == 0` 或 `buf == NULL` → `INVALID_ARGUMENT`（`timeout_ms` 仍生效）。
>
> **两个 TTL 必须分开**：载荷捕获要能自动收手（防「忘了关」），但元数据监控不应因此中断。

### 9.4 监控 API

```c
/* 生效点：返回 ICOMM_OK 时，此后**入队**的消息都会进入该 monitor（返回前已在环中的不补记）。
 * 线程：任意线程。 */
int32_t iocomm_monitor_open(iocomm_runtime_t rt,
                            const iocomm_monitor_config* cfg,
                            iocomm_monitor_t* out, iocomm_error* err);

/* 拉取事件（不使用回调）。
 * - timeout_ms == 0：非阻塞，返回 OK + out_n（可为 0）
 * - timeout_ms  > 0：阻塞至有记录 / 超时（OK + out_n=0）/ 监控者关闭（CLOSED）
 * - 若 monitor_ttl_ms 已到期：**在本次 poll 中释放资源并返回 CLOSED**
 * - loop 线程上：**仅允许 timeout_ms == 0**；>0 时返回 WOULD_DEADLOCK。
 *   （poll 只读私有环、不需要 loop 推进，所以 manual 单线程必须能非阻塞 poll。） */
int32_t iocomm_monitor_poll(iocomm_runtime_t rt, iocomm_monitor_t mon,
                            iocomm_mon_record* buf, uint32_t cap,
                            uint32_t* out_n, uint64_t timeout_ms,
                            iocomm_error* err);

/* 取得记录的载荷视图。用 capture_id 定位（**不要用 seq**：扇出会让
 * 一条 send 产生 N 条同 seq 记录，且 seq 会随环回绕复用）。
 * 有效期：**在该记录被 poll 取出后的 retain_window 次 poll 内有效**
 * （retain_window 见 §9.3，默认 64）；窗口结束或 monitor close 后失效。
 * 窗口内对应的环槽位**不会被生产端复用**。 */
int32_t iocomm_mon_record_payload(iocomm_runtime_t rt, iocomm_monitor_t mon,
                                  uint64_t capture_id, iocomm_slice* out,
                                  iocomm_error* err);

/* 导出**当前快照**（不清空环）。
 * **不与 poll 并发**：须由同一 monitor 的消费线程串行调用（见 §9.4 线程规则）。
 * 导出内部拷贝一份一致快照，调用方用 iocomm_free_text 释放。 */
int32_t iocomm_monitor_dump(iocomm_runtime_t rt, iocomm_monitor_t mon,
                            char** out, uint64_t* out_len, iocomm_error* err);

typedef struct iocomm_monitor_stats {
    uint32_t size;             /* 结构体**冻结**（§2 末注，2026-11-20 N-66）；新增指标须走 _v2 入口 */
    uint32_t reserved0;
    uint64_t emitted;            /* 成功写入环的记录数 */
    uint64_t lost;               /* 因环满丢失的记录数 */
    uint64_t business_dropped;   /* 业务消息丢弃数（含未写入记录的） */
    uint64_t capture_bytes;
    uint64_t capture_throttled;
    uint64_t capture_truncated;
    uint8_t  degraded;           /* 1 = 最近发生过丢失 */
    uint8_t  reserved1[7];
} iocomm_monitor_stats;

#define ICOMM_MONITOR_STATS_INIT { sizeof(iocomm_monitor_stats), 0 }

/* 〔v1.1〕运行时开关载荷捕获（FR-10.14）。v1 下恒返回 ICOMM_ERR_NOT_SUPPORTED。
 *
 * **v1 优先级（2026-12-02 N-109）**：`NOT_SUPPORTED` 先于任何运行态错误——v1 库中该入口
 * 根本不存在功能，**即使 Runtime 已 Stopped（矩阵 §3.2.1 会把它判 `CLOSED`），v1 仍返回 `NOT_SUPPORTED`**，
 * 不返回 `CLOSED`。Stopped 判 `CLOSED` 只适用于该入口已实现的版本（v1.1+）。
 *
 * 整定的状态机：
 *
 *   初始状态（monitor_open 后）：
 *     - max_payload_bytes > 0  → 捕获**已开启**（打开监控即捕获）
 *     - max_payload_bytes == 0 → 捕获**永久关闭**（无可用上限）
 *
 *   capture_set(on=1)：
 *     - max_payload_bytes == 0        → ICOMM_ERR_INVALID_STATE，不产生审计
 *     - 已开启                         → ICOMM_OK，不重复产生审计
 *     - max_total_bytes 已达上限       → ICOMM_ERR_RESOURCE_EXHAUSTED，不产生审计
 *     - 否则（含 capture_ttl 到期后）  → 开启，产生 CAPTURE_ON 审计；
 *                                       若之前因 capture_ttl 到期而关闭，**重置该 TTL**
 *   capture_set(on=0)：
 *     - 已关闭                         → ICOMM_OK，不产生审计
 *     - 否则                           → 关闭，产生 CAPTURE_OFF 审计
 *
 *   自动停止（capture_ttl_ms 到期 / max_total_bytes 达到）**都视为「关闭」，
 *   各产生一次 CAPTURE_OFF 审计**（若此前为开启态）。
 *
 * 线程：任意线程可调用（内部加锁）。**在 loop 线程 / 回调内同样允许**——
 * 这是对 FR-6.7「回调/loop 线程上调用同步 API 返回 WOULD_DEADLOCK」的**显式例外**，
 * 因为该操作不依赖 loop 推进。若加锁不可即时取得，返回 ICOMM_ERR_WOULD_BLOCK。
 * 生效时机：返回时状态已可见（同一 monitor 后续记录立即按新状态处理）。 */
int32_t iocomm_monitor_capture_set(iocomm_runtime_t rt, iocomm_monitor_t mon,
                                   uint8_t on, iocomm_error* err);

int32_t iocomm_monitor_get_stats(iocomm_runtime_t rt, iocomm_monitor_t mon,
                                 iocomm_monitor_stats* out, iocomm_error* err);

int32_t iocomm_monitor_close(iocomm_runtime_t rt, iocomm_monitor_t mon,
                             iocomm_error* err);
```

**线程安全**：**同一 `monitor` 同一时刻只允许一个线程 `poll` / 查载荷 / `close`**
（内部为 SPSC：生产端 loop 线程，消费端调用方）。多个 `monitor` 互不影响。
`iocomm_monitor_get_stats` 可任意线程调用（返回拷贝）。

### 9.5 审计 sink（回调）

```c
typedef enum iocomm_audit_kind {
    ICOMM_AUDIT_ENDPOINT_CREATE = 1,
    ICOMM_AUDIT_ENDPOINT_DESTROY,
    ICOMM_AUDIT_CONNECT,
    ICOMM_AUDIT_DISCONNECT,
    ICOMM_AUDIT_SUBSCRIBE,
    ICOMM_AUDIT_UNSUBSCRIBE,
    ICOMM_AUDIT_RECONFIGURE,
    ICOMM_AUDIT_CONTROL,        /* runtime_start / stop / drain / endpoint_set_overflow；detail = 子类型 */
    ICOMM_AUDIT_MONITOR_OPEN,
    ICOMM_AUDIT_MONITOR_CLOSE,
    ICOMM_AUDIT_MONITOR_CAPTURE_ON,
    ICOMM_AUDIT_MONITOR_CAPTURE_OFF,
} iocomm_audit_kind;

typedef enum iocomm_ctrl_subtype {
    ICOMM_CTRL_START = 1, ICOMM_CTRL_STOP, ICOMM_CTRL_DRAIN, ICOMM_CTRL_SET_OVERFLOW,
} iocomm_ctrl_subtype;

struct iocomm_audit_record {
    uint32_t size;               /* 结构体**冻结**（§2 末注，2026-11-20 N-66） */
    uint32_t kind;               /* iocomm_audit_kind */
    uint64_t seq;                /* runtime 内单调分配；并发回调的到达顺序可能与之不同，按 seq 排序与检漏 */
    uint64_t ts_wall_ns;
    uint64_t subject;            /* 相关句柄或节点 */
    uint64_t detail;             /* 低基数细节：CONTROL 时为 ICOMM_CTRL_* 子类型；其余为 0 */
    int32_t  result;             /* ICOMM_OK 或错误码 */
    uint32_t reserved0;
};

#define ICOMM_AUDIT_RECORD_INIT { sizeof(iocomm_audit_record), 0, 0, 0, 0, 0, 0, 0 }
```

> **形态**：v1.1 的审计是**创建期固定、运行期不可改的回调 sink**（`runtime_config.audit_fn`），
> **不是**独立句柄 / 环 / poll。行业做法一致：OPC UA 用 Event Notification + Subscription、
> DDS Security 用 Logging Plugin、gRPC 用 `AuditLogger` 回调、nng 用 `nng_log_auth`——
> 共性都是「稳定事件 schema + 可插拔 sink」，留存与存储交给宿主或 SIEM。
> 库内的几 MB 环最多覆盖几分钟到几小时，远不够现场留存；v1 无认证，`subject` 只是句柄，
> 没有真正的「谁」。完整取舍见 [ADR-002](../adr/ADR-002-message-addressing-and-ownership.md)。
>
> **回调契约**（实现与调用方都必须遵守）：
> 1. **在生产线程上同步调用**——`endpoint_create`、`connect`、`subscribe`、`reconfigure`、
>    `monitor_open` 等入口的执行线程。审计事件只出现在**控制面**（每秒最多几次），不在逐消息热路径。
> 2. **可能被多线程并发调用** → `audit_fn` 必须线程安全。
> 3. **禁止阻塞**（不做 I/O、不等待、不睡眠）。
> 4. **禁止在回调内调用任何 `iocomm_*` 函数**（重入）。
> 5. 未设置时（`audit_fn == NULL`）回退到 `log_fn` 的 AUDIT 类别；
>    `log_fn` 也为 NULL 时事件直接丢弃（不缓存、不补发）。
>
> **事件计数**并入 `iocomm_stats.audit_events`（见 §8），没有独立的 `audit_stats`。
> **审计记录不含业务载荷**。参照 OPC UA `AuditEventType`：谁 × 做了什么 × 何时 × 结果。
> **库只提供机制**：记录策略、留存时长、访问控制属于上层。
> **版本**：`audit_fn` 属 v1.1（M7）；v1 由 `log_fn` 的结构化 AUDIT 事件承担。

### 9.6 硬性契约（编号 C1–C12，避免与里程碑 M1–M7 混淆）

| # | 契约 |
|---|---|
| **C1** | 监控**永不反压主链路**：入队失败只丢记录并计数，生产者不受影响。**`monitor_ttl_ms` 到期后到达的事件直接跳过，不计入 `lost`/`degraded`**（那是「有意关闭」，不是丢失） |
| **C2** | 每个监控者**独立有界队列**（条数 + 字节双上限，先到者生效）；一个慢监控者不影响另一个 |
| **C3** | **热路径零同步 I/O、零分配**：只写定长记录 + 可选 memcpy 进**预分配** arena |
| **C4** | 环满时：新记录**写入失败**（不覆盖旧记录）→ `stats.lost++`、`degraded=1`。**LOST 槽位在 `ring_capacity` 之外额外分配 1 条**（有效业务容量仍是 `ring_capacity`，`max_bytes` 之外另计 1 条 LOST 槽）。每满 1024 次丢失就更新该槽位（`lost_count` 存本批条数，`capture_id` 每次**重新分配**——LOST 槽位**独占一个 `capture_id`**，不复用其他记录的值；`monitor_close` 时若尾批不足 1024 条，仍写入该槽一次）。**in-band LOST 是 best-effort，`stats.lost` / `stats.degraded` 才是权威信号**。poll **只读**，不写环 |
| **C5** | 载荷捕获**默认关闭**；开启后受 `max_payload_bytes` / `max_bytes_per_sec` / `max_total_bytes` / `capture_ttl_ms` 四重约束 |
| **C6** | `flags` 的置位规则见 §9.2 表；**`TRUNCATED` 仅当 `captured_len > 0`** |
| **C7** | 开启/关闭载荷捕获、打开/关闭监控者**必须**产生审计事件。顺序固定为：`monitor_open` →（`max_payload_bytes > 0` 时）`CAPTURE_ON` → 之后每次状态迁移按 §9.4 产生 `CAPTURE_ON` / `CAPTURE_OFF` → `monitor_close` 时若捕获仍开启，先产生一条 `CAPTURE_OFF`，再产生 `MONITOR_CLOSE`。**每次迁移恰好一条；重复设置同一状态不产生** |
| **C8** | `monitor_ttl_ms > 24h` → `monitor_open` 返回 `INVALID_ARGUMENT` |
| **C9** | `runtime_destroy` 时所有监控者自动关闭，未送出的记录丢弃（不阻塞）。**该路径不产生 `MONITOR_CLOSE`** |
| **C10** | 同一 monitor 的 `poll` / 载荷查询 / `close` **必须由同一线程串行调用** |
| **C11** | `iocomm_monitor_close` 有两条路径，各产生**恰好一条** `ICOMM_AUDIT_MONITOR_CLOSE`：① **显式关闭**——在被调用线程上同步产生；② **`monitor_ttl_ms` 到期**——由 loop 线程在标记 expired 时产生。**`runtime_destroy` 路径不产生**（与 C9 一致） |
| **C12** | `audit_fn == NULL` 时**回退 `log_fn` 的 AUDIT 类别**（v1 行为）；两者都为 NULL 时事件直接丢弃（不缓存、不补发） |

### 9.7 dump 线格式

```
[8]  magic = "IOCMON\0\1"
[4]  version = 1
[4]  flags   (bit0 = little-endian)
[8]  record_count
[8]  payload_bytes
--- 记录区（record_count × sizeof(iocomm_mon_record)）---
--- 载荷区（变长，按 capture_id 升序，每条为 [4]len + bytes）---
```

- 所有多字节整数按 `flags.bit0` 指定端序；读取方必须先解头再解记录。
- 版本升级只允许**尾部追加**字段，读方按 `size` 判断——**仅适用于本 dump 文件格式自身**；
  记录区步长 `sizeof(iocomm_mon_record)` 所依赖的结构体是**冻结的**（§2 末注），故 v1 的 `version = 1` 与记录布局同时冻结；
  将来增字段 = `version + 1` + 新 `iocomm_mon_record_v2`，读取方按顶层 `version` 分派。
- dump 是环的忠实快照；载荷只在捕获开启时存在，此时其长度随记录写入，字节进 payload 区。

### 9.8 明确不做

| 不做 | 理由 |
|---|---|
| 全量载荷默认落盘 | 隐私/带宽/存储；违反「载荷不透明」前提 |
| 在收发线程执行监控回调 | 延迟与故障耦合 |
| 无界缓冲 | 内存耗尽 |
| 库内字段级过滤 / 内容审计 | 没有数据格式 |
| 替代 Wireshark / PRONETA | 超出通信层职责 |
| 宣称「满足 IEC 62443」 | 标准要求的是安全事件可审计，不是业务载荷留存 |
| **跨进程 / 集中式监控**（2026-11-05，N-42） | 监控作用域 = 本 Runtime；管理进程须在每进程内各嵌 Runtime 自行汇总。**v2 评估** |
| **事件循环投递入口（`post` 类）**（2026-11-05，N-43） | 回调内做异步发送 + 置标志、数据处理放 `run_once` 之后即可覆盖；**v2 评估** |
| **多通信域 / 网络级分区**（2026-11-05，N-44） | 单发现域；硬隔离用 VLAN / ACL / 独立网卡 / netns。**域 ≠ 安全边界**；v2 与 TLS 同批评估 |
| **发现端口可配置**（2026-11-10，D-4） | 端口块固定在 `23100..23200`；宿主机级问题，且端口即发现域。**v2 与 `domain_id` / TLS 同批评估** |

> **跨进程监控的替代做法**（v1）（2026-11-05，N-42）：本库不提供跨进程指标通道，但调用方仍可：
> ① 在各进程内用 `monitor_open(rt, ep=0)` + `monitor_poll` 自行聚合；② 用 `iocomm_diagnostic_dump` 取 JSON 快照
> （作用域仍是本 Runtime）；③ 经应用自有通道（如共享内存、MQ）汇总到管理进程。**库不代劳，但也不阻止**。

> **信任模型（v1）**：任何持有 `iocomm_runtime_t` 的调用方都可以用 `ep=0` 打开监控读取全部消息元数据。
> v1 **信任同进程调用方**；跨进程/多租户隔离留到 v2。


## 10. 版本协商算法（宿主侧）

```
1. 取得对端的 iocomm_abi_header
2. hdr->size < sizeof(iocomm_abi_header)      → 拒绝（头部不完整）
3. hdr->abi_major != ICOMM_ABI_MAJOR          → 拒绝（不做「尽力兼容」）
4. minor 允许任意方向差异，不做拒绝；正确性由第 6 步的 size 检查保证
5. (hdr->features_required & ~host_features)   → 拒绝并列出缺失能力位
6. 访问任何字段前：
   offsetof(field) + sizeof(field) <= hdr->size 才读，否则按默认值
```

| 变更类型 | 版本动作 |
|---|---|
| **输入**结构体尾部追加字段 / 函数指针 | `minor + 1`（旧库按 `hdr.size` 只读已知前缀，安全） |
| **输出**结构体的任何布局变化（追加 / 重排 / 删字段 / 改宽度） | **一律不允许**——新增 `_v2` 输出结构体与新入口，旧入口与旧结构体原样保留（§2 末注，2026-11-20 N-66 / B1·B2） |
| 改变已有**输入**字段语义、删除输入字段 | `major + 1`，入口名换 `_v2` |
| 新增能力但不改布局 | feature 位 |
| 仅实现修复 | 都不动 |

> **发布前的一次性布局调整**：本头文件**尚未发布**，没有需要兼容的宿主。2026-10-21 的四项设计收敛
> **（删 `key` / 删 `delivery_class` / accept 借用语义 / 审计改 `audit_fn`，见 [ADR-002](../adr/ADR-002-message-addressing-and-ownership.md)）
> 在发布前直接改布局，**不升 `abi_minor`**——它们不是「向后兼容的追加」，升 minor 会误导。
> **首次发布后**再按上表执行。

> **发布前的同批调整（2026-10-21，同样不升 `abi_minor`）**：`send_options` 尾部追加 `queue_timeout_ms`；
> `runtime_config` 追加 `node_name` / `node_name_len`；新增 `iocomm_runtime_node_id()` / `iocomm_runtime_node_name()`；
> `listen_transport` 文档化 `"inproc"`；删除 `discovery_config.registry_plugin`。理由与上一段相同——尚无需要兼容的宿主，
> 升 minor 会把「发布前定型」误报成「向老宿主向后兼容」。

> **发布前的同批调整（2026-11-04，同样不升 `abi_minor`）**：**N-12 套接字参数**——
> `endpoint_config` 尾部追加 `tcp_nodelay`（`uint8_t`，0 = 默认**开**）/ `reserved9` / `listen_backlog`（`uint16_t`，0 = 默认 128）；
> `tune_config` 尾部追加同名字段（0 = 保持）。二者均**只做尾部追加**，按本文件「输入结构体尾部追加 → `minor + 1`」的
> **发布后**规则应升 minor；但这批改动与 2026-10-21 同属**发布前定型**（尚无可兼容宿主，见上式），故
> **不升 `abi_minor`**，与既有 `send_options.queue_timeout_ms` 等保持同一口径。首次发布后任何此类**输入**结构体追加一律升 minor。
> 同批仅改注释/文档、不动布局的：N-04（`node_id` / `state_dir` 语义）、N-05（`connect_node` 解析规则）、
> N-06（重连语义）、N-07（心跳默认值）。

> **发布前的同批调整（2026-11-18，同样不升 `abi_minor`）**：**N-62 队列字节预算与消息上限解耦**——
> `runtime_config` 尾部追加 `queue_budget_bytes` / `queue_total_bytes`（`uint64_t`，0 = 默认 64 MiB / 256 MiB）；
> `tune_config` 尾部追加同名字段（0 = 保持）；**`endpoint_config` 尾部追加 `queue_budget_bytes`**（N-63；0 = 用 runtime 值）；`iocomm_stats` 尾部追加 `send_queue_bytes` / `recv_queue_bytes`
> （见 §8，N-55）；`diagnostic_dump` 的 JSON 追加同名字节键（JSON 键追加不影响读取方，见 §8 注释）。
> 同时改**取值约束**（不动布局）：`max_message_size` 上限 **64 MiB → 1 GiB**；队列字节上限停止由
> `min(queue_max × max_message_size, 64 MiB)` 推导，改为上面两个独立字段。理由与 2026-10-21 / 11-04 同批相同：
> 尚无兼容宿主。**首次发布后**，本批中三处**输入**结构体尾部追加（`runtime_config` / `tune_config` / `endpoint_config`）一律按上表升 `minor`；
> 而 `iocomm_stats` 是**输出**结构体，按 §2 末注**冻结**——本次追加的 `send_queue_bytes` / `recv_queue_bytes` 已进入 v1 冻结布局，
> 发布后若要再加指标须新增 `iocomm_stats_v2` + `iocomm_stats_snapshot_v2`（2026-11-20，N-66）；而两个上限常数
> （1 GiB / 64 MiB 默认值）属**取值变更**，不构成 ABI 破坏，但会改变既有部署的行为——故与端口迁移（D-4）同口径，
> 在发布后需写入变更说明。

> **发布前的宏删除（2026-11-04，同样不升 `abi_minor`）**：删除 `ICOMM_ENDPOINT_UNIQUE`——它是**宏**，
> 不进入任何结构体布局；`endpoint_config.flags` 改为 v1 保留字段（无已定义位，非 0 → `INVALID_ARGUMENT`）。
> 与上面的理由相同：尚无兼容宿主，发布前删除宏不是对外 ABI 变更；且该标志对应的「可多实例 + 自动改名」
> 语义已被 [架构 §6.4](../architecture.md) 与 FR-1.4 废止（跨进程同名一律 `CONFLICT`）。
> 同批的端点名格式/长度约束（N-17，§5.1a）属**输入校验口径**，不改结构体布局，也不升 minor。

> **发布前的枚举值调整**：同理，**首次发布前**枚举成员可整体重编号（2026-10-21：撤销 `ICOMM_DROP_FILTERED`
> 后 `iocomm_drop_reason` 由 1–7 紧凑为 1–6，并补哨兵 `ICOMM_DROP_NONE = 0`）。
> Protobuf 的「不重用编号」规则其限定词是 *in use*——「从未发布」不在其保护范围内；
> 空洞在 C 里也没有强制力（C99 §6.7.2.2 允许重复值，误填编译器不报错）。
> **首次发布后**，所有 ABI 可见枚举一律「只追加、不复用、不重排」，且 0 始终保留为哨兵。
> 一旦满足下列任一条件即视为「已发布」：打过 tag / 有 release 产物 / 外部方拿到过头文件 /
> dump 或日志在外部留存 / 下游有 fork 或生成的绑定 / 枚举值进入网络线格式 /
> 正式承诺 ABI 稳定（**与版本号是否 1.0 无关**）。

> **第 4 步的关键修正**：只有当**老宿主读到的新对端结构体**在 `hdr->size` 范围内时才是安全的——由第 6 步统一保证。因此 `minor` 只用于**诊断与能力位**，不用于拒绝。旧版此处的「`abi_minor >` 即拒绝」与「输入结构体尾部追加只升 minor」直接矛盾，已修正。
>
> **输出结构体不走第 6 步**（2026-11-20，N-66）：上文的命题只覆盖**输入**结构体。输出结构体的 `size` 是库事后写的，宿主分配缓冲区时无从校验，故按 §2 末注**冻结布局**、靠新入口演进——不存在「minor 追加输出字段」这条路。

---

## 11. 反例清单（明确不要做）

| # | 反例 | 后果 |
|---|---|---|
| 1 | 跨边界传 `std::string` / `rust::String` | 分配器/析构归属不明 |
| 2 | 跨边界传异常 | UB |
| 3 | 用 `long` / `size_t` 上 ABI | LLP64/LP64 差异 |
| 4 | 用裸指针作句柄 | 无法检测悬垂 |
| 5 | 结构体不加 `size` 字段（**输入**结构体）；或给**输出**结构体加字段却依赖运行期 `size` 协商 | 前者无法校验旧宿主；后者库在宿主分配好缓冲区之后才写 `size`，越界已发生（输出结构体须冻结，§2 末注） |
| 6 | 跨模块 thread-local 存错误 | 每个模块一份 TLS |
| 7 | 回调抛异常 | 杀掉宿主 |
| 8 | 回调内同步调库 API | 死锁 |
| 9 | 返回内部指针但不说明生命周期 | UAF |
| 10 | 用 `#pragma pack` 改线格式 | 跨架构布局不一致 |
| 11 | 结构体尾部放变长数据 | 破坏 `size` 协商 |
| 12 | 句柄 0 作为合法值 | 无法区分「未初始化」 |
| 13 | 监控环满时递归写 `LOST` 记录 | 无限递归 / 栈溢出 |
| 14 | 用 `seq` 定位载荷 | 扇出产生同 seq 多条、环回绕后复用 |
| 15 | 在收发线程格式化/写文件 | 直接抬高抖动与尾延迟 |
| 16 | 监控者满时反压生产者 | 违反 M1；监控故障拖垮业务 |
| 17 | 用枚举类型声明 ABI 结构体字段 / 函数出参 | 枚举宽度实现定义（`-fshort-enums` 下变窄），`hdr.size` 校验仍通过但字段错位；改用 `uint8_t` / `uint32_t` / `int32_t` 承载 |
| 18 | 把「入队成功」当作 `on_done(OK)` 的完成点 | 排队超时（`DROPPED(TIMEOUT)`）将永远不可达；同步与异步对「成功」的含义也会分叉（见 §6.2） |
| 19 | 给**输出**结构体尾部追加字段并只升 `minor` | 新库写越按旧头文件编译的宿主缓冲区；数组出参还会逐条错位且不崩溃（§2 末注、§10 N-66） |

```c
#ifdef __cplusplus
}
#endif
```
