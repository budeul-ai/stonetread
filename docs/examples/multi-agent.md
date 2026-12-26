# 여러 Agent가 있는 thread

지영이 “@검색봇 @정리봇 지난주 회의록을 찾아 정리해 줘”라고 쓴다. 검색봇은 게시 승인을 받고, 정리봇은 그 결과를 읽은 뒤 추가 검색을 요청한다. 모델 대본은 Agent마다 따로 주고, 각 Agent가 실제로 받은 메시지와 run 상태를 확인한다. [Runtime & Run](../components/runtime.mdx)

## 누가 답하는가

`responders`에는 새 메시지 본문, 사람 수, Agent 키·표시 이름·활성 상태가 들어간다. 한 사람과 한 Agent의 대화에서는 활성 Agent가 답한다. 여럿이 참여하면 본문에 등장한 활성 Agent를 호명 순으로 돌려준다. 예제의 `MEMBERS`에는 `search`(검색봇)와 `summary`(정리봇)가 있고, 두 명이 참여한 대화를 사용한다. [Agent Navigator 호명 정책](../reference/agent-navigator.md)

**Rust**

```rust
let mut called: Vec<_> = agents
    .iter()
    .filter(|(_, _, active)| *active)
    .filter_map(|(key, name, _)| text.find(&format!("@{name}")).map(|at| (at, *key)))
    .collect();
called.sort_by_key(|(at, _)| *at);
called.into_iter().map(|(_, key)| key).collect()
```

[전체 코드](../../examples/handbook/src/bin/app-mentions.rs)

**Python**

```python
def responders(text, users, agents):
    if not text:
        return []
    live = [(key, name) for key, name, active in agents if active]
    if users == 1 and len(agents) == 1:
        return [key for key, _ in live]
    called = [(text.index(f"@{name}"), key) for key, name in live if f"@{name}" in text]
    return [key for _, key in sorted(called)]
```

[전체 코드](../../examples/handbook/python/app-mentions.py)

## 한 메시지가 둘을 부를 때

앱이 대화에 지영의 메시지를 한 번 추가한다. 그런 다음 같은 대화에서 검색봇의 run을 예약하고, 정리봇에는 검색봇 run의 ID를 `starts_after`로 준다. 검색봇이 게시 승인을 기다리는 동안 정리봇의 모델 요청 수는 0이다. `starts_after`는 대기가 풀렸는지만 본다. 검색이 실패하거나 개별 취소돼도 정리봇이 시작할 수 있다. [성공한 경우에만 요약하기](../design/multi-agent.md)

**Rust**

```rust
let me = Author::new("user:jiyoung").name("지영");
let text = "@검색봇 @정리봇 지난주 회의록을 찾아 정리해 줘";
runtime
    .append(&thread, [Message::user(text).author(me.clone())])
    .await?;
let called = responders(text, 2, &MEMBERS);
assert_eq!(called, ["search", "summary"]);
```

[전체 코드](../../examples/handbook/src/bin/app-mentions.rs)

**Python**

```python
thread = "minutes"
me = Author("user:jiyoung", name="지영")
text = "@검색봇 @정리봇 지난주 회의록을 찾아 정리해 줘"
await runtime.append(thread, [Message.user(text, author=me)])
called = responders(text, 2, MEMBERS)
assert called == ["search", "summary"]
search = await runtime.run(thread, called[0], requested_by=me)
summary = await runtime.run(thread, called[1], requested_by=me, starts_after=search.run_id)
```

[전체 코드](../../examples/handbook/python/app-mentions.py)

검색봇이 승인을 받고 “회의록을 게시했습니다.”라고 답하면 정리봇이 시작한다. 전체 코드는 정리봇이 받은 모델 요청에서 다음 문자열을 확인한다.

```text
[검색봇] 회의록을 게시했습니다.
```

대화에 저장되는 글쓴이의 식별자는 사람에게는 `user:jiyoung`, 검색봇에게는 `search`다. `Author.name`과 Agent의 `name`은 다른 참여자의 말을 모델에 보낼 때 표시 이름으로 쓰인다. [AG-UI 서버에서 호명 처리하기](server.md#agent가-여럿인-서버)

## 돌고 있는 Agent를 다시 부를 때

이번 프로그램은 검색 도구를 호출하는 모델을 `Pause`로 잠시 멈춘다. 검색 중에 지영이 “PDF만”을 보내고, 민수는 “작년 것도”와 “11월은 빼고”를 보낸다. 같은 요청자가 같은 Agent를 다시 부른 경우와 서로 다른 요청자가 부른 경우를 핸들 ID로 비교한다.

**Rust**

```rust
let more = runtime.run(request("jiyoung", "PDF만")).await?;
let waiting = runtime.run(request("minsu", "작년 것도")).await?;
let again = runtime.run(request("minsu", "11월은 빼고")).await?;
assert_eq!(waiting.run_id, again.run_id);
assert_ne!(more.run_id, waiting.run_id);
pause.release();
```

[전체 코드](../../examples/handbook/src/bin/app-request-queue.rs)

**Python**

```python
more = await request("jiyoung", "PDF만")
waiting = await request("minsu", "작년 것도")
again = await request("minsu", "11월은 빼고")
assert waiting.run_id == again.run_id
assert more.run_id != waiting.run_id
```

[전체 코드](../../examples/handbook/python/app-request-queue.py)

| 요청 | 실제로 처리하는 run | 확인하는 값 |
| --- | --- | --- |
| 지영의 “PDF만” | 실행 중인 지영의 검색 run이 다음 단계에서 메시지를 읽음 | `first.wait()`와 `more.wait()`의 최종 텍스트가 같고, 두 번째 모델 요청에 “PDF만”이 있음 |
| 민수의 “작년 것도” | 민수의 권한으로 대기하다가 나중에 실행 | `waiting`의 ID가 지영의 `more`와 다름 |
| 민수의 “11월은 빼고” | 이미 대기 중인 민수의 run이 추가 입력을 받음 | `waiting`과 `again`의 run ID가 같음 |

검색봇이 마지막 답을 쓰는 중이면 새 입력을 읽을 모델 단계가 남지 않을 수 있다. `starts_after`나 선택한 Skill을 가진 요청도 별도로 대기할 수 있다. [실행 중 입력과 병합 규칙](../design/scheduling.md)

## 인스턴스가 인스턴스를 부를 때

정리봇의 답은 “세 줄로 정리했습니다. @검색봇 11월 자료도 찾아 주세요.”다. 완료 observer는 성공한 정리봇의 답에 검색봇 호명이 있는지 확인하고, 원래 요청자 지영으로 검색 run을 시작한다. 이 예제는 한 방향의 인계만 허용한다.

**Rust**

```rust
if run.agent.as_str() == "summary"
    && run.outcome == Outcome::Succeeded
    && run.text().contains("@검색봇")
    && let Some(thread) = run.scope.conversation_id()
{
    let mut request =
        RunRequest::new(thread, "search").run_id(format!("{}-search", run.run_id));
    if let Some(who) = &run.requested_by {
        request = request.requested_by(who.clone());
    }
    runtime.run(request).await?;
}
```

[전체 코드](../../examples/handbook/src/bin/app-mentions.rs)

**Python**

```python
if (
    run.thread_id
    and run.agent == "summary"
    and run.outcome == "succeeded"
    and "@검색봇" in run.text
):
    await runtime.run(
        run.thread_id, "search", requested_by=run.requested_by, run_id=f"{run.run_id}-search"
    )
```

[전체 코드](../../examples/handbook/python/app-mentions.py)

후속 run의 ID는 정리봇 run의 ID에 `-search`를 붙여 만든다. 같은 완료 알림이 다시 와도 이미 만들어진 run을 가리킨다. 전체 코드는 `observers_delivered`로 인계 알림을 기다린 뒤 이 ID로 핸들을 찾아 “11월 자료도 찾았습니다.”를 출력한다. 양방향 인계를 지원하는 앱은 마지막 사용자 메시지 이후의 인계 횟수나 허용 경로를 직접 관리할 수 있다.

## 승인이 끼어들 때

검색봇은 승인이 필요한 서버 도구 `publish`를 호출한다. 도구가 반환할 결과를 정리봇이 읽어야 하므로 정리봇의 run을 검색봇에 종속시킨다.

**Rust**

```rust
let search = runtime
    .run(RunRequest::new(&thread, called[0]).requested_by(me.clone()))
    .await?;
let summary = runtime
    .run(
        RunRequest::new(&thread, called[1])
            .requested_by(me.clone())
            .starts_after(&search.run_id),
    )
    .await?;
```

[전체 코드](../../examples/handbook/src/bin/app-mentions.rs)

**Python**

```python
search = await runtime.run(thread, called[0], requested_by=me)
summary = await runtime.run(thread, called[1], requested_by=me, starts_after=search.run_id)
[ask] = (await search.wait()).interrupts
assert not model.requests_for("summary")
resumed = await runtime.answer(thread, [Answer.approve(ask.id)], by=me)
await resumed.wait()
```

[전체 코드](../../examples/handbook/python/app-mentions.py)

열린 승인은 기본적으로 해당 Agent를 기다리게 한다. 여기서는 명시한 선행 조건 때문에 정리봇도 기다린다. 지영이 승인하면 검색봇의 이어지는 run이 먼저 도구를 실행하고 답을 남긴다. 정리봇의 첫 모델 요청에 검색봇의 답이 들어간다. [도구 승인과 이어가기](tools.md#승인에서-멈추고-이어-가기)

## 멈추기

검색 대기열 예제는 추가 검색을 시작해 모델을 다시 멈추고, 민수의 run을 줄에 세운다. 대화 전체를 중지하면 실행 중이던 run과 대기 중이던 run의 두 핸들 모두 `cancelled`로 끝난다.

**Rust**

```rust
let queued = runtime.run(request("minsu", "내 요청도")).await?;
runtime.cancel_thread(&thread).await?;
stopping.release();
assert_eq!(running.wait().await?.outcome, Outcome::Cancelled);
```

[전체 코드](../../examples/handbook/src/bin/app-request-queue.rs)

**Python**

```python
try:
    await asyncio.wait_for(stopping.entered(), 5)
    queued = await request("minsu", "내 요청도")
    await runtime.cancel_thread("minutes")
finally:
    stopping.release()
assert (await running.wait()).outcome == "cancelled"
assert (await queued.wait()).outcome == "cancelled"
```

[전체 코드](../../examples/handbook/python/app-request-queue.py)

이미 저장한 메시지와 완료된 run은 조회할 수 있다. 답을 쓰다 중지된 경우에는 저장한 부분에 `metadata.stonetread.incomplete`가 붙을 수 있다. 하나의 run만 취소하려면 Rust는 `runtime.cancel(&handle.run_ref())`, Python은 `runtime.cancel(handle)`을 호출한다.

## 조류 도감의 인쇄 전 검토 {#proof-desk}

편집부가 조류 도감 8쪽에 실릴 사진과 설명을 검토한다. 교정자는 새 이름이 두 줄로 갈라지지 않는지 확인한다. 도판 담당자는 같은 쪽의 사진이 인쇄 기준인 300 dpi를 충족하는지 확인한다. 두 검토를 동시에 시작하고, 통과한 경우에만 편집장이 한 건의 인쇄 의견을 편집부 대화에 공개한다.

**Rust**

```rust
let graph = TaskGraph::new([
    TaskNode::new("copy"),
    TaskNode::new("art"),
    TaskNode::new("editor").after(["copy", "art"]),
])?;
let plan = |c, a, e| graph.plan([("copy", c), ("art", a), ("editor", e)], 2);
let pending = TaskObservation::pending;
let initial = plan(pending(), pending(), pending())?;
```

[전체 코드](../../examples/handbook/src/bin/app-proof-desk.rs)

앱을 따로 복사할 때는 [조판 모듈](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/app-proof-desk/typesetter.rs)도 `app-proof-desk/typesetter.rs`에 둔다. 모델 응답은 `ScriptedProvider`, 도판 보관함은 `ScriptedToolset`으로 재현한다. 외부 계정이나 API 키가 필요 없다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin app-proof-desk
cargo test --locked --manifest-path examples/handbook/Cargo.toml --bin app-proof-desk
```

| 단계 | 실행하면서 확인하는 내용 |
| --- | --- |
| 조판 인계 | 첫 워커가 후속 작업을 등록한 직후 중단된다. 가상 시계를 앞으로 옮겨 실행권이 만료되면 다음 워커가 같은 조판 작업을 이어받는다. 성공한 시도의 교정지 한 장만 보관한다. |
| 교정 재개 | `TaskEvent`로 교정지 번호를 보내면 `input_receipt`가 대기 중인 입력과 재개된 실행을 연결한다. 같은 이벤트를 다시 보내도 한 번만 반영되고 같은 키에 다른 번호를 보내면 거절된다. 마감 전에 도착했지만 처리되지 못한 통지는 `ClosedUnused`로 남는다. |
| 판본별 열람 | 편집부가 도판의 판본으로 `RememberOffer::for_resource`를 만든다. 편집자가 이 대화에서 2분간 허용한 같은 판본을 `reuse_resource_grants(true)`로 다시 읽는다. 편집자나 판본이 바뀌거나 권한이 철회·만료되면 자동 조회할 수 없다. |
| 인쇄 판단 | `tool_outcomes`에서 교정지 조회와 도판 조회의 실제 도구 모음, `ToolEffect`, 성공 여부를 확인한다. 앱이 판정한 해상도와 함께 `TaskObservation::usable`로 넘긴다. `TaskGraph`가 제안한 후속 단계에 따라 앱이 종합 작업을 시작하거나 건너뛴다. |

실행 예제에서 360 dpi 도판은 인쇄 의견이 한 건 남고 150 dpi 도판은 보류된다. 테스트는 경계값 300 dpi와 299 dpi도 검증한다. 최종 의견을 두 번 공개해도 같은 메시지 ID를 받는다.

예제의 `MemoryStore`와 `MemoryJobs`는 프로세스 안에서 저장소를 공유한다. 실제 서비스는 프로세스 종료 후에도 복구할 수 있도록 별도 저장소에 계획과 접수 ID를 보관한다. 외부 인쇄 요청처럼 재실행될 수 있는 동작에는 수신처에서도 `JobContext::id`로 중복을 확인해야 한다.

## 실행 순서와 권한 확인

- 사람이 보낸 메시지의 글쓴이를 지정하고, 메시지 없이 인계하는 후속 run에는 `requested_by`를 명시한다.
- 다른 Agent의 결과가 필요하면 `starts_after`에 선행 run ID를 준다. 앱의 호명 순서와 저장된 의존성이 모델 호출 순서를 정한다.
- 현재 run의 `wait()`는 그 실행의 결과를 반환한다. observer가 시작할 후속 run까지 읽으려면 완료 알림의 전달과 그 후속 run의 핸들을 함께 확인한다.
