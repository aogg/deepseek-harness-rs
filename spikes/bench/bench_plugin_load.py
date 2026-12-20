#!/usr/bin/env python3
"""Plugin-loading / boot-composition observation for the web profile.

The Rust port composes the profile's built-in plugin stack inside one boot
path; there is no external hook that isolates plugin registration from the
rest of the boot. This script therefore records the boot's stdout with
monotonic timestamps so the report can state honestly which portions are
externally separable, and measures total boot as the composition envelope.

Usage:
  python3 bench_plugin_load.py --binary ../../target/release/dsh \
      --home .dsh/tmp/bench-data/home-empty --port 38101 \
      --runs 3 --out results/plugin-load.json
"""

from __future__ import annotations

import argparse
import json
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import boot, stop, wait_ready, write_json  # noqa: E402


def timed_boot(binary: str, home: Path, port: int) -> tuple[float, list[dict]]:
    """Start the host with stdout captured line-by-line and time-stamped."""
    env_home = str(home)
    lines: list[dict] = []
    began = time.perf_counter()

    proc = subprocess.Popen(
        [binary, "web", "--port", str(port)],
        env={"DSH_HOME": env_home, "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"},
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )

    def pump() -> None:
        assert proc.stdout is not None
        for raw in iter(proc.stdout.readline, b""):
            lines.append({
                "tMs": round((time.perf_counter() - began) * 1000.0, 1),
                "line": raw.decode("utf-8", "replace").rstrip(),
            })

    reader = threading.Thread(target=pump, daemon=True)
    reader.start()
    # The probe window ends when the server answers 200.
    wait_ready(port)
    boot_ms = (time.perf_counter() - began) * 1000.0
    # Give late stdout a moment, then stop the host.
    time.sleep(0.3)
    proc.send_signal(signal.SIGINT)
    try:
        proc.wait(timeout=20)
    except subprocess.TimeoutExpired:
        proc.send_signal(signal.SIGKILL)
    reader.join(timeout=5)
    return boot_ms, lines


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True)
    parser.add_argument("--home", required=True, type=Path)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()

    runs: list[dict] = []
    for run in range(args.runs):
        boot_ms, lines = timed_boot(args.binary, args.home, args.port)
        runs.append({"run": run + 1, "bootMs": round(boot_ms, 1), "stdout": lines})
        print(f"run {run + 1}: boot {boot_ms:.1f} ms, "
              f"{len(lines)} stdout lines captured")
        for entry in lines:
            print(f"  +{entry['tMs']:>8} ms  {entry['line']}")

    boots = [r["bootMs"] for r in runs]
    write_json(args.out, {
        "home": str(args.home),
        "runs": runs,
        "summary": {
            "bootMs": boots,
            "bootMeanMs": round(sum(boots) / len(boots), 1),
            "stdoutLineCounts": [len(r["stdout"]) for r in runs],
        },
        "note": (
            "Plugin registration/composition runs inside the single boot path; "
            "the Rust port exposes no external hook to isolate it. Boot time is "
            "the upper-bound envelope; stdout carries no per-plugin timing lines."
        ),
    })


if __name__ == "__main__":
    main()
