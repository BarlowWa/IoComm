#!/usr/bin/env bash
# Rust 工作区的本地/CI 统一检查入口（M0）。
#
# 设计原则（ci/README.md「分工原则」）：检查逻辑写成可直接运行的脚本，本地与 CI 用同一条命令；
# workflow 只负责「什么时候、在哪三个平台上跑」。这样本地复现不依赖 GitHub Actions 语法。
#
# 用法：
#   bash ci/check-rust.sh            # fmt + clippy + test + debug build
#   bash ci/check-rust.sh --release  # 额外跑 release build（体积 / LTO 路径）
#
# 退出码：任一步失败即非 0，并明确指出是哪一步。
# 平台：Linux / macOS / Windows（Git Bash）。需要已装 cargo / rustfmt / clippy。

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$REPO_ROOT" || { echo "无法进入仓库根 $REPO_ROOT"; exit 1; }

with_release=0
for arg in "$@"; do
    case "$arg" in
        --release) with_release=1 ;;
        *) echo "未知参数：$arg"; exit 2 ;;
    esac
done

fail() { echo "[check-rust] FAIL：$1"; exit 1; }

echo "[check-rust] 1/4 cargo fmt --check"
cargo fmt --all --check || fail "格式化检查未通过（跑 \`cargo fmt --all\` 修复）"

echo "[check-rust] 2/4 cargo clippy -D warnings"
# --all-features：让 `#[cfg(feature = ...)]` 门控的代码也进入 lint。否则将来引入 feature 时，
# 门控代码会被 `cargo test --all-features` 编译执行、却逃过本步 `-D warnings`（测试绿但告警未拦）。
cargo clippy --workspace --all-targets --all-features -- -D warnings || fail "clippy 有告警（视为错误）"

echo "[check-rust] 3/4 cargo test"
# --all-features：让 `#[cfg(feature = ...)]` 门控的测试用例可见并执行——否则它们不进编译、
# 不进 `--list`、也不报错（「测试静默缺席」，EXEC-006 对账会误判）。与上一步 clippy 的
# `--all-features` 对齐：同一组 feature 既被 lint 覆盖、也被执行覆盖。无 feature 时两处均为 no-op。
cargo test --workspace --all-features || fail "单元测试失败"

echo "[check-rust] 4/4 cargo build (debug)"
cargo build || fail "debug 构建失败"

if [ "$with_release" -eq 1 ]; then
    echo "[check-rust] +release cargo build --release"
    cargo build --release || fail "release 构建失败"
fi

echo "[check-rust] OK 全部通过"
