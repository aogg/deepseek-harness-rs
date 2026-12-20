#!/usr/bin/env bash
# deepseek-harness-rs e2e UI-flow suite orchestrator.
#
# - Compiles nothing: expects target/release/dsh (build separately with
#   `nice -n 10 cargo build --release -j 2`).
# - Boots the host + mock LLM with an independent gitignored temp home
#   (.dsh/tmp/e2e-data/), runs the API-level flow, then attempts the
#   headed-browser (ego lite) flow with per-step screenshots.
# - Cleans up its own processes; never touches /root/.dsh.
#
# Usage: spikes/e2e/run_all.sh [--mode api|ui|both] [--browser-wait-min N]
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
PIC=/code/www/.dsh/tmp/e2e/pic

mkdir -p "$PIC"

args=()
while [[ $# -gt 0 ]]; do
  args+=("$1"); shift
done

echo "== e2e run_all: mode=${MODE:-both} port=38090 mock=38091 =="
python3 "$HERE/run_e2e.py" --mode "${MODE:-both}" "$@"
rc=$?

# Best-effort cleanup of anything the suite may have left behind.
pkill -f 'release/dsh web --port 38090' 2>/dev/null || true
pkill -f 'mock_llm_server.py --port 38091' 2>/dev/null || true

echo "== screenshots =="
ls -l "$PIC" 2>/dev/null | grep -E 'step|fail' || echo "(no screenshot files)"
exit $rc
