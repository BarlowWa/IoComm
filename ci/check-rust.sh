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
cargo clippy --workspace --all-targets -- -D warnings || fail "clippy 有告警（视为错误）"

echo "[check-rust] 3/4 cargo test"
cargo test --workspace || fail "单元测试失败"

echo "[check-rust] 4/4 cargo build (debug)"
cargo build || fail "debug 构建失败"

if [ "$with_release" -eq 1 ]; then
    echo "[check-rust] +release cargo build --release"
    cargo build --release || fail "release 构建失败"
fi

echo "[check-rust] OK 全部通过"
