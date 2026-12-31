import asyncio

from stonetread import (
    agui,
    Agent,
    Compaction,
    ContextPolicy,
    MemoryStore,
    Message,
    ModelSpec,
    Runtime,
    SummaryPolicy,
)
from stonetread.testing import ScriptedProvider, Text


async def main() -> None:
    policy = ContextPolicy(
        compaction=Compaction.auto(trigger_at=0.75, keep_recent=12),
        run_summary=SummaryPolicy.cut(request_chars=200, response_chars=500),
    )
    answer = "담당자는 지영입니다. " * 60
    model = ScriptedProvider(
        [Text("첫 네 안건의 검토가 끝났습니다."), Text(answer)],
        spec=ModelSpec(context_window=256),
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("writer", model="scripted")],
        context_policy=policy,
    ) as runtime:
        notes = [
            Message.user(f"안건 {n} 검토를 마칩니다.", author="user:editor") for n in range(1, 16)
        ]
        await runtime.append("meeting-42", notes)
        prompt = "배포 계획을 검토했습니다. " * 20 + "배포 담당자는?"
        run = await runtime.run("meeting-42", "writer", messages=[Message.user(prompt)])
        result = await run.wait()
        assert result.text == answer, result.error

        assert len(model.requests) == 2
        assert any("첫 네 안건의 검토가 끝났습니다." in m.text for m in model.requests[1].messages)
        assert len((await agui.snapshot(runtime, "meeting-42"))["messages"]) == 17
        (summary,) = await runtime.run_summaries(threads=["meeting-42"])
        assert summary.request.startswith("…") and summary.request.endswith("배포 담당자는?")
        assert summary.response.endswith("…")
        print(
            f"모델 호출 {len(model.requests)}회, 완료 요약에 보존한 요청 {len(summary.request[1:])}자"
            f" · 응답 {len(summary.response[:-1])}자"
        )


if __name__ == "__main__":
    asyncio.run(main())
