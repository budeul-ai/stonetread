# 여러 agent가 있는 thread

> Python 바인딩은 2026-11-16에 멈췄다. 이 쪽의 Python 코드와 글은 그날까지의 구현과 결정을 적은 것이고, 그 가운데
> 일부는 아직 코드에 없다. 무엇을 돌려 보았는지는 [상태](../status.md)에 있다.

누가 답할지는 앱이 정한다. 한 thread의 run은 하나씩 돌고, 뒤의 agent가 앞의 답을 읽는다. 다시 부르기, 인스턴스끼리 넘기기, 멈추기.

Agent Navigator의 thread에는 사람 여럿과 인스턴스 여럿이 있다. 프레임워크의 run은 agent 하나의
실행이다. 누가 답할지, 다음에 누구를 부를지는 앱이 정하고, 프레임워크는 한 thread의 run을 하나씩
돌린다([결정 B](../design/decisions.md)).

이 페이지의 thread는 프로젝트 "봄 행사"의 "회의록" thread다. 지영, 민수, 검색봇, 정리봇이 있다.

## 누가 답하는가

concept.md 규칙 8이다. 사람 1명과 인스턴스 1개만 있는 thread에서는 호명 없이 답한다. 그 밖에는
`@이름`으로 불린 인스턴스만 답한다. 멈췄거나 보관한 인스턴스는 답하지 않는다(규칙 2).

**Rust**

```rust
impl Db {
    /// 사람의 새 메시지에 답할 인스턴스를, 불린 순서대로 고른다.
    pub async fn responders(&self, thread: &ThreadId, messages: &[Message]) -> Result<Vec<AgentKey>, DbError> {
        let members = self.thread_members(thread).await?;
        let live: Vec<&Instance> = members.instances.iter().filter(|i| i.is_active()).collect();

        // 사람 1명과 인스턴스 1개뿐이면 호명 없이 답한다. 새 메시지가 없으면(같은 요청이 다시 왔다) 아무도 답하지 않는다.
        if members.users.len() == 1 && members.instances.len() == 1 && !messages.is_empty() {
            return Ok(live.iter().map(|i| i.key()).collect());
        }

        // 그 밖에는 @이름으로 불린 인스턴스만, 메시지에 나온 순서대로.
        let text = messages.iter().map(Message::text).collect::<Vec<_>>().join("\n");
        let mut called: Vec<(usize, AgentKey)> = live
            .iter()
            .filter_map(|i| text.find(&format!("@{}", i.name)).map(|at| (at, i.key())))
            .collect();
        called.sort_by_key(|(at, _)| *at);
        Ok(called.into_iter().map(|(_, key)| key).collect())
    }
}
```

**Python**

```python
class Db:
    async def responders(self, thread: str, messages: list[Message]) -> list[str]:
        """사람의 새 메시지에 답할 인스턴스를, 불린 순서대로 고른다."""
        members = await self.thread_members(thread)
        live = [i for i in members.instances if i.active]

        # 사람 1명과 인스턴스 1개뿐이면 호명 없이 답한다.
        if len(members.users) == 1 and len(members.instances) == 1:
            return [i.key for i in live]

        # 그 밖에는 @이름으로 불린 인스턴스만, 메시지에 나온 순서대로.
        text = "\n".join(m.text for m in messages)
        called = [i for i in live if f"@{i.name}" in text]
        called.sort(key=lambda i: text.index(f"@{i.name}"))
        return [i.key for i in called]
```

[HTTP 서버](server.md)의 `run` 핸들러가 `receive`가 저장한 메시지(`received.messages`)로
이것을 부르고, 고른 인스턴스마다 `run`을 부른다. 프레임워크는 호명 규칙을 모른다.

## 한 메시지가 둘을 부를 때

지영이 "@검색봇 @정리봇 지난주 회의록 찾아서 세 줄로 정리해 줘"라고 쓴다.

1. `responders`가 검색봇, 정리봇 순서로 돌려준다. 서버가 `run`을 두 번 부른다.
2. 검색봇의 run은 바로 시작한다. 정리봇의 run은 줄을 선다. 한 thread에서 run은 한 번에 하나다.
3. 검색봇이 회의록을 찾아 답하고 run이 끝난다.
4. 정리봇의 run이 시작한다. 정리봇은 thread를 처음부터 읽으므로 검색봇의 답이 그 안에 있다.

정리봇이 받는 모델 요청이다. 다른 참여자의 말은 말한 사람의 이름을 붙인 user 메시지다. 검색봇의
도구 호출과 생각은 빠진다.

```text
system
  [instance]  이름은 정리봇이다. 회의록을 세 줄로 정리한다.
  ...

messages
  user        [지영] @검색봇 @정리봇 지난주 회의록 찾아서 세 줄로 정리해 줘
  user        [검색봇] 지난주 회의록은 세 건입니다. 11월 10일 예산 회의에서는 무대 비용을
              줄이기로 했고, 11월 12일 ...
```

- 검색봇이 도구로 읽은 원문은 정리봇에게 가지 않는다. 검색봇이 답에 적은 것만 간다.
- **agent의 답에 붙은 이름표는 프레임워크가 뗀다.** 위의 이름은 시스템이 붙인 것이라고 지침에 한 줄이 들어간다. 그래도
  모델이 자기 답을 그 단계의 요청이 쓴 표시 그대로(`[` + 이름 + `] `, 예를 들어 `[검색봇] `)로 시작하면, 저장하고 내보내기
  전에 그 표시를 떼고 뒤의 글을 남긴다. 저장된 글과 화면의 글은 같다. 다른 대괄호(`[1] see …`, 요청에 없는 이름)와 글
  가운데의 표시는 그대로다. 앱이 떼지 않는다.
- 이름은 메시지와 함께 간다. 메시지에 남는 글쓴이는 `user:jiyoung`, `instance:search` 같은
  참조라서, 이름을 따로 싣는다. 사람의 이름은 글쓴이(`Author`)에 있다. 서버가 `receive`에 넘기는
  `me.author()`가 이름을 가지므로, 요청으로 들어온 메시지에도 이름이 붙어 저장된다. agent의 이름은
  agent를 조립할 때 주고, 프레임워크가 그 agent가 쓴 메시지에 붙인다.

**Rust**

```rust
// 사람의 이름은 글쓴이에 있다. 서버의 me.author()가 이것을 만든다.
let jiyoung = Author::new("user:jiyoung").name("지영");
Message::user("@검색봇 @정리봇 지난주 회의록 찾아서 세 줄로 정리해 줘").author(jiyoung);

// agent의 이름은 Instances::assemble에서 준다. 이 agent가 쓴 메시지에 붙는다.
Agent::builder(start.agent().clone())   // "instance:search"
    .name(&inst.name)                   // "검색봇"
    // ... 지침, 도구
```

**Python**

```python
# 사람의 이름은 글쓴이에 있다. 서버의 me.author가 이것이다. 문자열만 주면 이름이 없다.
jiyoung = Author("user:jiyoung", name="지영")
Message.user("@검색봇 @정리봇 지난주 회의록 찾아서 세 줄로 정리해 줘", author=jiyoung)

# agent의 이름은 Instances.resolve에서 준다. 이 agent가 쓴 메시지에 붙는다.
return Agent(
    start.agent,        # "instance:search"
    name=inst.name,     # "검색봇"
    model="qwen3.7-plus",   # 모델이 없으면 Agent(..)가 받지 않는다
    # ... 지침, 도구
)
```

**화면에서.** 지영의 화면에는 보낸 메시지가 바로 보인다. 그 요청의 응답 스트림에 검색봇의 run(작업
중, 도구 카드, 답)이 나오고, 끝나면 이어서 정리봇의 run이 나온다. run이 겹치지 않아 표준 클라이언트가
그대로 받는다. 같은 thread를 연 민수의 화면은 `/events`로 같은 것을 같은 순서로 받는다. 지영의
메시지는 도는 run이 없을 때 왔으므로, 감싸는 run의 `RUN_STARTED`에 실려 민수의 화면에 나간다. 지영의
화면은 이미 가진 메시지라 두 번 그리지 않는다([출력부](../design/output.md#run이-아닌-소식)).

## 돌고 있는 agent를 다시 부를 때

검색봇이 지영의 요청으로 돌고 있다. 그동안 메시지 셋이 온다. 지영이 "@검색봇 PDF만"이라고 더 쓰고, 민수가
"@검색봇 작년 것도"라고 쓰고, 이어서 민수가 다시 "@검색봇 11월 것은 빼고"라고 쓴다. run이 도는 중이라
화면은 `POST /threads/{id}/messages`로 보낸다([일하는 중에 보내기](server.md#일하는-중에-보내기)). 서버는
매번 같은 일을 한다: 요청을 `receive`하고 `run`을 부른다.

**Rust**

```rust
// 지영의 메시지. 지영이 시킨 검색봇의 run이 돌고 있다. 이 run은 줄에 섰다가, 도는 run이 다음 단계에서
// 메시지를 읽을 때 Merged가 된다. 시작하지 않고, wait()는 합친 run이 끝날 때 함께 끝난다.
let more = runtime
    .run(RunRequest::new(&thread, "instance:search").requested_by(Author::user("jiyoung")))
    .await?;

// 민수의 메시지. 시킨 사람이 다르니 합치지 않는다. 지영의 run이 끝난 뒤에 차례가 온다.
let waiting = runtime
    .run(RunRequest::new(&thread, "instance:search").requested_by(Author::user("minsu")))
    .await?;
assert_eq!(waiting.status, RunStatus::Queued);

// 민수의 두 번째 메시지. 민수가 시킨 검색봇의 run이 이미 줄 서 있으니 그 handle이 돌아온다.
let again = runtime
    .run(RunRequest::new(&thread, "instance:search").requested_by(Author::user("minsu")))
    .await?;
assert_eq!(again.run_id, waiting.run_id);
```

**Python**

```python
# 지영의 메시지. 지영이 시킨 검색봇의 run이 돌고 있다. 이 run은 줄에 섰다가, 도는 run이 다음 단계에서
# 메시지를 읽을 때 "merged"가 된다. 시작하지 않고, wait()는 합친 run이 끝날 때 함께 끝난다.
more = await runtime.run(thread, "instance:search", requested_by="user:jiyoung")

# 민수의 메시지. 시킨 사람이 다르니 합치지 않는다. 지영의 run이 끝난 뒤에 차례가 온다.
waiting = await runtime.run(thread, "instance:search", requested_by="user:minsu")
assert waiting.status == "queued"

# 민수의 두 번째 메시지. 민수가 시킨 검색봇의 run이 이미 줄 서 있으니 그 handle이 돌아온다.
again = await runtime.run(thread, "instance:search", requested_by="user:minsu")
assert again.run_id == waiting.run_id
```

- **같은 사람이 더 보낸 것은 도는 run이 읽는다.** 도는 run은 모델을 부르기 직전마다 자기에게 온 새 입력을
  본다. 같은 사람이 같은 agent에게 시킨 줄 선 run이 있으면, 그 run을 `merged`로 바꾸고 자기가 읽는
  경계를 올려 그 메시지를 다음 모델 요청에 넣는다. 다만 `starts_after`나 고른 스킬이 있는 줄 선 run은 합치지
  않는다. 그런 run은 줄에 남아 뒤에 돈다. 합쳐진 run은 시작하지 않는다. 그 결과는 합친 run의 결과이고,
  observer에게는 합친 run이 끝날 때 한 번만 알린다([결정 G](../design/decisions.md)).
- **다른 사람의 요청은 차례를 기다린다.** 민수의 요청은 지영이 시킨 run에 합치지 않는다. 합치면 민수의
  요청이 지영의 권한으로 실행된다. toolset을 쓰는 도구가 `requested_by`로 권한을 보기 때문이다. 줄 선 run은
  시킨 사람이 같을 때만 합친다([결정 I](../design/decisions.md)). 민수가 또 쓰면 민수의 줄 선 run의
  handle이 돌아오고, 그 run이 시작할 때 두 메시지를 함께 읽는다. 줄 선 run은 두 번째 요청이 실어 온 것을
  받아들인다: 고른 스킬은 더해지고, 새 요청의 `starts_after`가 앞의 것을 대신하며, 앱이 정한 `run_id`가 있으면
  그 키의 행이 `merged` 상태로 줄 선 run을 가리키며 남는다. 그 줄 선 run이 멈춘 단계를 이어 가는 run이면 받아들인
  요청의 `starts_after`는 버린다.
- **읽지 못하는 때.** 도는 run이 마지막 답을 쓰는 중이면 다음 단계가 없어서 읽지 못한다. 그때 지영의
  run은 합쳐지지 않고 줄에 남아, 도는 run이 끝난 뒤에 시작한다. 잃는 메시지는 없다.
- 경계는 run에 적혀 있고, 모델을 부를 때마다 그때의 경계가 남는다. 그래서 다른 pod가 인계받아도 같은
  context를 만든다. agent마다 이 동작을 끌 수 있고(`read_messages_while_running(false)`, Python
  `read_messages_while_running=False`), 끄면 같은 사람의 메시지도 다음 run이 읽는다.

**화면에서.** 새 메시지는 쓴 사람의 화면에 바로 보인다. 다른 화면에는 도는 run 안의 `CUSTOM`
이벤트(`stonetread.message`)로 나가고, 웹의 agent 클래스가 그것을 메시지 목록에 더한다. 이 이벤트는 보낸
사람의 화면에도 가지만, agent 클래스가 이미 가진 id의 메시지는 건너뛰어 두 번 그리지 않는다. 검색봇의 지금
답은 끊기지 않고 이어진다. 다음 단계부터 지영의 "PDF만"을 반영해 일하고, 지영에게는 답 하나가 나온다. 그
run이 끝나면 검색봇의 "작업 중"이 다시 켜지고, 민수의 두 메시지에 대한 답 하나가 나온다.

## 인스턴스가 인스턴스를 부를 때

정리봇이 "세 줄로 정리했습니다. @검색봇 11월 3일 회의록도 찾아 주세요."라고 답한다. 인스턴스끼리
일을 넘길 때도 thread 안에서 호명한다(규칙 8). 이 답이 끝나면 앱의 `RunObserver`가 검색봇의 run을
시작한다. 시킨 사람은 지영 그대로다.

**Rust**

```rust
use stonetread::prelude::*;

/// 인스턴스의 답이 다른 인스턴스를 부르면 그 인스턴스의 run을 시작한다.
#[derive(Clone)]
pub struct Handoff {
    db: Db,
}

impl Handoff {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    async fn pass(&self, runtime: &Runtime, run: &FinishedRun) -> Result<(), ObserverError> {
        // 끝까지 답한 run만 넘긴다. 멈췄거나 실패한 run은 다음 agent를 부르지 않는다.
        if !matches!(run.outcome, Outcome::Succeeded) {
            return Ok(());
        }
        // 사람이 끼지 않고 넘긴 횟수를 센다. 둘이 서로를 끝없이 부르지 않게 한다.
        if self.db.handoffs_since_person(&run.thread_id).await? >= 5 {
            return Ok(());
        }
        // 인스턴스의 말에서는 @이름만 센다. 자기 자신은 뺀다.
        for agent in self.db.called_in(&run.thread_id, &run.agent, &run.text()).await? {
            let mut request = RunRequest::new(&run.thread_id, agent.clone())
                // 두 번 불려도 run은 하나다. 같은 id의 run이 있으면 그 handle이 돌아오고 아무것도 시작하지 않는다.
                .run_id(format!("{}-{}", run.run_id, agent));
            if let Some(who) = &run.requested_by {
                request = request.requested_by(who.clone()); // 시킨 사람을 물려준다
            }
            runtime.run(request).await?;
        }
        Ok(())
    }
}

impl RunObserver for Handoff {
    fn run_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(self.pass(runtime, run))
    }
}

// main에서. connect는 스키마를 올리지 않는다. migrate는 아직 올리지 않은 것만 올린다.
let store = MysqlStore::connect(&url).await?;
store.migrate().await?;
let runtime = Runtime::builder()
    .store(store)
    .model_provider(qwen_cloud()?)
    .agent_resolver(Instances::new(db.clone()))
    .observer("feed", Feed::new(db.clone()))
    .observer("handoff", Handoff::new(db.clone()))
    .data(db.clone())
    .build()
    .await?;
```

**Python**

```python
from stonetread import FinishedRun, Runtime


class Handoff:
    """인스턴스의 답이 다른 인스턴스를 부르면 그 인스턴스의 run을 시작한다."""

    def __init__(self, db: Db) -> None:
        self.db = db

    async def run_finished(self, runtime: Runtime, run: FinishedRun) -> None:
        # 끝까지 답한 run만 넘긴다. 멈췄거나 실패한 run은 다음 agent를 부르지 않는다.
        if run.outcome != "succeeded":
            return
        # 사람이 끼지 않고 넘긴 횟수를 센다. 둘이 서로를 끝없이 부르지 않게 한다.
        if await self.db.handoffs_since_person(run.thread_id) >= 5:
            return
        # 인스턴스의 말에서는 @이름만 센다. 자기 자신은 뺀다.
        for agent in await self.db.called_in(run.thread_id, run.agent, run.text):
            await runtime.run(
                run.thread_id,
                agent,
                requested_by=run.requested_by,      # 시킨 사람을 물려준다
                run_id=f"{run.run_id}-{agent}",   # 두 번 불려도 run은 하나다
            )


# lifespan에서. MysqlStore는 스키마를 올리지 않는다. migrate는 아직 올리지 않은 것만 올린다.
store = MysqlStore(url)
await store.migrate()
async with Runtime(
    store=store,
    model_providers=[qwen_cloud()],
    agent_resolver=Instances(db),
    observers={"feed": Feed(db), "handoff": Handoff(db)},
    data={"db": db},
) as runtime:
    app.state.runtime = runtime
    yield
```

- **답 전체를 읽는다.** 호명은 답의 어디에나 있을 수 있어서 잘린 run 요약으로는 부족하다.
  `FinishedRun`의 `text()`가 답 전체다.
- **run의 id를 앱이 정한다.** observer는 적어도 한 번 불리므로 같은 run으로 두 번 불릴 수 있다. 같은
  id의 run이 이미 있으면 `run`은 그 handle을 돌려주고 아무것도 시작하지 않는다. 시킨 사람이 같은 그 agent의 run이 이미 줄
  서 있으면 그 run이 요청을 받아들이고, 이 `run_id`는 그 run을 가리키는 `merged` 행으로 남는다. 그래서 두 번째로
  불려도 같은 handle이 돌아온다.
- **observer는 `Runtime`을 함께 받는다.** 그것으로 다음 run을 시작한다. observer가 `Runtime`을 쥐고 있을
  필요가 없다.
- 메시지 없이 시작하는 run에는 주지 않으면 시킨 사람(`requested_by`)이 없다. 그래서 넘길 때 물려준다.
- 사람에게 묻지 않고 넘기는 횟수는 앱이 센다. 프레임워크는 run이 서로를 부르는 사슬을 모른다.

**화면에서.** 정리봇의 답이 끝나면 이어서 검색봇의 "작업 중"이 켜진다. 지영의 요청이 받은 응답
스트림은 `until_idle`이라서, 끝난 run의 observer를 모두 한 번씩 불러 보기 전에는 닫히지 않는다. 그
사이에 `Handoff`가 검색봇의 run을 만들고, 그 run은 지금 시작할 수 있으므로 thread는 아직 한가하지 않다.
그래서 넘겨받은 검색봇의 run도 같은 스트림에 이어 나온다. observer가 실패해도 한 번 불러 본 것으로
치므로, 실패하는 observer가 스트림을 붙잡아 두지 않는다.

## 승인이 끼어들 때

검색봇이 회의록을 외부로 내려받는 도구를 불러 승인을 기다리고, 정리봇의 run이 줄 서 있다고 하자.

- **열린 승인은 그 agent만 붙잡는다.** 검색봇의 run은 승인이 열려 있는 동안 줄에서 기다리고, 정리봇의
  run은 먼저 돈다([결정 H](../design/decisions.md)). 그대로 두면 정리봇은 검색봇이 아직 내려받지 못한
  회의록을 모른 채 정리한다.
- **순서가 필요하면 앱이 말한다.** `starts_after`로 "이 run은 저 run이 끝난 뒤에"를 적는다. 기다리는
  run은 앞의 run이 줄에 있거나 도는 동안, 그리고 상태와 상관없이 앞의 run에 열린 기다리는 질문(승인, 입력,
  클라이언트 도구 호출, `retry`)이 있는 동안 기다린다. 그래서 승인으로 끝난 run은 그 일이 이어 가는 run에서
  끝날 때까지 끝난 것이 아니고, 클라이언트 도구를 부르고 `succeeded`로 끝난 run도 결과가 올 때까지 끝난 것이
  아니다. 그래서 한 메시지가 부른 두 번째 agent는 첫 번째가 승인을 기다리는 동안에도 첫 번째의
  답을 읽는다.

**Rust**

```rust
// 서버의 responders 순서대로. 정리봇은 검색봇의 일이 끝난 뒤에 시작한다.
let search = app.runtime.run(RunRequest::new(&thread, "instance:search").requested_by(me.author())).await?;
app.runtime.run(RunRequest::new(&thread, "instance:summary").requested_by(me.author()).starts_after(&search.run_id)).await?;
```

**Python**

```python
# 서버의 responders 순서대로. 정리봇은 검색봇의 일이 끝난 뒤에 시작한다.
search = await runtime.run(thread, "instance:search", requested_by=me.author)
await runtime.run(thread, "instance:summary", requested_by=me.author, starts_after=search.run_id)
```

- **이어 가는 run이 따로 생기지 않는다.** 답은 승인에 적힌다. `answer`는 검색봇의 run의 handle을
  돌려준다. 승인을 물은 run과 시킨 사람이 같은 검색봇의 run이 줄 서 있으면 그 run이고(자기 요청을
  지킨다), 없으면 승인을 물은 run의 요청을 물려받은 run이 새로 생긴다.
- **이어 가는 run은 아무것도 기다리지 않는다.** 멈춘 단계를 이어 가도록 고른 run의 `starts_after`는 답의
  트랜잭션이 비우고, 그 run은 줄에 있는 동안 내내 아무것도 기다리지 않는다. 나중에 받아들인 요청의 `starts_after`도
  버린다(스킬은 더하고, `run_id`는 `merged` 행을 남긴다). `continues_run_id`가 있는 run에는 `starts_after_run_id`가
  없다. 물은 검색봇의 run을 기다리던 정리봇의 run은 이어 가는 run을 기다리게 옮겨진다. 그래서 두 run이 서로를
  기다리는 일이 없다.
- 그 run은 승인된 도구부터 실행하고, 그 사이에 쌓인 메시지를 읽는다. 시작할 수 있는 run 가운데 끊긴
  단계를 이어 가는 run이 먼저 돈다.
- 승인이 열린 뒤에 `run`을 불러도 실패하지 않는다. 그 run은 줄에 선다. 웹에서는 표준 클라이언트가
  승인이 열린 동안 새 메시지만 따로 보내지 않는다. 쓴 메시지는 답과 함께 한 요청으로 오고, `receive`가
  둘 다 받는다.
- 그동안 나가는 `RUN_FINISHED`(다른 사람의 메시지를 감싼 run의 것도)는 열린 승인을 다시
  싣는다. 그래서 화면의 승인 카드가 사라지지 않는다.

## 멈추기

중지 버튼은 `cancel_thread`를 부른다([HTTP 서버](server.md)). 도는 run과 줄 선 run을 모두
멈춘다. agent 하나만 멈추려면 그 run의 id로 `cancel`을 부른다.

| 멈출 때의 상태 | 일어나는 일 | 화면 |
| --- | --- | --- |
| 도는 run | 다음 쓰기 주기에 멈춘다. 아직 나가기를 기다리던 글은 바로 내보내고, 쓰다 만 메시지는 그대로 `metadata.stonetread.incomplete`를 달아 저장한 뒤 닫는다. 도는 도구가 2초 안에 멈추지 않으면 그 호출은 `unknown`이 된다 | 쓰다 만 답은 받은 데까지 한 번에 나가고 그대로 남는다. 결과 없는 도구 카드는 "중단됨", run은 `cancelled`로 끝난다 |
| 줄 선 run | 시작하지 않고 `cancelled`가 된다 | 시작한 적이 없어 보이던 것이 없다 |
| observer | `Cancelled`를 받는다. `Handoff`는 넘기지 않는다 | |

멈추기 직전에 성공으로 끝난 run이 있으면, 그 observer가 멈춘 뒤에 다음 run을 시작할 수 있다. 사람은
멈췄는데 일이 다시 시작된다. 알려진 한계이고, 첫 구현에서는 고치지 않는다([설계 검토](../design/review.md)).

## 이 예제가 설계에 요구하는 것

- **이름은 글쓴이(`Author`)와 agent에 있다.** 모델에게 "이름을 붙인 user"로 보내려면 참조만으로는
  모자란다. 사람의 이름은 `receive`가 받는 글쓴이에서 온다.
- **`FinishedRun`에 답 전체, `RunRequest`에 앱이 정하는 `run_id`, observer에게 `Runtime`.** 셋 다 인스턴스끼리
  넘기는 일에 쓴다.
- **이어 가기는 저장된 것의 성질이다.** `answer`는 시킨 사람이 같은 그 agent의 줄 선 run의 handle을
  돌려주고(없으면 새로 만든다), 그 run이 승인된 도구부터 실행한다. 승인된 호출은 그 호출을 한 run을 시킨
  사람(`requested_by`)의 권한으로 실행된다. 시작할 수 있는 run 가운데 끊긴 단계를 이어 가는 run이 먼저 돈다.
- **도는 run은 단계마다 자기에게 온 입력을 읽는다.** 같은 사람이 더 보낸 메시지와, 그 agent가 기다리지
  않고 물은 질문의 답이다. 그 경계가 run에 남아 인계받는 pod도 같은 context를 만든다.
- **`until_idle`과 observer.** 끝난 run의 observer를 모두 한 번씩 불러 보기 전에는 thread가 한가하지
  않다. 실패한 시도도 친다. 그래서 observer가 시작한 run이 응답 스트림에서 빠지지 않고, 실패하는
  observer가 스트림을 붙잡지도 않는다.
- **줄의 규칙.** 열린 승인은 그 agent의 run만 붙잡고, 앱은 `starts_after`로 순서를 지킨다. 시킨 사람이
  다른 요청은 줄 선 run 하나에 합치지 않는다([결정 H, I](../design/decisions.md)).
