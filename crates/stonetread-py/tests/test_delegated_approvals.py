"""Exercise the public wheel, including Python policy hooks and the Rust AG-UI encoder."""

from __future__ import annotations

import asyncio
import json
from dataclasses import replace
from datetime import UTC, datetime
from typing import Any

import pytest

from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    Answer,
    Approval,
    Author,
    CallOrigin,
    Collaboration,
    FinishedRun,
    MemoryStore,
    Message,
    PendingQuestion,
    RememberOffer,
    RunRef,
    Runtime,
    Subagent,
    ToolContext,
    tool,
)
from stonetread.agui import interrupt
from stonetread.errors import (
    AnswerNotAllowedError,
    InvalidArgumentError,
    QuestionNotPendingError,
    RememberNotOfferedError,
)
from stonetread.store import MysqlStore
from stonetread.task import TaskToolOutcome
from stonetread.testing import Call, Reply, ScriptedProvider, Text, tool_context

OWNER = "user:sam"


def test_origin_and_the_standard_interrupt_encoder() -> None:
    origin = CallOrigin(thread_id="t", subagent_run_id="child", path=("lead", "mail"))
    ctx = tool_context("mail", origin=origin)
    assert ctx.thread_id is None and ctx.origin == origin
    assert tool_context("mail", thread="t").origin == CallOrigin(thread_id="t", path=("mail",))
    q = PendingQuestion(
        "q", "approval", True, True, "mail", "r", requested_by=Author(OWNER, "Sam"),
        message="Send?", tool="send", arguments='{"to":"team"}', tool_call_id="call",
        account_owner=Author("user:admin", "Admin"), remember=RememberOffer("send", True, 60, "always"),
        expires_at=datetime(2027, 1, 1, tzinfo=UTC), origin=origin,
    )
    assert q.origin.is_delegated and not CallOrigin().is_delegated
    assert q.default_may_answer("user:admin") and not q.default_may_answer(OWNER)
    assert replace(q, account_owner=None).default_may_answer(OWNER)
    card = interrupt(q)
    assert card["id"] == "q" and card["toolCallId"] == "call"
    assert card["subagentRunId"] == "child" and card["expiresAt"] == "2027-01-01T00:00:00.000Z"
    marks = card["metadata"]["stonetread"]
    assert marks["origin"] == {"threadId": "t", "path": ["lead", "mail"]}
    assert marks["accountOwner"] == {"id": "user:admin", "name": "Admin"}
    assert marks["remember"] == {"key": "send", "anyRequester": True, "upto": "always", "expiresIn": 60000}
    assert marks["arguments"] == q.arguments
    assert "origin" not in interrupt(replace(q, origin=CallOrigin()))["metadata"]["stonetread"]
    schema = {"type": "string", "enum": ["one", "two"]}
    prompt = replace(q, kind="input", remember=None, response_schema=schema, choices=("one", "two"))
    assert interrupt(prompt)["responseSchema"] == schema
    assert interrupt(prompt)["metadata"]["stonetread"]["choices"] == ["one", "two"]
    with pytest.raises(TypeError, match="delegated_approvals"):
        Runtime(delegated_approvals=1)  # type: ignore[arg-type]


@pytest.mark.asyncio
async def test_steering_and_answers_share_the_key() -> None:
    deliveries: list[str] = []

    @tool(approval=True)
    def send(to: str) -> str:
        """Deliver a letter."""
        deliveries.append(to)
        return "delivered"

    model = ScriptedProvider([Call("send", {"to": "one"}), Call("send", {"to": "two"}), Text("done")])
    agent = Agent("mail", model="scripted", tools=[send], collaboration=Collaboration())
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), agents=[agent], model_providers=[model], delegated_approvals=True, worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        first = await rt.start_task("t", "mail", "Send one", by=OWNER, request_id="one")
        q1 = await first.wait_for_questions(by=OWNER)
        second = await rt.start_task("t", "mail", "Send two", by=OWNER, request_id="two")
        q2 = await second.wait_for_questions(by=OWNER)
        assert q1 and q2
        answer = [Answer.approve(q1[0].id)]
        await rt.answer_once("t", answer, by=OWNER, request_id="allow")
        await rt.answer_once("t", answer, by=Author(OWNER, "Sam"), request_id="allow")
        assert (await first.wait()).status == "completed"
        with pytest.raises(InvalidArgumentError):
            await rt.answer_once("t", [Answer.approve(q2[0].id)], by=OWNER, request_id="allow")
        with pytest.raises(InvalidArgumentError):
            await second.steer_once("Revise", by=OWNER, request_id="allow")
        await second.steer_once("Revise", by=OWNER, request_id="edit")
        receipt = await second.input_receipt(by=OWNER, message_id="edit")
        await second.steer_once("Revise", by=OWNER, request_id="edit")
        assert receipt and receipt == await second.input_receipt(by=OWNER, message_id="edit")
        with pytest.raises(InvalidArgumentError):
            await second.steer_once("Cancel", by=OWNER, request_id="edit")
        with pytest.raises(InvalidArgumentError):
            await rt.answer_once("t", [Answer.approve(q2[0].id)], by=OWNER, request_id="edit")
        assert await second.wait_for_questions(by=OWNER) == q2
        await second.cancel()
    assert deliveries == ["one"]
    model.assert_done()


@pytest.mark.asyncio
async def test_keyed_conversation_and_standalone_runs_have_distinct_namespaces() -> None:
    published: list[str | None] = []
    done = asyncio.Event()

    @tool(approval=True)
    async def publish(ctx: ToolContext) -> str:
        """Publish one revision."""
        published.append(ctx.thread_id)
        return "published"

    async def observe(rt: Runtime, finished: FinishedRun) -> None:
        if finished.outcome == "succeeded":
            done.set()

    model = ScriptedProvider([Call("publish"), Text("published")] * 2)
    agent = Agent("desk", model="scripted", tools=[publish])
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), agents=[agent], model_providers=[model],
        observers={"completion": observe}, worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        for thread in ("desk", None):
            done.clear()
            run = await rt.run(thread, "desk", threadless=thread is None, requested_by=OWNER)
            [question] = (await run.wait()).interrupts
            answers = [Answer.approve(question.id)]
            if thread is None:
                await run.answer_once(answers, by=OWNER, request_id="publish")
            else:
                await rt.answer_once(thread, answers, by=OWNER, request_id="publish")
            reopened = rt.run_handle(run.run_ref)
            await reopened.answer_once(answers, by=OWNER, request_id="publish")
            with pytest.raises(InvalidArgumentError):
                await run.answer_once([Answer.reject(question.id)], by=OWNER, request_id="publish")
            await done.wait()
    assert published == ["desk", None]
    model.assert_done()


async def mixed_decisions(store: MemoryStore | MysqlStore) -> None:
    sent: list[tuple[str, CallOrigin, str | None]] = []

    @tool(approval=Approval(remember=True))
    async def send(ctx: ToolContext, to: str) -> str:
        """Deliver one letter."""
        assert ctx.thread_id is None
        sent.append((to, ctx.origin, ctx.approved_by))
        return "delivered"

    model = ScriptedProvider([
        Reply(Call("send", {"to": "first"}), Call("send", {"to": "second"})), Text("One delivery"),
    ])
    mail = Agent("mail", model="scripted", tools=[send], collaboration=Collaboration())
    async with asyncio.timeout(30), Runtime(
        store=store, agents=[mail], model_providers=[model], delegated_approvals=True, worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        task = await rt.start_task("t", "mail", "Send both", by=OWNER, request_id="mail")
        questions = await task.wait_for_questions(by=OWNER)
        assert questions is not None and len(questions) == 2
        state = await task.snapshot()
        assert state.status == "waiting_input" and not state.is_terminal()
        assert (await task.usage(by=OWNER)).status == "waiting_input"
        assert await task.context_agents(by=OWNER) == ["mail"]
        with pytest.raises(InvalidArgumentError):
            await task.context_agents(by="user:other")
        assert not (await rt.questions_for("user:other", thread="t")).items
        assert (await rt.questions_for(OWNER, thread="t")).items == tuple(questions)
        assert not (await agui.snapshot(rt, "t"))["pendingQuestions"]
        unseen = asyncio.create_task(task.wait_for_questions(by="user:other"))
        try:
            with pytest.raises(TimeoutError):
                await asyncio.wait_for(unseen, 0.1)
        finally:
            unseen.cancel()
        yes, no = sorted(questions, key=lambda q: json.loads(q.arguments or "{}")["to"])
        origin = CallOrigin(thread_id="t", task_id=task.id, path=("mail",))
        assert yes.origin == no.origin == origin
        assert yes.remember is None and yes.default_may_answer(OWNER)
        assert interrupt(yes)["metadata"]["stonetread"]["origin"] == {
            "threadId": "t", "taskId": task.id, "path": ["mail"],
        }
        with pytest.raises(RememberNotOfferedError):
            await rt.answer("t", [Answer.reject(no.id), Answer.approve(yes.id, remember="thread")], by=OWNER)
        assert await task.wait_for_questions(by=OWNER) == questions
        first = await rt.answer("t", [Answer.approve(yes.id)], by=OWNER)
        assert await task.wait_for_questions(by=OWNER) == [no] and not sent
        second = await rt.answer("t", [Answer.reject(no.id, reason="private")], by=OWNER)
        assert first.thread_id is None and first.run_ref == second.run_ref
        assert (await task.wait()).status == "completed"
        assert await task.wait_for_questions(by=OWNER) is None
        assert sent == [("first", origin, OWNER)]
        assert yes.tool_call_id and no.tool_call_id
        outcomes = await task.tool_outcomes(by=OWNER)
        assert set(outcomes) == {
            TaskToolOutcome(origin, yes.run_id, yes.tool_call_id, "send", "succeeded"),
            TaskToolOutcome(origin, no.run_id, no.tool_call_id, "send", "rejected", "user_rejected"),
        }
        assert "private" not in repr(outcomes)
        with pytest.raises(QuestionNotPendingError):
            await rt.answer("t", [Answer.approve(yes.id)], by=OWNER)
        with pytest.raises(InvalidArgumentError):
            await task.tool_outcomes(by="user:other")
    model.assert_done()


@pytest.mark.asyncio
async def test_mixed_decisions() -> None:
    await mixed_decisions(MemoryStore())


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_mixed_decisions_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await mixed_decisions(store)


@pytest.mark.asyncio
async def test_grant_options() -> None:
    delivered: list[str | None] = []

    @tool(approval=Approval(remember=True))
    def send(ctx: ToolContext) -> str:
        """Deliver the report."""
        delivered.append(ctx.origin.task_id)
        return "sent"

    provider = ScriptedProvider([Call("send"), Text("Done")] * 2)
    agent = Agent("mail", model="scripted", tools=[send], collaboration=Collaboration())
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), agents=[agent], model_providers=[provider], worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        await rt.append("t", [Message.user("Report", author=OWNER)])
        await rt.grant("mail", "send", requested_by=OWNER, granted_by=OWNER, thread="t")
        for reuse in (False, True):
            task = await rt.start_task("t", "mail", "Report", by=OWNER, request_id=str(reuse),
                                       reuse_thread_grants=reuse)
            assert await task.wait_for_questions(by=OWNER) is None
            [result] = await task.tool_outcomes(by=OWNER)
            assert result.status == ("succeeded" if reuse else "denied")
            assert delivered == ([task.id] if reuse else [])
    provider.assert_done()


@pytest.mark.asyncio
async def test_remember_on_the_originating_thread() -> None:
    sent: list[str | None] = []

    @tool(approval=Approval(remember=True))
    def send(ctx: ToolContext) -> str:
        """Send a report."""
        sent.append(ctx.origin.task_id)
        return "sent"

    model = ScriptedProvider([Call("send"), Text("Done")] * 4)
    mail = Agent("mail", model="scripted", tools=[send], collaboration=Collaboration())
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), agents=[mail], model_providers=[model], delegated_approvals=True, worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        request = Message.user("Send", author=OWNER, id="original")
        first = await rt.start_task("t", "mail", request, by=OWNER, reuse_thread_grants=True)
        qs = await first.wait_for_questions(by=OWNER)
        assert qs and qs[0].remember is not None
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("t", "mail", request, by=OWNER)
        await rt.answer("t", [Answer.approve(qs[0].id, remember="thread")], by=OWNER)
        await first.wait()
        denied = await rt.start_task("t", "mail", "Send", by=OWNER, request_id="two", refuse_questions=True)
        await denied.wait()
        [outcome] = await denied.tool_outcomes(by=OWNER)
        assert (outcome.status, outcome.reason) == ("denied", "questions_disabled")
        enabled = await rt.start_task("t", "mail", "Send", by=OWNER, request_id="three",
                                      refuse_questions=True, reuse_thread_grants=True)
        await enabled.wait()
        final = await rt.start_task(
            "t", "mail", Message.user("Again", author=OWNER, id="four"), by=OWNER, refuse_questions=True,
        )
        assert await final.wait_for_questions(by=OWNER) is None
        assert sent == [first.id, enabled.id]
    model.assert_done()


@pytest.mark.asyncio
async def test_view_before_answer() -> None:
    decisions: list[tuple[str, str]] = []

    async def view(q: PendingQuestion, by: Author) -> Any:
        await asyncio.sleep(0)
        if by == "user:error":
            raise LookupError()
        if by == "user:invalid":
            return 1
        return q.default_may_answer(by) or by == "user:audit"

    def answer(q: PendingQuestion, decision: Answer, by: Author) -> bool:
        decisions.append((by, decision.kind))
        return q.default_may_answer(by) or decision.kind == "reject"

    @tool(approval=True)
    async def publish() -> str:
        """Publish."""
        raise AssertionError("rejected call must not run")

    model = ScriptedProvider([Call("publish"), Text("Skipped")])
    mail = Agent("mail", model="scripted", tools=[publish], collaboration=Collaboration())
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), agents=[mail], model_providers=[model], worker=WorkerSettings(flush_interval=0.002),
        delegated_approvals=True, may_view_question=view, may_answer=answer,
    ) as rt:
        task = await rt.start_task("t", "mail", "Send", by=OWNER, request_id="one")
        questions = await task.wait_for_questions(by="user:audit")
        assert questions and not decisions
        with pytest.raises(InvalidArgumentError):
            await rt.questions_for("user:audit")
        [q] = questions
        audit = await rt.questions_for("user:audit", thread="t")
        assert audit.items == (q,) and audit.task_context(audit.items[0]) is None
        for viewer in ["user:other", "user:error", "user:invalid"]:
            assert (await rt.questions_for(viewer, thread="t")).items == ()
        assert (await rt.questions_for(OWNER, thread="t")).items == (q,) and not decisions
        with pytest.raises(AnswerNotAllowedError):
            await rt.answer("t", [Answer.reject(q.id)], by="user:other")
        with pytest.raises(AnswerNotAllowedError):
            await rt.answer("t", [Answer.approve(q.id)], by="user:audit")
        await rt.answer("t", [Answer.reject(q.id)], by="user:audit")
        assert (await task.wait()).status == "completed"
        assert decisions == [("user:audit", "approve"), ("user:audit", "reject")]
    model.assert_done()


@pytest.mark.parametrize("refuse", [True, False])
@pytest.mark.asyncio
async def test_successive_approvals(refuse: bool) -> None:
    seen: list[CallOrigin] = []

    @tool(approval=True)
    async def publish(ctx: ToolContext) -> str:
        """Publish."""
        seen.append(ctx.origin)
        return "published"

    child = Subagent("worker", "Publish", refuse_questions=refuse)
    assert child.refuse_questions == refuse
    model = ScriptedProvider().script("lead", [
        Call("delegate_task", {"agent": "worker", "task": "Publish twice"}), Text("Done"),
    ]).script("worker", [Call("publish"), Call("publish"), Text("Finished")])
    agents = [Agent("lead", model="scripted:lead", subagents=[child]),
              Agent("worker", model="scripted:worker", tools=[publish])]
    async with asyncio.timeout(30), Runtime(
        store=MemoryStore(), model_providers=[model], agents=agents, delegated_approvals=True,
        worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        parent = await rt.run(
            "t", "lead", agent_instance="front-desk", delegate_instances={"worker": "publisher"},
            messages=[Message.user("Publish", author=OWNER)],
        )
        if not refuse:
            [first] = (await parent.wait()).interrupts
            assert first.origin.subagent_run_id and first.origin.path == ("lead", "worker")
            assert first.agent_instance == "publisher"
            assert (await rt.questions_for(OWNER, agent_instance="publisher")).items == (first,)
            assert not (await rt.questions_for(OWNER, agent_instance="front-desk")).items
            assert interrupt(first)["subagentRunId"] == first.origin.subagent_run_id
            parent = await rt.answer("t", [Answer.approve(first.id)], by=OWNER)
            [second] = (await parent.wait()).interrupts
            assert first.id != second.id and first.origin == second.origin
            assert second.agent_instance == "publisher" and second.run_ref != first.run_ref
            parent = await rt.answer("t", [Answer.approve(second.id)], by=OWNER)
        assert (await parent.wait()).text == "Done"
        assert len(seen) == (0 if refuse else 2)
        if not refuse:
            assert seen[0] == seen[1] == first.origin
    model.assert_done()


@pytest.mark.asyncio
async def test_delegated_approval_resume_and_visibility_replay() -> None:
    visible, can_answer = True, True
    delivered: list[str] = []

    @tool(approval=True)
    def deliver(address: str) -> str:
        """Deliver to the recipient."""
        delivered.append(address)
        return "delivered"

    provider = ScriptedProvider().script("lead", [
        Call("delegate_task", {"agent": "worker", "task": "Deliver"}), Text("Parent done"),
    ]).script("worker", [Call("deliver", {"address": "private-address"}), Text("Sent")])
    agents = [
        Agent("lead", model="scripted:lead", subagents=[Subagent("worker", "Delivery")]),
        Agent("worker", model="scripted:worker", tools=[deliver]),
    ]
    async with asyncio.timeout(30), Runtime(
        store=MemoryStore(), model_providers=[provider], agents=agents, worker=WorkerSettings(flush_interval=0.002),
        delegated_approvals=True,
        may_view_question=lambda q, by: visible and q.default_may_answer(by),
        may_answer=lambda q, answer, by: can_answer and q.default_may_answer(by),
    ) as rt:
        async def post(run: str, resume: list[dict[str, Any]]) -> list[dict[str, Any]]:
            stream = await agui.respond_run(rt, "t", "lead", {
                "threadId": "t", "runId": run, "protocolVersion": "1.0", "resume": resume,
                "state": {}, "tools": [], "context": [], "forwardedProps": {},
                "messages": [{"role": "user", "id": "m", "content": "Deliver"}],
            }, by=OWNER)
            return [frame.event async for frame in stream]

        initial = await post("one", [])
        [card] = initial[-1]["outcome"]["interrupts"]
        [q] = (await rt.questions_for(OWNER, thread="t")).items
        assert interrupt(q) == card
        assert card["subagentRunId"] == q.origin.subagent_run_id
        resume = [{"interruptId": q.id, "status": "resolved", "payload": {"approved": True}}]
        result = await post("two", resume)
        assert result[-1]["outcome"] == {"type": "success"}
        assert "".join(e["delta"] for e in result if e["type"] == "TEXT_MESSAGE_CONTENT") == "Parent done"
        assert (await post("two", resume))[-1] == result[-1]
        can_answer = False
        assert (await post("one", []))[-1] == initial[-1]
        visible = False
        redacted = await post("one", [])
        assert redacted[-1]["type"] == "RUN_ERROR" and redacted[-1]["code"] == "ANSWER_NOT_ALLOWED"
        assert q.id not in str(redacted) and "private-address" not in str(redacted)
        assert delivered == ["private-address"]
    provider.assert_done()


@pytest.mark.asyncio
async def test_respond_with_keeps_the_requesters_history_out_of_the_approval_receipt() -> None:
    manager = "user:manager"
    delivered: list[str] = []

    @tool(approval=True)
    def deliver(address: str) -> str:
        """Deliver to the recipient."""
        delivered.append(address)
        return "delivered"

    provider = ScriptedProvider().script("lead", [
        Call("delegate_task", {"agent": "worker", "task": "Deliver"}), Text("Parent done"),
    ]).script("worker", [Call("deliver", {"address": "private-address"}), Text("Sent")])
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), model_providers=[provider], delegated_approvals=True,
        agents=[Agent("lead", model="scripted:lead", subagents=[Subagent("worker", "Delivery")]),
                Agent("worker", model="scripted:worker", tools=[deliver])],
        may_view_question=lambda q, by: by == manager,
        may_answer=lambda q, answer, by: by == manager,
    ) as rt:
        body = {"threadId": "t", "protocolVersion": "1.0", "tools": [], "context": [], "state": {}, "forwardedProps": {}}
        initial = await agui.respond_with(rt, "t", "lead", {
            **body, "runId": "owner", "messages": [{"role": "user", "id": "m", "content": "Private request"}],
        }, by=OWNER)
        assert [f.event async for f in initial][-1]["outcome"] == {"type": "success"}
        [question] = (await rt.questions_for(manager, thread="t")).items
        reply = {
            **body, "runId": "approval", "messages": [],
            "resume": [{"interruptId": question.id, "status": "resolved", "payload": {"approved": True}}],
        }
        for after in (0, None, 0):
            stream = await agui.respond_with(rt, "t", "lead", reply, by=manager, after=after)
            ack = [frame.event async for frame in stream]
            assert [e["type"] for e in ack] == ["RUN_STARTED", "RUN_FINISHED"]
            assert ack[-1]["runId"] == "approval" and ack[-1]["outcome"] == {"type": "success"}
            assert all(value not in str(ack) for value in (question.id, "Private request", "private-address"))
        assert (await rt.run_handle(RunRef("t", "owner")).wait()).text == "Parent done"
        assert delivered == ["private-address"]
    provider.assert_done()


@pytest.mark.asyncio
async def test_another_requester_only_gets_an_ack() -> None:
    delivered: list[str] = []

    @tool(approval=True)
    def deliver(address: str) -> str:
        """Deliver to the recipient."""
        delivered.append(address)
        return "delivered"

    provider = ScriptedProvider().script("lead", [
        Call("delegate_task", {"agent": "worker", "task": "Deliver"}),
        Text("One request done"), Text("Other request done"),
    ]).script("worker", [Call("deliver", {"address": "private-address"}), Text("Sent")])
    agents = [
        Agent("lead", model="scripted:lead", subagents=[Subagent("worker", "Delivery")]),
        Agent("worker", model="scripted:worker", tools=[deliver]),
    ]
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), model_providers=[provider], agents=agents, worker=WorkerSettings(flush_interval=0.002),
        delegated_approvals=True,
    ) as rt:
        async def post(run: str, by: str, text: str) -> list[dict[str, Any]]:
            stream = await agui.respond_run(rt, "t", "lead", {
                "threadId": "t", "runId": run, "protocolVersion": "1.0",
                "state": {}, "tools": [], "context": [], "forwardedProps": {},
                "messages": [{"role": "user", "id": f"m-{run}", "content": text}],
            }, by=by)
            return [frame.event async for frame in stream]

        first = await post("owner", OWNER, "Deliver")
        [card] = first[-1]["outcome"]["interrupts"]
        # The second user must receive an ACK before the original user answers.
        other = "user:other"
        ack = await asyncio.wait_for(post("other", other, "Hello"), timeout=5)
        assert [event["type"] for event in ack] == ["RUN_STARTED", "RUN_FINISHED"]
        assert ack[-1]["outcome"] == {"type": "success"}
        assert all(value not in str(ack) for value in (card["id"], card["subagentRunId"], "private-address"))
        assert not delivered and not (await rt.questions_for(other, thread="t")).items
        queued = rt.run_handle(RunRef("t", "other"))
        assert await queued.current_status() == "queued"
        # Even the authenticated owner cannot redirect a decision to a different run.
        answers = [Answer.approve(card["id"])]
        with pytest.raises(QuestionNotPendingError):
            await queued.answer_once(answers, by=OWNER, request_id="wrong-run")
        with pytest.raises(QuestionNotPendingError):
            await queued.answer(answers, by=OWNER)
        assert not delivered
        parent = await rt.answer("t", answers, by=OWNER)
        assert (await parent.wait()).outcome == "succeeded"
        assert (await queued.wait()).outcome == "succeeded"
        assert await post("other", other, "Hello") == ack
        assert [m.author for m in await rt.stored_messages("t") if m.id == "m-other"] == [other]
        assert delivered == ["private-address"]
    provider.assert_done()


async def user_inbox(store: MemoryStore | MysqlStore) -> None:
    sent: list[str] = []

    @tool(approval=True)
    def send(title: str) -> str:
        """Send a library notice."""
        sent.append(title)
        return "Sent"

    model = ScriptedProvider([
        Call("send", {"title": "Conversation"}), Call("send", {"title": "Independent"}),
        Call("send", {"title": "Task"}), Text("Sent task"),
    ])
    agent = Agent("desk", model="scripted", tools=[send], collaboration=Collaboration())
    async with asyncio.timeout(20), Runtime(
        store=store, agents=[agent], model_providers=[model], delegated_approvals=True,
    ) as rt:
        first = await rt.run("books", "desk", run_id="common", requested_by=OWNER, agent_instance="north")
        [public] = (await first.wait()).interrupts
        standalone = await rt.run(
            agent="desk", threadless=True, run_id="common", requested_by=OWNER, agent_instance="south",
        )
        [private] = (await standalone.wait()).interrupts
        task = await rt.start_task("journals", "desk", "Notify.", by=OWNER, request_id="notice", agent_instance="north")
        pending = await task.wait_for_questions(by=OWNER)
        assert pending is not None
        [action] = pending
        assert not (await rt.questions_for("user:someone")).items
        assert (await rt.questions_for(OWNER, run=first.run_ref)).items == (public,)
        assert (await rt.questions_for(OWNER, run=standalone.run_ref)).items == (private,)
        assert (await rt.questions_for(OWNER, task=task.id, kind="approval")).items == (action,)
        assert not (await rt.questions_for(OWNER, task=task.id, kind="input")).items
        assert (await rt.questions_for(OWNER, agent_instance="south")).items == (private,)
        page = await rt.questions_for(OWNER, limit=2)
        assert page.items == (public, private)
        assert all(page.task_context(q) is None for q in page.items)
        assert page.items[0].run_ref != page.items[1].run_ref
        assert page.next and page.next == page.cursor_after(1)
        assert page.cursor_after(-1) is None and page.cursor_after(2) is None
        assert (await rt.questions_for(OWNER, after=page.cursor_after(0))).items == (private, action)
        with pytest.raises(InvalidArgumentError):
            await rt.questions_for("user:someone", after=page.next)
        with pytest.raises(InvalidArgumentError):
            await rt.questions_for(OWNER, after=page.next, agent_instance="north")
        with pytest.raises(InvalidArgumentError):
            await rt.questions_for(OWNER, limit=0)
        with pytest.raises(TypeError):
            await rt.questions_for(OWNER, limit=True)
        more = await rt.questions_for(Author(OWNER), after=page.next)
        assert more.items == (action,) and more.next is None
        q = more.items[0]
        source = more.task_context(q)
        assert source and source.root_id == task.id and source.root_request_id == "notice"
        assert source.context_agents == ("desk",)
        assert more.task_context(replace(q, run_id="wrong")) is None
        assert more.task_context(private) is None
        assert "notice" not in repr(source)
        assert q.agent_instance == "north" and q.created_at is not None
        for _ in range(2):
            await rt.run_handle(q.run_ref).answer_once([Answer.approve(q.id)], by=OWNER, request_id="approve")
        assert (await task.wait()).result == "Sent task"
        assert (await rt.questions_for(OWNER)).items == (public, private)
        await first.cancel()
        await standalone.cancel()
        assert not (await rt.questions_for(OWNER)).items
    assert sent == ["Task"]
    model.assert_done()


@pytest.mark.asyncio
async def test_user_inbox_memory() -> None:
    await user_inbox(MemoryStore())


@pytest.mark.asyncio
@pytest.mark.mysql
async def test_user_inbox_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await user_inbox(store)
