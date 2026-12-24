from __future__ import annotations

import argparse
import os
import hashlib
import json
import pathlib
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import zipfile
from datetime import datetime, timezone

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from verify_release_version import verify as verify_release_version
from stage_node_runtime import stage_node_runtime
from stage_search_runtime import stage_search_runtime
from native_sandbox_identity import IDENTITY_FILE, verify_directory as verify_native_directory

ROOT = pathlib.Path(__file__).resolve().parents[1]
SAFE_RELEASE_COMPONENT = re.compile(r"^[0-9A-Za-z][0-9A-Za-z._-]*$")


def validated_release_component(field: str, value: str) -> str:
    if SAFE_RELEASE_COMPONENT.fullmatch(value) is None or value in {".", ".."}:
        raise ValueError(f"invalid {field}: {value!r}")
    return value



def copy_tree(src: pathlib.Path, dst: pathlib.Path) -> None:
    if src.exists():
        shutil.copytree(src, dst, dirs_exist_ok=True)


def binary_name(platform: str, stem: str) -> str:
    return f"{stem}.exe" if platform == "windows" else stem


def verify_remote_helper(binary: pathlib.Path) -> None:
    if not binary.is_file():
        raise ValueError(f"missing remote helper: {binary}; build dsh-remote-execution --bin dsh-remote-helper")
    protocol_source = ROOT / "crates/workspace/remote-execution/src/protocol.rs"
    declared = re.search(r"pub const PROTOCOL_VERSION: u32 = ([0-9]+);", protocol_source.read_text(encoding="utf-8"))
    if declared is None:
        raise ValueError("remote helper protocol version is missing from source")
    output = subprocess.check_output([str(binary), "--protocol-version"], text=True, timeout=10).strip()
    if output != declared.group(1):
        raise ValueError(f"remote helper protocol mismatch: expected {declared.group(1)}, got {output!r}")


def extract_js_bundle(bundle: pathlib.Path, stage: pathlib.Path) -> None:
    """Extract a format-B JS bundle (one top-level directory) into the package root."""
    if not bundle.is_file():
        raise ValueError(f"missing JS bundle: {bundle}")
    with tarfile.open(bundle, "r:gz") as archive:
        members = archive.getmembers()
        parsed = []
        for member in members:
            if member.issym() or member.islnk():
                raise ValueError(f"JS bundle contains a link: {member.name}")
            if not (member.isfile() or member.isdir()):
                raise ValueError(f"JS bundle contains an unsupported entry: {member.name}")
            parts = pathlib.PurePosixPath(member.name).parts
            if not parts or member.name.startswith("/") or any(part in {"", ".", ".."} for part in parts):
                raise ValueError(f"JS bundle contains an unsafe path: {member.name}")
            parsed.append((member, parts))
        roots = {parts[0] for _, parts in parsed}
        strip = None
        if len(roots) == 1:
            only = next(iter(roots))
            if any(len(parts) == 2 and parts[0] == only and parts[1] == "manifest.json" for _, parts in parsed):
                strip = only
        for member, parts in parsed:
            relative_parts = parts[1:] if strip and parts[0] == strip else parts
            if not relative_parts:
                continue
            target = stage.joinpath(*relative_parts)
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            handle = archive.extractfile(member)
            if handle is None:
                raise ValueError(f"unreadable JS bundle member: {member.name}")
            target.write_bytes(handle.read())
    normalize_web_layout(stage)
    if not (stage / "web/dist/index.html").is_file():
        raise ValueError("JS bundle did not provide dist/web/index.html (or legacy web/dist/index.html)")


def normalize_web_layout(stage: pathlib.Path) -> None:
    """Accept the rs-js `dist/web` build-output layout and stage it as the package's `web/dist`."""
    new_layout = stage / "dist" / "web"
    legacy_layout = stage / "web" / "dist"
    if new_layout.is_dir() and not legacy_layout.is_dir():
        legacy_layout.parent.mkdir(parents=True, exist_ok=True)
        shutil.move(str(new_layout), str(legacy_layout))
        try:
            (stage / "dist").rmdir()
        except OSError:
            pass


def stage_js_dir(js_dir: pathlib.Path, stage: pathlib.Path) -> None:
    """Stage a local deepseek-harness-rs-js checkout into the package root."""
    web_dist = js_dir / "dist" / "web"
    if not (web_dist / "index.html").is_file():
        web_dist = js_dir / "web" / "dist"
    if not (web_dist / "index.html").is_file():
        raise ValueError(f"JS directory is missing dist/web/index.html: {js_dir}")
    destination = stage / "web" / "dist"
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(web_dist, destination, dirs_exist_ok=True, symlinks=False)
    for relative in ("plugins", "runtime-js", "installer"):
        source = js_dir / relative
        if not source.is_dir():
            raise ValueError(f"JS directory is missing {relative}: {js_dir}")
        destination = stage / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copytree(source, destination, dirs_exist_ok=True, symlinks=False)
    for required in (
        "runtime-js/runner.cjs",
        "runtime-js/computer-js.cjs",
        "runtime-js/acorn.cjs",
        "runtime-js/browser-video.js",
    ):
        if not (stage / required).is_file():
            raise ValueError(f"JS directory did not provide {required}")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--platform", choices=["windows", "linux", "macos"], required=True)
    parser.add_argument("--arch", required=True)
    parser.add_argument("--variant", choices=["core"], default="core")
    parser.add_argument("--version", required=True)
    parser.add_argument("--target-dir", type=pathlib.Path, default=ROOT / "target")
    parser.add_argument("--native-dir", type=pathlib.Path)
    parser.add_argument("--output-dir", type=pathlib.Path, default=ROOT / "dist")
    parser.add_argument("--js-bundle", type=pathlib.Path, help="optional dsh-js bundle tar.gz (format B, one top-level directory) extracted into the package root")
    parser.add_argument("--js-dir", type=pathlib.Path, help="local deepseek-harness-rs-js checkout staged in place (mutually exclusive with --js-bundle); falls back to $DSH_JS_DIR when neither flag is given")
    args = parser.parse_args()
    if args.js_bundle is not None and args.js_dir is not None:
        raise SystemExit("--js-bundle and --js-dir are mutually exclusive")
    if args.js_dir is None and args.js_bundle is None and os.environ.get("DSH_JS_DIR"):
        args.js_dir = pathlib.Path(os.environ["DSH_JS_DIR"])
    arch = validated_release_component("arch", args.arch)
    version = validated_release_component("version", args.version)

    target = args.target_dir.resolve()
    output_dir = args.output_dir.resolve()
    output_dir.mkdir(parents=True, exist_ok=True)
    core_source = target / "release" / binary_name(args.platform, "dsh")
    verify_release_version(version, core_source)
    remote_source = target / "release" / binary_name(args.platform, "dsh-remote-helper")
    verify_remote_helper(remote_source)

    suffix = f"deepseek-harness-rs-v{version}-{args.platform}-{arch}-{args.variant}"
    stage = output_dir / suffix
    if stage.exists():
        raise ValueError(f"release output already exists: {stage}")
    stage.mkdir(parents=True)
    stage_node_runtime(stage, args.platform, arch, target / "node-runtime-downloads")
    stage_search_runtime(stage, args.platform, arch, target / "search-runtime-downloads")

    launcher_source = target / "release" / binary_name(args.platform, "dsh-launcher")
    core_output = binary_name(args.platform, "deepseek-harness-rs")
    launcher_output = binary_name(args.platform, "dsh-launcher")
    shutil.copy2(core_source, stage / core_output)
    shutil.copy2(launcher_source, stage / launcher_output)
    shutil.copy2(remote_source, stage / remote_source.name)
    native_hashes = None
    if args.platform == "windows":
        native_source = args.native_dir.resolve() if args.native_dir else target / "native-windows-sandbox" / "release"
        verify_native_directory(ROOT, native_source)
        native_stage = stage / "native-sandbox"
        native_stage.mkdir()
        for helper in ("dsh-windows-native.exe", "dsh-command-runner.exe", "dsh-windows-sandbox-setup.exe"):
            if not (native_source / helper).is_file():
                raise SystemExit(f"missing native sandbox helper: {helper}; build native/windows-sandbox first")
            shutil.copy2(native_source / helper, native_stage / helper)
        for notice in ("LICENSE", "NOTICE"):
            shutil.copy2(ROOT / "native" / "windows-sandbox" / "engine" / notice, native_stage / notice)
        shutil.copy2(ROOT / "native" / "windows-sandbox" / "UPSTREAM.json", native_stage / "UPSTREAM.json")
        shutil.copy2(native_source / IDENTITY_FILE, native_stage / IDENTITY_FILE)
        native_hashes={name:hashlib.sha256((native_stage/name).read_bytes()).hexdigest() for name in ("dsh-windows-native.exe","dsh-command-runner.exe","dsh-windows-sandbox-setup.exe")}
        for controller in ("dsh-desktop-controller", "dsh-uu-controller"):
            controller_source = target / "release" / f"{controller}.exe"
            if not controller_source.is_file():
                raise SystemExit(f"missing controller binary: build {controller} before packaging")
            shutil.copy2(controller_source, stage / controller_source.name)
    shutil.copy2(
        ROOT / "packaging" / "windows" / "deepseek-black.ico",
        stage / "deepseek-black.ico",
    )
    shutil.copy2(ROOT / "packaging" / "windows" / "deepseek-black.png", stage / "deepseek-black.png")
    if args.platform != "windows":
        for executable in (stage / core_output, stage / launcher_output, stage / remote_source.name):
            executable.chmod(
                executable.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH
            )

    copy_tree(ROOT / "config" / "agent-presets", stage / "config" / "agent-presets")
    if args.js_bundle is not None:
        extract_js_bundle(args.js_bundle.resolve(), stage)
    elif args.js_dir is not None:
        stage_js_dir(args.js_dir.resolve(), stage)
    if args.platform == "windows":
        migration_source = None
        for candidate in (stage / "installer" / "native-install-upgrade.cjs",):
            if candidate.is_file():
                migration_source = candidate
        if migration_source is None:
            raise SystemExit("missing installer/native-install-upgrade.cjs: pass --js-bundle or --js-dir (or set DSH_JS_DIR) pointing at deepseek-harness-rs-js")
        migration = migration_source.read_text(encoding="utf-8").replace("__DSH_NATIVE_EXPECTED_HASHES__", json.dumps(native_hashes))
        (stage / "runtime/native-install-upgrade.cjs").write_text(migration, encoding="utf-8")
    (stage / "docs").mkdir(exist_ok=True)
    for guide in ("installation.md", "configuration.md", "cli.md"):
        shutil.copy2(ROOT / "docs" / guide, stage / "docs" / guide)
    shutil.copy2(ROOT / "docs" / "storage-compatibility.md", stage / "docs" / "storage-compatibility.md")
    shutil.copy2(ROOT / "docs" / "protocol-matrix.md", stage / "docs" / "protocol-matrix.md")
    shutil.copy2(ROOT / "docs" / "computer-use-compatibility.zh.md", stage / "docs" / "computer-use-compatibility.zh.md")
    shutil.copy2(ROOT / "docs" / "learning-and-capabilities.zh.md", stage / "docs" / "learning-and-capabilities.zh.md")
    shutil.copy2(ROOT / "docs" / "sidebar-capabilities.md", stage / "docs" / "sidebar-capabilities.md")
    shutil.copy2(ROOT / "docs" / "browser-control-and-model-tools.zh.md", stage / "docs" / "browser-control-and-model-tools.zh.md")
    shutil.copy2(ROOT / "docs" / "sidebar-extension-api.md", stage / "docs" / "sidebar-extension-api.md")
    shutil.copy2(ROOT / "docs" / "sidebar-workbench-suite.md", stage / "docs" / "sidebar-workbench-suite.md")
    shutil.copy2(ROOT / "docs" / "rust-conversation-scrolling.zh.md", stage / "docs" / "rust-conversation-scrolling.zh.md")
    shutil.copy2(ROOT / "docs" / "response-completeness.zh.md", stage / "docs" / "response-completeness.zh.md")
    shutil.copy2(ROOT / "docs" / "devin-subscription.zh.md", stage / "docs" / "devin-subscription.zh.md")
    shutil.copy2(ROOT / "docs" / "image-generation-and-task-models.zh.md", stage / "docs" / "image-generation-and-task-models.zh.md")
    shutil.copy2(ROOT / "docs" / "project-tasks-and-memory-import.zh.md", stage / "docs" / "project-tasks-and-memory-import.zh.md")
    for name in ["workspace-scratch-policy-design.zh.md", "workspace-scratch-open-source-study.zh.md", "ultra-codex-usage-reset-plan.zh.md", "upstream-v0.1.5-alpha.1-evaluation.zh.md", "upstream-v0.1.5-alpha.2-evaluation.zh.md", "uu-self-connect-probe.zh.md"]:
        shutil.copy2(ROOT / "docs" / name, stage / "docs" / name)
    for name in ["README.md", "README.zh.md", "README.en.md", "LICENSE", "THIRD_PARTY_NOTICES.md"]:
        if (ROOT / name).exists():
            shutil.copy2(ROOT / name, stage / name)
    shutil.copy2(ROOT / "release" / "PLUGIN_SECURITY.md", stage / "PLUGIN_SECURITY.md")
    release_notes = ROOT / "release" / "notes" / f"v{version}.md"
    if release_notes.is_file():
        (stage / "release" / "notes").mkdir(parents=True, exist_ok=True)
        shutil.copy2(release_notes, stage / "release" / "notes" / release_notes.name)

    entry = launcher_output
    manifest = {
        "name": suffix,
        "version": version,
        "platform": args.platform,
        "arch": arch,
        "variant": args.variant,
        "entry": entry,
        "host": core_output,
    }
    (stage / "PACKAGE.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8"
    )

    if args.platform == "windows":
        output = output_dir / f"{suffix}-portable.zip"
        with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED) as archive:
            for file in stage.rglob("*"):
                if file.is_file():
                    archive.write(file, pathlib.Path(suffix) / file.relative_to(stage))
    else:
        output = output_dir / f"{suffix}-portable.tar.gz"
        with tarfile.open(output, "w:gz") as archive:
            archive.add(stage, arcname=suffix)
    print(stage)
    print(output)


if __name__ == "__main__":
    main()
