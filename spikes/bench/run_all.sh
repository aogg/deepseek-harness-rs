#!/usr/bin/env bash
# Run the full performance baseline suite and summarize.
#
# Prerequisites: target/release/dsh already built (nice -n 10 cargo build --release -j 2).
# All bench data lives under .dsh/tmp/bench-data/ (gitignored).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BENCH="$ROOT/spikes/bench"
DATA="$ROOT/.dsh/tmp/bench-data"
RESULTS="$BENCH/results"
BIN="$ROOT/target/release/dsh"

mkdir -p "$DATA" "$RESULTS"

# Release builds resolve the SPA dist adjacent to the executable; link the
# repo's web/dist there (target/ is gitignored, no source tree changes).
mkdir -p "$ROOT/target/release/web"
ln -sfn "$ROOT/web/dist" "$ROOT/target/release/web/dist"
# Same for the shipped agent presets (release packaging ships config/ beside dsh).
ln -sfn "$ROOT/config" "$ROOT/target/release/config"
command -v python3 >/dev/null || { echo "python3 required" >&2; exit 1; }
[ -x "$BIN" ] || { echo "missing $BIN — build first" >&2; exit 1; }

PORT_BASE=${PORT_BASE:-38080}

echo "== [1/6] generate 500 sessions =="
python3 "$BENCH/gen_sessions.py" --binary "$BIN" --home "$DATA/home-500" \
  --count 500 --port $((PORT_BASE+1))

echo "== [2/6] list bench 500 =="
python3 "$BENCH/bench_list.py" --binary "$BIN" --home "$DATA/home-500" \
  --label 500 --port $((PORT_BASE+2)) --cold-runs 3 --warm-runs 21 \
  --out "$RESULTS/list-500.json"

echo "== [3/6] generate 2000 sessions =="
python3 "$BENCH/gen_sessions.py" --binary "$BIN" --home "$DATA/home-2000" \
  --count 2000 --port $((PORT_BASE+3))

echo "== [4/6] list bench 2000 =="
python3 "$BENCH/bench_list.py" --binary "$BIN" --home "$DATA/home-2000" \
  --label 2000 --port $((PORT_BASE+4)) --cold-runs 3 --warm-runs 21 \
  --out "$RESULTS/list-2000.json"

echo "== [5/6] startup bench (empty / 500 / 2000) =="
python3 "$BENCH/bench_startup.py" --binary "$BIN" --home "$DATA/home-empty" \
  --label empty --runs 5 --port $((PORT_BASE+5)) --out "$RESULTS/startup-empty.json"
python3 "$BENCH/bench_startup.py" --binary "$BIN" --home "$DATA/home-500" \
  --label 500 --runs 5 --port $((PORT_BASE+6)) --out "$RESULTS/startup-500.json"
python3 "$BENCH/bench_startup.py" --binary "$BIN" --home "$DATA/home-2000" \
  --label 2000 --runs 5 --port $((PORT_BASE+7)) --out "$RESULTS/startup-2000.json"

echo "== [6/6] plugin-load observation + model overhead =="
python3 "$BENCH/bench_plugin_load.py" --binary "$BIN" --home "$DATA/home-empty" \
  --port $((PORT_BASE+8)) --runs 3 --out "$RESULTS/plugin-load.json"
python3 "$BENCH/bench_model.py" --binary "$BIN" --home "$DATA/home-model" \
  --port $((PORT_BASE+9)) --mock-port $((PORT_BASE+10)) --runs 5 \
  --out "$RESULTS/model-overhead.json"

echo "== summarize =="
python3 "$BENCH/summarize.py" --results "$RESULTS" \
  --out "$RESULTS/summary.json" --csv "$RESULTS/summary.csv"
echo "results in $RESULTS"
