//! IoComm C ABI。
//!
//! 职责（架构 §2）：C ABI，产出 `staticlib` / `cdylib`。依赖 `iocomm`（门面）+ `core`（错误码）。
//! 对外契约是 `include/iocomm/iocomm.h`（C 头为权威，c-abi.md §3）。
//!
//! M0 阶段：仅建立 crate 骨架，使工作区可 `cargo build`、cdylib 可产出（AC-E7 / AC-35③ 取符号清单）。
//! 各导出函数在 M1 起逐个落地（应逐项对齐 `iocomm.h` 的 63 个声明与 §3.2.1 矩阵）。
//!
//! **无 panic 穿越**（c-abi.md §1）：每个真正的 `#[no_mangle] extern "C"` 入口必须
//! `catch_unwind` 并把 panic 转成 `ICOMM_ERR_INTERNAL`。M0 尚无导出入口，故暂无此包裹。

/// C ABI 版本号（与 `iocomm.h` 的 `ICOMM_ABI_MAJOR` / `ICOMM_ABI_MINOR` 一致，c-abi.md §2）。
pub const ABI_MAJOR: u32 = 1;
pub const ABI_MINOR: u32 = 0;
