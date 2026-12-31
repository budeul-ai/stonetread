# Task와 Run을 구분하는 기준

**각각의 일을 따로 추적하거나 취소할 필요가 있는가?** 그렇다면 `start_task()`로 일을 나눈다. 시간이 오래 걸려도 대화의 다음 답만 필요하면 `run()`으로 충분하다.

- **Task**는 목표와 완료 조건을 가진 일이다. 실행이 여러 번 이어져도 같은 `task_id`로 진행 상황을 조회하고 지시한다.
- **Run**은 엔진이 예약하고 워커가 맡아 수행하는 한 번의 실행이다. 한 Run 안에서 모델과 도구를 여러 번 호출할 수 있다.

한 Task에는 첫 실행을 접수하기 전까지 Run이 없고, 이후 여러 Run이 생길 수 있다. 일반 대화와 `threadless` 실행은 Task 없이 시작한다. 한 답변을 위해 모델이 여러 조사를 병렬로 맡기고 전부 기다려도 된다면 [동기 위임](subagents.md)을 쓴다. 이때 `delegate_task`는 자식 Run을 만든다.

## 한 대화에서 두 일을 맡기고 세 번째 질문에 답하기

같은 사용자가 `office` Agent에 소나무실과 단풍실의 정원을 따로 물었다. 소나무실을 확인하는 동안 “장비 두 자리 제외”를 덧붙였다. 두 답이 모두 나온 뒤 “9명이 들어갈 수 있는 방은?”이라고 묻는다.

| 시점 | 실행 | 앱이 보는 결과 |
| --- | --- | --- |
| 소나무실 조사 시작 | A1 실행 중 | Task A에 추가 지시를 보낼 수 있다. |
| 단풍실 조사 완료 | A1 실행 중, B1 성공 | Task B의 최종 답은 12명이다. |
| A에 `steer`로 지시 추가 | A1이 기본 정원 10명으로 응답 | A1은 성공했다. 아직 반영할 지시가 있어 Task A는 계속된다. |
| 추가 지시 반영 | A2 성공 | Task A의 최종 답은 8명이다. |
| 세 번째 질문 접수 | 대화 Run C 실행 | 두 최종 답을 읽고 단풍실을 고른다. |

**Task는 2개, Run은 4개**다. A1과 B1은 서로 다른 인스턴스에서 병렬로 실행된다. A1과 A2는 한 인스턴스의 비공개 기록을 순서대로 읽고 쓴다. C는 어느 Task에도 속하지 않는 일반 대화 Run이다.

한 thread에서는 [일반 대화 Run이 한 번에 하나만 실행된다](scheduling.md). A와 B를 모두 `run()`으로 보내면 요청이 대기하거나 합쳐질 수 있다. `worker.max_concurrent_runs`는 워커가 여러 실행 범위에서 동시에 맡을 수 있는 Run 수를 제한한다.

## 어떤 ID를 보관할까?

| 앱에서 할 일 | 기준 |
| --- | --- |
| 대화의 메시지와 공개 답변 조회 | `thread_id`로 공유 대화를 찾는다. 같은 대화에 여러 Agent와 Task가 참여할 수 있다. |
| 접수 응답을 잃은 작업 재전송 | 같은 대화에서 같은 `request_id`와 원래 요청자·Agent·지시문을 사용한다. 독립적인 새 요청에는 새 ID를 쓴다. |
| 접수 여부만 확인하거나 접수 직후 중단 | 원 요청자의 `task_for_request(thread, request_id, by)`로 루트 Task를 찾는다. 메시지와 함께 제출했다면 그 메시지의 ID를 쓴다. |
| 특정 작업에 추가 지시, 취소, 재접속 | `thread_id`와 `task_id`로 `task_handle`을 연다. 추가 지시는 `steer`에 별도 `message_id`를 준다. |
| 한 작업이 사용한 실행 확인 | `TaskHandle::usage`의 `run_ids`로 이 작업에 속한 실행만 찾는다. 자식 작업은 자신의 ID로 조회한다. |
| 특정 실행 조회와 워커 인계 추적 | `RunRef`는 실행 범위와 `run_id`를 묶는다. 워커가 인계받으면 같은 Run에서 `attempt`가 증가한다. |

`agent` 키로 모델·지침·도구 설정을 고른다. 협업의 `instance_id`는 비공개 기록을 이어 쓸 대상을 가리킨다. 예를 들어 부모가 완료된 자식에게 `followup_task`로 새 일을 맡기면 인스턴스는 유지되고 Task ID는 바뀐다. 처음에 두 ID 값이 같아도 각각의 필드를 사용한다. [협업과 후속 작업](collaboration.md)

### 이전 작업과 연결할 때

같은 Agent가 처리해도 **독립적으로 맡긴 두 루트 Task는 각각 새 인스턴스에서 실행한다.** 같은 요청 ID로 재전송하는 것은 첫 Task를 다시 찾는 동작이다. 새 업무에 이전 결과를 참고시키려면 아래 범위 중 하나를 선택한다.

- **같은 팀 안에서 후속 지시**　부모가 이미 끝난 자식의 `instance_id`로 `followup_task`를 부른다. 인스턴스 이력은 유지하지만 새 Task ID로 구독을 열어야 한다. 새 작업에서 모델이 읽을 수 있는 이력과 [구독에서 재생할 이벤트](collaboration.md#task-events)는 범위가 다르다. 첫 작업의 이벤트는 후속 작업 구독에서 다시 전달하지 않는다.
- **서로 독립된 업무**　앱이 담당자와 요청자별로 열람을 허용한 범위를 확인한다. 같은 대화의 공개 답변을 상속할 때는 `inherit_context`를 선택한다. 이 옵션은 그 대화의 다른 참여자가 공개한 글도 포함한다. 담당자 한 명만의 비공개 이력이 필요하면 앱이 별도 범위에서 고른 자료만 새 지시문에 넣는다. 다른 소유자의 파일이나 연결, 권한을 자동으로 복사하지 않는다.

비공개 작업을 열람했다고 도구가 승인되지는 않는다. 작업의 완료 여부와 개별 도구의 실행 결과를 따로 확인한다. 재구독은 기록만 읽으며 도구를 다시 실행하거나 거절된 호출을 허용하지 않는다.

### 응답을 받기 전에 중단한 경우

앱이 담당자에게 소장품 운송을 맡긴 직후 재기동했다. 운송을 취소해야 하지만 접수 응답에 든 Task ID를 저장하지 못했다.
앱은 원래 대화의 접근 권한을 확인하고, 저장한 의뢰 ID와 인증된 요청자로 `task_for_request`를 호출한다.
Rust와 Python 모두 같은 요청자 ID에 속한 최초 Task의 핸들을 반환한다. 표시 이름은 바뀌어도 된다.
다른 요청자이거나 예약을 찾지 못하면 `None`을 반환한다. 잘못된 ID, 삭제된 대화와 저장소 장애는 오류로 알린다.

조회는 모델과 도구를 호출하지 않고 질문·지시문을 추가하지 않는다. 완료한 Task도 조회할 수 있다.
아직 접수 중인 요청이 있다면 조회 직후에 저장될 수 있다. 앱에서 해당 요청의 접수와 취소 순서를 관리하고,
확인한 Task가 진행 중일 때만 중단을 요청한다. 앞선 외부 변경의 반영 여부는 원 서비스에서 확인한다.
[박물관 예제](../../examples/museum/examples/recall_crate.rs)에서 같은 대화의 다른 업무가 유지되는 과정을 볼 수 있다.

## 언제 완료로 볼까?

- **대화 답변**은 `RunHandle.wait()`의 `outcome`을 확인한다. 승인이 필요하면 현재 Run이 `interrupted`로 끝난다. 승인 답변은 후속 Run을 만든다. 병합된 요청의 핸들은 입력을 받아들인 Run을 따라간다.
- **독립 작업**은 `TaskHandle.wait()`가 반환한 스냅숏의 `status`를 확인한다. 현재 Run이 성공해도 미처 읽지 못한 지시나 자식의 결과를 기다리면 Task는 이어진다. `waiting` 동안에는 실행 자리를 쓰지 않는다.
- **두 결과가 모두 필요한 질문**은 두 Task가 모두 `completed`일 때 접수한다. 하나라도 `failed`, `cancelled`, `expired`라면 이 예제는 C를 시작하지 않는다. `thread_activity().is_idle()`은 독립 작업 완료 여부를 알려 주지 않는다.

기본 설정에서는 Task에 유효한 사전 승인이 없으면 해당 도구를 실행하지 않는다. [위임 승인](delegated-approvals.md)을 켜면 사람을 기다리는 Task가 `waiting_input`이 된다. 승인 답은 `answer`로 보내고 `tool_outcomes`에서 개별 호출이 성공했는지 확인한다. 사람의 거절이나 기한 만료 뒤에도 모델이 답을 마치면 Task는 `completed`일 수 있다. [승인과 거절을 함께 처리하는 예제](../components/permissions.mdx#task-approval)

### 루트 Task가 끝난 뒤 처리하기 {#task-observer}

Rust에서 `Runtime::builder().task_observer("receipts", desk)`로 `TaskObserver`를 등록한다.
[인쇄소 예제](../../examples/handbook/src/bin/print-shop.rs)는 완료 또는 취소된 주문 업무마다 영수증을 한 번 기록한다.
서버는 루트와 하위 작업의 모든 실행이 정리되면 `task_finished(&Runtime, &FinishedTask)`를 호출한다.
실행을 시작하지 못한 실패·취소·만료도 포함한다. 통지에는 대화 ID와 서버용 루트 스냅숏이 담긴다.
앱은 권한과 실제 처리 결과를 확인한 뒤 필요한 정보만 공개한다.

- 접수할 때의 관찰자 이름을 작업에 고정한다. 같은 이름을 복구 워커에도 등록한다. 기존 작업에는 새 이름이 소급 적용되지 않는다.
  이전 SDK의 워커를 모두 교체한 뒤 이 기능을 켠다. 제거한 이름의 통지를 포기하려면 기존 워커를 종료한 뒤 `retire_observer`를 설정한다.
- 종료 상태와 미전달 통지를 같은 판본에 저장한다. 워커가 중단되면 다른 워커가 30초의 전달 기한 후 재시도한다.
  오류와 시간 초과에는 실행 관찰자와 같은 1초부터 최대 5분까지의 재시도 간격, `worker.observer_retry_for`를 적용한다.
  성공 직후 응답이 유실될 수 있다. 대화 ID와 루트 Task ID를 키로 삼아 각 외부 효과의 중복을 막는다.
- 입력이 필요한 루트나 하위 작업은 선택적인 `task_waiting_input(&Runtime, &WaitingTask)`에서 확인한다.
  대기 중인 상태를 읽으므로 짧은 대기는 이미 끝났을 수 있고 다른 워커나 재시작 후에 다시 호출될 수 있다.
  앱에서 권한을 회수한 뒤 `runtime.recheck_waiting_tasks()`로 이 워커가 발견한 대기를 다시 확인할 수 있다.
  관찰자는 최신 질문과 대상·실행 ID를 대조한 뒤 행동한다.

### 기다리는 동안 저장소가 응답하지 않으면

부모가 자식의 보고를 받은 뒤 접근 범위가 바뀔 수 있다. Rust의 `task.context_agents(&by).await?`와 Python의 `await task.context_agents(by=by)`는 현재 Task와 위임한 상위 역할, 대기에서 전달된 자식 보고의 역할 키를 중복 없이 돌려준다. 후속 작업은 같은 인스턴스가 앞서 받은 보고 출처도 포함한다. 자식은 부모가 받은 다른 자식의 보고를 상속하지 않는다. 앱은 실행 주체와 대화 접근을 확인한 뒤 이 키로 현재 권한을 대조한다. 지시문에 복사한 정보, 별도 메시지와 공유 자료에는 각각의 접근 검사가 필요하다. [공유 시설 예약 예제](../../examples/handbook/src/bin/community-hall.rs)는 승인 대기 전후의 역할 변화를 확인한다.

`TaskHandle.wait`, `wait_for_questions`, `wait_tasks`와 Run의 `wait_for`는 저장소 조회에 `worker.store_write_timeout`을 적용한다. 조회가 시간 안에 끝나지 않거나 `STORE_FAILED`가 발생하면 변경 알림이나 다음 확인 시점에 다시 읽는다. 여러 Task를 기다리면 아직 끝나지 않은 루트만 다시 조회한다. 질문 열람 권한을 판단하는 앱 콜백에는 별도의 `limits.hook_timeout`이 적용된다.

이 제한은 개별 조회의 기한이다. 앱이 기다릴 전체 시간은 호출자가 정한다. 대기를 중단해도 이미 접수된 Task는 계속된다. 선행 Task의 성공을 확인하기 전에 대기를 중단하면 후속 Run과 입력은 저장되지 않는다.

## 대화 상속과 답변 공개

`start_task`는 기본적으로 비공개다. Rust에서는 `TaskRequest::new`와 `TaskRequest::for_message`로 요청을 만들고 필요한 설정만 이어서 지정한다. Python에서는 `start_task`의 키워드 인자로 선택한다. 모델이 대화에서 호출하는 `start_task` 도구는 이 옵션을 켤 수 없다.

| 선택 | 적용 시점과 범위 |
| --- | --- |
| `skill`·`skills` | 앱이 읽기를 허용한 Skill을 루트의 첫 모델 요청부터 활성화한다. 자식과 다른 Task에는 상속하지 않는다. 도구의 연결·승인 조건은 별도로 검사한다. |
| `inherit_context` | 처음 접수할 때 이전 메시지 순번 64개 범위에서 공개된 사용자 발화와 Agent 답변을 최근 것부터 본문 합계 64 KiB까지 골라 원래 순서로 복사한다. 경계의 긴 본문은 UTF-8 문자 단위로 자른다. 이후 발화는 따라가지 않는다. |
| `reply_to` | 이미 저장된 요청자의 질문을 **메시지 순번**으로 지정한다. 상속 범위는 해당 질문 직전까지다. 도구는 Rust의 `ctx.task_source()` 또는 Python의 `ctx.task_source`에서 엔진이 확인한 원문의 `message_id`와 `seq`를 얻는다. |
| [`delegate_attachments`](../components/attachments.mdx#task) | 이번 질문에 붙인 파일 중 지정한 판본을 선택한 직속 자식 Agent에만 전달한다. `inherit_context`는 이전 대화의 첨부를 복사하지 않는다. |
| `publish_result` | 루트 Task가 완료되면 본문이나 파일이 있는 최종 답 하나를 해당 대화의 assistant 메시지로 게시한다. 파일 공개 권한이 없으면 답변 전체를 비공개로 유지한다. 게시할 때는 작업 완료, 메시지와 이벤트를 함께 커밋한다. |
| `task.publish_result` | 비공개로 마친 답을 원래 요청자가 검토한 뒤 명시적으로 공개한다. 재호출해도 동일한 메시지 ID를 반환한다. |

상속에서 도구 호출과 결과, 추론, 비공개 메시지, 특정 Agent 전용 메시지, 미완성 응답, 입력 요청에 대한 답변, 시스템 지침과 압축 요약을 제외한다. `reply_to`에는 요청자가 작성한 공개 질문의 순번만 쓸 수 있다. 요청자와 대화 접근권을 확인하는 책임은 앱에 있다. 자동 공개는 최종 답 전체를 대화 참여자가 읽어도 되는 작업에만 사용한다. 완료한 답에는 `metadata.taskId`가 붙고, 원문을 지정했다면 `metadata.replyTo`로 원문 메시지 ID도 전달한다. 작업 지시문과 진행 보고는 자동 게시하지 않는다.

질문과 공개 답변이 모두 모델의 현재 입력에 있으면 답변 앞에 `(reply to [user:sam])`처럼 원래 질문자를 표시한다. 두 사람이 같은 Agent에 질문하고 답변이 역순으로 끝나도 순서로 질문자를 추정할 필요가 없다. 표시 문구는 모델 입력에만 붙는다. 상속한 기록의 연결은 작업 안에서 새로 지정한 ID를 사용한다. 원문이 상속 범위를 벗어나면 해당 연결도 복사하지 않는다.

새 공개 질문은 `start_task(TaskRequest::for_message(...))`로 제출한다. 사용자 메시지와 Task 예약이 같은 트랜잭션에서 저장된다. 메시지 ID가 요청 키이며 재전송할 때 원문, 메타데이터, 요청자, 대상과 옵션을 유지한다. 다른 호출이 먼저 메시지를 추가하면 새 순서에 맞춰 배경을 다시 읽는다. 이 API는 원문을 직접 연결하므로 `reply_to`를 따로 지정하지 않는다.

기존에 저장한 질문에 답할 때는 Rust의 `TaskRequest::new(...).reply_to(seq)` 또는 Python의 `start_task(..., reply_to=seq)`를 쓴다. 재전송한 `append`의 반환값은 현재 대화의 마지막 순번일 수 있으므로 원래 메시지의 `seq`를 보관한다.

### 사용자가 고른 Skill로 시작하기

Rust의 `request.skills(["lookup", "booking"])`과 Python의 `skills=["lookup", "booking"]`은 비공개 지시와 공개 질문에 모두 사용할 수 있다. 같은 이름은 처음 나온 순서대로 한 번만 쓴다. 같은 요청 키의 재접수에서 선택이나 순서를 바꾸면 거절한다. 같은 요청을 재전송하려면 처음 접수한 `TaskRequest`를 복제해 둔다.

앱은 사용자가 해당 지침을 읽어도 되는지 먼저 확인한다. 일반 Run과 같이 앱이 선택한 Skill의 본문은 `read_skill` 질문 없이 제공된다. 읽기 승인이 필요하면 선택 목록에 넣지 않고 모델이 읽을 때 승인받는다. 실제 도구 호출은 여전히 원래 Gate를 통과해야 한다. 실행 시점에 Agent가 제공하지 않는 Skill을 고른 Task는 모델 호출 전에 실패한다.

승인 후 재개하거나 추가 지시로 다음 실행을 시작할 때 첫 실행의 정의 판본, 고른 Skill의 본문과 도구 범위를 대조한다. 변경한 연결로 이전 작업을 실행하지 않는다. 최초 접수와 첫 실행 사이에 특정 판본을 써야 한다면 앱이 해당 판본으로 해석할 수 있는 Agent 키를 사용한다. [회의실 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/room-skills.rs)는 같은 정의로 서로 다른 사용자의 계정을 선택한다.

### 별개의 의뢰에서 이어지는 기록

[자료실 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/README.md#catalog-turns)는 같은 Agent를 쓰는 두 독자에게 앱이 서로 다른 Thread를 배정한다. `inherit_context`를 켜면 새 루트는 접수 당시 허용한 Thread의 공개 기록만 이어받는다. 같은 Thread의 다른 참여자가 쓴 내용도 포함될 수 있으므로 앱이 읽을 수 있는 대화를 먼저 확인한다. 이전 루트의 비공개 도구 결과, 미공개 초안과 실행 인스턴스는 새 루트로 옮기지 않는다.

동시에 접수한 다른 요청은 별도 Task가 된다. 동일 대상에 동시 변경을 금지할 책임은 서비스에 있다. Task 취소는 해당 작업을 중단한다. 같은 팀 내 `close_agent`는 그 자식 인스턴스에 대한 `followup_task`를 막는다. 앱에서 담당자 사용 자체를 중지하려면 새로운 배정과 기존 요청의 재개 권한도 회수한다. 독립 루트 사이에서 영구한 비공개 실행 인스턴스를 공유하는 기능은 제공하지 않는다.

### 독립 Task를 맡길 수 있는 Agent {#task-lead-policy}

앱이 요청자를 인증하고 대화 접근권을 확인한다. 코드로 등록한 Agent는 해당 Agent의 `collaboration`을 사용한다. 파일·DB 정의나 resolver로 Agent를 만드는 경우 Rust의 `.task_lead("office", Collaboration::new())` 또는 Python의 `task_leads={"office": Collaboration()}`로 키를 등록한다. 같은 키를 양쪽에 등록하면 시작 시 오류가 발생한다.

서버 시작 후 추가한 키에는 `task_lead_policy`를 쓸 수 있다. `agent_source` 또는 `agent_resolver`와 함께 등록한다. 다음 예제는 앱에서 관리하는 현재 허용 목록을 접수할 때마다 조회한다.

**Rust**

```rust
let builder = Runtime::builder()
    .agent_source(source)
    .task_lead_policy(move |thread, key, by| {
        let access = access.clone();
        async move {
            if !access.may_start(&thread, &key, &by).await? {
                return Ok(None);
            }
            Ok(Some(Collaboration::new().max_tasks(1)))
        }
    });
```

**Python**

```python
async def task_lead_policy(thread: str, key: str, by: Author) -> Collaboration | None:
    if await access.may_start(thread, key, by):
        return Collaboration(max_tasks=1)
    return None

runtime = Runtime(store=store, model_providers=[model], agent_source=source,
                  task_lead_policy=task_lead_policy)
```

- 고정 Agent와 `task_lead`로 등록한 키에는 이 콜백을 호출하지 않는다. 모델이 시작한 업무에는 [별도의 호스트 정책](collaboration.md#background-authorization)이 필요하다. 동적 리더를 쓰면 접수와 목록 조회·제어 때마다 실제 키에 `task_lead_policy`도 적용한다.
- 기본값은 거부다. 허용할 때만 Rust는 `Ok(Some(Collaboration))`, Python은 `Collaboration`을 반환한다. 거부는 각각 `Ok(None)`, `None`이다. 거부, 조회 오류, 잘못된 한도, `limits.hook_timeout` 초과 시 새 메시지와 Task를 저장하지 않는다.
- 재전송도 권한을 확인한다. 같은 요청이면 기존 Task를 반환하며 최초 접수 때 저장한 한도를 유지한다. 복구 워커에도 정책을 등록한다. 이미 접수한 작업의 복구는 저장한 한도를 사용하므로 권한 회수 시 앱이 해당 작업을 취소하고 resolver와 도구에서 현재 권한을 확인한다.

### 위임한 업무별로 한도 정하기 {#subtree-limits}

루트의 `Collaboration`은 전체 요청에 적용된다. 앱은 요청을 접수할 때 특정 Agent가 맡는 각 하위 Task에 추가 한도를 지정할 수 있다. Agent 이름은 모델이 제출한 인자에서 가져오지 않고 앱이 허용한 등록 키를 쓴다.

```rust
let research = Collaboration::new().max_tasks(2).max_depth(1).max_steps(4);
let request = TaskRequest::new(&room, "desk", &visitor, "tonight", "관측 계획을 세워 줘")
    .subtree_limits("research", research);
let root = rt.start_task(request).await?;
```

```python
limits = {"research": Collaboration(max_tasks=2, max_depth=1, max_steps=4)}
root = await rt.start_task(
    room, "desk", "관측 계획을 세워 줘", by=visitor, request_id="tonight", subtree_limits=limits
)
```

[천문대 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/observatory-limits.rs)는 연구 담당자와 기상 담당자에게 각각 일을 맡긴다. 연구 담당자는 망원경 담당자에게 한 건을 더 맡길 수 있다.

| 설정 | 계산 범위 |
| --- | --- |
| `max_tasks(2)` | 연구 Task 자신과 그 아래 Task를 합쳐 두 건이다. 완료·취소도 포함한다. 같은 망원경 담당자에게 `followup_task`를 보내도 새 Task가 필요하므로 한도가 찬 후에는 거절한다. |
| `max_depth(1)` | 연구 Task에서 한 단계 아래까지만 맡길 수 있다. 모든 상위 Task의 깊이 제한도 지킨다. |
| `max_steps(4)` | 연구 Task와 그 아래 Task가 합쳐 네 번의 모델 단계를 예약할 수 있다. 승인 후 재개와 워커 교체도 동일한 한도를 공유한다. 별도 문맥 압축과 전송 재시도 횟수는 이 값으로 제한하지 않는다. |

기상 담당자는 연구 담당자의 예산을 쓰지 않는다. 같은 Agent에 맡겨도 부모가 별도로 접수한 새 Task라면 별도 예산을 갖는다. 상위 Task의 사용량은 계속 누적된다. 모델 단계가 소진된 Task가 추가 단계를 요청하면 해당 Task가 실패한다.

크기나 깊이 한도에 도달하면 다음 모델 요청부터 `spawn_agent`와 `followup_task`를 뺀다. 기존 자식이 있을 때만 `interrupt_agent`와 `close_agent`를 유지한다. 대기·메시지·공유 작업은 그대로 제공한다. 동시에 여러 위임이 들어오면 실제 접수 시점에 다시 한도를 확인한다.

`TaskRequest::for_message`에서도 같은 옵션을 쓴다. 동일한 요청 키로 재접수할 때 한도도 같아야 한다. 메시지·공유 작업 설정은 루트에만 지정한다. 기존 기록에는 추가 한도가 없다. 한도 옵션을 사용하기 전에 해당 저장소의 모든 실행 워커를 이를 지원하는 버전으로 교체한다.

### 두 질문을 보내고 결과 모으기

예제의 A는 기존 대화를 읽고 답을 자동 공개한다. B는 현재 질문만 읽고 먼저 끝나며, 앱이 답을 검토한 뒤 `publish_result`로 공개한다. B가 진행되는 동안 A의 모델 호출을 멈춰 두어 동시 실행을 확인한다. C에 두 답을 수동으로 복사할 필요가 없다.

**Rust**

```rust
let pine_task = TaskRequest::for_message(&thread, "office", &owner, pine)
    .inherit_context(true)
    .publish_result(true);
let a = rt.start_task(pine_task).await?;
let b = rt.start_task(TaskRequest::for_message(&thread, "office", &owner, maple)).await?;
let review = b.wait().await?;
anyhow::ensure!(review.result.as_deref() == Some("단풍실은 12명입니다."));
b.publish_result(&owner).await?;
let request = RunRequest::new(&thread, "office")
    .run_id("choose-room")
    .message(question)
    .wait_for([&a, &b]);
let result = rt.run(request).await?.wait().await?;
let tasks = rt.wait_tasks(&thread, [&a, &b], &owner).await?;
```

[전체 코드](../../examples/handbook/src/bin/runtime-tasks.rs)

**Python**

```python
a = await rt.start_task(
    thread, "office", pine, by=owner, inherit_context=True, publish_result=True,
)
b = await rt.start_task(thread, "office", maple, by=owner)
review = await b.wait()
if review.result != "단풍실은 12명입니다.":
    raise RuntimeError("단풍실 정원을 확인할 수 없습니다.")
await b.publish_result(by=owner)
run = await rt.run(
    thread, "office", messages=[question], run_id="choose-room", wait_for=[a, b],
)
result = await run.wait()
first, second = await rt.wait_tasks(thread, [a, b], by=owner)
```

[전체 코드](../../examples/handbook/python/runtime-tasks.py)

공유 대화에는 **질문 A → 질문 B → 답 B → 답 A → 질문 C** 순서로 기록된다. 답은 공개한 순서로 보인다. 마지막 모델 입력에는 12명과 8명이 들어가고, A의 첫 답인 10명과 추가 지시 원문은 들어가지 않는다.

## 여러 Task를 기다리는 두 가지 방법

- `wait_tasks`는 지정한 모든 Task가 종료되면 성공·실패·취소·만료를 포함한 스냅숏을 **입력 순서**로 돌려준다. 일부만 성공했을 때 무엇을 공유할지 앱이 판단할 수 있다. 모두 성공해야 두 답을 공개하고 싶다면 자동 공개를 끄고 상태를 확인한 뒤 공개한다.
- `run`의 `wait_for`는 지정한 Task가 모두 `completed`일 때만 C를 접수한다. 하나라도 실패·취소·만료되면 `INVALID_ARGUMENT`로 반환한다. 작업을 기다리는 것만으로 비공개 답이 모델 입력에 들어가지 않는다. 질문 작성자나 `requested_by`로 원래 요청자를 지정한다.

두 호출은 같은 대화와 요청자에 속한 핸들 또는 ID를 받는다. 중복 ID와 다른 대화·사용자의 작업은 거절한다. `starts_after`는 같은 실행 범위의 선행 Run 하나에 적용한다.

대기는 **C의 입력과 실행을 저장하기 전**에 호출자 쪽에서 진행한다. 실행 자리를 차지하지 않는다. 대기 호출을 취소해도 A와 B는 계속된다. 앱 재시작 뒤에도 C를 보내야 하면 앱이 두 Task ID와 C의 입력, 고정 `run_id`를 보관한다. 같은 Store에서 그 ID로 대기를 다시 요청한다. 이미 접수한 C는 같은 `run_id`로 재전송하면 중복 실행되지 않는다. [메모리와 MySQL에서 재접속과 재전송을 확인하는 테스트](../../crates/stonetread/tests/teams/conversation.rs)

기존 팀은 새 옵션이 모두 꺼진 상태로 읽는다. 모든 워커를 업그레이드한 뒤 새 옵션을 사용한다. 사용자 정의 저장소에서 공개 질문을 함께 접수하거나 결과를 공유하려면 `TeamStore::save_team_with_message`를 구현한다. 기본 구현은 이 두 방식의 접수를 거절한다.

## 독립 루트 Task의 의존 관계 {#task-graph}

두 자료를 따로 조사한 뒤 두 결과를 모두 사용할 수 있을 때만 검토를 맡긴다고 하자. 앱은 `TaskGraph`에 작업별 이름과 선행 조건을 등록하고, 상태가 바뀔 때마다 현재 관측값을 한 번씩 전달한다. Rust와 Python은 같은 Rust 구현으로 다음 동작을 계산한다.

```rust
use stonetread::task::{TaskAction, TaskGraph, TaskNode, TaskObservation};
use stonetread::TaskStatus;

let graph = TaskGraph::new([
    TaskNode::new("notes"),
    TaskNode::new("calendar"),
    TaskNode::new("review").after(["notes", "calendar"]),
])?;
let plan = graph.plan([
    ("notes", TaskObservation::task(TaskStatus::Completed)),
    ("calendar", TaskObservation::task(TaskStatus::Completed)),
    ("review", TaskObservation::pending()),
], 2)?;
assert_eq!(plan.steps[2].action, TaskAction::Start);
```

```python
from stonetread.task import TaskGraph, TaskNode, TaskObservation

graph = TaskGraph([
    TaskNode("notes"),
    TaskNode("calendar"),
    TaskNode("review", after=("notes", "calendar")),
])
plan = graph.plan({
    "notes": TaskObservation("completed"),
    "calendar": TaskObservation("completed"),
    "review": TaskObservation("pending"),
}, max_active=2)
assert plan.steps[2].action == "start"
```

그래프에는 비어 있지 않은 고유한 노드 키를 사용한다. 노드 순서와 관계없이 없는 선행 작업, 중복 연결, 자기 참조, 순환을 거절한다. `contains`로 키를 확인하고 `requires("review", "notes")`로 직간접 선행 관계를 조회한다. 평가하려면 등록한 모든 노드의 현재 상태가 필요하다.

| Rust 동작 | Python 값 | 앱에서 처리할 일 |
| --- | --- | --- |
| `Start` | `start` | 기존 예약과 충돌하지 않는지 확인하고 작업별 요청 ID와 원래 입력을 먼저 저장한다. |
| `Wait` | `wait` | 선행 작업, 실행 한도, 자원 점유, 진행 중인 Task 또는 미확인 예약을 대조한다. |
| `Cancel` | `cancel` | 기존 `task_handle`에 중단을 요청하고 실제 종료를 확인한다. 중단할 대상을 찾으려고 새 Task를 시작하지 않는다. |
| `Skip` | `skip` | 예약하지 않은 작업을 종료로 기록하고 다음 평가에 `skipped`를 전달한다. |
| `Settled` | `settled` | 이미 확인한 종료 상태를 유지한다. |

- **실행 한도**는 이미 예약한 작업과 대기·승인 대기를 포함한 미종료 루트 수로 계산한다. 워커의 실행 슬롯 수와는 별개다. 여유가 있으면 등록 순서대로 시작한다. 한도가 0이면 새 시작만 멈춘다. 담당자가 잠시 바쁘면 `available(false)` 또는 `available=False`를 전달해 다른 작업이 먼저 시작하도록 한다.
- **선행 조건**은 모든 선행 Task가 완료되고 결과를 사용할 수 있어야 충족된다. 실패·취소·만료 또는 `usable(false)`인 완료 결과는 그 경로의 후속 작업을 차단한다. Python에서는 `TaskObservation(snapshot, usable=False)`로 지정한다. 도구 효과가 불명확하거나 결과의 열람 권한이 사라졌는지는 앱이 확인한다. 그래프는 결과 본문을 후속 작업으로 전달하지 않는다.
- **중단**은 노드별 `stop(true)` 또는 `stop=True`, 전체 `graph.stop_all(observations)`로 표현한다. 취소 요청 중인 작업도 종료가 확인될 때까지 한도를 차지한다. 중단 의사를 저장해 다음 평가에도 반영한다. 모든 노드의 종료가 확인되면 Rust의 `plan.is_settled()`, Python의 `plan.settled`가 참이다.
- **복구**할 때는 앱이 최초 요청 ID, 대상, 지시문과 [작업별 기한](collaboration.md#time-limits)을 포함한 옵션을 유지한다. 접수 응답을 잃었으면 `reserved`로 두고 기존 요청을 대조한다. 다른 워커도 평가할 수 있으므로 같은 상태 판본에 한 번만 예약을 반영한다. 그래프 자체는 실행·저장·재시도를 수행하지 않는다. [Jobs](jobs.md)로 다시 평가할 때도 같은 요청 ID와 최신 상태를 사용한다.
- **상태 수집**은 권한을 확인한 대화에서 `watch_tasks`와 `task_handle`을 사용한다. 최초 요청에 연결한 루트만 골라 Rust에서는 `TaskObservation::from_snapshot(&snapshot)?`, Python에서는 `TaskObservation(snapshot)`으로 넘긴다. 같은 루트를 두 노드에 연결하거나 자식 스냅숏을 넘기면 거절한다. 결과 확정이 남았으면 그동안 `reserved`를 유지한다.

[SDK 통합 시험](../../crates/stonetread/tests/task_graph.rs)과 [Python 시험](../../crates/stonetread-py/tests/test_task_graph.py)에서 재접속, 접수 재전송과 중단 확인을 함께 검증한다.

### 한 자원을 공유하는 독립 작업 {#exclusive-resource}

인쇄소에서 지도와 사진은 같은 스캐너를 사용하고 라벨은 별도 프린터에서 출력한다. 동시 실행 한도가 2이면 지도 스캔과 라벨 출력이 먼저 시작된다. 지도 스캔이 실패해도 사진 스캔은 진행한다. 지도를 읽어야 하는 색인 작업에만 `after`를 지정한다.

```rust
use stonetread::task::{TaskAction, TaskGraph, TaskNode, TaskObservation};

let graph = TaskGraph::new([
    TaskNode::new("map").exclusive("flatbed"),
    TaskNode::new("photo").exclusive("flatbed"),
    TaskNode::new("labels").exclusive("printer"),
    TaskNode::new("index").after(["map"]),
])?;
let plan = graph.plan(
    ["map", "photo", "labels", "index"].map(|id| (id, TaskObservation::pending())),
    2,
)?;
assert!(plan.steps[1].ready);
assert_eq!(plan.steps[1].action, TaskAction::Wait);
assert_eq!(plan.steps[2].action, TaskAction::Start);
```

```python
from stonetread.task import TaskGraph, TaskNode, TaskObservation

graph = TaskGraph([
    TaskNode("map", exclusive="flatbed"),
    TaskNode("photo", exclusive="flatbed"),
    TaskNode("labels", exclusive="printer"),
    TaskNode("index", after=("map",)),
])
state = {key: TaskObservation("pending") for key in ("map", "photo", "labels", "index")}
plan = graph.plan(state, max_active=2)
assert [step.action for step in plan.steps] == ["start", "wait", "start", "wait"]
```

노드에 선택적으로 자원 키 하나를 지정한다. 노드 이름과 같은 식별자 규칙을 적용한다. 공백 없는 출력 가능 ASCII 1~128바이트이며 대소문자를 구분한다. 키를 생략하면 자원 제한 없이 기존 선행 조건과 전체 한도를 적용한다.

- **이미 점유한 자원**은 선언 순서와 관계없이 먼저 반영한다. 예약, 승인 대기, 취소 요청을 포함한 미종료 작업은 자원을 계속 차지한다. 복구 시 같은 키에 여러 작업이 이미 진행 중이면 모두 한도에 세고 모두 끝날 때까지 같은 키로 새로 시작하지 않는다.
- **시작할 작업**은 각 빈 자원에서 선행 조건과 `available`을 만족하는 첫 번째 노드다. 전체 한도에 여유가 있어야 한다. 자원을 기다리는 노드도 `ready`가 참일 수 있다. 앱은 `action`이 시작을 가리킬 때만 예약한다.
- **적용 범위**는 이번 그래프의 관측값에 한정된다. 다른 그래프나 프로세스에는 잠금이 생기지 않는다. 앱은 복구 시 같은 키와 노드 순서를 사용한다. 여러 워커가 같은 판본으로 계산하면 한 계획의 시작 예약만 원자적으로 반영하고 다른 워커는 최신 상태를 다시 읽는다.

[인쇄소 예제](../../examples/handbook/src/bin/print-shop.rs)는 스캔 취소가 확정된 뒤 사진 스캔을 시작하고 지도 색인을 건너뛴다.

```sh
cargo run --locked --offline --manifest-path examples/handbook/Cargo.toml --bin print-shop
```
