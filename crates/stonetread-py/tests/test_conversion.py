"""Data both ways (brief section 4)."""

from __future__ import annotations

import datetime
import json
import math
from typing import Any

import pytest

from stonetread import (
    Agent,
    Answer,
    Author,
    Gate,
    InvalidArgumentError,
    MemoryStore,
    Message,
    OutputSpeed,
    Runtime,
    ToolEvent,
)
from stonetread.testing import ScriptedProvider, Text


def round_trip(value: Any) -> Any:
    """A value through core's JSON and back (an answer's reply value is kept as JSON)."""
    return Answer.reply("q", value).value


def test_json_round_trips_nested_values_unicode_and_big_ints() -> None:
    value = {"이름": "지영 😀", "n": [1, -2, 2**63 - 1, 2**64 - 1, 1.5], "ok": True, "none": None, "t": (1, 2)}
    assert round_trip(value) == {**value, "t": [1, 2]}
    with pytest.raises(TypeError, match=r"value\['n'\]\[0\]: the integer does not fit in 64 bits"):
        round_trip({"n": [2**64]})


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


@pytest.mark.asyncio
async def test_times_are_aware_utc() -> None:
    model = ScriptedProvider([Text("끝")])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")], flush_interval=0.001) as rt:
        await (await rt.run("t-1", "a", messages=[Message.user("안녕", author="user:1")])).wait()
        stored = await rt.stored_messages("t-1")
    for message in stored:
        assert message.created_at.tzinfo is not None
        assert message.created_at.utcoffset() == datetime.timedelta(0)


@pytest.mark.asyncio
async def test_seconds_and_timedeltas_become_durations() -> None:
    model = ScriptedProvider([Text("끝")])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")], flush_interval=0.001) as rt:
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
        Gate.approval("보낼까요?", expires_in=bad)


@pytest.mark.parametrize("bad", ["60", True, [1]])
def test_a_duration_of_another_type_is_a_type_error(bad: Any) -> None:
    with pytest.raises(TypeError, match=r"expires_in is a number of seconds \(int or float\) or a datetime.timedelta"):
        Gate.approval("보낼까요?", expires_in=bad)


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
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")], flush_interval=0.001) as rt:
        received = await rt.receive("t-1", body, by=Author("user:1", name="지영"))
        as_text = await rt.receive("t-1", body.decode(), by="user:1")
        with pytest.raises(InvalidArgumentError):
            await rt.receive("t-1", b"{ not json", by="user:1")
    assert [m.text for m in received.messages] == ["안녕"]
    assert received.messages[0].author == "user:1"
    assert as_text.messages == []  # the same message id is stored once
    assert model.requests == []
