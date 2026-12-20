#!/usr/bin/env python3
"""Session-list speed benchmark: cold read vs warm read, plus RSS.

Cold read  = first session.list after a fresh process start (no projection
             cache in memory yet).
Warm read  = subsequent session.list calls in the same process (projection
             cache / snapshots warm).

Timing is client-observed HTTP latency of POST /api/session.list, measured
around the whole request (connection per request, like the web client does).

Usage:
  python3 bench_list.py --binary ../../target/release/dsh \
      --home .dsh/tmp/bench-data/home-500 --label 500 \
      --cold-runs 3 --warm-runs 21 --out results/list-500.json
"""

from __future__ import annotations

import argparse
import json
import statistics
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import (boot, hwm_of, list_sessions, p50, p95, rss_of, stop,  # noqa: E402
                    write_json)


def bench_home(binary: str, home: Path, port: int, cold_samples: int,
               warm_samples: int, stdout_path: Path | None) -> dict:
    host = boot(binary, home, port, stdout_path=stdout_path)
    result: dict = {"bootMs": round(host.boot_ms, 1)}
    try:
        # Startup-stable RSS: a few samples shortly after ready.
        time.sleep(0.5)
        rss_stable = [rss_of(host.proc.pid) for _ in range(3)]
        result["rssStableKb"] = rss_stable

        cold_ms: list[float] = []
        warm_ms: list[float] = []
        items_seen = 0
        for run in range(cold_samples):
            began = time.perf_counter()
            items = list_sessions(host.port)
            cold_ms.append((time.perf_counter() - began) * 1000.0)
            items_seen = len(items)
            if run == 0:
                result["rssAfterColdKb"] = rss_of(host.proc.pid)
            # Interleave warm samples after the first cold read of this boot.
            for _ in range(warm_samples // cold_samples):
                began = time.perf_counter()
                list_sessions(host.port)
                warm_ms.append((time.perf_counter() - began) * 1000.0)
        result.update({
            "coldMs": [round(v, 2) for v in cold_ms],
            "warmMs": [round(v, 2) for v in warm_ms],
            "itemsSeen": items_seen,
            "rssPeakKb": hwm_of(host.proc.pid),
        })
    finally:
        stop(host)
    return result


def summarize(result: dict) -> dict:
    cold = result["coldMs"]
    warm = result["warmMs"]
    return {
        "bootMs": result["bootMs"],
        "coldP50Ms": round(p50(cold), 2),
        "coldP95Ms": round(p95(cold), 2),
        "coldMinMs": round(min(cold), 2),
        "coldMaxMs": round(max(cold), 2),
        "warmP50Ms": round(p50(warm), 2),
        "warmP95Ms": round(p95(warm), 2),
        "warmMinMs": round(min(warm), 2),
        "warmMaxMs": round(max(warm), 2),
        "rssStableKb": max(result["rssStableKb"]),
        "rssAfterColdKb": result.get("rssAfterColdKb"),
        "rssPeakKb": result["rssPeakKb"],
        "itemsSeen": result["itemsSeen"],
        "coldRuns": len(cold),
        "warmRuns": len(warm),
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True)
    parser.add_argument("--home", required=True, type=Path)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--label", required=True)
    parser.add_argument("--cold-runs", type=int, default=3)
    parser.add_argument("--warm-runs", type=int, default=21)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--stdout", default=None, type=Path)
    args = parser.parse_args()

    result = bench_home(args.binary, args.home, args.port, args.cold_runs,
                        args.warm_runs, args.stdout)
    payload = {
        "label": args.label,
        "home": str(args.home),
        "expectedSessions": json.loads(
            (args.home.parent / f"gen-{args.label}.json").read_text()
        )["onDisk"] if (args.home.parent / f"gen-{args.label}.json").exists() else None,
        "raw": result,
        "summary": summarize(result),
    }
    write_json(args.out, payload)
    print(json.dumps(payload["summary"], indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
