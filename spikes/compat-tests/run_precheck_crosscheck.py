#!/usr/bin/env python3
"""6.3 cross-check: Rust preflight range evaluation vs the OFFICIAL semver.

For every (runtime, range) pair the matrix exercises, compute ground truth
with the exact `semver` package the official checker uses (semver 7.8.5 from
the official dsh 0.2.0-rc.2 install, `satisfies(v, r, {includePrerelease:
true})`) and compare against the Rust `precheck_dump` decision
(dsh_app_boot::plugin_compatibility::satisfies_range).

Range families (official spec rows + npm-grammar corners):
  - supported forms: * ^ ~ >= < hyphen x-range || prerelease exact
  - fail-closed forms: broken '' ' ' workspace: file: npm:
Writes .dsh/tmp/compat-data/precheck-crosscheck.json.
stdlib only.
"""
from __future__ import annotations

import json
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
DATA = HERE.parent.parent / ".dsh" / "tmp" / "compat-data"
RUST_BIN = HERE / "target" / "debug" / "precheck_dump"
SEMVER = "/usr/local/lib/node_modules/@deepseek-ai/dsh/node_modules/semver"

RUNTIMES = [
    "0.1.3-alpha.38",   # the Rust workspace version
    "0.2.0-rc.2",       # the installed official release
    "0.2.3-alpha.4",    # the port-target tag
]
RANGES = [
    "*", "^0.1.0", "~0.1.0", ">=0.1.0 <0.2.0", "0.1.x", "0.1.0 - 0.1.9",
    "^0.2.0 || ^0.1.0", ">=*",
    "^0.2.0", ">=0.1.7", "<0.1.0", "0.2.0", "=0.2.0", "!=0.2.0", ">0.2.0-rc.1",
    "broken", "", " ", "workspace:>=0.2.0", "workspace:^", "workspace:~",
    "workspace:*", "file:../dsh", "npm:dsh@*",
    ">=0.1.0 <=0.2.0 || 0.1.5", "1.2", "v0.2.0", "= 0.2.0 0.2.1",
]

GROUND_TRUTH_SCRIPT = f"""
const semver = require('{SEMVER}');
// The official checker wraps the raw semver call: an empty (or whitespace)
// range is recorded as unmet before semver sees it, and semver itself
// returns false (never throws) for ranges outside npm grammar.
const satisfies = (runtime, range) =>
  String(range).trim() !== '' && semver.satisfies(runtime, range, {{ includePrerelease: true }});
const cases = JSON.parse(process.argv[1]);
const out = {{}};
for (const [runtime, range] of cases) {{
  const key = runtime + '|' + range;
  let value;
  try {{ value = satisfies(runtime, range); }}
  catch (error) {{ value = 'THREW: ' + error.message; }}
  out[key] = value;
}}
process.stdout.write(JSON.stringify(out));
"""


def official_truth(pairs):
    out = subprocess.run(
        ["node", "-e", GROUND_TRUTH_SCRIPT, json.dumps(pairs)],
        capture_output=True, text=True, check=True,
    ).stdout
    return json.loads(out)


def rust_satisfies(runtime, range_text):
    """Rust satisfies_range through the precheck surface: an engines.dsh-only
    manifest isolates the range decision."""
    manifest = {
        "name": "@compat/probe", "version": "1.0.0",
        "engines": {"dsh": range_text},
    }
    out = subprocess.run(
        [str(RUST_BIN)],
        input=json.dumps({"runtime": runtime, "manifest": manifest}),
        capture_output=True, text=True, check=True,
    ).stdout
    return json.loads(out)


def main():
    if not RUST_BIN.exists():
        raise SystemExit(
            f"missing {RUST_BIN}; run: cargo build --manifest-path "
            "spikes/compat-tests/Cargo.toml --bin precheck_dump"
        )
    pairs = [[runtime, range_text] for runtime in RUNTIMES for range_text in RANGES]
    truth = official_truth(pairs)
    mismatches = []
    rows = []
    for runtime, range_text in pairs:
        key = f"{runtime}|{range_text}"
        expected_pass = truth[key] is True
        answer = rust_satisfies(runtime, range_text)
        decision = answer.get("decision")
        if decision == "pass":
            agreed = expected_pass
        elif decision == "reject" and answer.get("requirements", {}).get("engines.dsh") == range_text:
            agreed = not expected_pass
        else:
            agreed = False
        rows.append({
            "runtime": runtime, "range": range_text,
            "official": truth[key], "rust_decision": decision,
            "rust_error": answer.get("error"),
            "agreed": agreed,
        })
        if not agreed:
            mismatches.append(rows[-1])
        state = "OK " if agreed else "DIFF"
        official_text = truth[key] if truth[key] is not True and truth[key] is not False else ("pass" if truth[key] else "unmet")
        print(f"[{state}] runtime={runtime} range={range_text!r}: official={official_text} rust={decision}")
    DATA.mkdir(parents=True, exist_ok=True)
    (DATA / "precheck-crosscheck.json").write_text(json.dumps({
        "semver_source": SEMVER,
        "pairs_checked": len(rows),
        "mismatches": mismatches,
        "rows": rows,
    }, indent=2) + "\n")
    print(f"{len(rows) - len(mismatches)}/{len(rows)} pairs agree with official semver 7.8.5; "
          f"details -> {DATA / 'precheck-crosscheck.json'}")
    if mismatches:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
