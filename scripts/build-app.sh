#!/usr/bin/env bash
# 构建桌面 App。macOS 产出 Custos.app；其他系统只编译可执行文件。
set -euo pipefail
cd "$(dirname "$0")/.."

(cd web && pnpm install --frozen-lockfile && pnpm build)
./scripts/runtime.sh release apps/desktop/runtime

tauri="$PWD/web/node_modules/.bin/tauri"
cd apps/desktop
if [[ $(uname) == Darwin ]]; then
    "$tauri" build --bundles app --config tauri.bundle.json -- --locked
    cd ../..
    app="${CARGO_TARGET_DIR:-target}/release/bundle/macos/Custos.app"
    echo "已生成 $app"
else
    "$tauri" build --no-bundle --config tauri.bundle.json -- --locked
fi
