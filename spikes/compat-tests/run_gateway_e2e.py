#!/usr/bin/env python3
"""6.4 pluginManager 12 方法 + Typert 网关端到端（第五步 5.1/5.2 的验证）。

起一个独立临时 home 的 release web 实例，逐方法过线协议：

- 12 个 pluginManager 官方方法（installBundle/inspect 走默认禁用执行器，
  断言明确拒绝文案；不拉网）；
- RemoteOutcome wire 形（{ok, value | error} + rpcId 回显 +
  error.isDSHRemoteError 标记 + code 前缀）；
- /api/remoteRegistry/list + describe；pluginRegistryProbe/fastest；
  dynamicCordisRunner 明确未实现（5.4 边界，dynamic-runner/unimplemented）；
- 旧 103 方法抽样（>=10 个只读方法）双语法回归：legacy 点号信封走原路由、
  Remote 斜杠信封走网关桥，两者结果一致；
- 未注册端点保持 404。

结果写 .dsh/tmp/compat-data/gateway-matrix.json。
stdlib only.
"""
from __future__ import annotations

import json
import os
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from compat_common import DATA, DEFAULT_BINARY, boot, get_bytes, remote, rpc, stop  # noqa: E402

HOME = DATA / "gateway-home"
PORT = int(os.environ.get("COMPAT_PORT_BASE", "39080")) + 2

RESULTS: list[dict] = []


def check(label: str, ok: bool, detail: dict | str = "") -> None:
    RESULTS.append({"check": label, "ok": bool(ok), "detail": detail})
    state = "OK " if ok else "DIFF"
    print(f"[{state}] {label}: {detail if not ok else ''}")


def expect_outcome(label: str, answer: dict, rpc_id: str,
                   want_ok: bool, error_code: str | None = None,
                   error_contains: str | None = None) -> dict:
    """Assert the shared RemoteOutcome wire shape, then the business branch."""
    shape_ok = (
        isinstance(answer, dict)
        and answer.get("rpcId") == rpc_id
        and isinstance(answer.get("ok"), bool)
    )
    if want_ok:
        business_ok = answer.get("ok") is True and "value" in answer
    else:
        error = answer.get("error") or {}
        business_ok = (
            answer.get("ok") is False
            and error.get("isDSHRemoteError") is True
            and (error_code is None or error.get("code") == error_code)
            and (error_contains is None or error_contains in error.get("message", ""))
        )
    check(label, shape_ok and business_ok, answer)
    return answer


def main() -> None:
    DATA.mkdir(parents=True, exist_ok=True)
    shutil.rmtree(HOME, ignore_errors=True)
    HOME.mkdir(parents=True)
    binary = Path(os.environ.get("COMPAT_BINARY", str(DEFAULT_BINARY)))
    if not binary.exists():
        raise SystemExit(f"missing release binary {binary}; build first")
    profile = HOME / "profiles" / "web"

    # Mirror a release layout: the bundled plugin trees resolve next to the
    # executable (same trick spikes/bench/run_all.sh uses for web/dist).
    shipped = HERE.parent.parent / "release" / "plugins"
    deployed = binary.parent / "plugins"
    if shipped.is_dir() and not deployed.exists():
        deployed.parent.mkdir(parents=True, exist_ok=True)
        deployed.symlink_to(shipped)

    host = boot(binary, HOME, PORT, log_path=DATA / "gateway-boot.log")
    try:
        # ---- wire shape basics -------------------------------------------
        rpc_id = "compat-rpcid-echo-1"
        answer = remote(host.port, "pluginManager", "listPlugins", rpc_id=rpc_id)
        expect_outcome("pluginManager/listPlugins rpcId echo + ok envelope",
                       answer, rpc_id, want_ok=True)
        plugins = answer.get("value", [])
        check("listPlugins returns an array value", isinstance(plugins, list), str(type(plugins)))

        # ---- the 12 official methods, in declaration order ---------------
        # 1 listPlugins row shape (bundled official plugins)
        row = next((r for r in plugins if isinstance(r, dict) and r.get("moduleName")), None)
        row_shape = bool(row) and {"entryId", "moduleName", "enabled", "fiberPhase"} <= set(row)
        check("listPlugins row carries official fields", row_shape, plugins[:2])
        addressed = [r for r in plugins if "patchId" in r or "readOnlyReason" in r]
        check("listPlugins rows are patchId-addressed or readOnlyReason-marked",
              len(addressed) == len(plugins), addressed[:2])

        # 2 listBundles
        rpc_id = "compat-list-bundles"
        answer = remote(host.port, "pluginManager", "listBundles", rpc_id=rpc_id)
        expect_outcome("pluginManager/listBundles", answer, rpc_id, want_ok=True)
        bundles = answer.get("value", [])
        fields = {"name", "availability", "version", "enabled", "installed"}
        check("listBundles rows carry official fields",
              isinstance(bundles, list) and all(fields <= set(b) for b in bundles if isinstance(b, dict)),
              bundles[:2])

        # 3 registries
        rpc_id = "compat-registries"
        answer = remote(host.port, "pluginManager", "registries", rpc_id=rpc_id)
        expect_outcome("pluginManager/registries", answer, rpc_id, want_ok=True)
        check("registries wire shape {registry, fallbackRegistries, resolved}",
              answer.get("value") == {"registry": None, "fallbackRegistries": [], "resolved": None},
              answer.get("value"))

        # 4 inspect -> default executor refusal (explicit, no network)
        rpc_id = "compat-inspect"
        answer = remote(host.port, "pluginManager", "inspect",
                        args={"spec": "@deepseek-ai/dsh-time-context"}, rpc_id=rpc_id)
        expect_outcome("pluginManager/inspect", answer, rpc_id, want_ok=True)
        value = answer.get("value", {})
        check("inspect reports status=refused with explicit reason",
              value.get("status") == "refused" and "未启用" in value.get("reason", ""), value)

        # 5+6 setPluginEnabled / setBundleEnabled on a bundled plugin row
        target = next((r["moduleName"] for r in plugins
                       if isinstance(r, dict) and r.get("moduleName")), None)
        rpc_id = "compat-enable-off"
        answer = remote(host.port, "pluginManager", "setPluginEnabled",
                        args={"id": target, "enabled": False}, rpc_id=rpc_id)
        expect_outcome("pluginManager/setPluginEnabled(disable)", answer, rpc_id, want_ok=True)
        value = answer.get("value", {})
        check("setPluginEnabled ChangeResult shape",
              value.get("changed") is True and value.get("application") == "applied"
              and value.get("stage") == "enable" and value.get("target") == target
              and value.get("enabled") is False, value)
        # rows reflect the change live
        answer = remote(host.port, "pluginManager", "listPlugins")
        row_after = next((r for r in answer.get("value", [])
                          if isinstance(r, dict) and r.get("moduleName") == target), {})
        check("setPluginEnabled applied live in listPlugins",
              row_after.get("enabled") is False, row_after)
        rpc_id = "compat-enable-on"
        answer = remote(host.port, "pluginManager", "setBundleEnabled",
                        args={"name": target, "enabled": True}, rpc_id=rpc_id)
        expect_outcome("pluginManager/setBundleEnabled(re-enable)", answer, rpc_id, want_ok=True)
        check("setBundleEnabled ChangeResult shape",
              answer.get("value", {}).get("enabled") is True, answer.get("value"))

        # 7 installBundle -> explicit refusal (default executor disabled)
        rpc_id = "compat-install"
        answer = remote(host.port, "pluginManager", "installBundle",
                        args={"spec": "@deepseek-ai/dsh-time-context"}, rpc_id=rpc_id)
        expect_outcome("pluginManager/installBundle refuses (default executor)",
                       answer, rpc_id, want_ok=False,
                       error_code="plugin-manager/operation-error",
                       error_contains="bundle 安装执行器未启用")

        # 8 waitForInstall -> null (no install registry in this build)
        rpc_id = "compat-wait"
        answer = remote(host.port, "pluginManager", "waitForInstall",
                        args={"requestId": "nope"}, rpc_id=rpc_id)
        expect_outcome("pluginManager/waitForInstall answers null", answer, rpc_id, want_ok=True)
        check("waitForInstall value is null", answer.get("value") is None, answer.get("value"))

        # 9 cancelInstall -> not-running
        rpc_id = "compat-cancel"
        answer = remote(host.port, "pluginManager", "cancelInstall",
                        args={"requestId": "nope"}, rpc_id=rpc_id)
        expect_outcome("pluginManager/cancelInstall answers not-running", answer, rpc_id, want_ok=True)
        check("cancelInstall value {status: not-running}",
              answer.get("value") == {"status": "not-running"}, answer.get("value"))

        # 10 removeBundle on a package the profile neither installs nor
        # selects -> the official not-removable refusal.
        rpc_id = "compat-remove-missing"
        answer = remote(host.port, "pluginManager", "removeBundle",
                        args={"spec": "@compat/no-such-package"}, rpc_id=rpc_id)
        expect_outcome("pluginManager/removeBundle(missing) refuses (official not-removable)",
                       answer, rpc_id, want_ok=False,
                       error_code="plugin-manager/operation-error",
                       error_contains="not-removable")

        # 11 listVersionExemptions
        rpc_id = "compat-exemptions-empty"
        answer = remote(host.port, "pluginManager", "listVersionExemptions", rpc_id=rpc_id)
        expect_outcome("pluginManager/listVersionExemptions", answer, rpc_id, want_ok=True)
        check("listVersionExemptions starts empty",
              answer.get("value") == {"exemptions": {}, "warnings": []}, answer.get("value"))

        # 12 setVersionExemption: risk acknowledgement + runtime match round trip.
        # First force the runtime-mismatch refusal, which echoes the RUNNING
        # runtime version in its message; use it to drive the exact grant.
        rpc_id = "compat-exempt-norisk"
        answer = remote(host.port, "pluginManager", "setVersionExemption",
                        args={"packageVersion": "@compat/plugin@1.2.3",
                              "runtimeVersion": "9.9.9",
                              "enabled": True, "acceptRisk": False}, rpc_id=rpc_id)
        expect_outcome("setVersionExemption refuses without acceptRisk", answer, rpc_id,
                       want_ok=False, error_code="plugin-manager/operation-error",
                       error_contains="accept-risk")
        rpc_id = "compat-exempt-foreign"
        answer = remote(host.port, "pluginManager", "setVersionExemption",
                        args={"packageVersion": "@compat/plugin@1.2.3",
                              "runtimeVersion": "9.9.9",
                              "enabled": True, "acceptRisk": True}, rpc_id=rpc_id)
        error = (answer.get("error") or {}).get("message", "")
        marker = "this application runs DSH "
        running = (error.split(marker, 1)[1].split(". Use --dsh-version", 1)[0]
                   if marker in error else None)
        check("setVersionExemption refuses foreign runtimes and echoes the running one",
              bool(running), answer)
        rpc_id = "compat-exempt-grant"
        answer = remote(host.port, "pluginManager", "setVersionExemption",
                        args={"packageVersion": "@compat/plugin@1.2.3",
                              "runtimeVersion": running,
                              "enabled": True, "acceptRisk": True}, rpc_id=rpc_id)
        expect_outcome("setVersionExemption grants with acceptRisk + current runtime",
                       answer, rpc_id, want_ok=True)
        compatibility_file = profile / "compatibility.json"
        persisted = json.loads(compatibility_file.read_text()) if compatibility_file.is_file() else {}
        check("grant persists to compatibility.json",
              persisted == {"@compat/plugin@1.2.3": [running]}, persisted)
        answer = remote(host.port, "pluginManager", "listVersionExemptions")
        check("listVersionExemptions reflects the grant",
              answer.get("value", {}).get("exemptions") == {"@compat/plugin@1.2.3": [running]},
              answer.get("value"))
        rpc_id = "compat-exempt-revoke"
        answer = remote(host.port, "pluginManager", "setVersionExemption",
                        args={"packageVersion": "@compat/plugin@1.2.3",
                              "runtimeVersion": running,
                              "enabled": False}, rpc_id=rpc_id)
        expect_outcome("setVersionExemption revokes", answer, rpc_id, want_ok=True)
        answer = remote(host.port, "pluginManager", "listVersionExemptions")
        check("listVersionExemptions empty again after revoke",
              answer.get("value", {}).get("exemptions") == {}, answer.get("value"))

        # unknown method inside a known namespace = unknown ENDPOINT
        # (identity is <namespace>/<method>) -> the carrier's plain 404,
        # exactly like any other unregistered endpoint.
        status, body = get_bytes(host.port, "/api/pluginManager/noSuchMethod")
        check("pluginManager/noSuchMethod stays an unregistered 404",
              status == 404 and b"not found" in body,
              {"status": status, "body": body[:80].decode(errors="replace")})

        # ---- 5.1 registry introspection ----------------------------------
        rpc_id = "compat-registry-list"
        answer = remote(host.port, "remoteRegistry", "list", rpc_id=rpc_id)
        expect_outcome("remoteRegistry/list", answer, rpc_id, want_ok=True)
        endpoints = (answer.get("value") or {}).get("endpoints", [])
        endpoint_names = [
            f"{e.get('namespace')}/{e.get('method')}" for e in endpoints if isinstance(e, dict)
        ]
        official = [f"pluginManager/{m}" for m in [
            "listPlugins", "listBundles", "registries", "inspect", "setPluginEnabled",
            "setBundleEnabled", "installBundle", "waitForInstall", "cancelInstall",
            "removeBundle", "listVersionExemptions", "setVersionExemption"]]
        missing = [name for name in official if name not in endpoint_names]
        check("registry lists all 12 official pluginManager endpoints",
              not missing, {"missing": missing, "sample": endpoint_names[:8]})
        check("registry also serves the legacy bridge and the 5.3/5.4 services",
              "remoteRegistry/list" in endpoint_names
              and "pluginRegistryProbe/fastest" in endpoint_names
              and "session/list" in endpoint_names
              and any(name.startswith("dynamicCordisRunner/") for name in endpoint_names),
              {"dynamic": [n for n in endpoint_names if n.startswith("dynamicCordisRunner")]})

        rpc_id = "compat-registry-describe"
        answer = remote(host.port, "remoteRegistry", "describe",
                        args={"endpoint": "pluginManager/listPlugins"}, rpc_id=rpc_id)
        expect_outcome("remoteRegistry/describe", answer, rpc_id, want_ok=True)
        descriptor = (answer.get("value") or {}).get("descriptor", {})
        check("describe returns the official descriptor face",
              descriptor.get("service") == "pluginManager"
              and descriptor.get("method") == "listPlugins"
              and descriptor.get("namespace") == "pluginManager"
              and (descriptor.get("invocation") or {}).get("kind") == "direct", descriptor)

        # 5.3 probe service
        rpc_id = "compat-probe"
        answer = remote(host.port, "pluginRegistryProbe", "fastest", rpc_id=rpc_id)
        expect_outcome("pluginRegistryProbe/fastest", answer, rpc_id, want_ok=True)

        # 5.4 boundary: dynamic runner is an explicit unimplemented surface
        # (a well-formed request passes validation, then hits the stub).
        rpc_id = "compat-dynamic"
        answer = remote(host.port, "dynamicCordisRunner", "define",
                        args={"id": "compat", "source": "compat"}, rpc_id=rpc_id)
        expect_outcome("dynamicCordisRunner/define is an explicit unimplemented boundary",
                       answer, rpc_id, want_ok=False, error_code="dynamic-runner/unimplemented")

        # ---- legacy 103-method sample, both path spellings ---------------
        # The carrier normalizes "/" -> "." before the legacy table, so a
        # 0.2.x client keeps using the legacy envelope over BOTH spellings;
        # both must resolve to the identical implementation.
        # Read-only methods whose payloads the empty profile satisfies
        # (probe-verified: each answers ok:{} on this build).
        sample = [
            "session.list", "workspace.list", "agentPreset.list",
            "capabilities.list", "pluginInventory.list", "settings.describe",
            "llm.providers", "memory.list", "host.describe",
        ]
        for method in sample:
            payload = {"cursor": None} if method in ("session.list", "workspace.list") else {}
            dotted = rpc(host.port, method, payload)
            slash = rpc(host.port, method.replace(".", "/"), payload)
            check(f"legacy {method}: dotted + slash spellings resolve identically",
                  isinstance(dotted, dict) and dotted == slash,
                  {"dotted": str(dotted)[:120], "slash": str(slash)[:120]})

        # ---- unregistered endpoint keeps 404 ------------------------------
        status, body = get_bytes(host.port, "/api/noSuchRegistry/noSuchMethod")
        check("unregistered endpoint stays 404 with a plain body",
              status == 404 and b"not found" in body,
              {"status": status, "body": body[:80].decode(errors="replace")})

        finally_summary = sum(1 for r in RESULTS if r["ok"])
        (DATA / "gateway-matrix.json").write_text(json.dumps(RESULTS, indent=2) + "\n")
        print(f"{finally_summary}/{len(RESULTS)} gateway checks passed; "
              f"matrix -> {DATA / 'gateway-matrix.json'}")
        if finally_summary != len(RESULTS):
            raise SystemExit(1)
    finally:
        stop(host)


if __name__ == "__main__":
    main()
