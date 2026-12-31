#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

pnpm --dir web install --frozen-lockfile
./scripts/lint.sh
cargo-deny --locked check
pnpm --dir web audit
pnpm --dir web typecheck
pnpm --dir web coverage
node scripts/check-coverage.mjs frontend web/coverage/lcov.info
pnpm --dir web build
cargo clippy --workspace --all-targets --locked -- -D warnings
./scripts/coverage.sh
