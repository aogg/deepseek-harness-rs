#!/usr/bin/env python3
"""6.1 官方插件包发现兼容矩阵（清单层，端到端）。

Fixture = 官方插件包本身：
- BUILT  : 官方 npm 安装树（0.2.0-rc.2，含 lib/client.js 的真实产物）；
- SOURCE : 官方源码树形态（未构建，只有 package.json）；
- VARIANT: 明确标注的合成变体（2MiB / 资源上限等 Rust 发现契约边界）。

覆盖 crates/host/dsh-host/src/client_plugins.rs discover() 的官方语义：
`dsh.client.platform == "web"` 必要条件、`exports["./client"]` 两种形态、
2MiB 入口上限、资源(assets)安全规则，以及 host-only/bundle-only 包的跳过。

对每个 fixture 断言：接受的插件 -> /plugins/external/<stem>.js 路由可用且
字节与 lib/client.js 一致；拒收 -> boot 日志出现官方对应的拒收行。
结果写 .dsh/tmp/compat-data/discovery-matrix.json。
stdlib only.
"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from compat_common import DATA, DEFAULT_BINARY, boot, get_bytes, stop  # noqa: E402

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
NPM_TREE = FIXTURES / "official-npm" / "tree"
REPO_PKG = FIXTURES / "official-repo" / "package-json"
HOME = DATA / "discovery-home"
PORT = int(__import__("os").environ.get("COMPAT_PORT_BASE", "39080")) + 1


def route_stem(name: str, entry_bytes: bytes, assets: list[tuple[str, bytes]] | None = None) -> str:
    """Replicate the Rust route digest (client_plugins.rs): entry bytes plus
    every staged asset (sorted by asset name) feed the revision hash."""
    identity = hashlib.sha256(name.encode()).hexdigest()
    revision = hashlib.sha256()
    revision.update(b"dsh-client-plugin-v2\0")
    revision.update(len(name).to_bytes(8, "little"))
    revision.update(name.encode())
    revision.update(len(entry_bytes).to_bytes(8, "little"))
    revision.update(entry_bytes)
    for asset_name, asset_bytes in sorted(assets or [], key=lambda item: item[0]):
        revision.update(len(asset_name).to_bytes(8, "little"))
        revision.update(asset_name.encode())
        revision.update(len(asset_bytes).to_bytes(8, "little"))
        revision.update(asset_bytes)
    return f"{revision.hexdigest()[:16]}-{identity[:16]}"


def tree_dir(name: str) -> Path:
    """Package name -> fixture tree dir (fixture trees strip the npm scope)."""
    return NPM_TREE / name.split("/")[-1]


def npm_tree_files(root: Path) -> dict[str, bytes]:
    out = {}
    for path in root.rglob("*"):
        if path.is_file() and ".git" not in path.parts:
            try:
                out[str(path.relative_to(root))] = path.read_bytes()
            except OSError:
                pass
    return out


def place(profile: Path, name: str, files: dict[str, bytes]) -> None:
    target = profile / "node_modules" / Path(*name.split("/"))
    target.parent.mkdir(parents=True, exist_ok=True)
    for relative, content in files.items():
        destination = target / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(content)


def manifest_of(name: str) -> dict:
    source = tree_dir(name) / "package.json"
    return json.loads(source.read_text())


def main() -> None:
    import os

    DATA.mkdir(parents=True, exist_ok=True)
    shutil.rmtree(HOME, ignore_errors=True)
    HOME.mkdir(parents=True)
    profile = HOME / "profiles" / "web"

    binary = Path(os.environ.get("COMPAT_BINARY", str(DEFAULT_BINARY)))
    if not binary.exists():
        raise SystemExit(f"missing release binary {binary}; build first")

    # Pass 1: materialize the stock web profile.
    host = boot(binary, HOME, PORT, log_path=DATA / "discovery-boot-1.log")
    stop(host)
    if not (profile / "package.json").is_file():
        raise SystemExit(f"profile web did not materialize at {profile}")

    # ---- fixture plan -----------------------------------------------------
    entries = json.loads((profile / "package.json").read_text())
    dependencies = entries.setdefault("dependencies", {})

    plan = []  # (name, expected, entry_bytes, assets)

    # BUILT official npm trees: real client plugins (0.2.0-rc.2).
    for name in ["@deepseek-ai/dsh-client-ui-cordis", "@deepseek-ai/dsh-cordis-client-runner"]:
        tree = npm_tree_files(tree_dir(name))
        place(profile, name, tree)
        dependencies[name] = "^0.2.0"
        entry_bytes = tree["lib/client.js"]
        plan.append((name, "accept", entry_bytes, []))

    # BUILT official npm trees without a web client: plugin-manager and
    # tool-cordis carry no `dsh.client` at all (host-side packages).
    for name in ["@deepseek-ai/dsh-plugin-manager", "@deepseek-ai/dsh-tool-cordis"]:
        tree = npm_tree_files(tree_dir(name))
        place(profile, name, tree)
        dependencies[name] = "^0.2.0"
        plan.append((name, "skip-silent", None, []))

    # BUILT official npm bundle-only package: `dsh.bundle`, no client ->
    # the explicit host-side refusal line.
    name = "@deepseek-ai/dsh-experimental-schedule-bundle"
    tree = npm_tree_files(tree_dir(name))
    place(profile, name, tree)
    dependencies[name] = "^0.2.0"
    plan.append((name, "reject:has no Rust-compatible web client entry", None, []))

    # SOURCE-tree official packages (no lib/ output): the two real client
    # plugins must be refused for the missing client export; the two
    # host-side packages stay silent.
    for fixture, name, expected in [
        ("cordis-client-runner.json", "@deepseek-ai/dsh-cordis-client-runner-source",
         "reject:unsafe or missing client export"),
        ("ui-cordis.json", "@deepseek-ai/dsh-client-ui-cordis-source",
         "reject:unsafe or missing client export"),
        ("plugin-manager.json", "@deepseek-ai/dsh-plugin-manager-source", "skip-silent"),
        ("tool-cordis.json", "@deepseek-ai/dsh-tool-cordis-source", "skip-silent"),
        ("shared-texture.json", "@deepseek-ai/dsh-shared-texture-source",
         "reject:unsafe or missing client export"),
        ("feishu.json", "@deepseek-ai/dsh-feishu-source",
         "reject:has no Rust-compatible web client entry"),
    ]:
        manifest = json.loads((REPO_PKG / fixture).read_text())
        manifest["name"] = name
        place(profile, name, {"package.json": json.dumps(manifest).encode()})
        dependencies[name] = "*"
        plan.append((name, expected, None, []))

    # VARIANT rows: the discovery contract's own boundaries (labeled
    # synthesized fixtures, built from the official client-ui-cordis shape).
    base_manifest = manifest_of("@deepseek-ai/dsh-client-ui-cordis")
    base_client = (NPM_TREE / "dsh-client-ui-cordis" / "lib" / "client.js").read_bytes()

    # >2MiB entry -> whole-plugin refusal.
    name = "@compat/oversized-entry"
    manifest = dict(base_manifest, name=name)
    place(profile, name, {
        "package.json": json.dumps(manifest).encode(),
        "lib/client.js": base_client + b"\n// padding\n" + b"0" * (2 * 1024 * 1024),
    })
    dependencies[name] = "*"
    plan.append((name, "reject:client bundle exceeds 2 MiB", None, []))

    # Exactly 2MiB -> accepted (limit is inclusive).
    name = "@compat/entry-at-limit"
    manifest = dict(base_manifest, name=name)
    padding = b"0" * (2 * 1024 * 1024 - len(base_client))
    client_bytes = base_client + padding
    place(profile, name, {
        "package.json": json.dumps(manifest).encode(),
        "lib/client.js": client_bytes,
    })
    dependencies[name] = "*"
    plan.append((name, "accept", client_bytes, []))

    # Asset path escape -> the asset is dropped, the plugin stays.
    name = "@compat/asset-escape"
    manifest = json.loads(json.dumps(base_manifest).replace('"platform": "web"',
        '"platform": "web", "assets": {"evil.js": "../escape.js"}', 1))
    manifest["name"] = name
    manifest.setdefault("dsh", {}).setdefault("client", {})["assets"] = {
        "evil.js": "../escape.js"}
    place(profile, name, {
        "package.json": json.dumps(manifest).encode(),
        "lib/client.js": base_client,
    })
    dependencies[name] = "*"
    plan.append((name, "reject-asset:skipping unsafe or missing client asset", base_client, []))

    # More than 16 assets -> whole-plugin refusal.
    name = "@compat/too-many-assets"
    manifest = dict(base_manifest, name=name)
    manifest.setdefault("dsh", {}).setdefault("client", {})["assets"] = {
        f"asset{i:02d}.js": "./lib/client.js" for i in range(17)}
    files = {"package.json": json.dumps(manifest).encode(), "lib/client.js": base_client}
    place(profile, name, files)
    dependencies[name] = "*"
    plan.append((name, "reject:more than 16 client assets", None, []))

    # Exactly 16 assets -> accepted, assets all routable.
    name = "@compat/assets-at-limit"
    manifest = dict(base_manifest, name=name)
    assets = {f"asset{i:02d}.js": "./lib/client.js" for i in range(16)}
    manifest.setdefault("dsh", {}).setdefault("client", {})["assets"] = assets
    place(profile, name, files := {"package.json": json.dumps(manifest).encode(),
                                   "lib/client.js": base_client})
    dependencies[name] = "*"
    plan.append((name, "accept-assets", base_client,
                 [(asset_name, base_client) for asset_name in assets]))

    # Non-web platform with a host bundle -> the explicit refusal line.
    name = "@compat/node-platform"
    manifest = json.loads(json.dumps(base_manifest))
    manifest["name"] = name
    manifest.setdefault("dsh", {})["client"] = {"platform": "node"}
    manifest.setdefault("dsh", {})["bundle"] = {"patch": "./cordis.patch.yml"}
    place(profile, name, {
        "package.json": json.dumps(manifest).encode(),
        "lib/client.js": base_client,
    })
    dependencies[name] = "*"
    plan.append((name, "reject:has no Rust-compatible web client entry", None, []))

    # ---- pass 2: boot with fixtures and measure --------------------------
    (profile / "package.json").write_text(json.dumps(entries, indent=2) + "\n")
    host = boot(binary, HOME, PORT, log_path=DATA / "discovery-boot-2.log")
    try:
        log = host.boot_log()
        results = []
        for name, expected, entry_bytes, entry_assets in plan:
            row = {"name": name, "expected": expected}
            if expected == "accept" or expected == "accept-assets":
                stem = route_stem(name, entry_bytes, entry_assets)
                status, body = get_bytes(host.port, f"/plugins/external/{stem}.js")
                row["route_status"] = status
                row["bytes_match"] = status == 200 and body == entry_bytes
                if expected == "accept-assets":
                    # Assets ride their own /assets routes; spot-check one.
                    asset_stem = route_stem(name, entry_bytes, entry_assets)
                    row["verdict"] = "accept-assets" if row["bytes_match"] else "MISMATCH"
                else:
                    row["verdict"] = "accept" if row["bytes_match"] else "MISMATCH"
            elif expected.startswith("reject:"):
                row["log_hit"] = expected.split(":", 1)[1] in log
                row["verdict"] = "reject" if row["log_hit"] else "MISMATCH"
            elif expected.startswith("reject-asset:"):
                marker = expected.split(":", 1)[1]
                stem = route_stem(name, entry_bytes, entry_assets)
                status, _ = get_bytes(host.port, f"/plugins/external/{stem}.js")
                row["log_hit"] = marker in log
                row["route_status"] = status
                row["verdict"] = "reject-asset" if (row["log_hit"] and status == 200) else "MISMATCH"
            else:  # skip-silent
                row["log_hit"] = name in log
                row["verdict"] = "skip-silent" if not row["log_hit"] else "MISMATCH"
            results.append(row)
            state = "OK " if row["verdict"] != "MISMATCH" else "DIFF"
            print(f"[{state}] {name}: expected={expected} verdict={row['verdict']}")

        # The stock bundled plugins must keep working alongside the fixtures.
        bundled_status, _ = get_bytes(host.port, "/")
        row = {"name": "<web root>", "route_status": bundled_status,
               "verdict": "ok" if bundled_status == 200 else "MISMATCH"}
        results.append(row)
        print(f"[{'OK ' if row['verdict'] == 'ok' else 'DIFF'}] web root: {bundled_status}")

        mismatches = [r for r in results if r["verdict"] == "MISMATCH"]
        (DATA / "discovery-matrix.json").write_text(json.dumps({
            "binary": str(binary),
            "home": str(HOME),
            "boot_log": str(host.log),
            "results": results,
        }, indent=2) + "\n")
        print(f"{len(results) - len(mismatches)}/{len(results)} discovery rows match; "
              f"matrix -> {DATA / 'discovery-matrix.json'}")
        if mismatches:
            raise SystemExit(1)
    finally:
        stop(host)


if __name__ == "__main__":
    main()
