#!/usr/bin/env bash
# 一条命令完成全部验证：安装工具、测试、网络诊断、界面自动操作、桌面 App。
# 结束、失败或按 Ctrl-C 后自动清理，只留下 verify-result.tar.gz。
# 可用参数见 scripts/verify.mjs 开头；另有 --clean，只清理上次异常中止的残留。
set -euo pipefail
cd "$(dirname "$0")/.."

work="$PWD/.verify"
archive="$PWD/verify-result.tar.gz"
target="${CARGO_TARGET_DIR:-target}"
keep=
for arg in "$@"; do
    case "$arg" in
        --keep) keep=1 ;;
        --clean)
            rm -rf "$work" verify-result
            echo "已清理。"
            exit 0
            ;;
    esac
done

if ! command -v mise >/dev/null; then
    echo "没有找到 mise，请先安装：https://mise.jdx.dev" >&2
    exit 1
fi
if [[ $(uname) == Darwin ]] && ! xcode-select -p >/dev/null 2>&1; then
    echo "缺少 Apple 命令行工具，请先运行 xcode-select --install，完成后重试" >&2
    exit 1
fi

# 构建工具和系统写入的位置。运行前不存在的，结束后删除；已存在的是用户自己的，一律不动。
outputs=(
    "$target" "$target/debug" "$target/release"
    web/node_modules web/dist apps/desktop/runtime apps/desktop/gen
)
if [[ $(uname) == Darwin ]]; then
    outputs+=(
        "$HOME/Library/WebKit/dev.custos.desktop"
        "$HOME/Library/Caches/dev.custos.desktop"
        # 测试版直接运行可执行文件，系统以程序名区分缓存。
        "$HOME/Library/WebKit/custos-desktop"
        "$HOME/Library/Caches/custos-desktop"
        "$HOME/Library/HTTPStorages/dev.custos.desktop"
        "$HOME/Library/Saved Application State/dev.custos.desktop.savedState"
    )
else
    outputs+=(
        "${XDG_DATA_HOME:-$HOME/.local/share}/dev.custos.desktop"
        "${XDG_CACHE_HOME:-$HOME/.cache}/dev.custos.desktop"
    )
fi
created=()
for path in "${outputs[@]}"; do
    [[ -e $path ]] || created+=("$path")
done

clean() {
    local status=$?
    trap - EXIT
    set +e
    # 正常情况下服务已由 verify.mjs 停止，这里处理其异常退出的情形。
    for runtime in "$work"/*-data/runtime.json; do
        [[ -e $runtime ]] || continue
        pid=$(sed -n 's/.*"pid":\([0-9]*\).*/\1/p' "$runtime")
        if [[ -n $pid ]] && ps -o command= -p "$pid" | grep -Fq "$work"; then
            kill "$pid"
            sleep 2
        fi
    done
    if [[ -n $keep ]]; then
        rm -rf "$work/verify-result" "$work/web-data" "$work/app-data"
        echo "已按 --keep 保留编译产物和测试浏览器。"
        exit "$status"
    fi
    # Bash 3.2 展开空数组会报错，因此先判断。
    if [[ ${#created[@]} -gt 0 ]]; then
        rm -rf "${created[@]}"
    fi
    if [[ -e $archive ]]; then
        rm -rf "$work"
        echo "本次产生的其他文件已清理。"
    elif [[ -e $work/verify-result ]]; then
        # 没有打包成功，保留日志，其余照常清理。
        rm -rf "$work/web-data" "$work/app-data" "$work/browsers"
        echo "日志保留在 $work/verify-result，查看后可运行 ./scripts/verify.sh --clean 清理。"
    fi
    exit "$status"
}
trap clean EXIT
# 由 verify.mjs 停止进程并打包，本脚本等它结束后再清理。
trap : INT TERM HUP

# 旧版脚本把结果直接放在仓库目录下，一并清除。
rm -rf "$archive" verify-result
mise trust --quiet
mise install
mise exec -- node scripts/verify.mjs "$@"
