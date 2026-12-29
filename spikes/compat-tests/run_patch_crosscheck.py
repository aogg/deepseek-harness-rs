#!/usr/bin/env python3
"""6.2 cross-check: Rust compose_entries vs the OFFICIAL TS applyEntryPatches.

Drives both implementations over identical patch-layer cases and diffs the
composed entry lists byte-for-byte:

- Rust    : spikes/compat-tests/target/debug/patch_compose
            (stdin {"layers": [...]} -> stdout entries JSON; this is the
            exact `dsh_app_boot::compose_entries` call `boot()` makes)
- Official: the installed npm @deepseek-ai/cordis-plugin-include 1.0.9
            (shipped inside the official dsh 0.2.0-rc.2 release), invoked
            via node: applyEntryPatches([], layers.flat())

Input parsing: the fixture YAML is converted to JSON ONCE with js-yaml plus
a minimal replica of the official `!!js` scalar type ("!!js expr" ->
{"__jsExpr": "expr"}), so both implementations consume identical input. The
official boot parses patch files through the same package's js-yaml dialect
(parseEntryYaml), so the replica is faithful for every tag the official
bundles actually use.

Cases layer REAL official patch fixtures in official orders.
Writes the matrix to .dsh/tmp/compat-data/patch-crosscheck.json.
stdlib only.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
def _fixtures_dir():
    override = os.environ.get("DSH_COMPAT_FIXTURES_DIR")
    if override:
        return Path(override)
    js_dir = os.environ.get("DSH_JS_DIR")
    if js_dir:
        candidate = Path(js_dir) / "tests" / "compat-fixtures"
        if candidate.is_dir():
            return candidate
    raise SystemExit("缺少兼容性测试 fixtures：请设置 DSH_COMPAT_FIXTURES_DIR，或把 DSH_JS_DIR 指向 deepseek-harness-rs-js（tests/compat-fixtures）")


FIXTURES = _fixtures_dir()
DATA = HERE.parent.parent / ".dsh" / "tmp" / "compat-data"
RUST_BIN = HERE / "target" / "debug" / "patch_compose"
INCLUDE_LIB = Path(
    "/usr/local/lib/node_modules/@deepseek-ai/dsh/node_modules/"
    "@deepseek-ai/cordis-plugin-include/lib/index.js"
)
JS_YAML = "/usr/local/lib/node_modules/@deepseek-ai/dsh/node_modules/js-yaml"

PARSE_SCRIPT = f"""
const yaml = require('{JS_YAML}');
const fs = require('fs');
// Minimal replica of the official include loader's `!!js` scalar type
// (tag:yaml.org,2002:js, string scalar -> {{__jsExpr: string}}).
const jsType = new yaml.Type('tag:yaml.org,2002:js', {{
  kind: 'scalar',
  resolve: () => true,
  construct: (data) => ({{ __jsExpr: data }}),
}});
const schema = yaml.DEFAULT_SCHEMA.extend([jsType]);
process.stdout.write(JSON.stringify(yaml.load(fs.readFileSync(process.argv[1], 'utf8'), {{ schema }})));
"""

APPLY_SCRIPT = f"""
const mod = await import('file://{INCLUDE_LIB}');
const layers = JSON.parse(process.argv[1]);
const entries = mod.applyEntryPatches([], layers.flat(), () => {{}});
process.stdout.write(JSON.stringify(entries));
"""


def parse_patch(path):
    out = subprocess.run(
        ["node", "-e", PARSE_SCRIPT, str(path)],
        capture_output=True, text=True, check=True,
    ).stdout
    parsed = json.loads(out)
    if not isinstance(parsed, list):
        raise SystemExit(f"{path}: official patch fixtures must be top-level arrays")
    return parsed


def official_compose(layer):
    out = subprocess.run(
        ["node", "--input-type=module", "-e", APPLY_SCRIPT, json.dumps(layer)],
        capture_output=True, text=True, check=True,
    ).stdout
    return json.loads(out)


def rust_compose(layer):
    out = subprocess.run(
        [str(RUST_BIN)],
        input=json.dumps({"layers": layer}),
        capture_output=True, text=True, check=True,
    ).stdout
    return json.loads(out)


def build_cases():
    def patch(rel):
        return parse_patch(FIXTURES / rel)

    base = patch("official-repo/patches/alpha4-base.cordis.patch.yml")
    web_app = patch("official-repo/patches/alpha4-web-app.cordis.patch.yml")
    headless = patch("official-repo/patches/alpha4-headless.cordis.patch.yml")
    feishu = patch("official-repo/patches/alpha4-feishu.cordis.patch.yml")
    auto_review = patch("official-repo/patches/alpha4-auto-review.cordis.patch.yml")
    session_search = patch("official-repo/patches/alpha4-session-search.cordis.patch.yml")
    schedule = patch("official-npm/patches/schedule-bundle.cordis.patch.yml")
    user = [
        {"id": "feishu", "enabled": False},
        {"id": "plugin-manager", "disabled": False, "config": {"reopened": True}},
    ]
    return {
        "base": [base],
        "base+web-app (official web profile chain)": [base, web_app],
        "base+headless (official headless profile chain)": [base, headless],
        "base+feishu": [base, feishu],
        "base+web-app+feishu+auto-review+session-search+user": [
            base, web_app, feishu, auto_review, session_search, user,
        ],
        "npm-schedule-bundle (0.2.0-rc.2 release bundle)": [schedule],
    }


def summarize(entries):
    return {
        "rows": len(entries),
        "ids": [entry.get("id") for entry in entries if isinstance(entry, dict)],
    }


def main():
    if not RUST_BIN.exists():
        raise SystemExit(
            f"missing {RUST_BIN}; run: cargo build --manifest-path "
            "spikes/compat-tests/Cargo.toml --bin patch_compose"
        )
    results = {}
    mismatches = 0
    cases = build_cases()
    for label, layer in cases.items():
        official = official_compose(layer)
        rust = rust_compose(layer)
        identical = official == rust
        if not identical:
            mismatches += 1
        results[label] = {
            "identical": identical,
            "official": summarize(official),
            "rust": summarize(rust),
        }
        state = "OK " if identical else "DIFF"
        print(f"[{state}] {label}: official={results[label]['official']['rows']} rows, "
              f"rust={results[label]['rust']['rows']} rows, "
              f"ids_match={results[label]['official']['ids'] == results[label]['rust']['ids']}")
    DATA.mkdir(parents=True, exist_ok=True)
    (DATA / "patch-crosscheck.json").write_text(json.dumps(results, indent=2) + "\n")
    print(f"{len(cases) - mismatches}/{len(cases)} cases byte-identical; "
          f"details -> {DATA / 'patch-crosscheck.json'}")
    if mismatches:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
