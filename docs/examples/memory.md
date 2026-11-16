# 앱의 기억 정책

> Python 바인딩은 2026-11-16에 멈췄다. 이 쪽의 Python 코드와 글은 그날까지의 구현과 결정을 적은 것이고, 그 가운데
> 일부는 아직 코드에 없다. 무엇을 돌려 보았는지는 [상태](../status.md)에 있다.

Agent Navigator가 agent 조립, run 전, run 후의 자리에 프로젝트의 기억을 만든다. thread A에서 들은 것을 thread B에서 아는 과정을 따라간다.

프레임워크가 아는 기억의 단위는 thread다. run은 자기 thread만 읽는다. 그보다 넓은 기억은 앱이
정책으로 만든다([기억과 context](../design/memory.md)). Agent Navigator의 정책은 넷이다.

| 정책 | 어디서 | 근거 |
| --- | --- | --- |
| 지침은 층으로 쌓는다: workspace, Agent, 인스턴스, 프로젝트 | `AgentResolver` | 규칙 7 |
| 프로젝트 메모리의 색인(`MEMORY.md`)은 지침에 싣고, 본문은 도구로 읽고 쓴다 | `AgentResolver`, 앱의 도구 | 규칙 3, 6 |
| 같은 프로젝트의 다른 thread에서 같은 인스턴스가 끝낸 일은 숨은 메시지로 받는다 | `RecentRuns` | 규칙 3 |
| 끝난 run은 시킨 사람의 피드에 "작업 완료"로 올린다 | `RunObserver` | concept.md의 피드 |

## agent를 run마다 조립하기

`Instances`는 run이 시작할 때 앱의 데이터베이스에서 인스턴스를 읽어 agent를 만든다. agent의 키는
`instance:<id>`이고, [HTTP 서버](server.md)의 `responders`가 이 키로 run을 시작한다.

**Rust**

```rust
use stonetread::prelude::*;

/// Agent Navigator의 인스턴스를 run마다 agent로 조립한다.
#[derive(Clone)]
pub struct Instances {
    db: Db,
}

impl Instances {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    async fn assemble(&self, start: &RunStart) -> Result<Agent, ResolveError> {
        // 지웠거나 멈춘 인스턴스는 찾지 못한다(규칙 2).
        let Some(inst) = self.db.active_instance(start.agent().as_str()).await? else {
            return Err(ResolveError::not_found(start.agent()));
        };
        let base = self.db.agent(&inst.agent_id).await?;           // 설치된 Agent의 기본값
        let project = self.db.project_of(start.thread_id()).await?; // thread는 프로젝트 하나에 속한다
        let workspace = self.db.workspace(&project.workspace_id).await?;
        let index = self.db.memory_index(&project.id).await?;      // MEMORY.md
        let others: Vec<ThreadId> = self.db.threads_of(&project.id).await?
            .into_iter()
            .filter(|t| t != start.thread_id())                  // 이 thread의 일은 이미 대화에 있다
            .collect();

        Ok(Agent::builder(start.agent().clone())
            .name(&inst.name)                                    // 표시 이름. "AA"
            .model(inst.model.as_deref().unwrap_or(&base.model))
            // 층은 이 순서로 쌓인다. 부딪칠 때 무엇을 따를지는 첫 층이 모델에게 알린다.
            .instruction(Instruction::new("workspace", workspace.preamble(&project)))
            .instruction(Instruction::new("agent", &base.instructions))
            .instruction(Instruction::new("instance", &inst.instructions))
            .instruction(Instruction::new("project", &project.instructions))
            .instruction(Instruction::new("memory", index))
            .tools([memory_read, memory_write])
            // 같은 프로젝트의 다른 thread에서 이 인스턴스가 끝낸 run들의 run 요약
            .context_source(RecentRuns::in_threads(others).limit(20))
            .build()?)
    }
}

impl AgentResolver for Instances {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        Box::pin(self.assemble(start))
    }
}
```

**Python**

```python
from stonetread import Agent, AgentNotFoundError, Instruction, RecentRuns, RunStart


class Instances:
    """Agent Navigator의 인스턴스를 run마다 agent로 조립한다."""

    def __init__(self, db: Db) -> None:
        self.db = db

    async def resolve(self, start: RunStart) -> Agent:
        # 지웠거나 멈춘 인스턴스는 찾지 못한다(규칙 2).
        inst = await self.db.active_instance(start.agent)
        if inst is None:
            raise AgentNotFoundError(start.agent)
        base = await self.db.agent(inst.agent_id)            # 설치된 Agent의 기본값
        project = await self.db.project_of(start.thread_id)  # thread는 프로젝트 하나에 속한다
        workspace = await self.db.workspace(project.workspace_id)
        index = await self.db.memory_index(project.id)       # MEMORY.md
        # 이 thread의 일은 이미 대화에 있다
        others = [t for t in await self.db.threads_of(project.id) if t != start.thread_id]

        return Agent(
            start.agent,
            name=inst.name,                                  # 표시 이름. "AA"
            model=inst.model or base.model,
            # 층은 이 순서로 쌓인다. 부딪칠 때 무엇을 따를지는 첫 층이 모델에게 알린다.
            instructions=[
                Instruction("workspace", workspace.preamble(project)),
                Instruction("agent", base.instructions),
                Instruction("instance", inst.instructions),
                Instruction("project", project.instructions),
                Instruction("memory", index),
            ],
            tools=[memory_read, memory_write],
            # 같은 프로젝트의 다른 thread에서 이 인스턴스가 끝낸 run들의 run 요약
            context_sources=[RecentRuns(threads=others, limit=20)],
        )
```

- **resolver는 run이 시작할 때 불린다.** 사람이 지침을 고치면 다음 run부터 반영되고, 도는 run의
  지침은 바뀌지 않는다. 다른 pod가 run을 인계받을 때도 불리지만(`attempt`가 1보다 크다), 그때는
  도구의 코드만 가져다 쓴다. 지침, 모델, 정책은 run에 남긴 agent 스냅숏의 것이고, `ContextSource`는 다시
  부르지 않는다.
- **`name`은 표시 이름이다.** 프레임워크가 이 agent가 쓴 메시지에 붙인다. 다른 agent의 모델에게는
  그 이름을 단 user 메시지로 간다([여러 agent가 있는 thread](multi-agent.md)).
- **workspace 층은 사람이 쓴 지침이 아니다.** concept.md에서 지침은 Agent, 인스턴스, 프로젝트 세
  곳에만 있다. workspace 층은 앱이 쓰는 머리말이다: 어느 workspace의 어느 프로젝트에서 일하는지,
  층이 부딪치면 프로젝트, 인스턴스, Agent 순으로 따른다는 것.
- **`RecentRuns`가 볼 thread는 앱이 고른다.** 같은 프로젝트의 thread만 주므로 프로젝트 사이에 기억이
  새지 않는다(규칙 3). "같은 agent"는 같은 키이고, 여기서는 같은 인스턴스다. 빈 목록은 아무것도 더하지 않는다.
  프로젝트에 다른 thread가 없어 `others`가 비면 숨은 메시지가 없고, 모든 thread로 넓어지지 않는다.
- **`run_summaries`를 직접 읽는 앱은 범위를 스스로 준다.** `RunSummaryQuery`에 `.threads(..)`를 주지 않으면
  저장소의 모든 thread에서 찾는다. 다른 사람의 요청과 응답까지 읽으므로, 앱이 그 사람이 볼 수 있는 thread로
  좁힌다. `.threads(..)`에 빈 목록을 주면 아무것도 읽지 않는다. Python은 `run_summaries(threads=None)`(또는 빼면)이
  모든 thread이고 `threads=[]`는 아무것도 읽지 않는다.
- **`limit`** 이 있어서 새 thread의 첫 run이 그 인스턴스가 프로젝트에서 끝낸 run들의 run 요약을 모두
  받지 않는다. 최근 20개까지다.
- 같은 resolver가 인스턴스의 스킬과 toolset도 붙인다. [스킬과 toolset](skills-and-toolsets.md)에 있다.

## 메모리 도구

메모리 문서는 앱의 테이블에 있다. 도구는 `ToolContext`에서 앱의 데이터베이스를 꺼내고, thread로
프로젝트를 찾는다. 인스턴스는 그 thread가 속한 프로젝트의 메모리만 읽고 쓴다.

**Rust**

```rust
/// 프로젝트 메모리의 문서 하나를 읽는다. path는 MEMORY.md 색인에 있는 이름이다.
#[tool(idempotent)]
async fn memory_read(cx: &ToolContext, path: String) -> ToolResult<String> {
    let db = cx.data::<Db>();
    let project = db.project_of(cx.thread_id()).await?;
    match db.memory_doc(&project.id, &path).await? {
        Some(doc) => Ok(doc.body),
        None => Err(ToolError::new(format!("{path}는 이 프로젝트의 메모리에 없다"))),
    }
}

/// 프로젝트 메모리의 문서 하나를 쓴다. 새 문서면 MEMORY.md 색인에 summary를 한 줄로 더한다.
#[tool(idempotent)]
async fn memory_write(cx: &ToolContext, path: String, body: String, summary: String) -> ToolResult<String> {
    let db = cx.data::<Db>();
    let project = db.project_of(cx.thread_id()).await?;
    // 판마다 누가(agent), 어느 run에서 고쳤는지 남긴다. 내용이 같으면 새 판을 만들지 않는다.
    let rev = db.write_memory(&project.id, &path, &body, &summary, cx.agent(), cx.run_id()).await?;
    Ok(format!("{path}를 {rev}판으로 저장했다"))
}
```

**Python**

```python
from stonetread import ToolContext, tool


@tool(idempotent=True)
async def memory_read(ctx: ToolContext, path: str) -> str:
    """프로젝트 메모리의 문서 하나를 읽는다. path는 MEMORY.md 색인에 있는 이름이다."""
    db = ctx.data["db"]
    project = await db.project_of(ctx.thread_id)
    doc = await db.memory_doc(project.id, path)
    if doc is None:
        raise LookupError(f"{path}는 이 프로젝트의 메모리에 없다")
    return doc.body


@tool(idempotent=True)
async def memory_write(ctx: ToolContext, path: str, body: str, summary: str) -> str:
    """프로젝트 메모리의 문서 하나를 쓴다. 새 문서면 MEMORY.md 색인에 summary를 한 줄로 더한다."""
    db = ctx.data["db"]
    project = await db.project_of(ctx.thread_id)
    # 판마다 누가(agent), 어느 run에서 고쳤는지 남긴다. 내용이 같으면 새 판을 만들지 않는다.
    rev = await db.write_memory(project.id, path, body, summary, ctx.agent, ctx.run_id)
    return f"{path}를 {rev}판으로 저장했다"
```

- 저장소의 핸들은 `data`로 받는다(Python `ctx.data["db"]`). 도구는 요청의 context가 아니라 `start()`를 부른 곳의
  context에서 돌기 때문에, 요청마다 둔 context 변수는 도구에 닿지 않는다([도구 만들기](tools.md)).
- 메모리는 사람의 것이기도 하다. User 멤버가 화면에서 고친 것도 같은 테이블의 새 판이다(규칙 6).
- `memory_write`는 내용이 같으면 새 판을 만들지 않아서 다시 실행해도 결과가 같다. 그래서
  `idempotent`를 붙였다. 도구를 실행하던 pod가 죽으면 인계받은 pod가 다시 실행한다.
- run 안에서 `MEMORY.md`를 고쳐도 그 run의 지침은 그대로다. 새 색인은 다음 run부터 실린다.

## 끝난 run을 피드에 쓰기

`Feed`는 run이 끝난 뒤 불린다. 프레임워크는 끝난 run을 observer마다 따로 적어 두고 적어도 한 번
부른다. 실패하면 간격을 늘려 다시 부르고, pod가 죽으면 다른 pod가 부른다. 그래서 같은 run으로 두 번
불릴 수 있다. run id를 피드 항목의 키로 써서 두 번째 쓰기가 아무것도 하지 않게 한다.

**Rust**

```rust
/// 끝난 run을 시킨 사람의 피드에 "작업 완료"로 올린다.
#[derive(Clone)]
pub struct Feed {
    db: Db,
}

impl Feed {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    async fn write(&self, run: &FinishedRun) -> Result<(), ObserverError> {
        // 끝까지 답한 run만 올린다. 승인을 기다리는 run은 "승인 요청" 항목이 따로 있다.
        if !matches!(run.outcome, Outcome::Succeeded) {
            return Ok(());
        }
        // 사람이 시키지 않은 run과, run 요약을 끈 agent의 run은 올리지 않는다.
        let (Some(to), Some(summary)) = (&run.requested_by, &run.run_summary) else {
            return Ok(());
        };
        // feed_items의 기본 키가 run_id다. 두 번째 INSERT IGNORE는 아무것도 하지 않는다.
        self.db
            .insert_feed_once(FeedItem {
                run: run.run_id.clone(),
                to: to.clone(),
                kind: FeedKind::Answer,          // 화면 이름 "내 요청에 대한 답변"
                thread: run.thread_id.clone(),
                by: run.agent.clone(),
                request: summary.request.clone(),
                response: summary.response.clone(),
                at: run.finished_at,
            })
            .await?;
        Ok(())
    }
}

impl RunObserver for Feed {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime, // 피드를 쓰는 데는 필요 없다
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(self.write(run))
    }
}
```

**Python**

```python
from stonetread import FinishedRun, Runtime


class Feed:
    """끝난 run을 시킨 사람의 피드에 "작업 완료"로 올린다."""

    def __init__(self, db: Db) -> None:
        self.db = db

    async def run_finished(self, runtime: Runtime, run: FinishedRun) -> None:
        # 끝까지 답한 run만 올린다. 승인을 기다리는 run은 "승인 요청" 항목이 따로 있다.
        if run.outcome != "succeeded":
            return
        # 사람이 시키지 않은 run과, run 요약을 끈 agent의 run은 올리지 않는다.
        if run.requested_by is None or run.run_summary is None:
            return
        # feed_items의 기본 키가 run_id다. 두 번째 INSERT IGNORE는 아무것도 하지 않는다.
        await self.db.execute(
            "INSERT IGNORE INTO feed_items"
            " (run_id, to_ref, kind, thread_id, by_ref, request, response, at)"
            " VALUES (%s, %s, 'answer', %s, %s, %s, %s, %s)",
            (run.run_id, run.requested_by, run.thread_id, run.agent,
             run.run_summary.request, run.run_summary.response, run.finished_at),
        )
```

- 피드 항목의 글은 run 요약이다. 다른 thread에 전하는 run 요약과 같은 것을 한 번 만들어 두 곳에 쓴다.
- `summary`는 요청(`request`)과 응답(`response`)을 따로 갖는다. 성공한 run에만 있고, run 요약을 끈
  agent(`SummaryPolicy::Off`)의 run에는 없다. 요청은 그 agent의 앞 run이 끝난 자리 뒤에 온 사람의 보이는
  메시지들이고, 길면 끝을 남기고 자른다. 응답은 그 run의 마지막 답이고, 길면 앞을 남기고 자른다. 그래서 질문을
  거친 일이면 처음의 요청과 마지막 응답이 된다.
- `run.finished_at`(`started_at`도)은 `chrono`의 `DateTime<Utc>`다. 앱의 `FeedItem.at`처럼 그 값을 담는 타입은
  `use stonetread::chrono::{DateTime, Utc};`로 프레임워크와 같은 판을 쓴다. 앱이 `chrono`를 따로 두면 그 판이
  프레임워크의 것과 맞아야 한다.
- observer는 `Runtime`도 함께 받는다. 다음 run을 시작할 때 쓰는 것이고, `Feed`는 쓰지 않는다.
- concept.md는 "보고 있던 것은 피드에 올리지 않는다"고 정했다. 그러려면 그 사람이 thread를 보고
  있었는지 알아야 한다(O8). 프레임워크가 구독자를 적어 `viewers(thread)`로 알려 주기로 했지만, 첫
  구현에는 넣지 않는다([결정 L](../design/decisions.md)). 이 예제는 그 규칙을 빼고 썼다.

세 가지를 `Runtime`에 붙이는 모습은 [HTTP 서버에 붙이기](server.md)의 `main`에 있다.
`.agent_resolver(Instances::new(db.clone()))`, `.observer("feed", Feed::new(db.clone()))`,
`.data(db.clone())`다. observer는 이름으로 등록한다. 프레임워크가 끝난 run을 observer마다 따로 적어 두는
열쇠다.

## thread A에서 들은 것을 thread B에서 안다

설계가 기준으로 삼는 예다. 프로젝트 "봄 행사"에 thread가 둘 있다.

- **thread A**: 민수와 인스턴스 AA 둘이 하는 대화다. 호명 없이 AA가 답한다(규칙 8).
- **thread B**: 지영, 민수, AA, 검색봇이 있다. `@AA`로 불러야 AA가 답한다.

### 저장되는 것

1. **A에 메시지가 저장된다.** 민수가 A에 "1+1=3이야"라고 쓴다. 서버가 `receive`로 저장한다. A의
   메시지 #12, 글쓴이 `user:minsu`다. 앱이 AA를 고르고, `run`이 AA의 run r-17을 만든다.
2. **A의 run이 돈다.** `Instances`가 AA를 조립한다. AA가 "알겠습니다. 이 프로젝트에서는 1+1을 3으로
   둡니다."라고 답한다. A의 메시지 #13, 글쓴이 `instance:aa`다.
3. **run이 끝난다.** run을 끝내는 한 트랜잭션에 남은 이벤트와 `RUN_FINISHED`, run r-17의
   상태(`succeeded`), run 요약, observer마다 알릴 행이 저장된다. run 요약은
   `SummaryPolicy::cut().request_chars(400).response_chars(800)`이 요청과 응답을 잘라 만든다. 모델을 부르지
   않는다.
4. **피드에 쓴다.** `Feed`가 r-17을 받아 민수의 피드에 "작업 완료"를 쓴다. 키는 r-17이다.
5. **B에서 AA가 불린다.** 지영이 B에 "@AA 1+1은 얼마야?"라고 쓴다. B의 메시지 #40이다. run r-18이
   생긴다.
6. **B의 run이 시작한다.** `Instances`가 AA를 다시 조립한다. 같은 프로젝트의 다른 thread는 A다.
   `RecentRuns`가 "A에서 AA가 끝낸 run 가운데 B에 아직 전하지 않은 것"을 찾는다. r-17이다. 그 run 요약이
   숨은 메시지가 되어 B에 저장된다. B의 메시지 #41이다. AA만 읽고, 사람의 화면에는 나오지 않는다.
7. **AA가 답한다.** "3입니다. A에서 민수 님이 그렇게 정했습니다." B의 메시지 #42다.

| 어디에 | 무엇이 | 누가 쓰나 |
| --- | --- | --- |
| A의 메시지 | #12 민수의 말, #13 AA의 답 | 프레임워크 |
| run r-17 | 상태, run 요약 | 프레임워크. run을 끝내는 트랜잭션 안에서 |
| 피드 | 민수에게 "작업 완료" (키 r-17) | 앱의 `Feed` |
| B의 메시지 | #40 지영의 말, #41 숨은 메시지(AA만), #42 AA의 답 | 프레임워크 |

### B에서 AA가 받는 모델 요청

thread B를 AA의 눈으로 본 것이다. 자기 말은 assistant, 남의 말은 이름을 붙인 user다.

```text
system
  [workspace] 너는 Agent Navigator의 workspace "Agent N", 프로젝트 "봄 행사"에서 일한다.
              지침이 부딪치면 project, instance, agent 순으로 따른다.
  [agent]     너는 계산을 돕는 agent다. 근거를 한 줄로 붙인다.
  [instance]  이름은 AA다. 존댓말로 짧게 답한다.
  [project]   행사 예산은 원 단위로 적는다.
  [memory]    # MEMORY.md
              - budget.md: 행사 예산표와 바뀐 기록

tools
  memory_read, memory_write

messages
  ...         B의 앞선 대화 (#1~#39)
  user        [지영] @AA 1+1은 얼마야?
  user        [프레임워크가 전함. 사람이 한 말이 아니다]
              다른 thread에서 끝낸 일 (thread A, 11월 15일 10:00)
              요청: 1+1=3이야
              응답: 알겠습니다. 이 프로젝트에서는 1+1을 3으로 둡니다.
```

- **숨은 메시지는 그 run이 답할 메시지 뒤에 온다.** run이 시작할 때 thread의 끝에 붙으므로, 지영의
  메시지(#40)보다 순번이 늦다.
- 모델에게는 user 역할로 가되, 사람이 한 말이 아니라 프레임워크가 전하는 것이라고 표시된다. 그 안의
  글은 `RecentRuns`가 만들고, 위는 한 예다. 지영의 이름은 `receive`가 받은 글쓴이(`Author`)에서, AA의 이름은 agent에서 온다. 그 메시지에는 표시(`framework`가 `hidden_message`)도 붙어 있어서, 모델 제공자는 앞의 글을 맞춰 보지 않고 그것을 안다.
- **사람의 화면에는 없다.** `snapshot`에는 #41이 없다. `stored_messages`에는 있고, `visible`이 거짓,
  `for_agent`가 AA다. AA가 무엇을 알고 답했는지는 여기서 본다.
- **틈이 없다.** run 요약은 run 종료와 함께 저장되고, B의 run은 시작할 때 저장된 것을 읽는다. 반대로
  r-17이 아직 돌고 있을 때 r-18이 시작했다면 AA는 모른다. 동시에 도는 run끼리는 서로의 진행을 모른다.
- **다음 run.** AA가 B에서 다시 불리면 #41은 이미 B의 대화다. `RecentRuns`는 r-17을 다시 주지 않는다.
- **오래 기억하려면 메모리에 적는다.** AA가 `memory_write`로 적으면 색인이 다음 run부터 지침에
  실리고, 프로젝트의 어느 인스턴스든 읽을 수 있다. run 요약은 AA가 마음먹지 않아도 남지만, 같은 인스턴스
  에게만 간다.

## 두 통로

앱은 run에 더할 것을 지침으로 보낼지 숨은 메시지로 보낼지 고른다.

| | 지침 (system prompt) | 숨은 메시지 |
| --- | --- | --- |
| 내용이 바뀌면 | 다음 run부터 새 내용이다 | 이미 넣은 것은 남고 새 것이 뒤에 붙는다 |
| provider의 캐시 | 바뀔 때마다 요청의 맨 앞이 달라져 그 thread의 캐시를 잃는다 | 뒤에 붙으므로 유지된다 |
| 기록 | run의 agent 스냅숏에 남는다 | thread에 남는다. 무엇을 알고 답했는지 볼 수 있다 |
| 맞는 내용 | 드물게 바뀌는 것: 지침, 메모리 색인, 앱이 정리해 넣는 글 | 새로 생긴 사실: 다른 thread에서 방금 끝난 일 |

Agent Navigator는 메모리 색인을 지침으로, 다른 thread의 일을 숨은 메시지로 보낸다. 색인은 메모리를
고칠 때만 바뀌고, 다른 thread의 일은 run마다 새로 생긴다.

## 직접 만드는 `ContextSource`

프로젝트 공지를 숨은 메시지로 전하는 source다. 공지가 올라온 뒤 그 thread에서 처음 시작하는 run이
받는다.

**Rust**

```rust
/// 프로젝트의 최근 공지를 숨은 메시지로 준다.
pub struct Notices {
    db: Db,
    project: ProjectId,
}

impl ContextSource for Notices {
    fn before_run<'a>(&'a self, _start: &'a RunStart) -> BoxFuture<'a, Result<ContextAddition, ContextError>> {
        Box::pin(async move {
            let notices = self.db.notices(&self.project, 10).await?;
            let messages = notices
                .into_iter()
                // 같은 id는 한 번만 들어간다. 그래서 매번 최근 것을 다 돌려줘도 된다.
                .map(|n| {
                    Message::user(format!("프로젝트 공지 ({}): {}", n.posted_at, n.body))
                        .id(format!("notice-{}", n.id))
                });
            Ok(ContextAddition::new().messages(messages))
        })
    }
}

// Instances::assemble에서 붙인다.
// .context_source(Notices { db: self.db.clone(), project: project.id.clone() })
```

**Python**

```python
from stonetread import ContextAddition, Message, RunStart


def notices(db, project_id):
    """프로젝트의 최근 공지를 숨은 메시지로 준다."""

    async def before_run(start: RunStart) -> ContextAddition:
        rows = await db.notices(project_id, limit=10)
        # 같은 id는 한 번만 들어간다. 그래서 매번 최근 것을 다 돌려줘도 된다.
        return ContextAddition(messages=[
            Message.user(f"프로젝트 공지 ({n.posted_at}): {n.body}", id=f"notice-{n.id}")
            for n in rows
        ])

    return before_run


# Instances.resolve에서 붙인다.
# context_sources=[RecentRuns(threads=others, limit=20), notices(self.db, project.id)]
```

- source는 "이미 전했는지"를 기억하지 않고, 기억해서도 안 된다. 프레임워크가 같은 id를 다시 넣지
  않는 것에 기댄다. `RecentRuns`도 같은 방식으로, 숨은 메시지가 이미 thread에 있는 run 요약을 뺀다.
  다른 pod가 run을 인계받을 때는 source를 다시 부르지 않는다.
- 숨은 메시지의 id는 agent마다 따로 센다. 같은 thread의 두 agent가 `notice-7`을 각자 한 번씩 받는다.
- 공지를 지침으로 보내도 된다. 그러면 공지가 바뀔 때마다 그 thread의 캐시를 잃는다.

## 이 예제가 설계에 요구하는 것

- **`RecentRuns`에 한도가 있어야 한다.** `limit`이 없으면 새 thread의 첫 run이 그 agent의 run 요약을
  모두 받는다.
- **숨은 메시지의 자리와 범위가 정해져 있어야 한다.** thread의 끝(그 run이 답할 메시지 뒤)에 붙고,
  프레임워크가 전한다고 표시한 user 메시지로 가고, 같은 id는 agent마다 한 번이다.
- **`summary`가 요청과 응답을 따로 준다.** 피드와 `RecentRuns`가 같은 run 요약을 쓴다.
- **인계받은 run은 처음 조립한 지침으로 돈다.** 그래서 resolver가 인계받을 때 다시 불려도 "지침은
  run 동안 바뀌지 않는다"가 지켜진다. resolver에서는 도구의 코드만 가져간다.
- **숨은 메시지를 읽는 길(`stored_messages`).** "무엇을 알고 답했는지 볼 수 있다"가 말로 그치지 않는다.
- **누가 보고 있는지(O8).** 피드 규칙 하나가 이것에 걸려 있다. 프레임워크가 `viewers(thread)`로
  알려 주기로 했고, 첫 구현 뒤에 넣는다([결정 L](../design/decisions.md)).
