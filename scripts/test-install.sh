#!/bin/sh
# Checks scripts/install.sh against a local fake release (#32): a matching
# checksum installs, a wrong one or a missing SHA256SUMS never does.
set -eu
HERE="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'kill $server 2>/dev/null || true; rm -rf "$work"' EXIT
mkdir -p "$work/plugin/scripts" "$work/plugin/.claude-plugin" "$work/rel/v9.9.9" "$work/rel/v9.9.8" "$work/nocargo"
cp "$HERE/scripts/install.sh" "$work/plugin/scripts/"
printf '{ "name": "agent-memory", "version": "9.9.9" }\n' > "$work/plugin/.claude-plugin/plugin.json"
case "$(uname -s)" in Linux) os=linux ;; Darwin) os=macos ;; *) echo "skip: $(uname -s)"; exit 0 ;; esac
case "$(uname -m)" in x86_64 | amd64) arch=x86_64 ;; *) arch=aarch64 ;; esac
asset="agent-memory-$os-$arch"
printf '#!/bin/sh\necho fake agent-memory\n' > "$work/rel/v9.9.9/$asset"
(cd "$work/rel/v9.9.9" && { sha256sum "$asset" 2>/dev/null || shasum -a 256 "$asset"; } > SHA256SUMS)
printf '#!/bin/sh\necho tampered\n' > "$work/rel/v9.9.8/$asset"
echo "0000000000000000000000000000000000000000000000000000000000000000  $asset" > "$work/rel/v9.9.8/SHA256SUMS"
port=$((20000 + $$ % 20000))
node -e "require('http').createServer((q,s)=>{const f=require('path').join(process.argv[1],decodeURIComponent(q.url));require('fs').readFile(f,(e,d)=>{if(e){s.statusCode=404;s.end()}else s.end(d)})}).listen($port)" "$work/rel" &
server=$!
sleep 1
export AGENT_MEMORY_RELEASES_URL="http://127.0.0.1:$port"
# no cargo on PATH: a refused download must fail, not build
for t in sh curl awk sed head cut sha256sum shasum chmod mv rm mkdir cat uname dirname; do
  p="$(command -v "$t" 2>/dev/null)" && ln -s "$p" "$work/nocargo/$t"
done
run() { PATH="$work/nocargo" AGENT_MEMORY_VERSION="$1" sh "$work/plugin/scripts/install.sh"; }
rm -f "$work/plugin/bin/agent-memory"
run "" && [ "$("$work/plugin/bin/agent-memory")" = "fake agent-memory" ] || { echo "FAIL: pinned version with a good checksum"; exit 1; }
rm -f "$work/plugin/bin/agent-memory"
if run v9.9.8 2>/dev/null; then echo "FAIL: wrong checksum was installed"; exit 1; fi
[ ! -e "$work/plugin/bin/agent-memory" ] || { echo "FAIL: tampered binary left behind"; exit 1; }
rm "$work/rel/v9.9.9/SHA256SUMS"
if run v9.9.9 2>/dev/null; then echo "FAIL: installed without SHA256SUMS"; exit 1; fi
echo "install.sh: pinned + verified OK"
