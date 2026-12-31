"""문서 색인 미리보기를 닫았다가 마지막으로 표시한 글자 뒤부터 이어 읽는다."""
import asyncio
from contextlib import aclosing

from stonetread import Agent, MemoryStore, Message, Runtime, agui
from stonetread.testing import Pause, Reply, ScriptedProvider, Text


async def main() -> None:
    pause = Pause()
    model = ScriptedProvider([
        Text("새 도서 목록"),
        Reply(Text("별자리 관측 안내서"), in_pieces=3).pause_after(1, pause),
    ])
    thread, reader = "library", "user:reader"
    async with asyncio.timeout(15), Runtime(
        store=MemoryStore(), agents=[Agent("indexer", model="scripted")], model_providers=[model],
    ) as rt:
        previous = await rt.run(thread, "indexer", requested_by=reader, messages=[Message.user("목록 제목은?")])
        prior = await previous.wait()
        assert prior.text == "새 도서 목록"
        run = await rt.run(thread, "indexer", requested_by=reader, messages=[Message.user("첫 책의 제목은?")])
        title, cursor = "", None
        try:
            await pause.entered()
            # 같은 대화에 들어온 다른 사람의 글도 화면에 섞이지 않는다.
            await rt.append(thread, [Message.user("다음 목록 준비 중", author="user:editor")])
            first = agui.subscribe_run_text(rt, thread, run.run_id, by=reader)
            async with aclosing(first):
                async for item in first:
                    if item.kind == "delta":
                        assert item.delta is not None
                        title, cursor = item.delta, item.cursor
                        break
        finally:
            pause.release()
        assert title == "별자리" and cursor is not None
        print(f"첫 화면 · {title}")

        # 저장한 본문과 커서를 함께 복원한다. 모델에 입력을 다시 보내지 않는다.
        rest = agui.subscribe_run_text(rt, thread, run.run_id, by=reader, after=cursor)
        status = None
        async with aclosing(rest):
            async for item in rest:
                if item.kind == "delta":
                    assert item.delta is not None
                    title += item.delta
                elif item.kind == "finished":
                    status = item.status
        assert status == "succeeded"
        assert title == "별자리 관측 안내서"
        assert len(model.requests) == 2
        print(f"복원된 제목 · {title}")
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
