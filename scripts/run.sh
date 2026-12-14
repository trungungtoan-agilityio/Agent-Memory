#!/bin/sh
# Runs this plugin's agent-memory binary, fetching it on first use and again
# when the plugin's version changes (the binary is pinned to it, #32).
# Hooks must never break a Claude Code session: for `hook` it always exits 0.
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/bin/agent-memory"
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) BIN="$BIN.exe" ;; esac
STAMP="$ROOT/bin/.version"
PINNED="$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$ROOT/.claude-plugin/plugin.json" 2>/dev/null | head -n 1)"
if [ ! -x "$BIN" ] || [ "$(cat "$STAMP" 2>/dev/null)" != "$PINNED" ]; then
  "$ROOT/scripts/install.sh" >&2 && printf '%s' "$PINNED" > "$STAMP" || true
fi
if [ ! -x "$BIN" ]; then
  echo "agent-memory: the binary is missing; run $ROOT/scripts/install.sh (or: cargo build --release)" >&2
  [ "$1" = "hook" ] && exit 0
  exit 1
fi
exec "$BIN" "$@"
