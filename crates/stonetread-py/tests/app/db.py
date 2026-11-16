"""The application's database, in memory and deterministic (the Python twin of phase 7's
`tests/app/db.rs`). It inherits the page's `responders` block (`app.db_responders`)."""

from __future__ import annotations

import os
from dataclasses import dataclass, field
from typing import Any

from app.db_responders import Db as _Responders
from app.web import User


@dataclass
class AgentRow:
    model: str
    instructions: str


@dataclass
class Instance:
    id: str
    agent_id: str
    name: str
    model: str | None
    instructions: str
    paused: bool = False

    @property
    def active(self) -> bool:
        return not self.paused

    @property
    def key(self) -> str:
        return f"instance:{self.id}"


@dataclass
class Project:
    id: str
    workspace_id: str
    name: str
    instructions: str


@dataclass
class Workspace:
    id: str
    rules: str

    def preamble(self, project: Project) -> str:
        """The first layer of the instructions: how the layers below are to be read."""
        return f"workspace {self.id}: {self.rules} 프로젝트는 {project.name}이다. 아래 층이 부딪치면 위의 층을 따른다."


@dataclass
class MemoryDoc:
    path: str
    body: str
    summary: str
    rev: int
    by: str
    run: str


@dataclass
class FeedItem:
    run_id: str
    to_ref: str
    kind: str
    thread_id: str
    by_ref: str
    request: str
    response: str
    at: Any


@dataclass
class Notice:
    id: int
    posted_at: str
    body: str


@dataclass
class ConnectorRow:
    kind: str
    account: str
    owner: str


@dataclass
class SkillRow:
    id: str
    name: str
    description: str


@dataclass
class Members:
    users: list[str]
    instances: list[Instance]


@dataclass
class _Thread:
    project: str
    members: list[str]


class Tokens:
    """The tokens of the accounts instances are connected to."""

    def __init__(self) -> None:
        self._tokens: dict[tuple[str, str], str] = {}

    def set(self, agent: str, service: str, token: str) -> None:
        self._tokens[agent, service] = token

    async def bearer_for(self, agent: str, service: str) -> str | None:
        return self._tokens.get((agent, service))


class NotMember(Exception):
    """The caller is not a member of the thread (the server answers 403)."""


@dataclass
class _State:
    agents: dict[str, AgentRow] = field(default_factory=dict)
    workspaces: dict[str, Workspace] = field(default_factory=dict)
    projects: dict[str, Project] = field(default_factory=dict)
    instances: list[Instance] = field(default_factory=list)
    threads: dict[str, _Thread] = field(default_factory=dict)
    memory: list[tuple[str, MemoryDoc]] = field(default_factory=list)
    feed: list[FeedItem] = field(default_factory=list)
    notices: dict[str, list[Notice]] = field(default_factory=dict)
    agent_skill_dirs: dict[str, list[str]] = field(default_factory=dict)
    instance_skills: dict[str, list[SkillRow]] = field(default_factory=dict)
    skill_bodies: dict[str, str] = field(default_factory=dict)
    connectors: dict[str, list[ConnectorRow]] = field(default_factory=dict)
    handoffs: dict[str, int] = field(default_factory=dict)


class Db(_Responders):
    def __init__(self) -> None:
        self._state = _State()
        self._state.agents["assistant"] = AgentRow("scripted", "설치된 agent의 지침이다.")
        self._state.workspaces["w1"] = Workspace("w1", "사람을 존중한다.")
        self._tokens = Tokens()

    @classmethod
    async def connect(cls, url: str) -> Db:
        return cls.memory()

    @classmethod
    def memory(cls) -> Db:
        return cls()

    # ---- what the tests set up ----

    async def add_project(self, id: str, name: str, instructions: str) -> None:
        self._state.projects[id] = Project(id, "w1", name, instructions)

    async def add_instance(self, id: str, name: str, model: str, instructions: str) -> None:
        self._state.instances.append(Instance(id, "assistant", name, model, instructions))

    async def add_thread(self, id: str, project: str, members: list[str]) -> None:
        self._state.threads[id] = _Thread(project, list(members))

    async def pause_instance(self, id: str) -> None:
        for instance in self._state.instances:
            if instance.id == id:
                instance.paused = True

    async def add_notice(self, project: str, id: int, body: str) -> None:
        self._state.notices.setdefault(project, []).append(Notice(id, "2026-11-16", body))

    async def add_agent_skill_dir(self, agent: str, path: str | os.PathLike[str]) -> None:
        self._state.agent_skill_dirs.setdefault(agent, []).append(os.fspath(path))

    async def add_instance_skill(self, instance: str, row: SkillRow, body: str) -> None:
        self._state.skill_bodies[row.id] = body
        self._state.instance_skills.setdefault(instance, []).append(row)

    async def add_connector(self, instance: str, row: ConnectorRow) -> None:
        self._state.connectors.setdefault(instance, []).append(row)

    # ---- what the pages read ----

    async def active_instance(self, key: str) -> Instance | None:
        for instance in self._state.instances:
            if instance.key == key and instance.active:
                return instance
        return None

    async def agent(self, id: str) -> AgentRow:
        return self._state.agents[id]

    async def project_of(self, thread: str) -> Project:
        return self._state.projects[self._state.threads[thread].project]

    async def workspace(self, id: str) -> Workspace:
        return self._state.workspaces[id]

    async def memory_index(self, project: str) -> str:
        lines = [f"- {doc.path}: {doc.summary}" for of, doc in self._state.memory if of == project]
        return "MEMORY.md\n" + "\n".join(lines)

    async def threads_of(self, project: str) -> list[str]:
        return sorted(id for id, row in self._state.threads.items() if row.project == project)

    async def memory_doc(self, project: str, path: str) -> MemoryDoc | None:
        for of, doc in self._state.memory:
            if of == project and doc.path == path:
                return doc
        return None

    async def write_memory(self, project: str, path: str, body: str, summary: str, by: str, run: str) -> int:
        doc = await self.memory_doc(project, path)
        if doc is not None:
            if doc.body != body:
                doc.rev += 1
                doc.body, doc.by, doc.run = body, by, run
            return doc.rev
        self._state.memory.append((project, MemoryDoc(path, body, summary, 1, by, run)))
        return 1

    async def execute(self, sql: str, params: tuple[Any, ...]) -> None:
        """Understands the one statement of examples/memory.md's `Feed`."""
        if not sql.startswith("INSERT IGNORE INTO feed_items"):
            raise NotImplementedError(sql)
        run_id, to_ref, thread_id, by_ref, request, response, at = params
        if any(item.run_id == run_id for item in self._state.feed):
            return
        self._state.feed.append(
            FeedItem(str(run_id), str(to_ref), "answer", str(thread_id), str(by_ref), request, response, at)
        )

    async def feed_for(self, user: str) -> list[FeedItem]:
        return [item for item in self._state.feed if item.to_ref == user]

    async def notices(self, project: str, limit: int = 10) -> list[Notice]:
        return self._state.notices.get(project, [])[-limit:]

    async def require_member(self, thread: str, me: User) -> None:
        if not await self.is_member(thread, me.author):
            from fastapi import HTTPException

            raise HTTPException(403, "not a member of this thread")

    async def is_member(self, thread: str, who: str) -> bool:
        row = self._state.threads.get(thread)
        return row is not None and str(who) in row.members

    async def thread_members(self, thread: str) -> Members:
        row = self._state.threads[thread]
        users = [m for m in row.members if m.startswith("user:")]
        instances = [i for m in row.members for i in self._state.instances if i.key == m]
        return Members(users, instances)

    async def is_assistant_thread(self, thread: str, me: User) -> bool:
        members = await self.thread_members(thread)
        return members.users == [me.id] and len(members.instances) == 1 and members.instances[0].id == "nodeul"

    async def handoffs_since_person(self, thread: str) -> int:
        return self._state.handoffs.get(thread, 0)

    async def called_in(self, thread: str, by: str, text: str) -> list[str]:
        members = await self.thread_members(thread)
        called = sorted(
            (text.index(f"@{i.name}"), i.key)
            for i in members.instances
            if i.active and i.key != by and f"@{i.name}" in text
        )
        if called:
            self._state.handoffs[thread] = self._state.handoffs.get(thread, 0) + 1
        return [key for _, key in called]

    async def agent_skill_dirs(self, agent: str) -> list[str]:
        return list(self._state.agent_skill_dirs.get(agent, []))

    async def instance_skills(self, instance: str) -> list[SkillRow]:
        return list(self._state.instance_skills.get(instance, []))

    async def skill_body(self, id: str) -> str:
        return self._state.skill_bodies[id]

    async def connectors(self, instance: str) -> list[ConnectorRow]:
        return list(self._state.connectors.get(instance, []))

    def tokens(self) -> Tokens:
        return self._tokens
