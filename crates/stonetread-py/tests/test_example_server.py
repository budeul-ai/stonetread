"""Exercise FastAPI routes and SSE over HTTP with an in-memory database and scripted providers."""

from __future__ import annotations

import asyncio
import json
import time
from collections.abc import AsyncIterator, Callable
from contextlib import asynccontextmanager
from dataclasses import dataclass
from typing import Any

import httpx
import pytest
from fastapi import FastAPI
from starlette.requests import Request

import app.server_answer  # noqa: F401 - registers the answer endpoint
from app.db import Db, MemoryDoc
from app.feed import Feed
from app.instances import Instances
from app.mail import FakeMailer
from app.server import app as page_app
from app.server import receive
from app.server_single import app as single_app
from app.testing import Hold
from app.tools import send_mail
from app.web import User
from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    PermissionDecision,
    MemoryStore,
    Message,
    PendingQuestion,
    Runtime,
)
from stonetread.testing import Call, ScriptedProvider, ScriptedToolset, Text
from support import sse
from support.server import serve

Frames = list[tuple[int | None, dict[str, Any]]]


class HeldDb(Db):
    """The application's database; reading a memory document waits for the test's `Hold`."""

    def __init__(self) -> None:
        super().__init__()
        self.hold = Hold()

    async def memory_doc(self, project: str, path: str) -> MemoryDoc | None:
        await self.hold.wait()
        return await super().memory_doc(project, path)


async def the_app() -> HeldDb:
    """Project p1 with the instances AA, 검색봇 and budeul; thread t1 of 민수 (user:1) and AA;
    thread t2 of 민수, 지영 (user:2), AA and 검색봇; thread t3 of 민수 and budeul."""
    db = HeldDb()
    await db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
    await db.add_instance("aa", "AA", "scripted", "존댓말로 짧게 답한다.")
    await db.add_instance("search", "검색봇", "scripted:search", "찾아서 보여 준다.")
    await db.add_instance("budeul", "budeul", "scripted:budeul", "화면을 움직인다.")
    await db.add_thread("t1", "p1", ["user:1", "instance:aa"])
    await db.add_thread("t2", "p1", ["user:1", "user:2", "instance:aa", "instance:search"])
    await db.add_thread("t3", "p1", ["user:1", "instance:budeul"])
    return db


def the_notion() -> ScriptedToolset:
    """Jiyoung's (user:2) Notion account."""
    return ScriptedToolset(
        "notion",
        tools={"create_page": "Notion에 페이지를 만든다"},
        results={"create_page": {"url": "https://notion.example/p/1"}},
        account="jiyoung@example.com",
        account_owner="user:2",
    )


@dataclass
class Server:
    base: str
    client: httpx.AsyncClient
    db: HeldDb
    model: ScriptedProvider
    mailer: FakeMailer
    notion: ScriptedToolset
    app: FastAPI

    @property
    def runtime(self) -> Runtime:
        runtime: Runtime = self.app.state.runtime
        return runtime

    def post(self, path: str, user: str, body: Any) -> Any:
        return self.client.post(path, headers={"x-user": user, "content-type": "application/json"}, content=json.dumps(body))

    def get(self, path: str, user: str, headers: dict[str, str] | None = None) -> Any:
        return self.client.get(path, headers={"x-user": user, **(headers or {})})


def the_lifespan(db: Db, model: ScriptedProvider, mailer: FakeMailer, notion: ScriptedToolset, shutdown_timeout: float):
    """Create an ASGI lifespan with a memory store, scripted model, and test services."""

    @asynccontextmanager
    async def lifespan(app: FastAPI) -> AsyncIterator[None]:
        async def app_gate(call, ctx):
            # 앱의 gate. 모든 도구 호출이 지나간다. 묻게 하거나 거절할 수만 있고, 도구가 묻는 것을 열지 못한다.
            who = ctx.requested_by
            if who is None or ctx.thread_id is None or not await db.is_member(ctx.thread_id, who):
                return PermissionDecision.deny("이 thread의 참여자가 시킨 일이 아니다")
            return PermissionDecision.open()

        async with Runtime(
            store=MemoryStore(),
            model_providers=[model],
            agents=[
                Agent("assistant", model="scripted:one", tools=[send_mail]),
                Agent("mailer", model="scripted:m", tools=[send_mail]),
                Agent("notes", model="scripted:n", toolsets=[notion]),
            ],
            agent_resolver=Instances(db),  # 앱이 run마다 agent를 조립한다
            observers={"feed": Feed(db)},  # observer는 이름으로 등록한다
            data={"db": db, "mailer": mailer},
            gate=app_gate,
            handle_signals=True,           # SIGTERM을 받으면 바로 구독을 끝내고 run을 내려놓는다
            worker=WorkerSettings(flush_interval=0.001, shutdown_timeout=shutdown_timeout),
        ) as runtime:
            app.state.db, app.state.runtime = db, runtime
            yield

    return lifespan


@asynccontextmanager
async def server(model: ScriptedProvider, *, app: FastAPI = page_app, shutdown_timeout: float = 20.0) -> AsyncIterator[Server]:
    """Serve the test app on a free port and check the model script after shutdown."""
    db = await the_app()
    mailer, notion = FakeMailer(), the_notion()
    app.router.lifespan_context = the_lifespan(db, model, mailer, notion, shutdown_timeout)
    async with serve(app) as base, httpx.AsyncClient(base_url=base, timeout=10) as client:
        yield Server(base, client, db, model, mailer, notion, app)
    assert model.remaining == 0
    assert model.overdrawn == 0


def body(thread: str, messages: list[dict[str, Any]], resume: list[dict[str, Any]]) -> dict[str, Any]:
    """A run request body: the messages the client holds, and its `resume` entries."""
    return {
        "threadId": thread, "runId": "client-run", "state": {}, "messages": messages,
        "tools": [], "context": [], "forwardedProps": {}, "resume": resume,
    }


def user_message(id: str, text: str) -> dict[str, Any]:
    return {"id": id, "role": "user", "content": text}


def resume(question: PendingQuestion, payload: Any) -> list[dict[str, Any]]:
    return [{"interruptId": question.id, "status": "resolved", "payload": payload}]


def frames(response: httpx.Response) -> Frames:
    """Every frame of a finished SSE response."""
    assert response.status_code == 200, response.text
    assert response.headers["content-type"].startswith("text/event-stream")
    return sse.events(response.text)


def types(frames: Frames) -> list[str]:
    return [event["type"] for _, event in frames]


def text_of(frames: Frames) -> str:
    return "".join(event["delta"] for _, event in frames if event["type"] == "TEXT_MESSAGE_CONTENT")


class Watching:
    """An SSE response being read while the test goes on."""

    def __init__(self, response: httpx.Response) -> None:
        self.response = response
        self.chunks = response.aiter_text()
        self.text = ""
        # A read that is going on, kept across a timed-out wait (cancelling it would end the
        # response's iterator).
        self.pending: asyncio.Future[str] | None = None

    async def first(self) -> None:
        """Waits for the first chunk (a join's catch-up): the subscription is open."""
        self.text += await asyncio.wait_for(self.chunks.__anext__(), 5)

    async def rest(self, timeout: float = 5.0) -> Frames:
        """Reads until the stream ends (a shutdown ends it)."""

        async def drain() -> None:
            async for chunk in self.chunks:
                self.text += chunk

        await asyncio.wait_for(drain(), timeout)
        return sse.events(self.text)

    async def until(self, done: Callable[[Frames], bool], timeout: float = 5.0) -> Frames:
        """Read complete frames until the predicate succeeds on the open event stream."""

        def whole() -> Frames:
            return sse.events(self.text[: self.text.rfind("\n\n") + 2])

        async def read() -> None:
            while not done(whole()):
                if self.pending is None:
                    self.pending = asyncio.ensure_future(self.chunks.__anext__())
                chunk = await asyncio.shield(self.pending)
                self.pending = None
                self.text += chunk

        await asyncio.wait_for(read(), timeout)
        return whole()

    async def quiet_for(self, seconds: float) -> bool:
        """Whether neither a frame nor the end came within `seconds`."""
        if self.pending is None:
            self.pending = asyncio.ensure_future(self.chunks.__anext__())
        done, _ = await asyncio.wait({self.pending}, timeout=seconds)
        return not done

    async def finished(self, timeout: float = 5.0) -> Frames:
        """Reads until a RUN_FINISHED."""
        return await self.until(lambda got: "RUN_FINISHED" in types(got), timeout)


@asynccontextmanager
async def watching(
    s: Server, path: str, user: str = "user:1", headers: dict[str, str] | None = None
) -> AsyncIterator[Watching]:
    request = s.client.build_request("GET", path, headers={"x-user": user, **(headers or {})})
    response = await s.client.send(request, stream=True)
    try:
        assert response.status_code == 200
        yield Watching(response)
    finally:
        await response.aclose()


async def approval_asked(s: Server, thread: str) -> PendingQuestion:
    """A run of `mailer` for user:1 that asks for approval of `send_mail`; its question."""
    run = await s.runtime.run(thread, "mailer", messages=[Message.user("보내 줘", author="user:1")])
    result = await run.wait()
    assert result.outcome == "interrupted", result
    return result.interrupts[0]


def send_mail_call() -> Call:
    return Call("send_mail", {"to": "team@example.com", "subject": "취소", "body": "..."})


def told(model: ScriptedProvider, script: str, i: int) -> str:
    return "\n".join(m.text for m in model.requests_for(script)[i].messages)


@pytest.mark.asyncio
async def test_post_runs_streams_the_new_message_and_the_run_until_idle() -> None:
    async with server(ScriptedProvider([Text("안녕하세요, 민수 님.")])) as s:
        response = await s.post("/threads/t1/runs", "user:1", body("t1", [user_message("u1", "안녕")], []))
        got = frames(response)
        assert response.headers["cache-control"] == "no-cache, no-store, no-transform"
        assert response.headers["x-accel-buffering"] == "no"
        # The join was captured before accepting the new message.
        assert got[0][0] is None, "a catch-up frame has no id"
        snapshot = next(event for _, event in got if event["type"] == "MESSAGES_SNAPSHOT")
        assert snapshot["messages"] == []
        assert any(
            seq is not None
            and any(message["id"] == "u1" for message in event.get("input", {}).get("messages", []))
            for seq, event in got if event["type"] == "RUN_STARTED"
        ), got
        assert "RUN_STARTED" in types(got)
        assert types(got)[-1] == "RUN_FINISHED"
        assert "안녕하세요, 민수 님." in text_of(got)


@pytest.mark.asyncio
async def test_get_a_run_reads_its_status_from_the_store() -> None:
    async with server(ScriptedProvider([Text("끝")])) as s:
        run = await s.runtime.run("t1", "instance:search", requested_by="user:1")
        await run.wait()
        path = f"/threads/t1/runs/{run.run_id}"
        response = await s.get(path, "user:1")
        assert (response.status_code, response.json()) == (200, "succeeded")
        assert (await s.get("/threads/t1/runs/no-such-run", "user:1")).status_code == 404
        assert (await s.get(path, "user:9")).status_code == 403


@pytest.mark.asyncio
async def test_the_events_stream_stays_open_while_idle() -> None:
    async with server(ScriptedProvider([Text("나중의 답")])) as s, watching(s, "/threads/t1/events") as screen:
        await screen.finished()  # Drain the join's catch-up before checking for silence.
        # With until_idle the stream of an idle thread would have ended by now.
        assert await screen.quiet_for(0.2)
        frames(await s.post("/threads/t1/runs", "user:1", body("t1", [user_message("u1", "해 줘")], [])))
        assert "나중의 답" in text_of(await screen.until(lambda got: "나중의 답" in text_of(got)))


@pytest.mark.asyncio
async def test_post_runs_with_after_starts_after_that_event() -> None:
    async with server(ScriptedProvider([Text("첫 답"), Text("둘째 답")])) as s:
        first = frames(await s.post("/threads/t1/runs", "user:1", body("t1", [user_message("u1", "하나")], [])))
        last_id = max(seq for seq, _ in first if seq is not None)
        second = frames(
            await s.post(
                f"/threads/t1/runs?after={last_id}",
                "user:1",
                body("t1", [user_message("u1", "하나"), user_message("u2", "둘")], []),
            )
        )
        # No catch-up: every frame is a stored event after `last_id`, the first the wrapping run
        # of the new message.
        assert all(seq is not None and seq > last_id for seq, _ in second), second
        assert second[0][1]["type"] == "RUN_STARTED"
        assert "둘째 답" in text_of(second)
        assert "첫 답" not in text_of(second)


@pytest.mark.asyncio
@pytest.mark.parametrize("cursor", ["query", "header"])
async def test_zero_cursor_replays_the_first_event(cursor: str) -> None:
    async with server(ScriptedProvider([Text("첫 답")])) as s:
        first = frames(await s.post("/threads/t1/runs", "user:1", body("t1", [user_message("u1", "하나")], [])))
        first_stored = next(item for item in first if item[0] == 1)
        path = "/threads/t1/events?after=0" if cursor == "query" else "/threads/t1/events"
        # An explicit zero in the query takes precedence over the reconnect header.
        header = str(2**64 - 1) if cursor == "query" else "0"
        async with watching(s, path, headers={"last-event-id": header}) as screen:
            replayed = await screen.until(bool)
        assert replayed[0] == first_stored


@pytest.mark.asyncio
async def test_get_events_joins_and_sees_another_screens_run() -> None:
    model = ScriptedProvider([Call("memory_read", {"path": "budget.md"}), Text("다른 화면에서 시킨 답")])
    async with server(model) as s:
        # Screen 1 starts a run, held in its tool.
        screen_1 = asyncio.create_task(s.post("/threads/t1/runs", "user:1", body("t1", [user_message("u1", "해 줘")], [])))
        await s.db.hold.entered()
        # Screen 2 joins the thread.
        async with watching(s, "/threads/t1/events") as screen_2:
            await screen_2.first()
            s.db.hold.release()
            joined = await screen_2.finished()
        assert "다른 화면에서 시킨 답" in text_of(joined)
        assert types(joined)[-1] == "RUN_FINISHED"
        frames(await asyncio.wait_for(screen_1, 5))


@pytest.mark.asyncio
async def test_post_messages_returns_202_and_the_open_stream_carries_the_rest() -> None:
    model = ScriptedProvider([Call("memory_read", {"path": "budget.md"}), Text("작년 것도 찾았습니다")])
    async with server(model) as s:
        running = asyncio.create_task(
            s.post("/threads/t1/runs", "user:1", body("t1", [user_message("u1", "올해 예산")], []))
        )
        await s.db.hold.entered()
        async with watching(s, "/threads/t1/events") as screen:
            await screen.first()
            accepted = await s.post(
                "/threads/t1/messages",
                "user:1",
                body("t1", [user_message("u1", "올해 예산"), user_message("u2", "작년 것도")], []),
            )
            assert accepted.status_code == 202
            s.db.hold.release()
            seen = await screen.finished()
        assert any(e["type"] == "CUSTOM" and e["name"] == "stonetread.message" for _, e in seen), types(seen)
        assert "작년 것도 찾았습니다" in text_of(seen)
        frames(await asyncio.wait_for(running, 5))
        # The message was merged into the running run: its next step read it, and no run of its
        # own asked the model.
        assert len(model.requests) == 2
        assert any("작년 것도" in m.text for m in model.requests[1].messages)


@pytest.mark.asyncio
async def test_a_resume_answer_by_someone_who_may_not_is_403_and_stores_nothing() -> None:
    async with server(ScriptedProvider().script("m", [send_mail_call()])) as s:
        ask = await approval_asked(s, "t2")
        before = len(await s.runtime.stored_messages("t2"))
        # 지영 (user:2) is a member of t2 but did not ask for the run.
        refused = await s.post(
            "/threads/t2/runs",
            "user:2",
            body("t2", [user_message("u-2", "내가 승인할게")], resume(ask, {"approved": True})),
        )
        assert refused.status_code == 403
        assert len(await s.runtime.stored_messages("t2")) == before
        assert len((await agui.snapshot(s.runtime, "t2"))["pendingQuestions"]) == 1
        assert s.mailer.sent == []


@pytest.mark.asyncio
async def test_remember_on_a_question_that_offered_none_is_400() -> None:
    async with server(ScriptedProvider().script("m", [send_mail_call()])) as s:
        ask = await approval_asked(s, "t1")
        refused = await s.post(
            "/threads/t1/runs", "user:1", body("t1", [], resume(ask, {"approved": True, "remember": "thread"}))
        )
        assert refused.status_code == 400
        assert len((await agui.snapshot(s.runtime, "t1"))["pendingQuestions"]) == 1


@pytest.mark.asyncio
async def test_a_resume_answer_and_a_new_message_in_one_request_are_both_kept() -> None:
    model = ScriptedProvider([Text("천만에요")]).script("m", [send_mail_call(), Text("보냈습니다")])
    async with server(model) as s:
        ask = await approval_asked(s, "t1")
        got = frames(
            await s.post(
                "/threads/t1/runs",
                "user:1",
                body("t1", [user_message("u-thanks", "고마워")], resume(ask, {"approved": True})),
            )
        )
        assert "보냈습니다" in text_of(got), "the carrier ran"
        assert "천만에요" in text_of(got), "AA answered the new message"
        assert len(s.mailer.sent) == 1
        stored = await s.runtime.stored_messages("t1")
        assert any(m.id == "u-thanks" and m.author == "user:1" for m in stored)


def request_of(payload: dict[str, Any]) -> Request:
    """Build a request with a JSON body for the receive handler."""
    data = json.dumps(payload).encode()

    async def receive_body() -> dict[str, Any]:
        return {"type": "http.request", "body": data, "more_body": False}

    return Request({"type": "http", "method": "POST", "headers": []}, receive_body)


@pytest.mark.asyncio
async def test_a_closed_question_in_resume_is_skipped_and_the_rest_kept() -> None:
    async with server(ScriptedProvider().script("m", [send_mail_call(), Text("보냈습니다")])) as s:
        ask = await approval_asked(s, "t1")
        from stonetread import Answer

        await (await s.runtime.answer("t1", [Answer.approve(ask.id)], by="user:1")).wait()

        me = User("user:1", "민수")
        request = request_of(body("t1", [user_message("u-late", "그리고 이것도")], resume(ask, {"approved": True})))
        received = await receive(s.runtime, "t1", request, me)
        assert received.skipped_answers == [ask.id]
        assert len(received.messages) == 1
        author = received.messages[0].author
        assert author is not None and author.name == "민수"
        assert received.continued == []


@pytest.mark.asyncio
async def test_get_thread_returns_the_snapshot_as_json() -> None:
    async with server(ScriptedProvider().script("m", [send_mail_call()])) as s:
        await approval_asked(s, "t1")
        response = await s.get("/threads/t1", "user:1")
        assert response.status_code == 200
        snapshot = response.json()
        messages = snapshot["messages"]
        assert messages[0]["role"] == "user"
        assert messages[0]["content"] == "보내 줘"
        assert any(m["role"] == "assistant" for m in messages), snapshot
        assert len(snapshot["pendingQuestions"]) == 1, snapshot
        # A person who is not a member is refused.
        assert (await s.get("/threads/t1", "user:9")).status_code == 403


@pytest.mark.asyncio
async def test_post_stop_cancels_the_running_and_queued_runs() -> None:
    async with server(ScriptedProvider([Call("memory_read", {"path": "budget.md"})])) as s:
        running = await s.runtime.run("t2", "instance:aa", messages=[Message.user("@AA 해 줘", author="user:1")])
        await s.db.hold.entered()
        queued = await s.runtime.run("t2", "instance:search", requested_by="user:1")
        assert queued.status == "queued"

        stopped = await s.post("/threads/t2/stop", "user:1", {})
        assert stopped.status_code == 200
        s.db.hold.release()
        assert (await running.wait()).outcome == "cancelled"
        assert (await queued.wait()).outcome == "cancelled"


@pytest.mark.asyncio
async def test_the_app_gate_refuses_a_call_asked_by_a_non_member() -> None:
    async with server(ScriptedProvider().script("m", [send_mail_call(), Text("보낼 수 없습니다")])) as s:
        run = await s.runtime.run("t1", "mailer", messages=[Message.user("보내 줘", author="user:9")])
        result = await run.wait()
        assert result.outcome == "succeeded", result
        assert result.pending_questions == []
        assert "이 thread의 참여자가 시킨 일이 아니다" in told(s.model, "m", 1)
        assert s.mailer.sent == []


@pytest.mark.asyncio
async def test_a_reconnect_with_last_event_id_starts_after_it() -> None:
    async with server(ScriptedProvider([Text("첫 답"), Text("둘째 답")])) as s:
        first = frames(await s.post("/threads/t1/runs", "user:1", body("t1", [user_message("u1", "하나")], [])))
        between = max(seq for seq, _ in first if seq is not None)
        second = frames(
            await s.post(
                f"/threads/t1/runs?after={between}",
                "user:1",
                body("t1", [user_message("u1", "하나"), user_message("u2", "둘")], []),
            )
        )
        last = second[-1][0]
        assert last is not None

        # A reconnect between two runs: the next stored event first, no catch-up.
        async with watching(s, "/threads/t1/events", headers={"last-event-id": str(between)}) as screen:
            again = await screen.until(lambda got: bool(got) and got[-1][0] == last)
        assert again[0][0] == between + 1
        assert all(seq is not None for seq, _ in again)
        assert again[-1][0] == last

        # A reconnect inside a run: the run is opened again first (catch-up frames without an id,
        # the last carrying the position), then the next stored events.
        inside = second[len(second) // 2][0]
        assert inside is not None
        async with watching(s, "/threads/t1/events", headers={"last-event-id": str(inside)}) as screen:
            again = await screen.until(lambda got: bool(got) and got[-1][0] == last)
        assert again[0][1]["type"] == "RUN_STARTED"
        resumed = next(i for i, (seq, _) in enumerate(again) if seq is not None)
        assert again[resumed][0] == inside, "the catch-up's last frame carries the position"
        assert again[resumed + 1][0] == inside + 1


@pytest.mark.asyncio
async def test_shutdown_ends_open_sse_responses_before_the_server_stops() -> None:
    model = ScriptedProvider([Call("memory_read", {"path": "budget.md"})])
    started = 0.0
    async with server(model, shutdown_timeout=0.1) as s:
        running = asyncio.create_task(s.post("/threads/t1/runs", "user:1", body("t1", [user_message("u1", "해 줘")], [])))
        await s.db.hold.entered()
        async with watching(s, "/threads/t1/events") as screen:
            # The join catch-up arrives; the stream stays open while the run is held.
            await screen.first()
            started = time.monotonic()
            await s.runtime.shutdown()
            # The open responses end first, while the run is still held.
            await screen.rest(timeout=1.0)
        response = await asyncio.wait_for(running, 1.0)
        assert response.status_code == 200
    # Leaving `server` stopped the in-process server.
    assert time.monotonic() - started < 4.0


@pytest.mark.asyncio
async def test_only_the_account_owner_may_answer_through_the_endpoint() -> None:
    model = ScriptedProvider().script("n", [Call("notion__create_page", {"title": "회의록"}), Text("페이지를 만들었습니다")])
    async with server(model) as s:
        run = await s.runtime.run("t2", "notes", messages=[Message.user("회의록 올려 줘", author="user:1")])
        result = await run.wait()
        assert result.outcome == "interrupted", result
        path = f"/threads/t2/questions/{result.interrupts[0].id}/answer"

        # The requester (민수) is not the account's owner.
        refused = await s.post(path, "user:1", {"choice": "once"})
        assert refused.status_code == 403
        assert s.notion.calls == []

        answered = await s.post(path, "user:2", {"choice": "once"})
        assert answered.status_code == 200
        run_id = answered.json()["run_id"]
        carried = await s.runtime.run("t2", "notes", run_id=run_id)
        assert (await carried.wait()).text == "페이지를 만들었습니다"
        assert len(s.notion.calls) == 1


@pytest.mark.asyncio
async def test_post_runs_reads_a_body_plain_serde_refuses() -> None:
    async with server(ScriptedProvider([Text("받았습니다")])) as s:
        # Request shape: `forwardedProps: null`, unknown fields, and no `Content-Type`.
        r1: dict[str, Any] = {
            "threadId": "t1", "runId": "r-9", "protocolVersion": "1.0", "state": {}, "tools": [],
            "context": [], "forwardedProps": None, "somethingNewer": True,
            "messages": [{"id": "u1", "role": "user", "content": "안녕", "extra": 1}],
        }
        started = await s.client.post("/threads/t1/runs", headers={"x-user": "user:1"}, content=json.dumps(r1))
        assert "받았습니다" in text_of(frames(started))

        malformed = await s.client.post("/threads/t1/runs", headers={"x-user": "user:1"}, content="{ not json")
        assert malformed.status_code == 400


@pytest.mark.asyncio
async def test_shut_down_is_503() -> None:
    async with server(ScriptedProvider()) as s:
        await s.runtime.shutdown()
        response = await s.post("/threads/t1/runs", "user:1", body("t1", [user_message("u1", "안녕")], []))
        stopped = await s.post("/threads/t1/stop", "user:1", {})
        events = await s.get("/threads/t1/events", "user:1")
    assert (response.status_code, stopped.status_code, events.status_code) == (503, 503, 503)
    assert events.json()["code"] == "SHUT_DOWN"


@pytest.mark.asyncio
async def test_events_reports_a_deleted_thread_before_streaming() -> None:
    async with server(ScriptedProvider()) as s:
        await s.runtime.append("t1", [Message.user("안녕", author="user:1")])
        await s.runtime.delete_thread("t1")
        response = await s.get("/threads/t1/events", "user:1")
    assert response.status_code == 410
    assert response.json()["code"] == "THREAD_DELETED"


@pytest.mark.asyncio
async def test_the_one_agent_handler_streams_the_run_as_sse() -> None:
    async with server(ScriptedProvider().script("one", [Text("하나뿐인 agent가 답한다")]), app=single_app) as s:
        request = body("t1", [user_message("u1", "안녕")], [])
        got = frames(await s.post("/threads/t1/runs", "user:1", request))
        assert types(got)[-1] == "RUN_FINISHED"
        assert text_of(got) == "하나뿐인 agent가 답한다"


@pytest.mark.asyncio
async def test_the_one_agent_handler_with_after_starts_after_that_event() -> None:
    model = ScriptedProvider().script("one", [Text("첫 답"), Text("둘째 답")])
    async with server(model, app=single_app) as s:
        messages = [user_message("u1", "하나")]
        first = frames(await s.post("/threads/t1/runs", "user:1", body("t1", messages, [])))
        after = max(seq for seq, _ in first if seq is not None)
        messages.append(user_message("u2", "둘"))
        second = frames(await s.post(f"/threads/t1/runs?after={after}", "user:1", body("t1", messages, [])))
        assert all(seq is not None and seq > after for seq, _ in second)
        assert types(second)[0] == "RUN_STARTED" and types(second)[-1] == "RUN_FINISHED"
        assert text_of(second) == "둘째 답"


@pytest.mark.asyncio
async def test_the_one_agent_handler_answers_403_to_an_answer_that_is_not_allowed() -> None:
    async with server(ScriptedProvider().script("one", [send_mail_call()]), app=single_app) as s:
        messages = [user_message("u1", "메일 보내 줘")]
        frames(await s.post("/threads/t2/runs", "user:1", body("t2", messages, [])))
        question = (await agui.snapshot(s.runtime, "t2"))["pendingQuestions"][0]
        position = await s.runtime.last_event_seq("t2")
        messages.append(user_message("u2", "내가 승인한다"))
        reply = [{"interruptId": question["id"], "status": "resolved", "payload": {"approved": True}}]
        refused = await s.post("/threads/t2/runs", "user:2", body("t2", messages, reply))
        assert refused.status_code == 403
        assert await s.runtime.last_event_seq("t2") == position
        assert len((await agui.snapshot(s.runtime, "t2"))["pendingQuestions"]) == 1
        assert s.mailer.sent == []


@pytest.mark.asyncio
async def test_the_one_agent_messages_handler_stores_and_starts_a_run() -> None:
    async with server(ScriptedProvider().script("one", [Text("받았습니다")]), app=single_app) as s:
        request = body("t1", [user_message("u1", "안녕")], [])
        for _ in range(2):
            response = await s.post("/threads/t1/messages", "user:1", request)
            assert (response.status_code, response.content) == (202, b"")
        events = [frame.event async for frame in agui.subscribe(s.runtime, "t1", beginning=True, until_idle=True)]
        assert events[-1]["type"] == "RUN_FINISHED"
        assert len(await s.runtime.run_summaries(threads=["t1"])) == 1
        rows = await s.runtime.stored_messages("t1")
        assert [row.content for row in rows] == ["안녕", "받았습니다"]
