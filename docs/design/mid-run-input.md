# 도는 run에 온 입력과 기다리지 않는 질문

agent가 사람에게 묻고도 일을 계속하게 한다. 도는 run이 단계마다 자기에게 온 새 입력을 읽는다는 규칙 하나와, 그 위에 얹는 질문.

**상태: 합의됨(2026-11-15, [결정 G](decisions.md#e부터-m까지)).** 규칙은 [실행부](runtime.md),
[출력부](output.md), [저장부](storage.md), [API](api.md)에 들어 있다. 이 문서는 왜 그렇게 정했는지와
확인한 것을 담은 자세한 설명이다.

## 왜 필요한가

이 결정 전의 설계에서는 agent가 사람에게 물으면 run이 거기서 끝났다(R4). 답이 올 때까지 아무 일도 하지 않았다.
그리고 run은 시작할 때의 thread까지만 읽었으므로, agent가 일하는 중에 사람이 한 말은 그 run이 끝난 뒤
다음 run이 읽었다.

필요한 것은 Codex 같은 동작이다. agent가 질문을 던져 놓고 할 수 있는 일을 계속하고, 답이 오면 하던 일의
다음 단계에서 읽는다.

## 규칙 하나: run은 단계마다 자기에게 온 새 입력을 읽는다

단계(step)는 모델 호출 하나와 그 호출이 부른 도구의 실행이다. run은 단계를 시작하기 직전, 곧 모델을
부르기 직전에 자기에게 온 새 입력이 있는지 본다. 자기에게 온 입력은 둘이다.

1. 이 agent가 이 thread에서 기다리지 않고 물은 질문에 온 답.
2. 같은 사람이 같은 agent에게 시킨, 줄 서 있는 run. 곧 그 사람이 agent가 일하는 중에 더 보낸 메시지다. 그 줄 선
   run에 `starts_after`나 고른 스킬이 있거나, 그 run이 멈춘 단계를 이어 가는 run이면 합치지 않는다. 그 run은 뒤에
   따로 돈다.

있으면 run의 쓰기 확인과 함께 한 트랜잭션으로 세 가지를 한다.

- run이 읽는 경계(`input_through_seq`)를 thread의 지금 메시지 순번으로 올린다.
- 그 답에 "이 run이 읽었다"고 적는다.
- 줄 서 있던 그 run을 `merged`로 바꾸고, 어느 run에 합쳐졌는지 적는다.

그다음 새 경계로 모델 요청을 만든다. 전의 "run은 시작할 때의 thread까지만 읽는다"가 "run은 단계마다
그때까지의 thread를 읽는다. 단, 자기에게 온 입력이 있을 때만 경계를 올린다"로 바뀌었다. 단계를 시작하는 쓰기는
입력이 없어도 언제나 그 단계의 모델 호출 행을 쓴다. 경계만 그대로 둔다.

run이 시작할 때도 같은 답을 읽는다. agent를 조립한 뒤의 준비 쓰기가 첫 경계를 thread의 마지막 메시지 순번으로
두고, 그 agent에게 답은 왔는데 아무 run도 읽지 않은 질문(물은 run을 시킨 사람이 이 run의 것과 같은 것)에 이 run이
읽었다고 적는다. 그래서 이 run을 끝내는 트랜잭션이 그 답을 읽을 run을 또 줄 세우지 않는다.

이 규칙이 지키는 것이다.

- **잃지 않는다.** run이 마지막 답을 쓰는 중이면 다음 단계가 없어서 읽지 못한다. 그때는 지금 규칙
  그대로다. 줄 선 run은 이 run이 끝난 뒤에 시작하고, 읽히지 않은 답은 그 agent의 새 run을 만든다. run을
  끝내는 트랜잭션이 읽히지 않은 답이 있는지 보고, 주기적으로 도는 점검이 한 번 더 본다.
- **남의 것은 가져오지 않는다.** 다른 사람이 시킨 run과 다른 agent에게 온 메시지는 합치지 않는다. 다만
  경계가 올라가면 그 사이에 thread에 쌓인 다른 메시지도 보인다. 새 run이 시작할 때 보는 것과 같다.
- **인계해도 같다.** 경계는 run 행에 적혀 있고, 올리는 것이 확인을 거친 쓰기다. 인계받은 pod도 같은
  context를 만든다. 모델을 부를 때마다 그때의 경계를 `st_model_calls`에 남겨서, 어느 호출이 어디까지
  읽었는지 뒤에 알 수 있다.
- **순서.** 도구 호출과 그 결과 사이에 저장된 메시지는 지금 규칙대로 그 덩어리 뒤로 옮겨 읽는다.
- **합쳐진 run.** `run()`이 돌려주는 handle의 상태는 `queued`다. 도는 run이 다음 단계에서 그 입력을 읽으면
  `merged`가 된다. `merged`가 된 run은 시작하지 않는다. 그 run의 handle로 끝을 기다리면 합친 run이
  끝날 때 함께 끝난다. `RunObserver`에는 합친 run이 끝날 때 한 번만 알린다.
- **끝이 있다.** 사람이 계속 말을 걸어도 run은 단계 수의 한도에서 끝난다. 그 뒤의 메시지는 다음 run이
  읽는다.

예다. agent X가 빌드를 돌리면서 질문을 던지고, 빌드가 도는 중에 답이 온다.

| seq | thread에 저장되는 것 | run A (agent X, 시킨 사람 kim) |
| --- | --- | --- |
| 10 | kim: "릴리스 준비해서 배포해 줘" | 시작한다. 경계 10 |
| 11 | X: 도구 호출 `build()`와 `ask_user(wait=false)` | 단계 1 |
| 12 | 도구 결과 `ask_user`: 물었다 | 바로 돌아온다. 화면에 질문 카드가 뜬다 |
| 13 | kim: "스테이징부터" (질문의 답) | `build()`가 도는 중에 왔다 |
| 14 | 도구 결과 `build`: ok | |
| | | 단계 2 직전에 답을 읽는다. 경계 14 |
| 15 | X: 도구 호출 `deploy(staging)` | 단계 2 |

단계 2의 모델 요청은 `10, 11, 12, 14, 13` 순서다. 도구 결과 둘이 호출 바로 뒤에 오고, 답이 그 뒤다.

## 기다리지 않는 질문

위 규칙에 얹는 얇은 층이다. 규칙만 있어도 agent가 글로 묻고 사람이 답한 것을 다음 단계에서 읽는 것은
된다. 질문을 따로 두는 이유는 셋이다. 선택지가 있는 카드를 그릴 수 있다. agent가 여럿인 thread에서
답이 물은 agent에게 간다. 질문이 열려 있는지 답이 왔는지를 모든 화면이 똑같이 안다.

| | 기다리는 질문 | 기다리지 않는 질문 |
| --- | --- | --- |
| 묻는 법 | `ask_user(wait=true)`, 도구의 `Gate::input` | `ask_user(wait=false)`, 도구 안에서 `cx.post_question(...)` |
| run | interrupt로 끝난다 | 계속한다. 도구 호출은 "물었다"로 바로 성공한다 |
| 그 agent의 줄 선 run | 답이 올 때까지 시작하지 않는다 | 붙잡지 않는다 |
| 화면 | AG-UI interrupt다. 열려 있는 동안 표준 클라이언트는 새 메시지를 보내지 못한다 | activity 메시지(질문 카드, 종류 `stonetread.question`)다. 사람은 계속 말할 수 있다 |
| 답이 오는 길 | 요청의 `resume`에 실려 온다 | 사람의 메시지로 온다. 어느 질문의 답인지 표시가 붙는다 |
| 답이 온 뒤 | 그 agent의 다음 run이 그 도구부터 실행한다 | 물은 run과 시킨 사람이 같은 run이 읽는다. 물은 run이 돌고 있으면 그 run의 다음 단계가, 끝났으면 그 사람의 일을 하는 그 agent의 run(도는 것, 줄 선 것, 없으면 새로 만든 것)이 읽는다 |

- **누가 고르는가.** `wait`는 모델이 `ask_user`를 부를 때 고른다. 답 없이는 한 걸음도 못 가면 기다리고,
  가정을 두고 계속할 수 있으면 기다리지 않는다. 모델이 `wait`를 빼고 부르면 기다린다. 답을 바라고 물었다고
  본다. 앱은 `ask_user`를 넣을 때 한쪽으로 고정할 수 있다.
- **답하는 길은 둘이다.** 화면은 사람의 메시지에 질문의 id를 실어 보내고(`metadata.stonetread.questionId`),
  `receive`가 그것을 답으로 읽는다. 앱은 `runtime.answer(...)`를 부를 수도 있고, 그러면 프레임워크가 답한
  사람의 메시지를 만들어 넣는다. 그 답은 `Answer::reply(..)`다. 승인이나 거절(`approve`, `reject`)로 답하면
  INVALID_ARGUMENT다. 어느 쪽이든 thread에는 사람의 메시지 하나가 남고 질문은 닫힌다. 먼저
  온 답 하나만 받는 것은 승인과 같다. 이미 닫혔거나 없는 질문을 가리키는 메시지는 보통 메시지로 저장하고,
  요청은 실패시키지 않는다.
- **모델이 읽는 것.** 답은 이름을 붙인 user 메시지이고, 앞에 어느 질문의 답인지가 붙는다.
- **누가 답을 읽는가.** 그 agent의 run 가운데 시킨 사람이 물은 run의 것과 같은 run이다. 물은 run이 아직 돌고
  있으면 그 run이 읽는다. 아니면 그 agent의 도는 run이 그 사람의 것이면 그 run이, 아니면 그 사람의 줄 선 run이,
  그것도 없으면 물은 run을 이어 가는 새 run이 읽는다. 다른 사람이 시킨 run은 그 답을 읽지 않는다
  ([결정 I](decisions.md)).
- **run이 끝난 뒤.** 열린 질문은 열린 채로 둔다. 답이 오면 위의 차례로 읽을 run을 정하고, 새로 만드는 run은
  물은 run을 이어 가는 것으로 적고(`continues_run_id`) 그 요청(클라이언트 도구, 시킨 사람)을 물려받는다. 승인을
  이어 가는 run과 같은 규칙이다. 따로 "답을 기다리는" 동작은 없다. 더 할 일이 없으면 agent는 run을 끝내면 된다.
- **닫히는 때.** 답이 왔을 때, 만료됐을 때(`expires_in`), 그 run이나 thread를 중지했을 때다. 만료돼도 물은
  도구 호출은 그대로다. 호출은 이미 "물었다"로 성공했다.
- **막는 것이 없다.** 열린 질문은 그 agent의 다음 run을 붙잡지 않고, thread가 한가한지를 정하는 데도
  들지 않는다. 구독이 질문 때문에 열려 있지 않는다.
- **쓰는 모양과 키.** 모양은 둘이다. `ask_user(wait=false)`는 질문, "물었다"는 도구 결과, 카드를 한
  트랜잭션으로 쓴다. 도구 안의 `cx.post_question`은 물을 때 질문과 카드를 한 트랜잭션으로 쓰고, 도구의 결과는
  도구가 돌아올 때 쓴다. 그 사이에 프로세스가 죽으면 질문은 열린 채 남고 호출은 보통의 규칙대로 `unknown`이
  된다. 질문의 키는 그 도구 호출의 키에서 온다: 도구가 남긴 n번째 질문은 `<tool call 키>:q<n>`이다
  (`QuestionId::posted(&call, n)`). `ask_user(wait=false)`의 질문은 `<tool call 키>:q1`이다. 다시 실행되는
  도구는 n을 1부터 다시 세며 같은 차례로 물어야 하고, 그러면 키가 되풀이되어 질문이 두 번 생기지 않는다.
- **화면.** 카드의 id는 `card-`에 질문의 id를 붙인 것이다. 카드는 같은 id의 activity 메시지를 갈아 끼워
  상태를 바꾼다(열림, 답함, 만료, 취소). 질문을 남긴
  뒤의 변화(답, 만료)는 그때 thread에 도는 run이 있으면 그 run 안에, 없으면 감싸는 run 안에 싣는다
  ([출력부](output.md#run이-아닌-소식)). AG-UI의 interrupt가 아니므로
  `RUN_FINISHED`에 싣지 않는다.

## 일하는 중에 화면이 보내는 방법

run이 도는 중에는 화면이 표준 클라이언트의 `runAgent()`를 또 부르면 안 된다. 실제 클라이언트로 확인했다.
요청은 둘 다 나가지만, 먼저 시작한 run이 끝날 때 자기가 알던 메시지 목록으로 덮어써서 두 번째 메시지와
그 답이 화면에서 사라진다. `isRunning`도 먼저 run이 도는 중에 false가 된다.

그래서 엔드포인트가 하나 는다.

| 엔드포인트 | 하는 일 | 화면에서 부르는 때 |
| --- | --- | --- |
| `POST /threads/{id}/messages` | 메시지를 받고 run을 줄 세운다. `receive`와 `run`을 부르는 것은 `/runs`와 같고, SSE를 돌려주지 않는다 | run이 도는 중에 사람이 메시지를 보내거나 질문에 답할 때 |

그 화면에는 이미 열린 스트림이 있다. 자기가 시작한 run의 응답이거나 thread에 붙은 구독이다. 보낸 메시지와
그 뒤의 일은 그 스트림으로 온다. 웹의 agent 클래스가 `isRunning`을 보고 `runAgent()`와 이 요청 가운데
하나를 고른다. 질문의 답은 메시지의 `metadata.stonetread.questionId`에 질문의 id를 싣는다. 보내는 메시지의
`metadata`와 `name`이 서버까지 오는 것도 확인했다.

## 쓰는 모양

agent에 넣는 것과, 앱이 만든 도구 안에서 묻는 것이다.

**Rust**

```rust
let agent = Agent::builder("deployer")
    .model("qwen3.7-plus")
    .tool(build)
    .tool(deploy)
    .tool(tools::ask_user())   // 모델이 부를 때 wait를 고른다. .always_wait(), .never_wait()로 고정한다
    .build()?;

/// 릴리스를 준비한다.
#[tool]
async fn plan_release(cx: &ToolContext, version: String) -> ToolResult<String> {
    // 질문을 남기고 바로 돌아온다. run은 계속된다.
    let question = cx
        .post_question(Question::new("릴리스 노트를 고객에게도 보낼까요?").choices(["보낸다", "보내지 않는다"]))
        .await?;
    Ok(format!("{version} 준비를 시작했다. 질문 {}의 답은 나중에 메시지로 온다.", question.id))
}
```

**Python**

```python
agent = Agent(
    "deployer",
    model="qwen3.7-plus",
    tools=[build, deploy, tools.ask_user()],   # 모델이 부를 때 wait를 고른다. ask_user(wait=True)로 고정한다
)

@tool
async def plan_release(ctx: ToolContext, version: str) -> str:
    """릴리스를 준비한다."""
    # 질문을 남기고 바로 돌아온다. run은 계속된다.
    question = await ctx.post_question("릴리스 노트를 고객에게도 보낼까요?", choices=["보낸다", "보내지 않는다"])
    return f"{version} 준비를 시작했다. 질문 {question.id}의 답은 나중에 메시지로 온다."
```

run이 도는 중에 화면이 보내는 메시지와 답을 받는 엔드포인트다. `receive`가 메시지의 `metadata.stonetread.questionId`를
보고 답을 가려낸다. 답은 물은 agent에게 프레임워크가 전하므로, 앱은 보통 메시지에 대해서만 답할 agent를
고른다.

**Rust**

```rust
async fn post_message(
    State(app): State<App>, me: Me, Path(thread): Path<ThreadId>, Json(request): Json<RunAgentInput>,
) -> Result<StatusCode, ApiError> {
    let received = app.runtime.receive(&thread, &request, &me.author()).await?;
    // received.answers: 질문의 답으로 읽은 메시지. 이미 물은 agent에게 갔다.
    // received.messages: 보통 메시지. 누가 답할지는 앱이 정한다.
    for agent in app.db.responders(&thread, &received.messages).await? {
        app.runtime
            .run(RunRequest::new(&thread, agent)
                .client_tools(received.client_tools.clone())   // 합쳐지지 않고 줄을 서는 run이 쓴다
                .requested_by(me.author()))
            .await?;
    }
    Ok(StatusCode::ACCEPTED)   // SSE는 없다. 이미 열린 스트림이 뒤를 전한다
}
```

**Python**

```python
@app.post("/threads/{thread}/messages", status_code=202)
async def post_message(thread: str, request: dict, me: Me = Depends(current_user)):
    received = await runtime.receive(thread, request, by=me.author)
    # received.answers: 질문의 답으로 읽은 메시지. 이미 물은 agent에게 갔다.
    # received.messages: 보통 메시지. 누가 답할지는 앱이 정한다.
    for agent in await db.responders(thread, received.messages):
        await runtime.run(thread, agent, client_tools=received.client_tools, requested_by=me.author)
```

테스트다. agent가 묻고 나서 빌드를 돌리고, 빌드가 도는 중에 답이 온다. 같은 run의 다음 단계가 답을
읽는다. Python의 테스트도 같은 모양이다([앱 테스트하기](../examples/testing.md)).

```rust
#[tokio::test]
async fn reads_the_answer_at_the_next_step() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("ask_user", json!({"question": "스테이징부터 할까요?", "wait": false}))  // 단계 1
        .then_call("build", json!({}))                                                      // 단계 2
        .then_call("deploy", json!({"env": "staging"}))                                     // 단계 3
        .then_text("스테이징에 배포했습니다");
    let building = Hold::new(); // 테스트가 build()를 붙잡아 둔다

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("deployer").model("scripted")
            .tool(build).tool(deploy).tool(tools::ask_user()).build()?)
        .data(building.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    let run = runtime
        .run(RunRequest::new(&thread, "deployer")
            .message(Message::user("릴리스 준비해서 배포해 줘").author(me.clone())))
        .await?;

    // 1. build()가 도는 중이다. 질문은 열려 있고 run은 끝나지 않았다.
    building.entered().await;
    let question = runtime.snapshot(&thread).await?.pending_questions.remove(0);

    // 2. 답한다. 새 run이 생기지 않고, 돌아오는 표는 답을 읽을 run의 것이다.
    let reader = runtime
        .answer(&thread, [Answer::reply(&question.id, json!("스테이징부터"))], &me)
        .await?;
    assert_eq!(reader.run_id, run.run_id);
    building.release();

    // 3. 단계 3의 모델 요청에 답이 들어 있다. 단계 2의 요청에는 없다.
    let result = run.wait().await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    let seen = |i: usize| model.requests()[i].messages().iter().any(|m| m.text().contains("스테이징부터"));
    assert!(!seen(1) && seen(2));
    assert!(runtime.snapshot(&thread).await?.pending_questions.is_empty());

    runtime.shutdown().await;
    Ok(())
}
```

`answer()`가 돌려주는 것은 승인과 같은 뜻이다. 답을 읽을 run의 handle이다. 위의 차례대로, 물은 run이 돌고
있으면 그 run이고, 아니면 시킨 사람이 같은 그 agent의 도는 run, 그 사람의 줄 선 run, 없으면 새로 만든 run이다.

## 바뀐 것

| 곳 | 바뀐 것 |
| --- | --- |
| 실행부 | "run이 읽는 범위"가 단계마다로 바뀌었다. 단계를 시작하는 트랜잭션이 생겼다. run을 끝내는 트랜잭션은 읽히지 않은 답이 있으면 그 agent의 run을 줄 세운다. 주기적 점검에 "답은 왔는데 읽을 run이 없는 질문"이 든다 |
| 저장부 | `st_questions`에 기다리는지(`blocking`), 답이 실린 메시지(`answer_message_seq`), 답을 읽은 run(`read_by_run_id`). `st_runs.status`에 `merged`, 그리고 어느 run에 합쳐졌는지(`merged_into_run_id`). `st_runs.input_through_seq`가 run 도중에 올라간다. `st_model_calls.input_through_seq`가 호출마다의 읽는 범위를 적는다. 스키마 4차 초안에 들어 있고 MySQL에서 확인했다([저장부](storage.md#확인한-것)의 12, 13, 15번) |
| API | `ask_user`의 `wait`. 도구 안에서 묻는 `cx.post_question(Question)`(Python `ctx.post_question`). `RunStatus::Merged`: 합쳐진 run의 `wait()`는 합친 run이 끝나기를 기다리고, 결과도 그 run의 것이다. `receive`가 돌려주는 것에 읽어 낸 답(`answers`). 대화 스냅숏에 열린 질문(`pending_questions`) |
| 출력부 | activity 종류 `stonetread.question`. 카드의 내용과 상태 |
| run 요약 | run 요약의 "요청"은 run이 읽은 사람 메시지 전부다. 시작할 때의 것과 도중에 읽은 것 |
| 요구사항 | R4에 "기다리지 않고 묻는 경우"를 더했다 |

도구 인자 `wait`와 컬럼 `blocking`은 같은 것의 두 이름이다. `wait=false`로 물은 질문이 `blocking = 0`인
행이다. 이름은 [이름 검토](naming.md#기다리지-않는-질문의-이름)를 거쳤다.

## 정한 것: 결정 G

- **G1. 기다리지 않는 질문을 넣는다.**
- **G2. 일하는 중에 같은 사람이 보낸 새 메시지는 도는 run이 다음 단계에서 읽는다.** Codex에서 일하는
  중에 말을 거는 것과 같은 동작이고, 질문의 답을 읽는 것과 같은 장치를 쓴다. agent마다 끌 수 있다
  (`Agent::builder(..).read_messages_while_running(false)`, Python `read_messages_while_running=False`). 끄면 그 agent의
  run은 전처럼 시작할 때의 thread까지만 읽고, 새 메시지는 다음 run이 읽는다. 질문의 답은 끄더라도 다음
  단계에서 읽는다. 누구의
  run과 합치는가는 줄 선 run과 같다. 시킨 사람이 같을 때만 합친다([결정 I](decisions.md#e부터-m까지)).
  고르지 않은 쪽은 "지금처럼 다음 run이 읽고, 질문의 답만 도중에 읽는다"였다.
- **G3. run이 끝난 뒤의 열린 질문은 열어 둔다.** 답이 오면 새 run을 시작한다. 고르지 않은 쪽은 "run이
  끝나면 닫는다"였다.
- **G4. 기다리지 않는 승인은 지금 넣지 않는다.** 승인을 요청해 놓고 다른 일을 계속하는 것이다. 같은
  장치로 나중에 넣을 수 있다.

## 확인한 것과 못 한 것

2026-11-15에 Qwen Cloud를 실제로 불러 확인했다.

| 확인한 것 | 결과 |
| --- | --- |
| 위 예의 단계 2 요청(도구 결과 둘 뒤에 사람의 답)을 `qwen3.7-plus`와 `qwen3.8-flash`에 보냈다 | 둘 다 `deploy(env: staging)`을 불렀다 |
| 같은 요청에서 사람의 답을 도구 호출과 결과 사이에 두었다 (`qwen3.7-plus`) | 받아들였고 같은 답을 냈다 |
| 같은 요청에서 도구 결과 하나를 뺐다 (`qwen3.7-plus`) | 받아들였고 같은 답을 냈다 |

Qwen은 뒤의 둘을 받아들이지만 OpenAI 호환 API 가운데에는 거절하는 곳이 있다. 도구 호출과 결과를 한
덩어리로 붙이고 빠진 결과를 채우는 규칙은 그대로 둔다.

같은 날 `@ag-ui/client` 1.0.2의 `HttpAgent`를 실제 SSE 응답에 붙여 확인했다
(`conformance/agui-client/q15-mid-run.mjs`).

| 확인한 것 | 결과 |
| --- | --- |
| `name`, `metadata`, 모르는 필드가 있는 user 메시지를 `runAgent()`로 보냈다 | `name`과 `metadata`는 요청에 실려 온다. 모르는 필드는 경고와 함께 빠진다. `forwardedProps`도 그대로 온다 |
| 응답이 300ms 열려 있는 run의 80ms 지점에서 `runAgent()`를 또 불렀다 | 요청이 둘 다 나가고 먼저 것은 끊기지 않는다. 끝난 뒤 화면의 메시지는 첫 run의 것뿐이다. 두 번째 user 메시지와 그 답이 없다. `isRunning`은 두 번째 run이 끝날 때 false가 된다 |

확인하지 못한 것이다.

- CopilotKit이 activity 메시지를 질문 카드로 그리는 것. 웹과 맞춰야 한다.
- CopilotKit의 입력창이 run이 도는 중에 보내기를 막는지, 막는다면 푸는 방법.
