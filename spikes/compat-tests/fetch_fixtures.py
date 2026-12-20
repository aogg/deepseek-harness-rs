#!/usr/bin/env python3
"""Copy the official fixtures used by the step-6 compatibility matrix into
spikes/compat-tests/fixtures/, recording provenance for every file.

Sources (both read-only):
- /code/www/tmp/dsh-verify/dsh-v0.2.3-alpha.4   (official tag worktree, port target)
- /code/www/tmp/dsh-verify/deepseek-harness     (official main clone, 0.3.0-rc.4)
- /usr/local/lib/node_modules/@deepseek-ai/dsh  (official npm install, 0.2.0-rc.2, BUILT)

stdlib only.
"""
from __future__ import annotations

import json
import shutil
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURES = HERE / "fixtures"

WORKTREE = Path("/code/www/tmp/dsh-verify/dsh-v0.2.3-alpha.4")
MAIN = Path("/code/www/tmp/dsh-verify/deepseek-harness")
NPM = Path("/usr/local/lib/node_modules/@deepseek-ai/dsh/node_modules/@deepseek-ai")

# (relative fixture path, absolute source path)
COPIES: list[tuple[str, Path]] = [
    # --- official repo manifests (source tree form, 0.3.0-rc.4) ---
    ("official-repo/package-json/plugin-manager.json", MAIN / "packages/boot/plugin-manager/package.json"),
    ("official-repo/package-json/tool-cordis.json", MAIN / "packages/extensions/tool-cordis/package.json"),
    ("official-repo/package-json/cordis-client-runner.json", MAIN / "packages/extensions/cordis-client-runner/package.json"),
    ("official-repo/package-json/ui-cordis.json", MAIN / "packages/extensions/ui-cordis/package.json"),
    ("official-repo/package-json/shared-texture.json", MAIN / "packages/shared-texture/shared-texture/package.json"),
    ("official-repo/package-json/frame-forwarding.json", MAIN / "packages/shared-texture/frame-forwarding/package.json"),
    ("official-repo/package-json/feishu.json", MAIN / "packages/connector/feishu/package.json"),
    ("official-repo/package-json/subagent-codex.json", MAIN / "packages/subagent/subagent-codex/package.json"),
    ("official-repo/package-json/session-telemetry-otel.json", MAIN / "packages/session/session-telemetry-otel/package.json"),
    # --- official repo manifests (0.2.3-alpha.4 port target) ---
    ("official-repo/package-json/alpha4-plugin-manager.json", WORKTREE / "packages/boot/plugin-manager/package.json"),
    ("official-repo/package-json/alpha4-base-bundle.json", WORKTREE / "packages/bundle/base/package.json"),
    # --- official repo patch files (0.2.3-alpha.4 = the port target) ---
    ("official-repo/patches/alpha4-base.cordis.patch.yml", WORKTREE / "packages/bundle/base/cordis.patch.yml"),
    ("official-repo/patches/alpha4-web-app.cordis.patch.yml", WORKTREE / "packages/bundle/web-app/cordis.patch.yml"),
    ("official-repo/patches/alpha4-headless.cordis.patch.yml", WORKTREE / "packages/bundle/headless/cordis.patch.yml"),
    ("official-repo/patches/alpha4-feishu.cordis.patch.yml", WORKTREE / "packages/connector/feishu/cordis.patch.yml"),
    ("official-repo/patches/alpha4-subagent-codex.cordis.patch.yml", WORKTREE / "packages/subagent/subagent-codex/cordis.patch.yml"),
    ("official-repo/patches/alpha4-auto-review.cordis.patch.yml", WORKTREE / "packages/experimental/auto-review/cordis.patch.yml"),
    ("official-repo/patches/alpha4-session-search.cordis.patch.yml", WORKTREE / "packages/experimental/session-search/cordis.patch.yml"),
    # --- official npm install (0.2.0-rc.2, BUILT trees) ---
    ("official-npm/package-json/client-ui-cordis.json", NPM / "dsh-client-ui-cordis/package.json"),
    ("official-npm/package-json/cordis-client-runner.json", NPM / "dsh-cordis-client-runner/package.json"),
    ("official-npm/package-json/plugin-manager.json", NPM / "dsh-plugin-manager/package.json"),
    ("official-npm/package-json/tool-cordis.json", NPM / "dsh-tool-cordis/package.json"),
    ("official-npm/package-json/schedule-bundle.json", NPM / "dsh-experimental-schedule-bundle/package.json"),
    ("official-npm/patches/schedule-bundle.cordis.patch.yml", NPM / "dsh-experimental-schedule-bundle/cordis.patch.yml"),
]

# Whole built package trees copied verbatim for the 6.1 discovery e2e
# (official npm 0.2.0-rc.2 build output: package.json + lib/client.js).
TREES: list[tuple[str, Path]] = [
    ("official-npm/tree/dsh-client-ui-cordis", NPM / "dsh-client-ui-cordis"),
    ("official-npm/tree/dsh-cordis-client-runner", NPM / "dsh-cordis-client-runner"),
    ("official-npm/tree/dsh-plugin-manager", NPM / "dsh-plugin-manager"),
    ("official-npm/tree/dsh-tool-cordis", NPM / "dsh-tool-cordis"),
    ("official-npm/tree/dsh-experimental-schedule-bundle", NPM / "dsh-experimental-schedule-bundle"),
]


def main() -> None:
    provenance: dict[str, dict[str, str]] = {}
    if FIXTURES.exists():
        shutil.rmtree(FIXTURES)
    for relative, source in COPIES:
        target = FIXTURES / relative
        if not source.is_file():
            raise SystemExit(f"missing official fixture source: {source}")
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
        provenance[relative] = {
            "source": str(source),
            "bytes": str(target.stat().st_size),
        }
    for relative, source in TREES:
        target = FIXTURES / relative
        if not source.is_dir():
            raise SystemExit(f"missing official fixture tree: {source}")
        shutil.copytree(source, target, ignore=shutil.ignore_patterns(".DS_Store"))
        count = sum(1 for path in target.rglob("*") if path.is_file())
        provenance[relative + "/"] = {"source": str(source), "files": str(count)}
    (FIXTURES / "provenance.json").write_text(
        json.dumps(
            {
                "note": "Copied by spikes/compat-tests/fetch_fixtures.py; official sources are read-only references",
                "copied": sorted(provenance),
                "files": provenance,
            },
            indent=2,
            sort_keys=True,
        )
        + "\n"
    )
    print(f"fixtures written under {FIXTURES} ({len(provenance)} entries)")


if __name__ == "__main__":
    main()
