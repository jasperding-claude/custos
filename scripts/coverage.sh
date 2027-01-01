#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

export RUSTFLAGS="${RUSTFLAGS:-} -C llvm-args=-runtime-counter-relocation"
export LLVM_PROFILE_FILE_NAME="custos-%p-%c%m.profraw"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}/coverage"
mkdir -p "$CARGO_TARGET_DIR"
cargo llvm-cov --workspace --locked --no-fail-fast --failure-mode all --lcov \
    --output-path "$CARGO_TARGET_DIR/lcov.info" 2>&1 | tee "$CARGO_TARGET_DIR/test.log"
if [ -n "${CI:-}" ] && grep -q '^SKIPPED' "$CARGO_TARGET_DIR/test.log"; then
    echo "MySQL tests were skipped" >&2
    exit 1
fi
node scripts/check-coverage.mjs backend "$CARGO_TARGET_DIR/lcov.info" "${BASE_SHA:-}"
