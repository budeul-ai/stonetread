"""Stubs of the private native extension. Import public names from `stonetread`
or the named feature module, such as `stonetread.definition` and `stonetread.store`.

Native methods that do work return an `asyncio.Future` of the running loop (`Awaitable[T]`);
those an application calls directly (`run.wait()`, `ctx.cancelled()`, `ctx.post_question(..)`,
`tool.call(..)`, `store.migrate()`) return a coroutine, so `asyncio.create_task` takes them.
"""

import asyncio
import contextvars
import datetime
import os
from collections.abc import Awaitable, Callable, Coroutine, Mapping, Sequence
from typing import Any, ClassVar, Final, Literal, Never, Protocol, final, overload

from ._definitions import AgentRevision, AgentLayer, CandidateRef, ToolsetRequest
from ._resources import AgentResources, CatalogInventory, ToolRequirements
from ._records import (
    AcceptedMessage,
    ExternalMessage,
    MessagePage,
    OutputCursor,
    OutputPage,
    Author,
    Call,
    CallOrigin,
    DispatchPlan,
    DispatchSnapshot,
    ContextAddition,
    CredentialRequest,
    Frame,
    Grant,
    Instruction,
    Message,
    PendingQuestion,
    QuestionPage,
    PostedQuestion,
    Received,
    Reply,
    RunProgress,
    RunRef,
    RunToolOutcome,
    ToolResultRef,
    RunResult,
    RunStart,
    RunSummary,
    RunTextCursor,
    RunTextEvent,
    ScriptedRequest,
    StoredMessage,
    SubagentParent,
    SubagentRun,
    TaskInputObservation,
    TaskInputReceipt,
    TaskNode,
    TaskObservation,
    TaskPlan,
    TaskSnapshot,
    TaskOrigin,
    TaskSource,
    TaskToolOutcome,
    TaskUsage,
    TeamLink,
    Text,
    ThreadActivity,
    RunSnapshot,
    ThreadSnapshot,
    ThreadUpdated,
    ThreadUsage,
    WorkerStatus,
    ToolsetCall,
    ToolEffect,
    ToolsetTool,
)

MAX_OUTPUT_PAGE_SCAN: Final[int]

__all__ = [
    "AgentSpec",
    "AgentStore",
    "StoredAgent",
    "CheckedAgent",
    "AgentValidator",
    "AgentDir",
    "AgentCatalog",
    "UiCatalog",
    "render_tool",
    "user_action",

    "MAX_OUTPUT_PAGE_SCAN",
    "Agent",
    "Answer",
    "Collaboration",
    "Compaction",
    "ContextPolicy",
    "FileRef",
    "GateDecision",
    "McpToolset",
    "MemoryStore",
    "MessageCursor",
    "ModelParams",
    "ModelSpec",
    "MysqlStore",
    "NativeRuntime",
    "Gemini",
    "OpenAiCompatible",
    "OutputSpeed",
    "Approval",
    "PermissionDecision",
    "PermissionInfo",
    "RememberInfo",
    "RecentRuns",
    "DispatchHandle",
    "RunHandle",
    "RunRelations",
    "ToolDispatch",
    "VerifiedToolResult",
    "QuestionTaskContext",
    "Pause",
    "ScriptedProvider",
    "ScriptedToolset",
    "Skill",
    "SkillToolset",
    "Subagent",
    "TaskGraph",
    "TaskHandle",
    "TaskSubscription",
    "load_skills_from_dir",
    "ResponseSubscription",
    "RunTextSubscription",
    "SummaryPolicy",
    "Tool",
    "ToolConnection",
    "ToolContext",
    "ToolTarget",
    "ToolEvent",
    "ToolOutput",
    "WatchSubscription",
    "_call_soon",
    "_finalize",
    "_claim_home_loop",
    "build_validator",
    "_check_process",
    "_default_may_answer",
    "_live_runtimes",
    "_release_home_loop",
    "agui_interrupt",
    "ask_user",
    "error_codes",
    "last_event_id",
    "message_assistant",
    "message_reasoning",
    "message_tool",
    "message_user",
    "observers_delivered",
    "openai",
    "openai_responses",
    "gemini",
    "qwen_cloud",
    "run_start",
    "start",
    "tool_context",
]

_Seconds = int | float | datetime.timedelta
"""A duration: seconds (`int` or `float`) or a `datetime.timedelta`."""
_AuthorLike = str | Author
"""An author: a `str` such as `"user:1"`, or a `stonetread.Author` with a display name."""

# ---- the binding's own ----

def error_codes() -> list[str]:
    """Every error code of core, in order."""

def _default_may_answer(question: PendingQuestion, by: _AuthorLike) -> bool: ...
def agui_interrupt(question: PendingQuestion) -> dict[str, Any]: ...
def _check_process() -> None: ...
def _claim_home_loop(context: contextvars.Context, runtime: Any = None) -> int: ...
def _release_home_loop(claim: int) -> None: ...
def _live_runtimes() -> int: ...
def _call_soon(f: Callable[[Any], Any], arg: Any, timeout: float | None = None) -> Awaitable[str]: ...
def _finalize() -> None: ...

# ---- messages ----

@final
class MessageCursor:
    """Exclusive boundary in a host-authorized conversation."""

    @staticmethod
    def after(seq: int) -> MessageCursor: ...
    @staticmethod
    def before(seq: int) -> MessageCursor: ...

@final
class FileRef:
    """A pinned edition of a host-owned file."""

    def __new__(cls, id: str, revision: int, name: str, mime_type: str, size: int) -> FileRef: ...
    @property
    def id(self) -> str: ...
    @property
    def revision(self) -> int: ...
    @property
    def name(self) -> str: ...
    @property
    def mime_type(self) -> str: ...
    @property
    def size(self) -> int: ...
    def __hash__(self) -> int: ...

def message_user(
    content: str | Sequence[str | FileRef], author: _AuthorLike | None = None,
    id: str | None = None, attachments: Sequence[FileRef] | None = None,
) -> Message: ...
def message_assistant(content: str, author: _AuthorLike | None = None, id: str | None = None) -> Message: ...
def message_tool(tool_call_id: str, content: str, id: str | None = None) -> Message: ...
def message_reasoning(content: str, id: str | None = None) -> Message: ...


# ---- policies and model settings ----

@final
class Compaction:
    """How a long conversation is shortened before a model request."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    @staticmethod
    def auto(*, trigger_at: float | None = None, keep_recent: int | None = None, summary_model: str | None = None) -> Compaction:
        """Summarize the oldest messages when the context reaches `trigger_at` of the model's
        window, keeping the `keep_recent` latest; `summary_model` writes the summary."""
    @staticmethod
    def off() -> Compaction:
        """No compaction."""
    @property
    def kind(self) -> Literal["auto", "off", "custom"]: ...
    @property
    def trigger_at(self) -> float | None: ...
    @property
    def keep_recent(self) -> int | None: ...
    @property
    def summary_model(self) -> str | None: ...
    def __eq__(self, other: object, /) -> bool: ...

@final
class SummaryPolicy:
    """How a finished run's summary is made for later runs."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    @staticmethod
    def cut(*, request_chars: int | None = None, response_chars: int | None = None) -> SummaryPolicy:
        """The request and the response, each cut to so many characters."""
    @staticmethod
    def off() -> SummaryPolicy:
        """No run summaries."""
    @property
    def kind(self) -> Literal["cut", "off", "custom"]: ...
    @property
    def request_chars(self) -> int | None: ...
    @property
    def response_chars(self) -> int | None: ...
    def __eq__(self, other: object, /) -> bool: ...

@final
class ContextPolicy:
    """What a run reads of its thread. A field left out takes the framework's default."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    def __new__(cls, compaction: Compaction | None = None, run_summary: SummaryPolicy | None = None, *, tool_result_limit: int | None = None) -> ContextPolicy: ...
    @property
    def tool_result_limit(self) -> int: ...
    @property
    def compaction(self) -> Compaction: ...
    @property
    def run_summary(self) -> SummaryPolicy: ...
    def __eq__(self, other: object, /) -> bool: ...

@final
class OutputSpeed:
    """How fast text is sent to the screens."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    @staticmethod
    def unlimited() -> OutputSpeed:
        """As fast as the model writes."""
    @staticmethod
    def chars_per_sec(chars: float, *, max_lag: _Seconds | None = None) -> OutputSpeed:
        """At most `chars` characters a second; the text may fall behind the model by `max_lag`."""
    @property
    def kind(self) -> Literal["unlimited", "chars_per_sec"]: ...
    @property
    def chars(self) -> float | None: ...
    @property
    def max_lag(self) -> float | None: ...
    def __eq__(self, other: object, /) -> bool: ...

@final
class ModelParams:
    """What is sent with each model request."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    def __new__(
        cls,
        *,
        temperature: float | None = None,
        top_p: float | None = None,
        max_tokens: int | None = None,
        thinking: bool | None = None,
        extra: Mapping[str, Any] | None = None,
    ) -> ModelParams: ...
    @property
    def temperature(self) -> float | None: ...
    @property
    def top_p(self) -> float | None: ...
    @property
    def max_tokens(self) -> int | None: ...
    @property
    def thinking(self) -> bool | None: ...
    @property
    def extra(self) -> dict[str, Any]: ...
    def __eq__(self, other: object, /) -> bool: ...

@final
class ModelSpec:
    """What a provider knows about one model."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    def __new__(
        cls,
        *,
        context_window: int | None = None,
        output_speed: OutputSpeed | None = None,
        thinking: Literal["optional", "always", "never"] | None = None,
        params: ModelParams | None = None,
    ) -> ModelSpec: ...
    @property
    def context_window(self) -> int: ...
    @property
    def output_speed(self) -> OutputSpeed | None: ...
    @property
    def thinking(self) -> Literal["optional", "always", "never"]: ...
    @property
    def params(self) -> ModelParams: ...
    def __eq__(self, other: object, /) -> bool: ...

# ---- stores and providers ----

@final
class MemoryStore:
    """The store in memory, for tests and small demos."""

    def __new__(cls) -> MemoryStore: ...
    def agents(self) -> AgentStore: ...

@final
class MysqlStore:
    """The store on MySQL; it connects when the Runtime starts (or at `migrate()`)."""

    def __new__(cls, url: str) -> MysqlStore: ...
    def agents(self) -> AgentStore: ...
    def migrate(self) -> Coroutine[Any, Any, None]:
        """Applies the schema migrations not applied yet."""

@final
class Gemini:
    """The native Gemini Developer API, with a key supplied by the application."""

    def __new__(
        cls, api_key: str, *, base_url: str | None = None,
        models: Mapping[str, ModelSpec] | None = None, max_retries: int | None = None,
    ) -> Gemini: ...

def gemini(*, models: Mapping[str, ModelSpec] | None = None, max_retries: int | None = None) -> Gemini:
    """Read GEMINI_API_KEY. Select a model with gemini:<model-id>."""

@final
class OpenAiCompatible:
    """OpenAI Chat Completions by default. Set responses=True for the Responses API."""

    def __new__(
        cls,
        name: str,
        base_url: str,
        api_key: str,
        *,
        models: Mapping[str, ModelSpec] | None = None,
        max_retries: int | None = None,
        thinking_field: str | None = None,
        responses: bool = False,
    ) -> OpenAiCompatible: ...
    def image_generation(self, model: str) -> OpenAiCompatible:
        """Enable the Responses image generation tool for one model on a copy."""

def openai(*, models: Mapping[str, ModelSpec] | None = None) -> OpenAiCompatible:
    """OpenAI Chat Completions, using `OPENAI_API_KEY`. Raises `ModelFailedError` if missing."""

def openai_responses(*, models: Mapping[str, ModelSpec] | None = None) -> OpenAiCompatible:
    """OpenAI Responses, using `OPENAI_API_KEY` and optional `OPENAI_BASE_URL`."""

def qwen_cloud(*, models: Mapping[str, ModelSpec] | None = None) -> OpenAiCompatible:
    """Qwen Cloud, from `QWEN_API_KEY` (and `QWEN_BASE_URL`). Without a key: `ModelFailedError`."""

_ScriptItem = Text | FileRef | Call | Reply

@final
class Pause:
    def __new__(cls) -> Pause: ...
    def entered(self) -> Coroutine[Any, Any, None]: ...
    def release(self) -> None: ...

@final
class ScriptedProvider:
    """A model that answers each request with the next reply of a script, for tests."""

    def __new__(cls, script: Sequence[_ScriptItem] | None = None, *, spec: ModelSpec | None = None) -> ScriptedProvider: ...
    def script(self, model: str, replies: Sequence[_ScriptItem]) -> ScriptedProvider:
        """A script of its own for one model (`model="scripted:<model>"`); returns the provider."""
    def queue(self, reply: _ScriptItem) -> None:
        """Appends one reply to the default script, also after the Runtime is built."""
    def queue_for(self, model: str, reply: _ScriptItem) -> None:
        """Appends one reply to a model's own script."""
    @property
    def requests(self) -> list[ScriptedRequest]: ...
    def requests_for(self, model: str) -> list[ScriptedRequest]: ...
    @property
    def remaining(self) -> int: ...
    @property
    def overdrawn(self) -> int: ...
    def assert_done(self) -> None:
        """Raises `AssertionError` unless the script was used as scripted. A test ends with it."""

# ---- agents, skills ----

class _ContextSource(Protocol):
    def before_run(self, start: RunStart, /) -> ContextAddition | None | Awaitable[ContextAddition | None]: ...

@final
class RecentRuns:
    """The summaries of finished runs in these threads, given to each run as hidden messages."""

    def __new__(cls, threads: Sequence[str], limit: int | None = None) -> RecentRuns: ...

@final
class Skill:
    """A body of instructions the model reads when it needs it (or always, when preloaded)."""

    def __new__(
        cls,
        name: str,
        description: str,
        body: str | None = None,
        *,
        preload: bool = False,
        load: Callable[[], str | Awaitable[str]] | None = None,
        tool_refs: Sequence[str] | None = None,
        approval: Approval | None = None,
        pin_content: bool = False,
        revision: str | None = None,
    ) -> Skill: ...
    @property
    def revision(self) -> str | None: ...
    @staticmethod
    def from_dir(path: str | os.PathLike[str], *, approval: Approval | None = None, pin_content: bool = False) -> Skill:
        """A skill from a directory with a `SKILL.md` and the files beside it."""
    @staticmethod
    def from_document(
        markdown: str,
        files: dict[str, str] | None = None,
        *,
        approval: Approval | None = None,
        pin_content: bool = False,
    ) -> Skill:
        """Read a static SKILL.md and its text attachments without filesystem access."""
    def with_name(self, name: str) -> Skill:
        """Return a copy of the skill with a new registration name."""
    @property
    def name(self) -> str: ...
    @property
    def description(self) -> str: ...
    @property
    def front_matter(self) -> dict[str, Any]: ...
    @property
    def tool_refs(self) -> list[str]:
        """Registered tool names and toolset members selected by this Skill."""
    @property
    def is_preloaded(self) -> bool: ...
    @property
    def fingerprint(self) -> str | None: ...

@final
class SkillToolset:
    """Bind local tools and remote toolsets to the activation of one skill."""
    def __new__(cls, skill: Skill, *, tools: Sequence[Tool] | None = None,
                toolsets: Sequence[McpToolset | ScriptedToolset] | None = None) -> SkillToolset: ...
    @property
    def skill(self) -> Skill: ...
    @property
    def tools(self) -> list[str]: ...
    @property
    def toolsets(self) -> list[str]: ...

def load_skills_from_dir(path: str | os.PathLike[str]) -> list[Skill]: ...

@final
class TaskGraph:
    """Evaluate a complete snapshot of independent roots without starting work."""

    def __new__(cls, nodes: Sequence[TaskNode]) -> TaskGraph: ...
    def contains(self, node: str) -> bool: ...
    def requires(self, node: str, ancestor: str) -> bool: ...
    def plan(self, observations: dict[str, TaskObservation], max_active: int) -> TaskPlan: ...
    def stop_all(self, observations: dict[str, TaskObservation]) -> TaskPlan: ...

@final
class Collaboration:
    """Task tools and limits for one tree."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    def __new__(
        cls, *, peer_messaging: bool = False, shared_tasks: bool = False,
        max_tasks: int | None = None, max_messages: int | None = None,
        max_depth: int | None = None, max_steps: int | None = None,
    ) -> Collaboration: ...
    @property
    def peer_messaging(self) -> bool: ...
    @property
    def shared_tasks(self) -> bool: ...
    @property
    def max_tasks(self) -> int: ...
    @property
    def max_messages(self) -> int: ...
    @property
    def max_depth(self) -> int: ...
    @property
    def max_steps(self) -> int: ...
    def __eq__(self, other: object, /) -> bool: ...

@final
class Subagent:
    """An allowed subagent, checked when the parent Agent is built."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    def __new__(
        cls, key: str, description: str, *, timeout: _Seconds | None = None,
        context: Literal["task", "conversation"] = "task", refuse_questions: bool = False,
    ) -> Subagent: ...
    @property
    def key(self) -> str: ...
    @property
    def description(self) -> str: ...
    @property
    def timeout(self) -> float | None: ...
    @property
    def context(self) -> Literal["task", "conversation"]: ...
    @property
    def refuse_questions(self) -> bool: ...
    def __eq__(self, other: object, /) -> bool: ...

@final
class RememberInfo:
    __hash__: ClassVar[None]  # type: ignore[assignment]
    @property
    def key(self) -> str: ...
    @property
    def upto(self) -> Literal["thread", "always"]: ...
    @property
    def any_requester(self) -> bool: ...
    @property
    def expires_in(self) -> float | None: ...
    def matches_key(self, key: str) -> bool: ...

@final
class PermissionInfo:
    __hash__: ClassVar[None]  # type: ignore[assignment]
    @property
    def name(self) -> str: ...
    @property
    def source(self) -> Literal["tool", "group", "toolset", "skill"]: ...
    @property
    def source_name(self) -> str: ...
    @property
    def mode(self) -> Literal["open", "approval", "custom", "deny", "undeclared"]: ...
    @property
    def inherited(self) -> bool: ...
    @property
    def trust_read_only_hint(self) -> bool: ...
    @property
    def remember(self) -> RememberInfo | None: ...

@final
class Agent:
    """An agent: its key, its model, its instructions, its tools. Checked when it is made."""

    def __new__(
        cls,
        key: str,
        *,
        name: str | None = None,
        model: str,
        params: ModelParams | None = None,
        instructions: str | Sequence[str | Instruction] | None = None,
        tools: Sequence[Tool] | None = None,
        toolsets: Sequence[McpToolset | ScriptedToolset] | None = None,
        skills: Sequence[Skill | SkillToolset] | None = None,
        skill_only: Sequence[str] | None = None,
        context_sources: Sequence[RecentRuns | _ContextSource | Callable[[RunStart], ContextAddition | None | Awaitable[ContextAddition | None]]] | None = None,
        context_policy: ContextPolicy | None = None,
        output_speed: OutputSpeed | None = None,
        max_steps: int | None = None,
        max_tool_calls: int | None = None,
        tool_call_limits: dict[str, int] | None = None,
        read_messages_while_running: bool | None = None,
        subagents: Sequence[Subagent] | None = None,
        collaboration: Collaboration | None = None,
        background_agent: str | None = None,
    ) -> Agent: ...
    @property
    def key(self) -> str: ...
    @property
    def name(self) -> str: ...
    @property
    def model(self) -> str: ...
    @property
    def params(self) -> ModelParams: ...
    @property
    def instructions(self) -> list[Instruction]: ...
    def permissions(self) -> list[PermissionInfo]: ...
    @property
    def tools(self) -> list[str]: ...
    @property
    def skills(self) -> list[str]: ...
    @property
    def toolsets(self) -> list[str]: ...
    @property
    def skill_toolsets(self) -> list[SkillToolset]: ...
    @property
    def subagents(self) -> list[Subagent]: ...
    @property
    def collaboration(self) -> Collaboration | None: ...
    @property
    def background_agent(self) -> str | None: ...
    @property
    def context_policy(self) -> ContextPolicy | None: ...
    @property
    def output_speed(self) -> OutputSpeed | None: ...
    @property
    def max_steps(self) -> int: ...
    @property
    def max_tool_calls(self) -> int | None: ...
    @property
    def tool_call_limits(self) -> dict[str, int]: ...
    @property
    def read_messages_while_running(self) -> bool: ...

# ---- tools ----

@final
class Approval:
    """Ask a person first and optionally offer a reusable grant."""
    __hash__: ClassVar[None]  # type: ignore[assignment]
    def __new__(
        cls,
        *,
        message: str | None = None,
        remember: str | Literal[True] | None = None,
        upto: Literal["thread", "always"] | None = None,
        any_requester: bool = False,
        remember_expires_in: _Seconds | None = None,
        expires_in: _Seconds | None = None,
    ) -> Approval: ...

@final
class PermissionDecision:
    """What a gate decides about one tool call."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    @staticmethod
    def open() -> PermissionDecision:
        """The call runs."""
    @staticmethod
    def approval(
        message: str,
        *,
        remember: str | None = None,
        upto: Literal["thread", "always"] | None = None,
        any_requester: bool = False,
        remember_expires_in: _Seconds | None = None,
        expires_in: _Seconds | None = None,
    ) -> PermissionDecision:
        """A person approves first; `remember` offers to remember the approval under that key."""
    @staticmethod
    def input(message: str, schema: Mapping[str, Any], *, expires_in: _Seconds | None = None) -> PermissionDecision:
        """A person gives an input first, shaped by `schema`; the tool reads it as `ctx.input`."""
    @staticmethod
    def deny(reason: str) -> PermissionDecision:
        """The call is refused without asking; the model reads the reason."""
    @property
    def kind(self) -> Literal["open", "approval", "input", "deny"]: ...
    @property
    def message(self) -> str | None: ...
    def __eq__(self, other: object, /) -> bool: ...

GateDecision = PermissionDecision

@final
class ToolEvent:
    """Progress a tool sends while it works, given to `ctx.emit(..)`."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    @staticmethod
    def state(value: Any) -> ToolEvent: ...
    @staticmethod
    def activity(message_id: str, kind: str, content: Mapping[str, Any]) -> ToolEvent: ...
    @staticmethod
    def activity_patch(message_id: str, kind: str, patch: Sequence[Mapping[str, Any]]) -> ToolEvent: ...
    @staticmethod
    def custom(name: str, value: Any) -> ToolEvent: ...
    @property
    def kind(self) -> Literal["state", "activity", "activity_patch", "custom"]: ...
    def __eq__(self, other: object, /) -> bool: ...

@final
class ToolConnection:
    """A stable ID and owner without credentials."""
    __hash__: ClassVar[None]  # type: ignore[assignment]
    def __new__(cls, id: str, owner: _AuthorLike | None = None) -> ToolConnection: ...
    @property
    def id(self) -> str: ...
    @property
    def owner(self) -> Author | None: ...

@final
class ToolTarget:
    """A fixed tool destination, independent of the authenticated connection."""
    __hash__: ClassVar[None]  # type: ignore[assignment]
    def __new__(cls, service: str, target: str) -> ToolTarget: ...
    @property
    def key(self) -> str: ...

@final
class ToolOutput:
    """Keep final answer candidates separate from files for the next model call."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    def __new__(
        cls, content: str, *, attachments: Sequence[FileRef] | None = None,
        model_files: Sequence[FileRef] | None = None,
    ) -> ToolOutput: ...
    @property
    def content(self) -> str: ...
    @property
    def attachments(self) -> tuple[FileRef, ...]: ...
    @property
    def model_files(self) -> tuple[FileRef, ...]: ...

@final
class ToolContext:
    @property
    def files_enabled(self) -> bool: ...
    def save_artifact(self, name: str, mime_type: str, data: bytes) -> Coroutine[Any, Any, FileRef]:
        """Save a private file through the runtime's file_store."""
    def activities(self, kind: str) -> Coroutine[Any, Any, list[tuple[str,dict[str,Any]]]]: ...
    def _prepare_arguments(self, kwargs: dict[str, Any], fingerprint: str) -> None: ...
    def _prepared_arguments(self) -> dict[str, Any] | None: ...
    """What a tool and a gate read about the call. Use awaitable methods in async tools."""

    @property
    def connection(self) -> ToolConnection | None: ...
    @property
    def target(self) -> ToolTarget | None: ...
    @property
    def thread_id(self) -> str | None: ...
    @property
    def run_id(self) -> str: ...
    @property
    def agent(self) -> str: ...
    @property
    def tool_call_id(self) -> str: ...
    @property
    def origin(self) -> CallOrigin: ...
    @property
    def subagent_parent(self) -> SubagentParent | None: ...
    @property
    def team(self) -> TeamLink | None: ...
    @property
    def task_source(self) -> TaskSource | None: ...
    @property
    def requested_by(self) -> Author | None: ...
    @property
    def approved_by(self) -> Author | None: ...
    @property
    def data(self) -> Mapping[str, Any]: ...
    @property
    def input(self) -> Any: ...
    @property
    def is_cancelled(self) -> bool: ...
    def cancelled(self) -> Coroutine[Any, Any, None]:
        """Resolves when the run is being stopped. For `async def` tools."""
    def post_question(
        self,
        message: str,
        *,
        choices: Sequence[str] | None = None,
        response_schema: Mapping[str, Any] | None = None,
        expires_in: _Seconds | None = None,
    ) -> Coroutine[Any, Any, PostedQuestion]:
        """Leaves a question and returns at once; the answer arrives later as a message."""
    def emit(self, event: ToolEvent) -> None:
        """Sends progress to the screens watching the thread."""

@final
class Tool[F = Callable[..., Any] | None]:
    """A tool the server runs, made with `@tool` or `Tool.function(..)`. Not callable."""

    @classmethod
    def __class_getitem__(cls, item: Any) -> Any: ...

    @staticmethod
    @overload
    def function[G: Callable[[ToolContext, Any], Any]](
        name: str, description: str, schema: Mapping[str, Any], f: G, *,
        gate: Callable[[Any, ToolContext], PermissionDecision] | None = None, approval: bool | Approval = False, open: bool = False,
        idempotent: bool = False, effect: ToolEffect = "unknown", _fn: None = None,
    ) -> Tool[G]: ...
    @staticmethod
    @overload
    def function[G: Callable[..., Any]](
        name: str,
        description: str,
        schema: Mapping[str, Any],
        f: Callable[[ToolContext, Any], Any],
        *,
        gate: Callable[[Any, ToolContext], PermissionDecision] | None = None,
        approval: bool | Approval = False, open: bool = False,
        idempotent: bool = False,
        effect: ToolEffect = "unknown",
        _fn: G,
        _before_app_gate: Callable[[Any, ToolContext], PermissionDecision] | None = None,
    ) -> Tool[G]:
        """A tool from a function `f(ctx, arguments: dict)` and a hand-written schema."""
    def with_connection(self, connection: ToolConnection) -> Tool[F]: ...
    def with_target(self, target: ToolTarget) -> Tool[F]: ...
    @property
    def connection(self) -> ToolConnection | None: ...
    @property
    def target(self) -> ToolTarget | None: ...
    @property
    def name(self) -> str: ...
    @property
    def description(self) -> str: ...
    @property
    def input_schema(self) -> dict[str, Any]: ...
    @property
    def is_idempotent(self) -> bool: ...
    @property
    def effect(self) -> ToolEffect: ...
    @property
    def fn(self) -> F:
        """The function the tool was made from, for an application's own unit tests."""
    def call(self, ctx: ToolContext, arguments: Mapping[str, Any]) -> Coroutine[Any, Any, str]:
        """Runs the tool as the runtime does; a failure raises `ToolError`."""
    def __call__(self, *args: Any, **kwargs: Any) -> Never: ...

def ask_user(wait: bool | None = None) -> Tool[None]:
    """The built-in tool with which a model asks a person."""

# ---- toolsets ----

@final
class McpToolset:
    """The tools of an MCP server reached over Streamable HTTP."""

    def __new__(
        cls,
        name: str,
        url: str,
        *,
        credentials: Callable[[CredentialRequest], str | None | Awaitable[str | None]] | None = None,
        account: str | None = None,
        account_owner: _AuthorLike | None = None,
        connection: ToolConnection | None = None,
        target: ToolTarget | None = None,
        tools: Sequence[str] | None = None,
        gate: Callable[[ToolsetTool, dict[str, Any], ToolContext], PermissionDecision] | None = None,
        policy: dict[str, Any] | None = None,
        idempotent: Sequence[str] | None = None,
        timeout: _Seconds | None = None,
        headers: Mapping[str, str] | None = None,
        client_info: tuple[str, str] | None = None,
        effects: dict[str, ToolEffect] | None = None,
    ) -> McpToolset: ...
    @staticmethod
    def from_config(
        data: dict[str, Any],
        *,
        credentials: Callable[[CredentialRequest], str | None | Awaitable[str | None]] | None = None,
        effects: dict[str, ToolEffect] | None = None,
    ) -> McpToolset: ...
    @property
    def connection(self) -> ToolConnection | None: ...
    @property
    def target(self) -> ToolTarget | None: ...
    @property
    def name(self) -> str: ...
    @property
    def account(self) -> str | None: ...
    @property
    def account_owner(self) -> Author | None: ...

@final
class ScriptedToolset:
    """A toolset for tests: fixed tools, fixed results, the calls it received."""

    def __new__(
        cls,
        name: str,
        *,
        tools: Mapping[str, str],
        results: Mapping[str, Any] | None = None,
        account: str | None = None,
        account_owner: _AuthorLike | None = None,
        connection: ToolConnection | None = None,
        target: ToolTarget | None = None,
        gate: Callable[[ToolsetTool, dict[str, Any], ToolContext], PermissionDecision] | None = None,
        policy: dict[str, Any] | None = None,
        idempotent: Sequence[str] | None = None,
        effects: dict[str, ToolEffect] | None = None,
    ) -> ScriptedToolset: ...
    @property
    def name(self) -> str: ...
    @property
    def calls(self) -> list[ToolsetCall]: ...

# ---- questions ----

@final
class Answer:
    """A person's answer to a blocking question."""

    __hash__: ClassVar[None]  # type: ignore[assignment]
    @staticmethod
    def approve(question_id: str, *, remember: Literal["thread", "always"] | None = None) -> Answer: ...
    @staticmethod
    def reject(question_id: str, *, reason: str | None = None) -> Answer: ...
    @staticmethod
    def reply(question_id: str, value: Any) -> Answer: ...
    @property
    def question_id(self) -> str: ...
    @property
    def kind(self) -> Literal["approve", "reject", "reply"]: ...
    @property
    def remember(self) -> Literal["thread", "always"] | None: ...
    @property
    def reason(self) -> str | None: ...
    @property
    def value(self) -> Any: ...
    def __eq__(self, other: object, /) -> bool: ...

# ---- the runtime ----

@final
class QuestionTaskContext:
    @property
    def root_id(self) -> str: ...
    @property
    def root_request_id(self) -> str | None: ...
    @property
    def context_agents(self) -> tuple[str, ...]: ...

@final
class TaskHandle:
    """One durable logical task, which may span several runs."""

    @property
    def thread_id(self) -> str: ...
    @property
    def id(self) -> str: ...
    @property
    def result_message_id(self) -> str: ...
    def publish_result(self, *, by: _AuthorLike) -> Coroutine[Any, Any, str]: ...
    def origin(self, *, by: _AuthorLike) -> Coroutine[Any, Any, TaskOrigin | None]: ...
    def snapshot(self) -> Coroutine[Any, Any, TaskSnapshot]: ...
    def family(self, *, by: _AuthorLike) -> Coroutine[Any, Any, list[TaskSnapshot]]: ...
    def tool_results(self, *, by: _AuthorLike) -> Coroutine[Any, Any, list[tuple[RunToolOutcome, VerifiedToolResult | None]]]: ...
    def context_agents(self, *, by: _AuthorLike) -> Coroutine[Any, Any, list[str]]: ...
    def wait(self) -> Coroutine[Any, Any, TaskSnapshot]: ...
    def usage(self, *, by: _AuthorLike) -> Coroutine[Any, Any, TaskUsage]: ...
    def wait_for_questions(self, *, by: _AuthorLike) -> Coroutine[Any, Any, list[PendingQuestion] | None]: ...
    def tool_outcomes(self, *, by: _AuthorLike) -> Coroutine[Any, Any, list[TaskToolOutcome]]: ...
    def tool_dispatch(self, outcome: TaskToolOutcome, *, by: _AuthorLike) -> Coroutine[Any, Any, ToolDispatch | None]: ...
    def tool_result(self, outcome: TaskToolOutcome, *, by: _AuthorLike) -> Coroutine[Any, Any, VerifiedToolResult | None]: ...
    def deliver_event(
        self, *, by: _AuthorLike, source: str, event_id: str, reference: str,
    ) -> Coroutine[Any, Any, TaskInputReceipt]: ...
    @overload
    def input_receipt(
        self, *, by: _AuthorLike, source: str, event_id: str, message_id: None = None,
    ) -> Coroutine[Any, Any, TaskInputReceipt | None]: ...
    @overload
    def input_receipt(
        self, *, by: _AuthorLike, source: None = None, event_id: None = None, message_id: str,
    ) -> Coroutine[Any, Any, TaskInputReceipt | None]: ...
    @overload
    def input_observation(
        self, *, by: _AuthorLike, source: str, event_id: str, message_id: None = None,
    ) -> Coroutine[Any, Any, TaskInputObservation | None]: ...
    @overload
    def input_observation(
        self, *, by: _AuthorLike, source: None = None, event_id: None = None, message_id: str,
    ) -> Coroutine[Any, Any, TaskInputObservation | None]: ...
    def steer(self, message: str, *, by: _AuthorLike, message_id: str) -> Coroutine[Any, Any, None]: ...
    def steer_once(self, message: str, *, by: _AuthorLike, request_id: str) -> Coroutine[Any, Any, None]: ...
    def cancel(self) -> Coroutine[Any, Any, None]: ...

@final
class DispatchHandle:
    @property
    def thread_id(self) -> str: ...
    @property
    def message_id(self) -> str: ...
    @property
    def replayed(self) -> bool: ...
    def snapshot(self) -> Coroutine[Any, Any, DispatchSnapshot]: ...
    def wait(self) -> Coroutine[Any, Any, DispatchSnapshot]: ...
    def cancel(self) -> Coroutine[Any, Any, None]: ...

@final
class RunRelations:
    """Continuation and dispatch links in a single scope."""
    def ancestors(self, run_id: str) -> list[str]: ...
    def downstream(self, run_ids: Sequence[str]) -> list[str]: ...
    def dispatch_id(self, run_id: str) -> str | None: ...

@final
class ToolDispatch:
    """Host-only dispatch facts. Never pass this to a model or client."""
    @property
    def arguments(self) -> str: ...
    @property
    def connection(self) -> ToolConnection | None: ...
    @property
    def target(self) -> ToolTarget | None: ...
    @property
    def allowed_by(self) -> Literal["gate", "approval", "grant"]: ...
    @property
    def approved_by(self) -> Author | None: ...
    @property
    def grant_id(self) -> int | None: ...
    @property
    def retries(self) -> int: ...

@final
class VerifiedToolResult:
    """Private server read. Persist only the reference."""
    @property
    def reference(self) -> ToolResultRef: ...
    @property
    def call(self) -> RunToolOutcome: ...
    @property
    def agent_instance(self) -> str | None: ...
    @property
    def connection(self) -> ToolConnection | None: ...
    @property
    def target(self) -> ToolTarget | None: ...
    @property
    def requested_by(self) -> Author | None: ...
    @property
    def run_status(self) -> str: ...
    @property
    def result_run_status(self) -> str | None: ...
    @property
    def allowed_by(self) -> Literal["gate", "approval", "grant"] | None: ...
    @property
    def approved_by(self) -> Author | None: ...
    @property
    def arguments(self) -> str: ...
    @property
    def content(self) -> str: ...

@final
class RunHandle:
    """A run address. A reattached handle defers its first read until use."""

    @property
    def thread_id(self) -> str | None: ...
    @property
    def run_id(self) -> str: ...
    @property
    def status(self) -> Literal["queued", "running", "interrupted", "succeeded", "failed", "cancelled", "merged"] | None: ...
    @property
    def run_ref(self) -> RunRef: ...
    def launched_tasks(self, thread: str, *, by: _AuthorLike) -> Coroutine[Any, Any, list[TaskHandle]]: ...
    def progress(self, *, by: _AuthorLike) -> Coroutine[Any, Any, RunProgress]: ...
    def answer(self, answers: Sequence[Answer], *, by: _AuthorLike) -> Coroutine[Any, Any, RunHandle]: ...
    def answer_once(self, answers: Sequence[Answer], *, by: _AuthorLike, request_id: str) -> Coroutine[Any, Any, None]: ...
    def cancel(self) -> Coroutine[Any, Any, None]: ...
    def messages(self) -> Coroutine[Any, Any, list[StoredMessage]]: ...
    def dispatch(self) -> Coroutine[Any, Any, DispatchHandle | None]: ...
    def relations(self) -> Coroutine[Any, Any, RunRelations]: ...
    def tool_call(self, tool_call_id: str) -> Coroutine[Any, Any, RunToolOutcome | None]: ...
    def tool_results(self, *, by: _AuthorLike) -> Coroutine[Any, Any, list[tuple[RunToolOutcome, VerifiedToolResult | None]]]: ...
    def tool_result(self, call: str | ToolResultRef, *, by: _AuthorLike | None = None) -> Coroutine[Any, Any, VerifiedToolResult | None]: ...
    def current_status(
        self,
    ) -> Coroutine[Any, Any, Literal["queued", "running", "interrupted", "succeeded", "failed", "cancelled", "merged"]]:
        """Read the exact stored run's status, without following continuations."""
    def wait(self) -> Coroutine[Any, Any, RunResult]:
        """Waits for the run to end and returns its result."""

@final
class NativeRuntime:
    def lookup_agent(self, key: str) -> Awaitable[StoredAgent | None]: ...
    def validator(self) -> AgentValidator: ...
    """The facade `Runtime` that `stonetread.Runtime` holds once started."""

    def _begin_shutdown(self) -> None: ...
    def _release_callbacks(self) -> None: ...
    def _close_now(self) -> None: ...
    def shutdown(self) -> Awaitable[None]: ...
    def worker_status(self) -> Awaitable[WorkerStatus]: ...
    def is_ready(self) -> bool: ...
    def prune_history(self, inactive_grants_before: datetime.datetime | None, completed_model_calls_before: datetime.datetime | None, max_rows: int) -> Awaitable[int]: ...
    def purge_standalone(self, root: str, finished_before: datetime.datetime, max_rows: int) -> Awaitable[bool]: ...
    def respond(self, thread: str, agent: str, request: dict[str, Any] | bytes | str, by: _AuthorLike, after: int | None = None, *, stream: Literal["auto", "run", "thread"] = "auto") -> Awaitable[ResponseSubscription]: ...
    def respond_with(
        self, thread: str, agent: str, request: dict[str, Any] | bytes | str, by: _AuthorLike,
        after: int | None = None, *, skills: Sequence[str], output_speed: OutputSpeed | None, starts_after: str | None,
    ) -> Awaitable[ResponseSubscription]: ...
    def receive(self, thread: str, request: dict[str, Any] | bytes | str, by: _AuthorLike) -> Awaitable[Received]: ...
    def accept_agui(self, thread: str, agent: str, request: dict[str, Any] | bytes | str, by: _AuthorLike) -> Awaitable[None]: ...
    def accept_agui_with(
        self, thread: str, agent: str, request: dict[str, Any] | bytes | str, by: _AuthorLike, *,
        skills: Sequence[str], output_speed: OutputSpeed | None, starts_after: str | None,
    ) -> Awaitable[list[str]]: ...
    def accept_message(self, thread: str, agent: str, message: ExternalMessage, by: _AuthorLike) -> Awaitable[AcceptedMessage]: ...
    def read_file(self, thread: str, file: FileRef, by: _AuthorLike) -> Awaitable[bytes]: ...
    def read_message_page(self, thread: str, cursor: MessageCursor | None, by: _AuthorLike, scan_limit: int) -> Awaitable[MessagePage]: ...
    def read_output_page(self, thread: str, cursor: OutputCursor | None, scan_limit: int) -> Awaitable[OutputPage]: ...
    def start_task(
        self, thread: str, agent: str, instruction: str | Message, by: _AuthorLike,
        request_id: str | None, reply_to: int | None, *, inherit_context: bool, publish_result: bool,
        refuse_questions: bool, reuse_thread_grants: bool,
        skills: Sequence[str], task_timeout: _Seconds | None = None,
        subtree_limits: dict[str, Collaboration] | None = None,
        delegate_attachments: dict[str, Sequence[FileRef]] | None = None,
        agent_instance: str | None = None, delegate_instances: dict[str, str] | None = None,
    ) -> Awaitable[TaskHandle]: ...
    def wait_tasks(self, thread: str, tasks: Sequence[str], by: _AuthorLike) -> Awaitable[list[TaskSnapshot]]: ...
    def task_for_request(self, thread: str, request_id: str, by: _AuthorLike) -> Awaitable[TaskHandle | None]: ...
    def task_handle(self, thread: str, task_id: str) -> Awaitable[TaskHandle]: ...
    def open_task(self, thread: str, task_id: str) -> Awaitable[tuple[TaskHandle, TaskSnapshot]]: ...
    def tasks_for_requests(self, thread: str, request_ids: Sequence[str]) -> Awaitable[list[TaskSnapshot]]: ...
    def recheck_waiting_tasks(self) -> Awaitable[None]: ...
    def tasks(self, thread: str) -> Awaitable[list[TaskSnapshot]]: ...
    def subscribe_run_text(self, run: RunRef, by: _AuthorLike, after: RunTextCursor | None) -> tuple[RunTextSubscription, asyncio.Future[None]]: ...
    def subscribe_task(self, thread: str, task_id: str, by: _AuthorLike, after: int | None) -> tuple[ResponseSubscription, asyncio.Future[None]]: ...
    def watch_tasks(self, thread: str, by: _AuthorLike, task_id: str | None) -> tuple[TaskSubscription, asyncio.Future[None]]: ...
    def dispatch_agui(self, thread: str, request: dict[str, Any] | bytes | str, by: _AuthorLike, plans: dict[str, DispatchPlan]) -> Awaitable[list[DispatchHandle]]: ...
    def dispatch(self, thread: str, message: Message, plan: DispatchPlan) -> Awaitable[DispatchHandle]: ...
    def dispatch_handle(self, thread: str, message_id: str) -> Awaitable[DispatchHandle]: ...
    def run(
        self,
        thread: str | None,
        agent: str,
        *,
        messages: Sequence[Message],
        agent_instance: str | None,
        delegate_instances: dict[str, str] | None,
        client_tools: Sequence[dict[str, Any]] | None,
        requested_by: _AuthorLike | None,
        run_id: str | None,
        starts_after: str | None,
        wait_for: Sequence[str],
        skills: Sequence[str],
        output_speed: OutputSpeed | None,
    ) -> Awaitable[RunHandle]: ...
    def append(self, thread: str, messages: Sequence[Message]) -> Awaitable[int]: ...
    def questions_for(
        self, by: _AuthorLike, *, thread: str | None, agent_instance: str | None,
        task: str | None, run: RunRef | None, kind: str | None, limit: int | None, after: str | None,
    ) -> Awaitable[QuestionPage]: ...
    def answer(self, thread: str, answers: Sequence[Answer], by: _AuthorLike) -> Awaitable[RunHandle]: ...
    def answer_once(self, thread: str, answers: Sequence[Answer], by: _AuthorLike, request_id: str) -> Awaitable[None]: ...
    def submit_tool_results(self, thread: str, results: Sequence[Any]) -> Awaitable[list[RunHandle]]: ...
    def run_handle(self, run: RunRef) -> RunHandle: ...
    def run_progress(self, requests: Sequence[tuple[RunRef, _AuthorLike]]) -> Awaitable[list[RunProgress | None]]: ...
    def cancel_foreground(self, thread: str) -> Awaitable[None]: ...
    def cancel_thread(self, thread: str) -> Awaitable[None]: ...
    def subscribe(self, thread: str, after: int | None, beginning: bool, until_idle: bool) -> tuple[ResponseSubscription, asyncio.Future[None]]: ...
    def watch(self, threads: Sequence[str]) -> tuple[WatchSubscription, asyncio.Future[None]]: ...
    def thread_exists(self, thread: str) -> Awaitable[bool]: ...
    def run_snapshot(self, thread: str, run_id: str) -> Awaitable[RunSnapshot]: ...
    def snapshot(self, thread: str) -> Awaitable[ThreadSnapshot]: ...
    def subagent_runs(self, thread: str) -> Awaitable[list[SubagentRun]]: ...
    def thread_usage(self, thread: str, by: _AuthorLike) -> Awaitable[ThreadUsage]: ...
    def thread_activity(self, thread: str) -> Awaitable[ThreadActivity]: ...
    def stored_messages(self, thread: str) -> Awaitable[list[StoredMessage]]: ...
    def public_messages(self, keys: Sequence[tuple[str, str]]) -> Awaitable[list[StoredMessage | None]]: ...
    def last_event_seq(self, thread: str) -> Awaitable[int]: ...
    def run_summaries(self, *, agent: str | None, threads: Sequence[str] | None, limit: int | None) -> Awaitable[list[RunSummary]]: ...
    def grants(
        self, *, granted_by: _AuthorLike | None, agent: str | None, agent_instance: str | None, thread: str | None, include_revoked: bool
    ) -> Awaitable[list[Grant]]: ...
    def grant(
        self,
        agent: str,
        key: str,
        *,
        granted_by: _AuthorLike,
        agent_instance: str | None,
        account: str | None,
        connection: ToolConnection | None,
        target: ToolTarget | None,
        requested_by: _AuthorLike | None,
        any_requester: bool,
        thread: str | None,
        every_thread: bool,
        expires_in: _Seconds | None,
    ) -> Awaitable[Grant]: ...
    def revoke_grant(self, grant_id: int, by: _AuthorLike) -> Awaitable[None]: ...
    def archive_thread(self, thread: str) -> Awaitable[None]: ...
    def delete_thread(self, thread: str) -> Awaitable[None]: ...

def build_validator(
    config: Mapping[str, Any], runtime: Any, claim: int,
) -> Awaitable[AgentValidator]: ...
def start(config: Mapping[str, Any], runtime: Any, claim: int) -> Awaitable[NativeRuntime]: ...

# ---- testing ----

def observers_delivered(runtime: NativeRuntime) -> Awaitable[None]: ...
def run_start(agent: str, thread: str) -> RunStart: ...
def tool_context(
    agent: str,
    *,
    thread: str | None = None,
    run: str | None = None,
    tool_call: str | None = None,
    requested_by: _AuthorLike | None = None,
    approved_by: _AuthorLike | None = None,
    input: Any = None,
    data: Mapping[str, Any] | None = None,
    origin: CallOrigin | None = None,
) -> ToolContext: ...


@final
class ResponseSubscription:
    def next_frame(self) -> Awaitable[Frame]: ...
    def next_sse(self) -> Awaitable[bytes]: ...
    def close(self) -> Awaitable[None]: ...

@final
class RunTextSubscription:
    def next_event(self) -> Awaitable[RunTextEvent]: ...
    def close(self) -> Awaitable[None]: ...

@final
class WatchSubscription:
    def next_update(self) -> Awaitable[ThreadUpdated]: ...
    def close(self) -> Awaitable[None]: ...

@final
class TaskSubscription:
    def next_tasks(self) -> Awaitable[list[TaskSnapshot]]: ...
    def close(self) -> Awaitable[None]: ...

def last_event_id(header: str | bytes | None) -> int | None: ...

@final
class AgentSpec:
    @staticmethod
    def from_yaml(text: str | bytes) -> AgentSpec: ...
    @staticmethod
    def from_json(text: str | bytes) -> AgentSpec: ...
    @staticmethod
    def from_dict(value: dict[str, Any]) -> AgentSpec: ...
    @property
    def key(self) -> str: ...
    @property
    def background_agent(self) -> str | None: ...
    @property
    def instructions(self) -> str: ...
    @property
    def name(self) -> str | None: ...
    def to_dict(self) -> dict[str, Any]: ...
    def declared_resources(self) -> AgentResources: ...

@final
class StoredAgent:
    def __new__(cls, spec: AgentSpec, revision: str) -> StoredAgent: ...
    @property
    def spec(self) -> AgentSpec: ...
    @property
    def revision(self) -> str: ...
    def to_dict(self) -> dict[str, Any]: ...

@final
class AgentValidator:
    def check(
        self, spec: AgentSpec, *, candidates: Sequence[CandidateRef] | None = None,
    ) -> Coroutine[Any, Any, CheckedAgent]: ...

@final
class CheckedAgent:
    @property
    def spec(self) -> AgentSpec: ...
    def resources(self) -> AgentResources: ...
    def tool_requirements(self) -> ToolRequirements: ...

@final
class AgentCatalog:
    def __new__(
        cls, *, tools: Sequence[Tool] | None = None,
        toolsets: Sequence[McpToolset | ScriptedToolset] | None = None,
        skills: Sequence[Skill | SkillToolset] | None = None,
        skill_only: Sequence[str] | None = None,
        models: Mapping[str,tuple[str,str]] | None = None,
        toolset_providers: Mapping[str,Callable[[ToolsetRequest],McpToolset | ScriptedToolset | None | Awaitable[McpToolset | ScriptedToolset | None]]] | None = None,
        background_agents: Sequence[str] | None = None,
    ) -> AgentCatalog: ...
    def inventory(self) -> CatalogInventory: ...
    def check(self, spec: AgentSpec) -> AgentResources: ...
    def tool_requirements(self, spec: AgentSpec) -> ToolRequirements: ...
    def assemble_for_resolver(self, spec: AgentSpec, start: RunStart, layer: AgentLayer | None = None) -> Coroutine[Any, Any, Agent]: ...

@final
class AgentDir:
    def preloaded(self) -> list[StoredAgent]: ...
    def __new__(cls, path: str | os.PathLike[str]) -> AgentDir: ...
    def get(self, key: str) -> Coroutine[Any, Any, StoredAgent | None]: ...
    def reload(self, runtime: Any) -> Coroutine[Any, Any, None]: ...

@final
class AgentStore:
    def __new__(cls) -> AgentStore: ...
    def get(self, key: str) -> Coroutine[Any, Any, StoredAgent | None]: ...
    def install(self, drafts: Sequence[CheckedAgent], by: str) -> Coroutine[Any, Any, list[StoredAgent]]: ...
    def create(self, agent: CheckedAgent, by: str) -> Coroutine[Any, Any, StoredAgent]: ...
    def update(self, agent: CheckedAgent, expected: str, by: str) -> Coroutine[Any, Any, StoredAgent]: ...
    def delete(self, key: str, expected: str, by: str) -> Coroutine[Any, Any, None]: ...
    def active_revisions(self, pins: Sequence[tuple[str, str]]) -> Coroutine[Any, Any, list[StoredAgent | None]]: ...
    def list(self, after: str | None = None, limit: int = 50) -> Coroutine[Any, Any, list[StoredAgent]]: ...
    def get_revision(self, key: str, revision: str) -> Coroutine[Any, Any, AgentRevision | None]: ...
    def history(self, key: str, before: str | None = None, limit: int = 50) -> Coroutine[Any, Any, _History]: ...

_History = list[AgentRevision]

@final
class UiCatalog:
    @staticmethod
    def from_json(text: str) -> UiCatalog: ...
    @staticmethod
    def basic(version: str = "1.0") -> UiCatalog: ...
    def keeping(self, names: Sequence[str]) -> UiCatalog: ...
    @property
    def version(self) -> str: ...
    def to_json(self) -> str: ...

def render_tool(catalog: UiCatalog) -> Tool[None]: ...
def user_action(request: dict[str, Any]) -> dict[str, Any] | None: ...
