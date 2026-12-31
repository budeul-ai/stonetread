"""두 질문을 나란히 처리하고, 공개한 최종 답을 세 번째 질문에서 확인한다."""
import asyncio

from stonetread import Agent, Collaboration, MemoryStore, Message, Runtime, WorkerSettings
from stonetread.testing import Pause, Reply, ScriptedProvider, Text


async def main() -> None:
    thread, owner = "meeting", "user:sam"
    pine = Message.user("소나무실 정원은?", author=owner, id="pine")
    maple = Message.user("단풍실 정원은?", author=owner, id="maple")
    pause = Pause()
    model = ScriptedProvider([
        Reply.text("기본 정원은 10명입니다.").pause_after(0, pause),
        Text("단풍실은 12명입니다."),
        Text("소나무실은 장비 자리를 빼면 8명입니다."),
        Text("9명은 단풍실에 들어갈 수 있습니다."),
    ])
    agent = Agent("office", model="scripted", collaboration=Collaboration())
    async with asyncio.timeout(15), Runtime(
        store=MemoryStore(), agents=[agent], model_providers=[model], worker=WorkerSettings(max_concurrent_runs=2),
    ) as rt:
        await rt.append(thread, [Message.user("팀 회의 준비", author=owner)])
        a = await rt.start_task(
            thread, "office", pine, by=owner, inherit_context=True, publish_result=True,
        )
        try:
            await pause.entered()
            # B에는 단풍실 질문만 보낸다. 앞 대화와 자동 공개는 기본으로 꺼져 있다.
            b = await rt.start_task(thread, "office", maple, by=owner)
            # B의 답은 검토 후 공유한다. 그동안 A에만 추가 지시를 보낸다.
            review = await b.wait()
            if review.status != "completed" or review.result != "단풍실은 12명입니다.":
                raise RuntimeError("단풍실 정원을 확인할 수 없습니다.")
            assert all("팀 회의 준비" not in m.text for m in model.requests[1].messages)
            assert all(m.text != review.result for m in await rt.stored_messages(thread))
            await b.publish_result(by=owner)
            await a.steer("장비 두 자리 제외", by=owner, message_id="equipment")
        finally:
            pause.release()

        question = Message.user("9명이 들어갈 수 있는 방은?", author=owner, id="choose")
        run = await rt.run(
            thread, "office", messages=[question], run_id="choose-room", wait_for=[a, b],
        )
        result = await run.wait()
        assert result.outcome == "succeeded", result.error
        first, second = await rt.wait_tasks(thread, [a, b], by=owner)
        assert first.instance_id != second.instance_id
        assert [first.id, second.id] == [a.id, b.id]
        a_runs = len((await a.usage(by=owner)).run_ids)
        b_runs = len((await b.usage(by=owner)).run_ids)
        assert (a_runs, b_runs) == (2, 1)
        assert "팀 회의 준비" in model.requests[0].messages[0].text
        assert any("장비 두 자리 제외" in m.text for m in model.requests[2].messages)
        history = [m.text for m in model.requests[-1].messages]
        # 모델 입력에만 원래 질문자를 표시한다. 공개 순서는 B, A다.
        assert history[-3:-1] == [
            f"(reply to [{owner}]) {task.result}" for task in (second, first)
        ]
        assert not any("10명" in text or "장비 두 자리 제외" in text for text in history)
        print(f"Task A (소나무실) · Run {a_runs}개")
        print(f"Task B (단풍실) · Run {b_runs}개")
        print(f"대화 Run C · {result.text}")
        report = await rt.thread_usage(thread, by=owner)
        print(f"전체 · Task {len(report.tasks)}개, Run {len(report.runs)}개")
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
