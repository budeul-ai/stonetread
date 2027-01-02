"""Data records accepted and returned by the Python runtime.

Records are frozen dataclasses. They can be built
positionally as the example pages write them (`Instruction("project", "..")`,
`ClientToolResult(call.id, "..")`). The runtime builds them when it hands data out, and reads
their attributes when the application hands one in. An application may build any of them itself,
for example a `PendingQuestion` to test its own `may_answer` function.
"""

from __future__ import annotations

import builtins
import datetime
import json
from collections.abc import Mapping, Sequence
from dataclasses import KW_ONLY, dataclass, field
from typing import TYPE_CHECKING, Any, Literal, NotRequired, TypedDict

from ._native import FileRef, MessageCursor, QuestionTaskContext

if TYPE_CHECKING:
    from ._errors import StoneTreadError
    from ._native import Collaboration, OutputSpeed, Pause, RunHandle, VerifiedToolResult, ToolTarget, ToolConnection

__all__ = [
    "AcceptedMessage",
    "Activity",
    "AguiRunOptions",
    "Author",
    "BackgroundAccess",
    "BackgroundRequest",
    "BackgroundStart",
    "Call",
    "CallOrigin",
    "ChatMessage",
    "ClientToolResult",
    "ContextAddition",
    "CredentialRequest",
    "DispatchPlan",
    "DispatchSnapshot",
    "DispatchStep",
    "ExternalMessage",
    "FileContext",
    "FileWrite",
    "FinishedRun",
    "FinishedTask",
    "WaitingTask",
    "Frame",
    "Grant",
    "Instruction",
    "Message",
    "MessagePage",
    "OutputCursor",
    "OutputMessage",
    "OutputPage",
    "PendingQuestion",
    "QuestionPage",
    "PostedQuestion",
    "ProviderFile",
    "Received",
    "RememberOffer",
    "Reply",
    "RunProgress",
    "RunRef",
    "RunResult",
    "RunStart",
    "RunSummary",
    "RunTextCursor",
    "RunTextEvent",
    "RunUsage",
    "ScriptedRequest",
    "StoredMessage",
    "SubagentParent",
    "SubagentRun",
    "TaskDecision",
    "TaskInputObservation",
    "TaskInputReceipt",
    "TaskMember",
    "TaskNode",
    "TaskObservation",
    "TaskOrigin",
    "TaskPlan",
    "TaskSnapshot",
    "TaskSource",
    "TaskToolOutcome",
    "TaskUsage",
    "TeamLink",
    "ThreadActivity",
    "Text",
    "RunSnapshot",
    "RunToolCall",
    "RunToolOutcome",
    "ToolResultRef",
    "ThreadSnapshot",
    "ThreadUpdated",
    "ThreadUsage",
    "WorkerStatus",
    "ToolCall",
    "ToolCallRequest",
    "ToolEffect",
    "ToolHints",
    "ToolsetCall",
    "ToolsetTool",
    "Usage",
]

Role = Literal["system", "developer", "user", "assistant", "tool", "reasoning", "activity"]
Outcome = Literal["succeeded", "interrupted", "cancelled", "failed"]
QuestionKind = Literal["approval", "input", "client_tool", "retry"]
RunsOn = Literal["server", "client", "toolset"]
TaskStatus = Literal[
    "queued", "running", "waiting", "waiting_input", "completed", "cancelled", "expired", "failed",
]
ToolEffect = Literal[
    "read_only", "isolated_execution", "workspace_change", "external_change",
    "operational_change", "unknown",
]

ToolCallStatus = Literal[
    "pending", "awaiting_approval", "awaiting_client", "approved", "running",
    "succeeded", "failed", "rejected", "denied", "cancelled", "expired", "unknown",
    "awaiting_subagent",
]
ToolOutcomeReason = Literal[
    "user_rejected", "question_expired", "questions_disabled", "no_approver",
    "question_limit", "insufficient_time", "policy_denied", "recheck_failed",
    "cancelled", "tool_failed", "result_unknown",
]


class Author(str):
    """Who wrote something or asked for something: an id such as `"user:1"`, with an optional
    display name. It is a `str` (the id), so it compares equal to its id, two authors are equal by
    id, and it can be passed wherever a string goes."""

    def __new__(cls, id: str, name: str | None = None) -> Author:
        if not isinstance(id, str):
            raise TypeError(f"an author's id is a str, not {type(id).__name__}")
        if name is not None and not isinstance(name, str):
            raise TypeError(f"an author's name is a str or None, not {type(name).__name__}")
        self = super().__new__(cls, id)
        # A `str` subclass cannot have slots of its own; the name sits in the instance's dict,
        # written once here, and `__setattr__` refuses every later change.
        self.__dict__["_name"] = name
        return self

    @property
    def name(self) -> str | None:
        """The display name, or `None`."""
        name: str | None = self.__dict__["_name"]
        return name

    @property
    def id(self) -> str:
        """The id, as a plain `str`."""
        return str.__str__(self)

    def __setattr__(self, name: str, value: object) -> None:
        raise AttributeError("an Author cannot be changed")

    def __delattr__(self, name: str) -> None:
        raise AttributeError("an Author cannot be changed")

    def __repr__(self) -> str:
        name = self.name
        if name is None:
            return f"Author({self.id!r})"
        return f"Author({self.id!r}, name={name!r})"

    def __reduce__(self) -> tuple[Any, ...]:
        return (Author, (self.id, self.name))


@dataclass(frozen=True, slots=True)
class Instruction:
    """A layer of instructions: where it comes from (`"agent"`, `"project"`, ..) and its text."""

    source: str
    text: str


@dataclass(frozen=True, slots=True)
class Activity:
    """What an activity message shows: its type and its content."""

    kind: str
    content: dict[str, Any]


@dataclass(frozen=True, slots=True)
class ToolCall:
    """A tool call a model made. `arguments` is the JSON text as the model wrote it."""

    id: str
    name: str
    arguments: str
    runs_on: RunsOn = "server"
    toolset: str | None = None
    account: str | None = None
    account_owner: Author | None = None
    target: ToolTarget | None = field(default=None, kw_only=True)

    @property
    def connection(self) -> ToolConnection | None:
        """The authenticated connection. Fixed destinations are available separately."""
        from ._native import ToolConnection

        return ToolConnection(self.account, self.account_owner) if self.account else None

    def arguments_json(self) -> Any:
        """The arguments read as JSON. `ValueError` when the model wrote JSON that does not parse."""
        return json.loads(self.arguments)


def _attachments(parts: tuple[str | FileRef, ...]) -> tuple[FileRef, ...]:
    return tuple(part for part in parts if isinstance(part, FileRef))


@dataclass(frozen=True)
class Message:
    """A message of a thread. Build one with `Message.user(..)`, `.assistant(..)`, `.tool(..)`,
    `.reasoning(..)` : they use core's defaults and generate the id."""

    id: str
    role: Role
    author: Author | None
    content: str
    tool_calls: list[ToolCall]
    tool_call_id: str | None
    activity: Activity | None
    in_context: bool
    visible: bool
    for_agent: str | None
    incomplete: bool
    question_id: str | None
    metadata: dict[str, Any]
    allowed_by: Literal["gate", "approval", "grant"] | None = field(default=None, kw_only=True)
    approved_by: Author | None = field(default=None, kw_only=True)
    parts: tuple[str | FileRef, ...] = field(default=(), kw_only=True)
    deliverables: tuple[FileRef, ...] = field(default=(), kw_only=True)

    @property
    def attachments(self) -> tuple[FileRef, ...]:
        """Files in part order. Tool delivery candidates are kept in deliverables."""
        return _attachments(self.parts)

    @property
    def text(self) -> str:
        """The text (for a tool message, the result)."""
        return self.content

    @staticmethod
    def user(
        content: str | Sequence[str | FileRef] = "", *, author: str | None = None,
        id: str | None = None, attachments: Sequence[FileRef] = (),
    ) -> Message:
        """Use a string and trailing attachments, or interleave strings and FileRef values.

        The id is generated unless given. The text projection joins text parts as written.
        A plain string keeps the original compact message format with empty parts.
        """
        from . import _native

        return _native.message_user(content, author, id, attachments)

    @staticmethod
    def assistant(content: str, *, author: str | None = None, id: str | None = None) -> Message:
        """Something an agent said."""
        from . import _native

        return _native.message_assistant(content, author, id)

    @staticmethod
    def tool(tool_call_id: str, content: str, *, id: str | None = None) -> Message:
        """The result of a tool call."""
        from . import _native

        return _native.message_tool(tool_call_id, content, id)

    @staticmethod
    def reasoning(content: str, *, id: str | None = None) -> Message:
        """A model's thinking, kept for a person to read."""
        from . import _native

        return _native.message_reasoning(content, id)


@dataclass(frozen=True)
class StoredMessage(Message):
    """A message as the store keeps it: with its sequence number, its run and when it was stored."""

    seq: int
    run_id: str | None
    created_at: datetime.datetime


@dataclass(frozen=True, slots=True)
class ContextAddition:
    """What a context source adds to a run as it starts: instructions after the agent's, and
    hidden messages."""

    instructions: Sequence[Instruction] = ()
    messages: Sequence[Message] = ()


@dataclass(frozen=True, slots=True)
class RunRef:
    """Durable run address. Independent continuations also identify their original run."""

    thread_id: str | None
    run_id: str
    root_run_id: str | None = None


@dataclass(frozen=True, slots=True)
class RunProgress:
    """One request and its blocking continuations. Usage excludes delegated work."""

    origin: RunRef
    agent: str
    current: RunHandle
    usage: Usage


@dataclass(frozen=True, slots=True)
class SubagentParent:
    """The original assignment of a delegated run."""

    run: RunRef
    tool_call_id: str
    question_id: str
    context: Literal["task", "conversation"]


@dataclass(frozen=True, slots=True)
class SubagentRun:
    """One delegate_task call. The run's status is None before admission."""

    agent: str
    tool_call_id: str
    parent: RunRef
    run: RunRef
    status: Literal["queued", "running", "interrupted", "succeeded", "failed", "cancelled", "merged"] | None


@dataclass(frozen=True, slots=True)
class TeamLink:
    """How this tool call belongs to a task and a conversation."""

    thread_id: str
    root_id: str
    task_id: str
    instance_id: str


@dataclass(frozen=True, slots=True)
class FileContext:
    """Scope and current operation to check against the application's access policy."""

    purpose: Literal["admit", "delegate", "model", "save", "publish", "read"]
    by: Author
    agent: str | None
    thread_id: str | None
    root_run_id: str | None
    run_id: str | None
    team: TeamLink | None
    tool_call_id: str | None
    model: str | None


@dataclass(frozen=True, slots=True)
class FileWrite:
    """Store privately by key. Repeated writes must match the saved content and metadata."""

    key: str
    name: str
    mime_type: str
    bytes: builtins.bytes = field(repr=False)


@dataclass(frozen=True, slots=True)
class ProviderFile:
    """Provider-owned output to copy into the application's private store by key."""

    key: str
    provider: str
    id: str = field(repr=False)
    container_id: str | None = field(repr=False)
    name: str


@dataclass(frozen=True, slots=True)
class TaskSource:
    """Verified user message position in its owning conversation."""

    message_id: str
    seq: int


@dataclass(frozen=True, slots=True)
class TaskOrigin:
    """The original request and the exact foreground run and call that launched a private task.

    source identifies one verified input in the run's conversation when unambiguous.
    The task's destination can be a different conversation.
    """

    request: RunRef
    run: RunRef
    tool_call_id: str
    source: TaskSource | None
    lead: str
    launcher: str
    agent_instance: str | None = None


@dataclass(frozen=True, slots=True)
class BackgroundRequest:
    """A model-proposed action. Only the host may select the destination and limits."""

    origin: TaskOrigin
    requested_by: Author
    request_id: str
    action: Literal["start", "list", "inspect", "steer", "cancel"]
    instruction: str | None = None
    task_id: str | None = None
    agent: str | None = None
    message: str | None = None


@dataclass(frozen=True, slots=True)
class BackgroundAccess:
    """Permit one listing, inspection or control action in this conversation."""

    thread: str


@dataclass(frozen=True, slots=True)
class BackgroundStart:
    """Authorize one private root. An omitted instruction preserves the proposal.

    Choose a stable request_id for a stricter per-input limit, or keep the
    runtime's call identity. No publishing or remembered grants are enabled.
    Only inherit attachments from a verified, matching user input. Explicit
    delegate bindings grant no additional permissions.
    """

    thread: str
    agent: str
    _: KW_ONLY
    instruction: str | None = None
    request_id: str | None = None
    reply_to: int | None = None
    inherit_context: bool = False
    refuse_questions: bool = False
    skills: Sequence[str] = ()
    task_timeout: float | datetime.timedelta | None = None
    subtree_limits: Mapping[str, Collaboration] | None = None
    agent_instance: str | None = None
    delegate_instances: Mapping[str, str] | None = None
    inherit_attachments: bool = False


@dataclass(frozen=True, slots=True)
class CallOrigin:
    """The conversation and delegation path verified by the runtime."""

    thread_id: str | None = None
    task_id: str | None = None
    subagent_run_id: str | None = None
    path: tuple[str, ...] = ()

    @property
    def is_delegated(self) -> bool:
        """Whether a task or a subagent made this call."""
        return self.task_id is not None or self.subagent_run_id is not None


@dataclass(frozen=True, slots=True)
class TaskToolOutcome:
    """One call in a task tree, without its arguments or result payload."""

    origin: CallOrigin
    run_id: str
    tool_call_id: str
    tool: str
    status: ToolCallStatus
    reason: ToolOutcomeReason | None = None
    effect: ToolEffect = "unknown"
    toolset: str | None = None


@dataclass(frozen=True, slots=True)
class RunToolOutcome:
    """Metadata for one tool call on its original run. No arguments or reply."""

    run: RunRef
    agent: str
    tool_call_id: str
    tool: str
    runs_on: RunsOn
    effect: ToolEffect
    toolset: str | None
    status: ToolCallStatus
    reason: ToolOutcomeReason | None
    message_seq: int
    result_seq: int | None
    retries: int


@dataclass(frozen=True, slots=True)
class ToolResultRef:
    """One saved source revision. Recheck application permissions on each read."""

    run: RunRef
    tool_call_id: str
    message_seq: int
    result_seq: int
    result_run_id: str | None
    revision: str

    async def resolve(self, handle: RunHandle, *, by: str | Author | None = None) -> VerifiedToolResult | None:
        """Read the same revision from the original handle, including after restart."""
        return await handle.tool_result(self, by=by)


@dataclass(frozen=True, slots=True)
class TaskInputReceipt:
    """Delivery to the scheduler, not a guarantee the model has read the input."""

    status: Literal["queued", "scheduled", "closed_unused", "legacy_accepted"]
    seq: int | None
    run_id: str | None


@dataclass(frozen=True, slots=True)
class TaskInputObservation:
    """Original receipt, status of its own turn, and whether a complete answer exists."""

    receipt: TaskInputReceipt
    run_status: Literal["queued", "running", "interrupted", "succeeded", "failed", "cancelled", "merged"] | None
    has_output: bool


@dataclass(frozen=True, slots=True)
class TaskSnapshot:
    """One task. instance_id names the private team journal. agent_instance
    identifies the host-selected agent independently of that journal. A root
    also carries its original request_id.
    """

    id: str
    root_id: str
    instance_id: str
    parent_id: str | None
    requested_by: str | None
    agent: str
    instruction: str
    status: TaskStatus
    result: str | None
    error: str | None
    progress: tuple[str, ...]
    input_tokens: int
    output_tokens: int
    parts: tuple[str | FileRef, ...] = ()
    agent_instance: str | None = None
    request_id: str | None = None

    @property
    def attachments(self) -> tuple[FileRef, ...]:
        """Files selected for this task's final answer."""
        return _attachments(self.parts)

    def is_terminal(self) -> bool:
        """Whether this task is finished. Follow-up work receives a new task ID."""
        return self.status in ("completed", "cancelled", "expired", "failed")


@dataclass(frozen=True, slots=True)
class TaskMember:
    """Identity and final status, without another task's private result."""

    id: str
    agent: str
    agent_instance: str | None
    status: TaskStatus


@dataclass(frozen=True, slots=True)
class FinishedTask:
    """A settled root. Deduplicate effects by thread and task.id."""

    thread: str
    task: TaskSnapshot
    origin: TaskOrigin | None = None
    context_agents: tuple[str, ...] = ()
    descendants: tuple[TaskMember, ...] = ()


@dataclass(frozen=True, slots=True)
class WaitingTask:
    """A potentially transient input wait. Always recheck current questions."""

    thread: str
    task: TaskSnapshot
    run_id: str


@dataclass(frozen=True, slots=True)
class TaskNode:
    """One task, its prerequisites and an optional resource key local to this graph.

    Nodes sharing an exclusive key run one at a time. Only after creates a
    dependency on another node's result.
    """

    node: str
    after: tuple[str, ...] = ()
    exclusive: str | None = field(default=None, kw_only=True)


@dataclass(frozen=True, slots=True)
class TaskObservation:
    """Use reserved while admission or outcome is uncertain. Stop is a request."""

    state: TaskStatus | TaskSnapshot | Literal["pending", "reserved", "skipped"] = field(repr=False)
    available: bool = field(default=True, kw_only=True)
    usable: bool = field(default=True, kw_only=True)
    stop: bool = field(default=False, kw_only=True)


@dataclass(frozen=True, slots=True)
class TaskDecision:
    """An action for the host, with no private task text."""

    node: str
    action: Literal["start", "wait", "cancel", "skip", "settled"]
    status: TaskStatus | None
    ready: bool
    blocked_by: str | None


@dataclass(frozen=True, slots=True)
class TaskPlan:
    """Actions in declaration order and confirmed state before applying them."""

    steps: tuple[TaskDecision, ...]
    active: int
    settled: bool


@dataclass(frozen=True, slots=True)
class ThreadActivity:
    """One view of the thread, including delegated work that still blocks the parent."""

    running: bool
    startable: bool
    observers_untried: bool
    subagents_pending: bool

    def is_idle(self) -> bool:
        """Whether an until_idle subscription can end."""
        return not (self.running or self.startable or self.observers_untried or self.subagents_pending)


@dataclass(frozen=True, slots=True)
class Usage:
    """Input includes cache reads and writes. Missing or partial counts are None.

    cached_tokens and cache_writes_by_ttl retain known counts even for partial
    reports. A bucket contains (retention in seconds or None, token count).
    """

    input_tokens: int = 0
    output_tokens: int = 0
    reasoning_tokens: int = 0
    cached_tokens: int = 0
    source: Literal["unknown", "provider", "estimated", "mixed"] = "unknown"
    cache_read_tokens: int | None = None
    cache_write_tokens: int | None = None
    uncached_input_tokens: int | None = None
    cache_writes_by_ttl: tuple[tuple[int | None, int], ...] = ()


@dataclass(frozen=True, slots=True)
class RunUsage:
    """One retained run. Its usage is absent until a run total has been committed."""

    run_id: str
    agent: str
    status: Literal["queued", "running", "interrupted", "succeeded", "failed", "cancelled", "merged"]
    kind: Literal["thread", "subagent", "team"]
    task_id: str | None
    parent_run_id: str | None
    steps: int
    usage: Usage | None


@dataclass(frozen=True, slots=True)
class TaskUsage:
    """Only this task's turns in `usage`. Its descendants are included in `subtree_usage`."""

    task_id: str
    root_id: str
    parent_id: str | None
    instance_id: str
    agent: str
    status: TaskStatus
    usage: Usage
    subtree_usage: Usage
    run_ids: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class ThreadUsage:
    """The requester's retained runs, tasks, and committed totals in one conversation."""

    thread_id: str
    usage: Usage
    active: bool
    runs: tuple[RunUsage, ...]
    tasks: tuple[TaskUsage, ...]


@dataclass(frozen=True, slots=True, kw_only=True)
class AguiRunOptions:
    """Application-selected options for new ordinary messages admitted via AG-UI."""

    skills: Sequence[str] = ()
    output_speed: OutputSpeed | None = None
    starts_after: str | None = None

    def __post_init__(self) -> None:
        names = tuple(self.skills)
        if isinstance(self.skills, (str, bytes)) or not all(isinstance(skill, str) for skill in names):
            raise TypeError("skills must be a sequence of strings")
        object.__setattr__(self, "skills", tuple(dict.fromkeys(names)))


@dataclass(frozen=True, slots=True)
class RunSummary:
    """A short record of what a run was asked and answered, for later runs to read."""

    thread_id: str | None
    run_id: str
    agent: str
    request: str
    response: str
    finished_at: datetime.datetime
    root_run_id: str | None = None


@dataclass(frozen=True, slots=True)
class RememberOffer:
    """What an approval question offers to remember: under which key, for which requesters, for
    how long (seconds, or `None` for no end)."""

    key: str
    any_requester: bool = False
    expires_in: float | None = None
    upto: Literal["thread", "always"] = "thread"


@dataclass(frozen=True, slots=True)
class PendingQuestion:
    """An open question of a thread: an approval, an input, a client tool call or a retry
    question. An application may build one to test its own `may_answer` function."""

    id: str
    kind: QuestionKind
    blocking: bool
    gates_call: bool
    agent: str
    run_id: str
    requested_by: Author | None = None
    message: str = ""
    choices: Sequence[str] = ()
    response_schema: Any = None
    tool: str | None = None
    arguments: str | None = None
    tool_call_id: str | None = None
    toolset: str | None = None
    account: str | None = None
    account_owner: Author | None = None
    remember: RememberOffer | None = None
    expires_at: datetime.datetime | None = None
    origin: CallOrigin = field(default_factory=CallOrigin)
    target: ToolTarget | None = field(default=None, kw_only=True)
    agent_instance: str | None = field(default=None, kw_only=True)
    created_at: datetime.datetime | None = field(default=None, kw_only=True)
    _run: RunRef | None = field(default=None, kw_only=True, repr=False)

    @property
    def run_ref(self) -> RunRef:
        """Exact running scope supplied by the runtime, including delegated work."""
        if self._run is None or self._run.run_id != self.run_id:
            raise ValueError("question has no matching runtime address")
        return self._run

    @property
    def connection(self) -> ToolConnection | None:
        """The authenticated connection. Fixed destinations are available separately."""
        from ._native import ToolConnection

        return ToolConnection(self.account, self.account_owner) if self.account else None

    def default_may_answer(self, by: str) -> bool:
        """Apply the SDK's default answer policy, without invoking application hooks."""
        from . import _native

        return _native._default_may_answer(self, by)


@dataclass(frozen=True, slots=True)
class QuestionPage:
    """Active questions visible to one authenticated user, in cursor order."""

    items: tuple[PendingQuestion, ...]
    next: str | None
    _cursors: tuple[str, ...] = field(repr=False)
    _contexts: tuple[tuple[PendingQuestion, QuestionTaskContext], ...] = field(
        default=(), repr=False, compare=False,
    )

    def task_context(self, question: PendingQuestion) -> QuestionTaskContext | None:
        """Host-only context of an original card on this page. Never authorizes a reply."""
        return next((context for item, context in self._contexts if item is question), None)

    def cursor_after(self, index: int) -> str | None:
        """Resume after an item when only part of this page was consumed."""
        return self._cursors[index] if 0 <= index < len(self._cursors) else None


@dataclass(frozen=True, slots=True)
class ExternalMessage:
    """A delivery from a named source. Keep request_key and text unchanged on retries."""

    source: str
    request_key: str
    text: str


@dataclass(frozen=True, slots=True)
class AcceptedMessage:
    """The original input position and the execution responsible for it."""

    message_seq: int
    replayed: bool
    run: RunHandle


@dataclass(frozen=True, slots=True)
class MessagePage:
    """A reader's completed user and assistant messages in ascending order."""

    messages: list[StoredMessage]
    next: MessageCursor | None


@dataclass(frozen=True, slots=True)
class OutputCursor:
    """The last inspected position and the fixed high watermark of this scan."""

    thread_id: str
    after_seq: int
    through_seq: int

    def has_more(self) -> bool:
        """Whether this snapshot has more positions, including filtered messages."""
        return self.after_seq < self.through_seq


@dataclass(frozen=True, slots=True)
class OutputMessage:
    """A completed visible assistant message in the conversation."""

    seq: int
    id: str
    text: str
    parts: tuple[str | FileRef, ...] = ()

    @property
    def attachments(self) -> tuple[FileRef, ...]:
        return _attachments(self.parts)


@dataclass(frozen=True, slots=True)
class OutputPage:
    """Save the cursor after processing the page, even when messages is empty."""

    messages: list[OutputMessage]
    cursor: OutputCursor


@dataclass(frozen=True, slots=True)
class DispatchPlan:
    """Ordered agents. Each additional step requires a successful predecessor."""

    agents: tuple[str, ...]
    offers: tuple[tuple[Mapping[str, Any], ...] | None, ...] = ()

    def client_tools(self, tools: Sequence[Mapping[str, Any]]) -> DispatchPlan:
        """Offer browser tools only on the last step of this plan."""
        if not self.agents:
            raise ValueError("plan needs at least one agent")
        earlier = self.offers[:len(self.agents) - 1]
        padding = (None,) * (len(self.agents) - 1 - len(earlier))
        return DispatchPlan(self.agents, (*earlier, *padding, tuple(tools)))

    @classmethod
    def start(cls, agent: str) -> DispatchPlan:
        return cls((agent,))

    def then_on_success(self, agent: str) -> DispatchPlan:
        return DispatchPlan((*self.agents, agent), self.offers)


@dataclass(frozen=True, slots=True)
class DispatchStep:
    agent: str
    status: Literal["pending", "ready", "running", "waiting_input", "succeeded", "failed", "cancelled", "skipped"]
    first_run_id: str | None
    run_id: str | None
    reason: str | None


@dataclass(frozen=True, slots=True)
class DispatchSnapshot:
    thread_id: str
    message_id: str
    message_seq: int
    status: Literal["queued", "running", "waiting_input", "succeeded", "failed", "cancelled"]
    steps: tuple[DispatchStep, ...]
    final_message: Message | None


@dataclass(frozen=True, slots=True)
class RunResult:
    """How a run ended. `outcome` is the kind of ending; `interrupts` the blocking questions it
    waits on (`"interrupted"`); `error` why it failed (`"failed"`), as an exception instance that
    is not raised."""

    outcome: Outcome
    interrupts: list[PendingQuestion]
    error: StoneTreadError | None
    text: str
    messages: list[Message]
    usage: Usage
    client_tool_calls: list[ToolCall]
    pending_questions: list[PendingQuestion]
    attachments: tuple[FileRef, ...] = ()


@dataclass(frozen=True, slots=True)
class FinishedRun:
    """A finished run, as an observer gets it."""

    run_id: str
    thread_id: str | None
    agent: str
    requested_by: Author | None
    outcome: Outcome
    interrupts: list[PendingQuestion]
    error: StoneTreadError | None
    run_summary: RunSummary | None
    usage: Usage
    started_at: datetime.datetime
    finished_at: datetime.datetime
    text: str
    messages: list[Message]
    root_run_id: str | None = None
    subagent_parent: SubagentParent | None = None
    attachments: tuple[FileRef, ...] = ()
    request: RunRef | None = None
    task_roots: tuple[str, ...] = ()


@dataclass(frozen=True, slots=True)
class RunStart:
    """What a resolver and a context source are told about the run that is starting."""

    thread_id: str | None
    run_id: str
    agent: str
    requested_by: Author | None
    attempt: int
    root_run_id: str | None = None
    subagent_parent: SubagentParent | None = None
    restored_model: str | None = None
    agent_instance: str | None = field(default=None, kw_only=True)
    team: TeamLink | None = field(default=None, kw_only=True)


@dataclass(frozen=True, slots=True)
class Received:
    """What `receive` took from an AG-UI request: the person's new messages (which agent answers
    them is the application's choice), the answers, the client's tools as dicts, the runs that
    carry on, and the answers to questions that were closed already."""

    messages: list[Message]
    answers: list[Message]
    client_tools: list[dict[str, Any]]
    continued: list[RunHandle]
    skipped_answers: list[str]


@dataclass(frozen=True, slots=True)
class Frame:
    """One event of a subscription. `event` is the AG-UI event as a dict with its camelCase keys;
    `seq` the position the subscriber has applied everything up to once it has applied this one."""

    seq: int | None
    event: dict[str, Any]


@dataclass(frozen=True, slots=True)
class RunTextCursor:
    """Last applied text event of a conversation or independent run."""

    run: RunRef
    seq: int


@dataclass(frozen=True, slots=True)
class RunTextEvent:
    """A text boundary, a delta, or the terminal status of one run.

    A replayed start which reopens a message has no cursor. Save only non-None
    cursors after applying their events. An incomplete end closes a partial message.
    """

    kind: Literal["start", "delta", "end", "finished"]
    cursor: RunTextCursor | None = None
    message_id: str | None = None
    delta: str | None = None
    incomplete: bool | None = None
    status: Literal["interrupted", "succeeded", "failed", "cancelled", "merged"] | None = None


@dataclass(frozen=True, slots=True)
class WorkerStatus:
    """Worker readiness, ownership, write progress and observer backlog."""

    ready: bool
    held_runs: int
    last_queue_wait_ms: int
    takeovers: int
    oldest_write_ms: int
    write_retries: int
    write_timeouts: int
    undelivered_observers: int
    tail_read_retries: int


@dataclass(frozen=True, slots=True)
class ThreadUpdated:
    """A watched thread advanced or was deleted."""

    thread_id: str
    last_event_seq: int
    deleted: bool = False


class RunToolCall(TypedDict):
    """Status of a visible call on the run that originally requested it."""

    toolCallId: str
    name: str
    status: ToolCallStatus


class RunSnapshot(TypedDict):
    """One conversation run. An answer starts the run named by continuedBy."""

    threadId: str
    runId: str
    agent: str
    status: Literal["queued", "running", "interrupted", "succeeded", "failed", "cancelled", "merged"]
    definitionRevision: str | None
    continues: str | None
    continuedBy: str | None
    mergedInto: str | None
    errorCode: str | None
    text: str
    attachmentsMessageId: NotRequired[str]
    toolCalls: list[RunToolCall]
    pendingQuestions: list[dict[str, Any]]


class ThreadSnapshot(TypedDict):
    """The visible conversation, with AG-UI keys."""

    threadId: str
    messages: list[dict[str, Any]]
    pendingQuestions: list[dict[str, Any]]
    state: NotRequired[Any]


@dataclass(frozen=True, slots=True)
class Grant:
    """A remembered approval."""

    id: int
    agent: str
    key: str
    account: str | None
    requested_by: Author | None
    any_requester: bool
    thread: str | None
    granted_by: Author
    question_id: str | None
    created_at: datetime.datetime
    expires_at: datetime.datetime | None
    revoked_at: datetime.datetime | None
    revoked_by: Author | None
    agent_instance: str | None = field(default=None, kw_only=True)
    root_run_id: str | None = field(default=None, kw_only=True)
    account_owner: Author | None = field(default=None, kw_only=True)
    target: ToolTarget | None = field(default=None, kw_only=True)

    @property
    def connection(self) -> ToolConnection | None:
        """The authenticated connection. Fixed destinations are available separately."""
        from ._native import ToolConnection

        return ToolConnection(self.account, self.account_owner) if self.account else None

    @property
    def scope(self) -> Literal["global", "thread", "standalone"]:
        """Where this grant applies. A standalone scope is identified by its root run."""
        if self.root_run_id is not None:
            return "standalone"
        return "thread" if self.thread is not None else "global"


@dataclass(frozen=True, slots=True)
class PostedQuestion:
    """A question a tool left without waiting; its answer arrives later as a message."""

    id: str


@dataclass(frozen=True, slots=True)
class ClientToolResult:
    """The result of a client tool call. `content` is any JSON value; a string is kept as it is."""

    tool_call_id: str
    content: Any
    message_id: str | None = None


# ---- stonetread.mcp ----


@dataclass(frozen=True, slots=True)
class ToolHints:
    """What an MCP server says about a tool (its annotations); each `None` when it says nothing."""

    read_only: bool | None = None
    destructive: bool | None = None
    idempotent: bool | None = None
    open_world: bool | None = None


@dataclass(frozen=True, slots=True)
class ToolsetTool:
    """A tool of a toolset, as its gate sees it. `name` is the bare name, without the prefix."""

    name: str
    description: str
    input_schema: Mapping[str, Any]
    hints: ToolHints = field(default_factory=ToolHints)
    is_idempotent: bool = False
    effect: ToolEffect = "unknown"


@dataclass(frozen=True, slots=True)
class CredentialRequest:
    """What a toolset's `credentials` function is asked for: the token for a listing
    (`purpose="list_tools"`) or for a call of `tool` (`purpose="call"`). `refused` is true when the
    server refused the token given a moment ago: give a refreshed one."""

    agent: str
    requested_by: Author | None
    purpose: Literal["list_tools", "call"]
    tool: str | None
    refused: bool


# ---- stonetread.testing ----


@dataclass(frozen=True, slots=True)
class Text:
    """A scripted reply's text."""

    text: str


@dataclass(frozen=True, slots=True)
class Call:
    """A scripted tool call: the tool's name and its arguments (a dict, or a `str` written as it
    is, for a test that needs JSON that does not parse). `allow_unoffered=True`: the call names a
    tool its request may not offer, on purpose; `assert_done()` does not count it."""

    name: str
    arguments: Mapping[str, Any] | str = field(default_factory=dict)
    allow_unoffered: bool = False


class Reply:
    """One scripted model response made of several parts: `Reply(Call(..), Text(..))`, with
    optional reasoning streamed before them and text cut into pieces of `in_pieces` characters.
    `allow_unoffered=True`: a call of it names a tool its request may not offer, on purpose."""

    __slots__ = ("allow_unoffered", "in_pieces", "parts", "reasoning", "_pause")
    _pause: tuple[int, Pause] | None
    parts: tuple[Text | Call | FileRef, ...]
    reasoning: str | None
    in_pieces: int | None
    allow_unoffered: bool

    def __init__(
        self,
        *parts: Text | Call | FileRef,
        reasoning: str | None = None,
        in_pieces: int | None = None,
        allow_unoffered: bool = False,
    ) -> None:
        object.__setattr__(self, "_pause", None)
        object.__setattr__(self, "parts", parts)
        object.__setattr__(self, "reasoning", reasoning)
        object.__setattr__(self, "in_pieces", in_pieces)
        object.__setattr__(self, "allow_unoffered", allow_unoffered)

    @classmethod
    def text(cls, text: str) -> Reply:
        return cls(Text(text))

    def pause_after(self, events: int, pause: Pause) -> Reply:
        """Copy this reply, pausing after the specified number of model events."""
        if type(events) is not int or events < 0:
            raise ValueError("events must be a nonnegative integer")
        result = Reply(*self.parts, reasoning=self.reasoning, in_pieces=self.in_pieces, allow_unoffered=self.allow_unoffered)
        object.__setattr__(result, "_pause", (events, pause))
        return result

    def __setattr__(self, name: str, value: object) -> None:
        raise AttributeError("a Reply cannot be changed")

    def __delattr__(self, name: str) -> None:
        raise AttributeError("a Reply cannot be changed")

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, Reply):
            return NotImplemented
        return (self.parts, self.reasoning, self.in_pieces, self.allow_unoffered, self._pause) == (
            other.parts,
            other.reasoning,
            other.in_pieces,
            other.allow_unoffered,
            other._pause,
        )

    def __hash__(self) -> int:
        return hash((self.parts, self.reasoning, self.in_pieces, self.allow_unoffered, self._pause))

    def __repr__(self) -> str:
        args = [repr(part) for part in self.parts]
        if self.reasoning is not None:
            args.append(f"reasoning={self.reasoning!r}")
        if self.in_pieces is not None:
            args.append(f"in_pieces={self.in_pieces!r}")
        if self.allow_unoffered:
            args.append("allow_unoffered=True")
        return f"Reply({', '.join(args)})"


@dataclass(frozen=True, slots=True)
class ToolCallRequest:
    """A tool call as a model request carries it."""

    id: str
    name: str
    arguments: str


@dataclass(frozen=True, slots=True)
class ChatMessage:
    """A message as the model was sent it."""

    role: Literal["system", "user", "assistant", "tool"]
    text: str
    tool_call_id: str | None = None
    tool_calls: Sequence[ToolCallRequest] = ()
    framework: str | None = None
    parts: tuple[str | FileRef, ...] = ()

    @property
    def attachments(self) -> tuple[FileRef, ...]:
        return _attachments(self.parts)


@dataclass(frozen=True, slots=True)
class ScriptedRequest:
    """One model request as the scripted provider received it."""

    instructions: str
    messages: list[ChatMessage]
    tool_names: list[str]


@dataclass(frozen=True, slots=True)
class ToolsetCall:
    """A call a `ScriptedToolset` received: the bare tool name and the arguments."""

    tool: str
    arguments: dict[str, Any]
