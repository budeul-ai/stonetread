import asyncio

from stonetread import Agent, MemoryStore, Runtime, agui
from stonetread.testing import Call, ScriptedProvider, Text


async def main() -> None:
    model = ScriptedProvider(
        [Call("open_page", {"path": "/projects/spring"}), Text("프로젝트를 열었습니다.")]
    )
    async with Runtime(
        store=MemoryStore(),
        agents=[Agent("budeul", model="scripted")],
        model_providers=[model],
    ) as runtime:
        # 이 앱에서 user:1과 budeul의 개인 대화는 private-1이다.
        thread, user = "private-1", "user:1"
        request = {
            "threadId": thread,
            "runId": "web-1",
            "state": {},
            "context": [],
            "forwardedProps": {},
            "messages": [{"role": "user", "id": "m1", "content": "프로젝트 열어 줘"}],
            "tools": [
                {
                    "name": "open_page",
                    "description": "화면 열기",
                    "parameters": {
                        "type": "object",
                        "properties": {"path": {"type": "string"}},
                        "required": ["path"],
                    },
                },
                {"name": "other", "description": "다른 도구", "parameters": {"type": "object"}},
            ],
        }
        received = await agui.receive(runtime, thread, request, by=user)
        screen_tools = [
            t
            for t in received.client_tools
            if thread == "private-1" and t["name"] in {"open_page", "show_message"}
        ]
        run = await runtime.run(thread, "budeul", requested_by=user, client_tools=screen_tools)
        [call] = (await run.wait()).client_tool_calls
        assert call.name == "open_page"
        assert "other" not in model.requests[0].tool_names

        # 브라우저의 다음 AG-UI 요청에 실행 결과가 실린다.
        request["runId"] = "web-2"
        request["messages"].append(
            {"role": "tool", "id": "m2", "toolCallId": call.id, "content": "봄 행사 화면을 열었다"}
        )
        received = await agui.receive(runtime, thread, request, by=user)
        print((await received.continued[0].wait()).text)
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
