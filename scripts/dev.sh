#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
data="${CUSTOS_DEV_DIR:-$PWD/.dev}"
mkdir -p "$data/plugins"
packages=(-p custosd)
for dir in plugins/*/plugin.toml; do
    packages+=(-p "custos-$(basename "$(dirname "$dir")")")
done
cargo build --locked "${packages[@]}"
for manifest in plugins/*/plugin.toml; do
    dir=$(dirname "$manifest")
    id=$(sed -n '1s/^id = "\(.*\)"/\1/p' "$manifest")
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$manifest")
    dest="$data/plugins/${id:?}/${version:?}"
    mkdir -p "$dest/bin"
    cp -R "$manifest" "$dir/schemas" "$dest/"
    # macOS 按 inode 缓存签名，替换文件时须使用新 inode。
    binary="custos-$(basename "$dir")"
    staged=$(mktemp "$dest/bin/.install.XXXXXX")
    cp "${CARGO_TARGET_DIR:-target}/debug/$binary" "$staged"
    chmod 700 "$staged"
    mv -f "$staged" "$dest/bin/$binary"
done
(cd web && pnpm install --frozen-lockfile)
cleanup() {
    trap - EXIT INT TERM
    if [[ -n ${vite:-} ]]; then kill "$vite" 2>/dev/null || true; fi
    kill "$daemon" 2>/dev/null || true
    wait || true
}
# 将服务放入独立进程组，由清理函数发送一次终止信号。
set -m
"${CARGO_TARGET_DIR:-target}/debug/custosd" --data-dir "$data" --port 0 --key-store file &
daemon=$!
set +m
trap cleanup EXIT
trap 'exit 130' INT TERM
for ((i=0; i<200; i++)); do
    kill -0 "$daemon"
    if [[ -s "$data/runtime.json" && -s "$data/token" ]] &&
        port=$(node -p "const r=JSON.parse(require('fs').readFileSync(process.argv[1])); if(r.pid!==$daemon)process.exit(1);r.port" "$data/runtime.json" 2>/dev/null) &&
        curl -fs "http://127.0.0.1:$port/api/health" >/dev/null; then
        break
    fi
    sleep 0.1
done
if ((i==200)); then echo "Startup timeout" >&2; exit 1; fi
cd web
CUSTOS_PORT="$port" CUSTOS_TOKEN="$(cat "$data/token")" node node_modules/vite/bin/vite.js &
vite=$!
while kill -0 "$daemon" && kill -0 "$vite"; do sleep 1; done
