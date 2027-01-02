---
sidebar_label: 위임 승인
description: StoneTread 0.3.0에서 독립 Task와 하위 Agent의 도구 승인을 선택적으로 켜는 방법과 열람 권한, 재개, 만료, AG-UI 재전송, 업그레이드를 설명한다.
---

# 위임한 작업의 도구 승인

민수가 “지영에게 회의록을 보내 줘”라고 요청한다. 비서가 메일 Agent에게 맡긴 `send_mail`에 승인이 필요하다. **위임 승인을 켜면** 승인자가 수신자와 본문을 확인한 뒤 발송을 결정한다. 허용하면 저장한 호출을 이어서 실행한다. 거절하거나 기한이 지나면 앱에서 어떤 호출이 빠졌는지 확인할 수 있다.

[실행 예제](#example) · [기존 동의 재사용](#model) · [열람과 답변](#security) · [0.2.x에서 업그레이드](#upgrade)

## 0.3.0 기본 동작 {#decision}

| 항목 | 처리 규칙 |
| --- | --- |
| 기본 동작 | `delegated_approvals(false)`가 기본이다. 앱이 켜면 독립 Task와 하위 Agent가 사람에게 물을 수 있다. |
| 대화에서 받은 허용 | 새 Task의 `reuse_thread_grants(false)`가 기본이다. 위임 승인을 켜도 기존 대화의 허용 범위는 그대로다. |
| 보여 줄 사람 | 계정 소유자가 있으면 소유자, 없으면 요청자다. 목록·카드 열람과 실제 답변을 따로 검사한다. |
| 기다리는 시간 | 독립 Task는 사람을 기다린 시간만큼 실행 기한을 최대 24시간 연장한다. 명시한 `task_timeout`은 넘지 않는다. 일하는 형제 Task와 워커 임대 시간은 계속 흐른다. |
| 완료의 의미 | Task의 종료 상태와 도구별 실행 결과를 함께 제공한다. 같은 도구를 세 번 호출했다면 세 건을 구분한다. |
| 재접속 | 같은 AG-UI 요청은 처음 끝난 곳에서 다시 끝난다. 지금 볼 수 없는 카드의 내용은 다시 보내지 않는다. |

`start_task`는 대화와 별도로 진행하는 **독립 Task**를 만든다. `spawn_agent`와 `followup_task`로 생긴 하위 Task도 이 규칙을 따른다. `delegate_task`는 부모가 결과를 기다리는 **하위 Agent**를 실행한다. 두 방식 모두 도구를 승인할 수 있지만 대기 시간과 결과를 전달하는 경로가 다르다.

## 0.2.x에서 확인한 문제 {#summary}

[0.2.1](https://github.com/budeul-ai/stonetread/commit/2846b7c9aed6300d3a856e7bc850cfeee7148eb9)에서 같은 요청자와 Agent, 같은 승인 키로 모의 메일 도구를 한 번씩 호출했다. 사전 허용은 `NewGrant`로 등록했다. 아래는 Rust SDK, MemoryStore와 ScriptedProvider로 확인한 아홉 가지 결과다. 두 설정을 모두 끄면 이 동작을 유지한다.

| 호출 경로 | 허용 없음 | 이 대화에서 허용 | 모든 대화에서 허용 |
| --- | --- | --- | --- |
| 일반 대화 | 승인 질문 1건, 실행 0회 | 실행 1회 | 실행 1회 |
| `delegate_task` | 거절, 하위 Run은 `Succeeded` | 실행 1회 | 실행 1회 |
| `start_task` | 거절, Task는 `Completed` | 거절, Task는 `Completed` | 실행 1회 |

[승인 조회](https://github.com/budeul-ai/stonetread/blob/2846b7c9aed6300d3a856e7bc850cfeee7148eb9/crates/stonetread-engine/src/tools.rs#L457-L469)는 하위 Agent에게 부모 대화의 범위를, Task에는 독립 실행 범위를 사용한다. [호출 판단](https://github.com/budeul-ai/stonetread/blob/2846b7c9aed6300d3a856e7bc850cfeee7148eb9/crates/stonetread-engine/src/tools/step.rs#L227-L264)은 두 경로 모두 맞는 허용이 없으면 질문을 만들지 않고 `Denied`를 기록한다. 모델이 이 결과를 읽고 최종 답을 내면 Run은 성공할 수 있다. 앱이 업무 상태만 보면 메일 발송 여부를 놓친다.

## 앱에서 쓰는 방법 {#example}

먼저 [Rust](../../examples/handbook/src/bin/runtime-task-approval.rs)와 [Python](../../examples/handbook/python/runtime-task-approval.py) 예제로 두 수신자 중 하나만 허용해 본다. 외부 모델이나 메일 계정 없이 저장소 루트에서 실행할 수 있다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin runtime-task-approval
uv run --locked --project examples/handbook python examples/handbook/python/runtime-task-approval.py
```

두 프로그램은 `업무 완료 · 모의 발송 1건, 거절 1건`을 출력한다.

도구 작성자는 기존 `#[tool(approval)]`, `Approval`, `gate`, `ToolsetPolicy`를 그대로 쓴다. 다음은 요청자가 모든 질문에 직접 답할 수 있는 Rust 앱의 예다. `builder`에는 저장소, 모델, 협업을 켠 메일 Agent가 등록돼 있다. `show_card`는 앱이 승인자의 실제 선택을 받아 `Answer`를 만든다.

```rust
let rt = builder.delegated_approvals(true).build().await?;
let task = rt.start_task(TaskRequest::new(&thread, "mail", &me, "mail-1", "지영에게 회의록을 보내 줘")).await?;

while let Some(questions) = task.wait_for_questions(&me).await? {
    for question in questions {
        let answer = show_card(&question).await?;
        match rt.answer(&thread, [answer], &me).await {
            Ok(_) => {}
            Err(e) if e.code() == ErrorCode::QuestionNotPending => continue,
            Err(e) => return Err(e),
        }
    }
}
let done = task.wait().await?;
let calls = task.tool_outcomes(&me).await?;
show_result(done, calls);
```

### 응답할 질문을 사용자 기준으로 조회하기

`questions_for`는 로그인한 사용자의 호출 승인, 호출에 앞서 필요한 입력과 재시도 질문을 생성 순으로 가져온다. 연결 소유자가 있으면 그 사람에게, 없으면 요청자에게 보여 준다. `ask_user` 같은 일반 대화 입력, 클라이언트 도구와 자식의 내부 대기는 목록에 포함하지 않는다. 질문과 별도로 실행 기록·결과에 대한 열람 권한을 확인한다.

```rust
let page = runtime.questions_for(&me).await?;
for question in &page.items {
    if let Some(context) = page.task_context(question) {
        // 호스트가 원 요청과 현재 열람 권한을 대조할 자료다.
        let _ = (&context.root_id, &context.root_request_id, &context.context_agents);
    }
}
let pending = runtime.questions_for(&me)
    .thread(&thread)
    .kind(QuestionKind::Approval)
    .limit(30)
    .await?;
if let Some(cursor) = &page.next {
    let more = runtime.questions_for(&me).after(cursor).await?;
}
```

`thread`는 대화와 그 대화에서 위임한 일, `run`은 실제 질문이 발생한 실행, `task`는 정확히 그 Task, `agent_instance`는 앱이 지정한 담당자로 범위를 좁힌다. 필터는 교집합으로 적용한다. 같은 자식의 후속 업무는 새 Task ID를 받는다. `questions_for`에는 진행 중인 대화가 없어도 되며 단발 실행의 질문도 조회한다.

- 첫 페이지의 기본 크기는 30개다. `limit`에는 1~100을 지정한다. `items`가 비어 있어도 `next`가 있으면 같은 사용자·필터로 다음 페이지를 가져올 수 있다. 여러 Runtime을 함께 표시할 때는 원천별로 소비한 마지막 항목의 `cursor_after(index)`를 사용한다. 인덱스는 0부터 시작한다.
- 커서는 SDK와 호스트 사이의 위치 정보다. 서버는 세션·테넌트·원천을 확인하고 클라이언트에는 서버가 발급한 참조만 전달한다. 페이지 사이에 승인·만료·철회된 질문은 사라질 수 있다.
- 맞춤 `may_view_question` 또는 `may_answer` 콜백이 있으면 모든 응답자를 미리 알 수 없다. 이때 서버가 접근을 허용한 `thread`나 `run`을 지정해야 한다. 목록 조회는 가상의 답으로 승인 정책을 시험하지 않는다.
- 제출할 때 원래 카드와 질문이 발생한 Run을 보존한다. 실행 권한, 연결 소유자와 답변 내용을 다시 검사하고 같은 제출의 재전송에는 같은 요청 ID를 쓴다.

`page.task_context(question)`은 원 요청자가 조회한 Task 질문에만 추가 조회 없이 근거를 제공한다. `root_request_id`는 루트 접수 키로, 기존 자료에 키가 없으면 `None`이다. `context_agents`는 `TaskHandle::context_agents`와 같은 기준으로 위임한 상위 Agent와 실제로 전달받은 보고의 작성자를 포함한다. 후속 업무에서 이어진 보고도 확인한다. 일반 Run, 다른 계정 소유자에게만 보이는 승인 카드, 변경된 질문에는 근거를 제공하지 않는다.

근거는 해당 페이지를 조립한 시점에만 유효하다. 호스트 내부에서만 쓰고 브라우저나 모델에 보내지 않는다. 같은 조회에서 대화·루트·활성 상태·판본이 유지된 경우에만 팀 상태를 재사용한다. 중단·삭제·기한과 응답 권한은 계속 검사한다. 예제는 `examples/handbook/src/bin/circulation-inbox.rs`에서 실행할 수 있다.

```python
from stonetread import Answer

async def task_approvals(thread, me):
    return await rt.questions_for(me, thread=thread, kind="approval")

async def decide(card, me, request_id, approved):
    if not isinstance(approved, bool) or card.kind != "approval":
        raise ValueError("승인 여부를 선택해 주세요.")
    answer = Answer.approve(card.id) if approved else Answer.reject(card.id)
    await rt.run_handle(card.run_ref).answer_once(
        [answer], by=me, request_id=request_id
    )
```

`card`는 서버가 권한을 확인한 SDK 카드다. 질문 ID만 받아 다른 실행으로 응답을 보내면 안 된다. `task.wait_for_questions`는 특정 업무의 질문을 기다리고, `questions_for`는 현재 사용자에게 보여 줄 페이지를 즉시 읽는다.

## 질문과 기존 동의의 범위 {#model}

두 설정은 독립적이다. 다음 표는 실행할 Agent·키·계정·요청자가 일치하고, 더 엄한 정책과 모든 대화에 적용되는 허용이 없는 경우다.

| Runtime의 `delegated_approvals` | Task의 `reuse_thread_grants` | 유효한 대화 허용 있음 | 대화 허용 없음 |
| --- | --- | --- | --- |
| 꺼짐 | 꺼짐 | 거절 | 거절 |
| 켜짐 | 꺼짐 | 질문 | 질문 |
| 꺼짐 | 켜짐 | 실행 | 거절 |
| 켜짐 | 켜짐 | 실행 | 질문 |

- **일반 대화와 하위 Agent**는 기존 대화 범위를 유지한다. 하위 Agent는 자신에게 발급된 허용만 사용한다. 부모 Agent의 허용이 자식에게 넘어가지 않는다. 대화 없이 실행한 경우에도 기존 실행 범위를 유지한다.
- **독립 Task**는 앱이 `request.reuse_thread_grants(true)`로 대화 허용 재사용을 선택할 수 있다. 선택은 그 Task 트리 안에서만 유효하다. 모델이 부르는 `start_task`로는 켤 수 없다. 새 루트 Task는 매번 기본값으로 시작한다.
- **일반 승인 기억 선택지**는 Task에서 대화 허용 재사용을 끄면 이번 한 번만 제공한다. 켜면 해당 도구가 제안한 상한까지 선택할 수 있다. `Remember::Thread`는 일을 맡긴 원래 대화에 저장해 `grants`와 `revoke_grant`에서 관리한다. 저장한 정책 원문과 화면에 제안할 선택지를 구분해 실행 직전에는 원래 정책과 대조한다. 제안하지 않은 기억 범위는 `REMEMBER_NOT_OFFERED`로 거절한다. 이미 발급된 `always`는 두 설정과 무관하게 기존 일치 조건을 따른다.
- **자원별 승인**은 Rust의 `request.reuse_resource_grants(true)`와 `RememberOffer::for_resource`를 함께 사용한다. 동일 대화의 루트 Task만 이 승인을 사용할 수 있다. 일반 대화 승인과 독립적으로 선택하며 기본값은 꺼짐이다. [적용 조건과 예제](permissions.md#resource-grants)
- **무인 작업**에는 `request.refuse_questions(true)` 또는 `Subagent::refuse_questions(true)`를 적용한다. 자식은 상위의 거절 설정을 풀 수 없다. `delegate_task`, `spawn_agent`, `followup_task`에서 대상 설정도 확인한다. 이 옵션은 질문만 차단한다. 특정 행동 자체를 막으려면 `gate`에서 거절한다.
- **허용 재검사**는 [기존 승인 규칙](permissions.md)을 따른다. 도구와 Runtime 정책 중 더 엄한 판단을 적용한다. 기억 가능한 승인에만 Grant를 조회한다. 키·대상·요청자·기간·철회를 확인하고 `any_requester`는 명시한 경우에만 적용한다. 사람의 입력값과 재실행 결정은 Grant로 대신할 수 없다. 실행 직전 일반 Grant가 사라지면 같은 질문 허용 규칙을 다시 적용한다. 이미 선택한 자원 Grant가 실행 대기 중 만료·철회되면 해당 호출은 재질문 없이 거절한다.

예를 들어 야간 보고에는 `request.refuse_questions(true)`를 쓴다. 사람이 그 대화에서 미리 허용한 호출까지 사용하려면 앱이 여기에 `.reuse_thread_grants(true)`를 명시한다. 설정을 바꿔도 이미 열린 질문을 저절로 승인하지 않는다.

## 공개 API {#api}

다음은 Rust의 주요 서명이다. 새 레코드와 상태의 `#[non_exhaustive]` 처리는 [전환 안내](#upgrade)를 참고한다.

```rust
impl RuntimeBuilder {
    pub fn delegated_approvals(self, enabled: bool) -> Self;
    pub fn may_view_question<F, Fut>(self, check: F) -> Self
    where
        F: Fn(PendingQuestion, Author) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: MayAnswerOutput;
}
impl TaskRequest {
    pub const fn refuse_questions(self, enabled: bool) -> Self;
    pub const fn reuse_thread_grants(self, enabled: bool) -> Self;
    pub const fn reuse_resource_grants(self, enabled: bool) -> Self;
}
impl Subagent {
    pub fn refuse_questions(self, enabled: bool) -> Self;
}
impl Runtime {
    pub fn questions_for(&self, by: &Author) -> QuestionsFor;
}
impl PendingQuestion {
    pub fn run_ref(&self) -> RunRef;
}
impl TaskHandle {
    pub async fn wait_for_questions(&self, by: &Author)
        -> Result<Option<Vec<PendingQuestion>>>;
    pub async fn tool_outcomes(&self, by: &Author) -> Result<Vec<TaskToolOutcome>>;
}
pub struct CallOrigin {
    pub thread: Option<ThreadId>,
    pub task: Option<String>,
    pub subagent: Option<RunId>,
    pub path: Vec<AgentKey>,
}
impl CallOrigin { pub fn is_delegated(&self) -> bool; }
impl ToolContext { pub fn origin(&self) -> &CallOrigin; }
impl PendingQuestion {
    pub fn default_may_answer(&self, by: &Author) -> bool;
    pub fn new(id: QuestionId, kind: QuestionKind, agent: AgentKey, run_id: RunId) -> Self;
}
```

- `TaskStatus::WaitingInput`은 Rust의 새 상태다. 저장 형식과 Python, AG-UI의 상태 값은 `waiting_input`이다. 질문을 남긴 Run의 `Interrupted`와 구분한다.
- `PendingQuestion.origin`과 `ToolContext::origin()`은 엔진이 저장한 출처를 사용한다. `thread`는 일을 맡긴 원래 대화, `task`는 실제로 물은 Task ID, `subagent`는 하위 Agent의 첫 Run ID다. `path`는 위임한 순서대로 Agent 키를 담는다. 앱이 직접 맡기면 `[mail]`, 비서가 맡기면 `[assistant, mail]`이다. 모델 입력이나 화면의 메타데이터로 출처를 바꾸지 않는다.
- 위임된 실행에서 `conversation_id()`는 계속 `None`이다. 원래 대화를 확인하는 도구와 `gate`는 `cx.origin().thread.as_ref()`를 쓴다. 대화 ID만으로 도구 접근을 허용하지 않는다.
- `questions_for`는 대화와 그 대화에서 맡긴 작업의 열린 질문을 생성 시각과 질문 ID 순으로 돌려준다. `blocking && gates_call`인 승인, 정책 입력, 재실행 질문만 포함한다. `wait_for_questions`는 해당 Task와 그 자식에서 볼 수 있는 질문을 기다린다. 답하지 않고 다시 부르면 같은 질문을 주고 Task 종료 시 `None`을 준다. `task.wait()`와 `wait_tasks`는 종료까지, `RunRequest::wait_for`는 기존 선행 작업 조건이 결정될 때까지 기다린다.
- Python은 `Runtime(..., delegated_approvals=False, may_view_question=...)`, `questions_for`, `wait_for_questions`, `tool_outcomes`, `q.origin`, `ctx.origin`, `q.default_may_answer(by)`, `agui.interrupt(q)`를 제공한다. 두 Task 시작 API에 `refuse_questions`와 `reuse_thread_grants`를, `Subagent`에 `refuse_questions`를 추가한다. Python의 출처 필드는 `thread_id`, `task_id`, `subagent_run_id`, `path`, `is_delegated`다.

## 누가 볼 수 있고 누가 답할 수 있나 {#security}

앱은 로그인한 사용자를 `by`로 넘기고 해당 화면과 대화에 대한 접근권을 확인한다. 대화 밖의 계정 소유자에게 승인 화면을 열어 줄 때는 그 질문에 대한 접근만 따로 허가한다. 요청 본문에서 받은 사용자 ID나 출처를 신뢰하지 않는다.

| 단계 | 기본 판단 | 앱이 바꿀 때 |
| --- | --- | --- |
| 목록, 대기 API, 개별 카드와 재전송 | 계정 소유자, 없으면 요청자 | `may_view_question(question, by)`로 열람 권한을 정한다. |
| 위임 질문에 답변 | 열람할 수 있는 계정 소유자, 소유자가 없으면 열람할 수 있는 요청자 | `may_answer(question, answer, by)`로 제출한 답 자체를 검사한다. |
| 도구 실행 직전 | 저장한 호출과 현재 도구·정책·소유자·승인 조건을 대조한다. | 앱의 `gate`도 다시 적용한다. |

예를 들어 감사 담당자는 인자를 읽고 거절만 할 수 있다. 열람을 허용하고 실제 답이 거절일 때만 `may_answer`에서 허용한다. 목록을 만들 때 가상의 승인이나 빈 입력으로 `may_answer`를 호출하지 않는다. 기존에 `may_answer`에서 관리자를 추가했더라도 열람 대상은 자동으로 늘지 않는다. 기존 정책이 기본 대상의 열람까지 제한해야 한다면 위임을 켜기 전에 같은 제한을 `may_view_question`에도 적용한다.

콜백은 여러 번 호출될 수 있다. 오류나 시간 초과가 생기면 목록에서 숨기고 답은 `ANSWER_NOT_ALLOWED`로 거절한다. 권한 콜백은 DB 잠금을 잡기 전에 하고, 저장할 때 질문의 출처·상태·기한과 실행 대상이 그대로인지 다시 본다. 앱의 로그와 알림에는 인자, 입력값, 계정 정보, 승인 문구를 싣지 않는다.

### 전달 경로와 공개 범위 {#responsibility}

- 대화 `subscribe`, `respond_thread`, `snapshot`과 그룹 방에는 위임 질문 원문을 싣지 않는다. 대화의 Task 이벤트에는 기존 ID·Agent·상태만 담는다. `watch_tasks`와 `subscribe_task`는 요청자 전용이다. 비공개 도구 이벤트에도 인자가 있을 수 있어 서버가 허용한 값만 화면에 내보낸다. 요청자라는 이유로 계정 소유자의 승인 카드를 받지는 않는다.
- `run.wait()`와 observer는 인증 사용자를 인자로 받지 않는 서버 API다. 원문을 방에 전달하지 않는다. `q.origin.is_delegated()`인 항목은 제외하고 로그인한 사람의 목록에서 다시 읽는다. 푸시 알림은 질문 ID로 중복을 제거한다. 새 기기와 `DispatchHandle`을 쓰는 화면도 목록에서 복구한다.
- 앱은 `WaitingInput`에서도 목록 갱신을 계속한다. 실행 중인 Task의 텍스트 스트림만 읽으면 승인 요청을 놓칠 수 있다. 자식이 물으면 부모 상태가 그대로일 수 있어 자식의 변경도 관찰한다. 공개 답을 자동 게시할 때는 모델이 요약한 결과에 비공개 인자가 포함되지 않는지 앱이 확인한다.

### 답변 처리 {#usage}

`answer(&thread, answers, &by)`는 일의 출처와 질문 ID를 대조한다. 일치하는 실행 범위를 하나로 확정할 수 없으면 쓰지 않는다. 위임 답변은 한 번에 **같은 실행 범위에서 같은 Run이 남긴 질문**에 대한 답만 받는다. 다른 Task·하위 Agent·일반 대화의 답을 섞으면 `INVALID_ARGUMENT`로 쓰기 전에 거절한다. 앱이 여러 작업을 한 화면에서 처리할 때는 작업별로 호출하고 성공한 항목만 지운다. 기존 일반 대화 답변의 묶음 처리는 유지한다.

- 같은 묶음은 전부 검사한 뒤 한 트랜잭션으로 반영한다. 동시에 두 사람이 답하면 먼저 저장한 답이 이긴다. 다른 대화, 알 수 없는 질문, 이미 닫혔거나 기한에 도달한 질문에는 `QUESTION_NOT_PENDING`을 반환한다. 앱은 새 목록을 조회한다. 보관·삭제된 원래 대화는 각각 `THREAD_ARCHIVED`, `THREAD_DELETED`로 중단한다.
- Task의 질문에는 독립 범위의 후속 Run 핸들을, 하위 Agent의 질문에는 결과를 기다리는 부모의 핸들을 반환한다. `RunHandle::answer`는 질문을 낸 정확한 Run을 지정한다. 대화 없이 위임했으면 `RunRef::standalone_child`에 하위 Agent의 첫 Run ID와 질문 Run ID를 준다.
- 계정 소유자가 답해도 작업 요청자는 바뀌지 않는다. 승인 전용 화면에는 처리 여부만 돌려준다. 서버가 받은 핸들로 읽을 수 있는 부모 대화나 Task 본문을 승인자에게 전달하지 않는다.

## 호출별 결과 {#outcomes}

`Completed`는 Task가 마지막 답을 냈다는 뜻이다. 메일 두 건 중 한 건만 발송된 경우도 표현할 수 있도록 `tool_outcomes`는 이름을 합치지 않고 호출별 최신 상태를 돌려준다. `run_id`는 호출을 만든 Run의 ID다. 다른 Run이 승인 뒤에 실행하더라도 이 ID와 `tool_call_id`는 유지된다.

```rust
pub struct TaskToolOutcome {
    pub origin: CallOrigin,
    pub run_id: RunId,
    pub tool_call_id: ToolCallId,
    pub tool: String,
    pub effect: ToolEffect,
    pub toolset: Option<String>,
    pub status: ToolCallStatus,
    pub reason: Option<ToolOutcomeReason>,
}
```

해당 Task와 자식의 Run을 실제 소속으로 좁힌 뒤 호출 생성 시각, Run ID, 호출 ID 순으로 정렬한다. `followup_task`가 인스턴스를 재사용해도 이전 업무의 호출을 섞지 않는다. 요청자 확인은 `subscribe_task`와 같다. 호출 인자, 거절 사유 원문, 계정과 도구 출력은 포함하지 않는다. 대기 중인 상태도 현재 값으로 표시한다.

**도구가 할 수 있는 일**은 호스트가 등록한다. `effect`는 이 선언을 호출을 만든 Run에 고정한다. `toolset`은 실행 위치와 당시 목록에서 확인한 도구 모음의 이름이다. 도구를 바꾸거나 제거해도 이미 끝난 호출의 분류를 다시 추정하지 않는다.

| Rust `ToolEffect` | Python·JSON | 선언하는 내용 |
|---|---|---|
| `ReadOnly` | `read_only` | 자료 조회 |
| `IsolatedExecution` | `isolated_execution` | 일회성 격리 환경에서 실행 |
| `WorkspaceChange` | `workspace_change` | 보존하는 작업 공간의 파일이나 상태 변경 |
| `ExternalChange` | `external_change` | 외부 자료 발행·변경 |
| `OperationalChange` | `operational_change` | 실행 중인 서비스나 인프라 변경 |
| `Unknown` | `unknown` | 미선언, 이전 기록, 지원하지 않는 분류 |

Rust에서는 `Tool`과 `ToolsetTool` 또는 각각의 빌더에 `.effect(ToolEffect::ReadOnly)`를 붙인다. MCP와 `ScriptedToolset`의 빌더에서는 `.effect("publish", ToolEffect::ExternalChange)`처럼 모음 이름을 제외한 도구 이름을 사용한다. Python의 `@tool(effect="read_only")`, `Tool.function(..., effect="read_only")`와 `McpToolset(..., effects={"publish": "external_change"})`도 같은 규칙을 쓴다. 구성 파일을 읽을 때도 호스트가 `McpToolset.from_config(data, effects=...)`로 별도 지정한다.

분류를 지정해도 게이트·승인·재시도 정책이 바뀌지 않는다. 모델의 입력, 클라이언트의 도구 정의, MCP 서버의 힌트는 분류의 근거로 쓰지 않는다. 이전 호출에 승인한 뒤 다른 분류로 바뀌었다면 재검사에서 실행을 거절한다. `effect=unknown`은 분류를 모른다는 뜻이고, `reason=result_unknown`은 실제 반영 여부를 모른다는 뜻이다. 예를 들어 발행 도구가 접수만 확인했다면 호출이 성공했어도 최종 발행은 외부 기록에서 확인해야 한다.

저장은 기존 Run의 비공개 Agent 스냅숏을 사용한다. DB 스키마 변경은 없다. 이전 스냅숏과 효과 필드가 없는 호출 결과는 `Unknown`으로 읽는다. Rust의 `AgentSnapshot`과 `ToolCallRecord` 생성 형식은 유지한다. Python 결과에는 기본값이 있는 필드를 끝에 추가했다. 일반 Run을 조회할 때는 호출을 만든 스냅숏의 `tool_declaration(&call.name, call.runs_on)`으로 같은 내용을 얻는다.

0.3.10부터 새로 준비한 실행에서 SDK의 `read_skill`과 `read_skill_file`은 `ReadOnly`로 기록한다. [회의록 양식 예제](../../examples/handbook/src/bin/packaged-skill.rs)에서 보듯이 읽기 승인이 필요하면 여전히 사용자의 답변을 기다린다. 스킬을 읽고 활성화된 도구는 각각 자신의 선언을 사용한다. 이전 기록이나 같은 이름의 외부 도구는 이름만으로 분류하지 않는다.

| 도구 상태 | `reason`의 예 | 화면에 표시할 의미 |
| --- | --- | --- |
| `AwaitingApproval` / `Approved` | 없음 | 실행 전 최초 동의 대기 또는 승인 후 실행 대기 |
| `AwaitingApproval` / `Approved` | `ResultUnknown` | 이전 응답을 잃어 원본 확인 또는 재시도 결정을 기다리거나 재시도가 승인된 뒤 다음 실행을 기다림 |
| `Succeeded` | 없음 | 실행 성공 |
| `Rejected` | `UserRejected` | 사용자가 거절함 |
| `Expired` | `QuestionExpired` | 답변 기한이 지남 |
| `Denied` | `QuestionsDisabled`, `NoApprover`, `QuestionLimit`, `InsufficientTime` | 승인이 필요했으나 질문할 수 없었음 |
| `Denied` 또는 `Failed` | `PolicyDenied`, `RecheckFailed` | 처음부터 정책이 막았거나 실행 직전 조건이 달라짐 |
| `Cancelled` | `Cancelled` | 작업이 중지됨 |
| `Failed` | `ToolFailed` | 도구 실행 오류 |
| `Unknown` 또는 재실행 여부가 끝내 확인되지 않은 호출 | `ResultUnknown` | 이미 실행됐을 수 있어 확인 필요 |

재실행을 거절하거나 재실행 질문이 만료돼도 최초 실행의 효과는 불명확할 수 있다. 이때 `ResultUnknown`을 우선한다. 과거 기록에서 세부 사유를 복원할 수 없으면 `reason`을 비워 둔다. 모델의 답변이나 오류 문장을 파싱해 판단하지 않는다.

## 원 호출과 저장된 응답을 대조하는 방법 {#result-references}

[도서관 예제](../../examples/handbook/src/bin/library-pickup.rs)는 예약 도서 출고를 승인한 뒤 런타임을 다시 열어 기기의 스캔과 출고 기록을 대조한다. 저장소 루트에서 아래 명령으로 실행한다.

```sh
cargo run --offline --locked --manifest-path examples/handbook/Cargo.toml --bin library-pickup
```

앱이 먼저 요청자를 인증하고 대화, 연결, 대상 자료의 현재 권한을 확인한다. 권한을 회수했으면 아래 원문 조회를 호출하지 않는다. 저장한 참조 자체에는 열람 권한이 없다.

1. `task.tool_outcomes(&owner).await?`로 업무와 하위 업무의 상태를 확인한다. 일반 실행의 원 호출 한 건은 `run.tool_call(&id).await?`로 읽는다. 두 조회 모두 호출 인자와 결과 본문을 반환하지 않는다.
2. 허용된 자료 한 건만 `task.tool_result(&owner, &entry).await?` 또는 `run.tool_result(&id, Some(&owner)).await?`로 읽는다. 요청자 없는 실행은 `None`을 넘긴다. SDK는 호출을 만든 실행, 호출 순서와 인자, 응답 순번, 승인 표시, 실행 연결을 대조한다. 다른 요청자는 거절하며 거절·만료·결과 불명이나 출처가 맞지 않는 호출에는 검증한 결과가 없다.
3. 재조회용으로 `result.reference`만 보관한다. 처음 조회한 `ToolResultRef`의 `run`으로 핸들을 열고 `pointer.resolve(&run, Some(&owner)).await?`를 호출한다. 같은 저장소에 원문이 남아 있고 판본이 일치해야 한다. 응답이 바뀌거나 사라졌으면 확인을 보류한다. 조회 실패가 재실행 사유가 되지는 않는다.

여러 호출의 결과를 함께 확인할 때는 `run.tool_results(&requester).await?` 또는 `task.tool_results(&requester).await?`를 쓴다. 두 API 모두 요청자를 먼저 인증하고, 앱에서 해당 범위의 비공개 원문을 읽을 권한을 확인한 뒤 호출한다. Run은 원 요청과 그 승인을 이어 처리한 실행, Task는 해당 업무와 하위 업무를 읽는다. 다른 요청이나 같은 담당자의 후속 업무가 같은 저장 공간을 써도 별도 업무의 호출을 섞지 않는다.

각 항목은 `(RunToolOutcome, Option<VerifiedToolResult>)`다. 거절·중단·대기·결과 불명과 대조에 실패한 응답은 호출 정보와 함께 `None`으로 남는다. 원 호출이 누락되거나 요청자의 실행 연결을 확인할 수 없으면 전체 조회를 거절한다. 조회 시점 이후의 호출은 포함하지 않으므로 업무 종료도 확인한다. [도서관 예제](../../examples/handbook/src/bin/library-pickup.rs)는 함께 요청한 두 건 중 승인된 한 건의 결과만 사용한다.

성공 응답의 `requested_by`는 원 요청자이고 `agent_instance`는 호스트가 지정한 담당자다. `connection`에는 원 호출에 고정된 연결 ID와 소유자가, `target`에는 고정된 실행 대상이 들어 있다. 연결과 대상은 독립적으로 생략할 수 있다. 두 값과 승인 주체를 현재 서비스 정책에 다시 대조한 뒤 허용된 내용만 공개한다.

`VerifiedToolResult.arguments`와 `content`는 저장된 문자열이다. 저장 전에 적용한 출력 제한도 그대로 반영된다. 이 값은 공개 화면이나 로그에 그대로 옮기지 않는다. 승인한 사람과 요청자가 다를 수 있으므로 앱에 필요한 승인자 조건은 `approved_by`로 확인한다. 실제 외부 반영 여부와 응답의 업무상 의미도 앱이 판단한다.

`run.relations().await?` 또는 `RunRelations::load(store, &scope).await?`는 한 실행 범위에서 당시의 관계를 읽는다. `ancestors(&id)`는 자신부터 `continues`를 역순으로 따라간다. `downstream(&ids)`는 시작점, 후속 실행과 같은 dispatch의 모든 단계를 포함한다. 자료 열람권을 회수할 때 이 범위를 사용할 수 있다. 단순한 실행 순서인 `starts_after`는 제외한다. 같은 dispatch라는 사실만으로 다른 단계가 해당 호출에 응답했다고 볼 수 없다.

기기 결과는 실행 밖에서 들어온 응답이므로 `result_run_id`가 없다. SDK는 해당 호출의 기기 질문에 답이 기록됐는지 확인한다. 앱은 기기 응답을 받은 시점에 제출자를 인증한다. 응답을 읽고 다음 차례를 실행한 Run은 실행 관계에서 확인한다.

원본 참조는 당시 저장된 에이전트 키와 정의 판본도 함께 대조한다. 앱이 그 뒤에 정의를 바꿔도 저장한 원본 자체는 바뀌지 않는다. 새 정의로 이전 자료를 다시 볼 수 있는지는 앱이 판단한다.

대화를 보관해도 기존 자료를 볼 권한이 있는 사용자는 저장된 결과를 읽을 수 있다. 조회 도중 대화가 삭제되면 SDK는 응답을 반환하기 직전에 상위 대화의 삭제 상태를 다시 확인한다. 삭제된 대화에서 실행한 Task나 하위 Agent의 결과와 실행 관계도 공개하지 않는다. 같은 문자열을 ID로 쓰는 독립 실행은 저장된 상위 연결이 없으므로 영향을 받지 않는다. 앱은 열람할 때마다 현재 권한을 확인하고, 이미 보관한 실행 관계는 대화가 바뀌면 다시 읽는다.

## 서버 도구가 실행을 시작했는지 확인 {#tool-dispatch}

도구 호출의 응답이 없어도 이미 서버가 작업을 시작했을 수 있다. [박물관 반납 예제](../../examples/museum/examples/return_check.rs)는 반납 대장을 확인한 뒤 원래 보낸 인자와 승인자를 별도로 대조한다.

인증한 요청자의 대화·도구·자료 접근 권한을 확인한 서버에서만 `task.tool_dispatch(&owner, &entry).await?`를 호출한다. Python에서는 `await task.tool_dispatch(entry, by=owner)`를 쓴다. `entry`에는 같은 Task 핸들의 `tool_outcomes`에서 방금 조회한 항목을 전달한다.

- 원 호출에 시작 기록이 없으면 `None`이다. 조회하는 사이 상태가 바뀌었거나 확인할 수 없으면 오류가 발생한다. 어느 경우에도 자동 재전송하지 않는다.
- `ToolDispatch`는 서버가 실행을 시작할 때 기록한 인자, 연결, 고정 대상과 최근 실행의 승인 방식·Grant ID·재시도 횟수를 담는다. Rust에서는 `admission`, Python에서는 `allowed_by`, `grant_id`, `retries`로 확인한다. `approved_by`는 처음 호출을 명시적으로 승인한 기록을 대조한 경우에만 제공한다.
- 원 요청자와 다른 소유자의 연결, 다른 Task의 실행 또는 클라이언트 도구는 이 조회로 읽을 수 없다. 상위 Task는 자신의 하위 Task를 읽을 수 있다. 같은 인스턴스에 다시 위임해도 이전 Task의 호출을 읽는 권한은 부여되지 않는다.
- 실행 시작과 외부 반영 여부는 별개다. 응답 본문은 성공한 경우에만 `tool_result`로 읽는다. 응답이 유실되면 아래 원본 확인 절차를 사용한다. 동시 변경을 막으려면 외부 서비스에서도 동일 요청을 한 번만 반영해야 한다. 인자나 연결 정보를 모델과 화면에 공개하지 않는다.

## 승인한 호출의 응답이 유실됐을 때 원본 조회 {#retry-observation}

박물관에서 반납을 요청한 뒤 응답이 끊기면, 같은 물품을 다시 접수하기 전에 반납 대장을 읽을 수 있다. 대장에 기록이 있어도 처음 보낸 요청이 처리됐는지는 단정할 수 없다. 원 호출의 상태는 `Unknown`으로 유지하고 현재 대장에서 확인한 사실을 별도 기록한다.

```sh
cargo run --offline --locked --manifest-path examples/museum/Cargo.toml --example return_check
cargo test --offline --locked --manifest-path examples/museum/Cargo.toml --example return_check
```

### 재전송 없이 원본만 확인하기

동적 Toolset에서 `allows_unknown_retry()`가 `false`이면 응답이 유실된 호출을 다시 보내지 않는다. 이 중 원본을 독립적으로 조회할 수 있는 동작에만 앱이 다음과 같이 표시한다.

```rust
let member = ToolsetTool::builder("return_folio")
    .observe_only_on_unknown()
    .build();
```

루트 또는 자식 Task의 계정 소유자(지정하지 않았으면 요청자)가 이번 한 번만 승인했고 승인 시점과 실행 시점의 도구 목록이 모두 이 동작에 원본 조회를 허용해야 한다. 요청자와 승인자가 다르면 두 목록의 도구·연결 ID·소유자도 일치해야 한다. 서버가 보내는 도구 설명과 힌트에는 이 권한이 없다. 기억한 동의·자동 허용에는 적용되지 않는다. 부모가 자식의 질문을 받으면 `question.origin.task`에 해당하는 핸들을 연다. 원본 확인은 그 Task에서만 가능하다. 도구가 `cx.forbid_unknown_retry()`를 호출하면 확인을 기다리지 않고 미확인으로 끝난다.

확인 대기는 기존 `QuestionKind::Retry`로 저장한다. 앱은 `question.is_observation_only()`가 참이면 **원본 확인 중** 상태와 **확인 대기 중단** 동작만 표시한다. `Answer::reject`로 대기를 끝낼 수 있다. `Answer::approve`나 사용자가 보낸 조회 결과는 거절한다. 재접속해도 원래 대기와 만료 시각이 유지된다. 거절·중단·만료 뒤에는 늦게 도착한 원본을 적용하지 않는다.

같은 Task 안에서 모델이 새 호출 ID로 다시 요청하면 앱은 `cx.inspect_attempt(name, &args).await?.prior_unknown`과 원 서비스 기록을 대조한다. 인자가 다른 요청까지 같은 변경인지 판단하는 책임은 앱에 있다. [검사 범위와 동시 전송 제한](permissions.md)을 참고한다.

### 원본 대조와 재개

1. 앱이 요청자를 인증한다. 요청자가 직접 승인한 서버 또는 Toolset 호출에서 처음 `Retry` 질문이 생기면, 그 Task의 `retry_target(&owner, &question)`으로 당시의 인자·계정·실행·전송 구간을 읽는다. 요청자와 Toolset 소유자가 다르면 아래의 `RetryAccess`를 사용한다. 이 값은 서버에서만 사용한다. 자동 허용, 기억한 동의, 기기 도구, 이미 재시도한 요청은 지원하지 않는다.
2. 앱이 현재 접근 권한을 확인하고 원 서비스에서 승인한 대상을 읽는다. 확인 대상이 여럿이거나 판본이 다르면 확인을 보류한다. 재전송 여부를 이 조회로 결정하지 않는다. 모델 출력이나 사용자가 제출한 JSON을 관찰로 받아들이지 않는다.
3. 서버가 판본과 같은 Task의 모델이 읽어도 되는 최소한의 내용으로 `ToolObservation::new(revision, content)`를 만든다. 판본은 영문자·숫자·`-_.:`로 1~128바이트, 내용은 최대 8,192바이트다. 자격이나 원문 파일은 담지 않는다.
4. 앱이 원 계정, 자원, 권한과 판본을 다시 확인한 뒤 `reconcile_retry(&owner, &target, &observation)`을 호출한다. SDK는 원 승인과 재시도 질문의 열람권을 확인한다. 질문을 닫고 같은 Task를 이어 가며, 다른 미결 질문이 있으면 그 답을 기다린다. 동시에 도착한 취소·만료·답변이 먼저 확정되면 대조를 적용하지 않는다. 성공 후 같은 입력을 다시 보내면 `true`를 돌려주고 추가 실행을 예약하지 않는다.
5. `tool_observation(&owner, &outcome)`은 원 호출과 관찰의 연결을 대조한다. 일반 도구 응답을 읽는 `tool_result`에는 해당 호출의 성공 결과가 생기지 않는다. 앱이 지금도 열람 권한이 있는지와 업무 목표를 충족했는지를 별도로 판단한다.

### 요청자와 Toolset 소유자가 다를 때

방문자가 회의실을 요청하고 캘린더 소유자가 한 번 승인했다. 앱이 현재 두 사용자의 권한과 원 연결을 확인한 뒤 `RetryAccess::delegated(&visitor, &owner, connection_id)`를 만든다. 위 세 메서드에서 `&owner` 자리에 이 값을 쓴다. 클라이언트가 제출한 ID나 질문에 적힌 계정만으로 권한을 판단하지 않는다. [독립 실행 예제](../../examples/handbook/src/bin/reservation-receipt.rs)는 예약 서비스가 응답을 잃는 경우를 재현한다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin reservation-receipt
```

- 고정 실행 대상이 있으면 매번 앱이 현재 설정에서 `ToolTarget`을 다시 확인한다. 소유자가 직접 승인했다면 `RetryAccess::from(&owner).target(&venue)`, 다른 소유자가 승인했다면 `RetryAccess::delegated(&visitor, &owner, connection_id).target(&venue)`를 전달한다. 대상이 바뀌거나 누락되면 원 호출 조회·관찰 기록·재조회가 모두 거절된다.
- `delegated_approvals(true)`와 해당 기능을 지원하는 저장소를 사용한다. SDK는 최초 요청자, 단회 승인자, 계정 소유자, 연결 ID, 정확한 Task·호출과 두 실행의 저장 목록을 대조한다. 앱은 조회·기록·재조회마다 현재 권한을 확인한다. 연결이 폐기되거나 주체가 달라졌다면 확인을 중단한다.
- 승인자인 소유자가 두 질문을 모두 볼 수 있는지 검사한다. 요청자 한 명으로 승인 자료를 얻거나, 승인자 한 명으로 타인의 업무 이력을 읽을 수 없다. 일반 `Retry`와 원본 확인 전용 대기를 모두 지원한다.
- 기본 설정에서는 다른 소유자가 승인한 도구의 인자와 관찰을 재개한 모델에 넣지 않는다. `may_view_question`이 요청자에게도 원 승인과 재시도 질문을 모두 허용할 때만 같은 Task의 모델이 그 인자와 관찰을 받는다. 앱은 그 범위에서 공개 가능한 자료만 관찰로 제출한다.

일반 사용자 메시지, 공개 스트림, 다음 업무의 입력과 요약에는 비공개 관찰 행을 넣지 않는다. 모델이 이미 답변에 인용한 문장과 별도 저장한 보고의 공개 여부는 앱이 관리한다. 앱의 권한 변경과 외부 저장소의 갱신이 서로 다른 트랜잭션이면, 앱은 같은 권한 판본을 유지하는 동안만 대조 결과를 적용하고 공개 직전에도 다시 검사한다.

모든 워커가 이 경로를 이해하는 버전으로 교체된 뒤에 활성화한다. 이전 워커는 닫힌 재시도 질문을 중단으로 처리할 수 있다. 사용자 정의 저장소는 [저장 규칙](storage.md)을 함께 지원해야 한다.

## 독립 Task의 중단과 재개 {#task-states}

한 Task에서 질문을 낸 Run을 R, 답을 받은 뒤 같은 차례를 이어 가는 Run을 C라고 하자. 사람을 기다리는 동안 실행 슬롯과 R의 워커 임대를 잡고 있지 않는다.

```text
Task T    Running ────── WaitingInput ────── Queued ─── Running ─── Completed
Run R     도구 판단 ──── Interrupted
저장소                   질문 저장 ─── 답 또는 만료와 후속 실행 예약
Run C                                      대기 ────── 재검사와 실행
```

1. **중단**  R의 종료, 질문, 호출의 `AwaitingApproval` 전환과 observer 알림을 함께 저장한다. 중지 요청이 앞섰으면 취소로 확정한다. 스케줄러는 질문을 읽을 수 있게 된 뒤에만 해당 Task에 `WaitingInput`을 쓰고 이벤트를 보낸다. 이미 모든 질문이 닫혔다면 대기 상태를 건너뛴다. 부모의 자식 대기 상태 `Waiting`과 구분한다.
2. **답변**  첫 답이나 만료가 질문을 닫고 C를 함께 예약한다. 같은 차례에서 동시에 나온 질문은 C 하나를 공유한다. 모두 닫히기 전에는 시작하지 않는다. 거절과 만료는 호출하지 않은 사유를 모델에 돌려준다. `steer`는 열린 카드의 인자를 고치지 않고 다음 차례에 전달한다.
3. **재개**  스케줄러는 R에 열린 질문이 있으면 대기하고, 없으면 최초 후속 Run을 찾는다. C가 있으면 Task가 가리키는 Run을 C로 옮긴다. C가 먼저 시작하면 같은 버전 검사로 직접 옮긴다. 질문도 C도 없으면 취소 기록을 확인한다. 기록이 불완전하면 재조회하고 실행하지 않는다. R의 사용량과 마지막으로 집계한 Run을 함께 저장해 중복 합산을 막는다.
4. **실행 직전**  현재 Task와 Run의 소속, 취소와 기한, 워커의 소유권을 검사한다. 저장된 인자, 정책 지문, 연결 계정과 소유자, Skill과 도구 연결을 재검사한다. 승인된 호출을 조건부로 `Running`으로 바꾼 워커만 실행한다. `Approved`와 `Running`은 서로 다른 상태다.
5. **취소와 인계**  Task 상태 반영이 늦어도 R의 질문과 예약된 C까지 찾아 닫는다. 대화 보관·삭제도 같다. 이미 시작한 외부 작업은 취소 후에도 효과가 남을 수 있다. 결과를 알 수 없을 때는 기존 [재실행 규칙](permissions.md)을 적용한다. 일반 승인 재전송은 재실행 동의로 해석하지 않는다. `cancel_foreground`는 독립 Task를 취소하지 않는다.

로컬 알림으로 스케줄러를 깨우고, 알림 유실은 주기적 검사로 복구한다. 사람만 기다리는 Task의 복구 확인 간격은 최대 1분을 목표로 한다. 중지한 Run과 후속 Run을 모두 정리한 뒤에 인스턴스를 재사용한다.

## 실행 기한과 승인 기한 {#clock}

기준 시각은 Store가 제공한다. **작업마다 실제로 사람 때문에 진행할 수 없었던 시간만 뺀다.** 다른 작업의 승인 때문에 트리 전체의 시계를 정지하지 않는다.

| 항목 | 계산 규칙 |
| --- | --- |
| 개별 승인 질문 | 도구의 `expires_in`, Runtime의 `limits.question_timeout`, 기본 24시간 순으로 첫 지정값을 쓴다. 남은 승인 대기 한도와 상위 작업의 최종 기한을 넘길 수 없다. |
| 독립 Task | [전체 기한](collaboration.md#time-limits)을 명시하면 승인 대기를 포함해 그 기한에 종료한다. 생략하면 원래 실행 기한에 인정한 대기 시간을 최대 24시간 더한다. 자식은 상위의 최종 기한도 넘지 못한다. |
| 부모가 `wait_agent`로 대기 중 | `all`이면 기다리는 자식 중 하나라도 승인 때문에 멈춘 동안, `any`이면 남은 대상 모두가 그렇게 멈춘 동안만 부모의 대기 시간과 실행 기한을 연장한다. 이 규칙은 상위로 이어진다. |
| 그 밖의 시간 | 실행 중인 부모와 형제, 메시지만 기다리는 작업, 워커 임대, 공유 업무 임대, Grant 유효 기간에는 실제 시간이 흐른다. 단계·토큰·메시지 한도는 그대로다. |

예를 들어 전체 기한을 생략하고 실행 시간을 30분으로 정한 Task가 10분 일한 뒤 2시간 동안 승인자를 기다리면 실행 시간은 20분 남는다. 같은 시각에 시작한 형제 Task가 계속 일했다면 원래 30분 기한을 적용한다. 한 Task에서 여러 승인을 거쳐도 총 경과 시간은 이 예에서 24시간 30분을 넘지 않는다.

- R이 `Interrupted`로 끝난 시각부터 마지막 질문이 닫힌 시각까지 계산한다. 마지막 질문이 만료되면 스케줄러가 처리한 시각 대신 저장된 만료 시각을 쓴다. 부모는 실제로 해당 자식을 기다린 구간과 겹치는 시간만 인정한다. 겹치는 대기는 한 번만 센다. 메시지나 추가 지시로 부모가 깨어나면 그 시점에 연장을 멈춘다. 답변 뒤 워커를 기다리는 시간은 실행 시간에 포함한다.
- 기한과 누적 연장, 현재 대기 시작 시각을 저장한다. 자식의 실제 기한은 자기 기한과 부모의 유효 기한 중 이른 값이다. 저장소 시각이 기한에 도달하면 만료 처리가 늦어져도 새 답을 받을 수 없다. 부모가 먼저 종료되면 자식도 중지한다. 기한이 지났거나 대기 한도가 소진됐으면 새 질문을 열지 않는다. 만료가 이미 확정된 호출은 늦게 들어온 승인으로 실행하지 않는다.
- 스케줄러는 저장된 종료·답변 시각 순으로 기한 안에 끝난 Run과 대기 구간을 먼저 반영하고 만료를 판단한다. `steer`, 취소, 팀 명령, Run 시작이 먼저 기한을 발견해도 같은 계산을 거친다. 이 과정에서 새 Run을 먼저 시작하지 않는다. 처리 지연 때문에 제때 끝난 결과를 잃지 않는다.
- 공유 업무의 임대가 풀렸으면 이전 토큰으로 완료할 수 없다. 임대가 필요한 동작은 재개 전에 소유권과 세대를 다시 확인한다. 워커 교체는 기존 임대 검사와 인계 절차를 따른다.

### 질문 반복 제한 {#ask-limit}

같은 작업에서 세 번 연속 거절되거나 한 질문이 답 없이 만료되면 이후 일반 승인과 입력 질문을 열지 않는다. 한 단계에 승인이나 입력이 하나라도 있으면 거절 횟수를 초기화한다. 없으면 만료를 먼저 보고 거절 건수를 합산한다. 요청자의 새 지시를 실제로 읽을 때 다시 물을 수 있다. 재실행 질문은 별도로 처리하며 기한과 질문 금지 설정을 지킨다. 유효한 Grant와 정책 거절은 질문 한도보다 먼저 판단한다.

## 부모가 기다리는 하위 Agent {#delegate-task}

`delegate_task`의 부모는 같은 대화에서 결과를 기다린다. 독립 Task의 기한 연장을 적용하지 않는다.

- 질문 기한은 설정된 유효 시간과 **부모가 기다릴 남은 시간의 절반** 중 짧은 값이다. 기본 30분이면 첫 질문은 최대 15분이다. 다음 질문은 그때 남은 시간으로 다시 계산한다. 절반이 60초 미만이면 묻지 않는다. 요청자와 계정 소유자가 모두 없고 앱도 승인자를 정하지 않았으면 즉시 거절한다.
- 하위 Agent의 `Interrupted`는 중간 상태다. [부모에게 결과를 전달하는 처리](https://github.com/budeul-ai/stonetread/blob/main/crates/stonetread-engine/src/subagents.rs)는 최종 성공·실패·취소일 때만 예약한다. 부모는 최초 하위 Run ID로 이어지는 Run을 추적하고, 마지막 Run의 결과 또는 오류를 한 번만 받는다.
- `run.wait()`는 열려 있는 하위 질문을 담은 `Interrupted`를 반환한다. 승인하면 부모의 핸들로 이어 간다. 답이 없으면 만료 후 같은 핸들로 다시 기다릴 수 있다. 다른 요청자가 보낸 대기 메시지에는 이 질문을 돌려주지 않는다. 관리용 부모 Run의 `Succeeded`만으로 자식의 완료를 판단하지 않는다.
- 부모를 취소하면 자식의 질문과 후속 Run을 닫는다. 자식만 취소하면 부모에게 취소 결과를 보낸다. 중단한 하위 Run과 아직 시작하지 않은 후속 Run에 대한 취소도 같은 처리를 거친다. 중복 취소는 추가 결과를 만들지 않는다.

## AG-UI 요청과 재접속 {#agui}

**같은 POST를 다시 보내면 처음 전달한 응답의 종료 위치를 유지한다.** 그 뒤 승인자의 권한이 바뀌어도 후속 응답을 붙이지 않는다. 대화 이벤트를 이어 읽을 때는 SSE 커서를 쓴다.

| 담당 | 책임 |
| --- | --- |
| `ag-ui-rust` | [`Interrupt.subagent_run_id`와 `RunOutcome`](https://github.com/KimSoungRyoul/ag-ui-rust/blob/036104f8a3c1a8c7691112fcdf8c2341a9b74325/crates/ag-ui/src/outcome.rs), [`Suspended.interrupt_ids`](https://github.com/KimSoungRyoul/ag-ui-rust/blob/036104f8a3c1a8c7691112fcdf8c2341a9b74325/crates/ag-ui/src/event/subagent.rs), [`resume`](https://github.com/KimSoungRyoul/ag-ui-rust/blob/036104f8a3c1a8c7691112fcdf8c2341a9b74325/crates/ag-ui/src/input.rs#L64)의 표현과 이벤트 순서 검사. 고정한 `ag-ui 1.0.0-alpha.4`로 표현할 수 있다. |
| StoneTread | 원래 요청과 실행을 연결하고, 공개할 질문을 고르고, 응답 종료 위치를 저장하고, 재전송과 새 답변을 구분한다. |
| 앱 | 사용자를 인증하고 카드와 상태를 표시한다. 재접속하면 현재 질문 목록으로 이미 닫힌 카드의 버튼을 비활성화한다. |

### 전송 경로

- **하위 Agent**의 질문은 `respond_run`과 커서 없는 AG-UI 1.0 `respond`에서 전달한다. 한 응답에는 하위 Agent 하나의 한 Run에서 나온 질문만 담는다. 여러 자식이 물으면 열람할 수 있는 질문을 생성 시각과 ID 순으로 고르고 나머지는 다음 응답이나 목록에서 받는다. 부모가 직접 물은 질문이 있으면 기존 부모 카드가 먼저다.
- **독립 Task**는 `WaitingInput` 상태를 알리고, 실제 카드와 답변은 `questions_for`와 `answer`로 처리한다. `agui::interrupt(&question)`와 Python `agui.interrupt`가 카드 모양을 만든다. Task 질문을 대화 `resume`에 넣으면 `INVALID_ARGUMENT`다.
- **하위 Agent에 대한 답**은 새 `runId`의 `resume`으로 보낸다. `cancelled` 항목은 건너뛰고 열린 질문을 유지한다. 거절은 `resolved`와 `approved: false`다. 기존 이력은 다시 보낼 수 있다. 위임 답과 다른 실행 범위의 답, 새 사용자 메시지나 새 Client Tool 결과를 한 요청에 섞으면 쓰기 전에 거절한다. `receive`, `agui::accept`, `agui::accept_with`, `respond_thread`, `agui::dispatch`도 위임 답을 해석할 때 같은 검사와 원자적 저장을 거친다.

```text
요청 A     RUN_STARTED
           SUBAGENT_STARTED       subagentRunId=S, parentToolCallId=P
           SUBAGENT_FINISHED      suspended, interruptIds=[Q]
           RUN_FINISHED           interrupt, id=Q, subagentRunId=S, toolCallId=C

요청 B     새 runId, resume에 Q의 답
           RUN_STARTED
           SUBAGENT_STARTED       subagentRunId=S
           SUBAGENT_FINISHED      success
           delegate_task 호출과 결과 전달 (P)
           부모의 최종 답
           RUN_FINISHED           success
```

부모가 맡긴 `delegate_task`의 호출 ID는 `P`이고 실제 승인을 요청한 자식 도구의 호출 ID는 `C`다. `resume`에는 질문 ID `Q`를 쓴다. 위임 승인을 켜면 `respond_run`은 자식의 시작·중단을 바로 알리고, 부모의 위임 호출 이벤트는 결과와 함께 보낸다. 이 순서로 Rust 클라이언트는 서버에서 실행 중인 위임을 자신이 답해야 할 Client Tool로 처리하지 않는다. 대화 구독의 기존 이벤트 순서는 유지한다.

열린 다른 하위 Agent도 `RUN_FINISHED` 전에 `suspended`로 닫는다. 다른 사람의 질문 ID는 포함하지 않는다. `metadata.stonetread.origin`에는 허용된 카드에 한해 `threadId`, `taskId`, `path`를 해당하는 만큼 넣는다. 화면은 저장된 호출의 원문과 계정, 실행 Agent를 구분해 표시한다.

### 처음 응답이 끝난 위치를 고정하는 방법

[기존 응답 기록](https://github.com/budeul-ai/stonetread/blob/2846b7c9aed6300d3a856e7bc850cfeee7148eb9/crates/stonetread-store/src/receipt.rs#L607-L634)의 `ResponseBoundary`는 요청 **접수 시점**의 대화 이벤트 순번과 열린 질문을 보관한다. 하위 Agent가 **접수 뒤** 별도 실행 범위에서 만드는 질문은 `ResponseBoundary.end`에 참조로 저장한다.

1. `respond_run`은 대화, 요청 `runId`, 인증한 요청자, Agent와 제출 내용을 기존 접수 기록과 대조한다. 기록된 요청과 충돌하면 거절한다. 위임 `resume`은 질문을 닫고 후속 Run을 예약하고 요청을 기록하는 일을 한 트랜잭션에서 처리한다. 같은 요청은 미결 여부를 검사하기 전에 기존 접수 기록으로 식별한다. 이미 저장한 답을 재적용하지 않는다.
2. 최초로 응답을 끝낼 때 **종료 프레임을 전송하기 전**에 종료 위치를 요청 기록에 한 번만 저장한다. `ResponseEnd`에 부모 Run과 마지막 이벤트 순번, 하위 실행 범위와 질문 Run, 해당 응답에서 공개할 질문 ID를 담는다. `interruptIds`를 포함한 `SUBAGENT_FINISHED`도 이 결정이 저장된 뒤에만 전송한다. 인자와 카드 본문은 복사하지 않는다. 같은 요청을 두 워커가 처리하면 먼저 커밋한 결정을 함께 사용한다. 저장 실패 시 성공이나 카드로 응답을 확정하지 않는다.
3. 같은 요청을 재전송하면 저장된 위치까지만 읽는다. 과거에 선택한 카드의 **현재 열람 권한**만 다시 검사한다. 이후 허용된 질문을 원래 응답에 추가하거나 후속 Run까지 따라가지 않는다. 권한을 잃었으면 해당 질문 ID·본문·인자를 제외한다. 공개할 질문이 하나도 남지 않으면 `RUN_ERROR(ANSWER_NOT_ALLOWED)`로 그 자리에서 응답을 끝낸다. 실제 작업과 저장된 답은 바꾸지 않는다. 빈 `interrupts`를 보내지 않는다.
4. 처음부터 다른 사람만 볼 수 있는 질문이면 카드 없이 하위 Agent를 `suspended`로 닫고 접수한 요청은 `RUN_FINISHED(success)`로 끝낸다. 이 종료는 요청 접수를 뜻한다. 실제 완료는 이후 부모의 결과로 확인한다. 같은 요청을 다시 보내도 카드가 추가되지 않는다.
5. 새 `runId`는 현재 상태로 판단한다. 이미 닫힌 위임 질문에 새 답이 도착하면 `QUESTION_NOT_PENDING`을 반환한다. 같은 요청의 재전송은 저장된 결과를 따른다. 새 기기에서는 목록으로 미결 질문을 조회하고, 완료된 질문은 원래 응답에 보이더라도 다시 승인하지 않는다. 필요한 이력이 지워졌으면 재생할 수 없음을 알리고 새 조회로 복구한다.

| 검증 상황 | 기대 결과 |
| --- | --- |
| A의 카드를 B가 승인한 뒤 A 재전송 | A는 원래 카드 위치에서 끝난다. B의 결과를 A에 붙이지 않는다. |
| A의 재전송 전에 `may_answer`만 변경 | 카드 열람은 유지한다. 새 답변은 변경된 권한으로 검사한다. |
| A의 재전송 전에 `may_view_question` 철회 | 숨긴 카드와 연결 ID가 본문·메타데이터에 남지 않는다. 스트림은 닫힌다. |
| 답변 커밋 직후 전송을 잃고 B 재전송 | 하나의 후속 Run과 동일한 결과를 받는다. 승인된 도구를 다시 시작하지 않는다. |
| SSE 구독을 다른 워커에서 재개 | 같은 범위의 마지막 이벤트 순번 다음부터 읽는다. 카드와 답변을 새로 만들지 않는다. |

## 저장과 복구 {#storage}

기존 JSON과 실행 기록을 확장한다. **0.2.x에서 추가 SQL 마이그레이션은 필요 없다.** 구형 JSON에는 기본값을 적용한다.

| 저장 위치 | 0.3.0에서 추가한 내용 | 기존 데이터 처리 |
| --- | --- | --- |
| `st_questions.body` | `origin`, 이 질문에서 실제로 허용한 기억 선택지 | 원래 실행 범위와 저장된 요청을 확인한다. 위임 관계를 확인할 수 없으면 대화에 노출하지 않는다. |
| `st_agent_teams.state` | 일을 시작한 Agent, 요청 옵션, Task별 기한·대기 시작과 누적 시간·거절 횟수·마지막으로 집계한 Run | 기존 기한 유지, 추가 시간 0, 새 기능 꺼짐 |
| Run의 설정과 `SubagentSnapshot` | 위임 질문 허용 여부와 하위 거절 설정, 출처 복원에 필요한 참조 | 새 위임 질문을 만들지 않는다. |
| 도구 호출과 결과 메시지 | 기존 상태와 `result_seq`를 사용한다. `Denied`의 세부 사유는 엔진이 쓴 결과 메시지의 구조화된 메타데이터로 함께 저장한다. | 근거가 있는 상태만 사용한다. |
| `st_response_receipts.receipt` | 기존 접수 정보, 위임 답변을 식별할 정보, 선택한 응답 종료 위치 | 기존 요청은 기존 재생 규칙을 따른다. |

- 새로운 JSON 필드마다 `#[serde(default)]`를 둔다. 같은 `request_id`로 다시 접수하면 원래 요청자·Agent·지시문과 `refuse_questions`, `reuse_thread_grants`까지 비교한다. 새 워커의 설정만으로 이전 작업에 권한을 더하지 않는다. 이미 저장된 질문은 닫을 수 있어야 한다.
- 대화와 위임 실행을 함께 바꿀 때는 원래 대화, 필요한 팀 레코드, 위임 실행 범위 순으로 잠근다. 답변·만료·취소가 같은 순서를 사용한다. 대화 보관·삭제가 먼저 확정됐다면 새 후속 Run을 예약하지 않는다. 질문 ID만으로 다른 범위의 호출을 실행하지 않는다.
- 질문 저장과 Run 종료, 답변과 후속 Run 예약, 중단된 하위 Agent의 취소와 부모 통지, AG-UI 위임 답과 요청 접수는 각각 함께 커밋한다. Task 상태는 버전 검사로 갱신하고, 충돌하면 다시 읽는다. 기존 [워커 인계와 쓰기 순서](runtime.md)를 지킨다.
- 목록은 해당 대화에 연결된 미결 질문과 활성 작업으로 좁힌다. 결과 조회는 요청자와 Task에 속한 Run만 읽는다. [#34](https://github.com/budeul-ai/stonetread/pull/34)의 작업별 조회를 활용한다. 오래된 대화의 모든 완료 이력을 질문마다 읽지 않는다.
- 사용자 정의 Store는 `delegated_questions`로 원래 대화와 연결된 질문을 읽고, 위임 답과 접수 기록을 함께 저장하며, `finish_response`로 최초 종료 위치를 한 번만 확정해야 한다. 이 기능을 모두 구현한 뒤 `supports_delegated_approvals`에서 `true`를 반환한다. 지원하지 않는 저장소에서는 위임 승인을 켠 Runtime의 시작과 `reuse_thread_grants`를 켠 Task의 접수를 거절한다.

## 0.2.x에서 업그레이드 {#upgrade}

- Rust 앱은 `TaskStatus::WaitingInput`을 처리하고 `match`에 향후 상태를 받을 분기를 둔다. 테스트 질문은 `PendingQuestion::new`로 만든다. `QuestionBody`, `SubagentSnapshot`, `ResponseBoundary` 등 공개 타입을 직접 생성하는 코드와 [사용자 정의 Store](#storage)를 점검한다.
- Python 앱은 `waiting_input` 상태를 구분한다. `question.origin`과 `ctx.origin`은 `CallOrigin`이며 위임 경로 `path`는 문자열 튜플이다. [Python 사용법](python-bindings.md)
- 새 상태를 이해하지 못하는 워커와 혼용하지 않는다. 저장소 백업 후 기존 워커를 종료하고 같은 버전으로 교체한다. 기존 작업·미결 질문·응답 기록의 복구를 확인한 뒤 앱별로 켠다. 새 승인 요청을 중단할 때는 먼저 설정을 끄고 기존 질문을 처리하거나 취소한다. 새 상태가 남은 DB에 구버전 바이너리를 바로 연결하지 않는다.
- 처음에는 두 설정을 끈 상태에서 동작을 확인한다. 승인 목록과 답변 경로가 있는 앱부터 `delegated_approvals`를 켠다. 하위 Agent에게 직접 승인이 필요한 일을 맡길 수 있다는 안내는 질문이 허용된 경우에만 모델에 제공한다. 대화에서 받은 과거 허용을 적용할 Task는 별도로 고른다. 자동 작업은 `refuse_questions`와 호출 결과 조회를 함께 사용한다.

## 변경 시 검증할 동작 {#order}

[설계 검토](https://github.com/budeul-ai/stonetread/pull/30)에서 정한 검증 범위다. SDK에 통합한 시나리오는 [위임 승인 테스트](https://github.com/budeul-ai/stonetread/tree/main/crates/stonetread/tests/delegated_approvals)를 참고한다.

| 순서 | 구현 범위 | 먼저 통과할 검증 |
| --- | --- | --- |
| 1 | 0.3.0 호환성 기준, 호출별 결과, 진단 로그와 `Agent::permissions()`의 Toolset 승인 표시 | 기존 거절 테스트 3건과 위 9가지 동작, 같은 도구의 성공과 거절 구분, 과거 데이터 읽기 |
| 2 | `CallOrigin`, 열람과 응답 정책, 질문 허용과 Task의 대화 허용 재사용 분리 | 설정 4조합, 다른 계정·요청자·대화·Agent 분리, 철회, `any_requester`, 인스턴스 재사용 |
| 3 | 독립 Task의 `WaitingInput`, 후속 Run, 취소·시계·횟수 제한 | 빠른 답, 같은 단계의 두 질문, 승인과 취소 경합, 워커 강제 종료, 중복 집계 방지, 작업별 기한, 공유 업무 회수 |
| 4 | Rust 목록·대기·답변·호출 결과 조회와 실제 소비 앱 예제 | 새 기기에서 복구, 거절만 가능한 사용자, 앱이 직접 시작한 Task와 하위 Task, 무인 작업, 묶음 오류 시 쓰기 0건 |
| 5 | `delegate_task`와 부모 대기, 하위 취소·기한·결과 전달 | 연속 질문, 부모와 자식이 함께 묻는 경우, 부모의 중복 취소, 다른 요청자의 대기 메시지, 두 하위 Agent |
| 6 | AG-UI 응답 기록과 `resume`, Python 바인딩, 예제·전환 문서 | [재전송 표](#agui) 전체, Rust와 JavaScript HTTP/SSE, Python wheel, CopilotKit과 Agent Navigator의 승인·거절·재접속 |

저장·인계 검증에는 MemoryStore와 전용 MySQL을 모두 사용한다. 두 워커가 경쟁하거나 응답 직후 프로세스를 종료해도 질문과 후속 Run이 고립되지 않는지 확인한다. 기존 0.2.x 데이터 업그레이드, [범위별 테스트](https://github.com/budeul-ai/stonetread/blob/main/docs/development/testing.md), 문서 빌드와 링크 검사를 함께 실행한다.

## 범위 밖 {#out-of-scope}

`ask_user`와 `post_question`으로 위임된 모델이 직접 대화를 시작하는 기능, 위임 명령 자체에 대한 승인, 여러 승인자의 정족수, 여러 대화의 통합 승인함, 서로 다른 대화 간 자원 승인 공유는 포함하지 않는다. 도구 실행 승인과 추가 업무 지시는 별개다.

## 이전 버전의 검증 근거 {#verified}

[이전 초안의 시제품 기록](https://github.com/budeul-ai/stonetread/blob/cffc4932e587763d166d328beb8999dc15edf8e7/docs/design/delegated-approvals.md#L358-L377)은 `fc2ea83` 기준이다. 이때 실행 엔진과 AG-UI는 별도 시제품으로 검증했다. [원래 요청](https://github.com/budeul-ai/stonetread/issues/23)

| 확인 대상 | 관찰한 결과 |
| --- | --- |
| 이전 Task·시계·하위 Agent 시제품 | MemoryStore와 MySQL에서 110개 시나리오 통과. 승인과 취소를 동시에 보낸 40개 Task에서 호출별 실행은 최대 1회였다. |
| 이전 AG-UI 시제품 | 각 저장소에서 31개 중 30개 통과. `may_answer`가 바뀐 뒤 같은 요청의 종료 위치가 달라졌다. JavaScript 클라이언트 7개 시나리오는 MemoryStore에서만 통과했다. |
| 이후 반영된 변경 | [#32](https://github.com/budeul-ai/stonetread/pull/32)가 독립 Task 구독, 대화 승인 응답과 워커 복구를 보완했다. [#34](https://github.com/budeul-ai/stonetread/pull/34)가 Client Tool 응답 뒤 재접속과 작업별 조회를 개선했다. |
| `2846b7c` 기준 | [아홉 가지 기본 동작](#summary)과 [Task 질문 차단](https://github.com/budeul-ai/stonetread/blob/2846b7c9aed6300d3a856e7bc850cfeee7148eb9/crates/stonetread/tests/teams.rs#L793-L867), [하위 Agent의 승인 범위](https://github.com/budeul-ai/stonetread/blob/2846b7c9aed6300d3a856e7bc850cfeee7148eb9/crates/stonetread-engine/tests/subagents.rs#L1149-L1240), [Skill의 승인 분리](https://github.com/budeul-ai/stonetread/blob/2846b7c9aed6300d3a856e7bc850cfeee7148eb9/crates/stonetread-engine/tests/subagents.rs#L3191-L3271) 테스트 3건을 MemoryStore에서 확인했다. |

시제품 수치는 당시 버전에 한정된다. 0.3.0에서는 작업별 시간 계산, 권한 분리, 원자적 답변과 응답 종료 위치를 [별도로 검증한다](#order).
