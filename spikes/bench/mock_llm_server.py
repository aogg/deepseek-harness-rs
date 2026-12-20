#!/usr/bin/env python3
"""Minimal local mock LLM server for the model-overhead benchmark.

Speaks just enough OpenAI Chat Completions to satisfy the harness's
openai-completions adapter: POST /v1/chat/completions answers a streaming
SSE response (role delta, N text-delta chunks, finish, [DONE]).

The server records one JSONL line per request into --log:
  {"receivedEpochMs", "firstSseMs", "doneMs", "chunks", "stream"}

stdlib only.
"""

from __future__ import annotations

import argparse
import json
import os
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

STATE = {
    "chunks": 8,
    "chunk_delay_ms": 0.0,
    "log_path": None,
    "log_lock": threading.Lock(),
}


def record(entry: dict) -> None:
    if not STATE["log_path"]:
        return
    line = json.dumps(entry, sort_keys=True)
    with STATE["log_lock"]:
        with open(STATE["log_path"], "a") as handle:
            handle.write(line + "\n")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_args) -> None:  # silence per-request stderr
        return

    def do_GET(self):
        if self.path == "/healthz":
            body = b"ok"
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_error(404)

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        payload = json.loads(self.rfile.read(length) or b"{}")
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        streaming = bool(payload.get("stream"))
        began = time.time() * 1000.0
        model = payload.get("model") or "mock-model"
        request_id = "chatcmpl-mock-" + str(int(began))
        if not streaming:
            body = json.dumps({
                "id": request_id,
                "object": "chat.completion",
                "model": model,
                "choices": [{
                    "index": 0,
                    "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "mock answer"},
                }],
            }).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            record({"stream": False, "receivedEpochMs": began,
                    "firstSseMs": began, "doneMs": time.time() * 1000.0,
                    "chunks": 1})
            return

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.end_headers()

        def sse(obj: dict) -> bytes:
            return ("data: " + json.dumps(obj) + "\n\n").encode()

        first_ms = None
        chunks = int(STATE["chunks"])
        for index in range(chunks):
            if STATE["chunk_delay_ms"]:
                time.sleep(STATE["chunk_delay_ms"] / 1000.0)
            delta = {"id": request_id, "object": "chat.completion.chunk",
                     "model": model, "choices": [{
                         "index": 0,
                         "finish_reason": None,
                         "delta": {"content": f" chunk{index}"},
                     }]}
            if index == 0:
                delta["choices"][0]["delta"] = {"role": "assistant", "content": ""}
            self.wfile.write(sse(delta))
            self.wfile.flush()
            if first_ms is None:
                first_ms = time.time() * 1000.0
        self.wfile.write(sse({"id": request_id, "object": "chat.completion.chunk",
                              "model": model, "choices": [{
                                  "index": 0, "finish_reason": "stop",
                                  "delta": {}}]}))
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()
        record({"stream": True, "receivedEpochMs": began,
                "firstSseMs": first_ms, "doneMs": time.time() * 1000.0,
                "chunks": chunks})


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--chunks", type=int, default=8)
    parser.add_argument("--chunk-delay-ms", type=float, default=0.0)
    parser.add_argument("--log", default=None)
    args = parser.parse_args()
    STATE["chunks"] = max(1, args.chunks)
    STATE["chunk_delay_ms"] = args.chunk_delay_ms
    STATE["log_path"] = args.log
    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    server.serve_forever()


if __name__ == "__main__":
    main()
