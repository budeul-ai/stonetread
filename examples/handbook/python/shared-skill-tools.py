"""조회와 예약 스킬이 한 캘린더 연결을 공유한다. 모델과 캘린더 응답은 고정한다."""

import asyncio

from stonetread import Agent, Answer, MemoryStore, Message, PermissionDecision, Runtime, Skill, tool
from stonetread.testing import Call, ScriptedProvider, ScriptedToolset, Text


@tool(idempotent=True)
def room_code(name: str) -> str:
    """회의실 이름으로 코드를 찾는다."""
    return {"소나무": "R-17"}[name]


async def main() -> None:
    calendar = ScriptedToolset(
        "calendar",
        tools={"next_slot": "다음 빈 시간 조회", "book_slot": "회의실 예약"},
        results={"next_slot": "14:30–15:00", "book_slot": "예약 완료"},
        gate=lambda tool, _arguments, ctx: (
            PermissionDecision.open() if tool.name == "next_slot"
            else PermissionDecision.approval("회의실을 예약할까요?")
        ),
    )
    lookup = Skill("room-check", "회의실 빈 시간 조회", "회의실 코드로 다음 빈 시간을 조회한다.",
                   tool_refs=["room_code", "calendar__next_slot"])
    booking = Skill("room-book", "회의실 예약", "빈 시간을 확인한 뒤 예약한다.",
                    tool_refs=[*lookup.tool_refs, "calendar__book_slot"])
    office = Agent("office", model="scripted", skills=[lookup, booking],
                   tools=[room_code], toolsets=[calendar], skill_only=["room_code", "calendar"])

    model = ScriptedProvider([
        Call("read_skill", {"name": "room-check"}),
        Call("room_code", {"name": "소나무"}),
        Call("calendar__next_slot", {"code": "R-17"}),
        Text("14:30–15:00"),
        Call("calendar__book_slot", {"code": "R-17", "time": "14:30"}),
        Text("예약 완료"),
    ])
    async with Runtime(store=MemoryStore(), agents=[office], model_providers=[model]) as runtime:
        lookup_run = await runtime.run("lookup", "office", messages=[Message.user("소나무 회의실의 빈 시간은?")])
        assert (await lookup_run.wait()).text == "14:30–15:00"
        booking_run = await runtime.run(
            "booking", "office", skills=["room-book"], requested_by="user:demo",
            messages=[Message.user("R-17 회의실을 14:30에 예약해 줘.", author="user:demo")],
        )
        [approval] = (await booking_run.wait()).interrupts
        assert [call.tool for call in calendar.calls] == ["next_slot"]
        resumed = await booking_run.answer([Answer.approve(approval.id)], by="user:demo")
        assert (await resumed.wait()).text == "예약 완료"
        assert [call.tool for call in calendar.calls] == ["next_slot", "book_slot"]

    assert all("read_skill_file" not in request.tool_names for request in model.requests)
    for label, request in (("선택 전", model.requests[0]), ("조회", model.requests[1]), ("예약", model.requests[4])):
        print(f"{label}: {sorted(set(request.tool_names) - {'read_skill'})}")
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
