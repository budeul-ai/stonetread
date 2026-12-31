import asyncio

from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    Answer,
    MemoryStore,
    Message,
    Runtime,
    ToolContext,
    tool,
    tools,
)
from stonetread.testing import Call, ScriptedProvider, Text


class Hold:
    def __init__(self):
        self.started = asyncio.Event()
        self.finished = asyncio.Event()

    async def entered(self):
        await asyncio.wait_for(self.started.wait(), 5)

    def release(self):
        self.finished.set()


@tool
async def build(ctx: ToolContext) -> str:
    """빌드가 끝나기를 기다린다."""
    hold = ctx.data["building"]
    hold.started.set()
    await hold.finished.wait()
    return "빌드했다"


@tool
async def deploy(env: str) -> str:
    """정한 환경에 배포한다."""
    return f"{env}에 배포했다"


async def main():
    provider = ScriptedProvider(
        [
            Call("ask_user", {"question": "스테이징부터 할까요?", "wait": False}),  # 단계 1
            Call("build", {}),  # 단계 2
            Call("deploy", {"env": "staging"}),  # 단계 3
            Text("스테이징에 배포했습니다"),
        ]
    )
    building = Hold()  # 테스트가 build()를 붙잡아 둔다

    async with Runtime(
        store=MemoryStore(),
        model_providers=[provider],
        agents=[Agent("deployer", model="scripted", tools=[build, deploy, tools.ask_user()])],
        data={"building": building},
        worker=WorkerSettings(flush_interval=0.001),
    ) as runtime:
        run = await runtime.run(
            "t-1", "deployer", messages=[Message.user("릴리스 준비해서 배포해 줘", author="user:1")]
        )

        # 1. build()가 도는 중이다. 질문은 열려 있고 run은 끝나지 않았다.
        await building.entered()
        question = (await agui.snapshot(runtime, "t-1"))["pendingQuestions"][0]

        # 2. 답한다. 새 run이 생기지 않고, 돌아오는 handle은 답을 읽을 run의 것이다.
        reader = await runtime.answer(
            "t-1", [Answer.reply(question["id"], "스테이징부터")], by="user:1"
        )
        assert reader.run_id == run.run_id
        building.release()

        # 3. 단계 3의 모델 요청에 답이 들어 있다. 단계 2의 요청에는 없다.
        result = await run.wait()
        assert result.outcome == "succeeded"
        seen = lambda i: any("스테이징부터" in m.text for m in provider.requests[i].messages)
        assert not seen(1) and seen(2)
        assert (await agui.snapshot(runtime, "t-1"))["pendingQuestions"] == []
        provider.assert_done()
    print("모든 검증을 통과했습니다.")


if __name__ == "__main__":
    asyncio.run(main())
