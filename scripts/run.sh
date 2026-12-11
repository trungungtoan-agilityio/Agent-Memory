#!/bin/sh
# Runs this plugin's agent-memory binary, fetching it on first use.
# Hooks must never break a Claude Code session: for `hook` it always exits 0.
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/bin/agent-memory"
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) BIN="$BIN.exe" ;; esac
if [ ! -x "$BIN" ]; then
  "$ROOT/scripts/install.sh" >&2 || true
fi
if [ ! -x "$BIN" ]; then
  echo "agent-memory: the binary is missing; run $ROOT/scripts/install.sh (or: cargo build --release)" >&2
  [ "$1" = "hook" ] && exit 0
  exit 1
fi
exec "$BIN" "$@"
