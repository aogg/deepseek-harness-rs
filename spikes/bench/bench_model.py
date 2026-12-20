#!/usr/bin/env python3
"""Model-request overhead benchmark with a local mock LLM.

Pipeline per sample:
  1. POST /api/session.prompt  (text part "ping")
  2. agent loop -> openai-completions adapter -> mock SSE stream
  3. poll POST /api/session.history until the assistant message lands
Client wall time = prompt POST send -> history shows the finished assistant
message. The mock records its own receive/first-SSE/done timestamps; the
difference client - mock is the harness-side overhead (protocol assembly +
stream forwarding + persistence + polling granularity).

Requires: provider configured for the mock. This script configures it at
runtime via settings.update (llm-deepseek + agent-default-model namespaces).

Usage:
  python3 bench_model.py --binary ../../target/release/dsh \
      --home .dsh/tmp/bench-data/home-model --port 38111 --mock-port 38112 \
      --runs 5 --out results/model-overhead.json
"""

from __future__ import annotations

import argparse
import http.client
import json
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import boot, rpc, stop, write_json  # noqa: E402

MOCK_LOG = "mock-requests.jsonl"
PROVIDER = "deepseek-official"  # dsh_llm_deepseek::PROVIDER


def wait_mock(port: int, timeout_s: float = 15.0) -> None:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        try:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=0.5)
            conn.request("GET", "/healthz")
            response = conn.getresponse()
            response.read()
            conn.close()
            if response.status == 200:
                return
        except OSError:
            time.sleep(0.05)
    raise TimeoutError(f"mock LLM on {port} never became ready")


def read_mock_log(path: Path) -> list[dict]:
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def prompt_once(port: int, session_id: str, text: str) -> tuple[float, dict]:
    """POST session.prompt; returns (elapsed_ms_of_post, result)."""
    began = time.perf_counter()
    value = rpc(port, "session.prompt", {
        "sessionId": session_id,
        "mode": "queue",
        "content": [{"type": "text", "text": text}],
    })
    return (time.perf_counter() - began) * 1000.0, value


def wait_for_assistant_text(port: int, session_id: str, base_events: int,
                            timeout_s: float = 30.0) -> tuple[float, str]:
    """Poll session.history until a fresh assistant/message event appears."""
    deadline = time.monotonic() + timeout_s
    last_err = None
    while time.monotonic() < deadline:
        try:
            history = rpc(port, "session.history", {
                "sessionId": session_id,
                "maxMessages": 100,
            })
            for entry in history.get("events", []):
                event = entry.get("event", {})
                if event.get("type") != "assistant/message":
                    continue
                seq = event.get("seq", 0)
                if seq <= base_events:
                    continue
                message = event.get("data", {}).get("message", {})
                content = message.get("content")
                text = content if isinstance(content, str) else json.dumps(content)
                if text:
                    return (time.monotonic() - (deadline - timeout_s)) * 1000.0, text
        except (RuntimeError, OSError) as error:  # history read hiccup during turn
            last_err = error
        time.sleep(0.01)
    raise TimeoutError(f"assistant message never landed (last error: {last_err})")


def count_events(port: int, session_id: str) -> int:
    history = rpc(port, "session.history", {"sessionId": session_id,
                                            "maxMessages": 1})
    last = history.get("lastSeq")
    return int(last) if last is not None else 0


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True)
    parser.add_argument("--home", required=True, type=Path)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--mock-port", type=int, required=True)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--chunks", type=int, default=8)
    parser.add_argument("--chunk-delay-ms", type=float, default=0.0)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()

    args.home.mkdir(parents=True, exist_ok=True)
    mock_log = args.home.parent / MOCK_LOG
    if mock_log.exists():
        mock_log.unlink()

    mock = subprocess.Popen(
        [sys.executable, str(Path(__file__).resolve().parent / "mock_llm_server.py"),
         "--port", str(args.mock_port), "--chunks", str(args.chunks),
         "--chunk-delay-ms", str(args.chunk_delay_ms), "--log", str(mock_log)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_mock(args.mock_port)
        host = boot(args.binary, args.home, args.port)
        try:
            # Point the deepseek provider at the mock; keyless (no auth header).
            rpc(host.port, "settings.update", {"ns": "llm-deepseek", "patch": {
                "api": "openai-completions",
                "baseURL": f"http://127.0.0.1:{args.mock_port}/v1",
                "keyless": True,
                "models": [{
                    "id": "mock-model", "enabled": True, "name": "Mock",
                    "contextWindow": 32000, "maxTokens": 2000,
                }],
            }})
            rpc(host.port, "settings.update", {"ns": "agent-default-model",
                                               "patch": {
                                                   "provider": PROVIDER,
                                                   "model": "mock-model",
                                               }})
            # The host-side DeepSeek settings mapping drops the stored
            # `keyless` flag (config() reads only api/baseURL/models/...),
            # so the credentials phase would fail with MISSING_CREDENTIAL.
            # Give the bench home a throwaway key instead; the mock never
            # checks the Authorization header.
            rpc(host.port, "credentials.set", {"ref": "DEEPSEEK_API_KEY",
                                               "value": "bench-mock-key"})
            created = rpc(host.port, "session.create", {})
            session_id = created["sessionId"]
            base_seq = count_events(host.port, session_id)

            samples = []
            for run in range(args.runs):
                began = time.perf_counter()
                prompt_ms, _ = prompt_once(host.port, session_id, "ping")
                _, text = wait_for_assistant_text(host.port, session_id,
                                                  base_seq)
                total_ms = (time.perf_counter() - began) * 1000.0
                base_seq = count_events(host.port, session_id)
                samples.append({"run": run + 1,
                                "promptPostMs": round(prompt_ms, 1),
                                "totalMs": round(total_ms, 1),
                                "answerPreview": text[:40]})
                print(f"run {run + 1}: prompt POST {prompt_ms:.1f} ms, "
                      f"e2e {total_ms:.1f} ms")

            # Server-side view of the same requests.
            time.sleep(0.2)
            mock_entries = read_mock_log(mock_log)
            stream_durations = [
                round(e["doneMs"] - e["receivedEpochMs"], 1)
                for e in mock_entries if e.get("stream")
            ]
            totals = [s["totalMs"] for s in samples]
            payload = {
                "home": str(args.home),
                "mockChunks": args.chunks,
                "mockChunkDelayMs": args.chunk_delay_ms,
                "runs": args.runs,
                "samples": samples,
                "mockRequests": mock_entries,
                "summary": {
                    "clientE2EP50Ms": sorted(totals)[len(totals) // 2],
                    "clientE2EMinMs": min(totals),
                    "clientE2EMaxMs": max(totals),
                    "mockStreamP50Ms": sorted(stream_durations)[len(stream_durations) // 2]
                    if stream_durations else None,
                    "mockStreamMeanMs": round(sum(stream_durations) / len(stream_durations), 1)
                    if stream_durations else None,
                    "overheadMeanMs": round(
                        sum(totals) / len(totals)
                        - (sum(stream_durations) / len(stream_durations) if stream_durations else 0),
                        1),
                },
            }
            write_json(args.out, payload)
            print(payload["summary"])
        finally:
            stop(host)
    finally:
        mock.terminate()
        try:
            mock.wait(timeout=5)
        except subprocess.TimeoutExpired:
            mock.kill()


if __name__ == "__main__":
    main()
