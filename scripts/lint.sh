#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
git ls-files -z '*.sh' | xargs -0 shellcheck
actionlint
node --test scripts/*.test.mjs
node scripts/check-comments.mjs
cargo fmt --all --check
pnpm --dir web lint
pnpm --dir web format:check
