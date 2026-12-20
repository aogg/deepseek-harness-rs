#!/usr/bin/env python3
"""deepseek-harness-rs e2e UI-flow suite: API verification + headed-browser flow.

Usage (from the repo root or anywhere):
    python3 spikes/e2e/run_e2e.py --mode api            # RPC-level flow, always runnable
    python3 spikes/e2e/run_e2e.py --mode ui             # bsk-driven ego lite flow + screenshots
    python3 spikes/e2e/run_e2e.py --mode both           # default
    python3 spikes/e2e/run_e2e.py --mode ui --browser-wait-min 5

Every step is BDD-annotated and asserts with messages that embed the checked
expressions. UI mode drives the gs-mac ego lite headed browser through the
bsk CLI (relayed over http-shell into the browser-skill-server container) and
saves numbered screenshots to /code/www/.dsh/tmp/e2e/pic/. When the browser is
unreachable the script fails loudly with the evidence — it never fabricates
screenshots.

stdlib only; no third-party dependencies.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import time
import traceback
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from e2e_common import (  # noqa: E402
    BSK_BIN, BSK_CONTAINER, DATA, DEFAULT_BINARY, ROOT, BrowserUnavailable,
    Host, MockLlm, bsk_browsers, bsk_exec, bsk_screenshot, bsk_session_start,
    bsk_status, boot, boot_mock, configure_mock_provider, count_events,
    http_shell_run, list_sessions, prompt_once, remote, require_browser, rpc,
    save_snapshot, save_screenshot, shquote, snapshot_refs, stop,
    stop_process, wait_for_assistant_text,
)

PUB_URL_DEFAULT = "http://172.19.0.199:{port}"  # this container's address as seen from gs-mac

RESULTS: list[dict] = []


# --------------------------------------------------------------------------
# tiny assertion/report framework
# --------------------------------------------------------------------------

def record(step: str, ok: bool, detail: str) -> None:
    RESULTS.append({"step": step, "ok": ok, "detail": detail})
    mark = "PASS" if ok else "FAIL"
    print(f"[{mark}] {step}: {detail}", flush=True)


def expect(step: str, condition: bool, message: str) -> bool:
    record(step, condition, message)
    return condition


def shqid() -> str:
    return uuid.uuid4().hex[:8]


# ==========================================================================
# API mode — the flow asserted over the public HTTP RPC surface
# ==========================================================================

def run_api_mode(host: Host) -> None:
    port = host.port

    # ------------------------------------------------------------- step a
    # Given: 全新独立临时 home，宿主刚就绪
    # When:  GET/POST 会话列表接口 session.list
    # Then:  列表为空（初始无任何会话）
    items = list_sessions(port)
    expect("a-会话列表初始为空", items == [],
           f"session.list items == [] (len={len(items)}, items={items!r})")

    # ------------------------------------------------------------- step b
    # When:  session.create 新建会话
    # Then:  返回非空 sessionId，且磁盘上出现对应会话目录
    created = rpc(port, "session.create", {})
    session_a = created.get("sessionId", "")
    expect("b-新建会话返回sessionId", bool(session_a),
           f"session.create -> {created!r}; bool(sessionId)={bool(session_a)}")
    sessions_root = host.home / "sessions"
    on_disk = [str(p.relative_to(sessions_root)) for p in sessions_root.rglob("*")
               if p.is_dir()] if sessions_root.is_dir() else []
    expect("b-会话目录落盘", any(session_a[:8] in rel for rel in on_disk),
           f"home/sessions 子目录包含 sessionId 前缀 {session_a[:8]!r}; "
           f"实际目录={on_disk[:6]!r}")

    # ------------------------------------------------------------- step c
    # When:  session.prompt 发送 "e2e-ping-A"，mock LLM 以 8 块 SSE 流式回复
    # Then:  history 中出现 assistant/message，文本含末块 chunk7（mock 首块
    #        delta 只带 role、内容为空，正文从 chunk1 起）
    base_seq = count_events(port, session_a)
    prompt_once(port, session_a, "e2e-ping-A")
    text_a = wait_for_assistant_text(port, session_a, base_seq, "chunk7")
    expect("c-mock流式回复完成",
           len(text_a) > 0 and "chunk7" in text_a,
           f"assistant 文本非空且含末块 chunk7 (len={len(text_a)}, "
           f"head={text_a[:60]!r})")

    # ------------------------------------------------------------- step d
    # When:  新建会话 B 并发送 "e2e-ping-B"，随后切回会话 A
    # Then:  B 的回复独立完成；切回 A 后历史完整（隔离性）
    created_b = rpc(port, "session.create", {})
    session_b = created_b.get("sessionId", "")
    base_b = count_events(port, session_b)
    prompt_once(port, session_b, "e2e-ping-B")
    text_b = wait_for_assistant_text(port, session_b, base_b, "chunk7")
    expect("d-会话B独立回复", len(text_b) > 0 and "chunk7" in text_b,
           f"会话B assistant 文本非空且含 chunk7 (head={text_b[:60]!r})")
    history_a_again = rpc(port, "session.history",
                          {"sessionId": session_a, "maxMessages": 100})
    events_a = history_a_again.get("events", [])
    kinds = [e.get("event", {}).get("type") for e in events_a]
    expect("d-切回会话A历史完整",
           "chunk7" in json.dumps(events_a, ensure_ascii=False)
           and "assistant/message" in kinds,
           f"切回后 A 事件类型={kinds!r}，仍含 chunk7")

    # ------------------------------------------------------------- step e
    # When:  访问插件管理面（Typert 远端 pluginManager / remoteRegistry）
    # Then:  listPlugins 与 remoteRegistry/list 均 ok=true
    answer = remote(port, "pluginManager", "listPlugins")
    value_json = json.dumps(answer.get("value"), ensure_ascii=False)
    expect("e-pluginManager/listPlugins ok", answer.get("ok") is True,
           f"RemoteOutcome ok={answer.get('ok')!r} "
           f"(value[:120]={value_json[:120]!r})")
    plugins_value = answer.get("value") or []
    plugin_count = len(plugins_value) if isinstance(plugins_value, list) else -1
    expect("e-插件清单可枚举", plugin_count >= 0,
           f"listPlugins 返回 {plugin_count} 个插件")
    answer2 = remote(port, "remoteRegistry", "list")
    expect("e-remoteRegistry/list ok", answer2.get("ok") is True,
           f"RemoteOutcome ok={answer2.get('ok')!r}")

    # ------------------------------------------------------------- step f
    # When:  重命名会话 A 再拉取 session.list
    # Then:  列表同时包含会话 A 与 B（新会话出现在列表）
    renamed_title = f"e2e-流程-会话A-{shqid()}"
    rpc(port, "session.rename", {"sessionId": session_a, "title": renamed_title})
    items = list_sessions(port)
    got_ids = {str(it.get("sessionId") or it.get("id") or "") for it in items}
    got_titles = json.dumps(items, ensure_ascii=False)
    expect("f-列表包含新会话A与B",
           session_a in got_ids and session_b in got_ids,
           f"session.list 共 {len(items)} 条；A={session_a[:8]} in ids="
           f"{session_a in got_ids}, B={session_b[:8]} in ids="
           f"{session_b in got_ids}")
    expect("f-重命名标题可见", renamed_title in got_titles,
           f"列表 JSON 含标题 {renamed_title!r}={renamed_title in got_titles}")

    # Persist machine-readable state for the report (inside gitignored DATA).
    state = {
        "sessionIdA": session_a, "sessionIdB": session_b,
        "renamedTitle": renamed_title,
        "replyA": text_a[:200], "replyB": text_b[:200],
        "pluginCount": plugin_count,
        "listItems": len(items),
    }
    out = DATA / "api-flow-state.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(state, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"    api-flow state -> {out}", flush=True)


# ==========================================================================
# UI mode — headed ego lite browser through bsk over http-shell
# ==========================================================================

class UiDriver:
    """Snapshot-driven bsk driver; every round trip is one http-shell call."""

    def __init__(self, url: str):
        self.url = url
        self.sid = ""

    def _run(self, inner: str, timeout_s: float = 120.0) -> str:
        return http_shell_run(
            f"docker exec {BSK_CONTAINER} sh -c {shquote(inner)}\n",
            timeout_s=timeout_s)

    def start(self) -> None:
        self.sid = bsk_session_start()
        print(f"    bsk session id = {self.sid}", flush=True)

    def stop(self) -> None:
        if self.sid:
            try:
                self._run(f"{BSK_BIN} session stop {self.sid} 2>&1", timeout_s=30)
            except RuntimeError as error:
                print(f"    WARN session stop: {error}", flush=True)
            self.sid = ""

    def nav(self, wait_s: str = "networkidle") -> str:
        return self._run(
            f"{BSK_BIN} navigate {self.url} --session {self.sid} "
            f"--wait-until {wait_s} --timeout 30s 2>&1; "
            f"{BSK_BIN} snapshot --session {self.sid} 2>&1")

    def snap(self) -> str:
        return self._run(f"{BSK_BIN} snapshot --session {self.sid} 2>&1")

    def click_ref(self, ref: str) -> str:
        return self._run(
            f"{BSK_BIN} click {ref} --session {self.sid} 2>&1; "
            f"{BSK_BIN} snapshot --session {self.sid} 2>&1")

    def click_first(self, snapshot: str, keywords: str) -> tuple[str | None, str]:
        refs = snapshot_refs(snapshot, keywords)
        if not refs:
            return None, snapshot
        out = self.click_ref(refs[0])
        return refs[0], out

    def fill_and_send(self, snapshot: str, message: str) -> str:
        refs = snapshot_refs(snapshot, r"textbox|textarea|input|提问|输入|消息")
        if not refs:
            raise RuntimeError(
                f"snapshot 中未找到输入框（关键词 textbox|textarea|input|提问|输入|消息）"
                f"，快照已存档")
        out = self._run(
            f"{BSK_BIN} fill {refs[0]} --value {shquote(message)} "
            f"--session {self.sid} 2>&1; "
            f"{BSK_BIN} press Enter --session {self.sid} 2>&1")
        return out

    def shot(self, name: str) -> Path:
        png = bsk_screenshot(self.sid, f"/tmp/dsh-e2e-{name.replace(' ', '_')}.png")
        return save_screenshot(name, png)

    def wait_reply_in_ui(self, needle: str, timeout_s: float = 60.0) -> str:
        """Poll aria snapshots until the mock reply text shows up."""
        deadline = time.monotonic() + timeout_s
        snap = ""
        while time.monotonic() < deadline:
            time.sleep(2.0)
            snap = self.snap()
            if needle in snap:
                return snap
        return snap


def run_ui_mode(port: int, public_url: str) -> None:
    # Reachability gate: hard, evidence-backed failure when offline.
    browsers = require_browser()
    print(f"    browsers online: {browsers}", flush=True)

    driver = UiDriver(public_url)
    driver.start()
    try:
        _ui_flow(driver)
    finally:
        driver.stop()


def _ui_flow(d: UiDriver) -> None:
    marker = f"e2e-ping-{shqid()}"

    # ------------------------------------------------------------- step a
    # Given: 被测实例已就绪；When: 打开会话列表页; Then: 列表页渲染出会话区
    snap = d.nav()
    save_snapshot("step1-列表", snap)
    d.shot("step1-会话列表.png")
    expect("a-打开会话列表页", bool(snap.strip()),
           f"aria snapshot 非空 (len={len(snap)})，已存档 step1-列表.txt")

    # ------------------------------------------------------------- step b
    # When: 点击 新建会话; Then: 出现新会话界面（输入框可用）
    ref, snap = d.click_first(snap, r"新建|新会话|新对话|new\s*(chat|session)|＋")
    save_snapshot("step2-新会话", snap)
    d.shot("step2-新会话界面.png")
    expect("b-新建会话", ref is not None,
           f"点击了新建控件 {ref!r}" if ref else
           "snapshot 未找到 新建/新会话/新对话 控件（现象已截图存档）")

    # ------------------------------------------------------------- step c
    # When: 发送消息并等待 mock 流式回复完成; Then: 界面出现 chunk7 末块
    try:
        d.fill_and_send(snap, marker)
    except RuntimeError as error:
        record("c-发送消息", False, str(error))
        d.shot("fail-step3-发送消息.png")
        raise
    final_snap = d.wait_reply_in_ui("chunk7", timeout_s=60.0)
    save_snapshot("step3-对话完成", final_snap)
    d.shot("step3-对话完成态.png")
    expect("c-对话完成态", "chunk7" in final_snap,
           f"60s 内界面出现 mock 末块 chunk7={ 'chunk7' in final_snap }"
           f"（消息 {marker!r}）")

    # ------------------------------------------------------------- step d
    # When: 切到另一个会话再切回; Then: 原会话内容保留
    ref, snap = d.click_first(snap, r"新建|新会话|新对话|new\s*(chat|session)|＋")
    if ref:
        snap = d.fill_and_send(snap, marker + "-B")
        d.wait_reply_in_ui("chunk7", timeout_s=60.0)
        # switch back: click the first session entry mentioning our marker
        ref2, snap = d.click_first(snap, marker.replace("-", r"\-") + r"|会话")
    save_snapshot("step4-会话切换", snap)
    d.shot("step4-会话切换.png")
    expect("d-会话切换", marker in snap,
           f"切回后界面仍见首条消息 {marker!r}={marker in snap}")

    # ------------------------------------------------------------- step e
    # When: 打开插件管理/设置入口; Then: 出现插件或设置界面
    ref, snap = d.click_first(snap, r"设置|插件|settings|plugin|扩展")
    save_snapshot("step5-插件设置页", snap)
    d.shot("step5-插件页.png")
    expect("e-插件管理界面", ref is not None,
           f"点击了设置/插件入口 {ref!r}" if ref else
           "snapshot 未找到 设置/插件 入口（现象已截图存档，不做代码修复）")

    # ------------------------------------------------------------- step f
    # When: 返回会话列表; Then: 列表出现刚创建的会话
    ref, snap = d.click_first(
        snap, r"会话列表|sessions|返回|侧栏|sidebar|会话")
    if "chunk7" not in snap and marker not in snap:
        snap = d.nav()
    save_snapshot("step6-列表含新会话", snap)
    d.shot("step6-列表含新会话.png")
    expect("f-列表含新会话", marker in snap,
           f"会话列表界面含新会话标识 {marker!r}={marker in snap}")


# ==========================================================================
# entry
# ==========================================================================

def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(DEFAULT_BINARY))
    parser.add_argument("--port", type=int, default=38090)
    parser.add_argument("--mock-port", type=int, default=38091)
    parser.add_argument("--mode", choices=["api", "ui", "both"], default="both")
    parser.add_argument("--public-url", default=None,
                        help="URL the browser uses to reach the instance "
                             "(default http://172.19.0.199:<port>)")
    parser.add_argument("--browser-wait-min", type=float, default=0.0,
                        help="minutes to wait for a browser extension to come "
                             "online before failing UI mode")
    parser.add_argument("--keep-host", action="store_true",
                        help="leave the host running after the run")
    args = parser.parse_args()

    home = DATA / "home"
    # Fresh home per run: deterministic empty session list for step a.
    if home.exists():
        import shutil
        shutil.rmtree(home, ignore_errors=True)

    mock = host = None
    exit_code = 0
    try:
        mock = boot_mock(ROOT / "spikes" / "bench" / "mock_llm_server.py",
                         args.mock_port, DATA / "mock.log")
        host = boot(args.binary, home, args.port, DATA / f"boot-{args.port}.log")
        configure_mock_provider(host.port, args.mock_port)
        print(f"host ready on :{args.port}  mock on :{args.mock_port}  "
              f"home={home}", flush=True)

        if args.mode in ("api", "both"):
            try:
                run_api_mode(host)
            except Exception as error:  # noqa: BLE001 — report, don't crash
                record("api-mode-异常", False,
                       f"{type(error).__name__}: {error}")
                traceback.print_exc()
                exit_code = 1

        if args.mode in ("ui", "both"):
            public_url = args.public_url or PUB_URL_DEFAULT.format(port=args.port)
            try:
                run_ui_mode(host.port, public_url)
            except BrowserUnavailable as error:
                record("ui-mode-浏览器不可达", False, str(error))
                exit_code = exit_code or 3
            except Exception as error:  # noqa: BLE001
                record("ui-mode-异常", False, f"{type(error).__name__}: {error}")
                traceback.print_exc()
                exit_code = exit_code or 1
    finally:
        if host is not None and not args.keep_host:
            stop(host)
        if mock is not None:
            stop_process(mock.proc)
        print(f"\n==== e2e summary: {sum(r['ok'] for r in RESULTS)} passed / "
              f"{len(RESULTS)} checks ====", flush=True)
        for r in RESULTS:
            print(f"  [{'PASS' if r['ok'] else 'FAIL'}] {r['step']}", flush=True)
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
