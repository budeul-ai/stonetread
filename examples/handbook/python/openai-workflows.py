"""gpt-6-luna로 승인, 실행 중 입력, 에이전트 간 전달을 각각 실행한다."""
import argparse
import asyncio
import json
from uuid import uuid4

from stonetread import agui
from stonetread import Agent, Answer, MemoryStore, Message, ModelParams, Runtime, ToolContext, openai, tool, tools


USER = "user:demo"
MODEL = "openai:gpt-6-luna"


def agent(name, instructions, tool_list=()):
    return Agent(
        name, model=MODEL, instructions=instructions, tools=list(tool_list),
        params=ModelParams(max_tokens=512, extra={"reasoning_effort": "none"}),
        max_steps=5,
    )


def checked(result, expected="succeeded"):
    if result.error:
        raise result.error
    assert result.outcome == expected, (result.outcome, result.text)
    return result


@tool(approval=True)
def send_mail(ctx: ToolContext, to: str, subject: str) -> str:
    """데모 발송함에 메일을 접수하고 접수번호를 반환한다."""
    receipt = f"MAIL-{uuid4().hex[:8].upper()}"
    ctx.data["outbox"].append((to, subject, receipt, ctx.tool_call_id, ctx.approved_by))
    return f"메일 접수 완료. 접수번호 {receipt}"


async def approval():
    outbox = []
    mailer = agent(
        "mailer", "새 메일 발송 요청만 send_mail로 접수한다. 도구가 접수번호를 반환하면 발송은 완료된 것이다. "
        "그 뒤의 접수번호 조회에는 기존 도구 결과에서 번호를 읽어 텍스트로 답한다. 같은 메일을 다시 접수하지 않는다.",
        [send_mail],
    )
    thread = "mail"
    async with Runtime(store=MemoryStore(), model_providers=[openai()], agents=[mailer],
                       data={"outbox": outbox}) as runtime:
        first = await runtime.run(thread, "mailer", messages=[
            Message.user("demo@example.test에 제목이 '회의 취소'인 메일을 접수해 줘.", author=USER)
        ])
        paused = checked(await first.wait(), "interrupted")
        [question] = paused.interrupts
        before_approval = len(outbox)
        assert question.kind == "approval" and question.tool == "send_mail" and before_approval == 0

        waiting = await runtime.run(thread, "mailer", messages=[
            Message.user("처리가 끝나면 접수번호를 알려 줘.", author=USER)
        ])
        queued_status = await waiting.current_status()
        assert queued_status == "queued"
        resumed = await runtime.answer(thread, [Answer.approve(question.id)], by=USER)
        assert resumed.run_id == waiting.run_id and resumed.run_id != first.run_id
        result = checked(await resumed.wait())
        [(to, subject, receipt, call_id, approved_by)] = outbox
        assert (to, subject) == ("demo@example.test", "회의 취소")
        assert call_id == question.tool_call_id and approved_by == USER and receipt in result.text
        return dict(first_run=first.run_id, first_outcome=paused.outcome, question=question.id,
                    before_approval=before_approval, queued_run=waiting.run_id, queued_status=queued_status,
                    resumed_run=resumed.run_id, deliveries=len(outbox), approved_by=approved_by,
                    receipt=receipt, outcome=result.outcome, answer=result.text)


@tool
async def build(ctx: ToolContext) -> str:
    """빌드를 시작하고 준비가 끝나면 빌드 결과를 반환한다."""
    ctx.data["started"].set()
    await ctx.data["release"].wait()
    return "빌드 성공"


@tool
def deploy(ctx: ToolContext, environment: str, change_code: str) -> str:
    """사용자가 선택한 환경과 변경 코드로 데모 배포 기록을 남긴다."""
    ctx.data["deployments"].append((environment, change_code))
    return f"{environment} 배포 기록 완료: {change_code}"


async def midrun():
    started, release = asyncio.Event(), asyncio.Event()
    deployments = []
    deployer = agent(
        "deployer", "먼저 ask_user로 배포 환경과 변경 코드를 물어본다. 다음 단계에서 즉시 build를 호출한다. "
        "빌드가 끝나면 사용자가 답한 환경과 코드로 deploy를 한 번 호출한다. 결과를 한국어로 보고하며 코드를 그대로 적는다.",
        [tools.ask_user(wait=False), build, deploy],
    )
    thread = "release"
    async with Runtime(store=MemoryStore(), model_providers=[openai()], agents=[deployer],
                       data={"started": started, "release": release, "deployments": deployments}) as runtime:
        run = await runtime.run(thread, "deployer", messages=[
            Message.user("릴리스를 준비해 줘. 빌드 중에 배포 환경과 변경 코드를 알려 줄게.", author=USER)
        ])
        try:
            async with asyncio.timeout(45):
                while not started.is_set():
                    if await run.current_status() not in ("queued", "running"):
                        checked(await run.wait())
                        raise RuntimeError("빌드 도구를 호출하기 전에 실행이 끝났습니다.")
                    await asyncio.sleep(0.05)
            [question] = (await agui.snapshot(runtime, thread))["pendingQuestions"]
            status_at_input = await run.current_status()
            assert status_at_input == "running" and not deployments
            code = f"CHG-{uuid4().hex[:8].upper()}"
            reply = Answer.reply(question["id"], f"환경은 staging, 변경 코드는 {code}입니다.")
            reader = await runtime.answer(thread, [reply], by=USER)
            assert reader.run_id == run.run_id
        finally:
            release.set()
        result = checked(await run.wait())
        assert deployments == [("staging", code)] and code in result.text
        assert not (await agui.snapshot(runtime, thread))["pendingQuestions"]
        return dict(run=run.run_id, question=question["id"], status_at_input=status_at_input,
                    reader_run=reader.run_id, change_code=code, deployments=deployments,
                    outcome=result.outcome, answer=result.text)


async def handoff():
    notice = f"NOTICE-{uuid4().hex[:8].upper()}"
    writer = agent("writer", f"공지 작성자다. 초안에 작성 관리번호 {notice}를 그대로 포함하고 공지를 한 문장으로 작성한다.")
    reviewer = agent("reviewer", "바로 앞 작성자의 공지 초안을 검토한다. 초안에서 관리번호를 그대로 인용하고, 취소 일시가 명확한지 한 문장으로 평가한다.")
    thread = "notice"
    async with Runtime(store=MemoryStore(), model_providers=[openai()], agents=[writer, reviewer]) as runtime:
        draft = await runtime.run(thread, "writer", messages=[
            Message.user("12월 3일 오후 2시 팀 회의를 취소한다는 공지를 써 줘.", author=USER)
        ])
        review = await runtime.run(thread, "reviewer", requested_by=USER, starts_after=draft.run_id)
        written = checked(await draft.wait())
        reviewed = checked(await review.wait())
        assert draft.run_id != review.run_id and notice in written.text and notice in reviewed.text
        messages = [m for m in await runtime.stored_messages(thread) if m.role == "assistant"]
        assert [m.run_id for m in messages] == [draft.run_id, review.run_id]
        return dict(writer_run=draft.run_id, reviewer_run=review.run_id, starts_after=draft.run_id,
                    notice=notice, draft=written.text, review=reviewed.text, outcome=reviewed.outcome)


SCENARIOS = {"approval": approval, "midrun": midrun, "handoff": handoff}

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scenario", choices=SCENARIOS)
    scenario = parser.parse_args().scenario
    print(json.dumps(asyncio.run(SCENARIOS[scenario]()), ensure_ascii=False, indent=2))
