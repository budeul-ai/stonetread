# 회의실 예약

민아가 회의실을 신청하면 agent가 시설 담당자 준에게 승인을 요청한다. 준이 승인한 뒤 `reserve_room` 도구가 예약을 확정한다. 브라우저에서 신청자와 담당자 계정을 바꾸며 스킬 활성화, 권한 검사, 확정 결과를 확인할 수 있다. [스킬과 도구 노출](../components/skills.mdx) · [승인 처리](../components/permissions.mdx)

## 예약 도구와 전체 프로젝트

`reserve_room`은 담당자가 승인한 뒤 실행된다. 같은 도구 호출이 재시도되면 예약과 함께 저장한 `tool_call_id`로 기존 결과를 찾는다.

```python
@tool(approval=True, idempotent=True)
async def reserve_room(ctx: ToolContext) -> str:
    """이 요청의 회의실을 한 시간 예약합니다."""
    office: Office = ctx.data["office"]
    thread = ctx.thread_id
    if thread is None:
        raise ToolError("회의실 예약을 확정하려면 신청 대화가 필요합니다.")
    return office.reserve(thread, ctx.tool_call_id)
```

[전체 코드](../../examples/room-booking/app.py)

화면, 앱 소스, 테스트와 의존성 잠금 파일은 [전체 프로젝트 ZIP](/downloads/room-booking.zip)에 들어 있다. 저장소에는 같은 프로젝트가 `examples/room-booking`에 있다. 별도 사본을 실행하려면 압축을 푼 폴더를 같은 저장소의 `examples/` 바로 아래 다른 이름으로 두고 그 폴더에서 실행한다.

## 실행

이 저장소의 체크아웃, Rust 툴체인, uv, CPython 3.14 이상이 필요하다. 첫 설치 때 로컬 `stonetread-py` 소스를 wheel로 빌드한다.

```sh
cd examples/room-booking
uv sync --locked --python 3.14
uv run --no-sync uvicorn app:app --host 127.0.0.1 --port 8765
```

Free-threaded CPython으로 실행하려면 설치 명령에 `uv sync --locked --python 3.14t`를 사용한다.

[예약 화면](http://127.0.0.1:8765/)을 열고 아래 순서로 사용한다. 엔드포인트를 직접 호출하려면 [HTTP API](http://127.0.0.1:8765/docs)를 연다.

1. **민아 · 신청자**로 회의실과 날짜, 시간을 고른 다음 **1시간 예약 신청**을 누른다. 실행 기록에 `read_skill`과 `reserve_room` 호출이 나타나고 현재 요청은 **승인 대기**가 된다.
2. 같은 계정에서 **승인**을 누르면 HTTP 403과 함께 답할 권한이 없다는 메시지가 보인다. 질문은 계속 열린 상태다.
3. **준 · 시설 담당자**로 바꿔 **승인**을 누르면 **예약 확정**이 된다. 다른 시간으로 다시 신청하고 **거절**을 누르면 예약이 생기지 않는다.
4. 확정된 시간대를 다른 요청으로 다시 신청하고 승인하면 도구가 일정 충돌을 반환한다. 처음 확정된 예약이 유지된다.

기본 실행은 API 키가 필요 없다. 하나의 `ScriptedProvider`가 요청별 대본을 보관한다. 모델은 `read_skill`로 `booking` 스킬의 본문을 읽고, 다음 요청에서 제공된 `reserve_room`을 호출한다. 담당자가 답하면 이어진 run이 승인 또는 거절을 처리한다. 확정된 예약은 도구가 기록한다. 실제 모델 응답을 보려면 `QWEN_API_KEY`에 키를, `ROOM_BOOKING_MODEL`에 계정에서 사용할 모델 이름을 설정하고 서버를 다시 시작한다.

## 코드 따라가기

| 위치 | 맡은 일 |
| --- | --- |
| [app.py](../../examples/room-booking/app.py)의 `lifespan` | FastAPI 앱의 수명 동안 Runtime을 한 개 유지한다. agent resolver가 thread별 대본을 사용하는 agent를 만들고, `Agent(toolsets=[booking], ...)`으로 `SkillToolset`을 붙인다. |
| `POST /requests/{request_id}` | 신청 내용을 AG-UI 사용자 메시지로 바꾸고 `await agui.respond(runtime, ..., by=user)`로 접수한다. 열린 구독의 `as_sse()`를 HTTP 응답에 전달한다. |
| `GET /requests/{request_id}` | `agui.snapshot(runtime, thread)`에서 열린 질문과 대화 이력을 읽고 실제 예약 상태를 함께 반환한다. 페이지를 새로 열면 URL에 있는 요청 ID로 다시 조회한다. |
| `POST /requests/{request_id}/decision` | `Answer.approve` 또는 `Answer.reject`를 `runtime.answer(..., by=user)`로 전달한다. `may_answer`가 시설 담당자인지 확인한다. 후속 run이 끝나면 결과를 반환한다. |
| `reserve_room`과 `Office.reserve` | `@tool(approval=True, idempotent=True)`가 적용된 도구다. `ctx.thread_id`로 신청 내용을 읽고 `ctx.tool_call_id`를 예약과 함께 보관해 같은 도구 호출의 재시도를 처리한다. |

같은 요청 ID와 동일한 본문을 재전송하면 같은 메시지 ID를 사용해 새 run을 추가하지 않는다. 같은 요청 ID에 내용이 다르면 409다. 같은 시간대의 다른 신청을 승인하면 도구가 일정 충돌을 반환한다.

로컬 데모는 팀 하나와 고정 계정 두 개를 제공한다. 화면에서 사용하는 Bearer 토큰은 `demo-member`와 `demo-approver`다. 업무 데이터와 `MemoryStore` 모두 한 프로세스에 있으며 서버를 재시작하면 초기화된다. 포트 8765가 사용 중이면 실행 명령의 포트를 바꾸고 그 주소를 연다.

## 확인

```sh
uv run --no-sync pytest -q
```

[test_app.py](../../examples/room-booking/test_app.py)는 실제 Runtime을 FastAPI의 수명 주기로 열고 SSE 응답, 스킬을 읽은 뒤 예약 도구가 제공되는 시점, 신청자 승인 거부, 담당자 승인·거절, 같은 요청의 재전송, 예약 충돌을 검증한다.
