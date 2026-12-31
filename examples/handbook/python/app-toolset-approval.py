import asyncio
from unittest import TestCase

from stonetread import WorkerSettings, Agent, Answer, MemoryStore, Message, Runtime, Skill
from stonetread.errors import AnswerNotAllowedError
from stonetread.testing import Call, ScriptedProvider, ScriptedToolset, Text


async def toolset_tool_waits_for_approval():
    # gate를 주지 않았으니 모든 호출이 승인을 거친다. 계정은 지영의 것이고, 승인은 지영만 한다.
    notion = ScriptedToolset(
        "notion",
        tools={"create_page": "Notion에 페이지를 만든다"},
        results={"create_page": {"url": "https://notion.example/p/1"}},
        account="jiyoung@example.com",
        account_owner="user:jiyoung",
    )
    provider = ScriptedProvider(
        [
            Call("notion__create_page", {"title": "11월 15일 회의록"}),
            Text("페이지를 만들었습니다"),
        ]
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[provider],
        agents=[Agent("notes", model="scripted", toolsets=[notion])],
        worker=WorkerSettings(flush_interval=0.001),
    ) as runtime:
        # 1. 승인 질문을 남기고 끝난다. toolset은 아직 불리지 않았다.
        run = await runtime.run(
            "t-1",
            "notes",
            messages=[Message.user("회의록을 Notion에 올려 줘", author="user:minsu")],
        )
        result = await run.wait()
        assert result.outcome == "interrupted"
        ask = result.interrupts[0]
        assert ask.toolset == "notion"
        assert notion.calls == []

        # 2. 시킨 사람(민수)이 승인하려 하면 받지 않는다. 계정의 주인이 아니다. 아무것도 저장되지 않는다.
        with TestCase().assertRaises(AnswerNotAllowedError):
            await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:minsu")
        assert notion.calls == []

        # 3. 계정의 주인(지영)이 승인하면 이어 가는 run이 toolset을 부르고 답한다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:jiyoung")
        result = await resumed.wait()
        assert result.text == "페이지를 만들었습니다"
        assert len(notion.calls) == 1
        provider.assert_done()  # 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다


async def model_reads_a_skill():
    provider = ScriptedProvider(
        [Call("read_skill", {"name": "meeting-notes"}), Text("회의록을 정리했습니다")]
    )
    skill = Skill("meeting-notes", "회의록을 쓰는 방법", "결정, 할 일, 다음 회의 셋으로 나눠 쓴다.")
    async with Runtime(
        store=MemoryStore(),
        model_providers=[provider],
        agents=[Agent("notes", model="scripted", skills=[skill])],
        worker=WorkerSettings(flush_interval=0.001),
    ) as runtime:
        run = await runtime.run(
            "t-1", "notes", messages=[Message.user("방금 회의 정리해 줘", author="user:minsu")]
        )
        await run.wait()

        # 첫 요청의 지침에는 목록만 있고, 본문은 도구 결과로 두 번째 요청에 온다.
        first, second = provider.requests[0], provider.requests[1]
        assert "meeting-notes" in first.instructions
        assert "다음 회의 셋으로" not in first.instructions
        assert any("다음 회의 셋으로" in m.text for m in second.messages)
        provider.assert_done()


async def main() -> None:
    await toolset_tool_waits_for_approval()
    await model_reads_a_skill()
    print("모든 검증을 통과했습니다.")


if __name__ == "__main__":
    asyncio.run(main())
