"""A git remote that keeps the pushes."""

from __future__ import annotations


class FakeGit:
    def __init__(self) -> None:
        self.pushes: list[tuple[str, str]] = []

    async def push(self, repo: str, branch: str) -> None:
        self.pushes.append((repo, branch))
