//! 本地端点对象（`iocomm_endpoint_t` 的 Rust 侧形态）与创建期校验。
//!
//! 端点分两类（c-abi §5.1c 四格组合，唯一权威）：
//! - **纯出站**：`listen_transport` 与 `listen_addr` 均空——只作 `connect*` 的宿主与 `endpoint_send` 扇出，
//!   不监听；
//! - **监听**：两者都给——按 transport 校验地址格式后监听（本骨架尚不真正 bind，见下「未覆盖」）。
//!
//! 端点名是**远端可寻址身份**，受 §5.1a 格式约束（1–255 字节、无 NUL、无空 `/` 段、合法 UTF-8）。
//!
//! ## 未覆盖（推迟到后续增量）
//!
//! - **真正 bind 监听 socket**：本骨架只做参数校验并登记对象，不打开 socket / 不监听。绑定与监听随
//!   `Transport` 落地（inproc / tcp / …）。
//! - **`listen_addr` 的 per-transport 格式校验**：规则 4 要求「传输名合法但地址非法 → `INVALID_ARGUMENT`」，
//!   地址格式随 transport 而变（`"0.0.0.0:0"` / unix 路径 / 管道名 / inproc 名），须 socket 域知识，推迟到 bind 时。
//!   本骨架：合法传输名即接受地址，非法传输名 → `NOT_SUPPORTED`（规则「未知传输优先于地址格式」仍成立）。
//! - **同进程同名端点 `ALREADY_EXISTS` / 跨进程 `CONFLICT`**（AC-89）：需要名字索引与跨进程名字锁，推迟。
//! - **`publish_local = 1`（inproc 上 → `INVALID_ARGUMENT`）**：发现子系统未落地，推迟。
//! - **端点级队列参数接线**（`queue_limit` / `queue_budget_bytes`）：`queue_budget_bytes` 现仅做范围校验、
//!   校验后丢弃；`queue_limit` 完全不使用。二者所需队列子系统未落地，暂为占位字段。

use iocomm_core::error::ErrorCode;

/// 端点名长度上限（字节，§5.1a）。
pub const MAX_ENDPOINT_NAME_BYTES: usize = 255;

/// 端点的监听规格（非纯出站时存在）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenSpec {
    /// 传输名（`"tcp"` / `"unix"` / `"pipe"` / `"inproc"`，v1）。
    pub transport: String,
    /// 监听地址（原始值；格式校验随 transport 推迟到 bind）。
    pub addr: String,
}

/// 已登记端点对象（句柄表 `HandleTable<Endpoint>` 的元素）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    name: String,
    listen: Option<ListenSpec>,
}

impl Endpoint {
    /// 端点名。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 监听规格；`None` = 纯出站端点。
    pub fn listen(&self) -> Option<&ListenSpec> {
        self.listen.as_ref()
    }
}

/// `endpoint_create` 的入参（`iocomm_endpoint_config` 的相关子集）。
///
/// `#[non_exhaustive]`：字段必将随 C ABI 扩展（§5.1c / N-63 等）——外部须用 [`Default`] + 字段赋值构造，
/// 不依赖结构体字面量的穷尽性，避免新增字段时下游编译中断。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct EndpointConfig {
    /// 端点名（§5.1a 校验）。默认空串→`INVALID_ARGUMENT`。
    pub name: String,
    /// 监听传输；`None` 或空串 = 未给。
    pub listen_transport: Option<String>,
    /// 监听地址；`None` 或空串 = 未给。
    pub listen_addr: Option<String>,
    /// 该端点发送/接收队列条数上限；`0` = 用 Runtime 默认。**本骨架不校验、不保存此值**——
    /// 队列子系统落地后再接线（见模块级「未覆盖」）。
    pub queue_limit: u32,
    /// 端点队列字节预算；`0` = 用 Runtime 值。**本骨架仅做范围校验（非 0 须 ≥ 1 KiB），校验后丢弃、不落入
    /// [`Endpoint`]**——队列子系统落地后再接线。
    pub queue_budget_bytes: u64,
}

/// `Option<String>` 的「空」判定：`None` 与 `Some("")` 都算空（对齐 c-abi「NULL 与 len==0 都算空」）。
fn is_empty_opt(o: &Option<String>) -> bool {
    o.as_deref().map_or(true, str::is_empty)
}

/// 校验端点名（c-abi §5.1a）：1–255 **字节**、无 NUL、无空 `/` 段。
///
/// 入参是 `&str`（Rust 已保证合法 UTF-8）；C ABI 层负责把外部字节转 `str`（转换失败即非法 UTF-8 → `INVALID_ARGUMENT`）。
///
/// # Errors
/// `InvalidArgument`：空名、超过 255 字节、含 NUL、以 `/` 开头/结尾或含 `//` 空段。
pub fn validate_endpoint_name(name: &str) -> Result<(), ErrorCode> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_ENDPOINT_NAME_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }
    if bytes.contains(&0) {
        return Err(ErrorCode::InvalidArgument);
    }
    // `/` 预留为 v2 层级分隔：不得以 `/` 开头或结尾、不得出现 `//`（空段）。
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

/// 校验 `listen_transport` / `listen_addr` 四格组合（c-abi §5.1c）。
///
/// 规则：都空 = 纯出站 OK；只给一个 → `INVALID_ARGUMENT`；都给则未知传输名 → `NOT_SUPPORTED`，已知传输接受
/// （地址格式校验随 bind 推迟）。
fn validate_listen(transport: &Option<String>, addr: &Option<String>) -> Result<(), ErrorCode> {
    let t_empty = is_empty_opt(transport);
    let a_empty = is_empty_opt(addr);
    match (t_empty, a_empty) {
        // 1. 都空 = 纯出站端点。
        (true, true) => Ok(()),
        // 2. 只给 addr 不给 transport：不猜默认传输。
        (true, false) => Err(ErrorCode::InvalidArgument),
        // 3. 只给 transport 不给 addr：没有「监听任意地址」简写。
        (false, true) => Err(ErrorCode::InvalidArgument),
        // 4. 都给：未知传输名优先于地址格式校验 → NOT_SUPPORTED。
        (false, false) => {
            let t = transport.as_deref().unwrap_or("");
            match t {
                "tcp" | "unix" | "pipe" | "inproc" => Ok(()),
                _ => Err(ErrorCode::NotSupported),
            }
        }
    }
}

/// 校验端点级队列字节预算：非 0 且 < 1 KiB → `INVALID_ARGUMENT`（与 `queue_budget_bytes` 同口径）。
fn validate_queue_budget(bytes: u64) -> Result<(), ErrorCode> {
    const MIN_QUEUE_BYTES: u64 = 1024;
    if bytes != 0 && bytes < MIN_QUEUE_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

impl Endpoint {
    /// 从配置构造并校验端点对象。所有判定发生在登记之前（失败不留下半登记，c-abi §5.1c）。
    ///
    /// # Errors
    /// - `InvalidArgument`：名字非法、`listen_transport`/`listen_addr` 半给、队列预算非 0 且 < 1 KiB；
    /// - `NotSupported`：未知传输名。
    pub fn from_config(cfg: &EndpointConfig) -> Result<Self, ErrorCode> {
        validate_endpoint_name(&cfg.name)?;
        validate_listen(&cfg.listen_transport, &cfg.listen_addr)?;
        validate_queue_budget(cfg.queue_budget_bytes)?;
        let listen = match (
            is_empty_opt(&cfg.listen_transport),
            is_empty_opt(&cfg.listen_addr),
        ) {
            // 纯出站（都空）；其余非法组合已被 validate_listen 拦下。
            (true, true) => None,
            (false, false) => Some(ListenSpec {
                transport: cfg.listen_transport.clone().unwrap_or_default(),
                addr: cfg.listen_addr.clone().unwrap_or_default(),
            }),
            _ => return Err(ErrorCode::InvalidArgument),
        };
        Ok(Self {
            name: cfg.name.clone(),
            listen,
        })
    }
}

#[cfg(test)]
mod tests {
    //! 测试设计（test-author）：
    //! - CONTRACT：名字 1–255 字节、无 NUL、无空 `/` 段；listen 四格组合；队列预算非 0 须 ≥1 KiB。
    //! - BVA：名字 0/1/255/256 字节；`/a`、`a/`、`a//b` 非法，`a/b` 合法；transport 半给。
    use super::*;
    use ErrorCode as E;

    fn cfg(name: &str) -> EndpointConfig {
        EndpointConfig {
            name: name.to_string(),
            ..EndpointConfig::default()
        }
    }

    #[test]
    fn name_length_bounds() {
        assert_eq!(
            validate_endpoint_name(""),
            Err(E::InvalidArgument),
            "0 字节非法"
        );
        assert_eq!(validate_endpoint_name("a"), Ok(()), "1 字节合法");
        let max = "a".repeat(MAX_ENDPOINT_NAME_BYTES);
        assert_eq!(validate_endpoint_name(&max), Ok(()), "255 字节合法");
        let over = "a".repeat(MAX_ENDPOINT_NAME_BYTES + 1);
        assert_eq!(
            validate_endpoint_name(&over),
            Err(E::InvalidArgument),
            "256 字节非法"
        );
        // 多字节 UTF-8：长度按**字节**计，不是字符数。`é` 为 2 字节。
        // 127 个 `é` = 254 字节（合法）；再加一个 2 字节字符 = 256 字节（非法，尽管字符数 128 远小于 255）。
        let mb_ok = "é".repeat(127); // 254 字节
        assert_eq!(mb_ok.len(), 254);
        assert_eq!(
            validate_endpoint_name(&mb_ok),
            Ok(()),
            "254 字节多字节名合法"
        );
        let mb_over = "é".repeat(128); // 256 字节
        assert_eq!(mb_over.len(), 256);
        assert_eq!(
            validate_endpoint_name(&mb_over),
            Err(E::InvalidArgument),
            "256 字节多字节名非法（按字节而非字符计）"
        );
        // 3 字节字符把上界卡在 255：85 个 `€`(U+20AC, 3 字节) = 255 字节合法。
        let euro = "€".repeat(85);
        assert_eq!(euro.len(), 255);
        assert_eq!(
            validate_endpoint_name(&euro),
            Ok(()),
            "255 字节恰好多字节名合法"
        );
    }

    #[test]
    fn name_nul_and_slash_segments() {
        assert_eq!(
            validate_endpoint_name("a\0b"),
            Err(E::InvalidArgument),
            "含 NUL"
        );
        assert_eq!(
            validate_endpoint_name("/a"),
            Err(E::InvalidArgument),
            "以 / 开头"
        );
        assert_eq!(
            validate_endpoint_name("a/"),
            Err(E::InvalidArgument),
            "以 / 结尾"
        );
        assert_eq!(
            validate_endpoint_name("a//b"),
            Err(E::InvalidArgument),
            "空段 //"
        );
        assert_eq!(validate_endpoint_name("a/b"), Ok(()), "单 / 分段合法");
    }

    #[test]
    fn listen_grid() {
        // 都空 = 纯出站。
        let c = cfg("ep");
        assert_eq!(Endpoint::from_config(&c).unwrap().listen(), None);
        // 只给 addr → 非法。
        let c = EndpointConfig {
            listen_addr: Some("0.0.0.0:0".into()),
            ..cfg("ep")
        };
        assert_eq!(Endpoint::from_config(&c).err(), Some(E::InvalidArgument));
        // 只给 transport → 非法。
        let c = EndpointConfig {
            listen_transport: Some("tcp".into()),
            ..cfg("ep")
        };
        assert_eq!(Endpoint::from_config(&c).err(), Some(E::InvalidArgument));
        // 都给、已知传输 → OK。
        let c = EndpointConfig {
            listen_transport: Some("tcp".into()),
            listen_addr: Some("0.0.0.0:0".into()),
            ..cfg("ep")
        };
        let ep = Endpoint::from_config(&c).unwrap();
        assert_eq!(ep.listen().unwrap().transport, "tcp");
        // 都给、未知传输 → NOT_SUPPORTED（优先于地址格式）。
        let c = EndpointConfig {
            listen_transport: Some("udp".into()),
            listen_addr: Some("bad addr".into()),
            ..cfg("ep")
        };
        assert_eq!(Endpoint::from_config(&c).err(), Some(E::NotSupported));
    }

    #[test]
    fn empty_strings_count_as_empty() {
        // Some("") 视同 None（对齐 c-abi「NULL 与 len==0 都算空」）。
        let c = EndpointConfig {
            listen_transport: Some(String::new()),
            listen_addr: Some(String::new()),
            ..cfg("ep")
        };
        assert_eq!(Endpoint::from_config(&c).unwrap().listen(), None);
    }

    #[test]
    fn queue_budget_one_kib_boundary() {
        let c = EndpointConfig {
            queue_budget_bytes: 1023,
            ..cfg("ep")
        };
        assert_eq!(Endpoint::from_config(&c).err(), Some(E::InvalidArgument));
        let c = EndpointConfig {
            queue_budget_bytes: 1024,
            ..cfg("ep")
        };
        assert!(Endpoint::from_config(&c).is_ok());
    }
}
