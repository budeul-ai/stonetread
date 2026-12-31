# 독립 작업과 Agent 간 통신

사용자가 주간보고를 맡기고 바로 오늘 일정을 물었다. 주간보고를 만드는 Agent는 메일 담당과 메신저 담당에게 자료를 맡긴 뒤 목차를 작성한다. 같은 사용자가 보낸 일정 질문은 별도로 답할 수 있다. 사용자가 보고서에 “출시 관련 내용만”을 덧붙이면 보고서 작업만 새 지시를 읽는다.

## 어떤 API를 쓸까?

[Task와 Run을 구분하는 기준](task-and-run.md)에서 같은 Agent에게 두 일을 맡기고, 한쪽에만 추가 지시를 보낸 뒤 두 결과를 다음 대화에 전달하는 예제를 볼 수 있다.

| 하고 싶은 일 | API | 대기 범위 |
| --- | --- | --- |
| 한 대화의 다음 답변 받기 | `run`, `respond`, `accept_message` | [같은 Agent·요청자의 입력을 병합할 수 있다](scheduling.md). |
| 여러 결과를 모은 뒤 답변하기 | [`delegate_task`](subagents.md) | 부모 Agent가 같은 단계의 모든 위임을 기다린다. |
| 독립 루트 사이의 선행 조건과 동시 실행 한도 계산 | [`TaskGraph`](task-and-run.md#task-graph) | 앱이 전달한 각 루트의 최신 상태로 다음 시작과 중단을 판단한다. |
| 검색 성공 후 요약하기 | [`dispatch`](multi-agent.md) | 앱이 정의한 단계 순서와 승인 조건을 지킨다. |
| 같은 대화 안에서 다른 일도 계속하기 | `start_task`와 `Collaboration` | 서로 다른 Task를 병행한다. 자식이나 승인자의 답을 기다리는 동안 실행 자리를 반환한다. |

`Collaboration`은 등록된 Agent를 독립 작업의 리더로 사용할 수 있게 한다. 앱은 첫 요청에 대해 `start_task`를 호출한다. 일반 `run`과 `dispatch`의 동작은 유지되며, 그 단계 안에서 맡긴 `delegate_task`는 계속 결과를 기다린다. 독립 작업은 별도의 핸들과 완료 조건을 갖는다.

## 일반 대화에서 팀 시작하기

일반 대화에서 `delegate_task`와 독립 조사 중 하나를 모델이 고르게 하려면 대화 Agent에 `background_agent`를 지정한다. 지시문에는 바로 결과를 써야 하는 일과 별도 팀으로 진행할 일의 기준을 적는다. 고정 설정에서는 `Collaboration`을 켠 등록 리더를 사용한다. 같은 Agent 키를 두 역할에 쓸 수도 있다.

```rust
let chat = Agent::builder("chat")
    .model("scripted:chat")
    .background_agent("research")
    .subagent(Subagent::new("calendar").description("일정 확인"))
    .build()?;
let research = Agent::builder("research")
    .model("scripted:research")
    .collaboration(Collaboration::new().peer_messaging(true).shared_tasks(true))
    .subagent(Subagent::new("reader").description("자료 조사"))
    .build()?;
```

일반 대화 안에서 모델이 `start_task(instruction)`를 부르면 저장을 마친 뒤 작업 ID를 받는다. 이후 대화는 그대로 계속된다. `list_tasks()`는 이 대화에서 같은 요청자와 지정한 리더에 속한 작업의 주소와 상태를 최대 64개까지 보여준다. `steer_task(task_id, message)`와 `cancel_task(task_id)`로 대상을 지정한다. 호출을 재시도할 때 실행 ID와 도구 호출 ID로 같은 작업과 추가 지시를 찾는다. 대화에서 시작한 업무도 독립된 기한과 취소 범위를 갖는다.

기본적으로 요청자가 명시된 일반 대화에만 이 도구를 제공한다. 동기 자식, 팀 내부, dispatch 단계에는 제공하지 않는다. 대화에서 입력한 지시문과 도구 인자는 해당 대화의 다른 참여자에게도 보인다. 모델 도구로 만든 작업의 결과와 진행 보고는 비공개다. 앱은 [상속과 결과 공개 옵션](task-and-run.md)으로 공개 대화를 복사하거나 완료된 답을 명시적으로 게시할 수 있다.

### 대화 없는 실행에서 독립 작업 시작하기

공유 이력이 없는 단발 요청에도 독립 업무가 필요할 수 있다. Rust의 `Runtime::builder().allow_threadless_tasks(true)`와 `background_task_policy`를 함께 설정한다. 정책이 빠지면 구성을 거절한다. 요청자가 인증되고 `background_agent`가 설정된 경우에만 `start_task`를 제공한다. 다른 업무를 열람하거나 제어하는 도구는 제공하지 않는다. 모델이 직접 답하면 Task가 생기지 않는다.

[독립 도서 조회 예제](../../examples/handbook/src/bin/standalone-letter.rs)에서는 앱이 발신자와 `origin.request`를 대조해 수신함과 업무 범위를 정한다. `origin.source`는 비어 있다. 모델이 제안한 새 지시문을 사용자 원문으로 취급하지 않는다. 접수한 루트의 `TaskSnapshot.request_id`는 앱이 확정한 요청 키다. 직접 접수한 업무도 같은 필드에서 키를 찾을 수 있다. 자식의 값은 비어 있다. 원 대화와 업무를 연결하는 키는 사용자 권한을 부여하지 않는다.

활성 업무와 처리 중인 종료 알림에 필요한 최초 실행은 `purge_standalone`의 정리 대상에서 제외한다. 처리가 끝나고 최초 실행을 삭제하면 `origin`으로 그 실행을 다시 확인할 수 없다. 보존 기한에는 응답 재전달 기간을 포함한다.

### 요청마다 실행 권한과 대상 정하기 {#background-authorization}

등록된 고정 리더를 쓰는 대화에서는 별도 콜백이 필요 없다. 발행한 정의에서 `background_agent`를 선택하거나 실행마다 실제 리더를 결정할 때는 `background_task_policy`를 등록한다. 콜백을 등록하면 고정 리더에 대한 모델 명령도 검사한다. 사용자가 직접 시작하는 Task의 `task_lead_policy`만으로는 모델에 동적 배정 권한을 주지 않는다.

| 모델 요청 | 호스트에서 결정할 내용 |
|---|---|
| `Start` | 원 요청자와 대화, 원문, 실행 역할과 논리 리더를 검증하고 `BackgroundDecision::start(TaskRequest::new(...))`를 반환한다. 모델 지시문은 제안으로 취급한다. |
| `List` | 현재 사용자가 볼 수 있는 한 대화방을 `BackgroundDecision::Access(thread)`로 지정한다. |
| `Inspect` | 해당 요청자와 발신 대화·역할·논리 리더에 속하는 각 루트에서 실제 실행 키와 현재 열람 범위를 검증한다. 거부한 트리는 목록에서 제외한다. |
| `Steer`, `Cancel` | 저장된 루트의 실행 키와 실제 작업 ID를 검사한다. 새 지시도 허용 범위 안에 있어야 한다. 승인한 방이 원래 소유한 방과 다르면 거부한다. |

동적 실행 키는 `task_lead` 등록 또는 `task_lead_policy`를 추가로 통과해야 한다. 모델이 제출한 신원·대상·권한·기한을 그대로 복사하지 않는다. 호스트는 `TaskRequest`에 Skill, 하위 한도, 시간 제한, 질문 허용 여부를 설정할 수 있다. 문맥은 명시적으로 선택한 경우에만 상속한다. 모델이 시작하는 경로에서는 새 공개 질문 추가, 자동 결과 공개, 대화·자원 동의 재사용을 거절한다. 별도 동의를 받아야 하는 작업에는 [일반 접수](task-and-run.md)와 도구별 승인을 사용한다.

요청 키를 정할 때 `request.request_id`는 모델의 한 도구 호출을 식별한다. 도구 호출이 여러 번이어도 사용자 입력 하나당 한 루트만 허용하려면 대상 대화에서 유일한 원 입력 키를 쓴다. 최초 작업을 저장할 때 발신 Run과 호출 ID를 함께 고정한다. 같은 호출과 같은 선택은 원 작업을 돌려준다. 다른 호출이 그 키를 재사용하면 거절한다. `origin.source`가 없으면 최근 메시지를 임의로 연결하지 않는다.

SDK는 실행 리더와 문맥을 확인한 뒤 저장 직전에 같은 `Start` 정책을 다시 호출한다. 정책은 부수 효과 없이 현재 허용 상태를 확인해야 한다. 선택한 실행 키나 옵션이 달라지면 접수하지 않는다. 이후의 권한 회수는 실행 시점의 Agent 정책과 도구별 전송·승인 검사에도 적용한다.

[Rust 예제](../../examples/handbook/src/bin/background-check.rs)는 모델이 두 번 예약을 제안해도 사용자 요청대로 조회 한 건만 실행한다. [Python 예제](../../examples/handbook/python/library-origins.py)는 발신 대화가 다른 작업을 한 방에 접수하고 재시작 후 결과의 원 요청을 찾는다.

### 모델이 시작한 업무의 원 요청 찾기 {#task-origin}

모델이 대화에서 `start_task`를 호출하면 SDK가 같은 트랜잭션에 루트와 `TaskOrigin`을 기록한다. 앱이 직접 시작한 Task는 `origin`이 없다. 원 요청자의 현재 접근 권한을 두 대화에서 모두 확인한 뒤 다음 API를 사용한다.

| 찾으려는 정보 | Rust | Python |
|---|---|---|
| 원 요청이 시작한 루트 전체 | `run.launched_tasks(&room, &by).await?` | `await run.launched_tasks(room, by=by)` |
| 대기·종료된 Task와 그 자식이 속한 루트의 출처 | `task.origin(&by).await?` | `await task.origin(by=by)` |
| 호스트가 지정한 요청 키 한 건 | `runtime.task_for_request(&room, key, &by).await?` | `await runtime.task_for_request(room, key, by=by)` |

`room`은 호스트가 지정한 Task 소유 대화다. 별도 모델 대화가 있다면 `origin.run`은 모델이 실제 도구를 호출한 대화와 Run을 나타낸다. `origin.request`는 승인이 이어지기 전의 최초 요청이고, `origin.call`은 도구 호출 ID다. `launcher`는 대화 Agent, `lead`는 허용된 논리 리더다. 실행할 때 호스트가 선택한 실제 리더는 루트의 `snapshot`에서 확인한다.

- `origin.source`에는 모델 대화에서 접수한 요청자 본인의 공개 메시지 ID와 순번이 들어간다. 입력이 여러 건이거나 다른 요청이 합쳐졌다면 비워 둔다. 최근 메시지나 본문 일치로 원 요청을 추정하지 않는다.
- 표시 방에서 사용자가 이미 쓴 메시지에 연결할 때는 그 방의 검증한 순번을 `TaskRequest::reply_to`에 지정한다. 모델 대화의 순번을 그대로 복사하지 않는다. 이 연결로 대화 내용이나 도구 권한이 넘어가지는 않는다.
- 작업을 접수한 뒤 도구 응답이 유실되면 원 요청의 핸들로 다시 조회한다. 최초 접수 시 발신 Run의 호출 ID에 루트 키를 같은 트랜잭션으로 고정한다. 워커가 교체된 뒤 목적지나 접수 키가 달라지면 거절한다. `launched_tasks`는 검증된 후속 실행 경로에서 연결된 루트만 직접 찾아 표시 방과 대조한다. 앱에 안정적인 키가 있다면 `task_for_request`가 한 건을 바로 찾는다. 두 조회 모두 업무를 시작하지 않는다.
- 대화의 접수 답변은 작업 완료를 뜻하지 않는다. `TaskObserver`의 종료 알림에서 결과와 현재 공개 권한을 검사하고 필요한 외부 변경은 서비스 원본에서 확인한다. 공개가 허용된 완료 결과만 `publish_result`로 게시한다. 중복 알림에는 같은 `result_message_id`가 적용된다.

[도서 조회 예제](../../examples/handbook/src/bin/catalogue-origin.rs)는 두 건을 역순으로 끝내도 표시 방의 원 글에 한 번씩만 답한다. [저장소 통합 시험](../../crates/stonetread/tests/task_origin.rs)에서는 승인 중 워커를 바꾸고 같은 결과를 반복 전달한다. [인계 시험](../../crates/stonetread-engine/tests/team_retry.rs)은 Task가 커밋되고 도구 결과는 저장되지 않은 시점에 다른 워커가 원 요청을 찾는지 확인한다.

## 독립 Task에서 사람의 답을 받기

Runtime에 `delegated_approvals`를 켜면 승인·호출 정책의 입력·재실행 질문을 남긴 Task는 `waiting_input`이 된다. 자식이나 메시지를 기다리는 `waiting`과 구분한다. 이때 모델 호출은 멈추지만 질문에 답하거나 Task를 취소할 수 있다. `steer`로 보낸 새 지시는 현재 승인 요청의 인자를 바꾸지 않는다.

- 1인 앱은 `task.wait_for_questions`로 기다리고, 여러 사람이 쓰는 서버는 `questions_for`로 로그인한 사람의 미결 질문을 조회한다. 자식의 질문이 생겨도 부모 상태는 바뀌지 않을 수 있다.
- 앱이 `answer`를 제출하면 같은 차례의 마지막 질문이 닫힌 뒤에 후속 Run이 시작한다. Task ID는 유지된다. [실행·대기 기한](delegated-approvals.md#clock)을 적용하며 다른 작업과 워커 임대 시간은 계속 흐른다.
- `task.tool_outcomes`는 요청자에게 해당 Task와 자식의 호출별 상태를 반환한다. 작업이 끝났어도 도구가 거절됐거나 결과를 모를 수 있다. [결과 확인](delegated-approvals.md#outcomes)

[무인 작업과 대화 허용의 재사용](delegated-approvals.md#model) · [Rust와 Python 예제](../components/permissions.mdx#task-approval)

## 상태 구독과 사용량

`rt.watch_tasks(&thread, &owner).await?`가 반환한 구독의 `next().await`로 첫 목록을 받고 변경된 전체 목록을 계속 받는다. 여러 변경이 합쳐질 수 있다. 재접속하면 최신 목록부터 받는다. 공개 AG-UI 로그에는 상태만 남는다. Python에서는 `async for tasks in rt.watch_tasks(thread, by=owner)`를 쓴다. 앱은 구독을 열기 전에 요청자의 대화 접근권을 확인한다. Python에서 처음 목록을 받을 때 요청자 ID가 비어 있으면 `InvalidIdError`, 구독 중 대화가 삭제되면 `ThreadDeletedError`가 발생한다. 삭제를 정상 종료로 취급하는 앱은 반복문 밖에서 이 예외를 처리한다.

`thread_usage`는 요청자의 일반 실행과 동기 자식, 독립 팀의 사용량을 합쳐 보여준다. `task.usage`는 본인 작업의 직접 비용과 하위 합계를 구분한다. [사용량 집계 기준](storage.md)을 참고한다.

## Task의 전체 기한과 실행 시간 {#time-limits}

외부 검사를 두 시간 동안 기다릴 수 있어도 Agent의 실제 실행은 3분으로 제한할 수 있다. Runtime을 만들 때 `limits.operation_timeout`을 3분으로 설정한다. Rust에서는 `request.task_timeout(Duration::from_hours(2))`를 지정한다. Python은 `start_task`의 `task_timeout=7200`으로 같은 시간을 지정한다.

| 설정 | 시계가 흐르는 구간 |
|---|---|
| `task_timeout` | 접수부터 루트 Task가 끝날 때까지다. 큐, 외부 응답과 승인 대기를 포함하며 자식도 이 기한을 넘길 수 없다. 범위는 1밀리초에서 366일이다. |
| `limits.operation_timeout` | 각 Task의 Run이 실제로 실행된 시간의 합이다. 이벤트와 승인으로 다시 시작한 Run에도 앞서 쓴 시간을 반영한다. 실행 중 인계 시간은 포함한다. |
| `limits.question_timeout`, 도구의 `expires_in` | [질문의 응답 기한](delegated-approvals.md#clock)을 정한다. 전체 기한을 연장하지 않는다. |
| `wait_agent`의 `timeout_ms` | 한 번의 대기 시간이다. 대기 중에는 모델 실행 자리를 반환한다. 대기가 먼저 끝나면 시간 초과를 알리는 Run을 예약한다. |

같은 요청 ID와 옵션으로 재접수해도 최초에 저장한 기한을 유지한다. 다른 시간을 지정하면 거절한다. 전체 기한이 지나면 Task는 `Expired`가 되고 늦은 알림이나 승인으로 다시 실행하지 않는다. `task_timeout`을 생략하면 기존처럼 `limits.operation_timeout` 또는 `limits.subagent_timeout`을 루트 기한으로 쓰고 [승인 대기 시간](delegated-approvals.md#clock)을 반영한다.

### 같은 Task에서 실행 한도를 이어 쓰는 기준

이벤트나 추가 지시로 새 Run을 시작해도 같은 Task라면 앞에서 사용한 모델 호출 수, 토큰, 실행 시간과 도구 호출 횟수를 이어서 센다. 예를 들어 `save`를 한 번만 허용한 Task가 저장을 마친 뒤 `wait_agent`로 기다리면, 다른 워커가 그 Task를 재개해도 `save`를 다시 실행할 수 없다. 모델 호출 수에는 문맥을 압축하는 요청도 포함한다.

`followup_task`는 기존 인스턴스의 기록을 참고하지만 별도의 Task ID를 받는다. 이전 Task의 개별 한도를 넘겨받지 않는다. 팀 전체의 단계 수와 토큰 한도는 계속 적용된다.

## 실행 중인 업무에 외부 알림 보내기 {#task-inputs}

사용자가 “이번 주만 조사해 줘”라고 지시하면 `steer`를 쓴다. 서버가 “분석 자료가 준비됐다”는 사실을 확인했다면 `deliver_event`로 **자료를 찾을 참조**만 보낸다. 앱이 발신 서비스의 신원과 대상 대화·업무의 접근권을 먼저 확인한다. 호출자의 `by`는 처음 업무를 맡긴 요청자와 일치해야 한다. 모델 도구와 AG-UI에는 이 메서드를 열지 않는다.

```rust
let task = rt.task_handle(&thread, &task_id).await?;
let event = TaskEvent::new("reports", "job_39", "report_91")?;
let accepted = task.deliver_event(&owner, event).await?;
let latest = task.input_receipt(&owner, TaskInputKey::event("reports", "job_39")).await?;
let note = task.input_receipt(&owner, TaskInputKey::steer("note-1")).await?;
```

```python
task = await rt.task_handle(thread, task_id)
accepted = await task.deliver_event(
    by=owner, source="reports", event_id="job_39", reference="report_91",
)
latest = await task.input_receipt(by=owner, source="reports", event_id="job_39")
note = await task.input_receipt(by=owner, message_id="note-1")
```

세 식별자에는 영문자·숫자·마침표·밑줄·하이픈을 쓴다. 빈 값은 허용하지 않는다. `source`는 64바이트, `event_id`는 128바이트, `reference`는 256바이트까지다. 참조에는 자격·주소·본문을 넣지 않는다. 자료를 읽는 도구는 실행 시점의 접근권을 별도로 검사한다.

수신함에는 `{"kind":"event","seq":1,"source":"reports","event_id":"job_39","reference":"report_91"}`가 들어간다. 메시지를 기다리면 알림이 작업을 깨운다. 미완료 자식 전체를 기다리는 `all` 조건과 사람의 승인·입력 질문은 유지한다. 알림에 든 필드는 질문에 답하거나 권한을 부여할 수 없다.

응답을 잃으면 같은 업무에 출처·사건 ID·참조를 그대로 보내면 된다. 이미 받은 키는 업무 종료 뒤에도 같은 순번과 현재 상태를 돌려준다. 참조가 바뀌면 거절한다. 이벤트 키는 해당 Task 안에서, 지시 ID는 같은 트리 전체에서 중복을 확인한다. 두 종류는 팀 메시지 한도와 순번을 공유한다. 최초 수신과 후속 실행 예약은 각각 팀 저장소의 같은 버전에서 수신 기록과 함께 반영된다.

| `TaskInputReceipt.status` | 의미 |
|---|---|
| `queued` | 비공개 수신함에 저장했다. |
| `scheduled` | `run_id`가 가리키는 실행의 입력으로 예약했다. 모델 호출 전에도 취소될 수 있다. |
| `closed_unused` | 입력을 예약하기 전에 작업이 끝났다. |
| `legacy_accepted` | 이전 버전에서 접수한 지시다. 순번과 실행 ID를 알 수 없다. |

`input_receipt`는 키를 찾지 못하면 `None`을 돌려준다. `seq`는 팀 내 순번이고 `run_id`는 예약할 때 한 번 정한다. 원문과 참조는 조회 결과에서 빠진다. `watch_tasks`에는 모든 수신함 변화가 나타나지 않으므로 미결 키를 직접 조회한다. **실제 작업 성공과 외부 변경은 업무 결과에서 확인한다.**

열람실에 자료 도착 알림을 보낸 뒤 방문 시간을 따로 보냈다고 하자. 현재 Task가 완료됐더라도 도착 알림을 처리한 실행은 대기만 했을 수 있다. 각 키에 대해 `input_observation`을 호출하면 `TaskInputObservation`에 원래 예약된 실행의 상태와 답변 유무가 담긴다.

```rust
let observed = task.input_observation(&owner, TaskInputKey::steer("note-1")).await?;
if let Some(item) = observed {
    assert!(!item.has_output || item.run_status == Some(RunStatus::Succeeded));
}
```

```python
observed = await task.input_observation(by=owner, message_id="note-1")
if observed is not None:
    assert not observed.has_output or observed.run_status == "succeeded"
```

- **`receipt`**에는 기존 수신 기록이 들어간다. 키가 없으면 관측값 전체가 `None`이다.
- **`run_status`**는 수신 기록에 연결된 원래 Run의 상태다. 예약 전, 예약 직후 아직 실행 기록이 없을 때, 실행 이력을 정리한 뒤에는 `None`이다.
- **`has_output`**은 그 Run이 성공했고 완전한 텍스트 답변이 남아 있을 때만 참이다. 도구 호출, 부분 응답, 승인 뒤 재개한 다른 Run의 답변은 세지 않는다. 여러 입력이 같은 Run에 배정될 수 있으므로 개별 지시의 반영이나 외부 변경 성공 여부는 앱이 따로 확인한다.

호출자와 대화 접근 권한은 앱이 확인한다. SDK는 원래 요청자와 Task 소속을 검사한다. 보관하거나 삭제한 상위 대화에서는 기존 수신 기록 조회와 마찬가지로 접근이 거절된다. 사용자 정의 저장소에는 `Store::task_journal` 또는 이를 지원하는 `thread_usage`가 필요하다.

[열람실 전체 예제](../../examples/handbook/src/bin/visit-request.rs)를 저장소 루트에서 `cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin visit-request`으로 실행할 수 있다.

업그레이드 시 새 입력 추적을 사용하기 전에 모든 워커를 교체한다. 기존 팀의 지시 기록을 계속 읽을 수 있으며 새 SQL 표는 필요 없다. 구버전 워커가 진행 중인 팀을 다시 저장하면 새 수신 기록을 잃을 수 있다.

## 한 작업의 비공개 이벤트 읽기 {#task-events}

`subscribe_task`는 지정한 Task의 답변 조각과 도구 이벤트를 순서대로 읽는다. 다른 워커가 처리하는 Task에도 연결할 수 있다. 같은 작업이 추가 지시를 받거나 자식의 답을 기다렸다가 새 Run으로 이어져도 구독을 유지한다. 같은 인스턴스에 새로 맡긴 후속 Task와 자식 Task는 각각 따로 구독한다.

**앱이 대화 접근권과 요청자 신원을 확인한 뒤 서버에서만 읽는다.** 다른 요청자의 작업과 없는 작업은 모두 `INVALID_ARGUMENT`다. 이벤트에는 도구 인자, 결과, 추론이 포함될 수 있다. 화면에 허용한 항목만 골라 전달한다. 이 기록에는 대화용 `RUN_STARTED`, `RUN_FINISHED`, `RUN_ERROR`가 없으므로 AG-UI 응답으로 그대로 전송하지 않는다.

```rust
use stonetread::agui;

let mut events = agui::subscribe_task(&rt, &thread, task.id(), &owner, agui::Subscribe::beginning()).await?;
while let Some(frame) = events.next().await {
    let frame = frame?;
    // 이 작업에서 화면에 반영한 마지막 frame.seq를 보관한다.
}
let status = task.usage(&owner).await?.status;
```

```python
from stonetread import agui

events = agui.subscribe_task(rt, thread, task.id, by=owner)
try:
    async for frame in events:
        # 이 작업에서 화면에 반영한 마지막 frame.seq를 보관한다.
        cursor = frame.seq
finally:
    await events.aclose()
status = (await task.usage(by=owner)).status
```

- Rust의 `Subscribe::beginning()`, `Subscribe::join()`과 Python의 기본값은 보관된 처음부터 읽는다. 같은 대화·요청자·Task의 마지막 순번이 `n`이면 Rust는 `Subscribe::after(n)`, Python은 `after=n`으로 **그 다음**부터 읽는다. 순번 사이에 다른 작업의 이벤트가 있어 번호가 건너뛸 수 있다. 다른 작업이나 대화의 커서를 재사용하지 않는다.
- 이미 정리된 범위로 돌아가거나 현재 기록보다 앞선 순번을 지정하면 `INVALID_ARGUMENT`다. 읽던 순번이 정리되면 저장소 오류로 끝난다. 먼저 `watch_tasks` 또는 `wait_tasks`로 상태와 결과를 복구한다. 재생이 필요하면 기존 표시를 초기화한 뒤 보관된 처음부터 읽는다.
- 완료·실패·취소·만료된 작업은 마지막 실행이 정리된 뒤 남은 기록을 보내고 끝난다. Rust의 `until_idle()`을 지정해도 중간 대기 상태에서 닫지 않는다. 성공 여부는 Task 상태로 확인한다. 구독만 닫으면 실행은 계속된다.
- 구독 중 대화가 삭제되거나 Runtime이 종료되면 `CUSTOM` `stonetread.closing`의 `reason`이 각각 `thread_deleted`, `shutdown`이다. 구독을 새로 열면 각각 `THREAD_DELETED`, `SHUT_DOWN` 오류다.
- 구독은 `Store::task_journal`로 해당 작업의 상태와 실행 ID를 함께 읽는다. MemoryStore와 MySQL은 요청자의 해당 팀과 실행 기록만 조회한다. 사용자 정의 Store는 기본 구현이 [요청자별 사용량](storage.md)에서 같은 정보를 추출하므로 기존 `thread_usage` 구현을 그대로 쓸 수 있다. [Rust와 두 저장소에서 검증한 예제](../../crates/stonetread/tests/task_events.rs) · [Python 예제](../../crates/stonetread-py/tests/test_subagents.py)

## 앱에서 시작하기

아래는 런타임에 모델 제공자와 저장소를 등록하는 부분을 생략한 Rust 예다. `lead`와 `mail`을 같은 Runtime에 등록한다.

```rust
let lead = Agent::builder("lead")
    .model("scripted:lead")
    .collaboration(Collaboration::new().max_tasks(8).max_steps(48))
    .subagent(Subagent::new("mail").description("공개가 허용된 메일을 조사한다."))
    .build()?;
let mail = Agent::builder("mail").model("scripted:mail").build()?;

let owner = Author::user("sam");
let report = rt.start_task(TaskRequest::new(&thread, "lead", &owner, "msg-1", "주간보고")).await?;
let meeting = rt.start_task(TaskRequest::new(&thread, "lead", &owner, "msg-2", "오늘 일정")).await?;
report.steer(&owner, "note-1", "출시 관련 내용만").await?;
let first = meeting.wait().await?;
let updated = report.snapshot().await?;
```

Python에서도 동일한 실행 기록을 사용한다. [Python SDK 예제](https://github.com/budeul-ai/stonetread/blob/main/crates/stonetread-py/README.md)와 [실행 테스트](../../crates/stonetread-py/tests/test_subagents.py)를 참고한다.

```python
lead = Agent("lead", model="scripted:lead",
             collaboration=Collaboration(max_tasks=8, max_steps=48),
             subagents=[Subagent("mail", "공개가 허용된 메일을 조사한다.")])
report = await rt.start_task("t", "lead", "주간보고", by="user:sam", request_id="msg-1")
await report.steer("출시 관련 내용만", by="user:sam", message_id="note-1")
result = await report.wait()
```

- 같은 대화의 같은 요청 ID는 같은 루트 작업을 가리킨다. 요청자·Agent·본문이 다르면 거절한다. 다른 일은 별도 요청 ID를 준다.
- `tasks`는 대화에 속한 작업들을 반환한다. `task_handle`로 대상 작업에 다시 연결한다. `wait`는 해당 작업이 종료되면 결과 또는 오류가 있는 스냅숏을 반환한다. 기다리는 호출을 끊어도 업무는 계속된다.
- `steer`는 원래 요청자만 사용할 수 있다. 같은 업무 트리에서 같은 메시지 ID의 재전송은 한 번만 반영한다. 실행 중이면 현재 도구 묶음이 끝난 뒤, 대기 중이면 대기를 해제하고 읽는다. 이전에 시작한 외부 도구의 효과는 되돌릴 수 없다.
- `TaskHandle.cancel`은 지정한 작업과 하위 작업, `cancel_foreground`는 일반 대화와 동기 위임, `cancel_thread`는 둘 다 중지한다. 취소가 저장되면 새 실행을 막고 이미 실행 중인 도구에는 중지를 요청한다. 보관하면 새로 시작할 수 없고, 삭제하면 팀 상태와 연결된 실행 기록을 정리한다.

## 모델이 사용하는 도구

| 도구 | 처리 규칙 |
| --- | --- |
| `spawn_agent(agent, task)` | 앱이 등록한 대상에게 작업을 맡긴다. 예약을 저장한 뒤 `task_id`, `instance_id`를 즉시 돌려준다. 부모는 다음 단계에서 다른 업무를 진행할 수 있다. |
| `send_message(target, message)` | 현재 팀 안의 활성 작업 ID 또는 `parent`로 보낸다. 부모에게 보낸 메시지는 해당 자식의 중간 보고에도 남는다. |
| `list_agents()` | 본인과 접근할 수 있는 작업의 ID·인스턴스·역할·상태를 본다. |
| `wait_agent(tasks, mode, timeout_ms)` | 자식의 결과를 하나(`any`) 또는 모두(`all`) 기다린다. 빈 배열은 읽지 않은 자식 전체를 뜻한다. 자식이 없으면 메시지를 기다린다. `any`는 메시지에도 반응한다. `all`은 사용자의 지시 변경이나 기한 만료로도 풀린다. 시간 초과는 자식을 취소하지 않는다. |
| `followup_task(instance_id, task)` | 끝난 자식 인스턴스에 새 작업을 맡긴다. 이전 대화 기록을 이어 쓰고 새 작업 ID를 발급한다. 아직 실행 중이거나 닫힌 인스턴스는 거절한다. |
| `interrupt_agent(target)` | 직접 맡긴 자식 작업과 그 하위 작업을 멈춘다. 취소된 작업은 `cancelled`에 작업 ID를 담아 반환한다. 이미 완료·실패·만료된 작업은 `task_id`와 기존 `status`를 반환한다. |
| `close_agent(instance_id)` | 자식 인스턴스를 닫고 진행 중인 작업을 멈춘다. 기록은 남고 후속 작업은 거절된다. |

도구 호출 직후 결과가 먼저 와도 수신함을 다시 확인한다. 모델이 자식 결과를 받기 전에 먼저 답하면 아직 읽지 않은 자식의 종료를 기다린 뒤 부모를 다시 실행한다. 다른 업무를 기다리게 할 필요가 없는 앱은 접수 직후 핸들을 반환하고 진행 상태를 따로 보여 준다.

## 팀 설정과 업무 배정

`peer_messaging(true)`를 켜면 같은 루트의 다른 작업에 직접 메시지를 보낼 수 있다. 기본은 부모와 자식 사이만 허용한다. 다른 팀의 작업 ID를 알고 있어도 전달할 수 없다. 동료 메시지로 다른 작업을 취소하거나 사용자 승인을 대신할 수 없다.

`shared_tasks(true)`를 켜면 같은 팀의 모델들이 공통 작업 목록을 함께 쓴다. 두 옵션은 독립적이다.

1. `create_work`로 ID·설명·선행 작업을 등록한다. 이미 존재하는 항목에만 의존할 수 있다. 팀당 최대 64개, 항목당 선행 작업 최대 8개다.
2. `list_work`로 상태를 읽는다. 한 페이지에 최대 8개다. 다음 페이지는 `next_offset`으로 찾는다.
3. `claim_work`로 준비된 일을 선점한다. 임대는 기본 300초, 허용 범위는 1~3,600초다. 실행 주체는 엔진이 작업 ID에서 결정한다.
4. `release_work`와 `complete_work`는 현재 담당자와 임대 토큰을 함께 확인한다. 기한이 지난 항목은 다른 작업이 선점할 수 있다. 이전 토큰으로 완료할 수 없다. 어느 일부터 맡을지와 결과의 품질 판단은 앱의 지침에 따른다.

기본 상한은 루트 포함 작업 32개, 명시적 메시지 128개, 위임 깊이 1, 팀 전체 모델 단계 128개다. `max_tasks`, `max_messages`, `max_depth`, `max_steps`로 조정한다. 워커의 동시 실행 수는 기존 `worker.max_concurrent_runs`를 따른다. 대기 중인 부모는 슬롯을 점유하지 않는다. 자식은 자기 기한과 [부모 기한](#time-limits) 중 이른 값을 사용한다.

## 문맥과 공개 범위

- 각 인스턴스는 별도 비공개 실행 범위를 갖는다. 앱이 `inherit_context`를 켜면 최초 실행에서 앞선 공개 대화의 본문을 복사한다. 압축 요약은 복사하지 않는다. 자식의 기본 입력은 맡긴 글이다. `SubagentContext::Conversation`은 부모의 독립 업무에서 읽은 공개 대화만 배경으로 복사한다. 내부 수신함과 도구 결과, 압축 요약은 제외한다.
- 사용자의 대화 접근권과 어떤 Agent에 어떤 도구를 허용할지는 앱이 정한다. 서버 도구는 `ToolContext.team()`에서 대화와 작업 주소를 확인한다. 호출 정책은 실행 시 적용한다. 비공개 작업에서 `ask_user`와 `post_question`은 사용할 수 없다. 도구 승인에는 [위임 질문의 열람·답변 정책](delegated-approvals.md#security)을 적용한다.
- AG-UI의 `CUSTOM` 이벤트 `stonetread.task`는 작업 ID, 루트 ID, Agent와 상태만 공개한다. 앱은 권한을 검사한 뒤 `tasks` 또는 `snapshot`에서 진행 보고와 결과를 읽는다. 대화 재접속 시에도 같은 경로로 복원한다. 공유한 최종 답은 일반 assistant 메시지로 `read_output_page`와 대화 구독에 나타난다. 내부 메시지는 공개하지 않는다. 외부 채널 발송 및 중복 방지는 앱에서 담당한다.
- `thread_activity`는 일반 대화와 동기 위임의 상태를 나타낸다. 별도 업무가 남았는지는 `tasks`에서 확인한다. 각 작업의 토큰 합계는 정산된 Run 기준이다.

## 파일과 화면의 책임 범위

질문과 최종 답변에 파일을 붙일 때는 [FileRef와 FileStore](../components/attachments.mdx)를 사용한다. 직접 위임한 Agent마다 읽을 수 있는 입력 판본을 선택한다. 자식이 만든 파일은 루트의 답변에 자동으로 포함되지 않는다.

앱은 선택적으로 Rust의 [ArtifactStore와 ArtifactRef](../../crates/stonetread/src/artifact.rs)를 사용한다. 저장소는 같은 작업과 호출 키에 같은 결과를 반환하며, 다른 입력이면 거절한다. 버전이 지정된 참조는 그 버전만 가리킨다. 파일의 보존 기간과 접근권, 실제 저장 공간은 앱이 관리한다. 읽은 버전을 확인하고 저장하는 구현은 [문서 버전 예제](../../examples/handbook/src/bin/app-document-versions.rs)에 있다.

브라우저는 [AG-UI의 TypeScript 클라이언트](https://docs.ag-ui.com/sdk/js/client/overview)를 사용할 수 있다. React 제품에서 [CopilotKit의 useAgent](https://docs.copilotkit.ai/backend/ag-ui)로 이벤트에 접근할 수 있다. 대화별 구독과 커서, `stonetread.message`·`stonetread.task` 확장 이벤트는 호스트의 연결 코드와 함께 검증한다. 한 대화를 떠날 때 이전 요청의 응답으로 새 화면을 갱신하지 않도록 한다.

## 스케줄링과 복구

`0009_agent_teams.sql`은 루트마다 팀 상태 한 행을 추가한다. 상태에는 인스턴스와 현재 Run의 연결, 수신 순번, 대기 조건, 인수할 입력, 중복 방지 기록, 공유 업무가 있다. 한 루트의 변경은 revision을 비교해 저장한다. 경합에서 진 쪽은 새 상태로 전이를 다시 계산한다. 이 구조는 작은 팀에 적합하며 큰 결과는 외부 저장소에 두고 참조를 전달하는 편이 좋다.

메시지 접수와 해당 메시지가 깨우는 예약, 대기 등록과 이미 도착한 결과의 확인을 각각 같은 상태 전이에 담는다. 워커는 저장이 확정된 예약만 실행한다. 실제 모델 호출, 도구, 담당권과 인계는 기존 엔진을 사용한다. 알림을 놓치면 주기 점검이 현재 Run의 저장된 종료 상태를 읽어 결과를 다시 정산한다. 처리 중인 작업마다 종료 이벤트를 중복 확정하지 않는다. 외부 도구가 실제 시스템에 일으킨 변경의 중복 방지는 해당 서비스에서 관리한다.

실행 중인 워커가 협업 명령이나 모델 단계 예약을 저장하면 `TeamStore::save_team_for_run`은 같은 트랜잭션에서 해당 실행의 범위와 시도 번호, 취소 여부와 임대 기한을 확인한다. 사용자 정의 저장소에서 비공개 실행을 지원하려면 이 메서드를 구현해야 한다. 기본 구현은 일반 대화의 쓰기 검사를 유지하고 비공개 실행의 변경은 거절한다.

팀이 활성 상태이면 `purge_standalone`은 대기 중인 부모와 후속 업무를 받을 수 있는 자식의 기록을 보존한다. 취소·만료 후에도 실행의 최종 사용량을 한 번만 반영한다. 팀에 토큰 한도를 지정하면 정산 중인 중단 요청을 처리한 뒤 다음 실행을 접수한다. 이미 진행 중인 모델 호출에 따라 합계가 한도를 초과할 수 있다.

독립 Task에는 `Store::team_store`가 필요하다. 위임 승인을 켜려면 [추가 저장 동작](delegated-approvals.md#storage)도 지원해야 한다. MemoryStore는 같은 인스턴스를 공유할 때, MySQL은 여러 프로세스에서 같은 DB를 공유할 때 복구한다. 신규 마이그레이션은 main에 병합한 커밋으로 배포한다. 모든 워커가 새 실행 방식을 지원한 다음 기능을 켠다. 이전 버전으로 돌아가기 전에 새 업무 접수를 중단하고 미완료 업무를 정리한다.

[복수 워커 및 SDK 통합 테스트](../../crates/stonetread/tests/teams.rs) · [저장소 테스트](../../crates/stonetread-store/tests/contract/teams.rs) · [A2A 및 ACP 연동 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/team-interop/README.md)
