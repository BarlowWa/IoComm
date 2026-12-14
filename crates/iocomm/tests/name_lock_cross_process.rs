//! AC-89 **真跨进程**验收：
//! 1. 父进程持名 → 子进程抢同名 → `CONFLICT`；父释放 → 子进程 `OK`（`NameLock::acquire` 层）；
//! 2. 子进程 `--hold` 常驻持名 → 父经门面观测 `endpoint_lookup`→`NOT_FOUND`、`endpoint_name_state`→
//!    `HeldByOther`、`endpoint_create`→`CONFLICT`（查询侧 + create 侧的端到端闭环）；子释放后 → `Free`。
//!
//! 用本包 `src/bin/iocomm-name-lock-probe.rs`（经 `CARGO_BIN_EXE_*`）拉起**真正的独立进程**——满足
//! AC-89「**两进程**同时注册同名」的字面要求（单进程内的「独立本地表两实例」只能测到 OS 机制，见
//! `name_lock` 模块单测）。父子经 `with_namespace` 注入**同一明示前缀**映射到同一 OS 锁名；门面层则共享
//! 真实生产前缀 `"iocomm"`（`NameLock::global()`）。
//!
//! 仅 Linux / Windows 有跨进程命名对象；macOS 退化为进程内（无跨进程语义）→ 整档 `cfg` 排除
//! （不编译、不用 `#[ignore]` 静默跳过）。

#![cfg(any(target_os = "linux", target_os = "windows"))]

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use iocomm_core::error::ErrorCode;
use iocomm_facade::endpoint::EndpointConfig;
use iocomm_facade::runtime::{NameState, Runtime, RuntimeConfig};
use iocomm_transport::name_lock::NameLock;

/// 名字/前缀唯一化（并行测试 / 同机多次运行隔离；含 pid 区分多测试二进制）。
fn uniq(tag: &str) -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    format!(
        "iocomm-xproc-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

fn probe_exe() -> &'static str {
    env!("CARGO_BIN_EXE_iocomm-name-lock-probe")
}

/// 子进程中跑一次性探针，返回其报告的结果码（`0` = 成功 / 否则 `ErrorCode` 值）。
fn run_probe(prefix: &str, name: &str) -> i32 {
    let out = Command::new(probe_exe())
        .arg(prefix)
        .arg(name)
        .output()
        .expect("拉起探针子进程");
    assert!(
        out.status.success(),
        "探针异常退出（应恒以 0 退出并打印结果码）：{out:?}"
    );
    String::from_utf8(out.stdout)
        .expect("探针输出应为 UTF-8")
        .trim()
        .parse::<i32>()
        .unwrap_or_else(|_| panic!("探针应打印一个整数结果码"))
}

/// 常驻探针子进程：取锁成功后保持存活（阻塞读 stdin）。Drop 时关闭 stdin 使子进程释放并退出。
struct HoldProbe {
    child: std::process::Child,
}

impl HoldProbe {
    /// 拉起 `--hold` 探针并阻塞至其报告 `ACQUIRED`（或超时 / 失败）。
    fn spawn(prefix: &str, name: &str) -> Self {
        let mut child = Command::new(probe_exe())
            .arg(prefix)
            .arg(name)
            .arg("--hold")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("拉起 --hold 探针");
        let stdout = child.stdout.take().expect("探针 stdout 管道");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).expect("读取探针握手行");
        assert_eq!(
            line.trim(),
            "ACQUIRED",
            "探针应先取锁成功并报告 ACQUIRED（若报结果是 CONFLICT 表示父已持名）"
        );
        HoldProbe { child }
    }
}

impl Drop for HoldProbe {
    fn drop(&mut self) {
        // 关闭 stdin → 子进程 read_line 返回 EOF → 释放名字并退出。
        if let Some(mut stdin) = self.child.stdin.take() {
            let _ = stdin.write_all(b"\n");
            let _ = stdin.flush();
            drop(stdin);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // 兜底：超时仍不退则强杀（避免测试挂死）。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn runtime() -> Runtime {
    Runtime::new(RuntimeConfig::default()).expect("建 Runtime")
}

fn ep_cfg(name: &str) -> EndpointConfig {
    // EndpointConfig 是 #[non_exhaustive]：外部 crate 不得用结构体字面量，用 Default + 字段赋值。
    let mut c = EndpointConfig::default();
    c.name = name.to_string();
    c
}

#[test]
fn cross_process_same_name_conflicts_then_recovers() {
    // NameLock::acquire 层：父持名 → 子进程抢同名 → CONFLICT(4)；父释放 → 子进程成功(0)。
    let prefix = uniq("ns");
    let name = "xproc";
    let parent = NameLock::with_namespace(&prefix);
    let guard = parent.acquire(name).expect("父进程应抢到名字");
    assert_eq!(run_probe(&prefix, name), 4, "子进程应得 CONFLICT(4)");
    drop(guard);
    assert_eq!(run_probe(&prefix, name), 0, "父释放后子进程应成功(0)");
}

#[test]
fn cross_process_distinct_names_do_not_collide() {
    // 对照：不同名的两个进程各自成功（证明 CONFLICT 来自同名，而非探针环境）。
    let prefix = uniq("ns2");
    let parent = NameLock::with_namespace(&prefix);
    let _guard = parent.acquire("alpha").expect("父进程应抢到 alpha");
    assert_eq!(run_probe(&prefix, "beta"), 0, "不同名应各自成功");
    assert_eq!(run_probe(&prefix, "alpha"), 4, "同名应 CONFLICT");
}

#[test]
fn ac89_query_and_create_side_across_processes() {
    // AC-89 查询侧 + create 侧端到端：常驻子进程持名，父经**门面**观测三态与创建。
    // 门面 endpoint_name_state / endpoint_create 走 NameLock::global()（前缀 "iocomm"），故子进程也用
    // 同一真实前缀 "iocomm"——二者映射到同一 OS 锁名，真正跨进程。
    let mut rt = runtime();
    let name = uniq("ac89-ep");

    // 起名前：空闲。
    assert_eq!(
        rt.endpoint_name_state(&name),
        Ok(NameState::Free),
        "起名前端点名应空闲"
    );

    // 子进程常驻持名（同一真实前缀 "iocomm"）。
    let _child = HoldProbe::spawn("iocomm", &name);

    // 查询侧：本 Runtime 查不到（未注册）→ NOT_FOUND；三态 → 他进程持有。
    assert_eq!(
        rt.endpoint_lookup(&name),
        Err(ErrorCode::NotFound),
        "他进程持名但本 Runtime 未注册 → lookup NOT_FOUND"
    );
    assert_eq!(
        rt.endpoint_name_state(&name),
        Ok(NameState::HeldByOther),
        "他进程持名 → name_state HELD_BY_OTHER"
    );

    // create 侧：他进程已持同名 → CONFLICT，且不注册（不占名额）。
    assert_eq!(
        rt.endpoint_create(&ep_cfg(&name)),
        Err(ErrorCode::Conflict),
        "他进程持名 → create CONFLICT（不注册）"
    );
    assert_eq!(rt.endpoint_count(), 0, "失败的 create 不占名额");

    // 释放子进程 → 名字回到空闲。
    drop(_child);
    assert_eq!(
        rt.endpoint_name_state(&name),
        Ok(NameState::Free),
        "子进程释放后 → 名字空闲"
    );
    // 此时本进程可正常注册同名。
    assert!(
        rt.endpoint_create(&ep_cfg(&name)).is_ok(),
        "子进程释放后本进程可注册同名"
    );
}
