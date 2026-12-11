#!/bin/sh
# Puts the agent-memory binary in bin/: the release asset for this machine,
# else a local build when Rust is installed.
#   AGENT_MEMORY_VERSION=v0.2.0 scripts/install.sh   (default: latest release)
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
REPO="trungungtoan-agilityio/Agent-Memory"
mkdir -p "$ROOT/bin"

os="$(uname -s)"
arch="$(uname -m)"
ext=""
case "$os" in
  Linux) os=linux ;;
  Darwin) os=macos ;;
  MINGW* | MSYS* | CYGWIN*) os=windows; ext=".exe" ;;
  *) os=unknown ;;
esac
case "$arch" in
  x86_64 | amd64) arch=x86_64 ;;
  arm64 | aarch64) arch=aarch64 ;;
esac
asset="agent-memory-$os-$arch$ext"
version="${AGENT_MEMORY_VERSION:-latest}"
if [ "$version" = "latest" ]; then
  url="https://github.com/$REPO/releases/latest/download/$asset"
else
  url="https://github.com/$REPO/releases/download/$version/$asset"
fi
target="$ROOT/bin/agent-memory$ext"
tmp="$target.download.$$"

if command -v curl >/dev/null 2>&1 && curl -fsSL "$url" -o "$tmp" 2>/dev/null; then
  chmod +x "$tmp" && mv -f "$tmp" "$target"
  echo "agent-memory: installed $asset" >&2
  exit 0
fi
rm -f "$tmp"
if command -v cargo >/dev/null 2>&1; then
  echo "agent-memory: no release asset for $os-$arch; building with cargo" >&2
  (cd "$ROOT" && cargo build --release --quiet)
  cp "$ROOT/target/release/agent-memory$ext" "$target"
  exit 0
fi
echo "agent-memory: could not download $url and cargo is not installed" >&2
exit 1
