# Testing 예제 {#앱-테스트하기}

모델은 `ScriptedProvider`, 저장소는 `MemoryStore`로 구성하고 직접 정의한 `Tool`, `AgentResolver`, `RunObserver`를 연결한다. 테스트에서 모델의 응답을 정해 두고, 승인·권한·이어가기와 모델에 전달된 메시지를 검증한다. 각 프로그램은 필요한 도구와 앱 데이터를 같은 파일에서 준비한다. 외부 메일, 송금, git 서비스에 요청하지 않는다.

## ScriptedProvider로 응답 고정하기 {#정해-둔-대로-답하는-모델}

`ScriptedProvider`는 모델 요청마다 미리 준비한 응답을 하나씩 반환한다. 응답은 도구 호출이나 텍스트가 될 수 있다. 제공자를 `Runtime`에 등록하고 agent 모델을 `"scripted"`로 설정한다.

**Rust**

```rust
let provider = ScriptedProvider::new()
    .then_call("send_mail", json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
    .then_text("보냈습니다");
```

[전체 코드](../../examples/handbook/src/bin/app-approve-mail.rs)

**Python**

```python
provider = ScriptedProvider(
    [
        Call(
            "send_mail",
            {
                "to": "team@example.com",
                "subject": "회의 취소",
                "body": "내일 회의는 취소합니다.",
            },
        ),
        Text("보냈습니다"),
    ]
)
```

[전체 코드](../../examples/handbook/python/app-approve-mail.py)

- 대본이 다 떨어졌는데 요청이 오면 그 모델 요청은 실패하고(`MODEL_FAILED`), 글이 "the scripted model `m` was asked
  for reply 2, but its script has 1"처럼 몇 번째 답을 바랐는지 말한다. 테스트가 생각보다 모델을 많이 불렀다는 뜻이다.
- **테스트는 `provider.assert_done()`으로 끝난다.** 셋을 본다: 대본의 답을 모두 썼는가, 대본이 빈 채로 온 요청이
  없는가, 대본의 호출이 그 요청이 내놓지 않은 도구를 부르지 않았는가(`then_call("send_mial", ..)` 같은 오타). 하나라도
  어긋나면 "the scripted model was not used as scripted:"와 어긋난 것의 목록으로 panic한다. 없는 도구를 부르는 답이
  일부러인 테스트는 그 답에 `.allow_unoffered()`를 붙인다(`Reply::call("no_such_tool", json!({})).allow_unoffered()`).
  수를 따로 보려면 `remaining()`(아직 쓰지 않은 답)과 `overdrawn()`(대본이 빈 채로 온 요청)을 읽는다. Python은
  `provider.assert_done()`(같은 글로 `AssertionError`를 던진다), `provider.remaining`, `provider.overdrawn`이고, 일부러인
  답은 `Reply(.., allow_unoffered=True)`나 `Call(name, arguments, allow_unoffered=True)`다.
- `queue(reply)`는 `Runtime`을 만든 뒤에 대본 끝에 답을 더한다. 복제한 핸들끼리 대본을 나눠 쓰므로 `Runtime`이
  가진 쪽이 그 답을 낸다. 한 모델의 대본에는 `queue_for(model, reply)`로 더한다.
- `requests()`로 모델이 무엇을 보고 답했는지 테스트한다. 하나가 모델 요청 하나이고, `instructions()`가
  지침을 합친 글, `messages()`가 메시지 목록이다. 한 모델이 받은 것만 보려면 `requests_for(model)`이다.
- 테스트에만 쓰는 것은 `stonetread::testing`(Python `stonetread.testing`)에 따로 있다.
- **Python에서 실패한 hook과 도구의 로그.** `Tool`, `AgentResolver`, `RunObserver`가 예외를 내면 바인딩이
  `logging.getLogger("stonetread")`로 WARNING과 traceback을 남긴다. 도구를 일부러 실패시키는 테스트는 pytest의
  `caplog`로 그 로그를 읽거나, 그 logger의 level을 올려 조용히 한다(`logging.getLogger("stonetread").setLevel(logging.ERROR)`).
- **기다림에는 끝을 둔다.** 시작할 수 없는 run(열린 승인 뒤에 줄 선 run 같은 것)의 `wait()`는 run이 종료될 때까지 기다린다.
  테스트에서 대기 한도를 두려면 Rust는 `tokio::time::timeout`, Python은
  `asyncio.wait_for(run.wait(), 5)`로 감싼다.

### Agent마다 모델 응답을 준비하기 {#agent가-여럿이면-대본도-모델마다}

agent가 둘 이상인 테스트는 agent마다 모델을 따로 주고(`"scripted:writer"`), 대본도 그 모델마다 준다
(`script("writer", [..])`). 대본 하나를 나눠 쓰면 두 run이 모델을 부르는 차례에 따라 답이 서로 바뀔 수 있다.
모델의 이름이 대본에 없는 요청은 기본 대본(`then_*`)에서 받는다.

**Rust**

```rust
let provider = ScriptedProvider::new()
    .script(
        "writer",
        [Reply::text("초안입니다: 내일 회의는 취소합니다.")],
    )
    .script("reviewer", [Reply::text("좋습니다. 그대로 보내도 됩니다.")]);
```

[전체 코드](../../examples/handbook/src/bin/app-model-scripts.rs)

**Python**

```python
provider = (
    ScriptedProvider()
    .script("writer", [Text("초안입니다: 내일 회의는 취소합니다.")])
    .script("reviewer", [Text("좋습니다. 그대로 보내도 됩니다.")])
)
```

[전체 코드](../../examples/handbook/python/app-model-scripts.py)

- 전체 코드는 `writer`가 “초안입니다: 내일 회의는 취소합니다.”를 쓴 뒤 `reviewer`가 그 초안을 읽었는지 검사한다. 기본 대본은 agent가 하나인 테스트에 쓴다. agent가 하나여도 그 agent의 run 둘이 모델을 차례 없이 부를 수
  있으면, 먼저 것이 끝나기를 기다린 뒤에 다음 것을 시작해 차례를 정한다.

## 승인에서 멈추고 이어 가는지

[Tool과 PermissionDecision 예제](tools.md)의 `send_mail`을 그대로 쓴다. 한 번 승인한 뒤 메일이 한 건 기록되고 모델의 답이 “보냈습니다”인지 검사한다.

**Rust**

```rust
let resumed = runtime
    .answer(&thread, [Answer::approve(&asks[0].id)], &me)
    .await?;
assert_eq!(resumed.run_id, waiting.run_id);

// 4. 그 run이 승인된 도구부터 실행하고, 쌓인 메시지까지 읽고 대본의 다음 줄로 답한다.
let result = resumed.wait().await?;
assert!(matches!(result.outcome, Outcome::Succeeded));
assert_eq!(result.text(), "보냈습니다");
assert_eq!(mailer.0.lock().unwrap().len(), 1);
```

[전체 코드](../../examples/handbook/src/bin/app-approve-mail.rs)

**Python**

```python
resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
assert resumed.run_id == waiting.run_id

# 4. 그 run이 승인된 도구부터 실행하고, 쌓인 메시지까지 읽고 대본의 다음 줄로 답한다.
result = await resumed.wait()
assert result.outcome == "succeeded"
assert result.text == "보냈습니다"
assert len(mailer.sent) == 1
assert len(provider.requests) == 2  # 멈춰 있는 동안 모델을 부르지 않았다
assert any("[공지]" in m.text for m in provider.requests[1].messages)
```

[전체 코드](../../examples/handbook/python/app-approve-mail.py)

- 모델 요청은 둘이다. 첫 요청에 모델이 `send_mail`을 부르고, gate가 승인을 요구해 run이 끝난다.
  승인한 뒤에 시작하는 run은 모델을 부르기 전에 답이 온 `send_mail`을 실행하고, 그다음 쌓인 메시지를
  읽고 두 번째 요청을 보낸다.
- 승인 응답이 반환한 핸들의 ID를 대기 중이던 run의 ID와 비교한다. 같은 요청자가 대기 중인 run이 있으면 그 run이 승인된 도구를 실행하고, 없으면 새 run이 요청을 이어받는다.

- 거절도 같은 모양으로 테스트한다. `Answer::reject`로 답하면 도구는 실행되지 않고, 대본의 다음 줄이
  거절을 받은 모델의 답이 된다.
- `error.code()`는 `ErrorCode`를 돌려준다. 값의 이름은 오류 코드를 PascalCase로 쓴 것이다
  (`QUESTION_NOT_PENDING`은 `QuestionNotPending`). Python의 예외 클래스에는 `Error`가 붙는다
  (`QuestionNotPendingError`).

## 거절, 답할 수 없는 사람, 기억한 승인

전체 프로그램은 세 시나리오를 독립된 Runtime으로 실행한다. 각 경우에 어떤 질문이 남고, 도구가 몇 번 실행됐는지를 검사한다.

| 호출 | 입력과 응답 | 확인하는 값 |
| --- | --- | --- |
| `transfer` | 2천만 원 송금 요청 | gate가 거절하고, 은행 대역의 기록은 0건이며, 모델이 1천만 원 한도 초과 사유를 읽음 |
| `send_mail` | `user:1`이 요청한 메일을 먼저 `user:2`가 승인 | `ANSWER_NOT_ALLOWED`, 열린 질문 1개, 메일 0건. `user:1`이 승인하면 메일 1건 |
| `push` | `acme/site`의 `feature`, `fix`를 차례로 요청. 첫 질문에 이 대화에서 계속 승인 | 두 번의 push와 `github.push:acme/site` Grant 1개 |

아래 발췌는 세 번째 시나리오에서 기억한 승인을 조회하는 부분이다. [Tool과 PermissionDecision 예제](tools.md)

**Rust**

```rust
let resumed = runtime
    .answer(
        &thread,
        [Answer::approve(&asks[0].id).remember(Remember::Thread)],
        &me,
    )
    .await?;
let result = resumed.wait().await?;

// 두 번째 push는 같은 키(github.push:acme/site)라서 묻지 않고 실행했다.
assert!(matches!(result.outcome, Outcome::Succeeded));
assert_eq!(git.0.lock().unwrap().len(), 2);
let grants = runtime.grants(GrantQuery::new().granted_by(&me)).await?;
assert_eq!(grants.len(), 1);
assert_eq!(grants[0].key, "github.push:acme/site");
```

[전체 코드](../../examples/handbook/src/bin/app-tool-policy.rs)

**Python**

```python
resumed = await runtime.answer(
    "t-1", [Answer.approve(ask.id, remember="thread")], by="user:1"
)
result = await resumed.wait()

# 두 번째 push는 같은 키(github.push:acme/site)라서 묻지 않고 실행했다.
assert result.outcome == "succeeded"
assert len(git) == 2
grants = await runtime.grants(granted_by="user:1")
assert [g.key for g in grants] == ["github.push:acme/site"]
```

[전체 코드](../../examples/handbook/python/app-tool-policy.py)

운영 앱에서 추가 호출 정책이나 `may_answer`를 사용한다면 테스트 Runtime에도 같은 설정을 적용할 수 있다. [계정 소유자의 승인](skills-and-toolsets.md#누가-승인하는가)

## 기다리지 않는 질문의 답을 다음 단계에서 읽는지

agent가 `ask_user(wait=false)`로 묻고 나서 빌드를 돌리고, 빌드가 도는 중에 답이 온다. 같은 run의 다음
단계가 답을 읽어야 한다([도는 run에 온 입력과 기다리지 않는 질문](../design/mid-run-input.md)).
`build`와 `deploy`는 앱의 도구이고, `Hold`는 앱이 테스트용으로 만든 것이다. 빌드가 시작된 시점을 알리고, 답 “스테이징부터”를 접수한 뒤 빌드를 풀어 준다. `deploy`를 요청하는 세 번째 모델 입력에서 이 답을 확인한다.

**Rust**

```rust
let reader = runtime
    .answer(
        &thread,
        [Answer::reply(&question.id, json!("스테이징부터"))],
        &me,
    )
    .await?;
assert_eq!(reader.run_id, run.run_id);
building.release();
```

[전체 코드](../../examples/handbook/src/bin/app-input-at-tool.rs)

**Python**

```python
reader = await runtime.answer(
    "t-1", [Answer.reply(question["id"], "스테이징부터")], by="user:1"
)
assert reader.run_id == run.run_id
building.release()
```

[전체 코드](../../examples/handbook/python/app-input-at-tool.py)

- 단계 1에서 `ask_user(wait=false)`는 질문을 남기고 "물었다"로 바로 성공한다. run은 끝나지 않고 단계
  2에서 `build()`를 부른다.
- `build()`가 도는 동안 답이 온다. 단계 2의 모델 요청은 이미 나갔으므로 답이 없다. run은 단계 3의 모델을
  부르기 직전에 자기에게 온 답을 읽는다.
- `answer`가 돌려주는 handle은 답을 읽을 run의 것이다. 물은 run이 돌고 있으니 그 run이다. 이미 끝났다면
  그 agent의 새 run이 생기고 그 handle이 돌아온다.
- 답은 메시지로도 온다. 화면이 `metadata.stonetread.questionId`를 실어 보내면 `receive`가 같은 답으로
  읽는다. 이 테스트는 `answer`로 한다.

## 모델이 답하는 중에 사람이 쓸 때

`Pause`를 모델의 첫 번째 답변에 걸어 첫 이벤트가 나온 시점에서 실행을 멈춘다. 테스트는 `entered()`로 그 시점을 기다렸다가 같은 작성자의 두 번째 메시지를 보내고, `release()`로 첫 답변을 마저 내보낸다. 입력이 대기열에 들어갔는지 확인하는 데 실제 시간 지연을 가정할 필요가 없다.

**Rust**

```rust
let more = runtime
    .run(
        RunRequest::new(&thread, "assistant")
            .message(Message::user("작년 것도").author("user:1")),
    )
    .await?;
assert_eq!(more.status, RunStatus::Queued);
answering.release();

assert_eq!(first.wait().await?.text(), "지난주 회의록은 셋입니다.");
```

[전체 코드](../../examples/handbook/src/bin/app-input-during-text.rs)

**Python**

```python
await asyncio.wait_for(pause.entered(), 5)
more = await runtime.run(
    "t", "assistant", messages=[Message.user("작년 것도", author="user:1")]
)
assert more.status == "queued"
```

[전체 코드](../../examples/handbook/python/app-input-during-text.py)

첫 run은 최종 답을 작성하고 있어 추가 입력을 읽을 다음 단계가 없다. 두 번째 요청은 `queued`로 대기하다가 별도 run으로 답한다. 첫 run이 도구를 호출해 모델을 다시 부르는 경우에는 같은 요청자의 입력을 다음 단계에 병합할 수 있다. [단계 경계에서 질문 답변 읽기](#기다리지-않는-질문의-답을-다음-단계에서-읽는지)

## Tool을 직접 호출하기 {#도구-하나를-직접-부르기}

`Runtime` 없이 도구 하나의 코드만 테스트한다. `tool_context(agent)`가 도구가 받을 문맥을 만든다.

**Rust**

```rust
let out = send_mail()
    .call(cx, json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
    .await
    .expect("send_mail이 실패하면 안 된다");
assert_eq!(out.content, "team@example.com에게 보냈다");
```

[전체 코드](../../examples/handbook/src/bin/app-direct-tool.rs)

**Python**

```python
out = await send_mail.call(
    ctx, {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}
)
assert out == "team@example.com에게 보냈다"
assert len(mailer.sent) == 1
```

[전체 코드](../../examples/handbook/python/app-direct-tool.py)

- `.call(..)`은 runtime이 하듯이 도구를 부른다. gate는 거치지 않는다. gate는 runtime이 부르는 것이라, gate를
  테스트하려면 위처럼 `Runtime`을 거친다.
- Python에서 원래의 함수는 `send_mail.fn`이다. 인자를 이름으로 받는다(`await send_mail.fn(ctx, to=.., ..)`).

## AgentResolver 테스트하기 {#agent-조립을-테스트하기}

[앱의 기억 정책](memory.md)의 `Project` resolver를 테스트한다. A가 `budget.md`에 쓴 예산이 B의 모델 요청에 전달되고, B에 숨은 공지가 한 건 저장되는지 확인한다. 마지막으로 인스턴스를 일시 중지하고 다음 run이 `AGENT_NOT_FOUND`로 실패하는지 검사한다.

**Rust**

```rust
let requests = model.requests();
assert!(requests[2].instructions().contains("budget.md"));
assert!(
    requests[2]
        .messages()
        .iter()
        .any(|m| m.text().contains("예산을 기록했습니다."))
);
```

[전체 코드](../../examples/handbook/src/bin/app-project-memory.rs)

**Python**

```python
assert "budget.md" in model.requests[2].instructions
assert any("예산을 기록했습니다." in m.text for m in model.requests[2].messages)
assert any("예산은 30만 원입니다." in m.text for m in model.requests[3].messages)
stored = await runtime.stored_messages("t-b")
assert sum(not m.visible and "금요일" in m.text for m in stored) == 1
```

[전체 코드](../../examples/handbook/python/app-project-memory.py)

- resolver를 직접 부르지 않고 `Runtime`을 거쳐 테스트한다. `Runtime`을 거치면 `RecentRuns`와 숨은
  메시지까지 함께 테스트된다. resolver만 부르려면 `stonetread::testing::run_start(agent, thread)`로
  `RunStart`를 만들어 `resolve`에 넘긴다.
- `stored_messages`는 숨은 메시지까지 저장된 메시지 전부를 준다. 메시지마다 `visible`과 `for_agent`가 있다.
- `ThreadId::parse`는 id를 검사하고 `Result`를 돌려준다. 그래서 `?`를 붙였다. 새 id는
  `ThreadId::generate()`가 만든다.
- 멈춘 인스턴스의 run은 `run()`에서 막히지 않고 시작할 때 실패한다. resolver가 시작할 때 불리기
  때문이다. 테스트가 `run()`의 오류가 아니라 run의 결과를 보는 이유다.

## RunObserver 재호출 테스트하기 {#observer는-두-번-불려도-된다}

observer는 적어도 한 번 불린다. 실패하면 다시 불리고, pod가 죽으면 다른 pod가 부른다. 그래서 같은 run으로
두 번 불릴 수 있다. `observers_delivered`로 첫 전달을 기다린 뒤 실제로 전달받은 `FinishedRun`으로 `Feed`를 다시 호출한다. 같은 대화와 run의 항목이 하나이고 수신자가 민수인지 확인한다.

**Rust**

```rust
observers_delivered(&runtime).await?;
let finished = feed.delivered.lock().unwrap().clone().unwrap();
feed.run_finished(&runtime, &finished)
    .await
    .expect("두 번째 전달");
{
    let entries = feed.entries.lock().unwrap();
    assert_eq!(entries.len(), 1);
    let (to, response) = &entries[&run.run_ref()];
    assert_eq!(to.id(), "user:minsu");
    println!("{}: {response}", to.id());
}
```

[전체 코드](../../examples/handbook/src/bin/app-finished-feed.rs)

**Python**

```python
await run.wait()
await observers_delivered(runtime)
await feed.run_finished(runtime, feed.delivered)
assert len(feed.entries) == 1
to, response = feed.entries[("t-a", run.run_id)]
assert to == "user:minsu"
```

[전체 코드](../../examples/handbook/python/app-finished-feed.py)

- `wait()`는 run이 끝나기를 기다릴 뿐 observer는 기다리지 않는다. [Runtime 설계](../design/runtime.md)의
  순서로도 `RUN_FINISHED`를 낸 뒤에 observer를 부른다. `observers_delivered`는 알릴 observer가 하나도 남지 않을 때까지
  기다린다. 이 `Runtime`의 알리기가 한 번이라도 실패했고 남은 것이 있으면 다시 시도하기를 기다리지 않고
  `OBSERVER_FAILED`를 돌려준다. 그 글에 observer의 이름과 마지막 오류가 있다. `shutdown()` 뒤에는 바로 돌아온다: 남은
  알리기가 없으면 `Ok(())`, 있으면 `SHUT_DOWN`이다(남은 것은 다른 프로세스나 다시 뜬 이 프로세스가 알린다). Python은
  `None`을 돌려주거나 `ObserverFailedError`, `ShutDownError`를 던진다.
- `run()`에 사람의 메시지를 주면, 따로 주지 않는 한 그 메시지의 글쓴이가 `requested_by`다. 그래서 `Feed`가
  민수의 피드에 쓴다.

도구 호출 기록을 남기는 `ScriptedToolset`과 모델 응답을 특정 지점에서 멈추는 `Pause`의 짝지은 예시는 [Testing](../components/testing.mdx)에서 볼 수 있다.
