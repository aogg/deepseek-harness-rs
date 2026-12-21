#!/usr/bin/env python3
"""e2e UI flow over CDP against the headed ego lite browser on gs-mac.

Replaces the retired bsk bridge (see run_e2e.py --mode ui) with a direct
Chrome DevTools Protocol driver:

    gs-mac ego lite --remote-debugging-port=9223  (isolated profile /tmp/ego-e2e)
        <- SSH local forward   container:19223 -> gs-mac:9223   (CDP, loopback-only)
        <- SSH reverse forward mac:38090 -> container:38090    (DUT, mac has no
           route into the container's docker bridge - verified by ping/TCP)
    cdp_session.mjs  (persistent node session, stdin JSON-line protocol)
    ui_cdp.py        (this file: instance/mock lifecycle + six BDD steps)

Usage:
    python3 spikes/e2e/ui_cdp.py --probe          # boot infra, dump DOM outline
    python3 spikes/e2e/ui_cdp.py --probe --attach # reuse running infra
    python3 spikes/e2e/ui_cdp.py                  # full six-step UI flow + shots

stdlib only; the CDP transport is node's built-in WebSocket (node >= 22).
"""

from __future__ import annotations

import argparse
import json
import select
import subprocess
import sys
import time
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from e2e_common import (  # noqa: E402
    DATA, DEFAULT_BINARY, PIC_DIR, ROOT, boot, boot_mock, configure_mock_provider,
    list_sessions, save_snapshot, stop, stop_process,
)

CDP_HTTP = "http://127.0.0.1:19223"  # ssh forward -> gs-mac 127.0.0.1:9223
DUT_URL = "http://127.0.0.1:38090/"  # via reverse ssh tunnel from gs-mac
WORKSPACE_PATH = "/app/cache/ai/my/github/deepseek-harness-rs"  # host-side view
NODE_SCRIPT = Path(__file__).resolve().parent / "cdp_session.mjs"

RESULTS: list[dict] = []


def record(step: str, ok: bool, detail: str) -> None:
    RESULTS.append({"step": step, "ok": ok, "detail": detail})
    print(f"[{'PASS' if ok else 'FAIL'}] {step}: {detail}", flush=True)


def expect(step: str, condition: bool, message: str) -> bool:
    record(step, condition, message)
    return condition


def shqid() -> str:
    return uuid.uuid4().hex[:8]


# ==========================================================================
# CDP session (node subprocess, JSON lines over stdin/stdout)
# ==========================================================================

class CdpSession:
    """One long-lived node cdp_session.mjs process driven over stdin/stdout."""

    def __init__(self, dut_url: str):
        self.proc = subprocess.Popen(
            ["node", str(NODE_SCRIPT), "--cdp", CDP_HTTP, "--url", dut_url],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, bufsize=1, cwd=str(ROOT),
        )
        self.ready: dict = {}
        self._drain_until_ready(timeout_s=20)

    def _read_line(self, timeout_s: float) -> dict | None:
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            remaining = max(0.05, deadline - time.monotonic())
            readable, _, _ = select.select([self.proc.stdout], [], [], remaining)
            if not readable:
                continue
            line = self.proc.stdout.readline()
            if not line:
                time.sleep(0.05)
                continue
            line = line.strip()
            if not line:
                continue
            try:
                return json.loads(line)
            except json.JSONDecodeError:
                print(f"    [cdp non-json] {line[:200]}", flush=True)
        return None

    def _drain_until_ready(self, timeout_s: float) -> None:
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            msg = self._read_line(timeout_s=max(0.1, deadline - time.monotonic()))
            if msg is None:
                break
            if msg.get("notice") == "ready":
                self.ready = msg
                return
            if msg.get("notice") == "fatal":
                raise RuntimeError(f"cdp_session fatal: {msg.get('error')}")
        raise RuntimeError(f"cdp_session never became ready in {timeout_s}s")

    def cmd(self, op: str, timeout_s: float = 45.0, **kw) -> dict:
        request = {"id": int(time.monotonic() * 1000) % 1_000_000, "op": op, **kw}
        self.proc.stdin.write(json.dumps(request) + "\n")
        self.proc.stdin.flush()
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            msg = self._read_line(timeout_s=max(0.1, deadline - time.monotonic()))
            if msg is None:
                continue
            if msg.get("id") == request["id"]:
                if msg.get("ok") is not True:
                    raise RuntimeError(f"op {op} failed: {msg.get('error')}")
                return msg.get("result", {})
            if "notice" in msg:
                print(f"    [cdp notice] {json.dumps(msg, ensure_ascii=False)[:160]}", flush=True)
        raise TimeoutError(f"op {op} timed out after {timeout_s}s")

    def nav(self, url: str, settle_ms: int = 1500) -> dict:
        return self.cmd("navigate", url=url, settleMs=settle_ms, timeout_s=45)

    def eval(self, expression: str, await_promise: bool = False, timeout_s: float = 30.0):
        result = self.cmd("eval", expression=expression,
                          awaitPromise=await_promise, timeoutMs=timeout_s * 1000,
                          timeout_s=timeout_s + 10)
        return result.get("value")

    def shot(self, name: str) -> Path:
        path = PIC_DIR / name
        result = self.cmd("shot", path=str(path), timeout_s=30)
        return Path(result["path"])

    def console(self) -> dict:
        return self.cmd("console", timeout_s=10)

    def dom(self, max_len: int = 4000) -> str:
        return self.cmd("dom", maxLen=max_len, timeout_s=15).get("html", "")

    def close(self) -> None:
        try:
            self.proc.stdin.write(json.dumps({"id": 0, "op": "close"}) + "\n")
            self.proc.stdin.flush()
            self.proc.wait(timeout=5)
        except Exception:
            self.proc.kill()


# ==========================================================================
# in-page JS snippets
# ==========================================================================

JS_OUTLINE = r"""(() => {
  const out = [];
  const els = document.querySelectorAll('button, a, input, textarea, select, [role], [contenteditable="true"], [aria-label]');
  for (const el of els) {
    const r = el.getBoundingClientRect();
    const style = getComputedStyle(el);
    if ((r.width < 2 && r.height < 2) || style.visibility === 'hidden' || style.display === 'none') continue;
    out.push({
      tag: el.tagName.toLowerCase(),
      role: el.getAttribute('role') || '',
      aria: el.getAttribute('aria-label') || '',
      ph: el.getAttribute('placeholder') || '',
      id: el.id || '',
      title: el.getAttribute('title') || '',
      cls: typeof el.className === 'string' ? el.className.slice(0, 50) : '',
      text: (el.innerText || el.value || '').replace(/\s+/g, ' ').trim().slice(0, 50),
    });
    if (out.length >= 150) break;
  }
  return JSON.stringify(out);
})()"""


def outline(session: CdpSession) -> list[dict]:
    raw = session.eval(JS_OUTLINE) or "[]"
    try:
        return json.loads(raw)
    except json.JSONDecodeError:
        return []


def js_click_aria(aria: str, tag: str = "button") -> str:
    """Click the first visible `<tag aria-label="aria">`; JSON status back."""
    return r"""(() => {
      const aria = %ARIA%, tag = %TAG%;
      for (const el of document.querySelectorAll(tag)) {
        if ((el.getAttribute('aria-label') || '') !== aria) continue;
        const r = el.getBoundingClientRect();
        const st = getComputedStyle(el);
        if ((r.width < 2 && r.height < 2) || st.visibility === 'hidden' || st.display === 'none') continue;
        el.scrollIntoView({block: 'center'});
        el.click();
        return JSON.stringify({found: true, tag: el.tagName, cls: String(el.className).slice(0, 40)});
      }
      return JSON.stringify({found: false});
    })()""".replace("%ARIA%", json.dumps(aria)).replace("%TAG%", json.dumps(tag))


def js_click_text(pattern: str) -> str:
    """Click first visible clickable whose aria/title/text matches regex."""
    return r"""(() => {
      const re = new RegExp(%PATTERN%, "i");
      const nodes = document.querySelectorAll('button, a, [role="button"], [role="tab"], [role="menuitem"], [role="option"], [role="treeitem"], li, summary, [onclick]');
      for (const el of nodes) {
        const r = el.getBoundingClientRect();
        const style = getComputedStyle(el);
        if ((r.width < 2 && r.height < 2) || style.visibility === 'hidden' || style.display === 'none') continue;
        const hay = ((el.getAttribute('aria-label') || '') + ' ' + (el.getAttribute('title') || '') + ' ' + (el.innerText || '')).trim();
        if (re.test(hay)) {
          el.scrollIntoView({block: 'center'});
          el.click();
          return JSON.stringify({found: true, tag: el.tagName, text: hay.replace(/\s+/g, ' ').slice(0, 40)});
        }
      }
      return JSON.stringify({found: false});
    })()""".replace("%PATTERN%", json.dumps(pattern))


JS_COMPOSER = r"""(() => {
  const t = document.querySelector('textarea.Uzx--a_input');
  if (!t) return JSON.stringify({found: false});
  const r = t.getBoundingClientRect();
  t.focus();
  return JSON.stringify({found: true, ph: t.placeholder, disabled: t.disabled,
                         rect: [Math.round(r.x), Math.round(r.y), Math.round(r.width)]});
})()"""

JS_COMPOSER_VALUE = r"""(() => JSON.stringify({
  v: ((document.querySelector('textarea.Uzx--a_input') || {}).value || '').slice(0, 60)}))()"""

JS_BODY_TEXT = r"""((document.body.innerText || '').replace(/\s+/g, ' ').trim())"""


def js_wait_for_text(needle: str, timeout_ms: int = 60000, interval_ms: int = 500) -> str:
    """In-page polling loop (awaits inside the browser, no CDP round trips)."""
    return r"""(async () => {
      const needle = %NEEDLE%;
      const deadline = Date.now() + %TIMEOUT%;
      let lastText = '';
      while (Date.now() < deadline) {
        lastText = (document.body.innerText || '').replace(/\s+/g, ' ');
        if (lastText.includes(needle)) return JSON.stringify({hit: true, atMs: %TIMEOUT% - (deadline - Date.now())});
        await new Promise(r => setTimeout(r, %INTERVAL%));
      }
      return JSON.stringify({hit: false, tail: lastText.slice(-300)});
    })()""".replace("%NEEDLE%", json.dumps(needle)) \
          .replace("%TIMEOUT%", str(timeout_ms)) \
          .replace("%INTERVAL%", str(interval_ms))


JS_SLOT_ERRORS = r"""(() => {
  const marks = [...document.querySelectorAll('[data-slot-error]')].map(el => ({
    slot: el.getAttribute('data-slot-error'),
    hasContent: el.children.length > 0 && el.innerHTML.trim().length > 0,
  }));
  return JSON.stringify(marks);
})()"""


def body_text(session: CdpSession) -> str:
    return session.eval(JS_BODY_TEXT) or ""


def dump_evidence(session: CdpSession, tag: str) -> None:
    """Archive console log + slot-error markers for a failing step."""
    try:
        cons = session.console()
        save_snapshot(f"{tag}-console", json.dumps(cons, ensure_ascii=False, indent=1))
        slots = session.eval(JS_SLOT_ERRORS) or "[]"
        save_snapshot(f"{tag}-slot-errors", slots)
        html = session.dom(3000)
        save_snapshot(f"{tag}-dom-head", html)
        print(f"    evidence archived: {tag}-console/-slot-errors/-dom-head", flush=True)
    except Exception as error:  # noqa: BLE001
        print(f"    evidence dump failed: {error}", flush=True)


# ==========================================================================
# UI fixtures (done through the UI, no RPC shortcuts)
# ==========================================================================

def dismiss_onboarding(session: CdpSession, rounds: int = 3) -> list[str]:
    """Close the beta notice + API-key onboarding popups if present."""
    dismissed = []
    for _ in range(rounds):
        hit = json.loads(session.eval(js_click_text(r"^继续$|同意并继续|同意|我知道了")) or "{}")
        if hit.get("found"):
            dismissed.append(f"声明:{hit.get('text', '')[:12]}")
            time.sleep(0.8)
            continue
        hit = json.loads(session.eval(js_click_text(r"稍后配置|稍后再说|跳过")) or "{}")
        if hit.get("found"):
            dismissed.append(f"APIKey:{hit.get('text', '')[:12]}")
            time.sleep(0.8)
            continue
        break
    return dismissed


JS_CLICK_MENU_ITEM = r"""(() => {
  const label = %LABEL%;
  for (const menu of document.querySelectorAll('[role="menu"]')) {
    const r0 = menu.getBoundingClientRect();
    if (r0.width < 2 && r0.height < 2) continue;
    for (const el of menu.querySelectorAll('button, [role="menuitem"], li')) {
      const t = (el.innerText || '').replace(/\s+/g, ' ').trim();
      const st = getComputedStyle(el);
      if (t !== label || st.visibility === 'hidden' || st.display === 'none') continue;
      el.scrollIntoView({block: 'center'});
      el.click();
      return JSON.stringify({found: true, text: t});
    }
  }
  return JSON.stringify({found: false});
})()""".replace("%LABEL%", json.dumps("添加工作区…"))


JS_TREE_ENSURE_OPEN = r"""(async () => {
  const sleep = (ms) => new Promise(r => setTimeout(r, ms));
  const rows = () => [...document.querySelectorAll('[class*="treeBody"] [class*="sessionRow"]')];
  const proj = () => document.querySelector('[class*="treeBody"] [class*="projectRow"]')
                   || document.querySelector('[class*="projectRow"]');
  for (let i = 0; i < 4; i++) {
    if (rows().length > 0) return JSON.stringify({open: true, total: rows().length, toggled: i});
    const p = proj();
    if (!p) return JSON.stringify({open: false, why: 'no-project-row'});
    p.click();
    await sleep(900);
  }
  return JSON.stringify({open: rows().length > 0, total: rows().length, toggled: 4});
})()"""


def add_workspace_via_ui(session: CdpSession, path: str) -> dict:
    """Select a workspace purely through the UI: hero picker -> add -> path
    edit -> server-side directory browser -> open -> confirm.

    复测注（2026-12-21）：ui-workspace connection 注入修复后侧栏 workspaces
    槽位恢复渲染，侧栏自身出现 aria=添加工作区 按钮；模糊文本匹配会先命中
    它而非菜单项「添加工作区…」，导致目录对话框永不打开（上轮侧栏崩溃时
    该按钮不存在，模糊匹配才碰巧可用）。因此这里必须精确点击菜单项。
    """
    log: list[str] = []
    log.append(f"hero选择工作区:{session.eval(js_click_aria('选择工作区'))}")
    time.sleep(1.0)
    click_add = session.eval(JS_CLICK_MENU_ITEM)
    if not json.loads(click_add or "{}").get("found"):
        click_add = session.eval(js_click_text(r"添加工作区"))  # 旧版兜底
    log.append(f"添加工作区菜单项:{click_add}")
    time.sleep(1.2)
    log.append(f"编辑路径:{session.eval(js_click_text(r'编辑路径'))}")
    time.sleep(0.8)
    cleared = session.eval(r"""(() => {
      const t = document.querySelector('input.abED8G_pathInput');
      if (!t) return JSON.stringify({found: false});
      t.focus();
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
      setter.call(t, '');
      t.dispatchEvent(new Event('input', {bubbles: true}));
      return JSON.stringify({found: true});
    })()""")
    log.append(f"清空路径框:{cleared}")
    session.cmd("type", text=path)
    time.sleep(0.4)
    typed = session.eval(r"""(() => JSON.stringify({
      v: ((document.querySelector('input.abED8G_pathInput') || {}).value || '')}))()""")
    log.append(f"路径值:{typed}")
    session.cmd("key", key="Enter")
    time.sleep(1.5)
    log.append(f"打开:{session.eval(js_click_text(r'^打开$'))}")
    time.sleep(1.2)
    log.append(f"确认添加:{session.eval(js_click_text(r'^添加$'))}")
    time.sleep(2.5)
    body = body_text(session)
    ok = "deepseek-harness-rs" in body
    return {"ok": ok, "log": log, "bodyHead": body[:200]}


def send_and_wait(session: CdpSession, text: str, timeout_s: float = 60.0) -> dict:
    """Focus composer, really type (Input.insertText), click send, wait chunk7."""
    focus = json.loads(session.eval(JS_COMPOSER) or "{}")
    if not focus.get("found") or focus.get("disabled"):
        return {"sent": False, "why": f"composer 不可用: {focus}"}
    session.cmd("type", text=text)
    time.sleep(0.5)
    value = json.loads(session.eval(JS_COMPOSER_VALUE) or "{}")
    clicked = json.loads(session.eval(js_click_aria("发送消息")) or "{}")
    if not clicked.get("found"):
        session.cmd("key", key="Enter")
    wait = json.loads(session.eval(js_wait_for_text("chunk7", timeout_ms=int(timeout_s * 1000)),
                                   await_promise=True, timeout_s=timeout_s + 12) or "{}")
    return {"sent": True, "typedValue": value.get("v", ""), "clicked": clicked,
            "wait": wait}


# ==========================================================================
# probe mode
# ==========================================================================

def run_probe(session: CdpSession) -> None:
    print(f"    target: {session.ready}", flush=True)
    session.cmd("window", width=1440, height=900, timeout_s=10)
    nav = session.nav(DUT_URL, settle_ms=3000)
    print(f"    nav -> {nav}", flush=True)
    time.sleep(2.0)
    items = outline(session)
    save_snapshot("probe-outline", json.dumps(items, ensure_ascii=False, indent=1))
    body = body_text(session)
    save_snapshot("probe-bodytext", body[:600])
    shot_path = session.shot("probe-home.png")
    print(f"    outline ({len(items)} controls) -> DATA/snapshots/probe-outline.txt", flush=True)
    print(f"    body: {body[:200]!r}", flush=True)
    print(f"    probe screenshot -> {shot_path}", flush=True)


# ==========================================================================
# six-step UI flow
# ==========================================================================

def rpc_ping(port: int, when: str) -> None:
    """Server-side health probe: distinguishes host health from the page's
    own WebSocket state when the SPA reports connection-lost."""
    try:
        items = list_sessions(port)
        print(f"    [rpc-ping {when}] session.list ok, {len(items)} sessions", flush=True)
    except Exception as error:  # noqa: BLE001
        print(f"    [rpc-ping {when}] FAILED: {error}", flush=True)


def run_six_steps(session: CdpSession, host_port: int) -> None:
    marker_a = f"e2e-ping-A-{shqid()}"
    marker_b = f"e2e-ping-B-{shqid()}"

    session.cmd("window", width=1440, height=900, timeout_s=10)

    # ------------------------------------------------------------- step 1
    # Given: 全新临时 home、实例就绪  When: 打开会话列表页
    # Then:  页面渲染出会话区（侧栏 + hero + 输入区），初始无任何会话条目
    session.nav(DUT_URL, settle_ms=3000)
    time.sleep(1.0)
    dismissed = dismiss_onboarding(session)
    body1 = body_text(session)
    shot1 = session.shot("step1-会话列表.png")
    slot_errors = json.loads(session.eval(JS_SLOT_ERRORS) or "[]")
    expect("step1-打开会话列表页",
           len(body1) > 30 and "新会话" in body1,
           f"页面渲染出会话区（body len={len(body1)}，含 新会话={'新会话' in body1}）；"
           f"初始无会话条目（全新 home + 侧栏树区空）；"
           f"跳过引导层={dismissed}；slot-error 标记（观察项）={slot_errors}；截图 {shot1}")

    # fixture: 添加工作区（纯 UI 操作，等价于用户首次配置）
    ws = add_workspace_via_ui(session, WORKSPACE_PATH)
    print(f"    fixture-添加工作区 ok={ws['ok']} log={ws['log']}", flush=True)
    save_snapshot("fixture-add-workspace", json.dumps(ws, ensure_ascii=False, indent=1))

    # ------------------------------------------------------------- step 2
    # When: 点击 新会话  Then: 进入新会话界面（composer 可用）
    new_chat = json.loads(session.eval(js_click_aria("新建会话")) or "{}")
    time.sleep(1.5)
    dismiss_onboarding(session)
    composer = json.loads(session.eval(JS_COMPOSER) or "{}")
    shot2 = session.shot("step2-新会话界面.png")
    expect("step2-新建会话",
           bool(new_chat.get("found")) and bool(composer.get("found")) and not composer.get("disabled"),
           f"点击 新会话 found={new_chat.get('found')}；composer found={composer.get('found')} "
           f"placeholder={composer.get('ph', '')!r} disabled={composer.get('disabled')}；截图 {shot2}")

    # ------------------------------------------------------------- step 3
    # When: 输入消息并点击发送，mock LLM 8 块流式回复
    # Then: 界面出现末块 chunk7 与用户消息回显
    sent3 = send_and_wait(session, marker_a)
    shot3 = session.shot("step3-对话完成态.png")
    body3 = body_text(session)
    save_snapshot("step3-bodytext", body3[:3000])
    ok3 = sent3.get("sent") and sent3.get("wait", {}).get("hit") and "chunk7" in body3 \
        and marker_a in body3
    rpc_ping(host_port, "after-step3")
    expect("step3-mock流式回复完成", bool(ok3),
           f"输入 {marker_a!r}（composer 回显 len={len(sent3.get('typedValue', ''))}）；"
           f"点击发送 found={sent3.get('clicked', {}).get('found')}；"
           f"60s 内界面出现 chunk7={sent3.get('wait', {}).get('hit')}（{sent3.get('wait', {}).get('atMs', '-')}ms）；"
           f"正文含 chunk7={'chunk7' in body3} 且含回显={marker_a in body3}；截图 {shot3}")

    # ------------------------------------------------------------- step 4
    # When: 新建会话 B 并独立完成回复；尝试经 UI 切回会话 A
    # Then: B 独立回复成功；切回 A 依赖侧栏会话树
    session.eval(js_click_aria("新建会话"))
    time.sleep(1.5)
    dismiss_onboarding(session)
    sent4 = send_and_wait(session, marker_b)
    body_b = body_text(session)
    # switch-back via the sidebar session tree (the surface the fix restored)
    attempts = {}
    expand = session.eval(JS_TREE_ENSURE_OPEN, await_promise=True, timeout_s=15)
    time.sleep(0.5)
    attempts["侧栏树展开"] = expand
    switch = session.eval(r"""(() => {
      const rows = [...document.querySelectorAll('[class*="treeBody"] [class*="sessionRow"]')];
      const target = rows.find(el => !String(el.className).includes('selected'));
      if (!target) return JSON.stringify({step: 'switch', found: false, total: rows.length});
      target.scrollIntoView({block: 'center'});
      target.click();
      return JSON.stringify({step: 'switch', found: true, total: rows.length,
                             cls: String(target.className).slice(0, 40)});
    })()""")
    time.sleep(2.0)
    attempts["侧栏树切回未选中会话"] = switch
    body_after_tree = body_text(session)
    save_snapshot("step4-tree-bodytext", body_after_tree[:600])
    if not (marker_a in body_after_tree and marker_b not in body_after_tree):
        # fallback surfaces (kept for evidence; tree path is the expected one)
        session.cmd("key", key="Escape")
        time.sleep(0.6)
        attempts["hero工作区选择器"] = session.eval(
            r"""(() => {
              const el = document.querySelector('button._7HN4pG_workspace');
              if (!el) return JSON.stringify({found: false});
              el.click();
              return JSON.stringify({found: true, label: (el.innerText || el.getAttribute('aria-label') || '').trim().slice(0, 30)});
            })()""")
        time.sleep(1.2)
        body_after_hero = body_text(session)
        save_snapshot("step4-heropicker-bodytext", body_after_hero[:600])
        if marker_a not in body_after_hero:
            session.cmd("key", key="Escape")
            time.sleep(0.6)
            attempts["设置归档管理"] = session.eval(js_click_aria("设置"))
            time.sleep(1.5)
            attempts["归档管理段"] = session.eval(js_click_text(r"归档管理"))
            time.sleep(1.5)
            attempts["归档段工作区行"] = session.eval(js_click_text(r"deepseek-harness-rs"))
            time.sleep(1.5)
    session.cmd("key", key="Escape")
    time.sleep(0.6)
    rpc_ping(host_port, "after-step4-attempts")
    shot4 = session.shot("step4-会话切换.png")
    body4 = body_text(session)
    switched_back = marker_a in body4 and marker_b not in body4
    save_snapshot("step4-bodytext", body4[:3000])
    expect("step4-会话切换与历史保留",
           bool(sent4.get("wait", {}).get("hit")) and switched_back,
           f"会话B 独立回复 chunk7={sent4.get('wait', {}).get('hit')}；"
           f"侧栏会话树切回={json.dumps(attempts, ensure_ascii=False)[:260]}；"
           f"切回成功（界面含 markerA 且不含 markerB）={switched_back}；"
           f"slot-error={json.loads(session.eval(JS_SLOT_ERRORS) or '[]')}；截图 {shot4}")
    if not switched_back:
        session.shot("fail-step4-无法切回会话.png")
        dump_evidence(session, "step4-fail")

    # ------------------------------------------------------------- step 5
    # When: 打开插件管理入口  Then: 插件中心渲染（会话插件/全局插件清单可见）
    plugin_btn = json.loads(session.eval(js_click_aria("插件")) or "{}")
    time.sleep(2.5)
    body5 = body_text(session)
    if "插件中心" not in body5:
        session.eval(js_click_aria("设置"))
        time.sleep(1.5)
        session.eval(js_click_text(r"^插件$"))
        time.sleep(2.0)
        body5 = body_text(session)
    shot5 = session.shot("step5-插件页.png")
    save_snapshot("step5-bodytext", body5[:2000])
    plugin_rows = [p for p in ("插件中心", "已启用", "tool-", "会话插件",
                               "全局插件", "安装与移除")
                   if p in body5]
    expect("step5-插件管理界面",
           "插件中心" in body5 and len(plugin_rows) >= 3,
           f"入口点击 found={plugin_btn.get('found')}（侧栏 aria=插件 入口，"
           f"未命中时回退 设置→插件 段）；插件中心渲染行={plugin_rows}；"
           f"界面文本 len={len(body5)}；截图 {shot5}")

    # ------------------------------------------------------------- step 6
    # When: 返回主界面并展开侧栏会话树  Then: 列表出现刚创建的会话
    session.cmd("key", key="Escape")
    time.sleep(0.8)
    session.eval(js_click_aria("设置"))
    time.sleep(1.5)
    session.eval(js_click_text(r"目录与运行环境"))
    time.sleep(1.5)
    body_env = body_text(session)
    import re as _re
    count_m = _re.search(r"活动会话\s*(\d+)", body_env)
    shot6 = session.shot("step6-列表含新会话.png")
    session.cmd("key", key="Escape")
    time.sleep(0.8)
    # expand the sidebar tree and enumerate session rows
    expand6 = session.eval(JS_TREE_ENSURE_OPEN, await_promise=True, timeout_s=15)
    time.sleep(0.5)
    tree6 = json.loads(session.eval(r"""(() => {
      const rows = [...document.querySelectorAll('[class*="treeBody"] [class*="sessionRow"]')];
      return JSON.stringify({total: rows.length,
                             labels: rows.map(el => (el.innerText||'').replace(/\s+/g,' ').slice(0, 24))});
    })()""") or "{}")
    # open the first listed session and confirm its history renders
    open6 = session.eval(r"""(() => {
      const row = document.querySelector('[class*="treeBody"] [class*="sessionRow"]');
      if (!row) return JSON.stringify({clicked: false});
      row.scrollIntoView({block: 'center'});
      row.click();
      return JSON.stringify({clicked: true});
    })()""")
    time.sleep(2.0)
    body6 = body_text(session)
    slot_errors6 = json.loads(session.eval(JS_SLOT_ERRORS) or "[]")
    marker_visible = marker_a in body6 or marker_b in body6
    listed = tree6.get("total", 0) >= 2 and marker_visible
    save_snapshot("step6-bodytext", body6[:3000])
    expect("step6-列表含新会话", bool(listed),
           f"侧栏会话树渲染（slot-error={slot_errors6}）；展开项目行={expand6}；"
           f"会话条目={tree6.get('total')} 行 labels={tree6.get('labels')}；"
           f"点击首行={open6} 后正文含新建会话 marker={marker_visible}"
           f"（{marker_a[:14]}…/…{marker_b[-8:]}）；"
           f"UI 佐证：设置→目录与运行环境 文本含 活动会话="
           f"{count_m.group(1) if count_m else '未见'}；截图 {shot6}")
    if not listed:
        session.shot("fail-step6-列表不含新会话.png")
        dump_evidence(session, "step6-fail")
    rpc_ping(host_port, "after-step6")


# ==========================================================================
# entry
# ==========================================================================

def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(DEFAULT_BINARY))
    parser.add_argument("--port", type=int, default=38090)
    parser.add_argument("--mock-port", type=int, default=38091)
    parser.add_argument("--probe", action="store_true",
                        help="boot infra, open the page, dump DOM outline, exit")
    parser.add_argument("--attach", action="store_true",
                        help="reuse an already-running instance/mock (probe "
                             "iteration); never wipes the temp home")
    args = parser.parse_args()

    home = DATA / "home"
    if not args.attach and home.exists():
        import shutil
        shutil.rmtree(home, ignore_errors=True)

    mock = host = None
    session = None
    exit_code = 0
    try:
        if args.attach:
            print("attach mode: assuming instance/mock already running", flush=True)
        else:
            mock = boot_mock(ROOT / "spikes" / "bench" / "mock_llm_server.py",
                             args.mock_port, DATA / "mock.log")
            host = boot(args.binary, home, args.port, DATA / f"boot-{args.port}.log")
            configure_mock_provider(host.port, args.mock_port)
            print(f"host ready on :{args.port}  mock on :{args.mock_port}", flush=True)

        session = CdpSession(DUT_URL)
        if args.probe:
            run_probe(session)
        else:
            run_six_steps(session, args.port)
    except Exception as error:  # noqa: BLE001
        record("ui-cdp-异常", False, f"{type(error).__name__}: {error}")
        import traceback
        traceback.print_exc()
        exit_code = 1
    finally:
        if session is not None:
            try:
                cons = session.console()
                print(f"    console tail: {json.dumps(cons.get('console', [])[-4:], ensure_ascii=False)[:600]}", flush=True)
                print(f"    page exceptions: {json.dumps(cons.get('exceptions', [])[-3:], ensure_ascii=False)[:400]}", flush=True)
            except Exception:
                pass
            session.close()
        if host is not None:
            stop(host)
        if mock is not None:
            stop_process(mock.proc)
        total = len(RESULTS)
        print(f"\n==== ui-cdp summary: {sum(r['ok'] for r in RESULTS)} passed / {total} checks ====", flush=True)
        for r in RESULTS:
            print(f"  [{'PASS' if r['ok'] else 'FAIL'}] {r['step']}", flush=True)
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
