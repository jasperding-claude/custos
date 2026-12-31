#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

cargo clippy --locked --all-targets --target aarch64-apple-darwin \
    -p custos-protocol -p custos-platform -p custos-plugin-sdk -p custos-echo -- -D warnings
