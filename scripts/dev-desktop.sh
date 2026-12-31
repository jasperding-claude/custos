#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

(cd web && pnpm install --frozen-lockfile && pnpm build)
./scripts/runtime.sh debug .dev/runtime
export CUSTOS_RUNTIME_DIR="$PWD/.dev/runtime"
export CUSTOS_DATA_DIR="$PWD/.dev/desktop"
cargo run --locked -p custos-desktop --features tauri/custom-protocol
