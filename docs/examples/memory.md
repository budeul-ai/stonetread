# 앱의 기억 정책

프로젝트에 대화가 둘 있을 때, 한 대화에서 정한 내용을 다른 대화의 같은 Agent가 어떻게 알 수 있을까? 이 예제는 Agent Navigator의 프로젝트 메모리와 사용자 피드를 구현한다. 앱이 접근 가능한 대화를 고르고, StoneTread가 그 범위에서 지침과 숨은 메시지를 모델에 전달한다. [ContextSource & ContextPolicy](../components/context.mdx)

프로젝트 문서 예제와 완료 피드 예제는 각각 메모리 저장소로 독립 실행된다. 두 대화 사이에서 run 요약을 전달하고, 두 번째 대화의 모델 요청에 문서 색인과 공지가 들어갔는지 확인한다.

| 정책 | 어디서 | 근거 |
| --- | --- | --- |
| 지침은 층으로 쌓는다: workspace, Agent, 인스턴스, 프로젝트 | `AgentResolver` | [지침 우선순위](../reference/agent-navigator.md) |
| 프로젝트에 있는 문서 경로 목록은 지침에 싣고, 본문은 도구로 읽고 쓴다 | `AgentResolver`, 앱의 도구 | 규칙 3, 6 |
| 같은 프로젝트의 다른 thread에서 같은 인스턴스가 끝낸 일은 숨은 메시지로 받는다 | `RecentRuns` | 규칙 3 |
| 성공한 run의 응답 요약을 요청자의 피드에 한 번 기록한다 | `RunObserver` | [Agent Navigator의 피드](../reference/agent-navigator.md) |

## Agent를 run마다 조립하기

`Project`는 현재 인스턴스와 대화의 소속을 확인한 뒤 지침, 메모리 도구와 context source를 조립한다. `others`에는 같은 프로젝트에서 현재 대화를 제외한 대화 ID만 들어간다.

**Rust**

```rust
Ok(Agent::builder(start.agent().clone())
    .name("AA")
    .model("scripted")
    .instruction(Instruction::new("workspace", "프로젝트 지침을 우선한다."))
    .instruction(Instruction::new("agent", "계산 근거를 한 줄 적는다."))
    .instruction(Instruction::new("instance", "존댓말로 답한다."))
    .instruction(Instruction::new("project", "행사 예산은 원 단위로 적는다."))
    .instruction(Instruction::new("memory", index))
    .tools([memory_read, memory_write])
    .context_source(RecentRuns::in_threads(others).limit(20))
    .context_source(Notices)
    .build()?)
```

[전체 코드](../../examples/handbook/src/bin/app-project-memory.rs)

**Python**

```python
return Agent(
    start.agent,
    name="AA",
    model="scripted",
    tools=[memory_read, memory_write],
    instructions=[
        Instruction("workspace", "프로젝트 지침을 우선한다."),
        Instruction("agent", "계산 근거를 한 줄 적는다."),
        Instruction("instance", "존댓말로 답한다."),
        Instruction("project", "행사 예산은 원 단위로 적는다."),
        Instruction("memory", "\n".join(sorted(self.documents))),
    ],
    context_sources=[RecentRuns(threads=others, limit=20), notices],
)
```

[전체 코드](../../examples/handbook/python/app-project-memory.py)

- **AgentResolver는 run이 시작할 때 불린다.** 사람이 지침을 고치면 다음 run부터 반영되고, 도는 run의
  지침은 바뀌지 않는다. 다른 pod가 run을 인계받을 때도 불리지만(`attempt`가 1보다 크다), 그때는
  도구의 코드만 가져다 쓴다. 지침, 모델, 정책은 run에 남긴 AgentSnapshot의 것이고, `ContextSource`는 다시
  부르지 않는다.
- **`name`은 표시 이름이다.** 프레임워크가 이 Agent가 쓴 메시지에 붙인다. 다른 Agent의 모델에게는
  그 이름을 단 user 메시지로 간다([여러 Agent가 있는 thread](multi-agent.md)).
- **workspace 지침**은 “프로젝트 지침을 우선한다.”다. 이어서 Agent의 계산 지침, AA의 말투, 프로젝트의 예산 단위와 현재 문서 색인을 등록한다.

- **`RecentRuns`가 볼 대화의 `ThreadId`는 앱이 고른다.** 같은 프로젝트의 thread만 주므로 프로젝트 사이에 기억이
  새지 않는다(규칙 3). "같은 Agent"는 같은 키이고, 여기서는 같은 인스턴스다. 빈 목록은 아무것도 더하지 않는다.
  프로젝트에 다른 thread가 없어 `others`가 비면 숨은 메시지가 없고, 모든 thread로 넓어지지 않는다.
- **`run_summaries`를 직접 읽는 앱은 범위를 스스로 준다.** `RunSummaryQuery`에 `.threads(..)`를 주지 않으면
  Store의 모든 thread에서 찾는다. 다른 사람의 요청과 응답까지 읽으므로, 앱이 그 사람이 볼 수 있는 thread로
  좁힌다. `.threads(..)`에 빈 목록을 주면 아무것도 읽지 않는다. Python은 `run_summaries(threads=None)`(또는 빼면)이
  모든 thread이고 `threads=[]`는 아무것도 읽지 않는다.
- **`limit`** 이 있어서 새 thread의 첫 run이 그 인스턴스가 프로젝트에서 끝낸 run들의 run 요약을 모두
  받지 않는다. 최근 20개까지다.
지침과 별도로 인스턴스별 Skill과 Toolset을 구성할 수 있다. [Skill과 Toolset](skills-and-toolsets.md)

## 메모리 도구

`memory_write`가 현재 대화에 연결된 프로젝트의 문서를 갱신한다. 다음 run의 resolver는 문서 이름을 색인에 넣고, 모델은 `memory_read`로 본문을 가져온다. 같은 경로와 본문으로 다시 쓰면 내용이 같다.

**Rust**

```rust
/// 프로젝트의 메모리 문서를 갱신한다.
#[tool(idempotent)]
async fn memory_write(cx: &ToolContext, path: String, body: String) -> ToolResult<String> {
    project(cx)?.documents.lock().unwrap().insert(path, body);
    Ok("저장했습니다.".into())
}
```

[전체 코드](../../examples/handbook/src/bin/app-project-memory.rs)

**Python**

```python
@tool(idempotent=True)
async def memory_write(ctx: ToolContext, path: str, body: str) -> str:
    """프로젝트의 메모리 문서를 갱신한다."""
    documents(ctx)[path] = body
    return "저장했습니다."
```

[전체 코드](../../examples/handbook/python/app-project-memory.py)

- 예제의 메모리 객체는 Rust의 `data::<Project>()`, Python의 `ctx.data["project"]`로 가져온다. 도구는 요청의 context가 아니라 `start()`를 부른 곳의
  context에서 돌기 때문에, 요청마다 둔 context 변수는 도구에 닿지 않는다([도구 만들기](tools.md)).
- 같은 경로에 같은 본문을 다시 쓰면 프로젝트 문서의 내용이 같다. `memory_write`가 메모리 테이블의 경로별 값을 갱신하므로 `idempotent`로 등록한다. 운영 앱이 버전을 저장한다면 같은 내용으로 새 버전을 만들지 않도록 구현한다.
- 현재 run은 시작할 때 조립한 지침을 유지한다. `budget.md`는 다음 run의 색인에 나타난다.

## 끝난 run을 피드에 쓰기

`Feed`는 run이 끝난 뒤 불린다. 프레임워크는 끝난 run을 RunObserver마다 따로 적어 두고 적어도 한 번
부른다. 실패하면 간격을 늘려 다시 부르고, pod가 죽으면 다른 pod가 부른다. 그래서 같은 run으로 두 번
불릴 수 있다. 같은 run ID를 서로 다른 대화에서 사용할 수 있으므로, 대화용 피드의 유일 키를 `(thread_id, run_id)`로 둔다. 이 예제는 독립 작업을 피드에서 제외한다.

**Rust**

```rust
let key = RunRef::new(&run.scope, &run.run_id);
self.entries
    .lock()
    .unwrap()
    .entry(key)
    .or_insert_with(|| (user.clone(), summary.response.clone()));
```

[전체 코드](../../examples/handbook/src/bin/app-finished-feed.rs)

**Python**

```python
async def run_finished(self, runtime: Runtime, run: FinishedRun) -> None:
    if run.outcome == "succeeded" and run.thread_id and run.requested_by and run.run_summary:
        key = (run.thread_id, run.run_id)
        self.entries.setdefault(key, (run.requested_by, run.run_summary.response))
```

[전체 코드](../../examples/handbook/python/app-finished-feed.py)

- 피드 항목의 글은 run 요약이다. 다른 thread에 전하는 run 요약과 같은 것을 한 번 만들어 두 곳에 쓴다.
- `summary`는 요청(`request`)과 응답(`response`)을 따로 갖는다. 성공한 run에만 있고, run 요약을 끈
  Agent(`SummaryPolicy::Off`)의 run에는 없다. 요청은 그 Agent의 앞 run이 끝난 자리 뒤에 온 사람의 보이는
  메시지들이고, 길면 끝을 남기고 자른다. 응답은 그 run의 마지막 답이고, 길면 앞을 남기고 자른다. 그래서 질문을
  거친 일이면 처음의 요청과 마지막 응답이 된다.
- `run.finished_at`과 `started_at`은 UTC 시각이다. 영속 피드에 완료 시각을 저장할 때 이 값을 쓸 수 있다.
- RunObserver는 `Runtime`도 함께 받는다. 다음 run을 시작할 때 쓰는 것이고, `Feed`는 쓰지 않는다.
- 피드에 표시할 항목을 사용자의 접속 여부에 따라 고르려면 앱이 접속 여부를 관리한다.

전체 예제는 `Project`를 resolver와 도구 데이터로 등록하고, 피드 예제는 `Feed`를 이름과 함께 observer로 등록한다. 이 이름으로 각 observer의 전달 상태를 식별한다.

## thread A에서 들은 것을 thread B에서 안다

봄 행사 프로젝트의 AA가 대화 A에서 문서를 저장하고 B에서 예산을 답한다. 두 번째 모델 요청에 들어간 값을 보면 모델이 읽은 내용과 사용자가 화면에서 본 내용을 구분할 수 있다.

### 저장되는 것

| 시점 | 저장되는 값 | 다음에 읽는 곳 |
| --- | --- | --- |
| A에서 “행사 예산 30만 원을 기억해 줘” | 사용자 메시지, `memory_write` 호출과 결과, AA의 최종 답변 | A의 대화 기록 |
| A의 도구 실행 | 프로젝트의 `budget.md`에 저장한 “예산은 30만 원입니다.” | 같은 프로젝트에서 실행하는 `memory_read` |
| A의 run 종료 | 요청과 응답 요약, 완료 상태, observer에 전달할 행 | `RecentRuns`와 사용자 피드 |
| B에서 “행사 예산은 얼마야?” | 사용자의 새 메시지, AA만 읽는 A의 요약과 프로젝트 공지 | B의 모델 요청, `stored_messages` |
| B의 도구 실행과 run 종료 | 읽어 온 문서 내용과 AA의 최종 답 | 다음 모델 요청과 사용자의 화면 |

### B에서 AA가 받는 모델 요청

B의 첫 모델 요청에는 프로젝트 지침, 메모리 색인의 문서 이름, A에서 끝낸 일의 요약이 들어간다. AA가 `memory_read("budget.md")`를 부르면 B의 두 번째 모델 요청에는 문서의 본문까지 들어간다.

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
assert!(
    requests[3]
        .messages()
        .iter()
        .any(|m| m.text().contains("예산은 30만 원입니다."))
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

- 숨은 메시지는 해당 run을 시작한 사용자 메시지 뒤에 저장된다. `snapshot`은 사용자에게 보이는 대화를 반환하고, `stored_messages`는 `visible`과 대상 Agent를 포함해 전체 기록을 반환한다.
- 모델에는 프레임워크가 전달한 메시지라는 표시가 붙는다. 같은 Agent가 B에서 다시 일하면 이전에 받은 run 요약은 이미 대화에 있으므로 한 번 더 넣지 않는다.
- A의 run이 끝나기 전에 B의 run이 시작하면 A의 최종 요약은 아직 없다. 앱이 문서에 쓴 메모리는 같은 프로젝트의 다른 인스턴스도 읽을 수 있고, `RecentRuns`는 같은 Agent가 마친 일만 가져온다.

## 두 통로

앱은 run에 더할 것을 지침으로 보낼지 숨은 메시지로 보낼지 고른다.

| | 지침 (system prompt) | 숨은 메시지 |
| --- | --- | --- |
| 내용이 바뀌면 | 다음 run부터 새 내용이다 | 이미 넣은 것은 남고 새 것이 뒤에 붙는다 |
| 모델 서버의 접두부 캐시 | 변경한 지침부터 요청의 접두부가 달라진다 | 새 메시지가 끝에 붙으므로 앞선 접두부를 재사용할 수 있다 |
| 기록 | run의 AgentSnapshot에 남는다 | thread에 남는다. 무엇을 알고 답했는지 볼 수 있다 |
| 맞는 내용 | 드물게 바뀌는 것: 지침, 메모리 색인, 앱이 정리해 넣는 글 | 새로 생긴 사실: 다른 thread에서 방금 끝난 일 |

Agent Navigator는 메모리 색인을 지침으로, 다른 thread의 일을 숨은 메시지로 보낸다. 색인은 메모리를
고칠 때만 바뀌고, 다른 thread의 일은 run마다 새로 생긴다.

## 직접 만드는 `ContextSource`

프로젝트 공지를 숨은 메시지로 전하는 source다. 공지가 올라온 뒤 그 thread에서 처음 시작하는 run이
받는다.

**Rust**

```rust
Box::pin(async {
    Ok(ContextAddition::new()
        .messages([
            Message::user("프로젝트 공지: 금요일에 예산을 검토합니다.").id("notice-7")
        ]))
})
```

[전체 코드](../../examples/handbook/src/bin/app-project-memory.rs)

**Python**

```python
async def notices(start: RunStart) -> ContextAddition:
    return ContextAddition(
        messages=[Message.user("프로젝트 공지: 금요일에 예산을 검토합니다.", id="notice-7")]
    )
```

[전체 코드](../../examples/handbook/python/app-project-memory.py)

- source는 "이미 전했는지"를 기억하지 않고, 기억해서도 안 된다. 프레임워크가 같은 id를 다시 넣지
  않는 것에 기댄다. `RecentRuns`도 같은 방식으로, 숨은 메시지가 이미 thread에 있는 run 요약을 뺀다.
  다른 pod가 run을 인계받을 때는 source를 다시 부르지 않는다.
- 숨은 메시지의 id는 Agent마다 따로 센다. 같은 thread의 두 Agent가 `notice-7`을 각자 한 번씩 받는다.
- 공지를 지침으로 보내도 된다. 그때는 공지가 갱신되면 다음 run의 system 메시지가 달라져 모델 서버가 재사용할 수 있는 접두부가 짧아진다.

## 구현에서 확인할 동작

- **`RecentRuns`에 한도가 있어야 한다.** `limit`이 없으면 새 thread의 첫 run이 그 Agent의 run 요약을
  모두 받는다.
- **숨은 메시지의 자리와 범위가 정해져 있어야 한다.** thread의 끝(그 run이 답할 메시지 뒤)에 붙고,
  프레임워크가 전한다고 표시한 user 메시지로 가고, 같은 id는 Agent마다 한 번이다.
- **`summary`가 요청과 응답을 따로 준다.** 피드와 `RecentRuns`가 같은 run 요약을 쓴다.
- **인계받은 run은 처음 조립한 지침으로 돈다.** 그래서 AgentResolver가 인계받을 때 다시 불려도 "지침은
  run 동안 바뀌지 않는다"가 지켜진다. AgentResolver에서는 도구의 코드만 가져간다.
- **숨은 메시지를 읽는 길(`stored_messages`).** "무엇을 알고 답했는지 볼 수 있다"가 말로 그치지 않는다.


## 대화 없이 위키 초안 만들기

편집 앱이 회의 원문을 독립 작업으로 보내고 문서 버전을 run ID로 사용한다. 전체 코드는 이 키로 핸들을 다시 열어 초안을 읽고, 같은 버전의 요청을 재전송해 같은 결과를 얻는다.

**Rust**

```rust
let request = RunRequest::threadless("writer")
    .run_id(key)
    .message(Message::user("회의 원문: 금요일에 배포한다."));
runtime.run(request.clone()).await?;
let reopened = runtime.run_handle(&RunRef::threadless(key)).await?;
let result = reopened.wait().await?;
```

[전체 코드](../../examples/handbook/src/bin/runtime-standalone.rs)

**Python**

```python
source = [Message.user("회의 원문: 금요일에 배포한다.")]
await runtime.run(agent="writer", threadless=True, run_id=key, messages=source)
reopened = await runtime.run_handle(run_id=key)
result = await reopened.wait()
```

[전체 코드](../../examples/handbook/python/runtime-standalone.py)

예제는 `minutes-42-v1 → 금요일에 배포합니다.`를 출력한다. 편집 앱은 성공한 결과의 텍스트를 문서 초안으로 저장할 수 있다. 독립 작업에는 thread ID가 없으므로, 도구는 작업의 run ID를 사용한다. 승인이 필요하면 Rust는 `answer_run`에 run 참조를, Python은 `answer`에 handle 또는 참조를 넘긴다. 같은 Store에 연결한 다른 워커가 후속 작업도 열 수 있도록 반환된 handle의 실행 범위와 run ID를 보관한다. [독립 작업에 다시 접속하기](../components/runtime.mdx)
