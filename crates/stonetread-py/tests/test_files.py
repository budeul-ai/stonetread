"""Versioned, host-owned files through the installed wheel."""

import asyncio
import base64
import json
from dataclasses import replace
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from typing import Any, get_type_hints

import pytest

from stonetread import (
    Agent, Collaboration, FileRef, FinishedRun, Gemini, MemoryStore, Message,
    OpenAiCompatible, RunRef, Runtime,
    Subagent, ToolContext, ToolOutput, agui, tool,
)
from stonetread.errors import InvalidArgumentError
from stonetread.files import FileContext, FileWrite, ProviderFile
from stonetread.output import MessageCursor
from stonetread.store import MysqlStore
from stonetread.testing import Call, Reply, ScriptedProvider, Text, observers_delivered

OWNER = "user:sam"
PDF_BYTES = b"%PDF-1.7\nprivate-reading"
PNG_BYTES = b"\x89PNG\r\n\x1a\nprivate-chart"
PDF = FileRef("station:7", 3, "관측.pdf", "application/pdf", len(PDF_BYTES))
PNG = FileRef("chart:2", 1, "추이.png", "image/png", len(PNG_BYTES))


class Files:
    """Use both kinds of callbacks. Only this host sees file bytes."""

    def __init__(self) -> None:
        self.data = {PDF: PDF_BYTES, PNG: PNG_BYTES}
        self.saved: dict[str, FileRef] = {}
        self.reads: list[tuple[FileContext, FileRef]] = []
        self.writes: list[tuple[FileContext, FileWrite]] = []
        self.lookups: list[str] = []
        self.revoked = False

    async def authorize(self, ctx: FileContext, file: FileRef) -> bool:
        await asyncio.sleep(0)
        return ctx.by == OWNER and not self.revoked and file in self.data

    def read(self, ctx: FileContext, file: FileRef) -> bytes:
        self.reads.append((ctx, file))
        return self.data[file]

    async def save(self, ctx: FileContext, write: FileWrite) -> FileRef:
        assert ctx.by == OWNER and ctx.purpose == "save"
        self.writes.append((ctx, write))
        ref = FileRef(write.key, 1, write.name, write.mime_type, len(write.bytes))
        assert self.saved.setdefault(write.key, ref) == ref
        assert self.data.setdefault(ref, write.bytes) == write.bytes
        if len(self.writes) == 1:
            raise OSError("private-storage-detail")
        return ref

    def lookup(self, ctx: FileContext, key: str) -> FileRef | None:
        self.lookups.append(key)
        return self.saved.get(key)

    async def resolve(self, ctx: FileContext, id: str) -> FileRef:
        assert ctx.by == OWNER and id == PDF.id
        return PDF


def test_ordered_parts_use_pinned_revisions_and_reject_raw_input() -> None:
    assert get_type_hints(FileWrite)["bytes"] is bytes
    assert Message.user("plain").parts == ()
    assert Message.user(attachments=[PDF]).parts == (PDF,)
    assert Message.user("read", attachments=[PDF]).parts == ("read", PDF)
    parts = ("one", PNG, "two", PDF)
    message = Message.user(parts, id="entry")
    assert message.parts == parts and message.text == "onetwo"
    assert message.attachments == (PNG, PDF)
    assert PDF != FileRef(PDF.id, 4, PDF.name, PDF.mime_type, PDF.size)
    assert PDF == FileRef(PDF.id, PDF.revision, PDF.name, PDF.mime_type, PDF.size)
    assert {PDF: "found"}[message.attachments[1]] == "found"
    with pytest.raises(InvalidArgumentError):
        FileRef("https://example.invalid/object?token=private", 1, "input", "text/plain", 1)
    with pytest.raises(TypeError):
        FileRef("x", False, "input", "text/plain", 1)
    with pytest.raises(TypeError):
        Message.user(["question", b"raw"])  # type: ignore[list-item]
    with pytest.raises(TypeError):
        Message.user({PDF, PNG})  # type: ignore[arg-type]
    with pytest.raises(TypeError):
        Message.user({"type": "file", "id": PDF.id})  # type: ignore[arg-type]
    with pytest.raises(TypeError):
        ToolOutput("answer", model_files=["data:private"])  # type: ignore[list-item]
    output = ToolOutput("summary", attachments=[PNG], model_files=[PDF])
    assert (output.content, output.attachments, output.model_files) == ("summary", (PNG,), (PDF,))


async def tool_files(store: MemoryStore | MysqlStore, reader: MemoryStore | MysqlStore) -> None:
    files = Files()
    finished: list[FinishedRun] = []

    @tool
    async def export(ctx: ToolContext) -> ToolOutput:
        """Export monthly measurements and a trend chart."""
        assert ctx.files_enabled
        csv = await ctx.save_artifact("월별.csv", "text/csv", b"private-measurements")
        chart = await ctx.save_artifact("그래프.png", "image/png", PNG_BYTES)
        return ToolOutput("Ready", attachments=[csv, chart], model_files=[PNG])

    model = ScriptedProvider([Call("export"), Text("Done")])
    agent = Agent("analyst", model="scripted", instructions=["Use metric units."], tools=[export])
    question = Message.user(["read ", PDF, " now"], author=OWNER, id="question")

    def host(db: MemoryStore | MysqlStore) -> Runtime:
        return Runtime(
            store=db, file_store=files, agents=[agent], model_providers=[model],
            observers={"archive": lambda rt, event: finished.append(event)},
        )

    async with asyncio.timeout(30), host(store) as rt:
        run = await rt.run("room", "analyst", requested_by=OWNER, messages=[question])
        answer = await run.wait()
        assert answer.outcome == "succeeded", answer.error
        assert answer.text == "Done"
        csv, chart = answer.attachments
        assert (csv.name, chart.name) == ("월별.csv", "그래프.png")
        assert (csv, chart) == tuple(files.saved.values())
        assert len(files.writes) == 2 and files.lookups == [files.writes[0][1].key]
        for ctx, write in files.writes:
            assert ctx.tool_call_id and ctx.run_id == run.run_id and ctx.thread_id == "room"
            assert repr(write.bytes) not in repr(write)
        first, second = model.requests
        assert first.messages[-1].parts == (f"[{OWNER}] ", *question.parts)
        assert second.messages[-1].text == "Ready"
        assert second.messages[-1].attachments == (PNG,)
        assert all(ref not in (csv, chart) for ctx, ref in files.reads if ctx.purpose == "model")
        await observers_delivered(rt)
        assert [event.attachments for event in finished] == [(csv, chart)]

    async with asyncio.timeout(30), host(reader) as rt:
        restored = await rt.run_handle(run.run_ref).wait()
        assert restored.attachments == (csv, chart)
        stored = await rt.stored_messages("room")
        assert stored[0].parts == question.parts
        [result] = [msg for msg in stored if msg.role == "tool"]
        assert result.deliverables == (csv, chart) and result.attachments == (PNG,)
        assert "private-measurements" not in repr(stored)
        [published] = (await rt.read_output_page("room")).messages
        assert published.attachments == (csv, chart)
        first_page = await rt.read_message_page("room", MessageCursor.after(0), by=OWNER, scan_limit=1)
        assert first_page.next is not None and first_page.messages[0].attachments == (PDF,)
        with pytest.raises(InvalidArgumentError):
            await rt.read_message_page("room", first_page.next, by="user:other")
        last_page = await rt.read_message_page("room", first_page.next, by=OWNER)
        assert last_page.next is None and last_page.messages[-1].attachments == (csv, chart)
        assert await rt.read_file("room", csv, by=OWNER) == b"private-measurements"
        files.revoked = True
        with pytest.raises(InvalidArgumentError):
            await rt.read_file("room", csv, by=OWNER)
        with pytest.raises(InvalidArgumentError):
            await rt.read_message_page("room", MessageCursor.before(published.seq + 1), by=OWNER)
        assert [ctx.purpose for ctx, file in files.reads if file == csv].count("read") == 1
    model.assert_done()


@pytest.mark.asyncio
async def test_tool_files_memory(caplog: pytest.LogCaptureFixture) -> None:
    store = MemoryStore()
    await tool_files(store, store)
    assert "private-storage-detail" not in caplog.text


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_tool_files_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await tool_files(store, MysqlStore(mysql_url))


@pytest.mark.asyncio
async def test_file_only_task_survives_reopen_and_checks_revision() -> None:
    files = Files()
    store = MemoryStore()
    model = ScriptedProvider([PNG])
    agent = Agent("analyst", model="scripted", collaboration=Collaboration())
    question = Message.user(attachments=[PDF], author=OWNER, id="entry")

    def host() -> Runtime:
        return Runtime(store=store, file_store=files, agents=[agent], model_providers=[model])

    async with asyncio.timeout(30), host() as rt:
        task = await rt.start_task("room", "analyst", question, by=OWNER, publish_result=True)
        snapshot = await task.wait()
        assert snapshot.status == "completed", snapshot.error
        assert snapshot.result == "" and snapshot.parts == (PNG,)
        assert snapshot.attachments == (PNG,)
        assert any(ctx.team and ctx.team.task_id == task.id and ref == PDF for ctx, ref in files.reads)
    async with asyncio.timeout(30), host() as rt:
        files.revoked = True
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("room", "analyst", question, by=OWNER, publish_result=True)
        files.revoked = False
        again = await rt.start_task("room", "analyst", question, by=OWNER, publish_result=True)
        assert again.id == task.id and (await again.snapshot()).attachments == (PNG,)
        newer = FileRef(PDF.id, PDF.revision + 1, PDF.name, PDF.mime_type, PDF.size)
        files.data[newer] = PDF_BYTES
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("room", "analyst", replace(question, parts=(newer,)), by=OWNER, publish_result=True)
        [published] = (await rt.read_output_page("room")).messages
        assert published.text == "" and published.parts == (PNG,)
    model.assert_done()


@pytest.mark.asyncio
async def test_only_selected_child_receives_pinned_input() -> None:
    lead = Agent(
        "lead", model="scripted:lead", collaboration=Collaboration(),
        subagents=[Subagent("reader", "Read"), Subagent("editor", "Edit")],
    )
    children = [Agent(key, model=f"scripted:{key}") for key in ("reader", "editor")]
    model = ScriptedProvider().script("lead", [
        Call("spawn_agent", {"agent": "reader", "task": "Read"}),
        Call("spawn_agent", {"agent": "editor", "task": "Edit"}),
        Call("wait_agent", {"tasks": [], "mode": "all", "timeout_ms": 30000}),
        Text("Done"),
    ]).script("reader", [Text("Read")]).script("editor", [Text("Edited")])
    async with asyncio.timeout(30), Runtime(
        store=MemoryStore(), file_store=Files(), agents=[lead, *children], model_providers=[model],
    ) as rt:
        msg = Message.user("Review", author=OWNER, attachments=[PDF, PNG])
        task = await rt.start_task(
            "room", "lead", msg, by=OWNER, delegate_attachments={"reader": [PDF]},
            agent_instance="desk-1", delegate_instances={"reader": "reader-1"},
        )
        snapshot = await task.wait()
        assert snapshot.status == "completed", snapshot.error
        assert snapshot.agent_instance == "desk-1" and snapshot.request_id == msg.id
        assert {t.agent: t.agent_instance for t in await rt.tasks("room")} == {
            "lead": "desk-1", "reader": "reader-1", "editor": None,
        }
        assert [f for m in model.requests_for("reader")[0].messages for f in m.attachments] == [PDF]
        assert not any(m.attachments for m in model.requests_for("editor")[0].messages)
    model.assert_done()


@pytest.mark.asyncio
async def test_agui_opaque_selection_and_ordered_model_output() -> None:
    model = ScriptedProvider([Reply(Text("before"), PNG, Text("after"))])
    request = {
        "threadId": "room", "runId": "run", "protocolVersion": "1.0",
        "messages": [{"id": "u1", "role": "user", "content": [
            {"type": "text", "text": "first"},
            {"type": "document", "source": {"type": "file", "value": PDF.id}},
            {"type": "text", "text": "last"},
        ]}],
    }
    async with asyncio.timeout(30), Runtime(
        store=MemoryStore(), file_store=Files(), agents=[Agent("desk", model="scripted")], model_providers=[model],
    ) as rt:
        assert await agui.accept_with(rt, "room", "desk", request, by=OWNER) == ["run"]
        result = await rt.run_handle(RunRef("room", "run")).wait()
        assert result.outcome == "succeeded", result.error
        assert result.text == "beforeafter" and result.attachments == (PNG,)
        assert model.requests[0].messages[-1].parts == (f"[{OWNER}] ", "first", PDF, "last")
        assert result.messages[-1].parts == ("before", PNG, "after")
        public = await agui.snapshot(rt, "room")
        assert public["messages"][-1]["metadata"]["stonetread"]["hasAttachments"] is True
        assert (await agui.run_snapshot(rt, "room", "run"))["attachmentsMessageId"] == result.messages[-1].id
        replay = await agui.respond_with(rt, "room", "desk", request, by=OWNER, after=0)
        events = [frame.event async for frame in replay]
        notices = [event["value"] for event in events if event.get("name") == "stonetread.attachments"]
        assert notices == [{"messageId": result.messages[-1].id}]
        assert all(value not in repr((events, public)) for value in (PNG.id, PDF.id, PNG.name, PDF.name))
    model.assert_done()


@pytest.mark.asyncio
async def test_file_authorization_is_strict_cancellable_and_private(caplog: pytest.LogCaptureFixture) -> None:
    started, stopped = asyncio.Event(), asyncio.Event()

    class Policy(Files):
        async def authorize(self, ctx: FileContext, file: FileRef) -> bool:
            if ctx.by == OWNER:
                started.set()
                try:
                    await asyncio.Event().wait()
                finally:
                    stopped.set()
            if ctx.by == "guest":
                raise ValueError("sensitive-details-in-store")
            return 1  # type: ignore[return-value]

    files = Policy()
    model = ScriptedProvider()
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), file_store=files, agents=[Agent("desk", model="scripted")], model_providers=[model],
    ) as rt:
        for by in ("guest", "other"):
            with pytest.raises(InvalidArgumentError) as denied:
                await rt.run("room", "desk", requested_by=by, messages=[Message.user([PDF], author=by)])
            assert "sensitive-details-in-store" not in str(denied.value) + caplog.text
        pending = asyncio.create_task(
            rt.run("room", "desk", requested_by=OWNER, messages=[Message.user([PDF], author=OWNER)])
        )
        await started.wait()
        pending.cancel()
        with pytest.raises(asyncio.CancelledError):
            await pending
        await stopped.wait()
        assert not files.reads and not model.requests


@pytest.mark.asyncio
async def test_provider_bytes_and_references_go_through_the_host() -> None:
    requests: list[dict[str, Any]] = []
    imports: list[ProviderFile] = []

    class Media(Files):
        async def import_file(self, ctx: FileContext, source: ProviderFile) -> FileRef:
            assert ctx.by == OWNER and ctx.purpose == "save" and ctx.tool_call_id is None
            imports.append(source)
            ref = FileRef(source.key, 1, source.name, "text/csv", 3)
            self.data[ref] = b"csv"
            return ref

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            requests.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            reply: dict[str, Any]
            if self.path.endswith("/responses"):
                output = {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                          "content": [{"type": "output_text", "text": "saved", "annotations": [{
                              "type": "file_citation", "file_id": "remote-file", "index": 0, "filename": "chart.csv",
                          }]}]}
                reply = {"type": "response.completed", "sequence_number": 7, "response": {
                    "object": "response", "id": "resp_1", "model": "gpt", "created_at": 123,
                    "status": "completed", "output": [output],
                }}
            else:
                part = {"inlineData": {"mimeType": "image/png", "data": base64.b64encode(PNG_BYTES).decode()}}
                reply = {"candidates": [{"content": {"parts": [part]}, "finishReason": "STOP"}]}
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(f"data: {json.dumps(reply)}\n\n".encode())

    files = Media()
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        base = f"http://127.0.0.1:{server.server_port}"
        worker = Thread(target=server.serve_forever, args=(0.02,), daemon=True)
        worker.start()
        try:
            providers: list[Gemini | OpenAiCompatible] = [
                Gemini("fixture", base_url=base, max_retries=0),
                OpenAiCompatible("local", base, "fixture", responses=True, max_retries=0).image_generation("gpt"),
            ]
            agents = [Agent("draw", model="gemini:flash"), Agent("cite", model="local:gpt")]
            async with asyncio.timeout(30), Runtime(
                store=MemoryStore(), file_store=files, agents=agents, model_providers=providers,
            ) as rt:
                for key, expected in [("draw", PNG_BYTES), ("cite", b"csv")]:
                    run = await rt.run(key, key, requested_by=OWNER, messages=[Message.user([PDF], author=OWNER)])
                    result = await run.wait()
                    assert result.outcome == "succeeded", result.error
                    [ref] = result.attachments
                    assert await rt.read_file(key, ref, by=OWNER) == expected
                    assert "remote-file" not in repr(await rt.stored_messages(key))
        finally:
            server.shutdown()
            worker.join()
    assert requests[0]["contents"][0]["parts"][-1] == {
        "inlineData": {"mimeType": PDF.mime_type, "data": base64.b64encode(PDF_BYTES).decode()}
    }
    assert [ctx.model for ctx, _ in files.reads if ctx.purpose == "model"] == ["gemini:flash", "local:gpt"]
    assert any(spec["type"] == "image_generation" for spec in requests[1]["tools"])
    [source] = imports
    assert (source.name, source.id, source.provider) == ("chart.csv", "remote-file", "local")
    assert source.container_id is None and source.id not in repr(source)


@pytest.mark.asyncio
async def test_automatic_task_inherits_verified_files_only_when_selected() -> None:
    from stonetread.task import BackgroundStart

    model = ScriptedProvider().script("desk", [
        Call("start_task", {"instruction": "Inspect"}), Text("Accepted"),
        Call("start_task", {"instruction": "Inspect"}), Text("Accepted"),
    ]).script("reader", [Text("Reviewed"), Text("Reviewed")])
    agents = [
        Agent("desk", model="scripted:desk", background_agent="reader"),
        Agent("reader", model="scripted:reader", collaboration=Collaboration()),
    ]
    async with asyncio.timeout(30), Runtime(
        store=MemoryStore(), file_store=Files(), agents=agents, model_providers=[model],
        background_task_policy=lambda req: BackgroundStart(
            "library", "reader", instruction="Inspect",
            inherit_attachments=req.origin.request.run_id == "selected",
        ) if req.action == "start" else None,
    ) as rt:
        for key, files in [("disabled", []), ("selected", [PDF])]:
            run = await rt.run(
                key, "desk", run_id=key, requested_by=OWNER,
                messages=[Message.user("Inspect", id="item", author=OWNER, attachments=[PDF])],
            )
            assert (await run.wait()).text == "Accepted"
            [root] = await run.launched_tasks("library", by=OWNER)
            assert (await root.wait()).result == "Reviewed"
            assert [f for m in model.requests_for("reader")[-1].messages for f in m.attachments] == files
    model.assert_done()
