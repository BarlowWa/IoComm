//! 跨进程名字锁**探针**（仅测试用；不参与产品逻辑）。
//!
//! 由一个父进程以**同一命名空间前缀**拉起，尝试用给定的端点名取跨进程锁，把结果码写 stdout：
//! 让集成测试能在**真正的独立进程**里验证 `CONFLICT`（AC-89「两进程」字面要求）与三态查询。
//!
//! 用法：`iocomm-name-lock-probe <namespace-prefix> <endpoint-name> [--hold]`
//! - 默认：取锁成功即打印 `0` 并**立即释放**退出（一次性探测，用于「父释放后子进程应成功」）；
//! - `--hold`：取锁成功后打印 `ACQUIRED` 并**阻塞读 stdin 一行**再释放退出——常驻持名，供父进程在
//!   子存活期间观测「他进程持有」（lookup→NOT_FOUND / name_state→HELD_BY_OTHER / create→CONFLICT）。
//!
//! stdout 一行整数结果码：`0` = 成功 / 否则 [`iocomm_core::error::ErrorCode`] 的 i32 值
//! （`4` = `CONFLICT`、`3` = `ALREADY_EXISTS` …）。`--hold` 成功时打印 `ACQUIRED`（非整数特殊标记）。
//! 进程退出码 `0` 表「探针正常执行并报告」，`2` 表用法错误（与「报告了一个结果码」区分开）。

use std::io::Write;
use std::process::ExitCode;

use iocomm_transport::name_lock::NameLock;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let (Some(prefix), Some(name)) = (args.next(), args.next()) else {
        eprintln!("usage: iocomm-name-lock-probe <namespace-prefix> <endpoint-name> [--hold]");
        return ExitCode::from(2);
    };
    let hold = matches!(
        args.next().as_deref().and_then(|s| s.to_str()),
        Some("--hold")
    );
    let (Ok(prefix), Ok(name)) = (prefix.into_string(), name.into_string()) else {
        eprintln!("args must be valid UTF-8");
        return ExitCode::from(2);
    };
    let lock = NameLock::with_namespace(&prefix);
    match lock.acquire(&name) {
        Ok(guard) => {
            if hold {
                // 常驻：通报已持有，阻塞至父进程经 stdin 下发一行后释放。
                println!("ACQUIRED");
                // 显式 flush：stdout 为管道时默认行缓冲可能不自动刷，握手会死锁。
                let _ = std::io::stdout().flush();
                let mut line = String::new();
                // 父进程写一行（或关闭 stdin → EOF）即返回；忽略错误（EOF 即释放信号）。
                let _ = std::io::stdin().read_line(&mut line);
                drop(guard);
            } else {
                // 一次性：打印 0 后立即释放退出。
                println!("{}", 0);
                drop(guard);
            }
        }
        Err(e) => println!("{}", e as i32),
    }
    ExitCode::SUCCESS
}
