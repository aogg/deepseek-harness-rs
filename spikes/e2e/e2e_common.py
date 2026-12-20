#!/usr/bin/env python3
"""Shared helpers for the deepseek-harness-rs e2e UI-flow test suite.

Two halves:

- Host/mock lifecycle, adapted from spikes/bench/common.py and
  spikes/compat-tests/compat_common.py: boots the real release binary with an
  independent gitignored temp home (.dsh/tmp/e2e-data/), waits with the
  two-stage readiness probe (HTTP 200 on GET /, then a real
  POST /api/session.list round trip), then talks the wire grammars:
    rpc():    legacy client-request envelope  -> POST /api/<method>
    remote(): Typert Remote envelope          -> POST /api/<ns>/<method>

- bsk bridge: the headed ego lite browser lives on gs-mac and is driven
  through the browser-skill bsk CLI, which only exists inside the
  browser-skill-server docker container. Every bsk command is relayed by
  POSTing a command file to the http-shell service (see
  my/github/dockerfiles/golang/http_shell). Screenshots are produced inside
  the container with `bsk screenshot --out`, then base64-dumped over the same
  channel and decoded into the local PIC_DIR.

stdlib only; no third-party dependencies.
"""

from __future__ import annotations

import base64
import http.client
import json
import os
import re
import signal
import subprocess
import time
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
DATA = ROOT / ".dsh" / "tmp" / "e2e-data"
DEFAULT_BINARY = ROOT / "target" / "release" / "dsh"

# Screenshots MUST NOT live inside the project tree (constraint: keep them out
# of git and out of /app/cache). They go to this absolute directory instead.
PIC_DIR = Path("/code/www/.dsh/tmp/e2e/pic")
# Debug text artifacts (aria snapshots, assertion dumps) stay under DATA.
SNAP_DIR = DATA / "snapshots"

HTTP_SHELL_URL = os.environ.get("E2E_HTTP_SHELL", "http://http-shell.common-all:8080")
BSK_CONTAINER = os.environ.get("E2E_BSK_CONTAINER", "browser-skill-server")
BSK_BIN = "/root/.local/bin/bsk"  # full path: sh -c inside container has no login PATH

DEFAULT_READY_TIMEOUT_S = 120
POLL_INTERVAL_S = 0.01


# --------------------------------------------------------------------------
# Host / mock lifecycle
# --------------------------------------------------------------------------

class Host:
    """One running `dsh web --port <port>` host process."""

    def __init__(self, proc: subprocess.Popen, port: int, home: Path, log: Path):
        self.proc = proc
        self.port = port
        self.home = home
        self.log = log

    def boot_log(self) -> str:
        try:
            return self.log.read_text(errors="replace")
        except OSError:
            return ""


class MockLlm:
    """One running mock_llm_server.py process."""

    def __init__(self, proc: subprocess.Popen, port: int, log: Path):
        self.proc = proc
        self.port = port
        self.log = log


def port_free(port: int) -> bool:
    try:
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=0.3)
        conn.request("GET", "/")
        conn.getresponse().read()
        conn.close()
        return False
    except OSError:
        return True


def wait_http_ready(port: int, timeout_s: float = DEFAULT_READY_TIMEOUT_S,
                    proc: subprocess.Popen | None = None) -> float:
    """Poll GET / until the web server answers HTTP 200; returns elapsed ms."""
    deadline = time.monotonic() + timeout_s
    began = time.perf_counter()
    while time.monotonic() < deadline:
        if proc is not None and proc.poll() is not None:
            raise RuntimeError(
                f"host exited early with code {proc.returncode} "
                f"before answering on port {port}")
        try:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=1.0)
            conn.request("GET", "/")
            response = conn.getresponse()
            status = response.status
            response.read()
            conn.close()
            if status == 200:
                return (time.perf_counter() - began) * 1000.0
        except OSError:
            pass
        time.sleep(POLL_INTERVAL_S)
    raise TimeoutError(f"host on port {port} never became http-ready in {timeout_s}s")


def wait_api_ready(port: int, timeout_s: float = 30.0) -> float:
    """Wait until POST /api/session.list is answered by the RPC layer.

    The SPA fallback answers GET / with 200 before the /api POST route table
    is registered, so scripts that drive the RPC must wait for this second,
    later-ready signal. Returns elapsed ms since the call began.
    """
    deadline = time.monotonic() + timeout_s
    began = time.perf_counter()
    last = None
    while time.monotonic() < deadline:
        try:
            list_sessions(port)
            return (time.perf_counter() - began) * 1000.0
        except (RuntimeError, OSError, json.JSONDecodeError) as error:
            last = error
            time.sleep(POLL_INTERVAL_S)
    raise TimeoutError(f"api on port {port} never became ready: {last}")


def wait_mock(port: int, timeout_s: float = 15.0) -> None:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        try:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=1.0)
            conn.request("GET", "/healthz")
            response = conn.getresponse()
            response.read()
            conn.close()
            if response.status == 200:
                return
        except OSError:
            pass
        time.sleep(POLL_INTERVAL_S)
    raise TimeoutError(f"mock LLM on {port} never became ready")


def boot(binary: str | os.PathLike, home: Path, port: int,
         log_path: Path | None = None,
         timeout_s: float = DEFAULT_READY_TIMEOUT_S) -> Host:
    """Start `dsh web --port <port>` with DSH_HOME=<home>; wait both probes.

    The child chdirs to the binary directory, so anchor home to an absolute
    path. web/dist is resolved through the target/release/web/dist symlink.
    """
    binary = Path(binary).resolve()
    home = home.resolve()
    home.mkdir(parents=True, exist_ok=True)
    if not port_free(port):
        raise RuntimeError(
            f"port {port} already answered before boot; a stale host is still "
            "running (cleanup: pkill -f 'release/dsh web --port')")
    log_path = log_path or (home.parent / f"boot-{port}.log")
    log_path.parent.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env["DSH_HOME"] = str(home)
    log_file = log_path.open("wb")
    proc = subprocess.Popen(
        [str(binary), "web", "--port", str(port)],
        env=env,
        cwd=str(binary.parent),
        stdout=log_file,
        stderr=subprocess.STDOUT,
    )
    wait_http_ready(port, timeout_s, proc=proc)
    wait_api_ready(port)
    return Host(proc=proc, port=port, home=home, log=log_path)


def boot_mock(script: Path, port: int, log_path: Path, chunks: int = 8,
              chunk_delay_ms: float = 100.0) -> MockLlm:
    """Start the shared mock LLM server (SSE streaming) on 127.0.0.1:<port>."""
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log_file = log_path.open("wb")
    proc = subprocess.Popen(
        ["python3", str(script), "--port", str(port),
         "--chunks", str(chunks), "--chunk-delay-ms", str(chunk_delay_ms)],
        stdout=log_file, stderr=subprocess.STDOUT)
    wait_mock(port)
    return MockLlm(proc=proc, port=port, log=log_path)


def stop_process(proc: subprocess.Popen, grace_s: float = 20.0) -> None:
    """SIGINT for a graceful flush+shutdown; escalate to SIGKILL."""
    if proc.poll() is not None:
        return
    proc.send_signal(signal.SIGINT)
    try:
        proc.wait(timeout=grace_s)
    except subprocess.TimeoutExpired:
        proc.send_signal(signal.SIGKILL)
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            pass


def stop(host: Host, grace_s: float = 20.0) -> None:
    stop_process(host.proc, grace_s)


# --------------------------------------------------------------------------
# Wire grammars
# --------------------------------------------------------------------------

def rpc(port: int, method: str, payload: dict, timeout_s: float = 60.0) -> dict:
    """One unary RPC over POST /api/<method>; returns the result value."""
    body = json.dumps({
        "type": "client-request",
        "rpcId": uuid.uuid4().hex,
        "method": method,
        "payload": payload,
    }).encode("utf-8")
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout_s)
    conn.request("POST", f"/api/{method}", body=body,
                 headers={"Content-Type": "application/json"})
    response = conn.getresponse()
    raw = response.read()
    conn.close()
    if response.status != 200:
        raise RuntimeError(f"{method}: HTTP {response.status}: {raw[:200]!r}")
    envelope = json.loads(raw)
    if envelope.get("type") != "server-response":
        raise RuntimeError(f"{method}: unexpected envelope {envelope!r}")
    result = envelope.get("result", {})
    if result.get("ok") is not True:
        raise RuntimeError(f"{method}: rpc error {json.dumps(result)[:400]}")
    return result.get("value", {})


def remote(port: int, namespace: str, method: str, args: dict | None = None,
           rpc_id: str | None = None, timeout_s: float = 60.0) -> dict:
    """One Typert Remote unary call over POST /api/<namespace>/<method>.

    Sends the official request envelope ({namespace, method, args} + rpcId);
    returns the full RemoteOutcome answer {rpcId?, ok, value | error}.
    """
    rpc_id = rpc_id or f"e2e-{uuid.uuid4().hex[:12]}"
    body = json.dumps({
        "namespace": namespace,
        "method": method,
        "args": args or {},
        "rpcId": rpc_id,
    }).encode("utf-8")
    path = f"/api/{namespace}/{method}"
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout_s)
    conn.request("POST", path, body=body,
                 headers={"Content-Type": "application/json"})
    response = conn.getresponse()
    raw = response.read()
    conn.close()
    if response.status != 200:
        raise RuntimeError(f"{path}: HTTP {response.status}: {raw[:200]!r}")
    return json.loads(raw)


def get_bytes(port: int, path: str, timeout_s: float = 30.0) -> tuple[int, bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout_s)
    conn.request("GET", path)
    response = conn.getresponse()
    raw = response.read()
    conn.close()
    return response.status, raw


def list_sessions(port: int) -> list[dict]:
    """One session.list round trip; returns the items array."""
    return rpc(port, "session.list", {"cursor": None}).get("items", [])


def prompt_once(port: int, session_id: str, text: str) -> dict:
    """POST session.prompt (queued); returns the RPC result value."""
    return rpc(port, "session.prompt", {
        "sessionId": session_id,
        "mode": "queue",
        "content": [{"type": "text", "text": text}],
    })


def wait_for_assistant_text(port: int, session_id: str, base_seq: int,
                            needle: str = "chunk7",
                            timeout_s: float = 60.0) -> str:
    """Poll session.history until a fresh assistant/message event carries
    `needle` (the mock stream's final chunk); returns the full text."""
    deadline = time.monotonic() + timeout_s
    last_err = None
    while time.monotonic() < deadline:
        try:
            history = rpc(port, "session.history", {
                "sessionId": session_id, "maxMessages": 100})
            for entry in history.get("events", []):
                event = entry.get("event", {})
                if event.get("type") != "assistant/message":
                    continue
                if int(event.get("seq", 0)) <= base_seq:
                    continue
                message = event.get("data", {}).get("message", {})
                content = message.get("content")
                text = content if isinstance(content, str) else json.dumps(content)
                if needle in text:
                    return text
        except (RuntimeError, OSError, json.JSONDecodeError) as error:
            last_err = error
        time.sleep(0.2)
    raise TimeoutError(
        f"assistant reply with {needle!r} never appeared for session "
        f"{session_id!r} within {timeout_s}s (last error: {last_err})")


def count_events(port: int, session_id: str) -> int:
    history = rpc(port, "session.history", {"sessionId": session_id,
                                            "maxMessages": 1})
    last = history.get("lastSeq")
    return int(last) if last is not None else 0


def configure_mock_provider(port: int, mock_port: int) -> None:
    """Point the deepseek provider at the mock; keyless (no auth header).

    The host-side DeepSeek settings mapping forwards the stored `keyless` flag
    into the adapter config, so anonymous routes need no credential at all
    (the mock never checks Authorization).
    """
    rpc(port, "settings.update", {"ns": "llm-deepseek", "patch": {
        "api": "openai-completions",
        "baseURL": f"http://127.0.0.1:{mock_port}/v1",
        "keyless": True,
        "models": [{
            "id": "mock-model", "enabled": True, "name": "Mock",
            "contextWindow": 32000, "maxTokens": 2000,
        }],
    }})
    rpc(port, "settings.update", {"ns": "agent-default-model", "patch": {
        "provider": "deepseek-official",  # dsh_llm_deepseek::PROVIDER
        "model": "mock-model",
    }})


# --------------------------------------------------------------------------
# http-shell -> browser-skill-server bsk bridge
# --------------------------------------------------------------------------

class BrowserUnavailable(RuntimeError):
    """The headed ego lite browser is not connected to the bsk daemon."""


def http_shell_run(script: str, timeout_s: float = 120.0, attempts: int = 3) -> str:
    """POST a shell script to the http-shell service; return its stdout."""
    cmd_file = Path("/tmp") / f"dsh-e2e-cmd-{uuid.uuid4().hex[:8]}.sh"
    cmd_file.write_text(script, encoding="utf-8")
    boundary = uuid.uuid4().hex
    body = (
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="cmd-file"; '
        f'filename="{cmd_file.name}"\r\n'
        f"Content-Type: text/x-shellscript\r\n\r\n"
    ).encode("utf-8") + cmd_file.read_bytes() + f"\r\n--{boundary}--\r\n".encode()
    last_error: Exception | None = None
    for attempt in range(attempts):
        if attempt:
            time.sleep(1.5 * attempt)
        try:
            conn = http.client.HTTPConnection(
                _hs_host(), _hs_port(), timeout=timeout_s)
            conn.request("POST", "/", body=body, headers={
                "Content-Type": f"multipart/form-data; boundary={boundary}",
            })
            response = conn.getresponse()
            raw = response.read()
            conn.close()
            if response.status != 200:
                raise RuntimeError(
                    f"http-shell HTTP {response.status}: {raw[:300]!r}")
            cmd_file.unlink(missing_ok=True)
            return raw.decode("utf-8", errors="replace")
        except (OSError, http.client.HTTPException) as error:
            last_error = error
            continue
    cmd_file.unlink(missing_ok=True)
    raise RuntimeError(f"http-shell failed after {attempts} attempts: "
                       f"{type(last_error).__name__}: {last_error}")


def _hs_host() -> str:
    from urllib.parse import urlparse
    parts = urlparse(HTTP_SHELL_URL)
    return parts.hostname or "http-shell.common-all"


def _hs_port() -> int:
    from urllib.parse import urlparse
    parts = urlparse(HTTP_SHELL_URL)
    return parts.port or 80


def bsk_exec(inner: str, timeout_s: float = 120.0) -> str:
    """Run one `sh -c` snippet inside the browser-skill-server container."""
    script = (
        "docker exec " + BSK_CONTAINER + " sh -c " + shquote(inner) + "\n"
    )
    return http_shell_run(script, timeout_s=timeout_s)


def shquote(text: str) -> str:
    """Single-quote a string for POSIX sh."""
    return "'" + text.replace("'", "'\\''") + "'"


def bsk_status(timeout_s: float = 60.0) -> str:
    return bsk_exec(f"{BSK_BIN} status 2>&1", timeout_s=timeout_s)


def bsk_browsers(timeout_s: float = 60.0) -> list[dict]:
    """List connected browsers; returns [] when none (extension offline)."""
    out = bsk_exec(f"{BSK_BIN} browsers --json 2>&1", timeout_s=timeout_s)
    match = re.search(r"[\[{].*[\]}]", out, re.DOTALL)
    if not match:
        return []
    try:
        parsed = json.loads(match.group(0))
    except json.JSONDecodeError:
        return []
    items = parsed.get("browsers", parsed) if isinstance(parsed, dict) else parsed
    return items if isinstance(items, list) else []


def require_browser(wait_minutes: float = 0.0) -> str:
    """Fail loudly (BrowserUnavailable) unless a browser extension is online.

    Never fakes anything: if no browser is connected after the optional wait,
    raise with the exact evidence so the caller can report the blocker.
    """
    deadline = time.monotonic() + wait_minutes * 60.0
    last = ""
    while True:
        try:
            browsers = bsk_browsers()
        except RuntimeError as error:
            browsers = []
            last = str(error)
        if browsers:
            return json.dumps(browsers, ensure_ascii=False)
        last = last or bsk_status(timeout_s=30.0)
        if time.monotonic() >= deadline:
            raise BrowserUnavailable(
                "gs-mac ego lite 有头浏览器不可达：bsk 守护进程正常但 "
                "0 browsers connected（扩展未连接）。\n"
                f"--- bsk status ---\n{last.strip()[:800]}")


def bsk_session_start(timeout_s: float = 60.0) -> str:
    """Open the Agent Window; return the 4-letter session id."""
    out = bsk_exec(
        f"{BSK_BIN} session start --width 1440 --height 900 2>&1",
        timeout_s=timeout_s)
    match = (re.search(r"(?i)session\s+(?:id[:\s]*)?([a-zA-Z0-9]{4})\b", out)
             or re.search(r"\b([a-zA-Z0-9]{4})\b\s*$", out.strip()))
    if not match:
        raise RuntimeError(
            f"cannot parse bsk session id from output:\n{out.strip()[:500]}")
    return match.group(1)


def bsk_screenshot(sid: str, container_path: str, timeout_s: float = 90.0) -> bytes:
    """Capture the agent tab into the container, then pull PNG bytes back
    (base64 over the http-shell text channel)."""
    script = (
        f"docker exec {BSK_CONTAINER} sh -c "
        + shquote(f"{BSK_BIN} screenshot --session {sid} --out {container_path} 2>&1")
        + f"\necho '===B64===' \n"
        + f"docker exec {BSK_CONTAINER} base64 {container_path} 2>/dev/null\n"
    )
    out = http_shell_run(script, timeout_s=timeout_s)
    if "===B64===" not in out:
        raise RuntimeError(f"screenshot failed, no base64 section:\n{out[:400]}")
    b64_part = out.split("===B64===", 1)[1]
    cleaned = re.sub(r"\s+", "", b64_part)
    if not cleaned:
        raise RuntimeError(
            f"screenshot file {container_path} came back empty "
            "(bsk screenshot likely failed; see head of output)")
    return base64.b64decode(cleaned)


def save_screenshot(name: str, png: bytes) -> Path:
    """Write one PNG into the absolute screenshot dir (outside the project)."""
    PIC_DIR.mkdir(parents=True, exist_ok=True)
    path = PIC_DIR / name
    path.write_bytes(png)
    return path


def save_snapshot(step: str, text: str) -> Path:
    """Archive an aria snapshot / assertion dump under the gitignored DATA."""
    SNAP_DIR.mkdir(parents=True, exist_ok=True)
    path = SNAP_DIR / f"{step}.txt"
    path.write_text(text, encoding="utf-8")
    return path


def snapshot_refs(snapshot: str, keywords: str) -> list[str]:
    """Extract @eN refs from an aria snapshot for lines matching keywords."""
    refs: list[str] = []
    pattern = re.compile(keywords, re.IGNORECASE)
    for line in snapshot.splitlines():
        if pattern.search(line):
            refs.extend(re.findall(r"@e\d+", line))
    return refs
