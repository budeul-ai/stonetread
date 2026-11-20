import asyncio

from stonetread import (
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
    agent_policy = ContextPolicy(
        compaction=Compaction.off(),
        run_summary=SummaryPolicy.cut(request_chars=200, response_chars=300),
    )
    writer = Agent("writer", model="scripted", context_policy=agent_policy)
    model = ScriptedProvider([Text("배포합니다. " * 60)], spec=ModelSpec(context_window=256))
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[writer],
        context_policy=ContextPolicy(
            compaction=Compaction.auto(keep_recent=2), run_summary=SummaryPolicy.off()
        ),
    ) as runtime:
        thread = "ops-policy"
        notes = [Message.user(f"안건 {n}: " + "검토를 마쳤습니다. " * 10) for n in range(1, 9)]
        await runtime.append(thread, notes)
        run = await runtime.run(
            thread, "writer", messages=[Message.user("다음 배포를 준비합니다. " * 25)]
        )
        result = await run.wait()
        assert result.outcome == "succeeded", result.error
        model.assert_done()  # 긴 이력에도 모델은 답변 한 번만 생성했다.
        [summary] = await runtime.run_summaries(threads=[thread])
        assert summary.request.startswith("…") and len(summary.request[1:]) == 200
        assert summary.response.endswith("…") and len(summary.response[:-1]) == 300
        print("압축 호출 0회, 요청 200자 · 응답 300자 보존")


if __name__ == "__main__":
    asyncio.run(main())
