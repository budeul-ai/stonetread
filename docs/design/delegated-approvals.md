---
sidebar_label: 맡긴 일의 승인
description: Agent가 다른 Agent에게 맡긴 일에서도 사람에게 승인을 받고 같은 일을 이어 간다. 공개 API, 권한 모델, 상황별 동작, 저장 형식, 업그레이드와 구현 순서를 정한다.
---

# 맡긴 일의 승인

민수가 비서에게 “지영에게 회의록을 보내 줘”라고 한다. 비서는 이 일을 메일 Agent에게 맡긴다. 메일 Agent의 `send_mail`은 사람이 승인해야 실행되는 도구다. 그런데 지금은 맡긴 일이 사람에게 물을 수 없다. 승인 카드가 뜨지 않고 도구도 실행되지 않는데, 일은 `Completed`로 끝난다 [실행, 메모리]. 상태만 봐서는 메일이 나가지 않은 것을 알 수 없다.

이 설계에서는 민수에게 승인 카드가 뜬다. 민수가 허용하면 메일 Agent는 멈춘 곳에서 이어서 메일을 보내고 일을 끝낸다.

구현하기 전에 검토할 제안이다. 기준 소스는 `fc2ea83`이고 0.2.0에 넣는다. **[실행]**은 시제품이나 시험 프로그램을 MemoryStore와 MySQL에서 돌려 확인한 것이고, 한쪽에서만 돌렸으면 [실행, 메모리]나 [실행, MySQL]로 적는다. **[코드]**는 소스에서 읽기만 한 것이다. 표시가 없으면 제안이거나 아직 돌리지 않은 것이다.

**하위 Agent**는 부모 Agent가 `delegate_task`로 일을 시킨 Agent이고, 부모가 결과를 기다린다. **Task**는 `start_task`로 시작해 대화와 따로 도는 일이다. Task가 다시 맡긴 Task는 **하위 Task**다. **맡긴 일**은 하위 Agent의 일과 Task를 함께 부르는 말이고, 앱이 직접 시작한 Task도 들어간다. **차례**는 Agent가 지시를 받아 답을 낼 때까지다. run이 질문을 남기고 끝나면, 답을 받은 뒤 새로 시작하는 **이어지는 run**이 같은 차례를 계속한다.

## 무엇이 달라지나 {#summary}

| 누구 | 달라지는 것 |
| --- | --- |
| 도구를 만드는 사람 | 승인 선언은 그대로다. 대화를 확인하는 `gate`와 도구 본문만 `origin()`을 읽게 고친다. |
| `run.wait()`로 승인을 받는 1:1 앱 | 하위 Agent의 질문도 지금 코드의 같은 자리로 온다. 답이 없어 카드가 만료된 뒤의 결과까지 받으려면, 만료 시각이 지난 뒤 `run.wait()`를 한 번 더 부른다. |
| `respond_run`을 쓰는 AG-UI 앱 | 하위 Agent의 질문이 지금과 같은 승인 카드로 온다. Task의 질문과 새로 연 화면을 위해 목록 하나를 더 그리고, Task의 답을 받을 경로를 하나 만든다. |
| Task를 쓰는 앱 | 질문 목록을 보여 줘야 한다. 답은 대화 승인과 같은 `rt.answer`로 한다. |
| 그룹 방이 있는 앱 | `run.wait()`나 observer의 질문을 방에 올리고 있으면 **고쳐야 한다.** 맡긴 일의 질문은 빼고, 답할 사람의 목록에 보인다. `subscribe`로 읽는 방에도 하위 Agent의 카드가 오지 않으므로 목록이 필요하다. |
| 승인 화면이 없는 앱 | 설정 한 줄로 지금처럼 거절하게 둔다. |

## 전체 예 {#example}

```rust
/// 메일을 보낸다.
#[tool(approval)]                                                // 지금 쓰는 선언 그대로
async fn send_mail(to: String, body: String) -> ToolResult<String> { .. }

// 메일 Agent: Agent::builder("mail")에 .tool(send_mail)과 .collaboration(Collaboration::new())을 붙였다
let task = rt.start_task(&thread, "mail", &me, "task-1", "지영에게 회의록을 보내 줘").await?;
while let Some(asks) = task.wait_for_questions(&me).await? {     // 새 호출. Task가 끝나면 None
    for ask in asks {
        let answer = show_card(&ask);                            // 앱의 화면
        match rt.answer(&thread, [answer], &me).await {          // 대화 승인과 같은 호출
            Err(e) if e.code() == ErrorCode::QuestionNotPending => {}   // 다른 기기에서 먼저 답했거나 만료됐다
            done => { done?; }
        }
    }
}
println!("{}", task.wait().await?.result.unwrap_or_default());
```

허용하면 저장해 둔 호출이 그 인자 그대로 한 번 실행된다. 거절하거나 답이 없으면 실행하지 않고, 모델이 사유를 읽고 다음 일을 정한다. 어느 쪽이든 같은 Task가 이어진다 [실행].

## 정해 주세요 {#decision}

**0.2.0부터 맡긴 일도 기본으로 사람의 승인을 받게 할까요?** “예”를 추천한다. “아니오”면 누군가 설정을 찾아 켜기 전까지 맡긴 일은 사람에게 물을 수 없다. 맞는 동의를 미리 받아 두지 않았으면 승인이 필요한 도구는 실행되지 않고, 사용자는 메일이 나가지 않은 채 끝난 일을 본다.

정할 것은 설정 `delegated_approvals`의 기본값 하나다. “예”를 고르면, 승인 화면이 없는 앱은 `Runtime::builder().delegated_approvals(false)` 한 줄을 넣어 지금처럼 거절하게 둔다. 넣지 않으면 답 대신 질문이 오거나 Task가 멈춰 기다린다. 승인 화면이 있는 앱은 코드를 고치지 않고 올리면 다음 일이 생긴다.

- **하위 Agent:** `run.wait()`와, 요청자가 열어 둔 `respond_run` 응답에 승인 카드가 온다. 카드는 길어야 15분 열려 있고, 하위 Agent가 늦게 물을수록 짧다. 답이 없으면 그 도구를 실행하지 않고 나머지 일을 계속하며, 그 뒤로는 승인이 필요한 호출을 묻지 않고 거절한다. 카드가 열려 있는 동안 부모 Agent는 그 대화의 새 메시지에 답하지 않는다. 지금도 하위 Agent가 일하는 동안에는 답하지 않는다.
- **카드가 오지 않는 화면:** 새로 연 화면과 두 번째 기기, `subscribe`나 `respond_thread`, `DispatchHandle`로 읽는 앱에는 하위 Agent의 카드가 오지 않는다. 연결된 계정의 주인만 답할 수 있는 질문처럼 요청자가 답할 수 없으면, `respond_run` 응답도 카드 없이 열려 있다. 이런 앱은 질문 목록을 그려야 한다. 그리지 않으면 사용자는 카드를 보지 못한 채 최대 15분을 기다리고, 그 도구는 실행되지 않는다.
- **Task:** 앱이 질문 목록을 보여 줘야 한다. 보여 주지 않으면 Task는 기본으로 24시간 멈춰 있다가, 그 도구를 실행하지 않고 더 묻지도 않은 채 나머지 일을 한다. 기다리는 동안에는 Task의 제한 시간(기본 30분)도 멈추므로, `task.wait()`가 하루 뒤에 돌아올 수 있다. 함께 도는 다른 하위 Task의 시간도 재지 않지만, 단계와 토큰 한도는 그대로다. 봇이 밤에 시작한 Task도 같으므로, 그런 Task에는 `refuse_questions`를 쓴다.
- **그룹 방:** `run.wait()`나 observer로 받은 질문을 방에 올리는 앱은 맡긴 일의 질문을 빼고, 답할 사람에게 목록을 보여 줘야 한다. 빼지 않으면 맡긴 일의 인자를 방 전체가 본다.
- **`may_answer`를 등록한 앱:** 그 함수가 맡긴 일의 질문에 누가 답할 수 있는지도 정한다. 함수가 통과시키는 사람은 맡긴 일의 인자를 보게 된다. 카드나 목록을 보일지 정할 때도 불리므로, 함수가 상태를 바꾸면 안 된다.
- **받아 둔 동의:** “이 대화에서 허용”으로 받은 동의가, 같은 사람이 같은 Agent에게 맡긴 Task에서도 쓰인다. 같은 Agent란 동의를 받을 때 그 도구를 부른 Agent다. 기억 키와 계정까지 맞는 호출은 다시 묻지 않고 그 동의로 실행한다. `any_requester`로 받은 동의는 방의 누가 시작한 Task에서든 그렇다.
- **대화를 읽는 도구:** 대화를 확인하는 `gate`와 도구 본문은 먼저 고쳐야 한다. 그대로 두면 맡긴 일에서 `gate`는 카드 없이 거절하고, 본문은 사람이 승인한 뒤에 실패한다.
- **모델이 읽는 설명:** 지금 `delegate_task`의 설명은 사람의 승인이 필요한 일은 직접 하라고 모델에게 말한다. “예”면 여기에 “직접 할 도구가 있으면”이라는 조건을 붙인다. 그래서 대화 Agent는 자기에게 도구가 없는 일을 하위 Agent에게 맡긴다. 도구가 있는 일은 지금처럼 직접 하고 승인받는다.

이 글의 규칙은 대부분 시제품으로 만들어 MemoryStore와 MySQL에서 돌려 보았다. Python, CopilotKit, [Agent Navigator](../reference/agent-navigator.md)에서는 아직 돌리지 않았다([자세히](#verified)).

정하는 데는 여기까지 읽으면 된다. 앱 개발자는 [공개 API](#api)부터 [Permission 모델](#model)까지와 [보안](#security), [업그레이드](#upgrade)를 읽으면 되고, 나머지는 구현하는 사람을 위한 것이다.

## 프레임워크와 앱의 몫 {#responsibility}

| 프레임워크 | 앱 |
| --- | --- |
| 질문을 저장하고 일을 멈춘다 | 로그인한 사람을 확인해 `by`로 넘긴다 |
| 요청자, 계정, 출처를 채운다 | 카드를 어디에 보일지 정하고, 답할 사람에게 푸시나 메일로 알린다 |
| 답할 수 있는 사람의 기본 규칙을 적용한다 | 규칙이 다르면 `may_answer`를 준다 |
| 대화의 이벤트에 맡긴 일의 질문을 섞지 않는다 | `run.wait()`와 observer로 받은 맡긴 일의 질문을 방에 올리지 않는다 |
| 실행 직전에 다시 검사하고 같은 일을 이어 간다. 만료, 취소, 워커 교체를 처리한다. | 아무도 보지 않는 Task는 묻지 않게 한다 |

## 공개 API {#api}

```rust
impl RuntimeBuilder { pub fn delegated_approvals(self, enabled: bool) -> Self; }     // 맡긴 일이 승인을 받는다
impl TaskOptions    { pub const fn refuse_questions(self, enabled: bool) -> Self; }  // 이 Task와 하위 Task에는 물을 사람이 없다
impl Subagent       { pub fn refuse_questions(self, enabled: bool) -> Self; }        // 이 Agent에게 맡긴 일에는 물을 사람이 없다
impl Runtime {   // answer(&thread, ..)와 answer_run(&run, ..)은 서명 그대로 맡긴 일의 질문도 받는다
    /// 이 대화와 여기서 맡긴 일에서, 도구 실행을 막고 있는 질문 중 `by`가 답할 수 있는 것.
    pub async fn questions_for(&self, thread: &ThreadId, by: &Author) -> Result<Vec<PendingQuestion>>;
}
impl TaskHandle {
    /// 이 Task와 하위 Task의 질문 중 `by`가 답할 수 있는 것을 기다린다. Task가 끝났으면 None.
    pub async fn wait_for_questions(&self, by: &Author) -> Result<Option<Vec<PendingQuestion>>>;
    /// 승인이 필요했는데 받지 못해 실행하지 않은 도구의 이름. 하위 Task도 본다.
    pub async fn unapproved_tools(&self) -> Result<Vec<String>>;
}
#[non_exhaustive]
pub struct CallOrigin {             // 호출이 어디서 왔는가. 엔진이 채우며 모델이 바꿀 수 없다
    pub thread: Option<ThreadId>,   // 일을 맡긴 대화. 대화의 호출이면 그 대화. 대화 없이 시작했으면 None
    pub task: Option<String>,       // 물은 Task의 ID. 하위 Task가 물었으면 하위 Task의 ID
    pub subagent: Option<RunId>,    // 하위 Agent의 첫 run. AG-UI 카드의 subagentRunId
    pub path: Vec<AgentKey>,        // 맡긴 차례대로 [assistant, mail]. 앱이 시작한 Task는 [mail]
}
impl CallOrigin  { pub fn is_delegated(&self) -> bool; }      // task나 subagent가 있다
impl ToolContext { pub fn origin(&self) -> &CallOrigin; }
impl PendingQuestion {              // 필드 `origin: CallOrigin`이 늘고 #[non_exhaustive]가 된다
    pub fn default_may_answer(&self, by: &Author) -> bool;    // `may_answer`가 없을 때의 규칙
    /// 테스트용. Approval과 Retry는 `blocking`과 `gates_call`이 true로 시작하고, 나머지는 필드로 채운다.
    pub fn new(id: QuestionId, kind: QuestionKind, agent: AgentKey, run_id: RunId) -> Self;
}
// TaskStatus::WaitingInput ("waiting_input"): 사람을 기다린다. TaskStatus도 #[non_exhaustive]가 된다
// agui::interrupt(&PendingQuestion) -> ag_ui::Interrupt: 지금은 crate 안에서만 쓰는 함수를 공개한다
```

Python 이름은 `Runtime(delegated_approvals=True)`, `rt.questions_for(thread, by=user)`, `task.wait_for_questions(by=user)`, `task.unapproved_tools()`, `q.origin`(`thread_id`, `task_id`, `subagent_run_id`, `path`, `is_delegated`), `ctx.origin`, `q.default_may_answer(by)`, `agui_interrupt(q)`다. `refuse_questions=True`는 `start_task`, `start_task_for_message`, `Subagent`가 받는다.

**설정.** `delegated_approvals`를 켜면 맡긴 일이 사람에게 묻고, 대화에서 받은 동의가 Task에도 쓰인다. 끄면 맞는 동의가 없는 호출을 묻지 않고 거절한다. 이때 “이 대화에서 허용”으로 받은 동의는 지금처럼 하위 Agent에만 쓰이고, `always`로 받은 동의는 Task에도 쓰인다. `refuse_questions(true)`는 묻지 않게만 한다. 맞는 동의가 있으면 도구를 실행하므로, 아무도 보지 않는 Task에 맞는다 [실행]. Runtime, Task, `Subagent`의 설정 가운데 하나라도 거절이면 묻지 않는다. `refuse_questions(false)`를 써도 다른 곳에서 정한 거절은 풀리지 않는다. `Subagent`의 설정은 모델이 그 Agent에게 일을 넘기는 `delegate_task`, `spawn_agent`, `followup_task`에 모두 적용된다.

**목록.** `RunResult`의 `pending_questions`는 하위 Agent의 질문까지 담고 사람별로 거르지 않는다. `rt.snapshot(&thread)`에는 맡긴 일의 질문이 없다. 새 호출 둘은 `may_answer`에 “이번만 허용”(값을 묻는 질문이면 빈 답)을 넣어 보고 통과한 질문만 준다. 그래서 `may_answer`는 상태를 바꾸면 안 된다. 함수가 실패하면 그 질문을 숨기고 경고를 남긴다. 모델이 `ask_user`로 연 질문은 담지 않는다. 기본 규칙이 누구의 답이든 받는 질문이라 [코드], 담으면 방 밖의 사람에게도 보인다.

**답.** `answer(&thread, ..)`는 대화부터 확인해, 보관한 대화면 `THREAD_ARCHIVED`, 지운 대화면 `THREAD_DELETED`를 준다 [실행]. 질문이 이 대화와 여기서 맡긴 일에 없거나 닫혔으면 `QUESTION_NOT_PENDING`이다. 여러 일의 질문에 한 번에 답하면 모두 검사한 뒤, 맡긴 일마다 한 트랜잭션으로 저장한다. 그 사이 다른 사람이 먼저 답하면 앞서 저장한 답만 남고 오류에 질문 ID가 담긴다. 돌려주는 핸들은 지금처럼 첫 답을 따른다. 하위 Agent의 질문이면 부모 run, Task의 질문이면 이어지는 run이다. `answer_run`에는 부모 run이 아니라 물은 run을 넘긴다. 하위 Agent의 질문이면 `q.origin.subagent`의 ID와 `q.run_id`로 `RunRef::standalone_child`를 만든다. 대화 없이 시작한 run이 맡긴 일에는 이 방법뿐이다.

| 기다리는 호출 | 돌아오는 때 |
| --- | --- |
| `task.wait()`, `wait_tasks`, `RunRequest::wait_for` | 지금처럼 Task가 끝났을 때. `task.wait()`는 열린 질문 때문에 멈춰 있으면 경고 로그를 한 번 남긴다. |
| `task.wait_for_questions(&by)` | `by`가 답할 질문이 있거나 Task가 끝났을 때. 답하지 않고 다시 부르면 같은 질문을 바로 주고, 남이 답할 질문에는 깨지 않는다 [실행]. 그 자리에서 답하는 프로그램에 쓴다. 서버는 `questions_for`로 목록을 준다. |
| `run.wait()` | 지금 돌아오는 때에 더해, 하위 Agent가 물으면 그 질문을 담은 `Interrupted`로 [실행]. 만료 시각이 지난 하위 Agent의 질문으로는 돌아오지 않고, 아직 열린 다른 질문이나 마지막 결과를 기다린다 [실행]. 사람별로 거르지 않는다. 하위 Agent를 기다리느라 시작하지 못한 run의 `wait()`도 같은 요청자의 질문이면 돌아온다. 다른 사람이 보낸 메시지는 지금처럼 자기 차례를 기다린다. |

## 앱이 쓰는 코드 {#usage}

**도구.** 맡긴 일에서는 `conversation_id()`가 `None`이라, 대화를 요구하는 `gate`는 늘 거절하고 [실행, 메모리] 본문은 승인을 받은 뒤에 실패한다. 둘 다 `cx.conversation_id()`를 `cx.origin().thread.as_ref()`로 바꾼다. 대화, 하위 Agent, Task에서 모두 일을 시킨 대화가 나온다.

**1:1 AG-UI 앱.** 대화의 질문은 카드로 오므로 목록에는 맡긴 일의 질문만 담는다. 카드로도 와 있는 질문은 ID로 하나만 그린다.

```python
@app.get("/threads/{thread}/approvals")
async def approvals(thread: str, me: User):
    return [agui_interrupt(q) for q in await rt.questions_for(thread, by=me.author) if q.origin.is_delegated]

@app.post("/threads/{thread}/approvals/{question}")                 # Task의 카드에 답한다
async def decide(thread: str, question: str, body: Decision, me: User):
    if question not in {q.id for q in await rt.questions_for(thread, by=me.author)}:
        raise HTTPException(409)                                    # 이 사람이 답할 열린 질문이 아니다
    yes = Answer.approve(question, remember=body.remember)          # None, "thread", "always". 값을 물었으면 Answer.reply
    no = Answer.reject(question, reason=body.reason)
    try:
        await rt.answer(thread, [yes if body.approved else no], by=me.author)
    except QuestionNotPendingError:
        raise HTTPException(409)                                    # 그 사이 닫혔다
```

- **목록에 있는 질문에만 답하게 한다.** `answer`만 부르면 `ask_user`의 질문에 누구든 답할 수 있다 [코드]. 두 경로에서 대화의 구성원인지는 검사하지 않는다. 연결된 계정의 주인은 구성원이 아니어도 답할 사람이고, `questions_for`가 그 사람인지 확인한다.
- **답하는 길은 둘이다.** 카드의 `metadata.stonetread.origin`에 `taskId`가 있으면 위의 경로로 답한다. 없으면 하위 Agent의 질문이므로, 새로 연 화면에서도 run 요청의 `resume`으로 답한다. 부모의 답이 그 응답으로 오기 때문이다. 대화에 들어오지 않는 계정 주인은 하위 Agent의 질문에도 위의 경로로 답한다.
- **목록을 다시 읽는 때**는 화면을 열 때, 맡긴 일의 run이 끝났다고 observer가 알릴 때, 답이 409로 거절될 때다. 푸시 알림도 observer에서 보낸다. `run.interrupts` 가운데 `q.origin.is_delegated`인 것을 `q.account_owner or q.requested_by`에게 인자 없이 보내고, 두 번 올 수 있으므로 질문 ID로 거른다.

**그룹 방.** `run.wait()`가 준 결과를 보고, 맡긴 일의 질문은 빼고 올린다. 뺀 질문은 위의 목록과 알림으로 답할 사람에게만 보인다.

```rust
let run = rt.answer(&thread, [answer], &by).await?;         // 답을 받은 곳. 하위 Agent의 질문도 여기로 온다
if run.conversation_id().is_some() {                        // Task의 답이면 None이다. 비공개라 방에 올리지 않는다
    let done = run.wait().await?;                           // 처음 시작한 run의 결과도 아래처럼 다룬다
    match &done.outcome {
        Outcome::Succeeded => room.post(&done.text()).await?,
        Outcome::Interrupted(asks) => {
            for q in asks.iter().filter(|q| !q.origin.is_delegated()) { room.post_card(q).await?; }
        }
        _ => room.post("일을 끝내지 못했습니다.").await?,
    }
}
```

대화를 `subscribe`로 읽는 방은 마지막 답도 구독으로 받으므로 따로 올리지 않는다. 구독하지 않는 방에서는 하위 Agent의 카드가 답 없이 만료되면 마지막 답이 저절로 올라오지 않는다. `rt.answer`를 부른 사람이 없기 때문이다. 질문의 `expires_at`까지 답이 오지 않았으면 같은 핸들의 `run.wait()`를 다시 부르고, `Interrupted`가 오는 동안 되풀이한다. 만료 전에 부르면 같은 질문이 바로 돌아온다 [실행]. 답이 왔으면 답을 받은 곳이 마지막 답을 올리므로 다시 부르지 않는다. 방에 “승인을 기다리는 중”을 보이려면 `rt.tasks(&thread)`의 ID, Agent, 상태만 쓴다. `TaskSnapshot`에는 지시문과 결과도 있다. 관리자에게도 답을 열려면 `may_answer`에서 기본 규칙을 베끼지 않고 부른다. `q.default_may_answer(&by) || (!q.origin.is_delegated() && is_admin(&by).await)`이면 관리자는 대화의 질문에만 답한다.

**아무도 보지 않는 작업.** 밤에 도는 일은 `start_task(.., refuse_questions=True)`로 시작한다. 거절된 도구가 있어도 `Completed`로 끝날 수 있으므로, 끝난 뒤 `await task.unapproved_tools()`를 확인해 앱이 알린다. 이 목록은 사람이 거절했거나, 답이 없었거나, 물을 수 없었던 도구를 이름마다 한 번 담는다. `gate`의 규칙이 막은 호출과, 이미 시작해 결과를 모르는 호출은 담지 않는다 [실행]. `run()`에서 `delegate_task`로 맡긴 일은 로그만 남기므로 이런 일에는 Task를 쓴다.

**테스트.** `wait_for_questions`가 질문을 준 직후, 물은 Task의 `snapshot()` 상태는 `WaitingInput`이고 답한 뒤 `task.wait()`는 `Completed`를 준다. `gate`만 시험할 때는 `testing::tool_context(agent)`에 `.delegated_from(&thread, parent)`이나 `.task(&thread, id)`를 붙인다. 둘 다 실제 맡긴 일처럼 `conversation_id()`가 `None`이다. Python은 `tool_context(.., origin=CallOrigin(..))`이다.

## Permission 모델 {#model}

| 머릿속의 질문 | 쓸 것 | 정하는 사람 |
| --- | --- | --- |
| 이 도구는 늘 물어야 하나 | `Approval` | 도구 작성자 |
| 인자나 요청자에 따라 다른가 | Tool `gate`가 돌려주는 `PermissionDecision` | 도구 작성자 |
| 모든 도구에 걸 조직 규칙인가 | Runtime `gate`. 조일 수만 있다. | 앱 |
| 외부 Toolset인가 | `ToolsetPolicy`. 없으면 매번 묻는다. 그래서 지금은 맡긴 일에서 실행될 길이 없다 [실행, 메모리]. | 앱 |
| 누가 허락하나 | 계정 소유자, 없으면 요청자. 바꾸려면 `may_answer`. | 앱 |
| 다시 묻지 않으려면 | 선언의 `remember`. 받은 동의는 `Grant`로 조회하고 철회한다. | 도구 작성자가 제안하고 답하는 사람이 고른다 |
| 어느 계정이나 저장소를 건드리나 | `ToolTarget`, Toolset의 `account` | 도구를 연결하는 앱 |
| 어디서 온 호출인가 | `origin` | 엔진 |
| 맡긴 일이 물어도 되나 | `delegated_approvals`, `refuse_questions` | 앱 |
| 결정을 빠뜨린 도구가 있나 | `require_declared_permissions`, `Agent::permissions()` | 앱 |

판단하는 순서는 지금과 같다. Tool의 결정과 Runtime `gate` 중 더 엄한 쪽을 따르고, 사람이 필요하면 맞는 `Grant`를 먼저 찾고, 없으면 묻고, 실행 직전에 다시 검사한다. 달라지는 것은 맡긴 일도 물을 수 있다는 점이다. 맡긴 일에서 묻지 않고 거절하는 때는 넷이다. 묻지 않게 설정했을 때, 답할 사람이 없을 때, [묻기 한도](#ask-limit)에 걸렸을 때, 부모가 기다릴 시간이 2분도 남지 않았을 때다.

**“이 대화에서 허용”은 일을 맡긴 대화를 뜻한다.** 대화, 하위 Agent, Task에서 모두 같다 [실행]. 지금은 대화에서 준 동의가 하위 Agent에는 쓰이고 Task에는 쓰이지 않는데 [실행, 메모리], 같은 버튼이 맡긴 방식에 따라 다른 뜻이면 안 된다.

## Task가 물을 때 {#task-states}

```
물은 run R                     저장소                               이어지는 run C
1. 도구가 승인을 요구
2. Interrupted로 끝남 ───────> R의 끝, 질문, observer 알림을 한 번에 저장
                               3. 스케줄러가 Task를 waiting_input으로 바꿈
           답, 거절, 만료 ───> 4. 질문을 닫고 C를 예약. 한 번에
                               5. Task를 C로 옮김 <───────────────── 스케줄러와 C 중 먼저 온 쪽이 한다
                                                                    6. 저장된 호출 실행, 모델 계속
```

사람을 기다린다는 사실은 R이 끝난 뒤에만 Task에 쓴다. 그래서 `waiting_input` 이벤트를 받은 화면은 질문을 바로 읽을 수 있다 [실행]. `waiting_input`은 물은 Task에만 붙고, 그 위의 Task는 `waiting`이나 `running`으로 남는다. Task의 run이 끝나면 [엔진이 스케줄러를 깨우고](../../crates/stonetread-engine/src/queue.rs) [코드], 스케줄러는 R의 열린 질문을 먼저, C를 다음에 읽는다. 첫 답이 질문을 닫을 때 C도 함께 예약되므로, 이 순서로 읽으면 둘 다 놓치지 않는다 [실행]. C는 질문이 모두 닫혀야 시작한다.

| R이 `Interrupted`로 끝난 뒤 발견한 것 | 하는 일 |
| --- | --- |
| 열린 질문 | Task를 `waiting_input`으로 바꾸고 R의 사용량을 더한다. |
| 열린 질문은 없고 C가 있다 | Task의 run을 C로 바꾸고 `queued`로 둔다. R의 사용량을 아직 더하지 않았으면 더한다. C의 끝은 여느 run의 끝처럼 처리한다. |
| 둘 다 없다 | 누가 R을 직접 취소한 경우다. Task를 `Cancelled`로 끝낸다. |

- **C가 먼저 시작해도 된다.** Task의 run은 [시작할 때 Task를 확인한다](../../crates/stonetread-engine/src/run_loop.rs) [코드]. Task가 끝나지 않았고 현재 run이 R이면, C가 도구를 실행하기 전에 스스로 5를 하고 `running`으로 둔다. Task가 끝났거나 대화가 보관됐으면 C는 자기 run을 취소해 승인된 호출까지 닫고, 아무것도 실행하지 않는다 [실행].
- **Task 저장이 거절되면** 거절된 까닭을 run에서 다시 읽는다. 중지가 요청됐으면 `Cancelled`로 끝내고, 임대가 끝났거나 다른 워커가 맡았으면 run을 놓아 다른 워커가 잇게 한다 [실행]. 지금 `main`은 임대 시간보다 오래 멈췄던 워커의 Task를 `Failed`로 끝낸다 [실행, 메모리]. 이 결함은 [#31](https://github.com/budeul-ai/stonetread/issues/31)에서 먼저 고칠 수 있다.
- **중지**는 Task의 상태가 아니라 run을 보고 한다. R이 질문을 남기고 끝났으면 Task가 아직 `running`이어도 R을 취소해 질문을 닫고, C를 찾아 C의 ID로 취소한다 [실행]. 둘 다 끝난 뒤에 그 Agent 인스턴스를 다른 Task에 내준다.
- **확인 주기.** 도는 run 없이 사람만 기다리는 Task는 워커마다 1분에 한 번 살핀다. 답이 오면 C가 스스로 시작하므로 승인은 늦지 않는다. C를 시작할 워커가 없거나 앱이 R을 직접 취소했으면, 화면의 상태와 시계가 1분쯤 늦게 바뀔 수 있다.

| 상황 | 결과 |
| --- | --- |
| 한 단계에서 질문 둘 | 둘 다 닫혀야 C 하나가 시작한다. 어느 순서로 답해도 각 호출은 한 번 실행됐다 [실행]. |
| 기다리는 동안 새 지시(`steer`) | 카드는 그대로다. C가 승인된 호출을 실행하고, 다음 차례가 지시를 읽는다 [실행]. 호출을 고치려면 사유를 적어 거절한다. |
| 취소, 대화 보관·삭제 | Task와 질문을 닫는다. 늦게 온 답은 거절되고 도구는 실행되지 않는다 [실행]. `cancel_foreground`는 지금처럼 Task에 닿지 않는다. |
| 승인과 취소가 겹침 | 이미 시작한 호출은 되돌리지 못해, 도구가 실행됐는데 Task는 `Cancelled`일 수 있다. 호출마다 많아야 한 번 실행됐다 [실행]. |
| 승인된 호출 도중 워커가 죽음 | 결과를 모르므로 대화에서처럼 다시 실행할지 묻는다 [실행]. |

## 시계와 만료 {#clock}

맨 위 Task와 그 하위 Task 전부를 Task 트리라고 하자. **Task 트리마다 시계가 하나 있고, 트리 안의 누구든 사람을 기다리는 동안 멈춘다.** Task의 마감, `wait_agent`에 준 시간, 공유 업무의 임대 기한(Task가 할 일 하나를 잡아 두는 시간)은 모두 이 시계로 잰다. Task마다 시계를 따로 두면 방금 승인받은 하위 Task보다 상위 Task가 먼저 만료될 수 있다.

- **멈추는 때는 R이 끝난 시각이다.** 스케줄러가 늦게 알아차려도, 알아차리기 전에 그 Task를 취소해도 그 사이의 시간은 재지 않는다. 겹쳐 기다린 시간은 한 번만 뺀다 [실행].
- **다시 가는 때**는 `waiting_input`인 Task가 하나도 남지 않은 때다. 끝나지 않은 Task에는 적어도 60초를 준다. C가 스스로 Task를 옮길 때도 같다. 답을 받았는데 C를 시작할 워커가 끝내 없으면, Task는 마감에 만료되고 승인된 호출은 실행되지 않는다 [실행].
- **시간이 다 됐다고 무엇을 끝내는 곳은 스케줄러 하나다.** Task의 만료, `wait_agent`의 시간 초과, 공유 업무의 임대 회수가 모두 그렇다. 스케줄러는 끝난 run부터 끝난 순서대로, 그 run이 끝난 시각을 기준으로 처리하고, 그다음에 시간이 다 된 것을 끝낸다. 그래서 마감 전에 끝난 run의 결과는 늦게 읽어도 받아들이고, 마감이 지난 뒤에 끝난 run의 결과나 질문은 받지 않는다. 늦은 질문은 시계도 멈추지 않는다 [실행].
- **명령이 먼저 와도 같다.** `steer`나 취소, 다른 Task의 도구 호출, 막 시작하는 run이 트리에서 시간이 다 된 것을 발견하면, 스케줄러의 이 일을 먼저 하고 저장된 상태에서 다시 시작한다. 이때 새 run은 시작하지 않는다. 시작하면 취소하려던 Task가 모델을 한 번 더 부르기도 했다 [실행, MySQL]. 시간이 다 된 것이 없으면 더 읽는 것도 없다 [실행, MySQL].
- 그동안 일하는 다른 Task의 시간도 재지 않는다. 트리의 단계, 메시지, 토큰 한도는 그대로 적용된다. `wait_agent`로 기다리는 상위 모델은 지금처럼 하위 Task가 끝나거나, 새 지시나 메시지가 오거나, 기다릴 시간이 다 되면 깨어난다. 모두 끝나기를 기다릴 때는 메시지로 깨지 않는다 [코드]. 누가 사람을 기다린다는 이유로는 깨지 않는다 [실행].
- 끝난 Task가 잡고 있던 공유 업무는 그 run까지 모두 끝난 뒤에 놓아준다. 그 전에는 승인된 호출이 아직 돌고 있을지 모른다 [실행]. 임대 기한이 먼저 지나면 지금처럼 그때 풀린다 [코드]. 모델에게 보이는 임대 기한은 실제 시각으로 바꿔 적는다.

질문의 만료는 실제 시각이다. 선언의 `expires_in`, Runtime의 `question_timeout`, 24시간 순서로 정한다. 24시간은 맡긴 일에만 적용한다. 오래된 인자를 뒤늦게 실행하는 것보다 다시 맡기는 편이 낫다. 이 값은 질문을 저장할 때만 넣고, 승인한 호출이 그대로인지 확인하는 지문에는 넣지 않는다 [실행].

## 묻기 한도 {#ask-limit}

**세 번 연달아 거절되거나 질문 하나가 답 없이 만료되면, 그 맡긴 일의 다음 질문은 묻지 않고 거절한다.** 한 단계의 닫힌 질문은 함께 센다. 승인하거나 값을 준 질문이 하나라도 있으면 0부터 다시 센다. 그런 질문이 없고 만료된 질문이 있으면 더 묻지 않는다. 거절뿐이면 그 수를 더한다. 맞는 동의가 있으면 한도를 보기 전에 실행한다. 결과를 모르는 호출을 다시 실행할지 묻는 질문은 한도에 넣지 않는다 [실행].

새 지시를 받은 Task는 다시 물을 수 있다. 앱의 `steer`든 대화 Agent의 `steer_task`든 다음 차례가 지시를 읽을 때 0부터 다시 센다 [실행]. 둘 다 요청자나 그를 대신하는 대화 Agent만 보낼 수 있다 [코드]. Task의 수는 Task를 C로 옮길 때 저장한다. 하위 Agent는 호출 하나를 위해서만 있으므로 저장하지 않고 닫힌 질문에서 센다.

## 하위 Agent가 물을 때 {#delegate-task}

하위 Agent가 묻는 동안에는 시계를 멈추지 않는다. 부모 run이 하위 Agent를 기다리고 대화는 부모를 기다리므로, 멈추면 답 없는 카드 하나가 대화를 하루 동안 막는다.

- **기한.** 질문은 위의 만료와 부모가 기다릴 남은 시간의 절반 중 빠른 쪽에 닫힌다. 부모는 기본 30분을 기다리므로 첫 질문에도 길어야 15분이 있고, 늦게 물을수록 짧다. 절반이 60초보다 짧으면 묻지 않고 거절한다. 14분 뒤의 승인도, 답 없는 만료도 부모가 제때 결과를 받았다 [실행]. 더 오래 기다릴 일은 `Subagent::timeout`을 24시간까지 늘리거나 Task로 맡긴다.
- **부모에게 전하는 때.** 성공이든 실패든 끝난 run과 취소만 부모에게 전할 기록을 남긴다. 질문을 남기고 멈출 때도 쓰면 곧이어 온 취소를 부모가 놓칠 수 있다 [실행]. 중지 요청이 먼저 와 있으면 질문이 아니라 취소로 끝나므로, 저장소가 run을 끝내는 트랜잭션 안에서 정한다.
- **취소.** 하위 Agent만 취소하면 질문이 열려 있든 이어지는 run이 예약돼 있든 부모가 취소를 전해 듣는다. 부모를 취소하면 하위 Agent의 질문도 닫힌다. 그때 닿지 못한 하위 Agent는 취소를 한 번 더 보내면 멈춘다 [실행].
- **보관하거나 지운 대화.** 답도 만료도 일을 맡긴 대화의 행을 먼저 잠그고 맡긴 일의 행을 다음에 잠근다. 대화가 보관됐거나 지워졌으면 이어지는 run을 예약하지 않고 물은 run을 취소한다 [실행].
- **답할 사람이 없을 때.** 요청자도 계정 소유자도 `may_answer`도 없으면 묻지 않고 거절한다. Task에는 늘 요청자가 있으므로 `refuse_questions`로 정한다.

## 보안 {#security}

| 위험 | 규칙 |
| --- | --- |
| 방의 다른 사람이 인자를 본다 | 맡긴 일의 질문은 대화의 이벤트와 스냅숏에 넣지 않는다. `questions_for`, `wait_for_questions`, 요청자의 `respond_run` 응답은 답할 수 있는 사람에게만 준다. `run.wait()`와 observer는 거르지 않고 서버 코드에 주므로, 앱이 방에 올리기 전에 뺀다. |
| 등록해 둔 `may_answer`가 넓다 | 통과시킨 사람이 맡긴 일의 인자까지 보고 허락한다. 예제 [`room-booking`](../../examples/room-booking/app.py)처럼 승인자 한 명을 늘 통과시키는 함수가 그렇다. |
| 하위 Agent가 읽은 문서가 인자를 조종한다 | 승인은 저장된 호출 하나와 그 인자에만 붙는다. 앱은 `message`와 `arguments`를 모델이 쓴 글로 다뤄, 도구 이름, 계정, `origin.path`와 함께 원문으로 보인다. |
| 조종된 일이 사람이 허용할 때까지 카드를 띄운다 | [묻기 한도](#ask-limit)가 막는다. 대화 Agent가 `steer_task`를 보내거나 다시 맡기면, 또 Task가 하위 Task를 만들면 한도를 새로 센다. 그때는 단계 수와 Task 수의 한도, 사람의 취소가 끝을 정한다. |
| 받아 둔 동의가 보지 않는 동안 쓰인다 | Agent, 키, 계정, 요청자가 같아야 쓰인다. `any_requester`로 받은 동의만 같은 방에서 누가 시작한 Task에든 쓰인다. 위험한 도구는 `any_requester`나 `remember`를 빼거나 기억 키에 중요한 인자를 넣는다. |
| 동의를 거두지 못하거나 남의 인자가 보인다 | 동의는 일을 맡긴 대화에 저장해 `grants()`에 나오고, 철회하면 다시 묻는다 [실행]. `grants()`는 사람별로 거르지 않고 키에 인자가 들어갈 수 있으므로, 방의 설정 화면은 `granted_by(&me)`로 자기 것만 보인다. |
| 방 밖의 사람이 답한다 | `answer`가 이 대화의 질문인지 확인하고, 앱의 경로는 목록에 있는 질문에만 답한다. 방에서 나간 요청자도 막으려면 `may_answer`에서 구성원인지 본다. |

## 저장 {#storage}

새 마이그레이션은 없다. JSON에 필드를 더하고 모두 `#[serde(default)]`를 붙여, 저장돼 있던 것을 그대로 읽는다.

| 위치 | 필드 | 없을 때 |
| --- | --- | --- |
| `st_questions.body` | `origin` | 질문의 대화와 Agent로 채운다 |
| `st_agent_teams.state` | 시계가 멈춘 때, 마지막으로 다시 간 때, 지금까지 멈춘 시간의 합. `launched_by`: `start_task`를 부른 Agent | 멈춘 적이 없다. 앱이 시작했다. |
| 〃의 `options` | `refuse_questions`. 같은 `request_id`로 다시 온 요청과 비교한다. 이 타입의 필드에는 지금 기본값이 없어, 빠뜨리면 저장돼 있던 Task를 읽지 못한다 [코드]. | 묻는다 |
| 〃의 Task | `charged`: 사용량을 더한 마지막 run. 연달아 거절된 수. `refuse_questions` | 더한 적이 없다. 0. 묻는다. |
| run의 `SubagentSnapshot` | `refuse_questions` | 묻는다 |
| `st_response_receipts.receipt` | 하위 Agent의 질문에 한 답의 지문, 요청을 처음 기록한 시각 | 그런 답이 없었다 |

저장소의 시각을 읽는 곳은 [`team/mod.rs`](../../crates/stonetread-engine/src/team/mod.rs)의 `update`와 `start_task_from`, [`commands.rs`](../../crates/stonetread-engine/src/team/commands.rs)의 `guard`, [`scheduler.rs`](../../crates/stonetread-engine/src/team/scheduler.rs)의 `reconcile` 네 곳뿐이라 [코드], 시계로 바꾸는 함수 하나를 함께 쓴다. Store에 새 메서드는 없고 두 저장소의 동작과 공통 계약 테스트가 바뀐다. `unapproved_tools`는 새로 저장하는 것 없이 Task, 저장된 도구 호출, 그 호출의 run을 읽는다. `questions_for`는 `tasks`처럼 끝난 Task까지 읽으므로 [코드] 오래된 대화에서 느릴 수 있다.

앱이 만든 Store도 다섯을 따라야 한다.

1. [`record_input`](../../crates/stonetread-core/src/store.rs)은 맡긴 일의 답을 받으면 `Remember::Thread`의 동의를 일을 맡긴 대화에 저장한다.
2. 맡긴 일의 답과 만료는 일을 맡긴 대화를 먼저 잠그고 확인한다. 대화가 보관됐거나 지워졌으면 답은 거절하고, 만료는 이어지는 run을 예약하지 않고 물은 run을 취소한다.
3. 질문을 남기고 끝나는 run에는 부모에게 전할 기록을 쓰지 않는다.
4. 질문을 남기고 멈춘 하위 Agent의 run이나 예약된 이어지는 run을 취소하면, 같은 트랜잭션에서 부모에게 전할 기록을 쓴다.
5. [응답 기록](../../crates/stonetread-store/src/receipt.rs)은 하위 Agent의 질문에 한 답을 대화의 답과 따로 적고, 요청을 처음 기록한 시각을 `ResponseRecorded`에 담아 돌려준다. `resume`에 하위 Agent의 질문이 있는 요청은 앞 메시지를 다시 보낸 것으로 보지 않고, 마지막 메시지를 맡은 run을 함께 돌려준다.

## AG-UI {#agui}

하위 Agent의 질문은 표준 카드로 보낸다. 고정해 쓰는 `ag-ui` 1.0.0-alpha.4에 자리가 이미 있고, StoneTread가 아직 채우지 않는다 [코드].

- **묻는 응답.** `respond_run` 응답이 하위 Agent를 기다리는 동안 요청자가 답할 수 있는 질문이 생기면, 질문 ID를 담은 `SUBAGENT_FINISHED(suspended)`를 보내고 카드가 든 `RUN_FINISHED`로 끝난다. 아직 일하는 다른 하위 Agent도 `suspended`로 닫는다. 한 응답에는 하위 Agent 하나의 질문만 담는다. 둘이 물었으면 다른 하나의 카드는 다음 응답에 온다 [실행].
- **답하는 요청.** `resume`에 실린 답은 `answer`와 같은 검사를 거친다. 모두 검사한 뒤 하위 Agent의 답을 먼저 저장하고 요청을 기록한다. 그 사이에 프로세스가 죽어도 같은 요청을 다시 보내면 마저 기록한다 [실행]. 대화 쪽 기록이 거절되면 요청은 실패하지만 하위 Agent의 답은 남는다.
- **이미 닫힌 질문.** 저장된 답이 이 요청의 답과 같으면 누가 했든 건너뛰고 이어 간다. 다르면 `QUESTION_NOT_PENDING`이다. “허용”을 누른 사람은 다른 사람이 먼저 거절했다는 것을 알게 된다 [실행]. 오류를 받은 화면은 그 항목을 `cancelled`로 바꿔 다시 보내면 나머지 답을 받는다.
- **다음 응답.** 부모 run을 끝에서부터 따라가므로 화면이 이미 받은 이벤트를 다시 보내지 않는다. 아직 일하는 하위 Agent를 다시 알리고, 부모를 이어 가는 run의 답까지 보낸다 [실행]. `resume`에 하위 Agent의 질문이 있으면 `cancelled`뿐이어도 앞 메시지를 다시 보낸 요청으로 보지 않는다. 부모를 따라간 다음 마지막 메시지를 맡은 run도 따라가며, 이때 부모와 그 앞의 run은 뺀다. 카드에서 끝나면 그 뒤의 run은 따라가지 않는다 [실행].
- **끝나는 곳.** 응답은 하위 Agent의 질문에서 끝난다. 지나가는 질문은 셋이다. 이 요청의 `resume`이 답한 것, 이 요청을 처음 기록할 때 이미 닫혀 있던 것, 요청자가 답할 수 없는 것이다. 요청자가 답할 수 없는 질문은 다른 사람이 답한 뒤에도 카드로 싣지 않는다. 저장된 질문을 오래된 것부터 보고 정하므로 같은 요청을 다시 보내도 같은 곳에서 끝난다 [실행]. 질문이 닫힌 때는 답을 받았으면 답한 시각, 만료됐으면 만료 시각, 취소됐으면 그 도구 호출이 끝난 시각이다. 만료 시각이 지났으면 아직 열린 것으로 저장돼 있어도 닫힌 질문으로 본다. 하위 Agent를 기다리느라 시작하지 못한 run의 응답에도 같은 규칙을 쓴다. `may_answer`의 답이 그 사이 바뀌면 다시 보낸 요청은 처음과 다른 곳에서 끝날 수 있다 [실행]. 질문이 아직 열려 있으면 응답이 열린 채 남을 수도 있다. 저장된 답과 실행에는 영향이 없다.
- `resume`을 받는 다른 호출(`receive`, `accept_agui`, `accept_agui_with`, `respond_thread`, `dispatch_agui`)도 하위 Agent의 질문에 한 답을 받는다 [실행]. Task의 질문 ID가 `resume`에 있으면 `INVALID_ARGUMENT`다.

**카드가 오지 않는 화면이 있다.** 새로 연 화면, 두 번째 기기, 그룹 방, `subscribe`만 쓰는 앱은 하위 Agent의 질문을 `questions_for`로 읽어야 한다. 구독은 보는 사람이 누구인지 모르기 때문이다. `respond`는 커서 없는 AG-UI 1.0 요청만 `respond_run`처럼 다루므로 [코드], 다른 요청에는 카드가 오지 않는다. Task는 `subscribe`와 `respond_thread`가 `stonetread.task`의 `waiting_input`으로 알리고, `respond_run`은 지금처럼 알리지 않는다. `agui::interrupt`가 카드와 같은 모양을 만들고, 맡긴 일의 질문이면 `metadata.stonetread.origin`에 `threadId`, `taskId`, `path`를 넣는다. 요청자가 답할 수 없는 질문이면 `respond_run` 응답은 연결 유지 신호만 보내며 열려 있다.

## 호환과 업그레이드 {#upgrade}

0.1.0 워커를 모두 내리고, 업그레이드하고, 다시 시작한다. 지금 `main`을 쓰는 앱도 같다. 0.2.0에는 이미 마이그레이션 0010이 있고 [저장소 문서](storage.md)가 이 절차를 요구하므로, 두 버전을 섞어 돌리는 절차는 두지 않는다. 되돌리려면 백업과 그에 맞는 바이너리를 함께 쓴다. 승인 화면이 없는 앱은 `delegated_approvals(false)`로 둔다. 그러면 다음 표는 해당하지 않는다.

| 0.1.0을 쓰던 앱 | 달라지는 것 |
| --- | --- |
| `delegate_task`에 승인 도구가 있다 | `run.wait()`에는 `Interrupted`가, `respond_run`에는 카드가 온다. 1:1 앱은 대화 승인을 처리하던 코드가 그대로 받는다. 카드가 답 없이 만료된 뒤의 결과까지 받으려면, `expires_at`이 지난 뒤 `run.wait()`를 한 번 더 부른다. 새로 연 화면과 두 번째 기기에는 카드가 오지 않으므로 `questions_for`로 목록도 그린다. `run.wait()`나 observer의 질문을 방에 올리는 앱은 `q.origin.is_delegated()`인 것을 빼고, 답할 사람에게 목록을 보인다. |
| 〃 | 모델이 읽는 `delegate_task` 설명의 “승인이 필요한 일은 직접 하라”에 “직접 할 도구가 있으면”이 붙는다. 대화 Agent에게 도구가 없는 일은 맡긴다. |
| 〃, `subscribe`나 `respond_thread`, `DispatchHandle`만 쓴다 | 카드가 오지 않고 최대 15분 기다린다. `respond`도 커서를 주거나 AG-UI 1.0 요청이 아니면 같다. `questions_for`로 목록을 그리거나 `Subagent::refuse_questions(true)`로 묻지 않게 한다. |
| Task에 승인 도구나 정책 없는 MCP Toolset이 있다 | 묻고, 기본으로 24시간까지 기다린다. 기다리는 동안 제한 시간도 멈춘다. 기한은 [시계와 만료](#clock)에 적은 설정으로 바꾼다. `task.wait()`만 부르던 앱은 `wait_for_questions`를 쓰거나 목록을 보인다. AG-UI 앱은 답을 받을 경로도 만든다. 아무도 보지 않는 Task는 `refuse_questions`로 시작한다. |
| 대화를 확인하는 `gate`나 도구 본문이 있다 | 맡긴 일에서 `gate`는 지금처럼 거절하고, 본문은 승인을 받은 뒤에 실패한다. `cx.conversation_id()`를 `cx.origin().thread.as_ref()`로 바꾼다. |
| `may_answer`를 등록했다 | 맡긴 일의 질문에도, 목록을 읽을 때도 불린다. `q.origin`을 검사하고 상태를 바꾸지 않게 한다. |
| “이 대화에서 허용”을 받아 두었다 | 같은 Agent, 키, 계정, 요청자의 Task에도 쓰인다. `any_requester`로 받았으면 요청자가 달라도 쓰인다. 원하지 않으면 철회하거나 기억 키를 바꾼다. |

설정과 상관없이 셋이 달라진다.

- 지운 대화의 질문에 `answer(&thread, ..)`로 답하면 오류가 `QUESTION_NOT_PENDING`에서 `THREAD_DELETED`로 바뀐다. `answer_run`은 그대로다 [실행].
- Rust에서 `TaskStatus`를 빠짐없이 `match`하거나 `PendingQuestion`, `QuestionBody`, `SubagentSnapshot`, `ResponseSubmission`, `ResponseRecorded`를 직접 만들면 컴파일이 깨진다. `_ =>`를 더하고, `PendingQuestion::new`를 쓰고, 새 필드를 채운다. `stonetread-agui`를 직접 쓰면 `Subscriptions::response`의 인자도 바뀐다. 앱이 만든 Store는 [저장](#storage)의 다섯도 따른다.
- 마감 전에 끝났는데 늦게 읽은 Task의 결과는 `Expired`가 아니라 `Completed`가 된다. 끝난 Task가 잡고 있던 공유 업무는 기한 전에도 풀린다.

지금 `main`을 쓰는 앱은 넷을 더 본다. `wait_tasks`와 `wait_for`는 뜻이 같지만, 고른 Task가 사람을 기다리면 그 답이 올 때까지 기다린다. 같은 `request_id`로 다시 시도할 때는 `refuse_questions`도 같아야 한다. `run_snapshot`과 관리용 run API에는 하위 Agent가 사람을 기다리는 동안 부모 run이 `succeeded`로 보이므로 `questions_for`로 확인한다. [Agent 정의](agent-definitions.md)의 `toolsets`에 `approval: true`를 적은 도구를 `Agent::permissions()`가 `Open`이 아니라 `Approval`로 보인다.

## 구현 순서 {#order}

단계마다 PR 하나로 병합한다. `delegated_approvals`는 3부터 공개하고 11 전까지 기본으로 꺼 둔다. 그래서 어느 단계에서 멈춰도, 켜지 않은 앱에서는 맡긴 일의 승인이 필요한 호출을 지금처럼 거절한다. [설정과 상관없이 달라지는 것](#upgrade)은 그 변경이 들어간 단계부터 달라진다. 저장이 걸린 테스트는 두 저장소에서 모두 돌린다.

0.2.0은 11까지 끝낸 뒤에 낸다. 더 일찍 내야 하면 7까지로도 Rust 앱의 Task 승인은 담을 수 있다. 그때는 기본값을 꺼 둔 채로 내고, 하위 Agent와 Python, AG-UI가 있는 8부터는 0.3.0에서 한다. 8과 10은 core의 공개 타입에 필드를 더하는데, `v0.2.0` 태그가 생기면 호환성 검사가 이를 막기 때문이다 [코드]. 0.3.0에서도 1처럼 호환성 검사부터 고쳐야 한다 [코드]. “예”로 정한 기본값도 그때는 0.3.0부터 적용된다.

| 단계 | 내용 | 통과할 테스트 |
| --- | --- | --- |
| 1 | [`compatibility.yml`](../../.github/workflows/compatibility.yml)이 `v0.2.0` 태그가 생길 때까지 `v0.1.0`과 비교하게 한다. 지금은 `main`이 이미 0.2.0이라 core의 깨지는 변경도 막는다 [코드]. 저장소의 `docs/development/release.md`도 고친다. | core의 깨지는 변경은 통과하고 엔진의 깨지는 변경은 막힘 |
| 2 | 실패한 `gate`와 `may_answer`, 맡긴 일의 거절을 로그에 남긴다. Agent 정의에서 `approval: true`로 좁힌 Toolset 도구를 `Open`으로 보이는 `permissions()`를 고친다. | 로그 한 줄, 승인으로 보이는 Toolset 도구 |
| 3 | `delegated_approvals`. 엔진의 `EngineSettings`는 앱이 직접 만들 수 있어 필드를 더하지 않고, `EngineBuilder`의 메서드로 받는다 [코드]. 켜면 동의의 조회, 저장, 재검사가 일을 맡긴 대화를 쓴다. 답과 만료가 대화를 먼저 잠근다. | 대화의 동의로 Task 실행, 다른 요청자와 대화에서는 안 쓰임, `any_requester`, 끄면 지금과 같음 |
| 4 | `CallOrigin`, `launched_by`, `default_may_answer`, `PendingQuestion::new`, `WaitingInput`, 테스트 도우미. 새 상태값으로 깨지는 예제 [`team-interop`](../../examples/team-interop/src/lib.rs)도 고친다. | 대화, 하위 Agent, Task의 `gate`가 같은 대화를 봄, `path`, `origin`이 없는 질문에 답하기 |
| 5 | Task가 묻고 이어 간다. 스케줄러의 세 경우, C의 시작 검사, 중지, 1분 확인. | 세 경우, 먼저 시작한 C, 이벤트가 왔을 때 읽히는 질문, 승인과 취소의 경합, Task에서 준 동의의 철회, 보관한 대화에서 만료돼도 남는 run 없음, 보관과 답이 겹쳐도 남는 호출 없음, 임대보다 오래 멈췄던 워커, 0.1.0과 지금 `main`이 저장한 Task |
| 6 | 시계, 24시간 만료, 묻기 한도, 재실행 질문 | 겹친 질문 둘, 마감보다 긴 대기, 늦게 알아차린 질문과 결과를 스케줄러보다 명령이 먼저 만난 경우, 시작할 워커가 없는 C, 공유 업무의 임대, 세 번 거절과 만료, 새 지시 뒤 다시 묻기 |
| 7 | `questions_for`, `answer(&thread, ..)`, `wait_for_questions`, `unapproved_tools`, `TaskOptions::refuse_questions` | 사람마다 다른 목록, 다른 대화의 ID, 여러 일의 답과 일부 실패, `THREAD_ARCHIVED`와 `THREAD_DELETED`, 남의 질문에 깨지 않는 대기 |
| 8 | 하위 Agent의 기한, 결과와 취소의 전달, `run.wait()`, `Subagent::refuse_questions`. `SUBAGENT_ERROR`에는 마지막 run의 오류 코드를 쓴다. | 대화 승인을 처리하는 함수를 그대로 씀, 승인 도구와 `delegate_task`를 함께 부른 단계, 이어지는 질문들의 기한, 만료된 질문과 막 답한 질문에서 `run.wait()`가 돌려주는 것, 부모를 두 번 취소, `spawn_agent`로 맡겨도 묻지 않음 |
| 9 | Python. [`_records.py`](../../crates/stonetread-py/python/stonetread/_records.py), 스텁, `parity.toml`을 함께 고치고 `origin`에는 기본값을 둔다. | 5~8의 대표 상황 |
| 10 | AG-UI의 카드와 `resume`, 응답 기록, `agui::interrupt`와 이를 부르는 Python의 `agui_interrupt`. 엔진의 `Incoming`은 앱이 직접 만들 수 있어 필드를 더하면 컴파일이 깨진다 [코드]. 그래서 하위 Agent의 답은 이미 있는 `answers`에서 골라낸다. | 카드에 답하고 끝까지, 하위 Agent 둘, 두 번 묻는 일의 모든 요청 재전송, 답을 저장한 직후 죽은 프로세스, `resume`에 든 Task의 질문, 방에 새지 않는 인자 |
| 11 | **기본값을 정한 대로 바꾼다.** 문서, 예제, 변경 기록. | 이 문서의 예, 끈 앱의 거절, 모델이 읽는 `delegate_task` 설명 |

- 지금의 거절을 확인하는 테스트 셋은 11에서 바꾼다. [`teams.rs`](../../crates/stonetread/tests/teams.rs)의 `worker_cannot_prompt_a_human`, [`subagents.rs`](../../crates/stonetread-engine/tests/subagents.rs)의 `a_sub_agent_cannot_ask_and_uses_a_grant_of_its_parents_conversation`과 `a_child_uses_only_its_own_skill_grant_in_the_parent_thread`다. `ask_user`와 `post_question`을 막는 확인은 남긴다. 모델이 읽는 `delegate_task` 설명의 “승인이 필요한 일은 직접 하라”에는 “직접 할 도구가 있으면”을 붙인다. 하위 Agent의 카드는 기한이 짧고 새로 연 화면에 오지 않기 때문이다. 묻지 않게 설정한 Agent에는 지금 문장을 남긴다.
- 문서는 [Subagent](subagents.md), [Task와 Run](task-and-run.md), [협업](collaboration.md), [Permission](permissions.md), [선언형 Permission](declarative-permissions.md)과 저장소의 `docs/development/invariants.md`, 예제는 [`deskhand`](../../examples/deskhand/src/observers.rs)와 `room-booking`을 고친다. Agent Navigator의 목록 화면은 그다음이다.

## 이번에 하지 않는 것 {#out-of-scope}

- **맡긴 일의 `ask_user`와 `post_question`.** 허락이 아니라 대화다. 정보가 모자라면 결과로 돌려주고 맡긴 쪽이 묻는다.
- **보는 사람을 아는 구독.** 구독으로도 카드를 주려면 필요하다. Task 하나를 구독하게 하자는 [#28](https://github.com/budeul-ai/stonetread/issues/28)이 구현되면 그 구독에 Task의 카드를 실을 수 있다. 그때까지는 목록을 쓴다.
- **일을 맡기는 호출 자체의 승인.** 앱의 `gate`가 `delegate_task`에 승인을 요구하면 지금처럼 거절한다. 맡긴 뒤의 실제 행동을 물을 수 있다.
- **여러 명의 승인, 일이 끝난 뒤에도 남는 거절 기억, 여러 대화를 모은 승인함.** 역할 확인은 `may_answer`로, 늘 막을 일은 `gate`로 된다. 승인함은 앱이 observer로 만들 수 있다.
- **대화 자체의 카드에 지금 있는 문제 둘.** 카드가 열린 채 새 메시지를 보내면 응답이 아무것도 보내지 않고 열려 있다. 카드가 만료된 뒤 `cancelled`를 보내면 닫힌 카드가 다시 오고 마지막 답은 오지 않는다 [실행]. [#29](https://github.com/budeul-ai/stonetread/issues/29)에서 따로 고친다.

## 확인한 것과 남은 것 {#verified}

시제품은 둘이다. 하나는 Task, 시계, 하위 Agent, 목록과 답을, 다른 하나는 AG-UI를 구현했다. MySQL은 9.7.4이고, 기존 테스트는 8.4.13에서 돌렸다. 몇 시간씩 기다리는 상황은 시험용 시계를 앞당겨 만들었다.

| 돌린 것 | 결과 |
| --- | --- |
| Task, 시계, 하위 Agent, 목록과 답의 시나리오 110개 | MemoryStore와 MySQL에서 모두 통과. 그중 둘은 SQL 수를 세므로 MySQL에서만 뜻이 있다. MySQL 8.4.13에서는 109개를 돌렸고 모두 통과했다. |
| 승인과 취소를 동시에 보낸 Task 40개 | 받아들인 답은 돌릴 때마다 달라 MemoryStore에서 0~9개, MySQL에서 32~40개였다. 어느 때든 호출마다 많아야 한 번 실행했고, 열린 질문이나 끝나지 않은 run은 남지 않았다. |
| AG-UI 시나리오 31개 | 두 저장소에서 각각 30개 통과. 실패한 하나는 `may_answer`의 답이 바뀐 뒤 같은 요청을 다시 보낸 경우다. 카드에서 끝났던 응답이 마지막 답까지 이어졌다([본문](#agui)). 표준 JavaScript 클라이언트(`@ag-ui/client` 1.0.2)를 HTTP로 연결한 시나리오 7개는 MemoryStore에서만 돌렸고 모두 통과했다. |
| 0.1.0과 지금 `main`이 MySQL에 남긴 Task | 이어받아 묻고, 10시간 뒤의 승인으로 끝냈다. |
| 기존 테스트 | 설정을 끄면 엔진 948개, Store 1,211개, `stonetread` crate 428개가 통과했다. 실패한 하나는 시제품의 시험용 타입 때문이다. 켜면 여기에 더해 지금의 거절을 확인하는 [테스트 셋](#order)이 실패한다. |
| MySQL에서 잰 것 | 쉬는 워커가 한 번 살필 때 SQL은 기다리는 Task가 없을 때도 24개일 때도 약 6번, 1분에 한 번 살필 때는 127번이다. 앞선 시제품에서 정한 순서로 잠그면 교착이 없었고 반대로는 18번이었다. 따로 한 번 있었던 교착은 시제품이 바꾸지 않은 임대 갱신과 run 종료 사이의 것이다. |

더 단순한 규칙 넷은 돌려 보니 실패해 쓰지 않았다. 시계를 스케줄러가 알아차린 때부터 멈추면 그 사이 Task가 만료됐고, 명령이 시간만 보고 Task를 만료시키면 제때 끝난 결과 20개 중 19개 이상이 사라졌고, 끝난 Task의 임대를 기한까지 두면 다른 Task가 그 일을 맡지 못했고, 응답 기록을 지금대로 두면 하위 Agent의 답이 든 `resume`이 거절됐다. 핵심 시제품은 테스트를 빼고 1,610줄을 더하고 194줄을 지웠으므로 작은 변경은 아니다.

**아직 돌리지 않은 것**

- 두 시제품을 합친 빌드, Python, CopilotKit과 Agent Navigator, 고친 호환성 검사, 프로세스를 실제로 죽이는 시험(코드 안에서 멈춰 흉내만 냈다)
- 하위 Agent가 여러 번 물을 때의 기한(첫 질문의 15분만 보았다). 시작하지 못한 run의 `run.wait()`가 같은 요청자의 질문에만 돌아오는 규칙(시제품은 다른 사람의 질문에도 돌아왔다). 답할 사람이 아무도 없으면 거절하는 규칙(시제품에는 없다)
- `resume`에 든 Task의 질문을 거절하는 것, 엔진이 `answers`에서 하위 Agent의 답을 골라내는 것, 목록에서 고른 카드를 새 화면의 `resume`으로 답하는 것
