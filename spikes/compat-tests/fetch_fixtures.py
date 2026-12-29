"""Resolve the official compatibility fixtures.

The fixture tree (128 files, provenance recorded in `provenance.json`) moved
with the JavaScript assets to `deepseek-harness-rs-js/tests/compat-fixtures`.
This script no longer copies from a hard-coded local path; it only verifies
that a usable fixture directory can be resolved.

Resolution order:
  1. `DSH_COMPAT_FIXTURES_DIR`
  2. `$DSH_JS_DIR/tests/compat-fixtures`
"""
from __future__ import annotations

import os
import sys
from pathlib import Path


def resolve_fixtures() -> Path:
    override = os.environ.get("DSH_COMPAT_FIXTURES_DIR")
    if override:
        return Path(override)
    js_dir = os.environ.get("DSH_JS_DIR")
    if js_dir:
        return Path(js_dir) / "tests" / "compat-fixtures"
    raise SystemExit(
        "缺少兼容性测试 fixtures：请设置 DSH_COMPAT_FIXTURES_DIR，或把 DSH_JS_DIR 指向 deepseek-harness-rs-js"
    )


def main() -> int:
    fixtures = resolve_fixtures()
    if not (fixtures / "provenance.json").is_file():
        raise SystemExit(f"fixtures 目录无效（缺少 provenance.json）: {fixtures}")
    print(f"fixtures: {fixtures}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
