#!/usr/bin/env bash
# 一条命令完成全部验证：安装工具、测试、网络诊断、界面自动操作、桌面 App。
# 参数会传给 scripts/verify.mjs，可用参数见该文件开头。
set -euo pipefail
cd "$(dirname "$0")/.."
if ! command -v mise >/dev/null; then
    echo "没有找到 mise，请先安装：https://mise.jdx.dev" >&2
    exit 1
fi
if [[ $(uname) == Darwin ]] && ! xcode-select -p >/dev/null 2>&1; then
    echo "缺少 Apple 命令行工具，请先运行 xcode-select --install，完成后重试" >&2
    exit 1
fi
mise trust --quiet
mise install
exec mise exec -- node scripts/verify.mjs "$@"
