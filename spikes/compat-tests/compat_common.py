#!/usr/bin/env python3
"""Shared helpers for the step-6 compatibility e2e scripts.

Adapted from spikes/bench/common.py: boots the real release binary with an
independent temp home, waits with the two-stage readiness probe (HTTP 200 on
GET / first, then a real POST /api/session.list round trip), and talks both
wire grammars:

- rpc(): the legacy client-request envelope ({type, rpcId, method, payload});
- remote(): the Typert Remote envelope ({namespace, method, args} +
  rpcId echo) answered by {ok, value | error} (RemoteOutcome).

All state lives under the project's gitignored .dsh/tmp/compat-data tree.
stdlib only.
"""
from __future__ import annotations

import http.client
import json
import os
import signal
import subprocess
import time
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
DATA = ROOT / ".dsh" / "tmp" / "compat-data"
DEFAULT_BINARY = ROOT / "target" / "release" / "dsh"


def port_free(port: int) -> bool:
    try:
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=0.3)
        conn.request("GET", "/")
        conn.getresponse().read()
        conn.close()
        return False
    except OSError:
        return True


def wait_http_ready(port: int, timeout_s: float = 120.0, proc=None) -> float:
    """Poll GET / until HTTP 200; returns elapsed ms."""
    deadline = time.monotonic() + timeout_s
    began = time.perf_counter()
    while time.monotonic() < deadline:
        if proc is not None and proc.poll() is not None:
            raise RuntimeError(
                f"host exited early with code {proc.returncode} before answering on port {port}")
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
        time.sleep(0.01)
    raise TimeoutError(f"host on port {port} never became http-ready in {timeout_s}s")


def wait_api_ready(port: int, timeout_s: float = 30.0) -> float:
    """Wait until POST /api/session.list answers from the RPC layer (the SPA
    fallback answers GET / before the /api routes register)."""
    deadline = time.monotonic() + timeout_s
    began = time.perf_counter()
    last = None
    while time.monotonic() < deadline:
        try:
            rpc(port, "session.list", {"cursor": None})
            return (time.perf_counter() - began) * 1000.0
        except (RuntimeError, OSError, json.JSONDecodeError) as error:
            last = error
            time.sleep(0.01)
    raise TimeoutError(f"api on port {port} never became ready: {last}")


class Host:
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


def boot(binary: str | os.PathLike, home: Path, port: int,
         log_path: Path | None = None, timeout_s: float = 120.0) -> Host:
    """Start `dsh web --port <port>` with DSH_HOME=<home>; wait both probes."""
    binary = Path(binary).resolve()
    home = home.resolve()
    home.mkdir(parents=True, exist_ok=True)
    if not port_free(port):
        raise RuntimeError(f"port {port} already answered; a stale host is running")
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
    log_file.close()
    return Host(proc=proc, port=port, home=home, log=log_path)


def stop(host: Host, grace_s: float = 20.0) -> None:
    if host.proc.poll() is not None:
        return
    host.proc.send_signal(signal.SIGINT)
    try:
        host.proc.wait(timeout=grace_s)
    except subprocess.TimeoutExpired:
        host.proc.send_signal(signal.SIGKILL)
        try:
            host.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            pass


def rpc(port: int, method: str, payload: dict, timeout_s: float = 60.0) -> dict:
    """One legacy unary RPC over POST /api/<method>; returns the result value."""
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
           rpc_id: str | None = None, timeout_s: float = 60.0,
           raw_path: str | None = None) -> dict:
    """One Typert Remote unary call over POST /api/<namespace>/<method>.

    Sends the official request envelope ({namespace, method, args} + rpcId);
    returns the full RemoteOutcome answer {rpcId?, ok, value | error}.
    """
    rpc_id = rpc_id or f"compat-{uuid.uuid4().hex[:12]}"
    body = json.dumps({
        "namespace": namespace,
        "method": method,
        "args": args or {},
        "rpcId": rpc_id,
    }).encode("utf-8")
    path = raw_path or f"/api/{namespace}/{method}"
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout_s)
    conn.request("POST", path, body=body,
                 headers={"Content-Type": "application/json"})
    response = conn.getresponse()
    raw = response.read()
    conn.close()
    if response.status != 200:
        raise RuntimeError(
            f"{path}: HTTP {response.status}: {raw[:200]!r}")
    return json.loads(raw)


def get_bytes(port: int, path: str, timeout_s: float = 30.0) -> tuple[int, bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout_s)
    conn.request("GET", path)
    response = conn.getresponse()
    raw = response.read()
    conn.close()
    return response.status, raw
