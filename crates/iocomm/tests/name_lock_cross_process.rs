//! AC-89 **真跨进程**验收：父进程持名 → 子进程抢同名 → `CONFLICT`；父释放 → 子进程 `OK`。
//!
//! 用本包 `src/bin/iocomm-name-lock-probe.rs`（经 `CARGO_BIN_EXE_*`）拉起**真正的独立进程**——这满足
//! AC-89「**两进程**同时注册同名」的字面要求（单进程内的「独立本地表两实例」只能测到 OS 机制，
//! 见 `name_lock` 模块单测）。父子经 `with_namespace` 传入**同一明示前缀**，映射到同一 OS 锁名。
//!
//! 仅 Linux / Windows 有跨进程命名对象；macOS 退化为进程内（无跨进程语义）→ 整档 `cfg` 排除
//! （不编译、不用 `#[ignore]` 静默跳过）。

#![cfg(any(target_os = "linux", target_os = "windows"))]

use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use iocomm_transport::name_lock::NameLock;

/// 名字/前缀唯一化（并行测试 / 同机多次运行隔离）。
fn uniq(tag: &str) -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    format!(
        "iocomm-xproc-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// 子进程中跑探针，返回其报告的结果码（`0` = 成功 / 否则 `ErrorCode` 值）。
fn run_probe(prefix: &str, name: &str) -> i32 {
    let exe = env!("CARGO_BIN_EXE_iocomm-name-lock-probe");
    let out = Command::new(exe)
        .arg(prefix)
        .arg(name)
        .output()
        .expect("拉起探针子进程");
    assert!(
        out.status.success(),
        "探针异常退出（应恒以 0 退出并打印结果码）：{out:?}"
    );
    let s = String::from_utf8(out.stdout).expect("探针输出应为 UTF-8");
    s.trim()
        .parse::<i32>()
        .unwrap_or_else(|_| panic!("探针应打印一个整数结果码，实际：{s:?}"))
}

#[test]
fn cross_process_same_name_conflicts_then_recovers() {
    let prefix = uniq("ns");
    let name = "xproc";
    // 父进程持名。
    let parent = NameLock::with_namespace(&prefix);
    let guard = parent.acquire(name).expect("父进程应抢到名字");
    // 子进程抢同名 → CONFLICT(4)。
    assert_eq!(run_probe(&prefix, name), 4, "子进程应得 CONFLICT(4)");
    // 父释放后 → 子进程 OK(0)。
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
