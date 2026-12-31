#!/usr/bin/env bash
set -euo pipefail

effort=${CLAUDE_EFFORT:?"未设置。请由 Claude Code 启动，或手动指定，例如 CLAUDE_EFFORT=medium"}
case "$effort" in
    low | medium | high | xhigh | max) ;;
    *)
        echo "不支持的 CLAUDE_EFFORT：$effort" >&2
        exit 2
        ;;
esac

echo "Codex reasoning effort: $effort" >&2
exec codex -c "model_reasoning_effort=\"$effort\"" "$@"
