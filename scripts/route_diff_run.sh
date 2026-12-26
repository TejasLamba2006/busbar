#!/usr/bin/env bash
# Build the current tree, start rs-router and 9router-go on fresh copies of the
# benchmark seed DB (random free ports), run scripts/route_diff.py, stop both.
# Safe to run concurrently: every run gets its own temp dirs and ports.
#
# usage: scripts/route_diff_run.sh [out.md] [path-filter-regex]
#   out.md defaults to a temp file; the filter (python regex on the route path)
#   limits the printed rows, the full report is always written.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:-$(mktemp --suffix=.md)}"
FILTER="${2:-}"
SEED="$HOME/nr-bench/seed/data.sqlite"
GO_BIN="$HOME/nr-bench/go/9router-go-linux-amd64"
[ -f "$SEED" ] || { echo "missing $SEED" >&2; exit 2; }

cargo build -q -p nr-server --manifest-path "$ROOT/Cargo.toml"
RS_BIN="$(cargo metadata --format-version 1 --no-deps --manifest-path "$ROOT/Cargo.toml" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')/debug/rs-router"

free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
TMP="$(mktemp -d)"
RS_PORT="$(free_port)"; GO_PORT="$(free_port)"
for d in rs go; do mkdir -p "$TMP/$d/db"; cp "$SEED" "$TMP/$d/db/data.sqlite"; done
HOST=127.0.0.1 PORT="$RS_PORT" DATA_DIR="$TMP/rs" "$RS_BIN" serve >"$TMP/rs.log" 2>&1 &
RS_PID=$!
HOST=127.0.0.1 PORT="$GO_PORT" DATA_DIR="$TMP/go" "$GO_BIN" >"$TMP/go.log" 2>&1 &
GO_PID=$!
trap 'kill $RS_PID $GO_PID 2>/dev/null; wait 2>/dev/null; rm -rf "$TMP"' EXIT
for _ in $(seq 100); do
  curl -sf "http://127.0.0.1:$RS_PORT/health" >/dev/null && curl -sf "http://127.0.0.1:$GO_PORT/health" >/dev/null && break
  sleep 0.2
done
python3 "$ROOT/scripts/route_diff.py" --rs "http://127.0.0.1:$RS_PORT" --go "http://127.0.0.1:$GO_PORT" --md "$OUT"
if [ -n "$FILTER" ]; then
  python3 - "$OUT" "$FILTER" <<'EOF'
import re, sys
out, pat = sys.argv[1], re.compile(sys.argv[2])
for line in open(out):
    m = re.search(r"`([^`]+)`", line)
    if line.startswith(("#", "**")) or (m and pat.search(m.group(1))):
        print(line, end="")
EOF
fi
echo "report: $OUT"
