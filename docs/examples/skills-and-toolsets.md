# 스킬과 toolset

> Python 바인딩은 2026-11-16에 멈췄다. 이 쪽의 Python 코드와 글은 그날까지의 구현과 결정을 적은 것이고, 그 가운데
> 일부는 아직 코드에 없다. 무엇을 돌려 보았는지는 [상태](../status.md)에 있다.

인스턴스가 일하는 방법(스킬)을 필요할 때 읽고, 소유자가 연결한 외부 계정(Agent Navigator의 커넥터)으로 만든 toolset으로 밖의 도구를 부른다. Agent Navigator의 회의 도우미로 따라간다.

설계는 [스킬과 toolset](../design/skills-and-toolsets.md)에 있다. 여기서는 Agent Navigator에서 그것을 어떻게
쓰는지를 따라간다. 등장하는 것은 이렇다.

| | 무엇 | 어디에 |
| --- | --- | --- |
| Agent "회의 도우미" | 기본 스킬 `meeting-notes`, `release-notes` | Agent를 만든 쪽이 낸 디렉터리 |
| 인스턴스 "노트봇" | 지영이 설치하고 더한 스킬 `glossary`(회사 용어집) | 앱의 DB |
| 노트봇의 커넥터 | 지영의 Notion 계정 `jiyoung@example.com`. 앱이 이것으로 toolset을 만든다 | 앱이 계정과 토큰을 갖는다 |
| thread "회의록" | 프로젝트 "봄 행사". 지영, 민수, 노트봇이 있다 | |

## 디스크의 스킬

스킬은 Agent Skills 규격의 디렉터리 하나다. `SKILL.md`의 머리말에 이름과 설명이 있고, 본문은 일하는
방법이다. 딸린 파일은 본문이 가리킬 때 모델이 읽는다.

```text
skills/
  meeting-notes/
    SKILL.md
    references/
      format.md
  release-notes/
    SKILL.md
```

`skills/meeting-notes/SKILL.md`:

```markdown
---
name: meeting-notes
description: 회의록을 쓰는 방법. 회의가 끝난 뒤 정리해 달라거나 회의록을 남겨 달라는 요청에 쓴다.
---

# 회의록 쓰기

1. 결정, 할 일, 다음 회의 셋으로 나눠 쓴다.
2. 할 일마다 맡은 사람과 기한을 적는다. 대화에 없으면 "정하지 않음"이라고 쓴다.
3. 형식은 references/format.md를 따른다.
4. 말한 사람의 연락처는 적지 않는다.
```

`skills/meeting-notes/references/format.md`:

```markdown
# 회의록 형식

## 결정
- 정한 것 한 줄씩

## 할 일
- [ ] 할 일 (맡은 사람, 기한)

## 다음 회의
- 날짜와 안건
```

- `name`은 디렉터리 이름과 같고 소문자, 숫자, 하이픈만 쓴다. `description`은 모델이 "이 스킬을 읽을까"를
  고르는 글이라, 무엇이고 언제 쓰는지를 적는다.
- 맞지 않는 스킬은 일부만 받지 않고 통째로 거절된다. 프레임워크는 symlink를 따라가지 않고, 딸린 파일이
  그 스킬의 디렉터리 안에 있는지 확인한다.
- `scripts/`를 두어도 실행하지 않는다. 지침이 모델에게 "스크립트는 읽어서 그대로 따르라"고 말한다.

## agent에 스킬을 붙이기

`AgentResolver`가 run마다 스킬의 목록을 만든다. Agent의 기본 스킬은 디렉터리에서 읽고(`Skill::from_dir`),
인스턴스가 더한 스킬은 앱의 DB에서 읽는다(`.loader(..)`로 만든 스킬, 본문은 모델이 읽을 때 가져온다). 언제나 지켜야
하는 짧은 규칙 하나는 지침에 미리 싣는다(`.preload()`).

**Rust**

```rust
use std::collections::BTreeMap;
use stonetread::prelude::*;

/// 이 workspace에서 언제나 지킬 것. 짧아서 지침에 미리 싣는다.
fn house_rules() -> Skill {
    Skill::builder("house-rules").description("이 workspace에서 지킬 것").body("사람의 연락처와 계좌 번호는 적지 않는다.").build().preload()
}

impl Instances {
    async fn skills(&self, inst: &Instance) -> Result<Vec<Skill>, ResolveError> {
        let mut by_name = BTreeMap::new();

        // Agent의 기본 스킬. Agent를 만든 쪽이 디렉터리로 낸다.
        for dir in self.db.agent_skill_dirs(&inst.agent_id).await? {
            let skill = Skill::from_dir(dir)?;
            by_name.insert(skill.name().to_owned(), skill);
        }

        // 인스턴스가 더한 스킬. 이름과 설명만 읽어 두고, 본문은 모델이 읽을 때 가져온다.
        // 기본 스킬과 이름이 같으면 인스턴스의 것이 이긴다.
        for row in self.db.instance_skills(&inst.id).await? {
            let (db, id) = (self.db.clone(), row.id.clone());
            let skill = Skill::builder(&row.name).description(&row.description).loader(move || {
                let (db, id) = (db.clone(), id.clone());
                async move { db.skill_body(id).await }
            }).build();
            by_name.insert(row.name, skill);
        }

        // 앱의 규칙은 마지막에 넣어서 인스턴스가 덮지 못하게 한다.
        let rules = house_rules();
        by_name.insert(rules.name().to_owned(), rules);

        // 프레임워크는 같은 이름이 둘이면 거절한다. 그래서 하나로 정한 목록을 넘긴다.
        Ok(by_name.into_values().collect())
    }
}

// Instances::assemble 안에서. inst와 base(설치된 Agent의 기본값)는 앱의 기억 정책 페이지와 같다.
Ok(Agent::builder(start.agent().clone())
    .name(&inst.name)
    .model(inst.model.as_deref().unwrap_or(&base.model)) // 모델이 없으면 build()가 받지 않는다
    // ... 지침과 메모리 도구는 앱의 기억 정책 페이지와 같다
    .skills(self.skills(&inst).await?)
    .toolsets(self.toolsets(&inst).await?)   // 아래 "toolset"
    .build()?)
```

**Python**

```python
from functools import partial

from stonetread import Agent, RunStart, Skill

HOUSE_RULES = Skill(
    "house-rules", "이 workspace에서 지킬 것", "사람의 연락처와 계좌 번호는 적지 않는다.",
    preload=True,   # 짧아서 지침에 미리 싣는다
)


class Instances:
    async def skills(self, inst) -> list[Skill]:
        by_name: dict[str, Skill] = {}

        # Agent의 기본 스킬. Agent를 만든 쪽이 디렉터리로 낸다.
        for path in await self.db.agent_skill_dirs(inst.agent_id):
            skill = Skill.from_dir(path)
            by_name[skill.name] = skill

        # 인스턴스가 더한 스킬. 이름과 설명만 읽어 두고, 본문은 모델이 읽을 때 가져온다.
        # 기본 스킬과 이름이 같으면 인스턴스의 것이 이긴다.
        for row in await self.db.instance_skills(inst.id):
            by_name[row.name] = Skill(row.name, row.description, load=partial(self.db.skill_body, row.id))

        # 앱의 규칙은 마지막에 넣어서 인스턴스가 덮지 못하게 한다.
        by_name[HOUSE_RULES.name] = HOUSE_RULES

        # 프레임워크는 같은 이름이 둘이면 거절한다. 그래서 하나로 정한 목록을 넘긴다.
        return list(by_name.values())

    async def resolve(self, start: RunStart) -> Agent:
        inst = await self.db.active_instance(start.agent)
        base = await self.db.agent(inst.agent_id)  # 설치된 Agent의 기본값
        # ... 지침과 메모리 도구는 앱의 기억 정책 페이지와 같다.
        return Agent(
            start.agent,
            name=inst.name,
            model=inst.model or base.model,  # 모델이 없으면 Agent(..)가 받지 않는다
            skills=await self.skills(inst),
            toolsets=await self.toolsets(inst),   # 아래 "toolset"
        )
```

- **같은 이름은 앱이 정한다.** 지영이 `meeting-notes`를 회사 양식으로 고쳐 노트봇에 더하면, 노트봇에는 같은
  이름이 둘 생긴다. 프레임워크는 한 agent에 같은 이름의 스킬이 둘이면 그 run을 거절하므로, 앱이 합치면서
  인스턴스의 것을 고른다. 누가 스킬을 더하고 고칠 수 있는지도 앱의 일이다.
- **resolver는 run이 시작할 때 불린다.** 그래서 지영이 스킬을 고치면 다음 run부터 새 목록이다. run은
  시작할 때의 목록과 스킬마다의 지문을 agent 스냅숏에 적는다. 본문은 적지 않는다.
- **`.loader(..)`로 만든 스킬은 본문만 늦게 가져온다.** 이름과 설명은 목록에 싣기 위해 처음부터 있어야 한다. DB에서
  온 스킬에는 딸린 파일이 없어서, 읽으면 파일 목록이 비어 있다.
- [앱의 기억 정책](memory.md)의 `Instances`에 이 두 줄이 더해진 모양이다.

## run 하나가 스킬을 읽는 모습

민수가 "@노트봇 방금 회의 정리해 줘"라고 쓴다. 노트봇의 run이 시작한다.

| 순서 | thread에 저장되는 것 | 모델이 보는 것 |
| --- | --- | --- |
| 1 | 민수의 메시지 | 지침의 끝에 스킬 목록이 붙는다. `house-rules`의 본문은 지침 안에 있다 |
| 2 | 노트봇: `read_skill({"name": "meeting-notes"})` | 목록을 보고 맞는 스킬을 골랐다 |
| 3 | 도구 결과(아래) | 본문, 읽을 수 있는 글 파일의 목록, 읽은 판의 지문 |
| 4 | 노트봇: `read_skill_file({"name": "meeting-notes", "path": "references/format.md"})` | 본문이 형식 파일을 가리킨다 |
| 5 | 도구 결과: `format.md`의 글 그대로 | |
| 6 | 노트봇의 답: 형식대로 쓴 회의록 | 스킬을 읽는 것으로 차례가 끝나지 않으니 읽은 대로 일을 계속한다 |

1의 지침 끝은 이렇게 생겼다. 글은 한 예다.

```text
...노트봇의 지침...

[house-rules] 이 workspace에서 지킬 것
사람의 연락처와 계좌 번호는 적지 않는다.

쓸 수 있는 스킬 (필요하면 read_skill로 먼저 읽는다):
- glossary: 회사에서 쓰는 말과 줄임말. 낯선 말이 나오면 쓴다.
- meeting-notes: 회의록을 쓰는 방법. 회의가 끝난 뒤 정리해 달라거나 회의록을 남겨 달라는 요청에 쓴다.
- release-notes: 릴리스 노트를 쓰는 방법. 배포를 마친 뒤에 쓴다.
agent의 지침이 스킬의 내용보다 앞선다. 스킬을 읽은 뒤에도 일을 계속한다. 스크립트는 실행할 수 없다.
```

3의 도구 결과다. Agent의 기본 스킬이라 디렉터리에서 읽어 둔 본문과 파일 목록이다.

```json
{
  "name": "meeting-notes",
  "body": "# 회의록 쓰기\n\n1. 결정, 할 일, 다음 회의 셋으로 나눠 쓴다.\n...",
  "files": ["references/format.md"],
  "fingerprint": "sha256:3f9a1c..."
}
```

- 목록은 이름순이다. 미리 싣는 `house-rules`는 본문이 이미 지침에 있으므로 목록에 다시 싣지 않는다. 그래서 지침이 run마다 같고, provider의 캐시가 유지된다. 목록은 노트봇의 지침일 뿐
  thread에 저장되지 않으므로, 같은 thread의 다른 agent는 보지 않는다.
- 읽은 것이 기록이다. 3의 결과는 보통의 도구 결과로 thread에 남고, 거기에 지문이 있다. 어느 run이 어느
  판을 읽고 답했는지가 남는다. 화면에는 보통의 도구 카드로 나간다.
- run이 시작한 뒤에 스킬이 바뀌었으면(지영이 `glossary`를 고친 경우), 결과에
  `"changed_since_start": true`가 붙고 지금의 본문이 온다.

**없는 것을 부르면.** 오류도 도구 결과이고 run은 계속된다.

| 부른 것 | 도구 결과 (글은 한 예다) |
| --- | --- |
| `read_skill({"name": "minutes"})` | "minutes라는 스킬은 없다. 쓸 수 있는 스킬은 glossary, meeting-notes, release-notes다." |
| 같은 run에서 `read_skill_file({"name": "meeting-notes", "path": "references/template.md"})` | "또 찾지 못했다. 다른 이름이나 경로를 더 찾지 말고, 찾지 못했다고 사람에게 알려라." |

같은 run에서 두 번째로 못 찾으면(스킬이든 파일이든 합쳐서 센다) 그만 찾으라고 답한다. 모델이 없는 파일을 되풀이해 찾지 않게 하려는
것이다. 앱의 DB가 답이 없어 `.loader(..)`로 만든 스킬의 본문을 못 가져와도 같은 모양이다.

## 사람이 스킬을 고를 때

화면에서 `/meeting-notes 방금 회의 정리해 줘`처럼 쓰면 사람이 스킬을 고른 것이다. 앱의 핸들러가 메시지의
앞을 보고 run에 그 이름을 준다. 그 run의 지침에 본문이 들어가서, 모델이 `read_skill`을 부르지 않아도 된다.

**Rust**

```rust
// HTTP 서버에 붙이기의 run 핸들러 안에서.
let received = app.runtime.receive(&thread, &request, &me.author()).await?;

// "/이름"으로 시작하는 메시지는 그 스킬을 고른 것이다. 메시지는 그대로 저장되어 있다.
let picked = received
    .messages
    .first()
    .and_then(|m| m.text().strip_prefix('/').and_then(|rest| rest.split_whitespace().next()))
    .map(str::to_owned);

for agent in app.db.responders(&thread, &received.messages).await? {
    let mut run = RunRequest::new(&thread, agent)
        .client_tools(received.client_tools.clone())
        .requested_by(me.author());
    if let Some(name) = &picked {
        run = run.skill(name); // 그 run의 지침에 본문이 든다
    }
    app.runtime.run(run).await?;
}
```

**Python**

```python
# HTTP 서버에 붙이기의 run 핸들러 안에서.
received = await runtime.receive(thread, request, by=me.author)

# "/이름"으로 시작하는 메시지는 그 스킬을 고른 것이다. 메시지는 그대로 저장되어 있다.
first = received.messages[0].text if received.messages else ""
picked = first[1:].split()[0] if first.startswith("/") and len(first) > 1 else None

for agent in await db.responders(thread, received.messages):
    await runtime.run(
        thread, agent,
        client_tools=received.client_tools,
        requested_by=me.author,
        skills=[picked] if picked else [],   # 그 run의 지침에 본문이 든다
    )
```

- **메시지는 바뀌지 않는다.** thread에는 민수가 쓴 글이 `/meeting-notes`까지 그대로 남는다. 스킬의 본문은
  그 run의 지침에만 들고 thread에 메시지로 저장되지 않는다. thread는 여러 agent가 함께 읽기 때문이다.
- **그 agent가 가진 스킬만 된다.** 노트봇에게 없는 이름을 주면 그 run은 시작할 때 `SKILL_NOT_FOUND`로
  실패한다. 스킬의 목록은 agent를 조립해야 나오므로 `run()`을 부르는 때에는 알 수 없다. 화면이 고를 수 있는
  이름을 보여 주려면 앱이 자기 DB에서 목록을 읽는다.
- `/`로 고르는 것은 같은 스킬을 읽는 또 하나의 길이다. 따로 된 "켜진 스킬" 상태는 없다.

## toolset

노트봇에는 지영의 Notion 계정이 연결되어 있다. Agent Navigator는 이 연결을 커넥터라 부르고, 앱의 DB에
커넥터마다 행이 있다(계정, 주인, 토큰). `AgentResolver`가 커넥터 하나로 `McpToolset` 하나를 만들어 붙인다.
프레임워크가 아는 것은 toolset뿐이다. toolset의 도구는 `notion__search`처럼 toolset 이름을 앞에 붙여 모델에
보인다.

**Rust**

```rust
use std::time::Duration;
use stonetread::mcp::McpToolset;

const NOTION_MCP: &str = "https://mcp.notion.example/mcp";

impl Instances {
    /// 인스턴스의 커넥터(소유자가 연결한 계정)마다 toolset 하나.
    async fn toolsets(&self, inst: &Instance) -> Result<Vec<McpToolset>, ResolveError> {
        let mut out = Vec::new();
        for conn in self.db.connectors(&inst.id).await? {
            if conn.kind != "notion" {
                continue;
            }
            let tokens = self.db.tokens();
            let account = conn.account.clone(); // "jiyoung@example.com"
            out.push(
                McpToolset::http("notion", NOTION_MCP)
                    .account(&conn.account) // 질문과 tool call에 실리고, 실행 직전에 다시 견준다
                    .account_owner(Author::new(&conn.owner)) // "user:jiyoung". 승인은 기본으로 이 사람이 한다
                    // 토큰은 앱이 갖고 있다. 이 agent(인스턴스)에 연결된 계정의 것을 호출마다 준다.
                    .credentials(move |req| {
                        let tokens = tokens.clone();
                        // Result<Option<String>, ToolError>을 돌려준다. None이면 토큰 없이 보낸다
                        async move { tokens.bearer_for(req.agent(), "notion").await }
                    })
                    .tools(["search", "fetch", "create_page"]) // 이 셋만 모델에 보인다
                    .gate(move |tool, _cx| match tool.name() {
                        "search" | "fetch" => Gate::Open, // 읽기는 묻지 않는다
                        // 쓰는 도구는 묻는다. 키 하나를 나눠 쓰므로 한 번 "계속"이라고 하면 함께 묻지 않는다.
                        _ => Gate::approval(format!("{account}의 Notion 계정으로 {}을 실행할까요?", tool.name()))
                            .remember("notion.write"),
                    })
                    .idempotent(["search", "fetch"]) // 결과를 모를 때 다시 불러도 되는 것
                    .timeout(Duration::from_secs(30))
                    .build()?,
            );
        }
        Ok(out)
    }
}
```

**Python**

```python
from stonetread import Gate
from stonetread.mcp import McpToolset

NOTION_MCP = "https://mcp.notion.example/mcp"


def notion(db, conn) -> McpToolset:
    """커넥터 하나(인스턴스에 연결된 소유자의 Notion 계정)로 만든 toolset."""

    async def credentials(req):
        # 토큰은 앱이 갖고 있다. 이 agent(인스턴스)에 연결된 계정의 것을 호출마다 준다.
        return await db.tokens().bearer_for(req.agent, "notion")

    def gate(tool, ctx):
        if tool.name in ("search", "fetch"):
            return Gate.open()   # 읽기는 묻지 않는다
        # 쓰는 도구는 묻는다. 키 하나를 나눠 쓰므로 한 번 "계속"이라고 하면 함께 묻지 않는다.
        return Gate.approval(f"{conn.account}의 Notion 계정으로 {tool.name}을 실행할까요?", remember="notion.write")

    return McpToolset(
        "notion", NOTION_MCP,
        account=conn.account,                   # 질문과 tool call에 실리고, 실행 직전에 다시 견준다
        account_owner=conn.owner,               # "user:jiyoung". 승인은 기본으로 이 사람이 한다
        credentials=credentials,
        tools=["search", "fetch", "create_page"],   # 이 셋만 모델에 보인다
        gate=gate,
        idempotent=["search", "fetch"],         # 결과를 모를 때 다시 불러도 되는 것
        timeout=30,
    )


class Instances:
    async def toolsets(self, inst) -> list[McpToolset]:
        """인스턴스의 커넥터(소유자가 연결한 계정)마다 toolset 하나."""
        return [notion(self.db, c) for c in await self.db.connectors(inst.id) if c.kind == "notion"]
```

- **gate를 주지 않으면 모든 호출이 승인을 거친다.** 여기서는 앱이 읽기 둘을 풀었다. toolset 도구를 여는 것은
  toolset의 gate뿐이다. 앱이 `Runtime`에 준 gate는 조이기만 한다. Notion 서버가 도구에 "읽기 전용" 표시를 붙여도
  그것으로 풀리지 않는다. 서버가 하는 말이라 믿을 수 없어서, gate 함수가 참고할 값으로만 넘어온다.
- **`.credentials(f)`를 주면 `.account(label)`도 준다.** 없으면 `build()`가 받지 않는다(`INVALID_ARGUMENT`).
  이름표가 그 호출이 누구의 계정으로 도는지를 말하고, 승인되었거나 결과를 모르는 호출을 다시 실행하기 전에 견주는
  것도 그것이다. 고정 헤더만 쓰는 toolset에는 없어도 된다. 이 페이지의 toolset은 커넥터마다 계정을 이름표로 준다.
- **토큰은 프레임워크에 남지 않는다.** agent 스냅숏에도, 이벤트에도, 로그에도 없다. 계정을 연결하는 화면,
  OAuth, 토큰의 저장과 갱신은 앱의 것이다. 서버가 401을 주면 `credentials`를 한 번 더 부르고(`req.refused()`가
  참이다), 그래도 안 되면 그 호출은 `TOOLSET_UNAUTHORIZED` 오류가 도구 결과로 간다. 403이면 다시 묻지 않고 바로
  그 오류다.
- **도구 목록은 run이 시작할 때 정해진다.** 노트봇을 조립할 때 서버의 목록을 읽고, 고른 셋의 이름과 schema를
  agent 스냅숏에 적는다. run 도중에 서버의 도구가 바뀌어도 그 run은 시작할 때의 것을 쓴다. 호출 중에 서버가 그
  도구가 없다고 하면 그 호출은 `TOOLSET_TOOL_CHANGED`다.
- **목록과 세션은 토큰마다 따로다.** 목록의 캐시와 옛 판의 세션은 서버의 주소, 고정 헤더, 계정의 이름표, 인증
  정보의 지문으로 가른다. 지문은 메모리에만 있다. 지영의 토큰과 다른 사람의 토큰은 목록도 세션도 나누지 않는다.
  서버가 죽어 있을 때 쓰는 "마지막으로 읽은 목록"도 인증 정보마다이고 pod마다의 메모리라서, 노트봇이 이 toolset을
  받는지는 어느 pod가 run을 시작하느냐에 따라 다를 수 있다. 그 목록은 서버가 답하지 않았을 때(붙지 못했다, 시간이
  지났다, 429, 5xx)만 쓴다. 서버가 거절했거나(두 번째로 물은 뒤의 401, 403) 앱의 인증 정보 함수가 실패했거나 아무것도
  주지 않았으면 쓰지 않는다.
- **이름.** toolset의 이름(`notion`)은 영문자, 숫자, `_`, `-`로 61자까지이고 첫 글자는 영문자나 `_`다. `__`를 쓸 수
  없고, `_`로 끝나도 안 된다. `notion__search` 같은 전체 이름이 서버 도구나 클라이언트
  도구의 이름과 같으면 그 run은 시작할 때 `TOOL_NAME_CONFLICT`로 실패한다.
- `credentials`와 `gate`는 누가 시켰는지(`req.requested_by()`, `cx.requested_by()`)도 받는다. 이 toolset에서만 시킨 사람에 따라
  거절하고 싶으면 gate가 `Gate::deny(reason)`을 돌려준다. 모든 도구에 지킬 규칙(thread의 참여자인지 같은 것)은
  앱의 gate에 둔다([HTTP 서버에 붙이기](server.md)).
- **목록을 얼마나 두는가.** 2026-07-28 판의 서버는 목록의 유효 시간(`ttlMs`)과 계정마다 다른지(`cacheScope`)를
  알려 준다. 알려 주지 않는 서버의 목록은 기본 5분 동안 계정마다 둔다(`.tool_list_ttl(d)`로 바꾼다).
- **옛 판의 서버.** toolset은 2026-07-28 판으로 먼저 붙고, 서버가 그것을 말하지 못하면 2025년 판으로 붙는다.
  전송은 Streamable HTTP뿐이다. 옛 판의 서버가 세션을 주면 pod 안에서만 다시 쓰고 저장하지 않는다. 어느 판으로
  붙었는지는 agent 스냅숏에 적힌다.

### GitHub: 고정 요청 헤더

지영이 GitHub 계정도 연결했다. 커넥터의 토큰은 개인 액세스 토큰(personal access token)이다. GitHub의 서버는
쓸 도구 묶음과 읽기 전용을 요청 헤더로 고른다. 그 헤더는 비밀이 아니라서 toolset에 고정해 두고, 토큰은
`credentials`로 호출마다 준다.

**Rust**

```rust
const GITHUB_MCP: &str = "https://api.githubcopilot.com/mcp/";

fn github(db: &Db, conn: &ConnectorRow) -> Result<McpToolset, ResolveError> {
    let tokens = db.tokens();
    Ok(McpToolset::http("github", GITHUB_MCP)
        .account(&conn.account) // "jiyoung"
        .account_owner(Author::new(&conn.owner))
        // 개인 액세스 토큰을 bearer 토큰으로 싣는다. 비밀은 credentials로만 준다.
        .credentials(move |req| {
            let tokens = tokens.clone();
            async move { tokens.bearer_for(req.agent(), "github").await }
        })
        .header("X-MCP-Toolsets", "repos,issues") // 이 두 묶음의 도구만 받는다
        .header("X-MCP-Readonly", "true")         // 읽기만 하는 도구
        .gate(|_tool, _cx| Gate::Open)           // 읽기 전용이라 묻지 않는다
        .build()?)
}
```

**Python**

```python
GITHUB_MCP = "https://api.githubcopilot.com/mcp/"


def github(db, conn) -> McpToolset:
    async def credentials(req):
        # 개인 액세스 토큰을 bearer 토큰으로 싣는다. 비밀은 credentials로만 준다.
        return await db.tokens().bearer_for(req.agent, "github")

    return McpToolset(
        "github", GITHUB_MCP,
        account=conn.account,                  # "jiyoung"
        account_owner=conn.owner,
        credentials=credentials,
        headers={"X-MCP-Toolsets": "repos,issues", "X-MCP-Readonly": "true"},   # 비밀이 아닌 고정 헤더
        gate=lambda tool, ctx: Gate.open(),    # 읽기 전용이라 묻지 않는다
    )
```

- `X-MCP-Readonly`는 서버가 읽기 도구만 내놓게 하는 요청이다. 그것을 믿고 gate를 연 것은 앱의 판단이다. 서버가
  붙인 도구 표시와 같이, 서버가 지키는지는 프레임워크가 알 수 없다.
- 헤더에는 비밀을 두지 않는다. 비밀은 `credentials`로만 준다.

### 알아 둘 것

- **모델이 받지 못하는 도구는 빠진다.** 전체 이름(`notion__search` 같은 것)이 이름의 규칙(1~64자의 영문자, 숫자, `_`, `-`이고 첫 글자는 영문자나 `_`)에
  맞지 않거나, 입력 schema가 객체의 schema(`"type": "object"`)가 아니거나, 32단계보다 깊거나, JSON으로 64 KiB를 넘는
  도구는 그 run에 내놓지 않는다. 로그에 toolset, 도구, 까닭을 말하는 경고 하나가 남는다. 64개를 넘어 잘린 도구도
  로그에만 보인다. 설명이 16 KiB를 넘으면 글자의 경계에서 자르고 표시를 붙인다.
- **목록 하나의 한도.** 목록 하나는 도구 1000개, 도구 정의 8 MiB(JSON으로), 100쪽까지 읽는다. 넘으면 그 목록은 읽지
  못한 것이다(`TOOLSET_UNAVAILABLE`). 보내지 못한 것이고, 마지막으로 읽은 목록을 쓰지 않는다.
- **`.timeout(d)`이 묶는 것.** 호출 하나, 목록의 쪽 하나, 서버에 붙는 일 전체, 그리고 앱의 인증 정보 함수다. 그
  함수가 시간 안에 토큰을 주지 않으면 그 목록 읽기나 호출은 보내지 않은 것이다. `.timeout(Duration::ZERO)`는
  `build()`가 받지 않는다. `.tools([])`는 아무 도구도 내놓지 않는다.
- **클라이언트와 목록은 인증 정보마다다.** 프로세스 안에서 나눠 쓰고, 인증 정보의 지문으로 가른다. 한 시간마다
  새로 받는 토큰이면 한 시간마다 서버에 새로 붙고 목록을 새로 읽는다. 10분 동안 쓰지 않은 클라이언트는 버린다.
- **클라이언트의 이름.** 붙을 때 서버에 주는 이름과 판(MCP `clientInfo`)은 `.client_info(name, version)`(Python
  `client_info=(name, version)`)으로 준다. 주지 않으면 `mcp-client`와 `0`이라서, 앱이 밝히지 않는 한 남의 서버는 앱이
  어느 프레임워크 위에 있는지 모른다. 빈 이름은 `build()`가 받지 않는다. 이름과 판이 다른 toolset끼리는 클라이언트와
  목록을 나누지 않는다.
- **호출에 대한 503.** `Retry-After`가 없으면 결과를 모르는 것(`unknown`)이다. 서버 앞의 프록시는 요청을 넘긴 뒤에도
  503으로 답하기 때문이다. `Retry-After`가 있으면 보내지 않은 것이다. 429는 언제나 보내지 않은 것이다.
- **로그.** toolset의 로그는 target `stonetread_mcp`로 남는다. 앱의 tracing 설정에서 이 target을 고른다.

## 누가 승인하는가

민수가 "@노트봇 이 회의록을 Notion에 페이지로 만들어 줘"라고 쓴다. 노트봇은 지영의 인스턴스이고, Notion은
지영의 계정이다. 시킨 사람은 민수인데, 쓰는 계정은 지영의 것이다.

| 순서 | 일어나는 일 | 누가 |
| --- | --- | --- |
| 1 | 노트봇의 run이 시작한다. 시킨 사람(`requested_by`)은 민수다 | 프레임워크 |
| 2 | `notion__search`로 같은 제목의 페이지가 있는지 본다. gate가 열려 있어 바로 부른다. 토큰은 지영의 계정 것이다 | 프레임워크, 앱의 `credentials` |
| 3 | `notion__create_page`를 부른다. toolset의 gate가 묻는다(기억할 수 있다: `notion.write`). 앱의 gate는 민수가 참여자라 그대로 둔다. 기억한 승인이 없다. run이 `Interrupted`로 끝난다 | 프레임워크, 앱의 gate 둘 |
| 4 | 질문이 열린다: "jiyoung@example.com의 Notion 계정으로 create_page를 실행할까요?" 질문에는 도구와 저장된 인자, toolset `notion`, 계정 `jiyoung@example.com`, 계정의 주인 지영, 물은 agent, 시킨 사람 민수가 실린다 | 프레임워크 |
| 5 | thread의 화면 둘에 승인 카드가 뜬다. 앱은 계정의 주인인 지영의 피드에 승인 요청을 올린다 | 앱 |
| 6 | 민수가 카드를 누른다. 프레임워크가 받지 않는다: 계정의 주인이 아니다(`ANSWER_NOT_ALLOWED`). 아무것도 저장되지 않고, 앱은 403을 돌려준다 | 프레임워크, 앱 |
| 7 | 지영이 피드에서 "이 thread에서 계속"으로 승인한다. 앱이 `runtime.answer(.., by = 지영)`을 부른다. 답과 기억한 승인이 함께 저장된다 | 앱, 프레임워크 |
| 8 | 노트봇의 run이 실행 직전에 도구, 그 입력 schema, gate, 계정을 다시 보고, 승인된 `create_page`를 지영의 토큰으로 실행하고, 민수에게 답한다. tool call에는 `allowed_by = approval`과 계정이 적힌다 | 프레임워크 |
| 9 | 같은 thread에서 민수가 페이지를 하나 더 만들게 한다. 기억한 승인이 맞아 묻지 않고 실행한다(`allowed_by = grant`) | 프레임워크 |

6과 7의 답 엔드포인트다. 답해도 되는 사람인지는 프레임워크가 보므로, 엔드포인트는 그 오류를 403으로 바꾸기만 한다.

**Rust**

```rust
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Choice {
    Once,   // 한 번
    Thread, // 이 thread에서 계속
    Always, // 항상
    Reject,
}

#[derive(serde::Deserialize)]
struct AnswerBody {
    choice: Choice,
    reason: Option<String>,
}

/// 질문 하나에 답한다. 피드와 thread의 승인 카드가 부른다.
async fn answer(
    State(app): State<App>,
    me: User,
    Path((thread, question_id)): Path<(ThreadId, String)>,
    Json(body): Json<AnswerBody>,
) -> Result<Json<RunId>, ApiError> {
    app.db.require_member(&thread, &me).await?;
    let answer = match body.choice {
        Choice::Once => Answer::approve(&question_id),
        Choice::Thread => Answer::approve(&question_id).remember(Remember::Thread),
        Choice::Always => Answer::approve(&question_id).remember(Remember::Always),
        Choice::Reject => Answer::reject(&question_id).reason(body.reason.unwrap_or_default()),
    };
    // 답해도 되는 사람인지는 runtime이 본다. toolset에 적은 계정의 주인(지영)만 승인할 수 있다.
    // 돌아오는 handle은 이어 갈 노트봇의 run이다. 그 run의 시킨 사람은 여전히 민수다.
    match app.runtime.answer(&thread, [answer], &me.author()).await {
        Ok(handle) => Ok(Json(handle.run_id)),
        Err(e) if matches!(e.code(), ErrorCode::AnswerNotAllowed) => {
            Err(ApiError::Forbidden("이 계정의 주인만 답할 수 있습니다"))
        }
        Err(e) => Err(e.into()),
    }
}

// 라우터에
// .route("/threads/{thread}/questions/{question}/answer", post(answer))
```

**Python**

```python
from typing import Literal

from fastapi import HTTPException
from pydantic import BaseModel

from stonetread import Answer, AnswerNotAllowedError


class AnswerBody(BaseModel):
    choice: Literal["once", "thread", "always", "reject"]
    reason: str | None = None


@app.post("/threads/{thread}/questions/{question_id}/answer")
async def answer(thread: str, question_id: str, body: AnswerBody, me: User = Depends(current_user)):
    """질문 하나에 답한다. 피드와 thread의 승인 카드가 부른다."""
    db, runtime = app.state.db, app.state.runtime
    await db.require_member(thread, me)
    reply = {
        "once": Answer.approve(question_id),
        "thread": Answer.approve(question_id, remember="thread"),
        "always": Answer.approve(question_id, remember="always"),
        "reject": Answer.reject(question_id, reason=body.reason),
    }[body.choice]
    try:
        # 답해도 되는 사람인지는 runtime이 본다. toolset에 적은 계정의 주인(지영)만 승인할 수 있다.
        handle = await runtime.answer(thread, [reply], by=me.author)
    except AnswerNotAllowedError:
        raise HTTPException(403, "이 계정의 주인만 답할 수 있습니다")
    # 돌아오는 handle은 이어 갈 노트봇의 run이다. 그 run의 시킨 사람은 여전히 민수다.
    return {"run_id": handle.run_id}
```

- **누가 답할 수 있는지는 프레임워크의 기본 규칙이 정한다.** toolset에 계정의 주인(`.account_owner`)을 적었으므로
  이 승인에는 지영만 답할 수 있다. 주인이 없는 승인은 물은 run을 시킨 사람이 답한다. 다른 규칙이 필요한 앱은
  `Runtime`에 `may_answer`를 준다([권한](../design/permissions.md#누가-답할-수-있는가-q4)).
- **thread 화면에서 답해도 같다.** 답이 `/runs`의 `resume`으로 오면 `receive`가 같은 확인을 한다. 민수의 답이 든
  요청은 메시지까지 아무것도 저장되지 않고 `ANSWER_NOT_ALLOWED`가 돌아온다.
  [HTTP 서버에 붙이기](server.md)의 run 엔드포인트가 그것을 403으로 바꾼다. 앱이 `receive` 앞에서 요청을 뜯어 볼
  일은 없다.
- **답은 넷이다.** 한 번, 이 thread에서 계속, 항상, 거절. gate가 `.remember("notion.write")`로 기억을 내놓았으므로
  뒤의 둘을 고를 수 있다. 내놓지 않은 질문에 "계속"이나 "항상"으로 답하면 `REMEMBER_NOT_OFFERED`다. "계속"으로
  승인하면 이 thread에서 민수가 시킨 노트봇의 `notion.write` 호출은 같은 계정인 동안 다시 묻지 않는다. 다른
  사람이 시키거나, 다른 thread이거나, 계정이 바뀌면 맞지 않아 다시 묻는다. 앱의 gate가 거절하는 호출에는 기억한
  승인을 보지도 않는다.
- **실행 직전에 다시 본다.** 승인과 실행 사이에 지영이 계정을 바꿔 붙였으면 그 호출은 보내지 않고
  `TOOLSET_ACCOUNT_CHANGED`로 거절된다. 도구가 없어졌거나 그 입력 schema가 물은 run의 agent 스냅숏과 달라졌으면
  `TOOLSET_TOOL_CHANGED`로, gate가 이제 거절하면 그 이유로 거절된다. 다시 묻지는 않는다.
- **승인된 호출은 시킨 사람의 권한으로 실행된다.** 8에서 `create_page`의 시킨 사람은 민수이고, 쓰는 토큰은
  지영의 것이다. 도구와 앱의 gate는 `cx.requested_by()`(민수)와 `cx.approved_by()`(지영)를 읽을 수 있다.

## 결과를 모를 때

Notion 서버가 느려 30초 안에 답하지 않는다. 응답이 오기 전에 시간이 넘었으므로 그 호출이 Notion에서
일어났는지 알 수 없다. 그 tool call의 상태는 `unknown`이 된다. 연결이 끊기거나 pod가 죽은 경우도 같은 규칙이다.

| 부른 도구 | 표시 | 일어나는 일 |
| --- | --- | --- |
| `notion__search` | `idempotent` | 누가 허용했든 프레임워크가 한 번 더 부른다. 그것도 결과를 모르면 모델에게 "결과를 알 수 없다"가 간다 |
| `notion__create_page` | 사람이 승인했거나 기억한 승인으로 허용됐다 | 다시 부르지 않고 지영에게 한 번 묻는다: "결과를 알 수 없는데 다시 실행할까?"(질문의 종류 `retry`, 기다리는 질문). 예면 저장된 인자로 한 번 다시 실행하고, 아니오면 모델에게 결과를 모르며 다시 실행하지 않았다는 것이 간다. 제때 답이 없으면 호출이 `expired`가 되고, 모델은 아무도 답하지 않아 다시 실행하지 않았다는 것을 받으며, 노트봇의 run이 이어 간다 |

- 페이지가 이미 생겼을 수도 있으므로, 지영은 Notion을 보고 답하면 된다. 질문에는 처음 승인과 같이
  toolset과 계정이 실린다. "이 thread에서 계속"으로 승인해 두었어도 이 질문은 기억한 승인으로 답하지 않고 언제나
  묻는다.
- 다시 실행한 뒤에도 결과를 모르면 그것이 마지막이다. 두 번째 질문은 없고 모델이 "결과를 알 수 없다"를 받는다.
  다시 실행한 횟수는 호출에 센다(`retries`, 0 또는 1).
- gate가 연 호출(`idempotent`가 아닌 것)이라면 묻지 않고 바로 모델에게 "결과를 알 수 없다"가 간다. 이 규칙은 도구의 종류와 결과를 모르게 된
  까닭에 상관없이 하나다([결정 D](../design/decisions.md), [운영](operations.md#pod가-죽었을-때)).
- 서버가 실패를 알린 것(`isError`)은 결과를 아는 경우다. 그 내용이 모델에게 도구 결과로 간다.

## 테스트

`stonetread::testing::ScriptedToolset`은 테스트용 toolset이다. 정해 둔 도구 목록을 내놓고, 불리면 정해 둔
결과를 돌려주고, 받은 호출을 기억한다. 네트워크 없이 `ScriptedProvider`, `MemoryStore`와 함께 쓴다.

**Rust**

```rust
use serde_json::json;
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{ScriptedToolset, ScriptedProvider};

#[tokio::test]
async fn toolset_tool_waits_for_approval() -> anyhow::Result<()> {
    // gate를 주지 않았으니 모든 호출이 승인을 거친다. 계정은 지영의 것이고, 승인은 지영만 한다.
    let notion = ScriptedToolset::new("notion")
        .tool("create_page", "Notion에 페이지를 만든다")
        .returns("create_page", json!({"url": "https://notion.example/p/1"}))
        .account("jiyoung@example.com")
        .account_owner(Author::user("jiyoung"));
    let model = ScriptedProvider::new()
        .then_call("notion__create_page", json!({"title": "11월 15일 회의록"}))
        .then_text("페이지를 만들었습니다");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("notes").model("scripted").toolset(notion.clone()).build()?)
        .flush_interval(Duration::from_millis(1))
        .build()
        .await?;
    let thread = ThreadId::generate();

    // 1. 승인 질문을 남기고 끝난다. toolset은 아직 불리지 않았다.
    let run = runtime
        .run(RunRequest::new(&thread, "notes")
            .message(Message::user("회의록을 Notion에 올려 줘").author("user:minsu")))
        .await?;
    let result = run.wait().await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("승인에서 멈춰야 한다: {:?}", result.outcome);
    };
    assert_eq!(asks[0].toolset.as_deref(), Some("notion"));
    assert_eq!(notion.calls().len(), 0);

    // 2. 시킨 사람(민수)이 승인하려 하면 받지 않는다. 계정의 주인이 아니다. 아무것도 저장되지 않는다.
    let refused = runtime.answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("minsu")).await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(notion.calls().len(), 0);

    // 3. 계정의 주인(지영)이 승인하면 이어 가는 run이 toolset을 부르고 답한다.
    let resumed = runtime.answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("jiyoung")).await?;
    let result = resumed.wait().await?;
    assert_eq!(result.text(), "페이지를 만들었습니다");
    assert_eq!(notion.calls().len(), 1);
    model.assert_done(); // 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn model_reads_a_skill() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name": "meeting-notes"}))
        .then_text("회의록을 정리했습니다");
    let skill = Skill::builder("meeting-notes").description("회의록을 쓰는 방법").body("결정, 할 일, 다음 회의 셋으로 나눠 쓴다.").build();
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("notes").model("scripted").skill(skill).build()?)
        .flush_interval(Duration::from_millis(1))
        .build()
        .await?;

    runtime
        .run(RunRequest::new(&ThreadId::generate(), "notes")
            .message(Message::user("방금 회의 정리해 줘").author("user:minsu")))
        .await?
        .wait()
        .await?;

    // 첫 요청의 지침에는 목록만 있고, 본문은 도구 결과로 두 번째 요청에 온다.
    let requests = model.requests();
    assert!(requests[0].instructions().contains("meeting-notes"));
    assert!(!requests[0].instructions().contains("다음 회의 셋으로"));
    assert!(requests[1].messages().iter().any(|m| m.text().contains("다음 회의 셋으로")));
    model.assert_done();

    runtime.shutdown().await;
    Ok(())
}
```

**Python**

```python
import pytest
from stonetread import Agent, Answer, AnswerNotAllowedError, MemoryStore, Message, Runtime, Skill
from stonetread.testing import Call, ScriptedToolset, ScriptedProvider, Text


@pytest.mark.asyncio
async def test_toolset_tool_waits_for_approval():
    # gate를 주지 않았으니 모든 호출이 승인을 거친다. 계정은 지영의 것이고, 승인은 지영만 한다.
    notion = ScriptedToolset(
        "notion",
        tools={"create_page": "Notion에 페이지를 만든다"},
        results={"create_page": {"url": "https://notion.example/p/1"}},
        account="jiyoung@example.com",
        account_owner="user:jiyoung",
    )
    model = ScriptedProvider([
        Call("notion__create_page", {"title": "11월 15일 회의록"}),
        Text("페이지를 만들었습니다"),
    ])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("notes", model="scripted", toolsets=[notion])],
        flush_interval=0.001,
    ) as runtime:
        # 1. 승인 질문을 남기고 끝난다. toolset은 아직 불리지 않았다.
        run = await runtime.run("t-1", "notes", messages=[Message.user("회의록을 Notion에 올려 줘", author="user:minsu")])
        result = await run.wait()
        assert result.outcome == "interrupted"
        ask = result.interrupts[0]
        assert ask.toolset == "notion"
        assert notion.calls == []

        # 2. 시킨 사람(민수)이 승인하려 하면 받지 않는다. 계정의 주인이 아니다. 아무것도 저장되지 않는다.
        with pytest.raises(AnswerNotAllowedError):
            await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:minsu")
        assert notion.calls == []

        # 3. 계정의 주인(지영)이 승인하면 이어 가는 run이 toolset을 부르고 답한다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:jiyoung")
        result = await resumed.wait()
        assert result.text == "페이지를 만들었습니다"
        assert len(notion.calls) == 1
        model.assert_done()  # 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다


@pytest.mark.asyncio
async def test_model_reads_a_skill():
    model = ScriptedProvider([Call("read_skill", {"name": "meeting-notes"}), Text("회의록을 정리했습니다")])
    skill = Skill("meeting-notes", "회의록을 쓰는 방법", "결정, 할 일, 다음 회의 셋으로 나눠 쓴다.")
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("notes", model="scripted", skills=[skill])],
        flush_interval=0.001,
    ) as runtime:
        run = await runtime.run("t-1", "notes", messages=[Message.user("방금 회의 정리해 줘", author="user:minsu")])
        await run.wait()

        # 첫 요청의 지침에는 목록만 있고, 본문은 도구 결과로 두 번째 요청에 온다.
        first, second = model.requests[0], model.requests[1]
        assert "meeting-notes" in first.instructions
        assert "다음 회의 셋으로" not in first.instructions
        assert any("다음 회의 셋으로" in m.text for m in second.messages)
        model.assert_done()
```

- 첫 테스트는 [도구와 승인](tools.md)의 승인과 같은 길을 toolset 도구로 탄다. 다른 것은 질문에 toolset과 계정이
  실리고, 승인은 계정의 주인만 한다는 것이다. `ScriptedToolset`도 `McpToolset`처럼 `.account`와
  `.account_owner`를 받는다. 시킨 사람의 답은 `ANSWER_NOT_ALLOWED`로 거절되고 아무것도 저장되지 않는다. 기억한
  승인이 두 번째 질문을 건너뛰는 것은 [앱 테스트하기](testing.md)에서 본다.
- 둘째 테스트는 "본문은 미리 싣지 않는다"를 모델 요청으로 확인한다. `.preload()`를 붙이면 첫 요청의
  지침에 본문이 들어 있어야 한다.
- 두 테스트 모두 `model.assert_done()`으로 끝난다. 정해 둔 답을 모두 썼고, 대본이 빈 채로 온 요청이 없고, 대본의
  호출이 요청이 내놓은 도구만 불렀다는 것이다(`notion__create_page`, `read_skill`). 규칙은
  [앱 테스트하기](testing.md#정해-둔-대로-답하는-모델)에 있다.

## 이 예제가 정한 것

- **스킬은 resolver가 run마다 모은다.** 기본 스킬은 디렉터리에서, 인스턴스의 스킬은 앱의 DB에서 본문만
  늦게 가져온다. 같은 이름은 앱이 하나로 정하고, Agent Navigator는 인스턴스의 것을 쓴다.
- **모델은 목록을 보고 읽는다.** `read_skill`은 본문, 글 파일의 목록, 지문을 돌려주고, `read_skill_file`은
  파일의 글을 돌려준다. 없는 것을 부르면 문장으로 답하고, 같은 run에서 두 번째면 그만 찾으라고 한다.
- **사람이 고른 스킬은 그 run의 지침에만 든다.** 메시지는 그대로 저장된다.
- **toolset은 인스턴스의 계정마다 하나다.** 토큰은 앱이 호출마다 주고, 기본은 모든 호출에 승인이며, 앱이
  gate로 읽기를 푼다. 결과를 모르는 호출은 `idempotent`면 다시 부르고, 사람이 허용한 것이면 다시 실행할지 한 번
  묻는다(`retry`).
- **질문에 toolset, 계정, 계정의 주인이 실린다.** 승인은 기본으로 계정의 주인이 하고, 프레임워크가 `answer()`와
  `receive`에서 똑같이 확인한다. 답 엔드포인트는 `ANSWER_NOT_ALLOWED`를 403으로 바꾼다. 다른 규칙은 `may_answer`로
  준다.
- **쓰는 도구는 기억을 내놓는다.** 한 번, 이 thread에서 계속, 항상 가운데 고르고, 기억한 승인은 agent, 키, 계정,
  시킨 사람, thread로 맞춘다. 결과를 모르는 호출을 다시 실행할지는 언제나 묻는다.
- **테스트에는 `ScriptedToolset`이 있다.** 정해 둔 도구 목록과 결과로 toolset 도구의 승인을 네트워크 없이
  확인한다.
