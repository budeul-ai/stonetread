"""Data both ways."""

from __future__ import annotations

import datetime
import json
import math
import threading
from typing import Any

import pytest

from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    Answer,
    Author,
    PermissionDecision,
    MemoryStore,
    Message,
    OutputSpeed,
    Runtime,
    ToolEvent,
)
from stonetread.errors import InvalidArgumentError
from stonetread.testing import ScriptedProvider, Text, tool_context


def round_trip(value: Any) -> Any:
    """A value through core's JSON and back (an answer's reply value is kept as JSON)."""
    return Answer.reply("q", value).value


def test_json_round_trips_nested_values_unicode_and_big_ints() -> None:
    value = {"이름": "지영 😀", "n": [1, -2, 2**63 - 1, 2**64 - 1, 1.5], "ok": True, "none": None, "t": (1, 2)}
    assert round_trip(value) == {**value, "t": [1, 2]}
    with pytest.raises(TypeError, match=r"value\['n'\]\[0\]: the integer does not fit in 64 bits"):
        round_trip({"n": [2**64]})


def test_abstract_json_containers_and_cycles() -> None:
    from collections import UserDict, UserList
    from types import MappingProxyType

    value: UserDict[str, Any] = UserDict({"items": UserList([MappingProxyType({"key": 1})])})
    assert round_trip(value) == {"items": [{"key": 1}]}
    value["self"] = value
    with pytest.raises(TypeError, match="contains itself"):
        round_trip(value)


def test_boolean_is_not_an_output_rate() -> None:
    with pytest.raises(TypeError, match="boolean"):
        OutputSpeed.chars_per_sec(True)


def test_concurrent_changes_preserve_each_json_containers_snapshot() -> None:
    # Replacing the whole list is a single Python operation. Each converted list should
    # therefore consist entirely of one value while the outer dict also changes size.
    values = [0] * 256
    shared = {"values": values}
    ready, stop = threading.Event(), threading.Event()

    def change() -> None:
        ready.set()
        while not stop.is_set():
            shared["extra"] = values
            values[:] = [1] * 256
            del shared["extra"]
            values[:] = [0] * 256

    worker = threading.Thread(target=change)
    worker.start()
    try:
        assert ready.wait(5)
        for _ in range(128):
            result = round_trip(shared)
            observed = result["values"]
            assert len(observed) == 256
            assert all(n == observed[0] for n in observed)
    finally:
        stop.set()
        worker.join(5)
    assert not worker.is_alive()


def test_a_value_that_is_not_json_is_a_type_error_naming_its_path() -> None:
    with pytest.raises(TypeError) as caught:
        Answer.reply("q", {"to": ["a", "b", {3}]})
    assert str(caught.value) == "value['to'][2]: set is not JSON"
    with pytest.raises(TypeError, match=r"value: a key of a JSON object is a str, not int"):
        ToolEvent.state({1: "a"})


def test_nan_is_not_json() -> None:
    with pytest.raises(TypeError, match="nan is not JSON"):
        round_trip({"x": math.nan})
    with pytest.raises(TypeError, match="inf is not JSON"):
        round_trip(math.inf)


def nested(depth: int) -> Any:
    """`depth` lists around 1, as core's limit counts them."""
    value: Any = 1
    for _ in range(depth):
        value = [value]
    return value


def test_a_value_that_contains_itself_is_a_type_error_naming_where() -> None:
    looped: list[Any] = []
    looped.append(looped)
    with pytest.raises(TypeError) as caught:
        Answer.reply("q", looped)
    assert str(caught.value) == "value[0]: the value contains itself, so it is not JSON"
    back: dict[str, Any] = {"to": {}}
    back["to"]["back"] = back
    with pytest.raises(TypeError) as caught:
        ToolEvent.state(back)
    assert str(caught.value) == "value['to']['back']: the value contains itself, so it is not JSON"
    inner: list[Any] = []
    pair = (inner,)
    inner.append(pair)
    with pytest.raises(TypeError, match=r"^value\[0\]\[0\]: the value contains itself"):
        round_trip(pair)
    with pytest.raises(TypeError, match=r"^input\[0\]: the value contains itself"):
        tool_context("a", input=looped)


def test_a_value_used_twice_without_a_loop_is_json() -> None:
    shared = [1, {"k": "v"}]
    assert round_trip([shared, shared, {"again": shared}]) == [shared, shared, {"again": shared}]


def test_a_value_nested_deeper_than_a_hundred_is_a_type_error() -> None:
    assert round_trip(nested(100)) == nested(100)
    with pytest.raises(TypeError) as caught:
        round_trip(nested(101))
    assert str(caught.value) == "value" + "[0]" * 100 + ": the value is nested deeper than 100 lists and dicts, so it is not JSON"
    # Far deeper than a stack holds: refused at the 101st level, without walking the rest.
    deep: list[Any] = []
    end = deep
    for _ in range(200_000):
        end.append([])
        end = end[0]
    with pytest.raises(TypeError, match="nested deeper than 100 lists and dicts"):
        ToolEvent.state(deep)
    with pytest.raises(TypeError, match="nested deeper than 100 lists and dicts"):
        tool_context("a", input={"deep": deep})


def test_the_walk_reads_a_container_by_its_items_and_runs_no_python_code() -> None:
    class Endless(list[Any]):
        def __iter__(self) -> Any:
            while True:
                yield self

    class Key(str):
        def __repr__(self) -> str:
            raise AssertionError("the walk called a key's __repr__")

    assert round_trip(Endless([1, 2])) == [1, 2]
    with pytest.raises(TypeError) as caught:
        round_trip({Key("k"): {1}})
    assert str(caught.value) == "value['k']: set is not JSON"


@pytest.mark.asyncio
async def test_times_are_aware_utc() -> None:
    model = ScriptedProvider([Text("끝")])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")], worker=WorkerSettings(flush_interval=0.001)) as rt:
        await (await rt.run("t-1", "a", messages=[Message.user("안녕", author="user:1")])).wait()
        stored = await rt.stored_messages("t-1")
    for message in stored:
        assert message.created_at.tzinfo is not None
        assert message.created_at.utcoffset() == datetime.timedelta(0)


@pytest.mark.asyncio
async def test_seconds_and_timedeltas_become_durations() -> None:
    model = ScriptedProvider([Text("끝")])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")], worker=WorkerSettings(flush_interval=0.001)) as rt:
        await (await rt.run("t-1", "a", messages=[Message.user("안녕", author="user:1")])).wait()
        grant = await rt.grant(
            "a", "k", granted_by="user:1", requested_by="user:1", thread="t-1", expires_in=datetime.timedelta(days=30)
        )
        in_seconds = await rt.grant("a", "k2", granted_by="user:1", requested_by="user:1", thread="t-1", expires_in=90)
    assert grant.expires_at is not None and grant.expires_at - grant.created_at == datetime.timedelta(days=30)
    assert in_seconds.expires_at is not None and in_seconds.expires_at - in_seconds.created_at == datetime.timedelta(seconds=90)
    assert OutputSpeed.chars_per_sec(40, max_lag=2).max_lag == 2.0
    assert OutputSpeed.chars_per_sec(40, max_lag=datetime.timedelta(milliseconds=1500)).max_lag == 1.5


@pytest.mark.parametrize("bad", [-1, -0.5, datetime.timedelta(seconds=-1), math.nan, math.inf])
def test_a_negative_duration_is_invalid_argument(bad: Any) -> None:
    with pytest.raises(InvalidArgumentError, match="expires_in must be a finite number of seconds, at least 0"):
        PermissionDecision.approval("보낼까요?", expires_in=bad)


@pytest.mark.parametrize("bad", ["60", True, [1]])
def test_a_duration_of_another_type_is_a_type_error(bad: Any) -> None:
    with pytest.raises(TypeError, match=r"expires_in is a number of seconds \(int or float\) or a datetime.timedelta"):
        PermissionDecision.approval("보낼까요?", expires_in=bad)


def test_an_author_equals_its_id_and_keeps_its_name() -> None:
    jiyoung = Author("user:jiyoung", name="지영")
    assert jiyoung == "user:jiyoung"
    assert jiyoung == Author("user:jiyoung")  # equal by id, whatever the names
    assert hash(jiyoung) == hash("user:jiyoung")
    assert (jiyoung.id, jiyoung.name, str(jiyoung)) == ("user:jiyoung", "지영", "user:jiyoung")
    assert type(jiyoung.id) is str
    assert json.dumps({"by": jiyoung}) == '{"by": "user:jiyoung"}'  # a str wherever a str goes
    assert repr(jiyoung) == "Author('user:jiyoung', name='지영')"
    message = Message.user("안녕", author=jiyoung)
    assert message.author is not None and message.author.name == "지영"


def test_an_unknown_remember_is_invalid_argument() -> None:
    with pytest.raises(InvalidArgumentError) as caught:
        Answer.approve("q-1", remember="sometimes")  # type: ignore[arg-type]
    assert caught.value.message == 'remember is one of "thread", "always", not "sometimes"'


@pytest.mark.asyncio
async def test_receive_reads_a_body_given_as_bytes() -> None:
    # A body FastAPI's `request: dict` refuses: `forwardedProps: null`, unknown fields, and it is
    # read as bytes, as `await request.body()` gives it whatever the Content-Type.
    body = json.dumps({
        "threadId": "t-1", "runId": "r-9", "protocolVersion": "1.0", "state": {}, "tools": [],
        "context": [], "forwardedProps": None, "somethingNewer": True,
        "messages": [{"id": "u-1", "role": "user", "content": "안녕"}],
    }).encode()
    model = ScriptedProvider([])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")], worker=WorkerSettings(flush_interval=0.001)) as rt:
        received = await agui.receive(rt, "t-1", body, by=Author("user:1", name="지영"))
        as_text = await agui.receive(rt, "t-1", body.decode(), by="user:1")
        with pytest.raises(InvalidArgumentError):
            await agui.receive(rt, "t-1", b"{ not json", by="user:1")
    assert [m.text for m in received.messages] == ["안녕"]
    assert received.messages[0].author == "user:1"
    assert as_text.messages == []  # the same message id is stored once
    assert model.requests == []
