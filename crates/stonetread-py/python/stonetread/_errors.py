"""StoneTread's exceptions: one class per error code, and what a tool raises on purpose.

A Rust error reaches Python as the subclass of `StoneTreadError` for its code (`from_code`).
`ToolError` and `ToolStopped` are not `StoneTreadError`s: a tool's failure has no code (api.md "오류").
"""

from __future__ import annotations

__all__ = [
    "AgentNotFoundError",
    "AgentRevisionConflictError",
    "AgentAlreadyExistsError",
    "AgentSetupFailedError",
    "AnswerNotAllowedError",
    "InternalError",
    "InvalidArgumentError",
    "InvalidIdError",
    "ModelFailedError",
    "ObserverFailedError",
    "QuestionNotPendingError",
    "RememberNotOfferedError",
    "RunNotFoundError",
    "ShutDownError",
    "SkillNotFoundError",
    "StoneTreadError",
    "StoreFailedError",
    "ThreadArchivedError",
    "ThreadDeletedError",
    "ThreadNotFoundError",
    "ToolCallNotFoundError",
    "ToolError",
    "ToolNameConflictError",
    "ToolOutcomeUnknown",
    "ToolStopped",
    "ToolsetAccountChangedError",
    "ToolsetToolChangedError",
    "ToolsetUnauthorizedError",
    "ToolsetUnavailableError",
    "TooManyAttemptsError",
    "BudgetExceededError",
    "TooManyStepsError",
    "from_code",
]


class StoneTreadError(Exception):
    """An error of the framework. `code` is the error code (`"QUESTION_NOT_PENDING"`), `message`
    what went wrong. Catch a subclass to handle one code."""

    code: str = ""
    message: str
    is_instance_binding_conflict: bool = False
    """True only for a live admission refused to protect another instance's history."""

    def __init__(self, message: str = "") -> None:
        super().__init__(message)
        self.message = message

    def __repr__(self) -> str:
        return f"{type(self).__name__}({self.message!r})"


class InvalidIdError(StoneTreadError):
    """An id is empty, too long, or holds a character ids may not hold."""

    code = "INVALID_ID"


class ThreadNotFoundError(StoneTreadError):
    """The thread does not exist."""

    code = "THREAD_NOT_FOUND"


class RunNotFoundError(StoneTreadError):
    """The run does not exist at the requested address."""

    code = "RUN_NOT_FOUND"


class QuestionNotPendingError(StoneTreadError):
    """The question was answered, cancelled or expired already, or never existed."""

    code = "QUESTION_NOT_PENDING"


class ToolCallNotFoundError(StoneTreadError):
    """A client tool result names a call the thread does not wait for."""

    code = "TOOL_CALL_NOT_FOUND"


class ThreadArchivedError(StoneTreadError):
    """The thread is archived: it takes no run, message or answer any more."""

    code = "THREAD_ARCHIVED"


class ThreadDeletedError(StoneTreadError):
    """The thread was deleted; its id cannot be used again."""

    code = "THREAD_DELETED"


class AgentNotFoundError(StoneTreadError):
    """No fixed agent has the key and the resolver does not know it. A resolver raises it as
    `raise AgentNotFoundError(start.agent)`."""

    code = "AGENT_NOT_FOUND"


class AgentAlreadyExistsError(StoneTreadError):
    code = "AGENT_ALREADY_EXISTS"


class AgentRevisionConflictError(StoneTreadError):
    code = "AGENT_REVISION_CONFLICT"


class AgentSetupFailedError(StoneTreadError):
    """The agent could not be put together for the run (a resolver or a context source failed)."""

    code = "AGENT_SETUP_FAILED"


class ModelFailedError(StoneTreadError):
    """The model could not be reached or answered with an error, after the retries."""

    code = "MODEL_FAILED"


class StoreFailedError(StoneTreadError):
    """The store could not be read or written, after the retries."""

    code = "STORE_FAILED"


class BudgetExceededError(StoneTreadError):
    """The operation exhausted its configured model, token or time budget."""

    code = "BUDGET_EXCEEDED"


class TooManyStepsError(StoneTreadError):
    """The run took more steps than the agent's `max_steps` allows."""

    code = "TOO_MANY_STEPS"


class TooManyAttemptsError(StoneTreadError):
    """The run was taken on by more owners that failed than `max_attempts` allows: processes that
    died or lost their lease. A graceful hand-over, as at a deploy's `shutdown()`, does not count.
    The run fails, and this is its `result.error`; it is not raised."""

    code = "TOO_MANY_ATTEMPTS"


class SkillNotFoundError(StoneTreadError):
    """A run picked a skill the agent does not have, or a skill's body could not be loaded."""

    code = "SKILL_NOT_FOUND"


class ToolsetUnauthorizedError(StoneTreadError):
    """The toolset's server refused the credentials, also after asking for them again."""

    code = "TOOLSET_UNAUTHORIZED"


class ToolsetUnavailableError(StoneTreadError):
    """The toolset's server could not be reached, or its credentials could not be had."""

    code = "TOOLSET_UNAVAILABLE"


class ToolsetToolChangedError(StoneTreadError):
    """The toolset's server no longer has the tool, or changed it, since the run started."""

    code = "TOOLSET_TOOL_CHANGED"


class ToolsetAccountChangedError(StoneTreadError):
    """The toolset acts on another account than when the call was approved."""

    code = "TOOLSET_ACCOUNT_CHANGED"


class ToolNameConflictError(StoneTreadError):
    """Two tools of one run have the same name."""

    code = "TOOL_NAME_CONFLICT"


class AnswerNotAllowedError(StoneTreadError):
    """The person may not answer this question (`may_answer`, or the default rule). Nothing was
    stored."""

    code = "ANSWER_NOT_ALLOWED"


class RememberNotOfferedError(StoneTreadError):
    """An answer asks to remember an approval the question did not offer to remember."""

    code = "REMEMBER_NOT_OFFERED"


class InvalidArgumentError(StoneTreadError):
    """A value the runtime refuses: a setting out of range, an unknown choice, a body that is not
    an AG-UI request."""

    code = "INVALID_ARGUMENT"


class InternalError(StoneTreadError):
    """The framework met a state it should never be in. An application reports it; it cannot fix
    it."""

    code = "INTERNAL"


class ShutDownError(StoneTreadError):
    """This Runtime has been shut down: the call was not carried out here. Another process, or
    this one after a restart, serves it."""

    code = "SHUT_DOWN"


class ObserverFailedError(StoneTreadError):
    """A run observer's delivery failed: `stonetread.testing.observers_delivered` raises it, so a
    test sees the observer's own error."""

    code = "OBSERVER_FAILED"


_BY_CODE: dict[str, type[StoneTreadError]] = {
    cls.code: cls
    for cls in (
        InvalidIdError,
        ThreadNotFoundError,
        RunNotFoundError,
        QuestionNotPendingError,
        ToolCallNotFoundError,
        ThreadArchivedError,
        ThreadDeletedError,
        AgentNotFoundError,
        AgentSetupFailedError,
        ModelFailedError,
        StoreFailedError,
        TooManyStepsError,
        BudgetExceededError,
        TooManyAttemptsError,
        SkillNotFoundError,
        ToolsetUnauthorizedError,
        ToolsetUnavailableError,
        ToolsetToolChangedError,
        ToolsetAccountChangedError,
        ToolNameConflictError,
        AnswerNotAllowedError,
        RememberNotOfferedError,
        InvalidArgumentError,
        InternalError,
        ShutDownError,
        ObserverFailedError,
        AgentAlreadyExistsError,
        AgentRevisionConflictError,
    )
}

ERROR_CLASSES: tuple[type[StoneTreadError], ...] = tuple(_BY_CODE.values())
"""Every subclass, in the order of core's `ErrorCode::ALL`."""


def from_code(code: str, message: str, instance_binding_conflict: bool = False) -> StoneTreadError:
    """The Python exception for an error emitted by the bundled Rust runtime."""
    error = _BY_CODE[code](message)
    error.is_instance_binding_conflict = instance_binding_conflict
    return error


class ToolError(Exception):
    """What a tool raises on purpose: the message is what the model reads. Any other exception
    reaches the model as `TypeName: message`."""


class ToolOutcomeUnknown(ToolError):
    """The call may have taken effect before its result was lost."""


class ToolStopped(ToolError):
    """What a tool raises when it noticed the run being stopped (`ctx.is_cancelled`): the call is
    recorded as cancelled, not failed."""
