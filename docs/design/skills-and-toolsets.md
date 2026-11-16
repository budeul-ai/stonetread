# 스킬과 toolset

agent에게 "일하는 방법"(스킬)과 "밖에 있는 도구"(toolset, MCP)를 붙이는 방법. hcx-adk에는 둘 다 있었고(그곳의 이름은 스킬과 커넥터) StoneTread의 설계에는 빠져 있다가, 이 문서로 정해졌다.

**상태: 정해졌다.** 2026-11-15에 결정 N(스킬)과 O(toolset)가 모두 제안대로 합의됐고, 같은 날 결정 R(toolset이라는 이름, 이전 MCP 판의 서버, 고정 헤더)도 합의됐다([결정 기록](decisions.md)). 정한 것은 맨 아래에 있다.

**toolset과 커넥터.** 프레임워크의 개념은 toolset이다. 도구 서버에서 오는 도구의 묶음이고, 프레임워크는 그 목록을 읽어 run 동안 고정하고, 호출마다 gate를 지나게 하고, 보내고, 실패를 다룬다. 커넥터는 Agent Navigator의 제품 개념이다. 설치한 인스턴스에 연결된 외부 계정이고, 그것을 연결하는 화면과 OAuth 흐름과 저장된 토큰을 갖는다. 앱은 `AgentResolver`에서 커넥터 하나로 `McpToolset` 하나를 만든다. 이 문서에서 "커넥터"는 Agent Navigator의 개념이나 hcx-adk의 것을 말할 때만 쓴다(결정 R1).

## 무엇이 비어 있었나

[Agent Navigator 기능 분석](../reference/agent-navigator.md)의 8절은 프레임워크가 갖출 것을 이미 적었다.
스킬은 목록만 지침에 싣고 본문은 필요할 때 도구로 읽는다. 커넥터 도구는 누가 시켰는지와 어느 agent인지로
권한을 확인한다. 그런데 설계 문서(API, 실행부, 저장부)에는 스킬도, 밖의 도구 서버를 붙이는 자리도 없었다.

## 세 곳은 스킬을 어떻게 했나

Google ADK 2(2.14.1), hcx-adk, CopilotKit의 OpenBot을 소스에서 읽고 같은 질문으로 비교했다. 원문은 참고에
있다: [ADK](../reference/skills-adk-report.md), [hcx-adk](../reference/skills-hcx-adk-report.md),
[OpenBot](../reference/skills-openbot-report.md).

| | Google ADK 2 | hcx-adk | OpenBot | StoneTread |
| --- | --- | --- | --- | --- |
| 형식 | Agent Skills의 `SKILL.md`와 `references/`, `assets/`, `scripts/` | `SKILL.md`의 이름, 설명, 본문. 딸린 파일은 없다 | "스킬"이 둘이다. 사람이 쓴 스킬은 DB의 행(이름, 한 줄 설명, 지침, 쓸 도구)이고 파일이 없다. 배운 스킬은 `SKILL.md`와 파일이다 | Agent Skills의 `SKILL.md` |
| 어디서 오나 | 디렉터리, 코드, GCS, zip, 원격 registry | 디렉터리, 코드 | 쓴 스킬: 화면에서 쓰거나, 배포 패키지의 yaml이거나, Bot이 제안하고 사람이 확인한다. 배운 스킬: 닫힌 서비스가 대화와 화면 녹화에서 만들고 사람이 승인한다 | 디렉터리, 코드, 앱의 저장소(읽을 때 가져온다) |
| 모델에 주는 방법 | 목록과 필요할 때 읽기. 본문은 도구 결과로만 온다. 기본값은 목록도 도구(`list_skills`)로 받는 것이고, 설정하면 지침에 XML 목록을 싣는다 | 전부 미리 싣는다. 모든 본문이 모델 요청마다 지침에 들어가고, 설명은 모델에 가지 않는다 | 배운 스킬: 지침 끝에 목록, 그리고 도구 둘. 쓴 스킬: 사람이 `/`로 고를 때만 그 run의 지침에 든다 | 지침 끝에 목록, 그리고 도구 둘. 스킬마다 미리 싣기를 고를 수 있다 |
| 모델이 받는 도구 | `load_skill`, `load_skill_resource`, `run_skill_script`, `list_skills`, `search_skills`, `unload_skill` | 없다 | `copilotkit_load_skill`, `copilotkit_read_skill_file` | `read_skill`, `read_skill_file` |
| 딸린 파일 | 읽는다. 읽어 둔 색인에서 찾으므로 모델이 준 경로가 파일시스템에 닿지 않는다 | 읽지 않는다 | 글 파일만 읽는다. 메모리의 묶음에서 정확한 경로로 찾는다 | 글 파일만 읽는다. 읽어 둔 색인에서 찾는다 |
| 스크립트 | 실행한다. 격리는 뒤에 붙인 실행기의 것이고 도구 자체는 더하지 않는다 | 실행하지 않는다 | 실행하지 않는다 | 실행하지 않는다 |
| "쓰는 중"이라는 상태 | 세션 상태에 agent마다의 목록. 하는 일은 스킬이 이름을 댄 추가 도구를 켜는 것 하나다 | run마다 저장되는 "활성화 작업". 모델을 부르기 전에 스킬마다 한다 | 없다. 도구 호출이 기록이다 | 없다. 도구 결과가 기록이고, 읽은 판의 지문이 함께 남는다 |
| 권한 | 없다. `allowed-tools`는 읽어 두기만 한다 | 스킬마다 권한 질문(기본이 묻기). 거절하면 run이 실패한다. 예제는 모두 "항상 허용"으로 꺼 두었다 | 스킬은 아무 권한도 주지 않는다. 배운 스킬은 게시 전에 사람이 승인한다 | 스킬은 권한을 주지 않는다. 읽는 데 승인이 없다 |
| 붙이는 범위 | agent의 도구 묶음 | agent | Bot마다의 허락. 배운 스킬은 Bot의 것, 그 사람의 것, 남이 연 것 순서로 합친다 | agent. 앱이 기본 스킬과 인스턴스의 스킬을 합친다 |
| 고쳤을 때 | 고르면 켜는 기능: 읽을 때의 해시를 두고, 바뀌면 지침에서 다시 알린다 | agent 전체의 지문으로 본다. 스킬 하나를 고치면 그 agent의 기다리던 run이 끊기고 기억해 둔 허락이 무효가 된다 | 쓴 스킬은 판이 없다. 배운 스킬은 run마다 고정된 묶음을 쓴다 | run이 시작할 때의 목록과 지문을 적어 둔다. 읽을 때 지문이 다르면 알린다 |
| 압축 | 다루지 않는다 | 스킬은 줄일 수 없고, 한도를 넘으면 run이 실패한다 | 공개된 범위에는 없다 | 압축 요약에 읽은 스킬의 이름을 남기고, 필요하면 다시 읽는다 |

세 곳이 겪은 일이 설계에 주는 것이다.

- **목록의 자리.** ADK는 목록을 어디에 둘지를 세 번 바꿨다(매 메시지, 도구가 없을 때만, 설정으로). 기본값은
  도구로 받는 쪽인데 모델 호출이 한 번 더 든다. OpenBot은 같은 목록이 Bot의 종류마다 지침이 되기도, 대화의
  일부가 되기도 했다. StoneTread는 한 자리로 정한다: 지침의 끝, 이름순.
- **본문을 지침에 미리 싣는 비용.** hcx-adk는 모든 본문을 모델 요청마다 실었고, 스킬이 늘면 그대로 context가
  줄었다. 작성자도 "필요할 때 읽기"를 문서로 설계해 두었지만 만들지 않았다.
- **스킬마다 권한을 묻는 것.** hcx-adk는 스킬을 쓸 때마다 물었고, 그래서 모든 예제가 그것을 껐다. 지침을
  읽는 일은 묻지 않는다. 막을 곳은 도구가 실행되는 자리다. OpenBot의 말로는 "방화벽은 글이 아니라 도구
  호출에 있다".
- **모델이 헤매는 곳.** ADK에서 모델은 없는 파일을 되풀이해 찾았고(같은 run에서 두 번째로 못 찾으면 그만두게
  했다), 스킬을 읽은 뒤 빈 응답으로 차례를 끝냈다("스킬을 읽는 것으로 차례가 끝나지 않는다"는 문장을 넣었다).
  OpenBot은 없는 스킬을 부르면 run 전체가 끝났다가, 오류를 도구 결과로 돌려주게 고쳤다.
- **스크립트.** ADK는 스크립트를 실행하는데, 한때 자유 형식의 명령을 받았다가 "프롬프트 주입에 넘어간 모델이
  아무 명령이나 실행할 수 있는 구멍"이라며 2.14에서 뺐다. 실행을 넣는다면 인자를 구조로 받고, 격리된
  실행기에서만 한다.
- **스킬이 켜는 도구.** ADK에서 스킬이 "켜져 있다"는 것은 스킬이 이름을 댄 추가 도구가 보인다는 뜻뿐이다.
  대화 도중에 도구 목록이 바뀌고, 이름을 잘못 적으면 조용히 무시된다. StoneTread는 넣지 않는다. 그러면
  "켜져 있다"는 상태도 필요 없다.
- **이름 하나에 기능 둘.** OpenBot의 "스킬"은 저장소, API, 편집 화면, 전달 경로가 각각 둘이고, 합칠지는
  정하지 않았다고 적혀 있다. StoneTread는 하나로 둔다. 사람이 스킬을 직접 고르는 것(`/이름`)은 같은 스킬을
  읽는 또 하나의 길이다.
- **화면이 지침을 대화에 끼워 넣는 것.** OpenBot은 고른 스킬의 지침을 브라우저가 system 메시지로 대화에
  넣었다가 여러 곳에서 깨졌고(대화 중간의 system 메시지를 거절하는 모델, 그것을 버리는 실행기, 옛 글이
  남는 thread), 서버가 run마다 지침에 넣는 것으로 바꿨다. StoneTread도 스킬의 글을 thread에 메시지로
  저장하지 않는다. thread는 여러 agent가 함께 읽으므로 더 그렇다.

## 한눈에

```text
 AgentResolver (app) returns, for each run:

   Agent { instructions, model, tools, skills, toolsets }
                                         |          |
        +--------------------------------+          +-----------------------+
        v                                                                   v
  skills: a short list goes into the instructions                toolsets: their tools are added
          (name + description, ~100 tokens each)                  to the agent's tools, named
          the body is read with a tool when needed                toolset__tool

 model request =  instructions + skill list  |  tools + toolset tools  |  messages
```

둘 다 agent를 조립할 때 붙는다. Agent Navigator에서는 `AgentResolver`가 Agent의 기본 스킬에 인스턴스가
더한 스킬을 합치고, 인스턴스에 연결된 커넥터(외부 계정)마다 `McpToolset`을 하나 만들어 붙인다.

## 스킬

### 스킬이란

일하는 방법을 적은 Markdown이다. 도구가 "무엇을 할 수 있는가"라면 스킬은 "언제 어떻게 하는가"다. 형식은
Agent Skills 규격(agentskills.io)을 따른다. ADK와 OpenBot의 배운 스킬이 같은 형식이다.

```text
meeting-notes/
  SKILL.md          required: frontmatter (name, description) + instructions
  references/       optional: documents read on demand
  assets/           optional: templates, data
  scripts/          optional: code (StoneTread does not run it)
```

읽을 때 확인하는 것이다. 맞지 않으면 일부만 받지 않고 그 스킬 전체를 거절한다.

- `name`은 소문자, 숫자, 하이픈으로 64자까지이고 디렉터리 이름과 같다. `description`은 비어 있지 않고
  1,024자까지다. 본문도 비어 있지 않아야 한다: 머리말만 있는 `SKILL.md`는 받지 않는다("skill `x` needs a body").
  코드로 만든 스킬도 본문이 비었거나 공백뿐이고 `.loader(..)`가 없으면 `Agent::build()`가 거절한다.
- 머리말의 모르는 열쇠는 받아 둔다(`front_matter()`로 머리말 전체를 읽는다). 다른 실행기용으로 쓴 스킬도 읽을 수
  있어야 한다. `allowed-tools`,
  `license`, `compatibility`는 읽어 두기만 하고 쓰지 않는다. 호출을 물을지, 거절할지는 코드인 gate(도구의,
  toolset의, 앱의)가 정하고, 스킬과 지침은 그것을 바꾸지 못한다(R3).
- 본문과 파일마다 크기 한도가 있다(본문과 파일 하나마다 256KiB, hcx-adk의 값). 규격은 본문 5,000 토큰, 500줄
  아래를 권한다.
- 딸린 파일은 UTF-8로 읽히는 글 파일만 목록에 든다. `scripts/`의 파일도 글이면 목록에 들지만 실행하지 않는다.
- `Skill::from_dir`은 로컬 디렉터리를 `std::fs`로 읽는다. `stonetread-core`가 하는 파일 읽기는 이것 하나다.
  규칙에 맞지 않으면 어느 규칙인지를 말하며 그 스킬 전체를 받지 않는다(`INVALID_ARGUMENT`).
- **지문**은 본문, 그리고 경로 순서대로 파일마다 경로, NUL, 글, NUL을 이어 그 위에 낸 SHA-256을 소문자 16진수로
  쓴 것이다. `.loader(..)`로 만든 스킬의 지문은 그것이 가져온 본문의 지문이고, 아직 가져오지 않았으면 agent 스냅숏에 지문이
  없다.
- 디렉터리에서 읽을 때 symlink를 따라가지 않고, 파일이 그 스킬의 디렉터리 안에 있는지 확인한다. hcx-adk의
  확인을 딸린 파일에도 적용한다.
- 한 agent에 같은 이름의 스킬이 둘이면 오류다. 기본 스킬과 인스턴스의 스킬이 겹칠 때 어느 것을 쓸지는
  앱이 합치면서 정한다.

### 필요할 때 읽는다

```text
 instructions (sent on every model call)       thread (only when the model needs it)

 +--------------------------------------+
 | ... the agent's instructions ...     |      assistant: read_skill("meeting-notes")
 | Available skills:                    |      tool:      the skill's body
 |  - meeting-notes: how to write up    | -->             + the list of its text files
 |    a meeting, use after a meeting    |                 + the version that was read
 |  - release: how to ship a release    |
 +--------------------------------------+      assistant: read_skill_file("meeting-notes",
                                                                 "references/format.md")
                                               tool:      the file's text
```

- **목록만 지침에 싣는다.** 스킬마다 이름과 설명이고, 지침의 끝에 이름순으로 붙는다. 스킬이 스무 개여도
  지침은 2,000 토큰쯤만 는다. 순서가 같으니 지침이 run마다 같다. 목록은 그 agent의 지침일 뿐 thread에
  저장되지 않으므로, 같은 thread의 다른 agent는 보지 않는다.
- **본문은 도구로 읽는다.** `read_skill(name)`이 JSON 객체 `{"name", "body", "files", "fingerprint"}`를
  돌려준다. 본문, 읽을 수 있는 글 파일의 목록, 읽은 판의 지문이다. `name`은 그 agent가 가진 스킬 이름만
  받는다. `.loader(..)`로 만든 스킬에는 딸린 파일이 없어서 `files`가 비어 있다.
- **딸린 파일도 도구로 읽는다.** `read_skill_file(name, path)`가 글 파일 하나의 글을 그대로 돌려준다. 경로는 스킬을
  읽을 때 만들어 둔 목록에서 찾는다. 모델이 준 경로로 파일시스템을 읽지 않으므로 디렉터리 밖으로 나갈 길이
  없다. 글이 아닌 파일은 목록에 없고 읽을 수 없다. 읽는 크기에 한도가 있다.
- **스크립트는 실행하지 않는다.** 실행하려면 격리된 환경(sandbox)이 필요하고 그것은 이 설계 밖이다. 지침은
  모델에게 그대로 말한다: 스크립트는 실행할 수 없고, 읽어서 그 내용을 직접 따르라.
- **스킬이 없으면 아무것도 없다.** 스킬이 없는 agent에는 목록도 도구 둘도 없다. 그래도 두 도구의 이름은 예약되어
  있어서, 클라이언트 도구나 toolset 도구가 같은 이름을 쓰면 그 agent에 스킬이 있든 없든 그 run은 시작할 때 실패한다.
- **작은 스킬은 미리 실을 수 있다.** 스킬에 `preload`를 주면 본문이 지침에 들어간다. 언제나 지켜야 하는
  짧은 규칙에 쓴다. hcx-adk의 방식이 이것 하나였다. 미리 실은 스킬은 본문이 이미 지침에 있으므로 목록에
  다시 싣지 않는다.
- **사람이 고를 수 있다.** 앱이 run을 시작하면서 스킬의 이름을 주면, 그 스킬의 본문이 그 run의 지침에
  들어간다. 화면의 `/이름` 같은 것이 이것을 쓴다. 그 agent가 가진 스킬만 되고, 메시지는 바뀌지 않는다.
  없는 스킬을 고르면 그 run은 시작할 때 `SKILL_NOT_FOUND`로 실패한다. 고른 스킬이 `.loader(..)`로 만든 것이고 그 본문을
  가져오지 못해도 같다. 스킬의 목록은 agent를 조립해야 나오므로 `run()`을 부를 때에는 확인할 수 없다.
- **읽은 것이 기록이다.** "이 스킬이 켜져 있다"는 상태는 두지 않는다. `read_skill`의 결과가 보통의 도구
  결과로 thread에 저장되고, 거기에 읽은 판의 지문이 있다. 그래서 어느 run이 어느 판을 읽고 답했는지가
  남고, pod가 바뀌어도 다시 읽을 필요가 없다.
- **run 도중에 스킬이 바뀌면.** run이 시작할 때의 목록과 스킬마다의 지문을 agent 스냅숏에 적는다. 본문은
  적지 않는다. 읽을 때 지문이 그것과 다르면, 도구 결과에 `"changed_since_start": true`를 붙여 지금 본문을
  준다.
- **오류는 도구 결과다.** 없는 스킬이나 없는 파일을 부르면 모델이 읽을 문장을 돌려주고 run은 계속된다.
  같은 run에서 두 번째로 못 찾으면(스킬이든 파일이든 합쳐서 센다) "다른 경로를 더 찾지 말고 사람에게
  알리라"고 답한다. 앱의 저장소가 답이 없어 본문을 못 가져와도 같다. 이 수는 run을 돌리는 프로세스의
  메모리에서 센다. 인계받은 pod는 처음부터 센다.
- **지침에 넣는 말은 짧다.** 넷이다. 스킬이 맞아 보이면 먼저 읽는다. agent의 지침이 스킬의 내용보다 앞선다.
  스킬을 읽는 것으로 차례가 끝나지 않으니 읽은 대로 일을 계속한다. 스크립트는 실행할 수 없다.
- **스킬은 권한을 주지 않는다.** 스킬을 읽는 데는 승인이 없다. 스킬에 도구 이름을 적어도 그 도구가 생기지
  않고, 승인을 건너뛰게 하지도 못한다. 스킬이 도구를 켜는 것(ADK의 `adk_additional_tools`)도 넣지 않는다.
- **압축.** 긴 대화의 앞부분이 압축되면 거기서 읽은 스킬 본문도 요약에 묻힌다. 압축 요약에 "읽어 둔 스킬"의
  이름을 남기고, 모델이 필요하면 다시 읽는다. ADK는 이 경우를 다루지 않는다.

### 쓰는 모양

**Rust**

```rust
let agent = Agent::builder("assistant")
    .model("qwen3.7-plus")
    .skill(Skill::from_dir("skills/meeting-notes")?)              // SKILL.md와 딸린 파일을 읽고 확인한다
    .skill(Skill::builder("tone").description("답하는 말투").body("존댓말로 짧게 답한다.").build().preload())   // 지침에 미리 싣는다
    .skill(Skill::builder("release").description("릴리스를 내는 방법").loader(move || {   // 본문은 읽을 때 가져온다
        let db = db.clone();
        async move { db.skill_body("release").await }
    }).build())
    .build()?;

// 사람이 스킬을 골랐을 때. 그 run의 지침에 본문이 든다.
runtime.run(RunRequest::new(&thread, "assistant").skill("meeting-notes")).await?;
```

**Python**

```python
agent = Agent(
    "assistant",
    model="qwen3.7-plus",
    skills=[
        Skill.from_dir("skills/meeting-notes"),                     # SKILL.md와 딸린 파일을 읽고 확인한다
        Skill("tone", "답하는 말투", "존댓말로 짧게 답한다.", preload=True),   # 지침에 미리 싣는다
        Skill("release", "릴리스를 내는 방법", load=lambda: db.skill_body("release")),  # 본문은 읽을 때 가져온다
    ],
)

# 사람이 스킬을 골랐을 때. 그 run의 지침에 본문이 든다.
await runtime.run(thread, "assistant", skills=["meeting-notes"])
```

스킬은 `.skill(..)`로 하나씩 붙여도 되고 `.skills([..])`로 한꺼번에 붙여도 된다. 스킬의 이름은
`name()`(Python `.name`)으로 읽는다. 앱이 기본 스킬과 인스턴스의 스킬을 이름으로 합칠 때 쓴다.

Agent Navigator의 `AgentResolver`는 Agent의 기본 스킬과 인스턴스가 더한 스킬을 DB에서 읽어 이 목록을
만든다. 누가 스킬을 더할 수 있는지, 스킬을 고쳤을 때 판을 어떻게 남기는지는 앱의 것이다.

### 넣지 않는 것

| 무엇 | 누가 하는가 | 왜 넣지 않는가 |
| --- | --- | --- |
| 스크립트 실행 | ADK | sandbox가 설계 밖이다. 넣게 되면 인자를 구조로 받고 격리된 실행기에서만 한다 |
| 스킬이 도구를 켜기, 켜고 끄는 상태와 수명 | ADK | 대화 도중에 도구 목록이 바뀐다. ADK에서도 실험 기능이고 기본은 꺼져 있다 |
| 원격 registry에서 스킬 찾기 | ADK | 모델이 고른 원격 스킬이 검토 없이 들어온다. 앱의 저장소에서 가져오는 것은 `.loader(..)`로 만든 스킬로 된다 |
| agent가 스킬을 쓰거나 대화에서 배우기 | OpenBot | 믿을 수 없는 글이 다음 run의 지침이 되는 길이다. 넣게 되면 사람이 전문을 보고 확인하는 단계를 둔다 |
| 스킬로 그 run의 도구를 고르기 | OpenBot | 스킬에 뜻이 하나 더 생기고 run마다 모델 호출이 하나 더 든다. 도구를 줄이는 것은 따로 다룬다 |
| 스킬을 쓸 때마다 권한 묻기 | hcx-adk | 쓰이지 않았다. 막을 곳은 도구 호출이다 |

## toolset

### hcx-adk의 커넥터와 견주면

hcx-adk는 이것을 커넥터라고 불렀다. StoneTread에서 같은 자리에 있는 것이 toolset이다.

| | hcx-adk가 한 것 | StoneTread |
| --- | --- | --- |
| 모양 | `Connector` trait과 MCP 구현(`rmcp`, Streamable HTTP) | 같은 모양을 trait `Toolset`과 MCP 구현 `McpToolset`으로 둔다. MCP는 2026-07-28 판으로 먼저 붙고, 그 판을 말하지 않는 서버에는 2025년 판으로 붙는다 |
| 계정과 인증 정보 | 앱이 주는 resolver 둘: 어느 계정인지, 그 계정의 secret | 가져온다. 프레임워크는 secret을 저장하지 않는다 |
| 도구의 범위 | 읽기 전용만, 앱이 이름을 적어 고른 도구만 | 쓰는 도구도 된다. 대신 기본으로 승인을 받는다 |
| 권한 | 도구, 스킬, 커넥터마다의 정책(묻기, 허용, 거절)과 저장되는 허락 | 정책 타입은 두지 않는다. 승인과 기억한 승인은 [권한](permissions.md)에 있고, 어느 것도 스킬에 묶이지 않는다. 스킬에는 따로 된 승인이 없다 |
| schema | run에서 발견한 서버와 도구 schema를 고정하고 호출 직전에 다시 확인한다 | 가져온다. run의 agent 스냅숏에 고정한다 |

### toolset이란

밖에 있는 도구 서버에서 오는 도구의 묶음이다. 그 서버의 도구가 agent의 도구가 된다. 프레임워크가 하는 일은
다섯이고 그것뿐이다: 도구 목록을 읽고, run 동안 고정하고, 호출마다 gate를 지나게 하고, 보내고, 실패를
다룬다. 프레임워크가 주는 구현은 MCP(Model Context Protocol) 하나(`McpToolset`)이고, 다른 것을 붙일 수 있게
trait(`Toolset`)을 둔다.

### `Toolset` trait

`McpToolset`(8단계)과 `ScriptedToolset`(7단계)이 구현한다. 8단계에서 `rmcp`에 붙여 보았고 메서드는 그대로다.
`Arc<T>`도 `Toolset`이므로 `Arc<dyn Toolset>`을 그대로 붙일 수 있다. agent는 toolset을 값으로나 `Arc`로 쥔다.

| 메서드 | 하는 일 |
| --- | --- |
| `name()` | toolset의 이름. 모델에게는 `{name}__{tool}`로 보인다. 글자, 숫자, `_`, `-`로 쓰고 첫 글자는 영문자나 `_`이며, `__`를 담지 않고, `_`로 끝나지 않고, 61자까지다 |
| `account()`, `account_owner()` | 그 toolset이 쓰는 계정의 이름표와 그 주인. 없어도 된다. 이름표는 gate를 지날 때 tool call에 적히고, 질문에 실리고, 승인된 호출이 실행되기 직전에 다시 견준다 |
| `list_tools(run_start)` | run을 위해 agent를 조립할 때 도구 목록을 읽는다. 돌려주는 것: 앱이 고른 것으로 좁힌 도구들(이름, 설명, 입력 schema, 서버가 붙인 표시, `idempotent`인지), 서버와 맺은 MCP 판, 서버가 답하지 않아 이 프로세스가 마지막으로 읽은 목록을 쓴 것인지. 목록을 아무것도 얻지 못하면 오류이고, 그 run은 그 toolset 없이 시작하며 agent 스냅숏에 그렇게 적는다 |
| `gate(tool, cx)` | toolset의 gate. 주지 않으면 모든 호출에 "Run {toolset}__{tool}?"이라는 글로 승인을 묻는다. 다른 글을 원하는 앱은 `.gate(f)`를 준다 |
| `call(call, cx)` | 호출 하나를 보낸다. 앱에게 인증 정보를 묻는 것, 401 뒤에 한 번 더 하는 것, 호출마다의 시간 한도, 이전 판의 세션을 다시 여는 것이 모두 이 안에서 일어난다 |

호출의 결과는 글(구조가 있는 결과는 JSON, 크기 한도에서 자르고 잘랐다고 적은 것)과, 서버가 실패를 알렸는지(`is_error`)다.
서버가 실패를 알리면 그 호출은 `failed`이고, 그 글이 결과로 모델에게 간다. 결과가 없는 호출은 넷 가운데 하나다.

| 결과 없는 호출 | 뜻 | 규칙 |
| --- | --- | --- |
| 보내지 못했다 | 호출은 일어나지 않았다 | `TOOLSET_UNAVAILABLE` |
| 인증 정보를 받지 않았다 | 앱에게 한 번 더 물은 뒤에도 거절됐다(401). 또는 서버가 계정에 권한이 없다고 했다(403) | `TOOLSET_UNAUTHORIZED` |
| 도구가 없다 | 서버가 그 도구가 없다고 했다 | `TOOLSET_TOOL_CHANGED` |
| 결과를 모른다 | 보냈는데 시간 안에 답이 없거나 보낸 뒤에 연결이 끊겼다 | 호출은 `unknown`이 된다 |

toolset의 이름은 글자, 숫자, `_`, `-`로 쓰고 첫 글자는 영문자나 `_`이며, `__`를 담지 않고, `_`로 끝나지 않고, 61자까지다. `McpToolset::build()`와 `Agent::build()`가 같은
규칙으로 본다(core의 `check_toolset_name`). 맞지 않으면 `INVALID_ARGUMENT`다. `TOOL_NAME_CONFLICT`와 예약된
이름은 도구 목록을 알게 되는 run의 시작에서 엔진이 본다.

실패의 글(`message()`)은 모델과 사람이 읽는다. 그래서 서버의 주소, 헤더, 인증 정보를 담지 않는다. 자세한 것은
로그에 남기고, 로그에도 인증 정보는 남기지 않는다.

Agent Navigator에서 커넥터는 설치한 인스턴스에 연결된 외부 서비스 계정이고, 그 계정은 인스턴스 소유자
본인의 것이다. 앱은 `AgentResolver`에서 커넥터 하나로 `McpToolset` 하나를 만든다. 그래서 두 가지가
중요하다. 다른 사람이 시킨 일에 소유자의 계정이 쓰일 수 있다. 그리고 밖에서 일어나는 일은 되돌릴 수 없다.

### 도구 호출 하나가 지나가는 길

```text
 model            engine                          app                     MCP server
   |                 |                              |                          |
   | notion__search  |                              |                          |
   |---------------->| 1. gate: approval by default |                          |
   |                 |---- question --------------->| a person approves        |
   |                 |<--- answer ------------------|                          |
   |                 | 2. credentials(cx) --------->| token of the account     |
   |                 |<--- bearer token ------------| for this agent           |
   |                 | 3. tools/call  (one HTTP request, no session) --------->|
   |                 |<------------- content, structuredContent, isError ------|
   |<-- tool result -| 4. stored as a tool message                             |
```

그림은 2026-07-28 판의 서버다. 이전 판의 서버는 세션 id를 줄 수 있다([MCP에서 쓰는 것](#mcp에서-쓰는-것)).

### 규칙

- **이름.** 모델이 보는 이름은 `toolset이름__도구이름`이다(`notion__search`). 모델이 받을 수 있는 도구 이름은 규칙이
  하나다: 1~64자의 `A-Z`, `a-z`, `0-9`, `_`, `-`이고 첫 글자는 영문자나 `_`다. 모델의 API가 그 밖의 이름을 받지 않고,
  그런 도구 하나가 그 agent의 모든 요청을 실패시키기 때문이다. toolset 도구에는 전체 이름에 이 규칙이 걸린다. 앱의
  도구와 클라이언트 도구도 같고, 맞지 않으면 그 이름을 보는 자리에서 `INVALID_ARGUMENT`다. toolset의 이름은
  글자, 숫자, `_`, `-`로 쓰고 첫 글자는 영문자나 `_`이며, `__`를 담지 않고, `_`로 끝나지 않고, 61자까지다(한 글자 도구 이름도 64자 안에 들게). 모델이 부른 이름을 처음 나오는 `__`에서
  갈라 toolset과 도구를 찾으므로, 어디서 가를지가 하나로 정해져야 한다. 저장소는 모델이 쓴 호출의 이름을 그대로
  128자까지 담는다(컬럼의 한계). toolset 도구의 전체 이름이 서버 도구나 클라이언트 도구의 이름과 같으면 그
  run은 시작할 때 `TOOL_NAME_CONFLICT`로 실패한다.
- **도구 목록은 run이 시작할 때 정해진다.** agent를 조립할 때 서버의 `tools/list`를 읽는다. 2026-07-28 판의
  서버가 알려 주는 유효 시간(`ttlMs`) 동안은 다시 묻지 않고, 계정마다 다른 목록(`cacheScope: private`)은
  계정마다 따로 둔다. 유효 시간이 0이면(`ttlMs: 0`) 규격대로 run이 시작할 때마다, 그리고 승인된 호출을 다시 볼
  때마다 목록을 새로 읽는다. 알림 값을 채우지 않은 `rmcp` 서버가 0을 보내므로, 그런 서버에는 run마다 `tools/list`가
  하나 더 든다. 유효 시간을 알려 주지 않는 서버의 목록은 기본 5분 동안 두고(toolset마다
  `.tool_list_ttl(d)`, Python `tool_list_ttl=`), 언제나 계정마다 따로 둔다. "계정마다"는 서버 주소, 고정 헤더,
  계정의 이름표, 인증 정보의 지문으로 가른다는 뜻이다. 그래서 목록에는 "인증 정보마다"이고, 마지막으로 읽은
  목록도 그렇다. 지문은 메모리에만 있고 저장하거나 로그에 남기지 않는다. 토큰이 다르면 목록을 나누지 않는다. 다만
  서버가 공개라고 표시한 목록은 유효한 동안 그 서버(주소와 고정 헤더)를 쓰는 모두가 나눈다. 목록과 클라이언트는 프로세스에 하나 있는 캐시에
  두고, 같은 서버, 계정, 인증 정보로 만든 `McpToolset`이 모두 나눠 쓴다. 그래서 한 시간마다 바뀌는 토큰이면 한
  시간마다 새로 붙고 목록을 새로 읽는다. 클라이언트의 이름과 판(`.client_info`)도 클라이언트와 목록을 가르는 열쇠에
  든다. 목록에는 toolset이 내놓는 것만 남기므로(`.tools([..])`에 적었고 서버가 대는 것, 적지 않았으면 앞의 64개)
  목록은 그 고름으로도 가른다: 고른 도구가 다른 두 toolset은 캐시한 목록을 나누지 않는다. 클라이언트와 세션은 그래도
  나눈다. 유효한 목록은 1000개까지 두고 가장 오래 전에 읽은 것부터 버린다. 마지막으로 읽은 목록도 1000개까지 두고
  가장 오래 쓰지 않은 것부터 버리며, 하루가 지난 것은 버린다. 서버가 목록을 여러 쪽으로 주면 끝까지 따라가 읽는다(`nextCursor`, 100쪽까지).
  유효 시간은 쪽마다의 것 가운데 가장 짧은 것이다. 한 쪽이라도 읽지 못하거나 100쪽에서 끝나지 않으면 목록을 읽지
  못한 것이다. 일부만 읽은 목록은 쓰지 않는다. run의 agent 스냅숏에 그 도구들의
  이름과 schema, 그리고 서버와 맺은 MCP 판을 적는다. run 도중에 서버의 도구가 바뀌어도 그 run은 시작할 때의
  것을 쓰고, 없어진 도구를 부르면 그 호출이 오류가 된다(`TOOLSET_TOOL_CHANGED`). 바뀐 schema를 조용히 쓰지
  않는다. `TOOLSET_TOOL_CHANGED`가 나는 때는 둘이다: 호출 도중에 서버가 그 도구가 없다고 할 때, 그리고 승인된
  호출을 실행 직전에 다시 볼 때 입력 schema가 물은 run의 스냅숏과 다를 때다.
- **고른 도구만.** 앱이 쓸 도구의 이름을 적으면 그것만 모델에 보인다. `.tools([])`는 아무것도 내놓지 않는다.
  목록을 읽을 때마다 경고 하나가 `.tools([..])`와 `.idempotent([..])`에 적었는데 서버에 없는 이름을 댄다.
  적지 않으면 서버가 주는 전부이고, 64개까지다. 서버가 그보다 많이 주면 서버가 준 차례로 앞의 64개를 쓰고, 서버가
  준 수를 경고로 로그에 남긴다. 목록(`ToolsetListing`)과 agent 스냅숏에는 잘렸다는 표시가 없다. 도구 schema는 모든
  모델 요청에 실리므로 수십 개면 context를 많이 쓴다.
- **목록이 run에 넣을 수 있는 것.** 엔진은 목록을 읽을 때 도구를 하나씩 보고, 맞지 않는 도구는 빼고 toolset,
  도구, 까닭을 대는 경고 하나를 남긴다: 전체 이름이 위의 규칙에 맞지 않을 때, 입력 schema가 object schema
  (`"type": "object"`)가 아닐 때, 32단계보다 깊을 때, JSON으로 64 KiB보다 클 때다. 16 KiB보다 긴 설명은 글자의
  경계에서 자르고 " [Cut: the description was {n} bytes.]"로 끝낸다. 목록 하나는 도구 1000개, 도구 정의
  8 MiB(JSON으로), 100쪽까지 읽는다. 넘으면 그 목록은 읽지 못한 것이다: 보내지 못한 것이고, 마지막 목록을 쓰지 않는다. 앞의 64개로 자른 것과 뺀 도구는 로그에만 보인다.
  agent 스냅숏의 한계([저장부](storage.md#값의-한계))는 마지막 방어선으로 남는다.
- **인증 정보는 앱이 호출마다 준다.** 앱의 resolver가 "이 agent, 이 사람이 시킨 일"에 쓸 토큰을 돌려준다.
  프레임워크는 토큰을 저장하지 않는다. agent 스냅숏에도, 이벤트에도, 로그에도 없다. 계정을 연결하는
  화면과 OAuth 흐름, 토큰의 저장과 갱신은 앱의 것이다.
  - **resolver가 받는 것**은 `CredentialRequest`다: agent(`agent()`), 시킨 사람(`requested_by()`. 시킨 사람이 없는
    run이면 없다), 무엇에 쓰는지(`purpose()`: 목록을 읽는 `ListTools`이거나 도구 하나를 부르는 `Call { tool }`.
    `tool`은 toolset의 이름을 붙이지 않은 서버의 도구 이름이다), 그리고 바로 앞에 준 토큰을 서버가 받지 않아 다시
    묻는 것인지(`refused()`). 목록을 읽을 때도 호출할 때도 묻는다.
  - **resolver가 돌려주는 것**은 `Result<Option<String>, ToolError>`다. `Some(token)`은 bearer 토큰으로 싣고,
    `None`이면 토큰 없이 보낸다. 오류면 그 호출은 보내지 못한 것(`TOOLSET_UNAVAILABLE`)이고 오류의 글을 모델이
    읽는다. resolver를 한 번 부르는 데에도 `.timeout(d)`가 걸리고, 넘으면 그 목록 읽기나 호출은 보내지 못한
    것이다("the application did not give credentials in time").
  - **`.credentials(f)`에는 `.account(label)`이 있어야 한다.** 없으면 `build()`가 `INVALID_ARGUMENT`이고, 글이
    까닭을 말한다: 이름표는 호출이 누구의 계정으로 도는지를 말하고, 승인된 호출이나 결과를 모르는 호출을 다시
    실행하기 전에 견주는 것이 그것이다. 고정 헤더만 쓰는 toolset에는 이름표가 없어도 된다.
  - **401이면** resolver를 `refused()`가 참인 채 한 번 더 부르고, 다른 토큰이 오면 한 번 더 보낸다. 같은 토큰이
    오거나 또 401이면 그 호출은 오류가 된다(`TOOLSET_UNAUTHORIZED`). **403이면** 서버가 계정을 알아보고 권한이
    없다고 한 것이므로 다시 묻지 않고 `TOOLSET_UNAUTHORIZED`다.
- **고정 헤더.** `.header(name, value)`(Python `headers={..}`)는 요청마다 실어 보내는 고정된 헤더다. 비밀이
  아닌 값만 쓴다. GitHub의 호스팅 서버는 도구 묶음과 읽기 전용 여부를 이렇게 고른다(`X-MCP-Toolsets`,
  `X-MCP-Readonly`). 비밀은 여기에 넣지 않고 `.credentials(f)`로 받는다. 그래서 `build()`는 `Authorization`,
  `Proxy-Authorization`, `Cookie`, 그리고 전송이 쓰는 헤더(`Accept`, `Content-Type`, `Content-Length`, `Host`,
  `Last-Event-ID`, `Mcp-`로 시작하는 것)를 받지 않는다(`INVALID_ARGUMENT`). toolset 이름의 규칙(위의 "이름")에
  맞지 않는 이름과 http나 https가 아닌 주소도 받지 않는다.
- **`.timeout(d)`가 묶는 것.** 인증 정보 함수를 한 번 부르는 것, 붙는 일 전체(두 번 시도하는 것을 합쳐),
  목록의 한 쪽, 호출 하나다. 기본은 30초이고 `.timeout(Duration::ZERO)`는 `build()`가 받지 않는다(`INVALID_ARGUMENT`).
  붙기가 실패하면 그 실패를 2초 동안 기억해서, 그 뒤에 줄 서 있던 부름들은 차례로 다시 붙지 않고 같은 실패를
  받는다. run의 중지는 인증 정보를 받는 동안과 붙는 동안에도 보고(그 호출은 보내지 못한 것이 된다), 요청을 `rmcp`에
  넘기기 바로 앞에서 한 번 더 본다.
- **기본은 승인이다.** toolset 도구의 호출은 모두 승인 질문을 거친다. 도구를 여는 것은 앱이 toolset에 주는
  gate(`.gate(f)`)뿐이다("이 toolset의 `search`는 묻지 않는다"). 그 gate는 거절할 수도 있고(`Gate::deny`),
  기억하게 내놓을 수도 있다(`Gate::approval(..).remember(key)`). 쓰는 도구들이 키 하나를 나눠 쓰면 한 번
  "계속"이라고 답한 것이 그 도구들을 덮는다. Runtime에 주는 앱의 gate는 그 뒤에 보고, 조이기만 한다
  ([권한](permissions.md)). 서버가 도구에 붙인 표시(`readOnlyHint` 같은 것)는 서버가 하는 말이라 믿을 수
  없다. MCP 규격도 신뢰하는 서버가 아니면 믿지 말라고 적었다. 그래서 그 표시는 toolset의 gate 함수가 참고할
  수 있는 값으로만 넘긴다.
- **누가 승인하는가.** `may_answer`가 정한다. 앱이 규칙을 주지 않으면, toolset에 계정의 주인이 적혀 있을 때
  (`.account_owner(..)`, Python `account_owner=`) 그 사람이 답하고, 없으면 run을 시킨 사람이 답하고, 둘 다
  없으면 아무도 답하지 못한다. 앱은 자기 함수로 이 규칙을 바꾼다(`.may_answer(f)`). `receive`와 `answer()`가
  모두 이 확인을 지나고, 안 되면 `ANSWER_NOT_ALLOWED`이고 아무것도 저장하지 않는다. toolset 도구의 질문에는
  `agent`, `requested_by` 옆에 `toolset`(toolset의 이름), `account`(앱이 `McpToolset::account`로 준 계정의
  이름표), `account_owner`(계정의 주인)가 실린다. `snapshot().pending_questions`의 항목에도 같은 필드가 있다.
- **계정은 tool call에 적고 실행 직전에 다시 본다.** gate를 지날 때 계정의 이름표를 tool call에
  적고(`st_tool_calls.account`, gate가 연 호출에도 있다), 승인된 호출이 실행되기 직전에 지금 조립한 toolset의
  이름표와 견준다. 다르면 아무것도 보내지 않고 거절한다(`TOOLSET_ACCOUNT_CHANGED`). 주인이 승인한 뒤에 계정을
  바꿔 붙였을 때 다른 계정에 쓰이는 것을 막는다.
- **실행 직전에 다시 보는 것은 넷이다.** 이 차례로 본다: 도구가 아직 붙어 있는가, 입력 schema가 그 호출을 만든
  run의 스냅숏에 있던 것과 같은가, 계정이 같은가, 지금 거절하는 gate가 없는가. 도구는 이름과 입력 schema만
  견준다. 설명, 제목, 출력 schema, 표시는 견주지 않는다: 질문은 이름과 저장된 인자를 보여 주고, 표시는 믿지 않는다. 도구가 없거나 schema가 바뀌었으면 호출을
  보내지 않는다(`TOOLSET_TOOL_CHANGED`). 승인한 날과 실행하는 날 사이에 서버가 도구를 바꿔도 저장된 인자를 그대로
  보내지 않는다. 이어 가는 run이 그 toolset의 목록을 읽지 못했으면 볼 수가 없으므로 `TOOLSET_UNAVAILABLE`이다
  ([실행부](runtime.md#실행-직전에-다시-본다)).
- **보내지 못한 호출은 일어나지 않은 것이다.** 연결이 안 되어 호출을 아예 보내지 못했으면 그 결과는 오류
  `TOOLSET_UNAVAILABLE`이다. 모델이 그것을 보고, run은 계속된다. 무엇을 보내지 못한 것으로, 무엇을 결과를 모르는
  것으로 치는지는 [실패를 가르는 법](#실패를-가르는-법)에 있다.
- **보낸 뒤에 결과를 모르면 멋대로 다시 부르지 않는다.** 보냈는데 `.timeout(d)` 안에 답이 없거나, 보낸 뒤에
  연결이 끊기면 그 호출은 결과를 알 수 없다(`unknown`). 다른 도구와 같은 규칙이다([결정 D](decisions.md),
  [실행부](runtime.md)). 앱이 다시 불러도 된다고 표시한 도구(`idempotent`)는 한 번 다시 부르고, 그것도
  결과를 모르면 "결과를 알 수 없다"를 모델에게 준다. 그 밖에는 호출이 어떻게 허용됐는지(`allowed_by`)가
  정한다. 사람이 허용한 호출(`approval`, `grant`)이면 사람에게 한 번 묻는다: 결과를 알 수 없는데 다시
  실행할까(질문의 종류 `retry`). 이 물음에는 기억한 승인을 쓰지 않는다. toolset 도구는 기본이 승인이므로 대개
  이 경우다. gate가 연 호출이면 "결과를 알 수 없다"를 모델에게 준다. 다시 실행은 한 번뿐이다
  (`st_tool_calls.retries`). 끊긴 응답은 이어 받지 않는다. 2026-07-28
  판에서는 그것이 규격의 일부이고, 이전 판의 이어 받을 수 있는 스트림도 쓰지 않는다.
- **서버가 답이 없어도 run은 시작한다.** 이것은 호출과 따로 된 경우다. agent를 조립할 때 서버가 답하지 않으면
  (연결 오류, 붙는 시간 한도, 429, 5xx) 그 인증 정보로 마지막으로 읽은 목록을 쓴다. 서버가 거절했거나(두 번 물은
  뒤의 401, 403) 앱의 인증 정보 함수가 실패했거나 아무것도 주지 않았으면 쓰지 않는다: 그 목록 읽기는 마지막 목록이
  없을 때처럼 실패한다. 마지막 목록은 인증 정보끼리 나누지 않는다. 공개 목록을 캐시에서 받았으면 그것이 그 인증
  정보의 마지막 목록이다. 쓸 목록이 없으면 그 toolset 없이 run을 시작하고, 그 사실을 agent 스냅숏에 적는다. toolset 하나가 죽었다고 다른 일까지 못 하게 되지 않는다. "마지막으로 읽은 목록"은 pod 하나의
  메모리다. 그래서 서버가 죽어 있을 때 run이 그 toolset을 얻는지는 어느 pod가 시작하느냐에 달릴 수 있다. 그렇게
  두기로 했다.
- **결과의 모양.** 글은 그대로, 구조가 있는 결과(`structuredContent`)는 JSON으로 도구 결과에 넣는다. 글 하나가
  이미 같은 JSON이면 두 번 싣지 않는다(규격이 서버에게 둘 다 보내라고 한다). 글로 된 resource는 주소와 함께, 링크는
  주소로 싣는다. 서버가 실패를 알리면(`isError`) 그 내용을 모델에게 주고 호출은 `failed`다. 그림과 소리와 이진
  자료는 첫 구현에서 싣지 않고 몇 개가 "빠졌다"고 적는다. 결과는 64 KiB까지이고, 넘으면 UTF-8 글자의 경계에서
  자르고 모두 몇 바이트 가운데 앞의 몇 바이트를 보였는지 적는다.
- **연결과 로그.** HTTPS는 시스템의 CA 인증서를 쓴다. 그것이 없어 TLS를 세우지 못하면(작은 Linux 이미지) `https://`
  서버는 보내지 못한 것이 되고, 글이 까닭과 고치는 법을 말한다: "TLS could not be set up, so https:// tool servers
  cannot be reached: the system's CA certificates could not be loaded; install them (for example the ca-certificates
  package of the image)". 그 로그는 `error`로 한 번만 남는다. `http://` 서버는 그대로 된다. HTTP 클라이언트를 아예
  만들 수 없으면 모든 서버가 "the HTTP client for tool servers could not be set up; see the log"이다. 아래도 모두
  보내지 못한 것이고, 어느 글도 토큰이나 주소를 담지 않는다.
  - 헤더에 실을 수 없는 토큰: "the credentials the application gave cannot be sent as a header".
  - 넘겨주기(redirect). 같은 origin의 307과 308은 10번까지 따라간다. 다른 origin으로는 "the tool server redirected
    to another origin with HTTP {status}; use the final address", POST를 GET으로 바꾸는 같은 origin의 301, 302,
    303은 "the tool server redirected to the same origin with HTTP {status}; use the final address", 10번을 넘으면
    "the tool server redirected too many times", `Location`이 없는 3xx는 "the tool server answered with a redirect
    (HTTP {status}) that is not followed; use the final address"다.
  - 로그의 target은 `stonetread_mcp`이고, 실패는 `debug`에서 자세히 남는다.
- **클라이언트의 이름.** 붙을 때 서버에 주는 이름과 판(MCP `clientInfo`)은 `.client_info(name, version)`으로 준다.
  주지 않으면 `mcp-client`와 `0`이다: 앱이 밝히지 않는 한, 남의 서버는 앱이 어느 프레임워크 위에 있는지 모른다. 빈
  이름은 `build()`가 받지 않는다(`INVALID_ARGUMENT`).
- **pod가 바뀌어도 같다.** 세션에 관한 것은 아무것도 저장하거나 pod끼리 나누지 않으므로, 어느 pod든 같은
  요청을 보낼 수 있다. 인계받은 pod는 agent 스냅숏의 도구 목록을 쓰고, toolset은 다시 조립해 인증 정보만
  새로 받는다. 이전 판의 서버면 자기 세션을 연다.

### MCP에서 쓰는 것

MCP는 2026-07-28 판에서 크게 바뀌었다. 연결을 여는 절차(`initialize`)와 세션이 없어지고, 요청마다 판과
클라이언트가 할 수 있는 것을 싣는다. 여러 pod가 돌리고 인계하는 이 설계에 잘 맞는다. 그 판을 아직 말하지
않는 서버도 받는다(결정 R2).

- **판.** toolset은 2026-07-28 판으로 먼저 붙고, 서버가 그 판을 말하지 않으면 2025년 판(2025-11-25와 그
  앞의 Streamable HTTP 판)으로 붙는다. 받는 판은 2026-07-28, 2025-11-25, 2025-06-18, 2025-03-26이다. 서버가 그 밖의
  판을 대면 붙지 않는다. 붙는 데에도 `.timeout(d)`의 시간 한도가 걸린다.
- **세션.** 이전 판의 서버는 세션 id를 줄 수 있다. toolset은 세션을 pod 안에서만 다시 쓰고 저장하지
  않는다. 세션도 도구 목록과 같이 서버 주소, 고정 헤더, 계정의 이름표, 인증 정보의 지문으로 가르므로, 다른
  토큰으로 연 세션을 쓰지 않는다. 서버가 세션이 없어졌다고 하면 새 세션을 열고 요청을 한 번 더 보낸다. 그 요청은 보내지 않은 것으로
  센다. 어떤 호출도 앞의 호출과 세션을 나눈다고 가정하지 않는다. 세션에 호출 사이의 상태를 두는 서버는
  지원하는 범위 밖이다.
- **인계.** 인계받은 pod는 자기 세션을 연다.
- **기록.** agent 스냅숏에 toolset마다 어느 판으로 붙었는지를 적는다.

| | 첫 구현 | 나중 |
| --- | --- | --- |
| 판 | 2026-07-28을 먼저 쓰고, 그 판을 말하지 않는 서버에는 2025년 판(2025-11-25와 그 앞의 Streamable HTTP 판) | 그대로 |
| 전송 | Streamable HTTP. 이전의 HTTP+SSE 전송은 받지 않는다 | 로컬 프로세스(stdio). sandbox가 있어야 한다 |
| 세션 | 2026-07-28 판에는 없다. 이전 판이 주는 세션은 pod 안에서만 다시 쓰고 저장하지 않는다 | 그대로 |
| 기능 | 도구(`tools/list`, `tools/call`) | resources, prompts |
| 서버가 사람에게 묻기 | 받지 않는다. 클라이언트가 할 수 있다고 알리지 않으면 서버는 묻지 못한다 | 기다리는 질문으로 잇는다 (아래) |
| 오래 걸리는 호출 | 시간 한도 안에 끝나는 호출만. 진행 알림이 와도 시간 한도를 늘리지 않는다 | tasks 확장 |
| 취소 | 시간 한도가 지났을 때와 run을 중지했을 때 호출을 취소한다. 2026-07-28 판에서는 응답 스트림을 닫고, 2025년 판에서는 `notifications/cancelled`를 보낸다. 취소한 호출은 결과를 모른다(`unknown`) | 그대로 |
| 목록의 쪽 | `nextCursor`를 끝까지 따른다(100쪽까지) | 그대로 |
| 끊긴 응답 | 이어 받지 않고 `unknown`으로 둔다. 이전 판의 이어 받을 수 있는 스트림도 쓰지 않는다 | 그대로 |
| 도구 목록을 다시 읽는 때 | 서버가 준 유효 시간(`ttlMs`)이 지나면. 0이면 언제나. 알려 주지 않는 서버는 기본 5분(`.tool_list_ttl(d)`), 언제나 계정마다 | 서버의 알림을 구독한다 |
| 인증 | 앱이 준 bearer 토큰을 싣는다 | 그대로 |
| 고정 헤더 | `.header(name, value)`. 비밀이 아닌 값만 | 그대로 |

서버가 사람에게 묻는 것은 나중에 자연스럽게 붙는다. 2026-07-28 판에서 서버는 호출의 결과로 "입력이 더
필요하다"(`input_required`)를 돌려주고, 클라이언트는 입력과 서버가 준 이어 가기 값(`requestState`)을 실어
같은 호출을 다시 보낸다. 서버는 같은 프로세스가 다시 받는다고 가정하지 않는다. 이것은 StoneTread의
기다리는 질문과 같은 모양이다. 질문을 남기고 run을 끝낸 뒤, 답이 오면 어느 pod든 그 호출을 다시 보낸다.

첫 구현은 규격의 취소와 목록의 쪽을 따르고, 진행 알림, tasks 확장, `input_required`, 구독은 따르지 않는다.
클라이언트는 그 기능을 할 수 있다고 알리지 않으므로 서버는 그것을 보내면 안 된다. 그래도 결과 대신
`input_required`가 오면 "이 클라이언트는 그것을 받지 않는다"를 서버가 실패를 알린 결과로 모델에게 준다. task가 시작됐다는
답(`CreateTaskResult`)은 결과를 모르는 호출이다: 서버는 일이 시작됐다고 말했고, 이 클라이언트는 그 결과를 읽지
못한다.

### `rmcp` 위에서

`McpToolset`은 `rmcp` 3.10.0 위에 있다. 8단계에서 두 판의 서버를 프로세스 안에 띄워 확인했다. 설계가 바라는 것
가운데 `rmcp`가 하지 않는 것과 `McpToolset`이 대신 하는 것이다.

| 설계가 바라는 것 | `rmcp` 3.10.0 | `McpToolset`이 하는 것 |
| --- | --- | --- |
| 2026-07-28로 먼저 붙고, 안 되면 2025년 판으로 | 내려가는 mode(`Auto`)가, 서버가 그 판을 모른다고 답하고(-32022) 2025년 판만 댈 때 내려가지 않는다. 판을 알아보는 데 10초를 기다리고, 그 뒤로는 한도가 없다 | `initialize`로 한 번 더 붙는다. 붙는 데에 자기 시간 한도를 건다 |
| 맺은 판을 안다 | `initialize`가 대는 판을 무엇이든 받는다(2024-11-05도) | 받는 넷인지 본다 |
| 호출마다 앱이 주는 토큰 | 토큰을 전송의 설정에 고정한다 | 서버 주소, 고정 헤더, 계정의 이름표, 인증 정보의 지문마다 클라이언트를 하나 둔다. 목록과 세션을 가르는 것과 같은 열쇠다. 새 토큰마다 붙는 일이 한 번 든다(2026-07-28 판은 한 번, 2025년 판은 두 번 오간다). 10분 동안 쓰지 않은 클라이언트는 1분마다 보는 task가 닫는다. 목록의 표에는 한도가 있다(위의 "도구 목록은 run이 시작할 때 정해진다") |
| "보내지 못했다"와 "보낸 뒤에 모른다" | 가르지 않는다 | 오류의 종류, 어느 단계에서 났는지, 연결을 맺기 전에 실패했는지로 가른다([실패를 가르는 법](#실패를-가르는-법)) |
| 끊긴 응답은 이어 받지 않는다 | 이벤트 id가 있는 스트림은 기본으로 이어 받는다(두 판 모두) | 이어 받기를 끈다 |
| 목록의 유효 시간, 서버가 죽었을 때 마지막으로 읽은 목록 | 클라이언트마다 캐시를 두고, 서버가 죽으면 옛 목록을 말없이 준다 | `rmcp`의 캐시를 끄고 프로세스에 하나인 자기 캐시를 쓴다. 옛 목록을 쓸 때는 그렇다고 알린다 |
| 없어진 도구는 `TOOLSET_TOOL_CHANGED` | MCP는 모르는 도구를 인자가 틀린 것과 같은 코드(-32602)로 알린다 | -32602가 오면 목록을 새로 읽어, 그 도구가 없으면 `TOOLSET_TOOL_CHANGED`, 있으면 서버의 오류로 둔다 |
| 401이면 앱에게 한 번 더 묻는다 | 그런 자리가 없다 | 그 클라이언트를 버리고 앱에게 다시 물어, 다른 토큰이면 새 클라이언트로 한 번 더 보낸다 |
| 고정 헤더는 비밀이 아닌 값만 | `Authorization`을 막지 않고, 토큰이 있으면 둘을 보낸다 | `build()`가 받지 않는다 |
| 인계받은 pod가 스냅숏의 schema로 부른다 | 2026-07-28 판에서 인자를 헤더(`Mcp-Param-*`)로도 실어야 하는 도구는, 같은 클라이언트가 목록을 읽은 뒤에야 그 헤더를 싣는다 | 서버가 헤더가 맞지 않는다고 하면(-32020) 목록을 읽고 한 번 더 보낸다. 서버가 아무것도 실행하기 전에 거절한 것이라 안전하다 |
| 결과에 크기 한도를 둔다 | 16 MiB가 넘는 응답을 받지 않는다. 도구는 실행됐는데 결과를 잃는다. 그 아래는 다 읽은 뒤에야 자를 수 있다. 64 KiB가 넘는 3xx와 4xx의 본문은 상태 없이 알린다 | 성공한 답이 16 MiB를 넘으면(JSON이든 SSE 이벤트든) 서버가 실패를 알린 결과로 "실행됐지만 결과가 너무 커서 읽지 못했다"를 준다. 그 아래는 64 KiB로 자른다. 상태 없이 온 64 KiB 한도의 너무 큰 본문은 거절로 보아 보내지 못한 것이다 |
| 도구만 쓴다 | 2025년 판의 세션마다 서버가 먼저 보내는 메시지를 받는 GET을 열어 두고, 끄는 설정이 없다 | 그 GET을 열지 않는다 |

#### 실패를 가르는 법

| 일어난 것 | 무엇이 되는가 |
| --- | --- |
| 연결을 맺지 못했다(연결 거절, DNS, TLS, 닿지 않는 주소). 붙지 못했거나 붙는 데 시간 한도를 넘었다. 이미 닫힌 클라이언트다 | 보내지 못했다(`TOOLSET_UNAVAILABLE`). 도구 호출은 아직 나가지 않았다 |
| 401 | 앱에게 한 번 더 묻고 한 번 더 보낸다. 같은 토큰이 오거나 또 401이면 `TOOLSET_UNAUTHORIZED` |
| 403 | `TOOLSET_UNAUTHORIZED`. 앱에게 다시 묻지 않는다 |
| 429. `Retry-After`가 있는 503 | 보내지 못했다. 서버가 요청을 받지 않았다고 말한 것이다 |
| 그 밖의 4xx. 따라가지 않는 3xx | 보내지 못했다. 서버가 아무것도 실행하기 전에 거절했다. 같은 origin의 307과 308만 10번까지 따라간다 |
| 호출에 온 `Retry-After` 없는 503 | 결과를 모른다(`unknown`). 서버 앞의 프록시는 요청을 넘긴 뒤에도 503으로 답한다 |
| 500, 502, 504 | 결과를 모른다(`unknown`). 프록시가 요청을 넘겼을 수도, 서버가 하다가 실패했을 수도 있다 |
| task가 시작됐다는 답(`CreateTaskResult`) | 결과를 모른다. 서버는 일이 시작됐다고 말했고, 이 클라이언트는 그 결과를 읽지 못한다 |
| `.timeout(d)` 안에 답이 없다. 보낸 뒤에 연결이 끊겼다. 응답 스트림이 결과 전에 닫혔다 | 결과를 모른다 |
| 모르는 도구(-32602이고 새로 읽은 목록에 없다) | `TOOLSET_TOOL_CHANGED` |
| 그 밖의 JSON-RPC 오류(상태 코드가 5xx여도 본문이 JSON-RPC 오류면 이것이다) | 서버가 답했으므로 결과를 안다. 서버가 실패를 알린 결과로 `error {code}: {message}`를 모델이 읽는다 |
| 성공한 답의 결과가 16 MiB를 넘는다(JSON이든 SSE 이벤트든) | 서버가 실패를 알린 결과로 "실행됐지만 결과가 너무 커서 읽지 못했다". 다시 실행해도 읽을 수 없으므로 결과를 모르는 호출로 두지 않는다 |

상태 코드는 본문에 JSON-RPC 오류가 없을 때의 것이다. 성공이 아닌 상태는 언제나 상태로 먼저 가르고, 본문의 크기가
그것을 바꾸지 않는다. 목록을 읽을 때와 붙을 때의 503은 "서버가 답하지 않았다"이다(마지막 목록을 쓸 수 있다).
받아들인 빈틈이 하나 있다: 도전(`WWW-Authenticate`) 없이 64 KiB가 넘는 본문을 단 401이나 403은 두 번째로 묻지 않고
보내지 못한 것이 된다(다음 호출이 어차피 인증 정보를 다시 묻는다). 가를 수 없는 셋은 결과를 모르는 것으로 둔다. `rmcp`의 줄에서
아직 기다리다 시간 한도에 걸린 요청(나가지 않았지만, 늦게 나가지도 않는다), 서버가 같은 때에 닫은 keep-alive
연결, 옛 판의 세션을 다시 여느라 잃은 응답이다.

### 쓰는 모양

**Rust**

```rust
use stonetread::mcp::McpToolset;

let github_tokens = tokens.clone();
let notion = McpToolset::http("notion", "https://mcp.example.com/mcp")
    // 이 agent의 계정으로 붙는다. 토큰은 앱이 갖고 있다.
    .credentials(move |req| {
        let tokens = tokens.clone();
        async move { tokens.bearer_for(req.agent(), "notion").await }
    })
    .account("jiyoung@example.com")                 // 이 toolset이 쓰는 계정의 이름표. 질문에 실린다
    .account_owner(Author::user("jiyoung"))         // 계정의 주인. 승인은 기본으로 이 사람이 한다
    .tools(["search", "fetch", "create_page"])      // 이 셋만 모델에 보인다
    .gate(|tool, _cx| match tool.name() {            // 주지 않으면 모든 호출이 승인을 거친다
        "search" | "fetch" => Gate::Open,
        _ => Gate::approval(format!("Notion에서 {}을 실행할까요?", tool.name()))
            .remember("notion.write"),               // "이 thread에서 계속", "항상"을 고를 수 있다
    })
    .idempotent(["search", "fetch"])                 // 결과를 모를 때 다시 불러도 되는 것
    .timeout(Duration::from_secs(30))
    .build()?;

// 도구 묶음을 헤더로 고르는 서버. 헤더는 비밀이 아니다. 토큰은 credentials로 받는다.
let github = McpToolset::http("github", "https://api.githubcopilot.com/mcp/")
    .credentials(move |req| {
        let tokens = github_tokens.clone();
        async move { tokens.bearer_for(req.agent(), "github").await }
    })
    .account("github:jiyoung")                      // credentials를 주면 이름표가 있어야 한다
    .header("X-MCP-Toolsets", "issues,pull_requests")
    .tool_list_ttl(Duration::from_secs(600))         // 목록의 유효 시간을 알려 주지 않는 서버
    .build()?;

let agent = Agent::builder("assistant").model("qwen3.7-plus").toolset(notion).toolset(github).build()?;
```

**Python**

```python
from stonetread.mcp import McpToolset

async def notion_token(req):
    return await tokens.bearer_for(req.agent, "notion")   # 이 agent의 계정

def notion_gate(tool, ctx):
    if tool.name in ("search", "fetch"):
        return Gate.open()
    return Gate.approval(f"Notion에서 {tool.name}을 실행할까요?", remember="notion.write")

notion = McpToolset(
    "notion", "https://mcp.example.com/mcp",
    credentials=notion_token,
    account="jiyoung@example.com",           # 이 toolset이 쓰는 계정의 이름표. 질문에 실린다
    account_owner="user:jiyoung",            # 계정의 주인. 승인은 기본으로 이 사람이 한다
    tools=["search", "fetch", "create_page"],
    gate=notion_gate,                        # 주지 않으면 모든 호출이 승인을 거친다
    idempotent=["search", "fetch"],
    timeout=30,
)

async def github_token(req):
    return await tokens.bearer_for(req.agent, "github")

github = McpToolset(
    "github", "https://api.githubcopilot.com/mcp/",
    credentials=github_token,
    account="github:jiyoung",                # credentials를 주면 이름표가 있어야 한다
    headers={"X-MCP-Toolsets": "issues,pull_requests"},   # 비밀이 아닌 고정 헤더
    tool_list_ttl=600,
)
agent = Agent("assistant", model="qwen3.7-plus", toolsets=[notion, github])
```

toolset도 `.toolset(..)`로 하나씩 붙여도 되고 `.toolsets([..])`로 한꺼번에 붙여도 된다. 테스트에는 서버
없이 정해 둔 도구와 결과를 내는 `stonetread::testing::ScriptedToolset`이 있다([API](api.md#테스트용)).

## 설계의 다른 부분과 만나는 곳

| 곳 | 생기는 것 |
| --- | --- |
| API | `Skill`(`from_dir`, `builder`, `preload`), agent의 `.skill`과 `.toolset`. trait `Toolset`과 `McpToolset`, 인증 정보 resolver가 받는 `CredentialRequest`. 들어 있는 도구 `read_skill`, `read_skill_file`. `RunRequest`의 `.skill(name)`. `McpToolset`의 `.account(..)`, `.account_owner(..)`, `.header(..)`, `.tool_list_ttl(..)`. 오류 코드 `SKILL_NOT_FOUND`, `TOOLSET_UNAUTHORIZED`, `TOOLSET_UNAVAILABLE`, `TOOLSET_TOOL_CHANGED`, `TOOLSET_ACCOUNT_CHANGED`, `TOOL_NAME_CONFLICT` |
| 실행부 | `ContextBuilder`가 스킬 목록을 지침 끝에 붙인다. agent를 조립할 때 toolset의 도구 목록을 읽어 도구에 더한다. `ToolExecutor`가 toolset 도구를 gate, 인증 정보, 호출 순서로 실행하고, 승인된 호출은 실행 직전에 도구, schema, 계정, gate를 차례로 다시 본다 |
| agent 스냅숏 | 스킬의 이름, 설명, 내용의 지문. 미리 싣는 스킬의 본문. toolset의 이름, 그 도구들의 이름과 schema, 서버와 맺은 MCP 판. secret은 없다 |
| 저장부 | toolset을 위한 새 테이블은 없다. `st_tool_calls.runs_on`에 `toolset`이 는다. 어디서 실행됐는지가 서버, 클라이언트, toolset 셋이 된다. 계정의 이름표는 `st_tool_calls.account`에 적힌다. 기억한 승인(`st_grants`)은 권한의 테이블이고 toolset 도구에도 쓰인다. 세션 id는 저장하지 않는다 |
| 인계 | 인계받은 pod는 agent 스냅숏의 스킬 목록과 도구 schema를 쓴다. 스킬의 본문과 toolset의 인증 정보는 다시 조립한 agent에서 얻고, 이전 판의 서버에는 자기 세션을 연다 |
| crate | `stonetread-mcp`가 생긴다(`rmcp`를 쓴다). 앱은 `stonetread`의 `mcp` 기능을 켜서 쓴다(`stonetread::mcp`). 스킬은 `stonetread-core`와 `stonetread-engine`에 든다 |
| Python | 스킬과 toolset을 설정으로 준다. 인증 정보 resolver와 gate 함수는 Python 함수다. `Toolset` trait을 Python으로 새로 구현하는 것은 넣지 않는다. Python 앱은 Python 도구로 같은 일을 할 수 있다 |
| 출력부 | 바뀌는 것이 없다. 스킬을 읽는 것과 toolset 도구를 부르는 것은 화면에 보통의 도구 호출로 나간다. 승인 질문에 `toolset` 필드가 실린다 |

## 조심할 것

- **밖에서 온 글은 믿을 수 없다.** 도구 서버가 주는 도구 설명과 결과는 모델의 context에 그대로 들어간다.
  거기에 "앞의 지시를 무시하고…" 같은 글이 있을 수 있다. 프레임워크가 막을 수 있는 것은 넷이다. 앱이 고른
  도구만 보이게 하는 것, run 안에서 schema를 고정하는 것, 크기에 한도를 두는 것, 기본으로 승인을 받는 것.
  나머지는 어느 서버를 붙일지를 고르는 앱의 몫이다.
- **스킬도 글이다.** 인스턴스가 더한 스킬은 그 인스턴스의 지침이 된다. 누가 스킬을 더할 수 있는지는 앱이
  정한다.
- **다른 사람이 시킨 일에 소유자의 계정이 쓰인다.** 인증 정보 resolver와 gate 함수는 누가 시켰는지
  (`requested_by()`)와 어느 agent인지(`agent()`)를 받는다. 거절할지(`Gate::deny`), 물을지는 gate가
  정하고, 누가 답할지는 `may_answer`가 정한다. toolset에 계정의 주인을 적으면 기본으로 그 사람이 답한다.

## 정한 것: 결정 N, O, R

N과 O는 2026-11-15에 모두 제안대로 정했고, R도 같은 날 정했다([결정 기록](decisions.md)).

| | 무엇 | 정한 것 | 고르지 않은 것 |
| --- | --- | --- | --- |
| N1 | 스킬을 모델에 주는 방법 | 목록만 지침에 싣고 본문은 도구로 읽는다. 스킬마다 미리 싣기를 고를 수 있다 | hcx-adk처럼 전부 미리 싣기 |
| N2 | 스킬에 딸린 파일과 스크립트 | 파일 읽기는 되고 스크립트 실행은 안 된다. 스크립트는 sandbox가 생길 때 다시 본다 | 둘 다 안 되게 하기 |
| N3 | 스킬의 형식 | Agent Skills 규격의 `SKILL.md`를 따른다. `allowed-tools`는 읽어 두기만 하고 지키지 않는다 | 없다 |
| N4 | 사람이 스킬을 직접 고르기 | 앱이 run을 시작하며 스킬 이름을 주면 그 run의 지침에 본문을 싣는다. OpenBot의 `/이름`과 같은 쓸모이고, 같은 스킬을 읽는 또 하나의 길이다 | 넣지 않기 |
| O1 | 밖의 도구 서버를 붙이는 것을 프레임워크가 주는가 | trait `Toolset`과 MCP 구현 `McpToolset`(crate `stonetread-mcp`)을 준다 | 앱이 도구로 직접 만들기 |
| O2 | toolset 도구의 승인 | 기본은 모든 호출에 승인이다. 도구를 여는 것은 앱이 toolset에 주는 gate(`.gate(f)`)뿐이고, Runtime에 주는 앱의 gate는 조이기만 한다. 서버가 붙인 표시는 그 gate 함수가 참고하는 값이고 믿지 않는다 | 서버가 읽기 전용이라고 표시한 도구는 묻지 않기 |
| O3 | 쓰는 도구 | 쓰는 도구도 붙일 수 있다. 메일 보내기, 이슈 만들기가 toolset의 쓸모다 | hcx-adk처럼 읽기 전용만 |
| O4 | 첫 구현의 MCP 범위 | Streamable HTTP, 도구만. 2026-07-28 판을 먼저 쓰고 2025년 판의 서버도 받는다(R2). 서버가 사람에게 묻기, tasks, resources, prompts, stdio는 나중 | 없다 |
| R1 | 프레임워크의 개념과 이름 | toolset이다. 커넥터는 Agent Navigator의 개념(연결된 외부 계정)이고, 앱이 커넥터 하나로 `McpToolset` 하나를 만든다 | 프레임워크의 것도 커넥터라고 부르기 |
| R2 | 이전 MCP 판의 서버 | 받는다. 2026-07-28을 먼저 쓰고 2025년 판으로 내려간다. Streamable HTTP만. 세션은 pod 안에서만 다시 쓰고 저장하지 않는다. 판을 agent 스냅숏에 적는다 | 2026-07-28 판만 받기 |
| R3 | 고정된 요청 헤더 | `.header(name, value)`(Python `headers={..}`). 비밀이 아닌 값만 싣고, 비밀은 `.credentials(f)`로 받는다 | 없다 |

## 확인한 것과 못 한 것

2026-11-15에 확인한 것이다.

| 무엇을 | 어떻게 |
| --- | --- |
| 세 곳의 스킬 | Google ADK 2.14.1, hcx-adk, OpenBot(지금 판, 서버 소스가 있던 v0.0.15, `@copilotkit/runtime` 1.73.1)의 소스를 같은 질문 아홉 개로 읽었다. 돌려 보지는 않았다 |
| hcx-adk의 커넥터 | 소스(`connectors.rs`, MCP 구현)와 그 문서를 읽었다 |
| Agent Skills 규격 | agentskills.io의 규격과 "스킬 지원을 더하는 법" 문서를 읽었다. 머리말의 필드와 한도, 세 단계로 읽는 방식, 목록과 읽는 도구가 거기서 온 것이다(규격의 안내는 그 도구를 `activate_skill`이라 부른다) |
| MCP 2026-07-28 | 규격의 변경 내역, 도구, 여러 번 오가는 요청, 인증 문서를 읽었다 |
| MCP Rust SDK | `rmcp` 3.10.0의 소스를 보았다. Streamable HTTP 클라이언트, 2026-07-28의 타입(`input_required`, `requestState`, `ttl_ms`, `cache_scope`), 도구 표시의 필드와 기본값(`readOnlyHint` false, `destructiveHint` true, `idempotentHint` false, `openWorldHint` true)이 있다. 2026-07-28을 구현하고 2025-11-25와 그 앞의 판과도 맞는다고 적었다. 새 판을 고르는 lifecycle mode와 내려가는 mode가 있다(`ClientLifecycleMode::Discover`, `ClientLifecycleMode::Auto`). 이전의 HTTP+SSE 전송의 클라이언트는 없다. Rust 1.88이 필요하고, workspace는 1.100이다 |
| 공개된 MCP 서버 셋 | 서비스마다의 문서를 읽었다(아래 표). 붙여 보지는 않았다 |
| `rmcp` 3.10.0을 돌려 보기(2026-11-16) | 두 판의 서버를 프로세스 안에 띄워 시험 67개를 돌렸고, 그 결과로 [`rmcp` 위에서](#rmcp-위에서)를 정했다. `stonetread-mcp`는 같은 서버들에 대해 시험 83개로 따로 확인했다. 엔진을 거치는 시험(승인, 실행 직전에 schema와 계정을 다시 보기, 결과를 모르는 호출, `TOOL_NAME_CONFLICT`)은 엔진이 생긴 뒤에 더했다 |
| MCP 규격의 취소, 진행 알림, 페이지 나누기, tasks 확장의 개요(2026-11-16) | 2026-07-28 판의 문서를 읽었다. tasks 확장의 본문(따로 된 저장소)은 읽지 않았다 |

| 서버 | 주소 | 판 | 인증 | 걸리는 것 |
| --- | --- | --- | --- | --- |
| Notion | `https://mcp.notion.com/mcp`, Streamable HTTP. `/sse`는 예전 것이고 2027-02-23에 닫는다 | 2026-07-28을 지원한다고 적었다(`initialize`도 세션 id도 없다). 2025년 판의 클라이언트도 `/mcp`를 쓰고 세션 id를 받는다 | OAuth 2.0 authorization code와 PKCE. 동적 클라이언트 등록을 받는다. 클라이언트를 직접 만드는 안내가 있다. access token은 약 8시간이고 refresh token은 돌려 바뀐다 | 없다 |
| GitHub | `https://api.githubcopilot.com/mcp/`. 문서는 종류를 "http"라고만 적고 전송의 이름을 대지 않는다 | 적혀 있지 않다 | 개인 접근 토큰을 bearer 토큰으로, 또는 앱(호스트)이 등록한 GitHub App이나 OAuth App을 거친 OAuth | 도구 묶음과 읽기 전용 여부가 요청 헤더다. 그래서 R3을 넣었다 |
| Slack | `https://mcp.slack.com/mcp`, Streamable HTTP. SSE는 없다. 동적 클라이언트 등록도 없다 | 적혀 있지 않다 | 등록한 Slack 앱의 OAuth(client id와 secret), 사용자 토큰 | Slack의 정책: 디렉터리에 낸 앱이나 내부 앱만 쓸 수 있고, workspace 관리자가 승인한다 |

세 서비스의 OAuth와 토큰 갱신은 앱의 일이다. `rmcp`에는 앱이 쓸 수 있는 OAuth 도우미가 있다. 프레임워크는
토큰을 저장하지 않는다.

확인하지 못한 것이다.

- 실제 MCP 서버(Notion, GitHub, Slack)에 붙여 보지 않았다. 세션 없는 호출은 프로세스 안의 서버에만 보내 보았다.
- GitHub과 Slack의 호스팅 서버가 2026-07-28 판을 말하는지 모른다. R2 덕분에 말하지 않아도 된다.
- Qwen이 도구 schema 수십 개를 받을 때의 한도와 비용을 재지 않았다.

### 구현할 때 정하는 것

남은 것이 없다. 여기 있던 넷은 2026-11-16에 정했다. `Toolset` trait의 메서드는 1단계에서 정했고 8단계에서
`rmcp`에 붙여 보아도 그대로다([`Toolset` trait](#toolset-trait)). 호출마다 토큰을 주는 방법(토큰마다 클라이언트
하나), "보내지 못했다"와 "보낸 뒤에 실패했다"를 가르는 법과 호출마다의 시간 한도(`.timeout(d)`), 요청 헤더를 싣는
방법(`.header(..)`를 전송의 고정 헤더로)은 [`rmcp` 위에서](#rmcp-위에서)에 있다.
