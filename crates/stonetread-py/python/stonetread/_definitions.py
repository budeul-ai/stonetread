"""Application callbacks and records for runtime-loaded agents."""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Protocol

from ._errors import InvalidArgumentError
from ._native import AgentSpec, ModelParams, Skill, StoredAgent, Tool
from ._records import Author, Instruction, RunStart



@dataclass(frozen=True, slots=True)
class CandidateRef:
    """Direct candidate for this assembly. Its revision does not pin a later run."""

    key: str
    revision: str
    description: str | None = None


@dataclass(frozen=True, slots=True)
class RunDefinition:
    """Return from an optional async get_for_run(start: RunStart) method."""

    agent: StoredAgent
    candidates: Sequence[CandidateRef] | None = None


class AgentSource(Protocol):
    async def get(self, key: str) -> StoredAgent | None: ...


class AgentSpecError(InvalidArgumentError):
    """Field-level diagnostics, with paths into the submitted definition."""

    def __init__(self, message: str, issues: list[dict[str, str]]) -> None:
        super().__init__(message)
        self.issues = issues


@dataclass(frozen=True, slots=True)
class AgentRevision:
    key: str
    revision: str
    spec: AgentSpec | None
    changed_by: str
    changed_at: datetime


@dataclass(frozen=True, slots=True)
class ToolsetRequest:
    """Inputs to a per-run toolset provider. Check account access against requested_by."""

    start: RunStart
    name: str
    account: str | None

    @property
    def requested_by(self) -> Author | None:
        return self.start.requested_by


@dataclass(frozen=True, slots=True, kw_only=True)
class AgentLayer:
    instructions: Sequence[Instruction] = ()
    tools: Sequence[Tool[Any]] = ()
    toolsets: Sequence[Any] = ()
    skills: Sequence[Skill] = ()
    context_sources: Sequence[Any] = ()
    model: str | None = None
    params: ModelParams | None = None
    background_agent: str | None = None
