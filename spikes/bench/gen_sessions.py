#!/usr/bin/env python3
"""Generate synthetic session data for the list-speed benchmark.

Drives the real release binary over its HTTP API: boots `dsh web` against a
bench-only DSH_HOME, calls session.create (+ session.rename for a title
event), and shuts the host down between batches so the live-session set (and
host RSS) never grows with the corpus.

All data lands under <home> = the project's gitignored .dsh/tmp/bench-data/.
Real user data under /root/.dsh is never read or written.

Usage:
  python3 gen_sessions.py --binary ../../target/release/dsh \
      --home .dsh/tmp/bench-data/home-500 --count 500 --port 38081
"""

from __future__ import annotations

import argparse
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import time

from common import (boot, count_on_disk_sessions, list_sessions, rpc,  # noqa: E402
                    stop, wait_api_ready, write_json)

BATCH = 200          # sessions per boot; restarts keep host RSS bounded
CONCURRENCY = 4      # parallel session.create calls per batch


def create_batch(host, index_range, cwd: str) -> tuple[int, float]:
    created = 0
    began = time.perf_counter()

    def one(index: int) -> None:
        nonlocal created
        value = rpc(host.port, "session.create", {"cwd": cwd})
        session_id = value.get("sessionId")
        if not session_id:
            raise RuntimeError(f"session.create returned no id: {value!r}")
        rpc(host.port, "session.rename",
            {"sessionId": session_id, "title": f"bench session {index:05d}"})
        created += 1

    with ThreadPoolExecutor(max_workers=CONCURRENCY) as pool:
        list(pool.map(one, index_range))
    return created, (time.perf_counter() - began) * 1000.0


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True)
    parser.add_argument("--home", required=True, type=Path)
    parser.add_argument("--count", type=int, required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--stdout", default=None, type=Path)
    parser.add_argument("--cwd", default="/tmp/bench-workspace")
    args = parser.parse_args()

    home: Path = args.home
    if (home / "sessions").is_dir() and count_on_disk_sessions(home) >= args.count:
        on_disk = count_on_disk_sessions(home)
        print(f"already generated: {on_disk} sessions on disk; nothing to do")
        write_json(home.parent / f"gen-{args.count}.json",
                   {"count": args.count, "onDisk": on_disk, "reused": True})
        return

    home.mkdir(parents=True, exist_ok=True)
    print(f"generating {args.count} sessions into {home} "
          f"(batches of {BATCH}, concurrency {CONCURRENCY})")
    # Resume from whatever a previous partial run already flushed.
    total_created = min(args.count, count_on_disk_sessions(home))
    if total_created:
        print(f"resuming: {total_created} sessions already on disk")
    rounds = 0
    generate_ms = 0.0
    while total_created < args.count:
        target = min(BATCH, args.count - total_created)
        host = boot(args.binary, home, args.port, stdout_path=args.stdout)
        wait_api_ready(host.port)
        # Sanity: cold sessions from previous rounds are visible via list.
        known = len(list_sessions(host.port))
        indexes = range(total_created, total_created + target)
        created, batch_ms = create_batch(host, indexes, args.cwd)
        generate_ms += batch_ms
        total_created += created
        # Write-behind batches durable writes; wait until every session of
        # this round has its log on disk before stopping the host.
        flush_deadline = time.monotonic() + 60.0
        while count_on_disk_sessions(home) < total_created:
            if time.monotonic() > flush_deadline:
                raise RuntimeError(
                    f"flush timeout: on-disk {count_on_disk_sessions(home)} "
                    f"< created {total_created}")
            time.sleep(0.5)
        rounds += 1
        stop(host)
        on_disk = count_on_disk_sessions(home)
        print(f"round {rounds}: created {created} in {batch_ms:.0f} ms; "
              f"visible-before {known}; flushed on-disk {on_disk}")

    on_disk = count_on_disk_sessions(home)
    write_json(home.parent / f"gen-{args.count}.json", {
        "count": args.count,
        "onDisk": on_disk,
        "rounds": rounds,
        "generateMs": round(generate_ms, 1),
        "home": str(home),
    })
    print(f"done: {on_disk} session dirs on disk in {generate_ms:.0f} ms of API time")


if __name__ == "__main__":
    main()
