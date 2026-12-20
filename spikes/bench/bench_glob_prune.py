#!/usr/bin/env python3
"""Targeted measurement for glob traversal pruning (third-step item 3.1).

The bench suite (startup/list/model) does not cover the glob tool, so this
script isolates the ripgrep stage the tool spawns, before vs after traversal
pruning, on a synthetic corpus with a large junk subtree and a small src/
prefix. Result-set identity is asserted on the tool-filtered level.

Usage: python3 spikes/bench/bench_glob_prune.py [--runs N] [--out FILE]
"""
import argparse
import json
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
CORPUS = REPO / ".dsh/tmp/bench-data/glob-prune"
JUNK_DIRS = 240
JUNK_FILES = 150

VCS_GLOBS = []
for name in [".git", ".svn", ".hg", ".bzr", ".jj", ".sl"]:
    VCS_GLOBS += [f"--glob=!**/{name}", f"--glob=!**/{name}/**"]

BASELINE = ["--files", "--sort=modified", "--no-require-git", "--hidden", "--no-ignore"] + VCS_GLOBS
PRUNED = BASELINE + ["--glob=!**", "--glob={src}/", "--glob={src}/**"]


def find_rg() -> str:
    import os

    for directory in os.environ.get("PATH", "").split(os.pathsep):
        candidate = Path(directory) / "rg"
        if candidate.is_file():
            return str(candidate)
    vendored = Path(
        "/usr/local/lib/node_modules/@deepseek-ai/dsh/node_modules/@vscode/ripgrep-linux-x64/bin/rg"
    )
    if vendored.is_file():
        return str(vendored)
    raise SystemExit("rg not found on PATH or at the vendored DSH location")


def build_corpus() -> None:
    if CORPUS.exists():
        shutil.rmtree(CORPUS)
    src = CORPUS / "src"
    src.mkdir(parents=True)
    for index in range(40):
        (src / f"file{index}.ts").write_text("x\n")
    (CORPUS / "src/nested").mkdir()
    (CORPUS / "src/nested/deep.ts").write_text("x\n")
    for junk in range(JUNK_DIRS):
        directory = CORPUS / f"junk{junk:03d}/deep/deeper"
        directory.mkdir(parents=True)
        for file in range(JUNK_FILES):
            (directory / f"f{file:03d}.txt").write_text("x\n")
        (directory / "match.ts").write_text("x\n")


def time_argv(rg: str, argv: list[str], runs: int) -> tuple[list[float], int]:
    samples = []
    lines = 0
    for _ in range(runs):
        started = time.perf_counter()
        done = subprocess.run(
            [rg, "--no-config"] + argv, cwd=CORPUS, capture_output=True, text=True, check=True
        )
        samples.append((time.perf_counter() - started) * 1000.0)
        lines = len([line for line in done.stdout.splitlines() if line.strip()])
    return samples, lines


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--runs", type=int, default=10)
    parser.add_argument("--out", default=str(REPO / "spikes/bench/results/glob-prune.json"))
    args = parser.parse_args()

    rg = find_rg()
    build_corpus()
    total_files = JUNK_DIRS * (JUNK_FILES + 1) + 41

    baseline, baseline_lines = time_argv(rg, BASELINE, args.runs)
    pruned, pruned_lines = time_argv(rg, PRUNED, args.runs)

    # Tool-level equivalence: the post-filter keeps only src/*.ts; both
    # traversals must yield the identical filtered set.
    keep = lambda text: sorted(
        line for line in text.splitlines() if line.startswith("src/") and line.endswith(".ts")
        and "/" not in line[4:]
    )
    old = subprocess.run([rg, "--no-config"] + BASELINE, cwd=CORPUS, capture_output=True, text=True, check=True).stdout
    new = subprocess.run([rg, "--no-config"] + PRUNED, cwd=CORPUS, capture_output=True, text=True, check=True).stdout
    identical = keep(old) == keep(new)

    result = {
        "corpus": {
            "junkDirs": JUNK_DIRS,
            "junkFilesPerDir": JUNK_FILES,
            "srcTsFiles": 41,
            "totalFiles": total_files,
        },
        "runs": args.runs,
        "baselineMs": {
            "min": round(min(baseline), 2),
            "p50": round(statistics.median(baseline), 2),
            "mean": round(statistics.mean(baseline), 2),
            "emittedLines": baseline_lines,
        },
        "prunedMs": {
            "min": round(min(pruned), 2),
            "p50": round(statistics.median(pruned), 2),
            "mean": round(statistics.mean(pruned), 2),
            "emittedLines": pruned_lines,
        },
        "filteredSetsIdentical": identical,
    }
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out).write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result, indent=2))
    speedup = result["baselineMs"]["p50"] / result["prunedMs"]["p50"]
    print(f"\npruned traversal P50 speedup: {speedup:.1f}x")
    if not identical:
        print("FAIL: filtered result sets differ", file=sys.stderr)
        raise SystemExit(1)


if __name__ == "__main__":
    main()
