"""SSE text as `(id, event)` pairs."""

from __future__ import annotations

import json
from typing import Any


def events(text: str) -> list[tuple[int | None, dict[str, Any]]]:
    """Each `data:` frame with the `id:` line before it (None without one); comments are skipped."""
    out: list[tuple[int | None, dict[str, Any]]] = []
    for block in text.split("\n\n"):
        seq: int | None = None
        data: list[str] = []
        for line in block.split("\n"):
            if line.startswith("id:"):
                seq = int(line[3:].strip())
            elif line.startswith("data:"):
                data.append(line[5:].removeprefix(" "))
        if data:
            out.append((seq, json.loads("\n".join(data))))
    return out


def types(text: str) -> list[str]:
    """The event types, in order."""
    return [event["type"] for _, event in events(text)]
