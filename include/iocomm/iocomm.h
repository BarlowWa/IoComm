/* =============================================================================
 * IoComm — 工业局域网 IO 通信库 · 稳定 C ABI 头文件
 *
 * 契约来源：docs/api/c-abi.md（唯一权威）。本头文件与该文档逐项对齐；
 *           两者冲突时以 c-abi.md 为准（实现后以本头文件为准，二者应始终一致）。
 *
 * 规则（摘自 c-abi.md §1，改前必读）：
 *   - 只用 C 类型；C99 可编译（AC-P5：gcc -std=c99 / g++ -std=c++17 各编译一次）。
 *   - 句柄一律不透明 uint64_t；C ABI 中不出现任何 void* 型对象。
 *   - 定宽整数上 ABI；禁止 long / size_t / bool。
 *   - 枚举只提供符号名，公开结构体字段与函数出参/入参一律用定宽整数承载枚举值。
 *   - 输入结构体首字段为 iocomm_abi_header，只允许尾部追加；
 *     输出结构体（库写、调用方读）布局冻结，新增字段走 *_v2（见 §2 末注、§10）。
 *   - 无 panic 穿越；谁分配谁释放；字符串与二进制都是 (ptr, len)，不依赖 NUL。
 *
 * 版本：ICOMM_ABI_MAJOR 1 / ICOMM_ABI_MINOR 0（首次发布前布局仍在定型）。
 * ========================================================================== */

#ifndef IOCOMM_IOCOMM_H
#define IOCOMM_IOCOMM_H

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ICOMM_ABI_MAJOR 1
#define ICOMM_ABI_MINOR 0

/* =============================================================================
 * §2 基础类型
 * ========================================================================== */

/* 所有句柄的统一编码（2026-11-24 裁决，N-68）：
 *   高 32 位：代际（从 1 起）
 *   中  8 位：Runtime 标签（由进程级计数器分配，从 1 起；每进程至多 255 个 Runtime）
 *   低 24 位：索引（从 1 起，0 保留为无效句柄）
 * 三段的 0 都是保留值，故任何合法句柄都非 0。
 * 标签的作用：把 A 的句柄传给 B 时必然返回 STALE_HANDLE，而不是命中 B 同号对象。
 * 库在每次查找时校验 种类 → Runtime 标签 → 代际，任一不符即 STALE_HANDLE（架构 §5.1）。 */
typedef uint64_t iocomm_handle_t;

typedef iocomm_handle_t iocomm_runtime_t;      /* Runtime */
typedef iocomm_handle_t iocomm_endpoint_t;     /* 本地端点（监听 / 具名） */
typedef iocomm_handle_t iocomm_conn_t;         /* 连接（入站或出站，双向） */
typedef iocomm_handle_t iocomm_subscription_t; /* 订阅 */
typedef iocomm_handle_t iocomm_snapshot_t;     /* 发现快照 */
typedef iocomm_handle_t iocomm_monitor_t;      /* 消息监控者 */
/* 审计没有句柄：v1.1 用创建期固定的 audit_fn 回调（见 §9.5，ADR-002）。 */

/* 前向声明（§5.2 / §9 的签名先用到 §8 的类型）。
 * 正确写法：此处 `typedef struct X X;`，后面的定义处只写 `struct X { ... };`
 * （不再带尾部 typedef）——否则 C99 -pedantic-errors 报 redefinition of typedef。 */
typedef struct iocomm_peer_status  iocomm_peer_status;
typedef struct iocomm_stats        iocomm_stats;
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

/* 首字段规则例外：库写、调用方读的输出结构体用裸 uint32_t size 开头即可。
 * 3 个不带 size：iocomm_node_info（首字段 node_id）/ iocomm_endpoint_info（首字段 name）
 * / iocomm_discovery_event（首字段 kind）。它们不单独做版本协商，只靠「布局冻结」保证安全。 */

/* =============================================================================
 * §3 错误
 * ========================================================================== */

typedef enum iocomm_error_code {
    ICOMM_OK = 0,

    /* 参数 / 状态 */
    ICOMM_ERR_INVALID_ARGUMENT  = 1,
    ICOMM_ERR_NOT_FOUND         = 2,
    ICOMM_ERR_ALREADY_EXISTS    = 3,
    ICOMM_ERR_CONFLICT          = 4,   /* 名字被其他进程占用 / 同进程重复 node_id */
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
    ICOMM_ERR_NO_RECEIVER       = 15,  /* 扇出时没有任何连接 */

    /* 资源 */
    ICOMM_ERR_RESOURCE_EXHAUSTED = 20,
    ICOMM_ERR_TOO_LARGE          = 21,

    /* 内部 */
    ICOMM_ERR_INTERNAL          = 100
} iocomm_error_code;

/* 错误详情：固定缓冲，调用方无需释放。 */
typedef struct iocomm_error {
    uint32_t size;               /* 库写入 sizeof(iocomm_error)；调用方无需预置（§3.1） */
    int32_t  code;               /* iocomm_error_code */
    char     message[256];       /* UTF-8，NUL 结尾 */
} iocomm_error;

#define ICOMM_ERROR_INIT { 0, 0, {0} }   /* 全部置零即可；size 由库写 */

/* §3.1 错误出参的通用契约（对全部 iocomm_error* err 参数生效）：
 *   - 返回 ICOMM_OK：对「以返回码判成败」的入口，err 不被写入（调用方不应读取 code/message）。
 *   - 返回非 OK：err 必然被完整填充（code = 返回值、message 非空 NUL 结尾 UTF-8、size 由库写）。
 *   - err == NULL：允许；库不写，只返回错误码。
 *   - 库捕获 panic：返回 ICOMM_ERR_INTERNAL，message 含 "panic" 前缀。
 * 值可判别性专条（N-89）：conn_count / discovery_snapshot_count / endpoint_name_state 这类
 *   返回值本身可能是合法值、且与失败值同形的入口，成功路径也使 err.code = ICOMM_OK，
 *   调用方无需预置 err 即可据 err.code 区分「合法值（含空）」与「出错」。
 *   承载它们的函数原型见 §3.2.1 矩阵与各函数注释。 */

/* 错误码 → 静态串（静态存储期，不要 free；未知 code 返回非 NULL 静态串，绝不返回 NULL）。 */
const char* iocomm_strerror(int32_t code);

/* =============================================================================
 * §3.2.1 函数族 × 错误码矩阵（权威，优先于逐函数注释）
 *
 * 本表取代「每个函数逐条 @errors」——头文件中注明「@errors 见 c-abi.md §3.2.1」即可。
 * AC-95 检查：每个导出 iocomm_* 函数都能在本矩阵按函数族找到对应行，且表中列出的码
 *   都在 iocomm_error_code 内定义。9 个无错误通道函数（签名无 iocomm_error*）豁免：
 *   runtime_destroy / message_release / free_text / strerror / version_string /
 *   abi_version / runtime_wakeup / endpoint_count / discovery_snapshot_release。
 * 矩阵逐行原文见 docs/api/c-abi.md §3.2.1（含各码的精确触发条件与 N-xxx 裁决）。
 * ========================================================================== */

/* =============================================================================
 * §4 运行时
 * ========================================================================== */

typedef enum iocomm_driver_mode {
    ICOMM_DRIVER_OWNED  = 0,   /* 库自带 1 个 IO 线程 */
    ICOMM_DRIVER_MANUAL = 1    /* 调用方驱动 */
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

    /* 节点身份（N-04，架构 §5.1b）：
     *   node_id != 0 → 显式配置，原样使用（稳定性由调用方保证）；
     *   node_id == 0 → 自动：在 state_dir 下原子创建/读取 <state_dir>/iocomm.nodeid
     *     （16 位小写十六进制）；要求 state_dir 非空且可写；否则 runtime_create → INVALID_ARGUMENT。
     *     另以独占创建占住 <state_dir>/iocomm.owner：若被另一存活进程占用 → CONFLICT。
     *   同进程查重（N-116 / N-100）：不论 node_id 是否显式，runtime_create 都查本进程已存活
     *     Runtime 的 node_id，重复 → CONFLICT（含两个 node_id==0 共用同一 state_dir 派生撞车）。
     *   v1 不做任何主机级派生（machine-id / 主机名 / MAC 均不参与）。
     *   M1 实现状态（2026-12-08）：自动派生尚未落地——node_id == 0 当前一律 runtime_create → INVALID_ARGUMENT
     *     （显式配置是唯一可用入口）；派生落地后上述自动模式方生效。 */
    uint64_t node_id;
    const char* state_dir;         /* 自动 node_id 的落盘目录；node_id == 0 时不可为 NULL */
    uint64_t    state_dir_len;

    /* 节点名：展示用，随发现上报（FR-9.4）。NULL 或 len=0 = 不设名。创建期不可变。 */
    const char* node_name;
    uint64_t    node_name_len;

    /* 默认队列与溢出策略；端点级覆盖见 endpoint_config */
    uint32_t send_queue_max;       /* 0 = 默认（1024 条） */
    uint32_t recv_queue_max;       /* 0 = 默认（1024 条） */
    uint32_t max_message_size;     /* 0 = 默认（1 MiB）；上限 1 GiB、下限 56 B（见 §6.0） */
    uint32_t max_handles;          /* 0 = 默认（4096）；五类对象句柄合计上限（不含 Runtime）；上限 16777215 */

    /* ICOMM_OVERFLOW_*；0 = DROP_OLDEST（见 §6.1） */
    uint8_t  default_overflow_policy;
    uint8_t  reserved1[7];

    /* 监控的全局已提交配额上限（字节），0 = 默认 64 MiB；不是预分配量，见 §9.3 */
    uint64_t monitor_budget_bytes;

    /* level 取值见 ICOMM_LOG_* 常量 */
    void (*log_fn)(void* user, int32_t level, const char* msg, uint64_t len);
    void* log_user;

    /* 审计 sink（可选；v1.1）。见 §9.5 */
    iocomm_audit_fn audit_fn;
    void* audit_user;

    /* 队列字节预算（N-62；0 = 默认）：
     *   queue_budget_bytes：每条收发队列的字节上限，默认 64 MiB（端点级可覆盖，N-63）；
     *   queue_total_bytes ：本 Runtime 全部收发队列的总预算，默认 256 MiB（无端点级覆盖）。
     *   非 0 且 < 1 KiB → INVALID_ARGUMENT。按需分配，是记账上限不是预留量。 */
    uint64_t queue_budget_bytes;
    uint64_t queue_total_bytes;
} iocomm_runtime_config;

/* C99 分部初始化：未列出的成员自动置零。 */
#define ICOMM_RUNTIME_CONFIG_INIT \
  { { sizeof(iocomm_runtime_config), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 } }

int32_t iocomm_runtime_create(const iocomm_runtime_config* cfg,
                              iocomm_runtime_t* out_rt,
                              iocomm_error* err);

/* Runtime 状态机（唯一权威）：
 *   Created ──start()──► Running ──stop()──► Stopped ──destroy()──► (无效)
 *   Created    : 创建端点 / 连接 / 订阅 / 监控者 / 启动发现；消息可入队但不发出；run_once/run_for 亦可用。
 *   Running    : 全部操作。
 *   Stopped    : 只能 stop(幂等) / drain / destroy / run_once / run_for / 对象释放类 / 只读查询；
 *                其余写操作 → CLOSED；句柄仍有效。
 *   已销毁     : 任意入口返回 STALE_HANDLE。
 * start 在 Running 上幂等 OK；在 Stopped 上 → CLOSED（不可重启）。stop 幂等。
 * manual 下 start 只做状态迁移、不启动线程；loop 由 run_once 驱动。
 * destroy 在任意状态可用；销毁后所有句柄失效。 */

/* 控制面 */

int32_t iocomm_runtime_start(iocomm_runtime_t rt, iocomm_error* err);

/* runtime_stop(timeout_ms)：等待在途操作完成至多 timeout_ms；超时 → TIMEOUT 且已进入 Stopped。
 * 在途操作不被取消（与 destroy 不同）。timeout_ms == 0 = 不等待、立即 Stopped。
 * loop 线程上 timeout_ms > 0 自锁 → WOULD_DEADLOCK（矩阵 §3.2.1）。 */
int32_t iocomm_runtime_stop(iocomm_runtime_t rt, uint64_t timeout_ms, iocomm_error* err);

/* 优雅关闭：owned 返回时保证已排空；manual 返回 WOULD_BLOCK 表示仍有在途操作，
 * 由调用方在外部循环里交替 run_once + drain，直到 drain 返回 OK。
 * manual 模式传 0；loop 线程上 timeout_ms > 0 → WOULD_DEADLOCK。 */
int32_t iocomm_runtime_drain(iocomm_runtime_t rt, uint64_t timeout_ms, iocomm_error* err);

/* 热重配置：只接受通信参数（iocomm_tune_config），不接受创建期参数。
 * max_message_size 非 0 时须落在 56 B – 1 GiB。字段优先级与作用域见 §5.0。
 * M1 实现状态（2026-12-09）：仅接线 send/recv_queue_max、max_message_size、queue_budget_bytes、queue_total_bytes；
 * 心跳 / iface_index / overflow_policy / discovery_* / tcp_nodelay / listen_backlog 接受并忽略（未接线）；
 * 经 loop-plane 同步执行。详见 docs/api/c-abi.md §3.2.1。 */
typedef struct iocomm_tune_config {
    iocomm_abi_header hdr;

    /* 0 = 保持当前值；非 0 才生效 */
    uint32_t send_queue_max;
    uint32_t recv_queue_max;
    uint32_t max_message_size;

    uint64_t heartbeat_ms;         /* 0 = 保持当前；默认 2000 ms */
    uint64_t heartbeat_miss_limit; /* 0 = 保持当前；默认 3 */

    uint32_t iface_index;          /* 0 = 保持；否则改为指定网卡 */
    uint8_t  overflow_policy;      /* ICOMM_OVERFLOW_*；0 = 保持；作用于全部端点 */
    uint8_t  reserved8[3];

    /* 发现侧参数（0 = 保持） */
    uint64_t discovery_heartbeat_ms;
    uint64_t discovery_lease_ms;

    /* 套接字参数（N-12 / FR-4.8；0 = 保持当前）。tcp_nodelay 热更新当场生效；
     * listen_backlog 只对新建监听 socket 生效（listen() 之后不可改）。 */
    uint8_t  tcp_nodelay;        /* 0 = 保持；1 = 开；2 = 关；非 0/1/2 → INVALID_ARGUMENT */
    uint8_t  reserved9[5];       /* 补齐 8 B 尾块（1 + 5 + 2），避免隐式尾填充 */
    uint16_t listen_backlog;     /* 0 = 保持；否则 ≥ 1 的 backlog（仅新建监听 socket） */

    /* 队列字节预算（N-62；0 = 保持当前）。端点级 queue_budget_bytes 非 0 时压过本字段。 */
    uint64_t queue_budget_bytes;
    uint64_t queue_total_bytes;
} iocomm_tune_config;

#define ICOMM_TUNE_CONFIG_INIT \
  { { sizeof(iocomm_tune_config), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 } }

int32_t iocomm_runtime_reconfigure(iocomm_runtime_t rt,
                                   const iocomm_tune_config* cfg,
                                   iocomm_error* err);

/* 强制关闭，取消在途。返回前所有尚未触发的 on_done / 回调已在 loop 线程上以 CANCELLED
 * 跑完一次，且所有句柄失效。不得在 run_once 体内 / 回调体内调用（未定义行为）。 */
void iocomm_runtime_destroy(iocomm_runtime_t rt);

/* 事件循环（manual 模式）：只能在 manual 下调用（owned → INVALID_STATE），且须在 loop 线程上。
 * run_once(timeout_ms)：驱动一轮 loop，等待至多 timeout_ms。
 *   处理了至少一件事 → OK；timeout_ms 内无事 → TIMEOUT（正常空闲，置 err）；timeout_ms == 0 = 只轮询一次。
 * run_for(duration_ms)：循环 run_once 至累计时长达标；duration_ms == 0 = 空操作 OK；从不返回 TIMEOUT。 */
int32_t iocomm_runtime_run_once(iocomm_runtime_t rt, uint64_t timeout_ms, iocomm_error* err);
int32_t iocomm_runtime_run_for (iocomm_runtime_t rt, uint64_t duration_ms, iocomm_error* err);

/* 唤醒 loop 使其从等待中返回（跨线程投递后促成立即处理）。
 * 无错误通道：返回 0 = 成功，非 0 即错误码（STALE_HANDLE / INTERNAL）。任意线程可调用。 */
int32_t iocomm_runtime_wakeup(iocomm_runtime_t rt);

/* 本机身份（FR-9.4） */

/* 返回本机实际使用的 node_id（自动模式下在 create/start 后才有值）。任意线程可调用，返回拷贝。 */
int32_t iocomm_runtime_node_id(iocomm_runtime_t rt, uint64_t* out_node_id,
                               iocomm_error* err);

/* 取回本机节点名（来自 runtime_config.node_name）。buf 不足 → RESOURCE_EXHAUSTED，
 * 由 out_len 给出所需长度（不含 NUL）；未配置名字时 out_len = 0。任意线程可调用，返回拷贝。 */
int32_t iocomm_runtime_node_name(iocomm_runtime_t rt, char* buf, uint64_t buf_len,
                                 uint64_t* out_len, iocomm_error* err);

/* 版本（静态存储期、任意线程可调、不依赖 Runtime 句柄；无错误通道）。
 *   version_string: 纯文本版本串，格式不作契约。
 *   abi_version:    返回库自身 ABI 头（size = sizeof(iocomm_abi_header)；
 *                   abi_major/minor = 库实现版本；features = 库侧支持的能力位）。
 * 返回值恒非 NULL。 */
const char* iocomm_version_string(void);
const iocomm_abi_header* iocomm_abi_version(void);

/* =============================================================================
 * §5 端点与句柄
 * ========================================================================== */

/* §5.0 配置优先级（唯一权威）：越具体的作用域优先（端点级 > runtime 默认），
 * tune_config 是作用域最宽的运行期覆盖。tune_config 中 0 = 保持当前（无「恢复默认」）。
 * endpoint_set_overflow(…, 0) 的 0 是「撤销端点级覆盖」，与 tune 的 0 不冲突。 */

typedef struct iocomm_endpoint_config {
    iocomm_abi_header hdr;

    const char* name;            /* 端点名（§5.1a）：UTF-8 1–255 B、无 NUL、/ 分层无空段；否则 INVALID_ARGUMENT */
    uint64_t    name_len;

    /* 监听地址。listen_transport 与 listen_addr 的四格组合见 §5.1c：
     * 只填 addr 不填 transport → INVALID_ARGUMENT；两者都不填 = 纯出站端点（不监听）。 */
    const char* listen_transport;  /* "tcp" / "unix" / "pipe" / "inproc"（v1）；"udp" 为 v1.1 */
    uint64_t    listen_transport_len;
    const char* listen_addr;       /* "0.0.0.0:0" / "$XDG_RUNTIME_DIR/iocomm/x.sock" / "\\\\.\\pipe\\x" / inproc 名 */
    uint64_t    listen_addr_len;

    uint32_t flags;              /* v1 保留字段，无已定义位；任何非 0 位 → INVALID_ARGUMENT */
    uint32_t queue_limit;        /* 0 = 用 runtime 默认；同时作用于该端点的发送与接收队列 */

    uint32_t iface_index;        /* 0 = 自动；否则只在该网卡监听/发送 */
    uint8_t  overflow_policy;    /* ICOMM_OVERFLOW_*；0 = 用 runtime 默认 */
    uint8_t  publish_local;      /* 1 = 同时发布到本机注册表（FR-2.6） */
    uint8_t  reserved8[2];

    /* 套接字参数（N-12 / FR-4.8）。tcp 上两者均生效；unix 上仅 listen_backlog 有意义；
     * pipe / inproc 上两者均忽略、不报错。 */
    uint8_t  tcp_nodelay;        /* 0 = 用默认（开，不是关）；1 = 明确开；2 = 明确关；非 0/1/2 → INVALID_ARGUMENT */
    uint8_t  reserved9[5];       /* 补齐 8 B 尾块（1 + 5 + 2），避免隐式尾填充 */
    uint16_t listen_backlog;     /* 0 = 默认 128；否则为该监听 socket 的 backlog */

    /* 队列字节预算（N-63；0 = 用 runtime 值；非 0 且 < 1 KiB → INVALID_ARGUMENT）。
     * 覆盖 runtime_config.queue_budget_bytes，作用于该端点的全部队列（发送与接收各算各的）。 */
    uint64_t queue_budget_bytes;
} iocomm_endpoint_config;

#define ICOMM_ENDPOINT_CONFIG_INIT \
  { { sizeof(iocomm_endpoint_config), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 } }

int32_t iocomm_endpoint_create(iocomm_runtime_t rt,
                               const iocomm_endpoint_config* cfg,
                               iocomm_endpoint_t* out_ep,
                               iocomm_error* err);
/* M1 实现状态（2026-12-09）：端点名跨进程唯一性锁已接线（架构 §6.4：Linux 抽象 socket / Windows 命名 mutex，
 * macOS 退化为进程内）——本进程已持同名 → ALREADY_EXISTS、他进程持有 → CONFLICT，均不注册。
 * tcp_nodelay / overflow_policy 经枚举校验后接受忽略；iface_index / listen_backlog 原样接受并直接丢弃、不校验；
 * queue_limit 门面有字段但骨架期不校验、不保存。套接字 / 队列参数均未接线。详见 c-abi.md §3.2.1。 */

/* 销毁本地端点：释放名字锁；入站成员连接优雅关闭；ep_owner==ep 的出站连接转为独立队列继续存活
 * （迁移后 ep_owner 归 0，N-97）；在途异步发送整组取消；订阅/监控者回收；其余消息丢弃。
 * 返回后句柄失效；重复调用 → STALE_HANDLE。任意线程可调用，但不含回调内（回调内 → WOULD_DEADLOCK）。
 * M1 实现状态（2026-12-09）：WOULD_DEADLOCK（回调内）当前不产生（无回调通路）；跨进程名字锁随端点析构释放
 * （其他进程 / 本 Runtime 可随即注册同名）；但不级联关闭入站 / 出站连接，出站连接迁移、在途异步取消、
 * DROPPED 记录等契约第 2–7 条均未落地。详见 c-abi.md §3.2.1。 */
int32_t iocomm_endpoint_destroy(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                                iocomm_error* err);

/* 按名字查询本地端点。M1 实现状态（2026-12-10）：已接线；未找到 → NOT_FOUND，名字格式非法 → INVALID_ARGUMENT。 */
int32_t iocomm_endpoint_lookup(iocomm_runtime_t rt,
                               const char* name, uint64_t name_len,
                               iocomm_endpoint_t* out_ep, iocomm_error* err);

/* 枚举本地端点。
 * endpoint_count 无错误通道（AC-95 豁免）：rt 无效时返回 0，与「没有端点」不可区分——
 * 需要区分时改用带 err 的 endpoint_get 探测。
 * endpoint_get 的 index 0 基，按句柄表槽位下标升序取第 index 个存活端点；越界 → NOT_FOUND。
 * M1 实现状态（2026-12-10）：lookup / get 已接线。 */
uint32_t iocomm_endpoint_count(iocomm_runtime_t rt);
int32_t  iocomm_endpoint_get(iocomm_runtime_t rt, uint32_t index,
                             iocomm_endpoint_t* out_ep, iocomm_error* err);

/* 唯一性三态（FR-1.5）：仅用于注册前探测与诊断——create() 的返回值才是权威。
 * 返回值为 iocomm_name_state（0/1/2）；错误时返回 0 并经 err 报告，调用方必须先检查 err。
 * 成功路径也写 err.code = ICOMM_OK（N-89：0=FREE 与错误同形，须查 err 区分）。
 * err 传 NULL 时无法区分错误与 NAME_FREE。M1 实现状态（2026-12-10）：已接线；Stopped 下可用。 */
typedef enum iocomm_name_state {
    ICOMM_NAME_FREE           = 0,
    ICOMM_NAME_HELD_BY_SELF   = 1,
    ICOMM_NAME_HELD_BY_OTHER  = 2
} iocomm_name_state;

int32_t iocomm_endpoint_name_state(iocomm_runtime_t rt,
                                   const char* name, uint64_t name_len,
                                   iocomm_error* err);

/* 查询本端点实际监听的地址（原始监听值，不是发现表里的通告值；端口 0 → 实际端口）。
 * 纯出站端点没有监听地址 → INVALID_STATE。
 * 缓冲契约（与 runtime_node_name 不同，下列都是合法入参）：
 *   buf==NULL 且 buf_len==0 → 仅查询所需长度（*out_len = 所需字节数，不含 NUL），OK；
 *   buf 非 NULL 但 buf_len < 所需+1 → RESOURCE_EXHAUSTED，*out_len 仍写所需长度；
 *   成功写入 NUL 结尾串，*out_len = 不含 NUL 的长度；out_len == NULL → INVALID_ARGUMENT。
 * M1 实现状态（2026-12-14）：已接线；inproc 返回进程内名字。tcp/unix/pipe 的 bind 尚未落地，
 *   这三类监听端点返回**配置的原始 listen_addr**（如 "0.0.0.0:0"，端口 0 暂不替换为实际端口）——
 *   PARTIAL，随 bind 落地补全「端口 0 → 实际端口」。Stopped 下可用（只读）。 */
int32_t iocomm_endpoint_local_addr(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                                   char* buf, uint64_t buf_len,
                                   uint64_t* out_len, iocomm_error* err);

/* =============================================================================
 * §5.2 连接（入站与出站）
 * ========================================================================== */

/* 入站连接回调（loop 线程）。inbound 是借用句柄，只在本次回调期间有效：
 *   双向 HELLO 完成后才触发（tcp/unix/pipe）；inproc 为连接建立即交付。
 *   peer->peer_node_id 必有真实值（仅竞态下 inproc 为 0）。
 *   什么都不做 / 只保存句柄 → 回调返回后连接被优雅关闭（视为拒绝）。
 *   持有动作三选一：conn_retain（显式）/ conn_subscribe（隐式）/ 端点级订阅（交付时接管）。
 *   conn_send_async 仅在 flags 含 ICOMM_SEND_CLOSE_AFTER 时合法（否则 INVALID_STATE）。 */
typedef struct iocomm_peer_info {
    uint32_t size;                 /* 库填写实际 sizeof；调用方读取。结构体冻结 */
    uint32_t reserved0;
    uint64_t peer_node_id;         /* tcp/unix/pipe 必有真实值；inproc 见 §5.2；仅竞态下为 0 */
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
 * 成功返回时双向 HELLO 已完成，out_conn 立即可收可发。总等待上限 = connect_timeout_ms + 5000。
 * connect_timeout_ms == 0 = 不设额外 TCP 建立截止（只受 OS TCP 超时约束，N-98）。
 * ep_owner 指定归属端点（用于扇出与 conn_count 过滤）；0 = 不属于任何端点。
 * M1 实现状态（2026-12-15）：仅 inproc 已接线（非 inproc → NOT_SUPPORTED，未知传输名优先于 addr 空校验）；
 *   ep_owner=0 已支持（无主连接不进入任何端点扇出）；connect_timeout_ms 在 inproc 无握手段、忽略（PARTIAL）；
 *   Stopped → CLOSED 为门面第一检查（先于 STALE_HANDLE/WOULD_DEADLOCK）；capi 外层参数校验
 *   （out_conn/transport/addr 空）与 transport != "inproc" 的 NOT_SUPPORTED 先于 Stopped，
 *   故「Stopped + 非 inproc」组合返回 NOT_SUPPORTED；TIMEOUT 本切片不可触发。 */
int32_t iocomm_connect(iocomm_runtime_t rt, iocomm_endpoint_t ep_owner,
                       const char* transport, uint64_t transport_len,
                       const char* addr, uint64_t addr_len,
                       uint64_t connect_timeout_ms,
                       iocomm_conn_t* out_conn, iocomm_error* err);

/* 出站连接（异步）：manual 模式的唯一建连路径。立即返回；结果走 on_done（恰好一次）。
 * 成功时 on_done(OK) 交付 conn；失败/超时/销毁时 conn 为 0。异步入口不返回 WOULD_DEADLOCK（N-102）。 */
int32_t iocomm_connect_async(iocomm_runtime_t rt, iocomm_endpoint_t ep_owner,
                             const char* transport, uint64_t transport_len,
                             const char* addr, uint64_t addr_len,
                             uint64_t connect_timeout_ms,
                             void (*on_done)(void* user, int32_t code,
                                             iocomm_conn_t conn),
                             void* user,
                             iocomm_error* err);

/* 通过发现信息连接（同步 / 异步），语义同上；地址由库从发现表解析（§5.2a）。
 * 节点/成员不存在 → NOT_FOUND；transport 不支持 → NOT_SUPPORTED。 */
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

/* 接管一条连接但不安排任何收发（拉取模式）。幂等。任意线程可调用，含 accept 回调内
 * （只改所有权表，不等待、不投递、不阻塞 → 无 WOULD_DEADLOCK / TIMEOUT）。 */
int32_t iocomm_conn_retain(iocomm_runtime_t rt, iocomm_conn_t conn,
                           iocomm_error* err);

/* 立即关闭一条连接（入站或出站均可）。在途异步发送 → CANCELLED；之后以优雅关闭终止（FIN/断开通知）。
 * 不阻塞；任意线程可调用（同一连接创建/销毁由调用方串行化）。重复调用 → STALE_HANDLE。
 * 「先 flush 再关」用 conn_close_graceful；「发完这条就关」用 ICOMM_SEND_CLOSE_AFTER；「异常中止」用 conn_abort。
 * M1 实现状态（2026-12-15）：已接线（摘对象 + 清接收槽）；经 loop-plane 互斥同步串行——另一线程正处
 *   run_once(T) 时本调用可能等待该轮结束（≤T），与「不阻塞」的偏差为 PARTIAL（同 endpoint_destroy 先例）；
 *   WOULD_DEADLOCK 本切片不可触发（无回调通路）。 */
int32_t iocomm_conn_destroy(iocomm_runtime_t rt, iocomm_conn_t conn,
                            iocomm_error* err);

/* 优雅关闭：先 flush 发送队列再以 FIN 关闭，最多等 linger_ms。loop 线程/回调内 → WOULD_DEADLOCK。
 * linger_ms == 0 = 不等待 flush（立即 shutdown+close），未交给传输层的项按取消表报 CANCELLED（N-98）。 */
int32_t iocomm_conn_close_graceful(iocomm_runtime_t rt, iocomm_conn_t conn,
                                   uint64_t linger_ms, iocomm_error* err);

/* 立即断开（RST）：取消在途发送、丢弃全部缓冲、不等 FIN。异常中止专用；
 * 正常拒绝入站连接用 conn_destroy（FIN，避免对端把 RST 误判为网络故障）。 */
int32_t iocomm_conn_abort(iocomm_runtime_t rt, iocomm_conn_t conn,
                          iocomm_error* err);

/* 连接状态（条件集）。inproc 对端先断时窗口内仍返回 OK、句柄有效，接收队列取空后才终结。 */
int32_t iocomm_conn_status(iocomm_runtime_t rt, iocomm_conn_t conn,
                           iocomm_peer_status* out, iocomm_error* err);

/* 枚举当前存活连接（可选按端点过滤，ep=0 表示全部）。仅能由 loop 线程调用。
 * 任意线程要枚举连接请用 diagnostic_dump。count 族：成功与出错都写 err（N-89），无需预置 err。 */
uint32_t iocomm_conn_count(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                           iocomm_error* err);
int32_t  iocomm_conn_get(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                         uint32_t index, iocomm_conn_t* out_conn,
                         iocomm_error* err);

/* =============================================================================
 * §6 发送与接收
 * ========================================================================== */

/* §6.0 队列与句柄默认值（唯一权威）：
 *   send_queue_max / recv_queue_max = 1024 条；max_message_size = 1 MiB（上限 1 GiB、下限 56 B）；
 *   queue_budget_bytes = 64 MiB/队列（可端点级覆盖）；queue_total_bytes = 256 MiB（无端点级）；
 *   max_handles = 4096（五类对象合计，不含 Runtime；上限 16777215）。
 * 三层约束同时生效，任一不满足即按端点策略处理。 */

/* §6.1 溢出策略（每端点一个队列）。枚举从 1 开始；0 = 默认 / 保持当前值。ABI 上由 uint8_t 承载。 */
typedef enum iocomm_overflow_policy {
    ICOMM_OVERFLOW_BLOCK       = 1,  /* 同步真阻塞至 timeout_ms；异步/接收路径退化为 ERROR */
    ICOMM_OVERFLOW_DROP_OLDEST = 2,  /* 丢最旧（keep-latest） */
    ICOMM_OVERFLOW_DROP_NEWEST = 3,  /* 丢最新 */
    ICOMM_OVERFLOW_ERROR       = 4   /* 报错 / 丢弃并计数 */
} iocomm_overflow_policy;

/* 运行期设置某端点的策略。policy 1–4 → 端点级显式设置（屏蔽 tune 热更新）；
 * policy = 0 → 撤销端点级覆盖、回落到当前生效的 runtime 级值（N-71）；其余 → INVALID_ARGUMENT。
 * 只影响此后入队判定，已入队消息不追溯处理。验收 AC-130。 */
int32_t iocomm_endpoint_set_overflow(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                                     uint8_t policy, iocomm_error* err);

/* §6.2 发送 */
typedef struct iocomm_send_options {
    iocomm_abi_header hdr;
    uint8_t  flags;              /* ICOMM_SEND_* */
    uint8_t  reserved8[7];
    uint64_t correlation_id;     /* 可选，0 = 无 */
    /* 排队超时（仅异步发送）：从入队成功到开始写传输层的上限。0 = 无截止（默认）。
     * 同步发送的截止时间由函数参数 timeout_ms 给出，本字段被忽略。 */
    uint64_t queue_timeout_ms;
} iocomm_send_options;

#define ICOMM_SEND_OPTIONS_INIT \
    { { sizeof(iocomm_send_options), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 }, \
      0, {0}, 0, 0 }

/* 全部数据交给传输层后以 FIN 优雅关闭连接。只对 conn_send / conn_send_async 有效
 * （扇出 endpoint_send* → INVALID_ARGUMENT）。关闭发生在 on_done 之后。 */
#define ICOMM_SEND_CLOSE_AFTER 0x01u

/* 异步发送到一条连接（点对点）。payload 返回前立即拷贝入队。on_done(OK) = 已完整交给传输层
 * （不表示对端已收到）。on_done 恰好一次。异步入口不返回 WOULD_DEADLOCK（N-102）。 */
int32_t iocomm_conn_send_async(iocomm_runtime_t rt, iocomm_conn_t conn,
                               const iocomm_send_options* opt,
                               iocomm_slice payload,
                               void (*on_done)(void* user, int32_t code,
                                               uint64_t op_id),
                               void* user, uint64_t* out_op_id,
                               iocomm_error* err);

/* 异步扇出到本地端点当前所有连接。无连接 → on_done(NO_RECEIVER) + DROPPED(NO_SUBSCRIBER)。
 * 部分失败报 on_done(OK) + queue_dropped 反映丢失数；全部失败 → on_done(WOULD_BLOCK)。 */
int32_t iocomm_endpoint_send_async(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                                   const iocomm_send_options* opt,
                                   iocomm_slice payload,
                                   void (*on_done)(void* user, int32_t code,
                                                   uint64_t op_id),
                                   void* user, uint64_t* out_op_id,
                                   iocomm_error* err);

/* 取消一个未完成的异步发送。on_done 仍会以 CANCELLED 触发一次。
 * op_id 作用域 = 每个 Runtime；单调分配、永不回绕、耗尽 → RESOURCE_EXHAUSTED。
 * 已完成 / 已取消过 / 从未分配 → NOT_FOUND（不再触发 on_done）。 */
int32_t iocomm_send_cancel(iocomm_runtime_t rt, uint64_t op_id,
                           iocomm_error* err);

/* 同步发送（点对点）：阻塞调用者线程；loop 线程上 → WOULD_DEADLOCK。timeout_ms == 0 = 只尝试一次。
 * M1 实现状态（2026-12-15）：inproc 已接线（写入对端接收队列）；支持 correlation_id 透传与 CLOSE_AFTER；
 *   无发送队列/溢出策略——接收队列满直接 WOULD_BLOCK，timeout_ms 与 queue_timeout_ms 忽略（PARTIAL）；
 *   错误序（与门面同序）：外层参数校验 → Stopped(CLOSED) → 句柄(STALE_HANDLE) → WOULD_DEADLOCK → TOO_LARGE → 运行期；
 *   INVALID_STATE 本切片不可触发（无回调/借用通路）。 */
int32_t iocomm_conn_send(iocomm_runtime_t rt, iocomm_conn_t conn,
                         const iocomm_send_options* opt,
                         iocomm_slice payload,
                         uint64_t timeout_ms,
                         iocomm_error* err);

/* 同步扇出。out_delivered = 已完整交给传输层的连接数；N=0 时返回 NO_RECEIVER。
 * 部分失败返回 OK，由 out_delivered < N 表达。
 * M1 实现状态（2026-12-15）：inproc 已接线；支持 correlation_id 透传；CLOSE_AFTER → INVALID_ARGUMENT；
 *   无发送队列、timeout_ms 忽略（同 conn_send，PARTIAL）；错误序同 conn_send；INVALID_STATE 不可触发。 */
int32_t iocomm_endpoint_send(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                             const iocomm_send_options* opt,
                             iocomm_slice payload,
                             uint64_t timeout_ms,
                             uint32_t* out_delivered, iocomm_error* err);

/* §6.3 接收 */
typedef struct iocomm_message {
    uint32_t size;               /* 库填写实际 sizeof；调用方读取。结构体冻结 */
    uint32_t reserved0;

    iocomm_slice payload;        /* 仅在回调期间 / 下一次 recv 前有效 */

    iocomm_conn_t from;          /* 来源连接（可用来回复） */
    uint64_t source_node;        /* 来源 NodeId */
    uint64_t sequence;           /* 每来源连接的单调序号；重连后新连接从 1 重计 */
    uint64_t timestamp_ns;       /* 发送方事件时间 */
    uint64_t correlation_id;     /* 0 = 无 */

    uint8_t  clock_synced;       /* 时间戳所在时钟是否已同步。v1 恒为 0（本库不做时间同步） */
    uint8_t  reserved1[7];
} iocomm_message;

#define ICOMM_MESSAGE_INIT { sizeof(iocomm_message), 0, {NULL, 0}, \
                             0, 0, 0, 0, 0, 0, {0} }

typedef void (*iocomm_message_fn)(void* user, iocomm_endpoint_t ep,
                                  const iocomm_message* msg);

/* 端点级推送订阅：接收其全部入站成员连接的消息。
 * 启用后该端点接入的入站连接在交付时由端点接管（无需在 accept 回调内再 retain/subscribe）。
 * 与 recv 是同一接收对象上的二选一（§6.4）。 */
int32_t iocomm_subscribe(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                         iocomm_message_fn fn, void* user,
                         iocomm_subscription_t* out_sub, iocomm_error* err);

/* 连接级推送订阅（入站或出站均可；双向通信）。 */
int32_t iocomm_conn_subscribe(iocomm_runtime_t rt, iocomm_conn_t conn,
                              iocomm_message_fn fn, void* user,
                              iocomm_subscription_t* out_sub,
                              iocomm_error* err);

/* 取消订阅（FR-6.3）：返回时该订阅的回调不再执行（join 语义）。
 * loop 线程（含回调内）→ WOULD_DEADLOCK——唯一例外：本订阅自己的回调内取消本订阅 → OK。
 * timeout_ms == 0 = 不等待正在执行的回调（标记失效后立即返回，N-98）。 */
int32_t iocomm_unsubscribe(iocomm_runtime_t rt, iocomm_subscription_t sub,
                           uint64_t timeout_ms, iocomm_error* err);

/* 拉取式接收（与 subscribe 二选一）。端点级 recv 的隐式持有规则与 subscribe 相同。
 * 成员连接的 conn_recv 不可用（返回 INVALID_STATE，不等待；该检查先于 WOULD_DEADLOCK）。
 * M1 实现状态（2026-12-15）：inproc 已接线（首次调用启用该端点拉取模式；任何返回 TIMEOUT 的路径都
 *   已成功执行过门面 endpoint_recv，故首调必然启用拉取模式）；等待为轮询等待（SystemClock 判截止、
 *   1 ms 间隔），PARTIAL：timeout_ms==0 走阻塞单次——另一线程 run_once(T) 持锁时可等待 ≤T 才返回；
 *   timeout_ms>0 到期无条件做一次阻塞终读（锁空闲时立即取锁；有消息即返回，空才 TIMEOUT），同情形下
 *   终读可令总等待超 timeout_ms（≤ 当前轮次）；未取到消息返回 TIMEOUT 仅当终读时队列确为空。 */
int32_t iocomm_endpoint_recv(iocomm_runtime_t rt, iocomm_endpoint_t ep,
                             iocomm_message* out, uint64_t timeout_ms,
                             iocomm_error* err);

/* 连接级拉取接收。等待至多 timeout_ms，超时 → TIMEOUT；loop 线程 → WOULD_DEADLOCK。
 * inproc 排空窗口：先返回全部残留，取空后 → DISCONNECTED（粘滞，不变回 TIMEOUT）。
 * M1 实现状态（2026-12-15）：inproc 已接线；静态前置（STALE_HANDLE/INVALID_STATE）先于 WOULD_DEADLOCK；
 *   等待口径与锁竞争 PARTIAL 同 iocomm_endpoint_recv；INVALID_STATE（to_endpoint 连接）经 C ABI 本切片不可达。 */
int32_t iocomm_conn_recv(iocomm_runtime_t rt, iocomm_conn_t conn,
                         iocomm_message* out, uint64_t timeout_ms,
                         iocomm_error* err);

/* 释放 recv 返回的消息（幂等）。只作用于 endpoint_recv / conn_recv 写入 *out 的消息；
 * 对回调参数调用属未定义行为。不调用也安全（下一次 recv 或对象销毁时自动覆盖）。
 * M1 实现状态（2026-12-15）：已实现为幂等空操作（N-91：不是配对协议，不调用也安全）；接收槽由
 *   下一次同对象 recv / conn_destroy / endpoint_destroy / runtime_destroy 回收；对 NULL / 栈上自造 /
 *   已释放消息安全。 */
void iocomm_message_release(iocomm_message* msg);

/* §6.4 拉取与推送互斥：同一个接收对象上 subscribe 与 recv 二选一。
 * endpoint_accept 与「怎么收消息」是两条正交的轴，无互斥。
 * subscribe 与 recv 二者都未设置时，消息进入接收队列直到队列满后按溢出策略处理。
 * 订阅句柄生命周期（N-92）：五种产出的 subscription 都用同一个 unsubscribe 释放；
 * 父对象销毁时挂其上的订阅一并失效；重复 unsubscribe → STALE_HANDLE。 */

/* §6.4 回调规则（对所有回调类型通用）：
 * @thread   在 Runtime 事件循环线程上调用（不是调用方线程）。
 * @default  未显式点名的入口按性质判定：非阻塞所有权/注册/只读类 → 允许；
 *           阻塞型与销毁本回调父对象 → 禁止（WOULD_DEADLOCK）；拿不准 → 按禁止。
 * @lifetime 回调参数中的指针/切片只在本次回调期间有效。
 * @forbid   阻塞型调用；销毁非本回调交付的连接/订阅；销毁端点。违反 → WOULD_DEADLOCK。
 * @special  允许但语义特殊：unsubscribe(本订阅) / conn_destroy(本回调 conn) / send_cancel /
 *           monitor_close / discovery_stop(timeout_ms>0 时仍 WOULD_DEADLOCK) / runtime_wakeup /
 *           conn_retain / conn_subscribe / endpoint_accept / condition_subscribe / subscribe(ep) /
 *           discovery_start / conn_abort(本回调 conn) / 任何异步发送与连接。
 * @on_destroy Runtime 销毁时未触发的异步回调恰好以 CANCELLED 触发一次（在 loop 线程）。
 * 详细逐条说明见 docs/api/c-abi.md §6.4。 */

/* =============================================================================
 * §7 发现
 * ========================================================================== */

typedef struct iocomm_discovery_config {
    iocomm_abi_header hdr;

    uint8_t  enable_multicast;     /* 0 = 用默认（开）；1 = 明确开启；2 = 明确关闭；非 0/1/2 → INVALID_ARGUMENT。
                                    * 关闭组播后必须配置 seed 列表。 */
    uint8_t  reserved8[3];
    uint32_t iface_index;          /* 0 = 自动；否则只在该网卡上收发组播 */
    uint32_t reserved0;

    uint64_t heartbeat_ms;         /* 0 = 默认 2000 ms */
    uint64_t lease_ms;             /* 0 = 默认 6000 ms */

    /* 单播 seed 列表（组播不可用 / 跨网段兜底）。每项格式 "<host>:0"——port 必须为 0。
     * 非 0 port / 空 host / 解析失败 / 长度 > 255 B → discovery_start 返回 INVALID_ARGUMENT（且不启动）。 */
    const char* const* seeds;
    const uint64_t*    seed_lens;
    uint32_t           seed_count;
} iocomm_discovery_config;

#define ICOMM_DISCOVERY_CONFIG_INIT \
  { { sizeof(iocomm_discovery_config), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, 0, 0, 0 } }

/* 阶段二：节点上报的端点能力。布局冻结（§2 末注）。数组步长 = sizeof(iocomm_endpoint_info)。 */
typedef struct iocomm_endpoint_info {
    const char* name;          /* 端点名，静态存储期，可长期缓存 */
    uint64_t    name_len;
    const char* transport;     /* 静态存储期 */
    uint64_t    transport_len;
    const char* addr;          /* 静态存储期；通告值（可拨号），不是原始监听值 */
    uint64_t    addr_len;
} iocomm_endpoint_info;

typedef struct iocomm_node_info {
    uint64_t node_id;
    const char* name;              /* 对端的 runtime_config.node_name；未配置时为空串 */
    uint64_t    name_len;          /* 静态存储期 */
    uint32_t endpoint_count;
    const iocomm_endpoint_info* endpoints;  /* 数组：快照路径有效至 snapshot_release；
                                             * discovery_event 路径仅本次回调。步长 sizeof(iocomm_endpoint_info)。 */
} iocomm_node_info;
/* node_info 布局冻结（§2 末注）。discovery_event 回调中由库持有（仅本轮回调可见、无 size）；
 * snapshot_get 中由调用方分配、库按冻结布局写整个 sizeof。需要新字段时新增 node_info_v2 / snapshot_get_v2。 */

typedef enum iocomm_discovery_event_kind {
    ICOMM_DISCOVERY_JOINED  = 0,
    ICOMM_DISCOVERY_LEFT    = 1,
    ICOMM_DISCOVERY_UPDATED = 2
} iocomm_discovery_event_kind;

typedef struct iocomm_discovery_event {
    uint32_t kind;                 /* iocomm_discovery_event_kind */
    uint32_t reserved0;
    iocomm_node_info node;
} iocomm_discovery_event;
/* 生命周期：仅本次回调；布局冻结（§2 末注）。不带 size 并非「可协商演进」，而是只在回调期间可见、永不增长。 */

typedef void (*iocomm_discovery_fn)(void* user, const iocomm_discovery_event* ev);

int32_t iocomm_discovery_start(iocomm_runtime_t rt,
                               const iocomm_discovery_config* cfg,
                               iocomm_discovery_fn fn, void* user,
                               iocomm_error* err);

/* 停止发现：释放发现 socket、停止 seed 扫描与信标、删除本 Runtime 单元文件（等价 LEFT）。
 * timeout_ms == 0 = 不等待在途发现 I/O 收敛；> 0 等满，超时 → TIMEOUT。
 * timeout_ms > 0 在 loop 线程 / 回调内 → WOULD_DEADLOCK（N-103）。 */
int32_t iocomm_discovery_stop(iocomm_runtime_t rt, uint64_t timeout_ms, iocomm_error* err);

/* 快照：晚加入者一次性获取当前节点表（含跨机组播/seed 与 本机注册表 条目）。
 * 快照对象是代际句柄；release 后再用 → STALE_HANDLE。 */
int32_t iocomm_discovery_snapshot_take(iocomm_runtime_t rt,
                                       iocomm_snapshot_t* out,
                                       iocomm_error* err);
/* count 族：成功写 code = ICOMM_OK、出错置码（N-89），调用方无需预置 err。空快照返回 0。 */
uint32_t iocomm_discovery_snapshot_count(iocomm_runtime_t rt,
                                         iocomm_snapshot_t s,
                                         iocomm_error* err);
int32_t  iocomm_discovery_snapshot_get(iocomm_runtime_t rt,
                                       iocomm_snapshot_t s,
                                       uint32_t index, iocomm_node_info* out,
                                       iocomm_error* err);
/* 非幂等：重复释放 → STALE_HANDLE。无错误通道（AC-95 豁免）：0 = 成功，非 0 = 错误码。 */
int32_t  iocomm_discovery_snapshot_release(iocomm_runtime_t rt, iocomm_snapshot_t s);

/* =============================================================================
 * §8 状态与指标
 * ========================================================================== */

typedef enum iocomm_condition_status {
    ICOMM_COND_UNKNOWN = 0,
    ICOMM_COND_TRUE    = 1,
    ICOMM_COND_FALSE   = 2
} iocomm_condition_status;

struct iocomm_peer_status {
    uint32_t size;                 /* 库写入 sizeof；调用方无需预置。结构体冻结 */
    uint32_t reserved0;

    uint64_t peer_node_id;
    /* 条件集（FR-5.1）：值为 iocomm_condition_status。
     * inproc 例外：不发心跳 → lively / healthy 恒 TRUE、不存在 UNKNOWN 语义。 */
    uint8_t connected;
    uint8_t lively;
    uint8_t healthy;             /* inproc 恒 TRUE */
    uint8_t config_current;
    uint32_t reserved1;

    /* 时间戳：系统单调时钟原值（同机跨进程可比，不跨机、跨重启不可比；从未发生时为 0）。
     * inproc 上 last_heartbeat_ns 恒 0。 */
    uint64_t last_rx_ns;
    uint64_t last_heartbeat_ns;
    uint64_t reconnect_count;    /* inproc 恒 0 */
};

#define ICOMM_PEER_STATUS_INIT { sizeof(iocomm_peer_status), 0 }

/* 状态变化订阅（FR-5.2）：适用于连接或端点。回调 conn / ep 恒非 0。
 * 建立时不补推当前值——正确顺序是「先订阅、后取初值」（N-61）。 */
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
    uint32_t size;                 /* 库写入 sizeof；调用方无需预置。结构体冻结 */
    uint32_t reserved0;

    uint64_t bytes_sent, bytes_received;
    uint64_t messages_sent, messages_received;
    uint64_t queue_dropped;        /* 入队失败 / 被策略丢弃 / 入站帧被判超限或畸形的累计条数 */
    uint64_t retransmits;          /* TCP 层重传（可读时）；否则 0 */
    uint64_t heartbeat_timeouts;   /* inproc 连接不产生超时 */
    uint64_t reconnects;           /* inproc 连接不产生重连 */
    uint64_t discovery_oversize;   /* 因单条超 1400 B / 节点名超 255 B 而未发送的发现条目数（发送侧计数） */
    uint64_t protocol_errors;      /* 收到 ERROR 帧或判定帧损坏的次数（v1） */
    uint64_t audit_events;         /* 已送交 audit_fn（v1：已写 log_fn 的 AUDIT 类别）的事件数 */

    /* 队列水位（瞬时快照，取最满的那条队列，不跨队列求和；N-55）。 */
    int64_t  send_queue_depth;
    int64_t  recv_queue_depth;
    int64_t  send_queue_bytes;
    int64_t  recv_queue_bytes;

    int64_t  open_endpoints;       /* 当前存活端点句柄数 */
    int64_t  discovered_peers;     /* 当前发现表中其他 Runtime 的节点数（不含自己） */

    /* 延迟（FR-5.4）：基于心跳 RTT 的分位。inproc 连接不产生样本。 */
    uint64_t rtt_p50_ns, rtt_p99_ns, rtt_max_ns;
};

#define ICOMM_STATS_INIT { sizeof(iocomm_stats), 0 }

/* 快照非原子一致：各值可能来自不同时刻。输出结构体，布局冻结（新增指标走 stats_v2）。 */
int32_t iocomm_stats_snapshot(iocomm_runtime_t rt, iocomm_stats* out,
                              iocomm_error* err);

/* 诊断 dump：返回 JSON 文本，调用方用 iocomm_free_text 释放。
 * v1 是唯一的线程安全「连接枚举」入口（conn_count / conn_get 仅限 loop 线程）。
 * JSON 结构见 c-abi.md §8（FR-5.5；验收 AC-94）。 */
int32_t iocomm_diagnostic_dump(iocomm_runtime_t rt, char** out_text,
                               uint64_t* out_len, iocomm_error* err);
void    iocomm_free_text(char* text, uint64_t len);

/* =============================================================================
 * §9 消息监控（信封级 + 可选载荷）
 *
 * v1 / v1.1 归属见 §9.0：monitor_open / poll / close / get_stats 属 v1；
 * monitor_capture_set / mon_record_payload / monitor_dump 属 v1.1（v1 导出符号但恒返回 NOT_SUPPORTED）。
 * ========================================================================== */

typedef enum iocomm_mon_kind {
    ICOMM_MON_SENT      = 1,   /* 成功入队后才产生（同步/异步同口径） */
    ICOMM_MON_RECEIVED  = 2,   /* 从传输收到（帧解码完成） */
    ICOMM_MON_DELIVERED = 3,   /* 已交付应用（推给回调 / 进入 recv 队列） */
    ICOMM_MON_DROPPED   = 4,   /* 被丢弃，原因见 drop_reason */
    ICOMM_MON_SLOW      = 5,   /* SLOW 事件 */
    ICOMM_MON_LOST      = 6    /* 聚合：监控环满导致的丢失 */
} iocomm_mon_kind;

typedef enum iocomm_drop_reason {
    ICOMM_DROP_NONE          = 0,  /* 非 DROPPED 记录使用 */
    ICOMM_DROP_QUEUE_FULL    = 1,  /* 队列满且策略为 DROP_OLDEST / DROP_NEWEST */
    ICOMM_DROP_NO_SUBSCRIBER = 2,  /* 端点扇出时无已建立连接 */
    ICOMM_DROP_TIMEOUT       = 3,  /* 异步发送排队超过 queue_timeout_ms */
    ICOMM_DROP_PEER_GONE     = 4,  /* 连接已断开时仍有待发消息 */
    ICOMM_DROP_BACKPRESSURE  = 5,  /* 队列满且策略为 ERROR → 入队前被拒绝 */
    ICOMM_DROP_TOO_LARGE     = 6   /* 帧超过 max_message_size（入站关闭连接） */
} iocomm_drop_reason;

typedef struct iocomm_mon_record {
    uint32_t size;              /* 库写入 sizeof；调用方无需预置。结构体冻结（数组出参，sizeof 须逐条一致） */
    uint16_t kind;              /* iocomm_mon_kind */
    uint16_t drop_reason;       /* iocomm_drop_reason；非 DROPPED 时为 0 */

    uint64_t capture_id;        /* 本记录在监控环中的唯一 ID，永不复用 */
    uint64_t seq;               /* 每来源发送操作单调（扇出时同一 send 的多条记录共享该 seq） */
    uint64_t ts_mono_ns;        /* 单调时钟（与 peer_status.last_*_ns 同一零点） */
    uint64_t ts_wall_ns;        /* 墙钟：仅人读与本地对齐，不可跨机比较 */

    uint64_t src_node;
    iocomm_conn_t conn;

    uint32_t original_len;      /* 原始载荷长度 */
    uint32_t captured_len;      /* 实际捕获字节数；0 = 未捕获（区分看 flags） */
    uint64_t correlation_id;

    uint8_t  flags;             /* ICOMM_MON_FLAG_* */
    uint8_t  reserved[7];
    uint32_t lost_count;        /* 仅 kind==LOST：本批聚合条数（≤1024）；其余为 0 */
} iocomm_mon_record;

#define ICOMM_MON_FLAG_TRUNCATED   0x01  /* captured_len > 0 且 < original_len */
#define ICOMM_MON_FLAG_SAMPLED_OUT 0x02  /* 未捕获：捕获关闭 / 采样略过 / capture_ttl 到期 */

typedef struct iocomm_monitor_config {
    iocomm_abi_header hdr;

    /* 作用域（0 = 全部） */
    iocomm_endpoint_t ep;
    iocomm_conn_t     conn;
    uint8_t  direction;          /* 0 = BOTH（默认哨兵）；1 = IN、2 = OUT；> 2 → INVALID_ARGUMENT */
    uint8_t  reserved8[7];

    /* 环形缓冲 */
    uint32_t ring_capacity;      /* 条数上限，默认 1024 */
    uint32_t retain_window;      /* 记录被 poll 取出后仍可查视图的 poll 次数，默认 64；0 = 立即失效 */
    uint64_t max_bytes;          /* 字节上限，默认 4 MiB（0 = 用默认） */

    /* 采样与阈值 0–1000 / ms */
    uint32_t sample_per_mille;   /* 元数据采样，默认 1000 */
    uint32_t slow_threshold_ms;  /* 端到端时延阈值，0 = 关闭 SLOW 事件 */

    /* 载荷捕获 —— max_payload_bytes == 0 表示完全关闭（以下五项属 v1.1，v1 传非 0 视为 0） */
    uint32_t max_payload_bytes;  /* 单条截断上限 */
    uint32_t capture_per_mille;  /* 载荷采样，默认 1000 */
    uint64_t max_bytes_per_sec;  /* 速率上限，0 = 不限 */
    uint64_t max_total_bytes;    /* 累计上限，0 = 不限 */
    uint64_t capture_ttl_ms;     /* 仅结束载荷捕获；0 = 不自动结束 */

    uint64_t monitor_ttl_ms;     /* 整个监控者寿命；0 = 不自动关闭；上限 24 h */
    uint8_t  reserved1[7];
} iocomm_monitor_config;

/* C99 分部初始化（与全部结构体 INIT 一致，纯花括号；未列出成员自动置零）。
 * 对应 c-abi.md §9.3：hdr 之后依序为 ep / conn / direction(+7 reserved) /
 * ring_capacity / retain_window / max_bytes / sample_per_mille / slow_threshold_ms /
 * max_payload_bytes / capture_per_mille / max_bytes_per_sec / max_total_bytes /
 * capture_ttl_ms / monitor_ttl_ms (+7 reserved)。
 * 默认值：ring_capacity=1024 / retain_window=64 / max_bytes=4 MiB / sample_per_mille=1000 /
 * capture_per_mille=1000；其余（含 max_payload_bytes）为 0（载荷捕获关闭）。 */
#define ICOMM_MONITOR_CONFIG_INIT {                                    \
    { sizeof(iocomm_monitor_config), ICOMM_ABI_MAJOR, ICOMM_ABI_MINOR, \
      0, 0, 0 },                                                       \
    0, 0, 0, {0},                                                      \
    1024u, 64u, 4u << 20, 1000u, 0u,                                   \
    0u, 1000u, 0u, 0u, 0u,                                             \
    0u, {0} }

/* 生效点：返回 ICOMM_OK 时，此后入队的消息都会进入该 monitor。线程：任意线程。 */
int32_t iocomm_monitor_open(iocomm_runtime_t rt,
                            const iocomm_monitor_config* cfg,
                            iocomm_monitor_t* out, iocomm_error* err);

/* 拉取事件（不使用回调）：
 * timeout_ms == 0 非阻塞（OK + out_n 可为 0）；timeout_ms > 0 阻塞至有记录 / 超时 / 关闭；
 * monitor_ttl_ms 到期时在本次 poll 中释放资源并返回 CLOSED；
 * loop 线程上仅允许 timeout_ms == 0（> 0 → WOULD_DEADLOCK）。 */
int32_t iocomm_monitor_poll(iocomm_runtime_t rt, iocomm_monitor_t mon,
                            iocomm_mon_record* buf, uint32_t cap,
                            uint32_t* out_n, uint64_t timeout_ms,
                            iocomm_error* err);

/* 〔v1.1〕取得记录的载荷视图（用 capture_id 定位，不要用 seq）。
 * 有效期：记录被 poll 取出后的 retain_window 次 poll 内；窗口结束或 close 后失效。
 * v1 下该入口属 v1.1（恒 NOT_SUPPORTED）。 */
int32_t iocomm_mon_record_payload(iocomm_runtime_t rt, iocomm_monitor_t mon,
                                  uint64_t capture_id, iocomm_slice* out,
                                  iocomm_error* err);

/* 〔v1.1〕导出当前快照（不清空环）。不与 poll 并发（同一 monitor 串行调用）。
 * 调用方用 iocomm_free_text 释放。 */
int32_t iocomm_monitor_dump(iocomm_runtime_t rt, iocomm_monitor_t mon,
                            char** out, uint64_t* out_len, iocomm_error* err);

typedef struct iocomm_monitor_stats {
    uint32_t size;             /* 结构体冻结；新增指标须走 _v2 入口 */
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

/* 〔v1.1〕运行时开关载荷捕获（FR-10.14）。v1 下恒返回 NOT_SUPPORTED（优先于 Stopped 判 CLOSED，N-109）。
 * 线程：任意线程（内部加锁）；在 loop 线程 / 回调内同样允许；加锁不可即时取得 → WOULD_BLOCK。 */
int32_t iocomm_monitor_capture_set(iocomm_runtime_t rt, iocomm_monitor_t mon,
                                   uint8_t on, iocomm_error* err);

int32_t iocomm_monitor_get_stats(iocomm_runtime_t rt, iocomm_monitor_t mon,
                                 iocomm_monitor_stats* out, iocomm_error* err);

int32_t iocomm_monitor_close(iocomm_runtime_t rt, iocomm_monitor_t mon,
                             iocomm_error* err);
/* 线程安全：同一 monitor 同一时刻只允许一个线程 poll / 查载荷 / close（SPSC）。
 * monitor_get_stats 可任意线程调用（返回拷贝）。 */

/* §9.5 审计 sink（v1.1；v1 走 log_fn 的 AUDIT 类别）。 */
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
    ICOMM_AUDIT_MONITOR_CAPTURE_OFF
} iocomm_audit_kind;

typedef enum iocomm_ctrl_subtype {
    ICOMM_CTRL_START = 1, ICOMM_CTRL_STOP, ICOMM_CTRL_DRAIN, ICOMM_CTRL_SET_OVERFLOW
} iocomm_ctrl_subtype;

struct iocomm_audit_record {
    uint32_t size;               /* 结构体冻结 */
    uint32_t kind;               /* iocomm_audit_kind */
    uint64_t seq;                /* runtime 内单调分配 */
    uint64_t ts_wall_ns;
    uint64_t subject;            /* 相关句柄或节点 */
    uint64_t detail;             /* CONTROL 时为 ICOMM_CTRL_* 子类型；其余为 0 */
    int32_t  result;             /* ICOMM_OK 或错误码 */
    uint32_t reserved0;
};

#define ICOMM_AUDIT_RECORD_INIT { sizeof(iocomm_audit_record), 0, 0, 0, 0, 0, 0, 0 }
/* audit_fn 回调契约：在生产线程上同步调用；可能多线程并发（须线程安全）；禁止阻塞；
 * 禁止在回调内调用任何 iocomm_* 函数（重入）。 */

#ifdef __cplusplus
}  /* extern "C" */
#endif

#endif /* IOCOMM_IOCOMM_H */
