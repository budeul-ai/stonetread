"""The records."""

from __future__ import annotations

import dataclasses

import pytest

from stonetread import Activity, Answer, Author, Instruction, Message, PendingQuestion, RunRef
from stonetread.testing import Call, Reply, Text


def test_records_are_frozen() -> None:
    with pytest.raises(dataclasses.FrozenInstanceError):
        Instruction("project", "..").text = "x"  # type: ignore[misc]
    with pytest.raises(dataclasses.FrozenInstanceError):
        Message.user("안녕").content = "x"  # type: ignore[misc]
    with pytest.raises(AttributeError):
        Author("user:1").name = "x"  # type: ignore[misc]
    with pytest.raises(AttributeError):
        Reply(Text("a")).parts = ()  # type: ignore[misc]


def test_a_pending_question_can_be_built_to_test_may_answer() -> None:
    def may_answer(question: PendingQuestion, answer: Answer, by: str) -> bool:
        return question.account_owner == by

    question = PendingQuestion(
        id="q-1", kind="approval", blocking=True, gates_call=True, agent="notes", run_id="r-1",
        requested_by=Author("user:minsu"), message="올릴까요?", account_owner=Author("user:jiyoung"),
    )
    assert may_answer(question, Answer.approve("q-1"), "user:jiyoung") is True
    assert may_answer(question, Answer.approve("q-1"), "user:minsu") is False
    assert question.choices == ()


def test_message_factories_use_cores_defaults_and_generate_an_id() -> None:
    a, b = Message.user("안녕", author="user:1"), Message.user("안녕")
    assert a.id != b.id and len(a.id) == 36  # a UUID v7 each
    assert (a.role, a.text, a.author, a.visible, a.in_context) == ("user", "안녕", "user:1", True, True)
    assert isinstance(a.author, Author)
    assert Message.user("x", id="m-1").id == "m-1"
    tool_result = Message.tool("call-1", "결과")
    assert (tool_result.role, tool_result.tool_call_id) == ("tool", "call-1")
    activity = dataclasses.replace(a, role="activity", activity=Activity("progress", {"done": 1}), in_context=False)
    assert activity.role == "activity"
    assert activity.activity is not None and activity.activity.content == {"done": 1}
    assert activity.in_context is False


def test_records_build_positionally_as_the_pages_write_them() -> None:
    assert RunRef("t-1", "r-1").run_id == "r-1"
    assert Call("send_mail", {"to": "a"}).arguments == {"to": "a"}
    assert Reply(Call("a"), Text("b"), reasoning="생각").parts == (Call("a"), Text("b"))


def test_the_settings_classes_compare_and_print_as_written() -> None:
    from stonetread import Compaction, ContextPolicy, ModelSpec, OutputSpeed, SummaryPolicy

    policy = ContextPolicy(compaction=Compaction.auto(trigger_at=0.8, keep_recent=20), run_summary=SummaryPolicy.cut(request_chars=400))
    assert policy == ContextPolicy(compaction=Compaction.auto(trigger_at=0.8, keep_recent=20), run_summary=SummaryPolicy.cut(request_chars=400))
    assert policy == ContextPolicy()  # the defaults are these
    assert policy != ContextPolicy(compaction=Compaction.off())
    assert repr(Compaction.auto(trigger_at=0.8, keep_recent=20, summary_model="m")) == (
        'Compaction.auto(trigger_at=0.8, keep_recent=20, summary_model="m")'
    )
    assert repr(OutputSpeed.chars_per_sec(40, max_lag=2.0)) == "OutputSpeed.chars_per_sec(40, max_lag=2)"
    assert ModelSpec(context_window=131_072, thinking="always").thinking == "always"
    assert (Compaction.off().kind, SummaryPolicy.off().kind, OutputSpeed.unlimited().kind) == ("off", "off", "unlimited")


def test_an_agent_reads_back_what_it_was_given() -> None:
    from stonetread import Agent, Instruction, ModelParams, OutputSpeed, Skill

    agent = Agent(
        "assistant", name="조수", model="scripted", params=ModelParams(temperature=0.2),
        instructions=["짧게 답한다.", Instruction("project", "예산은 원 단위")],
        skills=[Skill("notes", "회의록", "본문")], output_speed=OutputSpeed.unlimited(), max_steps=7,
    )
    assert (agent.key, agent.name, agent.model, agent.max_steps) == ("assistant", "조수", "scripted", 7)
    assert [(i.source, i.text) for i in agent.instructions] == [("agent", "짧게 답한다."), ("project", "예산은 원 단위")]
    assert agent.params.temperature == pytest.approx(0.2)
    assert agent.skills == ["notes"]
    assert agent.output_speed == OutputSpeed.unlimited()
    assert agent.context_policy is None
