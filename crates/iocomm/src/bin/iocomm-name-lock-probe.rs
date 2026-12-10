//! 跨进程名字锁**探针**（仅测试用；不参与产品逻辑）。
//!
//! 由一个父进程以**同一命名空间前缀**拉起，尝试用给定的端点名取跨进程锁，打印结果码后退出——
//! 让集成测试能在**真正的独立进程**里验证 `CONFLICT`（AC-89「两进程」字面要求）。
//!
//! 用法：`iocomm-name-lock-probe <namespace-prefix> <endpoint-name>`
//! 输出：一行整数——`0` = 成功（即无人持有）；否则为 [`iocomm_core::error::ErrorCode`] 的 i32 值
//! （`4` = `CONFLICT`、`3` = `ALREADY_EXISTS` …）。进程退出码 `0` 表「探针正常执行并报告」，
//! `2` 表探针用法错误（与「报告了一个结果码」区分开）。

use std::process::ExitCode;

use iocomm_transport::name_lock::NameLock;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let (Some(prefix), Some(name)) = (args.next(), args.next()) else {
        eprintln!("usage: iocomm-name-lock-probe <namespace-prefix> <endpoint-name>");
        return ExitCode::from(2);
    };
    let (Ok(prefix), Ok(name)) = (prefix.into_string(), name.into_string()) else {
        eprintln!("args must be valid UTF-8");
        return ExitCode::from(2);
    };
    let lock = NameLock::with_namespace(&prefix);
    match lock.acquire(&name) {
        Ok(guard) => {
            // 成功：打印 0，drop guard 释放名字后正常退出。
            println!("{}", 0);
            drop(guard);
        }
        Err(e) => println!("{}", e as i32),
    }
    ExitCode::SUCCESS
}
