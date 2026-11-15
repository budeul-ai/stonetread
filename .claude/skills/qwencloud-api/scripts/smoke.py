#!/usr/bin/env python3
"""Check that the Qwen Cloud key and endpoint work. Never prints the key.

    python3 smoke.py            # list models, then one short streamed chat
    python3 smoke.py <model>    # use that model for the chat
"""

import json
import os
import sys
import time
import urllib.error
import urllib.request

DEFAULT_MODEL = "qwen3.7-plus"


def request(base_url: str, key: str, path: str, body: dict | None = None):
    req = urllib.request.Request(
        base_url.rstrip("/") + path,
        method="POST" if body is not None else "GET",
        data=json.dumps(body).encode() if body is not None else None,
        headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"},
    )
    return urllib.request.urlopen(req, timeout=60)


def main() -> int:
    key = os.environ.get("QWEN_API_KEY")
    base_url = os.environ.get("QWEN_BASE_URL")
    if not key or not base_url:
        missing = [n for n in ("QWEN_API_KEY", "QWEN_BASE_URL") if not os.environ.get(n)]
        print(f"not set: {', '.join(missing)}. They are exported in ~/.zshrc; open a new shell.")
        return 2
    print(f"QWEN_BASE_URL={base_url}")
    print(f"QWEN_API_KEY is set ({len(key)} characters)")

    try:
        with request(base_url, key, "/models") as response:
            models = [m["id"] for m in json.load(response)["data"]]
    except urllib.error.HTTPError as error:
        print(f"GET /models failed: HTTP {error.code} {error.read().decode()[:300]}")
        return 1
    print(f"{len(models)} models: {', '.join(models)}")

    model = sys.argv[1] if len(sys.argv) > 1 else DEFAULT_MODEL
    body = {
        "model": model,
        "stream": True,
        "stream_options": {"include_usage": True},
        "enable_thinking": False,
        "messages": [{"role": "user", "content": "대한민국의 수도를 한 단어로."}],
    }
    started = time.monotonic()
    first = None
    text = ""
    usage = None
    try:
        with request(base_url, key, "/chat/completions", body) as response:
            request_id = response.headers.get("x-request-id")
            for raw in response:
                line = raw.decode().strip()
                if not line.startswith("data:"):
                    continue
                payload = line[5:].strip()
                if payload == "[DONE]":
                    break
                chunk = json.loads(payload)
                usage = chunk.get("usage") or usage
                for choice in chunk.get("choices", []):
                    piece = choice.get("delta", {}).get("content")
                    if piece:
                        first = first or time.monotonic() - started
                        text += piece
    except urllib.error.HTTPError as error:
        print(f"chat with {model} failed: HTTP {error.code} {error.read().decode()[:300]}")
        return 1
    total = time.monotonic() - started
    print(f"{model} answered {text!r}: first token {first:.2f}s, done {total:.2f}s")
    print(f"usage: {json.dumps(usage)}")
    print(f"x-request-id: {request_id}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
