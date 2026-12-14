#!/bin/sh
# Puts the agent-memory binary in bin/: the release asset for this machine,
# checked against the release's SHA256SUMS, else a local build when Rust is
# installed. The version is pinned to the plugin's (.claude-plugin/plugin.json),
# so every machine runs the same build until the plugin itself is updated (#32).
#   AGENT_MEMORY_VERSION=v0.2.0 scripts/install.sh   another release
#   AGENT_MEMORY_VERSION=source scripts/install.sh   build from these sources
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
target="$ROOT/bin/agent-memory$ext"

pinned="$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$ROOT/.claude-plugin/plugin.json" 2>/dev/null | head -n 1)"
version="${AGENT_MEMORY_VERSION:-}"
[ -z "$version" ] && [ -n "$pinned" ] && version="v$pinned"
[ -z "$version" ] && version="source"

build() {
  if command -v cargo >/dev/null 2>&1; then
    echo "agent-memory: building from source with cargo" >&2
    (cd "$ROOT" && cargo build --release --quiet)
    cp "$ROOT/target/release/agent-memory$ext" "$target"
    exit 0
  fi
  echo "agent-memory: $1, and cargo is not installed to build it" >&2
  exit 1
}

[ "$version" = "source" ] && build "building from source was asked for"

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d' ' -f1
  else return 1
  fi
}

base="${AGENT_MEMORY_RELEASES_URL:-https://github.com/$REPO/releases/download}/$version"
tmp="$target.download.$$"
sums="$tmp.sums"
trap 'rm -f "$tmp" "$sums"' EXIT
command -v curl >/dev/null 2>&1 || build "curl is not installed"
curl -fsSL "$base/$asset" -o "$tmp" 2>/dev/null || build "no release asset $asset for $version"
curl -fsSL "$base/SHA256SUMS" -o "$sums" 2>/dev/null || build "release $version has no SHA256SUMS: not trusting the download"
want="$(awk -v a="$asset" '$2 == a || $2 == "*"a { print $1 }' "$sums" | head -n 1)"
got="$(sha256 "$tmp" || true)"
if [ -z "$want" ] || [ -z "$got" ] || [ "$want" != "$got" ]; then
  build "checksum of $asset does not match SHA256SUMS of $version (or cannot be computed)"
fi
chmod +x "$tmp" && mv -f "$tmp" "$target"
echo "agent-memory: installed $asset $version (sha256 verified)" >&2
