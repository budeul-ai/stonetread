"""Typed dictionaries for definition inspection and runtime policy callbacks."""

from typing import Literal, NotRequired, TypedDict


class _All(TypedDict):
    kind: Literal["all"]


class _Selected(TypedDict):
    kind: Literal["selected"]
    members: list[str]


type ToolsetSelection = _All | _Selected


class _NamedModel(TypedDict):
    provider: str
    name: str


class AgentResources(TypedDict):
    """A resource summary. Selectors are distinct from host-confirmed IDs."""

    model: str | _NamedModel | None
    tools: list[str]
    selectors: dict[str, str]
    connections: dict[str, str]
    local_connections: dict[str, str]
    approval_required: list[str]
    members: dict[str, ToolsetSelection]
    preloaded_skills: list[str]
    skills: list[str]
    subagents: list[str]
    background_agent: str | None


class ToolSelection(TypedDict):
    """Tools selected by one source."""

    tools: list[str]
    members: dict[str, ToolsetSelection]


class ToolRequirements(TypedDict):
    """A checked catalog's union and the contributions of each source."""

    resources: AgentResources
    defaults: ToolSelection
    by_skill: dict[str, ToolSelection]


class _CatalogMember(TypedDict):
    name: str
    description: str
    permission: Literal["Open", "Approval", "Custom", "Deny", "Undeclared"] | None


class _CatalogTool(TypedDict):
    name: str
    members: list[_CatalogMember]
    skill_only: bool


class _CatalogSkill(TypedDict):
    name: str
    description: str
    tools: list[str]
    toolsets: list[str]
    approval: bool


class _CatalogToolset(TypedDict):
    name: str
    connector: bool
    skill_only: bool
    policy: NotRequired[dict[str, object] | None]


class CatalogInventory(TypedDict):
    """Registered declarations. Filter by the caller's access before sharing."""

    models: dict[str, _NamedModel]
    tools: list[_CatalogTool]
    skills: list[_CatalogSkill]
    toolsets: list[_CatalogToolset]
    background_agents: list[str]
