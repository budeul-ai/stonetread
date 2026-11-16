"""Project documents for the `search` tool."""

from __future__ import annotations


class FakeDocs:
    def __init__(self, docs: list[str]) -> None:
        self.docs = docs
        self.searched: list[tuple[str, str, int]] = []

    async def search(self, thread: str, query: str, limit: int) -> list[str]:
        self.searched.append((thread, query, limit))
        return [doc for doc in self.docs if query in doc][:limit]
