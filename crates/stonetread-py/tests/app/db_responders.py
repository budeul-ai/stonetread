"""Select active respondents for a thread using membership and message mentions."""

# ruff: noqa
from __future__ import annotations

from typing import Any

from stonetread import Message


class Db:
    async def responders(self, thread: str, messages: list[Message]) -> list[str]:
        """사람의 새 메시지에 답할 인스턴스를, 불린 순서대로 고른다."""
        if not messages:
            return []
        members = await self.thread_members(thread)
        live = [i for i in members.instances if i.active]

        # 사람 1명과 인스턴스 1개뿐이면 호명 없이 답한다.
        if len(members.users) == 1 and len(members.instances) == 1:
            return [i.key for i in live]

        # 그 밖에는 @이름으로 불린 인스턴스만, 메시지에 나온 순서대로.
        text = "\n".join(m.text for m in messages)
        called = [i for i in live if f"@{i.name}" in text]
        called.sort(key=lambda i: text.index(f"@{i.name}"))
        return [i.key for i in called]

    async def thread_members(self, thread: str) -> Any:
        raise NotImplementedError
