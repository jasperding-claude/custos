#!/usr/bin/env bash
# 以调试版运行桌面 App，数据存放在 .dev/desktop，不影响正式数据。
set -euo pipefail
cd "$(dirname "$0")/.."

(cd web && pnpm install --frozen-lockfile && pnpm build)
./scripts/runtime.sh debug .dev/runtime
export CUSTOS_RUNTIME_DIR="$PWD/.dev/runtime"
export CUSTOS_DATA_DIR="$PWD/.dev/desktop"
# 嵌入前端，与正式版的加载方式一致。
cargo run --locked -p custos-desktop --features tauri/custom-protocol
