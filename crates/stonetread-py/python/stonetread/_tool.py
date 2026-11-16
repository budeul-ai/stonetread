"""The `@tool` decorator (phase 9 brief 3.5): a `Tool` from a function, its schema read from the
type hints, its description from the docstring, its arguments checked before each call.
"""

from __future__ import annotations

import inspect
import json
import sys
import types
import typing
from collections.abc import Callable
from dataclasses import dataclass
from typing import Any, Literal, overload

from . import _native
from ._errors import ToolError
from ._invoke import is_async
from ._native import Gate, Tool, ToolContext

__all__ = ["tool"]

_FUNCTION_HINT = "write the tool with Tool.function and a hand-written schema"

_JSON_NAMES = {
    type(None): "null",
    bool: "boolean",
    int: "integer",
    float: "number",
    str: "string",
    list: "array",
    dict: "object",
}


def _json_type(value: object) -> str:
    """The JSON name of a value's type, as an argument error says it."""
    for kind, name in _JSON_NAMES.items():
        if type(value) is kind:
            return name
    return type(value).__name__


@dataclass(frozen=True, slots=True)
class _Shape:
    """One parameter's type as @tool reads it: its schema, whether it may be left out, and how an
    argument is checked (`check(value, loc, problems)` returns the value the function gets)."""

    schema: dict[str, Any]
    optional: bool
    check: Callable[[Any, str, list[str]], Any]


def _scalar(kind: type, name: str, schema: dict[str, Any]) -> _Shape:
    def check(value: Any, loc: str, problems: list[str]) -> Any:
        ok = isinstance(value, kind) and not (kind is not bool and isinstance(value, bool))
        if kind is float and isinstance(value, int) and not isinstance(value, bool):
            return float(value)  # as serde does: a JSON integer is a number
        if not ok:
            problems.append(f"{loc}: should be {name}, not {_article(_json_type(value))}")
        return value

    return _Shape(schema, False, check)


def _article(json_name: str) -> str:
    if json_name in ("null",):
        return json_name
    return f"an {json_name}" if json_name[0] in "aeiou" else f"a {json_name}"


_STR = _scalar(str, "a string", {"type": "string"})
_BOOL = _scalar(bool, "a boolean", {"type": "boolean"})
_INT = _scalar(int, "an integer", {"type": "integer"})
_FLOAT = _scalar(float, "a number", {"type": "number"})


def _any_check(value: Any, loc: str, problems: list[str]) -> Any:
    return value


def _object_check(value: Any, loc: str, problems: list[str]) -> Any:
    if not isinstance(value, dict):
        problems.append(f"{loc}: should be an object, not {_article(_json_type(value))}")
    return value


def _is_model(hint: object) -> bool:
    """A pydantic v2 model, by duck typing: the package never imports pydantic."""
    return (
        isinstance(hint, type)
        and callable(getattr(hint, "model_json_schema", None))
        and callable(getattr(hint, "model_validate", None))
    )


class _Reader:
    """Reads the hints of one tool, gathering the pydantic models' definitions."""

    def __init__(self, tool_name: str) -> None:
        self.tool_name = tool_name
        self.defs: dict[str, Any] = {}

    def refuse(self, parameter: str, hint: object, why: str = "") -> TypeError:
        text = f"the parameter {parameter!r} of the tool {self.tool_name!r} has the type {_hint_name(hint)}"
        text += f", {why}" if why else ", which @tool does not read"
        return TypeError(f"{text}: {_FUNCTION_HINT}")

    def shape(self, hint: object, parameter: str, *, in_list: bool = False) -> _Shape:
        origin = typing.get_origin(hint)
        args = typing.get_args(hint)
        if hint is str:
            return _STR
        if hint is bool:
            return _BOOL
        if hint is int:
            return _INT
        if hint is float:
            return _FLOAT
        if hint is Any:
            return _Shape({}, False, _any_check)
        if hint is dict or (origin is dict and args == (str, Any)):
            return _Shape({"type": "object"}, False, _object_check)
        if origin in (typing.Union, types.UnionType):
            others = [a for a in args if a is not type(None)]
            if len(others) != 1 or len(others) == len(args):
                raise self.refuse(parameter, hint, "a union other than T | None")
            if in_list:
                raise self.refuse(parameter, hint, "an optional item of a list")
            inner = self.shape(others[0], parameter)
            if inner.optional:
                raise self.refuse(parameter, hint)

            def check_optional(value: Any, loc: str, problems: list[str]) -> Any:
                if value is None:
                    return None
                return inner.check(value, loc, problems)

            return _Shape(inner.schema, True, check_optional)
        if origin is list:
            if len(args) != 1:
                raise self.refuse(parameter, hint, "a list without its item type")
            item = self.shape(args[0], parameter, in_list=True)

            def check_list(value: Any, loc: str, problems: list[str]) -> Any:
                if not isinstance(value, list):
                    problems.append(f"{loc}: should be an array, not {_article(_json_type(value))}")
                    return value
                return [item.check(v, f"{loc}.{i}", problems) for i, v in enumerate(value)]

            return _Shape({"type": "array", "items": item.schema}, False, check_list)
        if origin is Literal:
            return self.literal(hint, args, parameter)
        if _is_model(hint):
            return self.model(hint, parameter)
        raise self.refuse(parameter, hint)

    def literal(self, hint: object, values: tuple[Any, ...], parameter: str) -> _Shape:
        if not values or not all(type(v) in (str, int, bool) for v in values):
            raise self.refuse(parameter, hint, "a Literal with a value that is not a str, int or bool")
        schema: dict[str, Any] = {"enum": list(values)}
        kinds = {type(v) for v in values}
        if len(kinds) == 1:
            schema = {"type": _JSON_NAMES[kinds.pop()], **schema}
        listed = ", ".join(json.dumps(v, ensure_ascii=False) for v in values)

        def check_literal(value: Any, loc: str, problems: list[str]) -> Any:
            # `1 in [True]` is True in Python: the type must match too.
            if not any(value == v and type(value) is type(v) for v in values):
                shown = json.dumps(value, ensure_ascii=False) if _jsonable(value) else repr(value)
                problems.append(f"{loc}: should be one of {listed}, not {shown}")
            return value

        return _Shape(schema, False, check_literal)

    def model(self, model: Any, parameter: str) -> _Shape:
        schema = dict(model.model_json_schema())
        for name, definition in schema.pop("$defs", {}).items():
            # The nested references are "#/$defs/<Name>" from the document root (brief 3.5).
            if name in self.defs and self.defs[name] != definition:
                raise TypeError(
                    f"the tool {self.tool_name!r} uses two models that both define {name!r} "
                    f"differently; rename one, or {_FUNCTION_HINT}"
                )
            self.defs[name] = definition

        def check_model(value: Any, loc: str, problems: list[str]) -> Any:
            try:
                return model.model_validate(value)
            except Exception as error:  # noqa: BLE001 - a validation error of any library
                errors = getattr(error, "errors", None)
                if not callable(errors):
                    problems.append(f"{loc}: {error}")
                    return value
                for entry in errors(include_url=False):
                    where = ".".join(str(part) for part in entry.get("loc", ()))
                    problems.append(f"{loc}.{where}: {entry.get('msg')}" if where else f"{loc}: {entry.get('msg')}")
                return value

        return _Shape(schema, False, check_model)


def _jsonable(value: object) -> bool:
    try:
        json.dumps(value)
    except (TypeError, ValueError):
        return False
    return True


def _hint_name(hint: object) -> str:
    if isinstance(hint, type):
        return hint.__qualname__
    return repr(hint).replace("typing.", "")


@dataclass(frozen=True, slots=True)
class _Parameter:
    name: str
    shape: _Shape
    default: Any


def _checker(tool_name: str, parameters: list[_Parameter]) -> Callable[[Any], dict[str, Any]]:
    """Checks a call's arguments against the parameters; returns the keyword arguments, or raises
    `ToolError` with one line per problem in the macro's frame (brief 3.5)."""
    frame = f"the arguments do not fit the tool `{tool_name}`:"
    names = [p.name for p in parameters]
    takes = "takes " + ", ".join(f"`{name}`" for name in names) if names else "takes no arguments"

    def check(arguments: Any) -> dict[str, Any]:
        if arguments is None:
            arguments = {}  # as the Rust macro: null is no arguments
        if not isinstance(arguments, dict):
            raise ToolError(
                f"{frame}\nexpected an object with the tool's arguments, not {_article(_json_type(arguments))}"
            )
        problems: list[str] = []
        kwargs: dict[str, Any] = {}
        for key in arguments:
            # As the Rust macro (its schema says `additionalProperties: false`): the model is told
            # which arguments there are, so a misspelt one is not silently dropped.
            if key not in names:
                problems.append(f"unknown argument `{key}`; this tool {takes}")
        for p in parameters:
            value = arguments.get(p.name)
            if p.name not in arguments or (value is None and p.default is not inspect.Parameter.empty):
                # Left out (or null for a parameter with a default): Python's default applies;
                # a `T | None` without one gets None.
                if p.default is not inspect.Parameter.empty:
                    continue
                if p.shape.optional:
                    kwargs[p.name] = None
                    continue
                problems.append(f"{p.name}: missing")
                continue
            kwargs[p.name] = p.shape.check(value, p.name, problems)
        if problems:
            raise ToolError("\n".join([frame, *problems]))
        return kwargs

    return check


def _hints(f: Callable[..., Any], name: str, scope: dict[str, Any]) -> dict[str, Any]:
    """The type hints, read with the decorating scope's names first: a model class defined in the
    same function as the tool is found even when the hints are strings (`from __future__ import
    annotations`)."""
    try:
        return typing.get_type_hints(f, localns=scope)
    except NameError as error:
        raise TypeError(
            f"a type hint of the tool {name!r} names {error.name!r}, which is not defined where the "
            "tool is: define it at module level, or before the tool in the same function"
        ) from None


def _make(
    f: Callable[..., Any],
    approval: bool,
    gate: Callable[[dict[str, Any], ToolContext], Gate] | None,
    idempotent: bool,
    scope: dict[str, Any],
) -> Tool:
    if isinstance(f, Tool):
        raise TypeError("this is a Tool already: @tool is written once")
    if isinstance(f, type) or not callable(f):
        raise TypeError(f"@tool decorates a function, not {type(f).__name__}")
    name = getattr(f, "__name__", None)
    if not isinstance(name, str) or name == "<lambda>":
        raise TypeError(f"@tool needs a function with a name (def), not {f!r}")
    description = inspect.getdoc(f)
    if not description:
        raise TypeError("a @tool needs a docstring: it is the description the model reads")
    if gate is not None:
        if not callable(gate):
            raise TypeError(f"gate= is a function (args, ctx) -> Gate, not {type(gate).__name__}")
        if is_async(gate):
            raise TypeError(
                "gate= is a plain def: it decides at once from its arguments and may not await "
                "(no I/O, no locks); ask a person with Gate.approval, or check in the tool itself"
            )
    signature = inspect.signature(f)
    parameters = list(signature.parameters.values())
    if parameters and parameters[0].name == "self":
        raise TypeError(f"@tool decorates a function, not a method: {name} takes self")
    hints = _hints(f, name, scope)
    takes_ctx = bool(parameters) and hints.get(parameters[0].name) is ToolContext
    if takes_ctx:
        parameters = parameters[1:]
    reader = _Reader(name)
    read: list[_Parameter] = []
    properties: dict[str, Any] = {}
    required: list[str] = []
    for p in parameters:
        if p.kind in (p.VAR_POSITIONAL, p.VAR_KEYWORD, p.POSITIONAL_ONLY):
            raise TypeError(
                f"the parameter {p.name!r} of the tool {name!r} cannot be filled by name; "
                "a tool's parameters are plain or keyword parameters"
            )
        if p.name not in hints:
            raise TypeError(
                f"the parameter {p.name!r} of the tool {name!r} has no type hint: "
                "the model is told the argument's type from it"
            )
        if hints[p.name] is ToolContext:
            raise TypeError(f"the ToolContext of the tool {name!r} is its first parameter")
        shape = reader.shape(hints[p.name], p.name)
        properties[p.name] = shape.schema
        if p.default is inspect.Parameter.empty and not shape.optional:
            required.append(p.name)
        read.append(_Parameter(p.name, shape, p.default))
    # The Rust macro's root: the model is told to send no other keys, and a call with another key
    # fails naming the arguments the tool takes.
    schema: dict[str, Any] = {
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": False,
    }
    if reader.defs:
        schema["$defs"] = reader.defs
    check = _checker(name, read)

    call: Callable[[ToolContext, Any], Any]
    if is_async(f):

        async def call_async(ctx: ToolContext, arguments: Any) -> Any:
            kwargs = check(arguments)
            if takes_ctx:
                return await f(ctx, **kwargs)
            return await f(**kwargs)

        call = call_async
    else:

        def call_plain(ctx: ToolContext, arguments: Any) -> Any:
            kwargs = check(arguments)
            if takes_ctx:
                return f(ctx, **kwargs)
            return f(**kwargs)

        call = call_plain
    call.__name__ = name
    call.__qualname__ = getattr(f, "__qualname__", name)

    tool_gate = None
    if gate is not None:
        user_gate = gate

        def tool_gate(arguments: Any, ctx: ToolContext) -> Gate:
            # Arguments that do not fit open the gate: the call then fails before the function
            # runs (phase 7 6.18).
            try:
                check(arguments)
            except ToolError:
                return Gate.open()
            return user_gate(arguments, ctx)

        tool_gate.__qualname__ = getattr(gate, "__qualname__", "gate")

    return Tool.function(
        name,
        description,
        schema,
        call,
        gate=tool_gate,
        approval=approval,
        idempotent=idempotent,
        _fn=f,
    )


@overload
def tool(f: Callable[..., Any], /) -> Tool: ...


@overload
def tool(
    *,
    approval: bool = False,
    gate: Callable[[dict[str, Any], ToolContext], Gate] | None = None,
    idempotent: bool = False,
) -> Callable[[Callable[..., Any]], Tool]: ...


def tool(
    f: Callable[..., Any] | None = None,
    /,
    *,
    approval: bool = False,
    gate: Callable[[dict[str, Any], ToolContext], Gate] | None = None,
    idempotent: bool = False,
) -> Tool | Callable[[Callable[..., Any]], Tool]:
    """Makes a `Tool` of a function: the name is the function's, the description its docstring,
    the schema read from its type hints (`str`, `bool`, `int`, `float`, `list[T]`, `T | None`,
    `Any`, `Literal[..]`, `dict`, a pydantic model). The first parameter, when its hint is
    `ToolContext`, receives the context. Before each call the arguments are checked against the
    hints: a missing one, a value of the wrong type, or a key that is no parameter fails the call,
    and the model reads one line per problem.

    An `async def` tool runs on the event loop; a plain `def` tool runs in a worker thread, so it
    may block (a sync driver, `requests`) without stalling the loop.

    `approval=True`: every call asks a person first. `gate=f`: `f(args: dict, ctx) -> Gate`
    decides per call; it is a plain `def` called at once, and must be a pure function of its
    arguments (no I/O, no locks, nothing that waits). `idempotent=True`: the call may be run again
    once when its result is unknown.

    The decorated object is a `Tool`; `tool.fn` is the original function.
    """
    if f is not None:
        return _make(f, approval, gate, idempotent, dict(sys._getframe(1).f_locals))

    def decorate(f: Callable[..., Any]) -> Tool:
        return _make(f, approval, gate, idempotent, dict(sys._getframe(1).f_locals))

    return decorate


# The native module's ask_user, re-exported by `stonetread.tools`.
ask_user = _native.ask_user
