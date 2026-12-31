"""`@tool`: the twins of the facade's `tool_macro.rs`, and the Python-only rules (the
hints the macro has no counterpart for; the worker thread of a `def` tool, 7.9)."""

from __future__ import annotations

import json
import threading
from dataclasses import dataclass
from typing import Any, Literal, Optional, TypedDict

import pytest

from stonetread import Agent, Answer, PermissionDecision, MemoryStore, Message, Runtime, Tool, ToolContext, ToolError, tool, WorkerSettings
from stonetread.testing import Call, ScriptedProvider, Text, tool_context


@tool
async def weather(city: str) -> str:
    """도시의 날씨."""
    return f"{city}: 맑음"


@tool
async def search(ctx: ToolContext, query: str, limit: int = 5) -> str:
    """찾는다."""
    ctx.data["calls"].append(query)
    return f"{query}:{limit}"


@tool(approval=True)
async def send_mail(ctx: ToolContext, to: str, subject: str, body: str) -> str:
    """메일을 보낸다."""
    return "sent"


def transfer_gate(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
    if args["amount"] > 10_000_000:
        return PermissionDecision.deny("너무 많다")
    return PermissionDecision.open()


@tool(approval=True, gate=transfer_gate)
async def transfer(ctx: ToolContext, to: str, amount: int) -> str:
    """돈을 보낸다.

    10만 원이 넘으면 승인을 받는다."""
    ctx.data["calls"].append(amount)
    return "sent"


@tool(idempotent=True)
async def memory_read(path: str) -> str:
    """읽는다."""
    return path


@tool
async def memory_write(path: str, body: str) -> str:
    """쓴다."""
    return path


def counted() -> tuple[list[Any], ToolContext]:
    calls: list[Any] = []
    return calls, tool_context("assistant", data={"calls": calls})


async def decide(t: Tool, arguments: dict[str, Any]) -> tuple[str, str | None]:
    """What the gates of `t` decide for one call, seen through a run: `("approval", question)`,
    `("deny", what the model was told)` or `("open", None)` (Python has no `Tool.check`)."""
    model = ScriptedProvider([Call(t.name, arguments), Text("끝")])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("assistant", model="scripted", tools=[t])],
        data={"calls": []},
        worker=WorkerSettings(flush_interval=0.001),
    ) as runtime:
        result = await (await runtime.run("t-1", "assistant", messages=[Message.user("해 줘", author="user:1")])).wait()
        if result.outcome == "interrupted":
            ask = result.interrupts[0]
            await (await runtime.answer("t-1", [Answer.reject(ask.id)], by="user:1")).wait()
            decided: tuple[str, str | None] = (ask.kind, ask.message)
        else:
            told = "\n".join(m.text for m in model.requests[1].messages)
            decided = ("deny", told) if "Not allowed" in told else ("open", None)
    assert model.remaining == 0
    assert model.overdrawn == 0
    return decided


# ---- the twins of tool_macro.rs ----


@pytest.mark.asyncio
async def test_a_tool_without_ctx_takes_its_arguments() -> None:
    assert await weather.call(tool_context("assistant"), {"city": "서울"}) == "서울: 맑음"


@pytest.mark.asyncio
async def test_optional_arguments_are_not_required() -> None:
    assert search.input_schema["required"] == ["query"]
    assert search.input_schema["properties"]["limit"] == {"type": "integer"}
    calls, ctx = counted()
    assert await search.call(ctx, {"query": "회의록"}) == "회의록:5"
    assert calls == ["회의록"]


def test_required_follows_the_parameter_order() -> None:
    assert send_mail.input_schema["required"] == ["to", "subject", "body"]
    assert transfer.input_schema["required"] == ["to", "amount"]


def test_the_description_is_the_docstring() -> None:
    assert weather.description == "도시의 날씨."
    assert transfer.description == "돈을 보낸다.\n\n10만 원이 넘으면 승인을 받는다."


@pytest.mark.asyncio
async def test_approval_makes_every_call_ask_with_the_values_in_order() -> None:
    arguments = {"body": "내일 회의는 취소합니다.", "subject": "회의 취소", "to": "team@example.com"}
    assert await decide(send_mail, arguments) == (
        "approval",
        "메일을 보낸다: team@example.com, 회의 취소, 내일 회의는 취소합니다.",
    )


@pytest.mark.asyncio
async def test_approval_and_gate_together_take_the_stricter() -> None:
    assert (await decide(transfer, {"to": "민수", "amount": 1_000}))[0] == "approval"
    kind, told = await decide(transfer, {"to": "민수", "amount": 20_000_000})
    assert kind == "deny"
    assert told is not None and "너무 많다" in told


def test_permission_decisions_display_the_public_result_type() -> None:
    from stonetread import GateDecision

    assert GateDecision is PermissionDecision
    assert PermissionDecision.__name__ == "PermissionDecision"
    assert repr(PermissionDecision.open()) == "PermissionDecision.open()"
    assert repr(PermissionDecision.approval("send?", remember="mail")) == 'PermissionDecision.approval("send?", remember="mail")'
    assert repr(PermissionDecision.input("date?", {"type": "string"})) == 'PermissionDecision.input("date?", ..)'
    assert repr(PermissionDecision.deny("closed")) == 'PermissionDecision.deny("closed")'


def test_idempotent_marks_the_tool() -> None:
    assert memory_read.is_idempotent
    assert not memory_write.is_idempotent


@pytest.mark.asyncio
async def test_a_gate_sees_the_arguments() -> None:
    seen: list[dict[str, Any]] = []

    def gate(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
        seen.append(args)
        if args["amount"] > 100_000:
            return PermissionDecision.approval(f"{args['to']}에게 {args['amount']}원?")
        return PermissionDecision.open()

    @tool(gate=gate)
    async def gated(to: str, amount: int) -> str:
        """보낸다."""
        return f"{to} {amount}"

    assert await decide(gated, {"to": "민수", "amount": 200_000}) == ("approval", "민수에게 200000원?")
    assert await decide(gated, {"to": "민수", "amount": 1_000}) == ("open", None)
    assert seen[0] == {"to": "민수", "amount": 200_000}  # JSON values, as the model sent them


@pytest.mark.asyncio
async def test_arguments_that_do_not_fit_fail_the_call_with_a_message() -> None:
    with pytest.raises(ToolError) as caught:
        await weather.call(tool_context("assistant"), {})
    assert str(caught.value) == "the arguments do not fit the tool `weather`:\ncity: missing"


@pytest.mark.asyncio
async def test_arguments_that_do_not_fit_are_refused_before_the_gate() -> None:
    gated: list[Any] = []

    def never(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
        gated.append(args)
        return PermissionDecision.deny("never")

    @tool(gate=never)
    async def gate_only(ctx: ToolContext, amount: int) -> str:
        """보낸다."""
        ctx.data["calls"].append(amount)
        return str(amount)

    # The gate is not asked and invalid arguments cannot reach the function.
    kind, _ = await decide(gate_only, {"amount": "a lot"})
    assert kind == "deny"
    assert gated == []
    calls, ctx = counted()
    with pytest.raises(ToolError) as caught:
        await gate_only.call(ctx, {"amount": "a lot"})
    assert "the arguments do not fit the tool `gate_only`" in str(caught.value)
    assert calls == []


def test_each_supported_type_has_its_schema() -> None:
    @tool
    async def every_type(
        text: str,
        flag: bool,
        count: int,
        ratio: float,
        names: list[str],
        grid: list[list[int]],
        maybe: float | None,
        anything: Any,
    ) -> str:
        """모든 형."""
        return ""

    schema = every_type.input_schema
    properties = schema["properties"]
    assert properties["text"] == {"type": "string"}
    assert properties["flag"] == {"type": "boolean"}
    assert properties["count"] == {"type": "integer"}
    assert properties["ratio"] == {"type": "number"}
    assert properties["maybe"] == {"type": "number"}
    assert properties["names"] == {"type": "array", "items": {"type": "string"}}
    assert properties["grid"] == {"type": "array", "items": {"type": "array", "items": {"type": "integer"}}}
    assert properties["anything"] == {}
    assert schema["type"] == "object"
    assert schema["additionalProperties"] is False
    assert schema["required"] == ["text", "flag", "count", "ratio", "names", "grid", "anything"]


# ---- Python only ----


class Recipient(TypedDict):
    name: str


@dataclass
class Point:
    x: int


@pytest.mark.parametrize(
    "hint",
    [Point, Recipient, int | str, dict[str, int], tuple[int, int], bytes, list[int | None]],
    ids=["dataclass", "TypedDict", "union", "dict[str, int]", "tuple", "bytes", "list of optional"],
)
def test_an_unsupported_hint_is_a_type_error_pointing_to_tool_function(hint: object) -> None:
    async def f(value: Any) -> str:
        """하나."""
        return ""

    f.__annotations__["value"] = hint
    with pytest.raises(TypeError) as caught:
        tool(f)
    message = str(caught.value)
    assert "the parameter 'value' of the tool 'f'" in message
    assert "Tool.function" in message


def test_a_tool_without_a_docstring_is_a_type_error() -> None:
    async def bare(city: str) -> str:
        return city

    with pytest.raises(TypeError, match="a @tool needs a docstring: it is the description the model reads"):
        tool(bare)


def test_a_parameter_without_a_hint_is_a_type_error() -> None:
    async def loose(city) -> str:  # type: ignore[no-untyped-def]
        """하나."""
        return str(city)

    with pytest.raises(TypeError, match="has no type hint"):
        tool(loose)


def test_a_method_is_a_type_error() -> None:
    class Service:
        async def lookup(self, city: str) -> str:
            """하나."""
            return city

    with pytest.raises(TypeError, match="not a method"):
        tool(Service.lookup)


@pytest.mark.asyncio
async def test_a_plain_def_tool_runs_in_a_worker_thread() -> None:
    loop_thread = threading.get_ident()
    seen: dict[str, int] = {}

    @tool
    def blocking(ctx: ToolContext, n: int) -> str:
        """막는다."""
        seen["thread"] = threading.get_ident()
        return str(n * 2)

    assert await blocking.call(tool_context("assistant"), {"n": 21}) == "42"
    assert seen["thread"] != loop_thread


def test_an_async_gate_is_a_type_error() -> None:
    async def slow_gate(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
        return PermissionDecision.open()

    async def f(city: str) -> str:
        """하나."""
        return city

    with pytest.raises(TypeError, match="gate= is a plain def"):
        tool(gate=slow_gate)(f)  # type: ignore[arg-type]


@pytest.mark.asyncio
async def test_a_default_value_applies_when_the_model_leaves_the_argument_out() -> None:
    calls, ctx = counted()
    assert await search.call(ctx, {"query": "q"}) == "q:5"
    assert await search.call(ctx, {"query": "q", "limit": 2}) == "q:2"
    # A null for a parameter with a default is the default too (models send null for an
    # argument they leave out).
    assert await search.call(ctx, {"query": "q", "limit": None}) == "q:5"


def test_a_parameter_with_a_default_is_not_required_whatever_its_type() -> None:
    @tool
    async def defaults(a: str, b: list[str] = [], c: dict[str, Any] = {}, d: bool = False) -> str:  # noqa: B006
        """기본값."""
        return ""

    assert defaults.input_schema["required"] == ["a"]


def test_schema_defaults_are_opt_in_and_local_to_each_parameter() -> None:
    @tool(expose_defaults=True)
    def published(
        q: str,
        count: int = 5,
        enabled: bool = False,
        ratio: float = 0.5,
        mode: Literal["all", "some"] = "all",
        note: str | None = None,
    ) -> str:
        """Query the catalog."""
        return q

    schema = published.input_schema
    assert schema["required"] == ["q"]
    props = schema["properties"]
    assert {k: v["default"] for k, v in props.items() if "default" in v} == {
        "count": 5, "enabled": False, "ratio": 0.5, "mode": "all",
    }
    assert props["mode"]["enum"] == ["all", "some"]
    # Scalar readers share their template schema across parameters and decorators.
    assert props["q"] == props["note"] == {"type": "string"}
    assert search.input_schema["properties"]["limit"] == {"type": "integer"}


@pytest.mark.parametrize("value", [[], {}, object(), float("inf"), float("nan"), 1 << 64])
def test_exposing_an_unsupported_default_is_a_registration_error(value: Any) -> None:
    def example(payload: Any = value) -> str:
        """Check a payload."""
        return "ok"

    assert "default" not in tool(example).input_schema["properties"]["payload"]
    with pytest.raises(TypeError, match="example.payload"):
        tool(expose_defaults=True)(example)


def test_exposing_a_mismatched_default_does_not_print_the_value() -> None:
    def example(count: int = "private-value") -> str:  # type: ignore[assignment]
        """Read items."""
        return "ok"

    with pytest.raises(TypeError, match="example.count") as info:
        tool(expose_defaults=True)(example)
    assert "private-value" not in str(info.value)


@pytest.mark.asyncio
@pytest.mark.parametrize("args", [{}, {"days": None}, {"days": 7}])
async def test_approval_shows_public_defaults_and_retains_raw_arguments(args: dict[str, Any]) -> None:
    calls: list[int] = []

    @tool(approval=True, expose_defaults=True)
    async def archive(days: int = 30) -> str:
        """Archive reports."""
        calls.append(days)
        return str(days)

    model = ScriptedProvider([Call("archive", args), Text("done")])
    async with Runtime(
        store=MemoryStore(), model_providers=[model],
        agents=[Agent("a", model="scripted", tools=[archive])], worker=WorkerSettings(flush_interval=0.001),
    ) as rt:
        result = await (await rt.run("t", "a", requested_by="user:1")).wait()
        assert result.outcome == "interrupted" and not calls
        question = result.interrupts[0]
        assert question.arguments is not None and json.loads(question.arguments) == args
        if args.get("days") is None:
            assert question.message.count("days=30 (default)") == 1
            assert "null" not in question.message
        else:
            assert "7" in question.message and "(default)" not in question.message
        resumed = await rt.answer("t", [Answer.approve(question.id)], by="user:1")
        assert (await resumed.wait()).outcome == "succeeded"
        assert calls == [30 if args.get("days") is None else 7]
    model.assert_done()


@pytest.mark.asyncio
async def test_true_is_not_an_int_and_an_int_is_a_float() -> None:
    @tool
    async def numbers(ctx: ToolContext, count: int, ratio: float) -> str:
        """숫자."""
        return f"{type(count).__name__}:{count} {type(ratio).__name__}:{ratio}"

    ctx = tool_context("assistant")
    assert await numbers.call(ctx, {"count": 2, "ratio": 3}) == "int:2 float:3.0"
    with pytest.raises(ToolError) as caught:
        await numbers.call(ctx, {"count": True, "ratio": 1.5})
    assert str(caught.value).endswith("\ncount: should be an integer, not a boolean")
    with pytest.raises(ToolError) as caught:
        await numbers.call(ctx, {"count": 1.5, "ratio": 1.5})
    assert str(caught.value).endswith("\ncount: should be an integer, not a number")


def test_a_literal_becomes_an_enum_with_its_type() -> None:
    @tool
    async def pick(priority: Literal["low", "normal", "high"], level: Literal[1, 2], mixed: Literal["a", 1]) -> str:
        """고른다."""
        return priority

    properties = pick.input_schema["properties"]
    assert properties["priority"] == {"type": "string", "enum": ["low", "normal", "high"]}
    assert properties["level"] == {"type": "integer", "enum": [1, 2]}
    assert properties["mixed"] == {"enum": ["a", 1]}


@pytest.mark.asyncio
async def test_a_value_outside_the_literal_fails_the_call() -> None:
    @tool
    async def pick(priority: Literal["low", "high"], strict: Literal[True]) -> str:
        """고른다."""
        return priority

    ctx = tool_context("assistant")
    assert await pick.call(ctx, {"priority": "low", "strict": True}) == "low"
    with pytest.raises(ToolError) as caught:
        await pick.call(ctx, {"priority": "urgent", "strict": 1})
    assert str(caught.value) == (
        "the arguments do not fit the tool `pick`:\n"
        'priority: should be one of "low", "high", not "urgent"\n'
        "strict: should be one of true, not 1"
    )


@pytest.mark.asyncio
async def test_a_dict_parameter_is_an_object() -> None:
    @tool
    async def store(ctx: ToolContext, record: dict[str, Any], plain: dict) -> str:  # type: ignore[type-arg]
        """둔다."""
        return f"{sorted(record)} {sorted(plain)}"

    assert store.input_schema["properties"]["record"] == {"type": "object"}
    assert store.input_schema["properties"]["plain"] == {"type": "object"}
    ctx = tool_context("assistant")
    assert await store.call(ctx, {"record": {"b": 1, "a": 2}, "plain": {}}) == "['a', 'b'] []"
    with pytest.raises(ToolError) as caught:
        await store.call(ctx, {"record": [1], "plain": {}})
    assert str(caught.value).endswith("\nrecord: should be an object, not an array")


@pytest.mark.asyncio
async def test_a_pydantic_model_is_validated_and_given_as_the_model() -> None:
    pydantic = pytest.importorskip("pydantic")

    class Person(pydantic.BaseModel):  # type: ignore[name-defined,misc]
        name: str
        age: int = 0

    received: list[Any] = []

    @tool
    async def greet(person: Person) -> str:
        """인사한다."""
        received.append(person)
        return f"hello {person.name}"

    assert greet.input_schema["properties"]["person"]["properties"]["name"] == {"title": "Name", "type": "string"}
    assert await greet.call(tool_context("assistant"), {"person": {"name": "지영"}}) == "hello 지영"
    assert isinstance(received[0], Person)


type Tree = list[Tree] | int


@pytest.mark.asyncio
async def test_a_model_that_refers_to_itself_is_read_and_a_recursive_alias_is_refused() -> None:
    pydantic = pytest.importorskip("pydantic")

    class Node(pydantic.BaseModel):  # type: ignore[name-defined,misc]
        name: str
        children: list[Node] = []

    @tool
    async def count(tree: Node) -> int:
        """마디를 센다."""
        return 1 + sum([await count.fn(child) for child in tree.children])

    assert count.input_schema["properties"]["tree"] == {"$ref": "#/$defs/Node"}
    assert count.input_schema["$defs"]["Node"]["properties"]["children"]["items"] == {"$ref": "#/$defs/Node"}
    tree = {"name": "a", "children": [{"name": "b", "children": [{"name": "c"}]}]}
    assert await count.call(tool_context("assistant"), {"tree": tree}) == "3"

    with pytest.raises(TypeError, match="has the type Tree, which @tool does not read"):

        @tool
        async def walk(tree: Tree) -> str:
            """걷는다."""
            return "x"


def test_nested_model_definitions_are_hoisted_to_the_root() -> None:
    pydantic = pytest.importorskip("pydantic")

    class Address(pydantic.BaseModel):  # type: ignore[name-defined,misc]
        city: str

    class Recipient(pydantic.BaseModel):  # type: ignore[name-defined,misc]
        name: str
        address: Address

    @tool
    async def send(recipient: Recipient, copies: list[Recipient] | None = None) -> str:
        """보낸다."""
        return ""

    schema = send.input_schema
    assert "$defs" not in schema["properties"]["recipient"]
    assert schema["$defs"]["Address"]["properties"] == {"city": {"title": "City", "type": "string"}}
    assert schema["properties"]["recipient"]["properties"]["address"] == {"$ref": "#/$defs/Address"}


@pytest.mark.asyncio
async def test_a_model_validation_error_reads_one_line_per_error_without_urls() -> None:
    pydantic = pytest.importorskip("pydantic")

    class Address(pydantic.BaseModel):  # type: ignore[name-defined,misc]
        city: str

    class Recipient(pydantic.BaseModel):  # type: ignore[name-defined,misc]
        name: str
        address: Address
        tags: list[str]

    @tool
    async def send(recipient: Recipient) -> str:
        """보낸다."""
        return ""

    with pytest.raises(ToolError) as caught:
        await send.call(tool_context("assistant"), {"recipient": {"name": 1, "address": {}, "tags": ["a", 2]}})
    text = str(caught.value)
    assert text == (
        "the arguments do not fit the tool `send`:\n"
        "recipient.name: Input should be a valid string\n"
        "recipient.address.city: Field required\n"
        "recipient.tags.1: Input should be a valid string"
    )
    assert "http" not in text


@pytest.mark.asyncio
async def test_an_exception_without_errors_falls_back_to_its_text() -> None:
    class Strict:
        @classmethod
        def model_json_schema(cls) -> dict[str, Any]:
            return {"type": "object"}

        @classmethod
        def model_validate(cls, value: Any) -> Strict:
            raise ValueError("not strict enough")

    @tool
    async def check(value: Strict) -> str:
        """본다."""
        return ""

    with pytest.raises(ToolError) as caught:
        await check.call(tool_context("assistant"), {"value": {}})
    assert str(caught.value) == "the arguments do not fit the tool `check`:\nvalue: not strict enough"


@pytest.mark.asyncio
async def test_the_decorators_own_argument_errors_use_the_same_lines() -> None:
    @tool
    async def send(to: str, amount: int, tags: list[str], note: Optional[str] = None) -> str:
        """보낸다."""
        return ""

    with pytest.raises(ToolError) as caught:
        await send.call(tool_context("assistant"), {"amount": "many", "tags": ["a", 2], "extra": 1})
    assert str(caught.value) == (
        "the arguments do not fit the tool `send`:\n"
        "unknown argument `extra`; this tool takes `to`, `amount`, `tags`, `note`\n"
        "to: missing\n"
        "amount: should be an integer, not a string\n"
        "tags.1: should be a string, not an integer"
    )


@pytest.mark.asyncio
async def test_unknown_arguments_are_refused_with_the_names_the_tool_takes() -> None:
    @tool
    async def book_room(room: str, hours: int, projector: bool = False) -> str:
        """회의실을 잡는다."""
        return room

    with pytest.raises(ToolError) as caught:
        await book_room.call(tool_context("assistant"), {"room": "A", "hours": 2, "projecter": True})
    assert str(caught.value) == (
        "the arguments do not fit the tool `book_room`:\n"
        "unknown argument `projecter`; this tool takes `room`, `hours`, `projector`"
    )
    assert book_room.input_schema["additionalProperties"] is False

    @tool
    async def ping() -> str:
        """응답한다."""
        return "pong"

    with pytest.raises(ToolError) as caught:
        await ping.call(tool_context("assistant"), {"host": "a"})
    assert str(caught.value) == "the arguments do not fit the tool `ping`:\nunknown argument `host`; this tool takes no arguments"


@pytest.mark.asyncio
async def test_the_approval_question_uses_the_first_paragraph() -> None:
    # `transfer`'s docstring has two paragraphs; the question is made of the first.
    assert await decide(transfer, {"to": "민수", "amount": 1_000}) == ("approval", "돈을 보낸다: 민수, 1000")


@pytest.mark.asyncio
async def test_a_tool_without_parameters_takes_null_and_an_empty_object() -> None:
    @tool
    async def ping() -> str:
        """응답한다."""
        return "pong"

    no_arguments: tuple[Any, ...] = (None, {})
    for arguments in no_arguments:
        assert await ping.call(tool_context("assistant"), arguments) == "pong"
    with pytest.raises(ToolError, match="expected an object with the tool's arguments, not a string"):
        await ping.call(tool_context("assistant"), "pong?")  # type: ignore[arg-type]


@pytest.mark.asyncio
async def test_the_original_function_is_kept_as_fn() -> None:
    assert await weather.fn(city="서울") == "서울: 맑음"
    calls, ctx = counted()
    assert await search.fn(ctx, query="q", limit=1) == "q:1"


def test_calling_the_tool_object_says_how_to_call_it() -> None:
    with pytest.raises(TypeError) as caught:
        weather(city="서울")  # type: ignore[operator]
    assert str(caught.value) == (
        "a Tool is not called directly: use tool.fn(..) for the function itself, "
        "or await tool.call(ctx, arguments) to run it as the runtime does"
    )


@pytest.mark.asyncio
async def test_tool_function_takes_a_hand_written_schema_with_gate_and_approval() -> None:
    schema = {
        "type": "object",
        "properties": {"to": {"type": "array", "items": {"type": "object"}}},
        "required": ["to"],
    }

    async def send(ctx: ToolContext, arguments: dict[str, Any]) -> str:
        return f"{len(arguments['to'])}명에게 보냈다"

    t = Tool.function("send_many", "여럿에게 보낸다.", schema, send, approval=True, idempotent=True)
    assert (t.name, t.description, t.input_schema, t.is_idempotent, t.fn) == ("send_many", "여럿에게 보낸다.", schema, True, send)
    assert await t.call(tool_context("assistant"), {"to": [{}, {}]}) == "2명에게 보냈다"
    kind, message = await decide(t, {"to": [{"name": "a"}]})
    assert kind == "approval" and message is not None and message.startswith("여럿에게 보낸다")
    with pytest.raises(TypeError, match="gate is a plain def"):
        Tool.function("x", "y", schema, send, gate=lambda_async)  # type: ignore[arg-type]


async def lambda_async(args: Any, ctx: ToolContext) -> PermissionDecision:
    return PermissionDecision.open()


@pytest.mark.asyncio
async def test_approval_templates_use_published_values_and_preserve_the_prompt() -> None:
    from stonetread import Approval

    @tool(approval=Approval(
        remember="report.v1:{team}:{days}", upto="always", any_requester=True,
        remember_expires_in=30 * 86400, expires_in=600, message="Share?",
    ), expose_defaults=True)
    def share(team: str, days: int = 7) -> str:
        """Create a report."""
        return f"{team} {days}"

    for arguments in ({"team": "dev"}, {"team": "dev", "days": None}):
        model = ScriptedProvider([Call("share", arguments)])
        async with Runtime(
            store=MemoryStore(), model_providers=[model],
            agents=[Agent("a", model="scripted", tools=[share])],
        ) as rt:
            result = await (await rt.run("t", "a", requested_by="user:1")).wait()
            [question] = result.interrupts
            assert question.message == "Share?\ndays=7 (default)"
            assert question.remember is not None
            assert question.remember.key == "report.v1:dev:i=7"
            assert question.remember.upto == "always"
            assert question.remember.any_requester
            assert question.remember.expires_in == 30 * 86400
            assert question.expires_at is not None


def test_open_cannot_erase_an_approval_or_a_gate() -> None:
    from stonetread import Approval
    from stonetread.errors import InvalidArgumentError

    def share(team: str) -> str:
        """Create a report."""
        return team

    with pytest.raises(TypeError, match="open"):
        tool(open=True, approval=True)(share)
    with pytest.raises(TypeError, match="open"):
        tool(open=True, gate=lambda args, ctx: PermissionDecision.open())(share)
    with pytest.raises(InvalidArgumentError):
        Agent("a", model="scripted", tools=[tool(approval=Approval(remember="r:{missing}"))(share)])
    with pytest.raises(InvalidArgumentError):
        Approval(remember="r:{team}/{other}")
    with pytest.raises(InvalidArgumentError):
        Approval(upto="always")
    with pytest.raises(InvalidArgumentError):
        Approval(remember=True, expires_in=0)
    assert tool(open=True)(share).name == "share"
