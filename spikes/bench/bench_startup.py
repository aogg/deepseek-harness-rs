#!/usr/bin/env python3
"""Startup-time benchmark: process start -> web server answers HTTP 200.

Ready is judged by curl-equivalent probing of GET / (the same observable the
task defines). Each run starts a fresh `dsh web` process against the given
DSH_HOME and stops it before the next run.

Usage:
  python3 bench_startup.py --binary ../../target/release/dsh \
      --home .dsh/tmp/bench-data/home-empty --label empty \
      --runs 5 --port 38091 --out results/startup-empty.json
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import boot, hwm_of, rss_of, stop, write_json  # noqa: E402


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True)
    parser.add_argument("--home", required=True, type=Path)
    parser.add_argument("--label", required=True)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--stdout", default=None, type=Path)
    args = parser.parse_args()

    boot_ms: list[float] = []
    ready_probe_ms: list[float] = []
    rss_kbs: list[int] = []
    for run in range(args.runs):
        host = boot(args.binary, args.home, args.port, stdout_path=args.stdout)
        boot_ms.append(round(host.boot_ms, 1))
        ready_probe_ms.append(round(host.ready_ms, 1))  # probe window only
        rss_kbs.append(rss_of(host.proc.pid))
        stop(host)
        print(f"run {run + 1}/{args.runs}: boot {boot_ms[-1]} ms "
              f"(probe {ready_probe_ms[-1]} ms), rss {rss_kbs[-1]} kB")

    ordered = sorted(boot_ms)
    payload = {
        "label": args.label,
        "home": str(args.home),
        "runs": args.runs,
        "bootMs": boot_ms,
        "readyProbeMs": ready_probe_ms,
        "rssAfterReadyKb": rss_kbs,
        "summary": {
            "bootMinMs": min(boot_ms),
            "bootP50Ms": ordered[len(ordered) // 2] if len(ordered) % 2 else
            round((ordered[len(ordered) // 2 - 1] + ordered[len(ordered) // 2]) / 2, 1),
            "bootMaxMs": max(boot_ms),
            "bootMeanMs": round(sum(boot_ms) / len(boot_ms), 1),
            "rssAfterReadyKbMax": max(rss_kbs),
        },
    }
    write_json(args.out, payload)
    print(payload["summary"])


if __name__ == "__main__":
    main()
