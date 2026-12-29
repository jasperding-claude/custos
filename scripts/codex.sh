#!/usr/bin/env bash
# 启动 Codex，推理深度跟随 Claude。Claude Code 在其子进程中设置 CLAUDE_EFFORT。
# 用法与 codex 相同，例如：scripts/codex.sh exec -s workspace-write - < prompt.txt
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
