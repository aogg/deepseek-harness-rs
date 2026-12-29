#!/usr/bin/env python3
"""Aggregate the per-metric result JSONs into one summary (json + csv)."""

from __future__ import annotations

import argparse
import csv
import json
from pathlib import Path


def load(path: Path) -> dict:
    if path.exists():
        return json.loads(path.read_text())
    return {}


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--results", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--csv", required=True, type=Path)
    args = parser.parse_args()

    r = args.results
    startup = {label: load(r / f"startup-{label}.json")
               for label in ("empty", "500", "2000")}
    lists = {label: load(r / f"list-{label}.json") for label in ("500", "2000")}
    plugins = load(r / "plugin-load.json")
    model = load(r / "model-overhead.json")

    summary: dict = {"startup": {}, "list": {}, "memory": {}, "pluginLoad": {},
                     "modelOverhead": {}}

    for label, payload in startup.items():
        if payload:
            summary["startup"][label] = payload["summary"]

    for label, payload in lists.items():
        if payload:
            summary["list"][label] = {
                key: payload["summary"][key]
                for key in ("coldP50Ms", "coldP95Ms", "warmP50Ms", "warmP95Ms",
                            "itemsSeen", "coldRuns", "warmRuns")
            }
            summary["memory"][f"list-{label}"] = {
                "rssStableKb": payload["summary"]["rssStableKb"],
                "rssAfterColdKb": payload["summary"].get("rssAfterColdKb"),
                "rssPeakKb": payload["summary"]["rssPeakKb"],
            }

    if plugins:
        summary["pluginLoad"] = plugins["summary"]
        summary["pluginLoad"]["note"] = plugins.get("note")

    if model:
        summary["modelOverhead"] = model["summary"]

    args.out.write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")

    rows: list[tuple] = []
    for label, s in summary["startup"].items():
        rows.append(("startup", label, "bootP50Ms", s["bootP50Ms"]))
        rows.append(("startup", label, "bootMinMs", s["bootMinMs"]))
        rows.append(("startup", label, "bootMaxMs", s["bootMaxMs"]))
    for label, s in summary["list"].items():
        for key in ("coldP50Ms", "coldP95Ms", "warmP50Ms", "warmP95Ms"):
            rows.append(("list", label, key, s[key]))
    for label, s in summary["memory"].items():
        for key, value in s.items():
            rows.append(("memory", label, str(key), value))
    for key, value in summary["pluginLoad"].items():
        if key != "note":
            rows.append(("pluginLoad", "web-profile", str(key), value))
    for key, value in summary["modelOverhead"].items():
        rows.append(("modelOverhead", "mock-sse", str(key), value))

    with args.csv.open("w", newline="") as handle:
        writer = csv.writer(handle)
        writer.writerow(["metric", "variant", "field", "value"])
        writer.writerows(rows)
    print(f"wrote {args.out} and {args.csv}")


if __name__ == "__main__":
    main()
