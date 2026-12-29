#!/usr/bin/env python3
"""Shared helpers for the deepseek-harness-rs performance baseline bench.

All scripts here talk to the real release binary over its public HTTP API
(POST /api/<method> with the client-request RPC envelope). Sessions under
test live ONLY inside the project's gitignored .dsh/tmp/bench-data tree.

stdlib only; no third-party dependencies.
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

DEFAULT_READY_TIMEOUT_S = 120
POLL_INTERVAL_S = 0.01


def now_ms() -> float:
    return time.perf_counter() * 1000.0


def percentile(samples: list[float], p: float) -> float:
    """Nearest-rank percentile (p in 0..100)."""
    if not samples:
        return float("nan")
    ordered = sorted(samples)
    rank = max(1, min(len(ordered), round(p / 100.0 * len(ordered) + 0.5)))
    return ordered[rank - 1]


def p50(samples: list[float]) -> float:
    return percentile(samples, 50)


def p95(samples: list[float]) -> float:
    return percentile(samples, 95)


class Host:
    """One running `dsh web` host process."""

    def __init__(self, proc: subprocess.Popen, port: int, home: Path,
                 start_ms: float, ready_ms: float):
        self.proc = proc
        self.port = port
        self.home = home
        self.start_ms = start_ms
        self.ready_ms = ready_ms

    @property
    def boot_ms(self) -> float:
        """Process start -> HTTP-ready, milliseconds (relative)."""
        return self.ready_ms

    def rss_kb(self) -> int:
        return read_status_kb(self.proc.pid, "VmRSS")

    def hwm_kb(self) -> int:
        return read_status_kb(self.proc.pid, "VmHWM")


def read_status_kb(pid: int, field: str) -> int:
    """Read one kB-denominated field out of /proc/<pid>/status (0 if gone)."""
    try:
        with open(f"/proc/{pid}/status", "r") as handle:
            for line in handle:
                if line.startswith(field + ":"):
                    return int(line.split()[1])
    except (OSError, ValueError):
        return 0
    return 0


def rss_of(pid: int) -> int:
    """Current RSS in kB (VmRSS)."""
    return read_status_kb(pid, "VmRSS")


def hwm_of(pid: int) -> int:
    """Peak RSS in kB (VmHWM)."""
    return read_status_kb(pid, "VmHWM")


def port_free(port: int) -> bool:
    """True when nothing answers on 127.0.0.1:<port> (guards stale hosts)."""
    try:
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=0.3)
        conn.request("GET", "/")
        conn.getresponse().read()
        conn.close()
        return False
    except OSError:
        return True


def wait_ready(port: int, timeout_s: float = DEFAULT_READY_TIMEOUT_S,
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
    raise TimeoutError(f"host on port {port} never became ready in {timeout_s}s")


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


def boot(binary: str, home: Path, port: int,
         stdout_path: Path | None = None,
         timeout_s: float = DEFAULT_READY_TIMEOUT_S) -> Host:
    """Start `dsh web --port <port>` with DSH_HOME=<home>; wait until curl-ready."""
    # The child chdirs to the binary directory; a relative DSH_HOME would
    # resolve there, so anchor the bench home to an absolute path.
    home = home.resolve()
    home.mkdir(parents=True, exist_ok=True)
    if not port_free(port):
        raise RuntimeError(
            f"port {port} already answered before boot; a stale host is "
            "still running (pkill -f 'release/dsh web --port')")
    env = dict(os.environ)
    env["DSH_HOME"] = str(home)
    stdout_file = None
    if stdout_path is not None:
        stdout_path.parent.mkdir(parents=True, exist_ok=True)
        stdout_file = stdout_path.open("wb")
    began = time.perf_counter()
    proc = subprocess.Popen(
        [str(Path(binary).resolve()), "web", "--port", str(port)],
        env=env,
        cwd=str(binary_home(binary)),
        stdout=stdout_file if stdout_file else subprocess.DEVNULL,
        stderr=subprocess.STDOUT if stdout_file else subprocess.DEVNULL,
    )
    ready = wait_ready(port, timeout_s, proc=proc)
    ready_ms = (time.perf_counter() - began) * 1000.0
    return Host(proc=proc, port=port, home=home, start_ms=began * 1000.0,
                ready_ms=ready_ms)


def binary_home(binary: str) -> str:
    return os.path.dirname(os.path.abspath(binary)) or "."


def stop(host: Host, grace_s: float = 20.0) -> None:
    """SIGINT for a graceful flush+shutdown; escalate to SIGKILL."""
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
    """One unary RPC over POST /api/<method>; returns the result value."""
    body = json.dumps({
        "type": "client-request",
        "rpcId": uuid.uuid4().hex,
        "method": method,
        "payload": payload,
    }).encode("utf-8")
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout_s)
    conn.request(
        "POST",
        f"/api/{method}",
        body=body,
        headers={"Content-Type": "application/json"},
    )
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


def list_sessions(port: int) -> list[dict]:
    """One session.list round trip; returns the items array."""
    return rpc(port, "session.list", {"cursor": None}).get("items", [])


def count_on_disk_sessions(home: Path) -> int:
    """Count session directories under <home>/sessions/**/ (2 levels deep)."""
    root = home / "sessions"
    if not root.is_dir():
        return 0
    count = 0
    for project in root.iterdir():
        if project.is_dir() and not project.name.startswith("."):
            count += sum(1 for entry in project.iterdir()
                         if entry.is_dir() and not entry.name.startswith("."))
    return count


def write_json(path: Path, payload: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n")
