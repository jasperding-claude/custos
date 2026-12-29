#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

host=$(rustc -vV | sed -n 's/^host: //p')
installed=$(rustup target list --installed)
echo "Cross-target Clippy skips custos-core, custosd, custos-netdiag, custos-mysql, custos-test-mysql and custos-desktop (they need target C compilers or system libraries)."
for target in x86_64-unknown-linux-gnu aarch64-apple-darwin x86_64-pc-windows-msvc; do
    if [[ "$target" == "$host" ]]; then
        continue
    fi
    if ! grep -Fxq "$target" <<< "$installed"; then
        echo "Missing target $target. Run: rustup target add $target" >&2
        exit 1
    fi
    echo "Checking $target"
    cargo clippy --workspace --exclude custos-core --exclude custosd --exclude custos-netdiag --exclude custos-mysql --exclude custos-test-mysql --exclude custos-desktop --all-targets --locked --target "$target" -- -D warnings
done

cd web
pnpm install --frozen-lockfile
pnpm lint
pnpm typecheck
pnpm test
pnpm build
