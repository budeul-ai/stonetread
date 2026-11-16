# 결정 기록

합의된 결정과 아직 열려 있는 결정. 열린 결정마다 선택지와 제안을 적었다. 지금 열려 있는 것은 1차에서 남은
기술적인 선택 넷이다(4, 10, 11, 15).

## 합의된 것

12와 S를 빼면 모두 2026-11-15에 정해졌다. 12는 2026-11-16에 제안대로 정해졌고 같은 날 사용자가 바꿨다. S는
2026-11-16에 사용자가 정했다. 숫자로 된 것은 1차 제안에 받은 답이고, 번호는 1차 제안의 결정
번호다. A~D는 그 답을 반영한 2차 제안에서 생긴 결정이고, 같은 날 제안대로 합의됐다. E~M은 설계 검토,
기다리지 않는 질문, 이름 검토에서 생긴 결정이고 아래 [두 번째 표](#e부터-m까지)에 있다. 그 뒤의
[N과 O](#n과-o-스킬과-toolset)는 스킬과 toolset, [Q](#q-권한)는 권한, [R](#r-toolset)은 toolset의 이름과 MCP 범위의
결정이다. [S](#s-구현-뒤에-정한-것)는 구현 뒤의 검토와 dogfooding이 남긴 것을 정한 것이다.

| 결정 | 답 | 설계에서 바뀌는 것 |
| --- | --- | --- |
| 1. 기억을 나누는 범위 | thread다. 프로젝트, 인스턴스와 프로젝트의 조합, 인스턴스 전체의 기억은 앱이 정책으로 만든다 | 프레임워크에서 scope와 저널이 빠진다. 앱이 끼어드는 자리 둘(run 전, run 후)이 생긴다 |
| 2. 끝난 run이 남기는 것 | "요청과 응답"을 잘라 만든 run 요약. 정책은 설정으로 넣는다 | `ContextPolicy`(압축과 run 요약)를 `AgentBuilder`에 둔다 |
| 3. 다음 run에 전달하는 방법 | 숨은 메시지 | 프레임워크가 숨은 메시지를 저장하고 한 번만 넣는다 |
| 5. thread 구독 | 방향 유지. "표준 `HttpAgent`가 아니게 되는 것이 치명적인가"에는 아니라고 답한다 | 웹은 `HttpAgent`를 상속해 `connect()` 하나를 더한다 |
| 9. 서버 여러 대 | pod가 여럿이고, 한 pod가 죽으면 다른 pod가 이어서 한다. 진행 중이던 일의 일부는 잃어도 된다 | 순번과 방송이 pod의 메모리에서 DB로 간다. run마다 맡은 pod와 담당 기한(lease)을 둔다 |
| 12. 승인된 도구의 결과 모양 | 결과의 모양은 하나다. 실행하고 돌아온 호출의 결과는 누가 열었든(사람의 승인, 기억한 승인, gate) 도구의 출력 그대로이고, 실행하지 않았거나 결과가 오지 않았으면 프레임워크의 정해진 문장이다. 감싸는 모양은 없다. 실패한 호출도 승인됐는지와 상관없이 실패의 글만 읽는다. 누가 열었는지(`allowedBy`: `approval`, `grant`, `gate`)와 누가 승인했는지(`approvedBy`)는 실행하고 돌아온 호출(성공, 실패, 도구가 스스로 멈췄다고 한 것)의 결과에만, `TOOL_CALL_RESULT`와 저장된 tool 메시지의 `metadata.stonetread`에 실리고(결과를 모른다는 문장, 거절, 만료, `ask_user`, 클라이언트 도구의 결과에는 없다), tool call의 기록(`allowed_by`, `grant_id`)에도 그대로 있다. 모델은 글만 읽는다. 1차에서 열려 있다가 2026-11-16에 제안대로 정해졌고(`{"approved": true, "result": ..}`), 같은 날 dogfooding(D14) 뒤에 사용자가 하나의 모양으로 바꿨다 | 승인된 호출의 결과가 같은 도구의 다른 호출과 같은 글이 되고, agent의 `tool_result_limit` 안에 든다. 웹은 승인을 결과의 글이 아니라 metadata로 그린다. 그 전에 저장된 결과는 옛 글 그대로 두고 옮기지 않는다(배포된 것이 없다). [실행부](runtime.md#agent-loop-run-하나가-무엇을-하는가), [출력부](output.md#표준-클라이언트가-스트림에-요구하는-것) |
| 13. Python 바인딩의 범위 | Python 함수로 도구를 정의하는 데까지. ADK처럼 Python으로 앱을 만들 수 있어야 한다 | Python에서 구현하는 확장점은 넷(도구, agent 조립, run 전, run 후). 모델 제공자와 저장소는 Rust로만. 표면은 [Rust와 Python API](api.md)에 있다 |
| 14. crate 나누기 | 나눈 채로 둔다. 지금은 6개다: `stonetread-core`, `stonetread-model-provider`, `stonetread-store`, `stonetread-agui`, `stonetread-engine`, 그리고 앱이 쓰는 `stonetread`. Python 바인딩(`stonetread-py`)과 MCP 구현(`stonetread-mcp`, O1)이 더 생긴다. `#[tool]`을 위한 proc-macro crate `stonetread-macros`도 생긴다(Rust는 proc macro를 따로 된 crate에 둬야 한다). 앱은 `stonetread`가 다시 내보낸 것을 쓴다. 한 workspace 안에서 crate마다 `Cargo.toml`을 두고, 하나로 합쳐 feature로 나누지 않는다. 1차에서 열려 있다가 같은 날 사용자가 정했다 | crate의 이름은 M에서 정해졌다. [전체 구조](overview.md#crate) |
| A. 1번과 3번 답을 합쳐 읽은 방식 | 읽은 대로다. 프레임워크는 통로 둘(지침, 숨은 메시지)과 끝난 run의 요약을 준다. 무엇을 어느 통로로 보낼지와 어느 thread까지 볼지는 앱의 정책이다 | 메모리 문서와 그 도구는 앱(Agent Navigator)으로 간다. [기억과 context](memory.md) |
| B. 한 thread에서 run은 한 번에 하나 | (가) thread에 하나, 나머지는 줄을 선다 | 다른 agent의 run도 줄을 선다. 1차의 결정 6과 7을 대신한다. [실행부](runtime.md) |
| C. pod 사이에 이벤트를 전하는 방법 | (가) 모든 pod가 DB의 기록을 따라 읽는다. 버스는 지금 두지 않는다 | 1차의 결정 8(이벤트를 모두 남긴다)도 함께 정해졌다. [출력부](output.md) |
| D. 인계될 때 실행 중이던 도구 | (가) 결과를 모른다고 기록하고 모델이 판단하게 한다. 도구가 "다시 실행해도 된다"고 선언한 것만 다시 실행한다 | `st_tool_calls`의 상태에 `unknown`이 생긴다. [저장부](storage.md) |

B~D를 정할 때 본 선택지와 이유다.

- **B.** (가) thread에 하나, 나머지는 줄을 선다 (나) agent마다 하나, 서로 다른 agent는 함께 돈다.
  표준 클라이언트가 한 스트림에서 겹치는 run을 거부하고, 뒤에 답하는 agent가 앞의 답을 읽을 수
  있다.
- **C.** (가) 모든 pod가 DB의 기록을 따라 읽는다 (나) 버스(Redis 같은 것)를 둔다 (다) pod끼리
  직접 잇는다. 새 인프라가 없고, 재접속과 재생에 쓰려면 어차피 저장해야 한다. 지연이 0.1~0.2초
  생긴다. 버스는 나중에 "움직였다는 신호"만 싣는 용도로 더할 수 있게 자리를 둔다.
- **D.** (가) 결과를 모른다고 기록하고 모델이 판단하게 한다 (나) 항상 다시 실행한다. 메일 보내기
  같은 도구가 두 번 실행되면 안 된다.

### E부터 M까지

2026-11-15에 모두 제안대로 합의됐다.

| 결정 | 답 | 설계에서 바뀐 것 |
| --- | --- | --- |
| E. Python 앱의 HTTP 서버 | 앱이 FastAPI 같은 것을 쓰고, StoneTread는 SSE 바이트를 내는 iterator를 준다 | StoneTread는 서버를 띄우지 않는다. [HTTP 서버에 붙이기](../examples/server.md) |
| F. 웹이 thread를 구독하는 방식 | 화면이 열려 있는 동안 구독을 열어 두고, 웹의 agent 클래스가 `isRunning`을 이벤트로 관리한다 | 프레임워크는 thread가 한가해지면 닫는 구독도 준다. [출력부](output.md#웹이-할-일) |
| G1. 기다리지 않는 질문 | 넣는다 | `ask_user`의 `wait`, 도구 안의 `post_question`. 질문은 run을 끝내지 않고 질문 카드로 보인다. [도는 run에 온 입력과 기다리지 않는 질문](mid-run-input.md) |
| G2. agent가 일하는 중에 같은 사람이 보낸 새 메시지 | 도는 run이 다음 단계에서 읽는다 | run이 읽는 범위가 단계마다 올라갈 수 있다. 줄 서 있던 run은 `merged`가 된다 |
| G3. run이 끝난 뒤의 열린 질문 | 열어 두고, 답이 오면 새 run을 시작한다 | 답이 왔는데 읽을 run이 없으면 그 agent의 run을 만든다 |
| G4. 기다리지 않는 승인 | 지금은 넣지 않는다 | 같은 장치로 나중에 넣을 수 있다 |
| H. 열린 승인과 클라이언트 도구 호출이 붙잡는 범위 | 그 agent의 run만 기다린다. 앱은 `starts_after`로 "이 run은 저 run이 끝난 뒤에"를 말한다 | 다른 agent의 run은 나아간다. `st_runs.starts_after_run_id`. [실행부](runtime.md) |
| I. 줄 선 run을 합칠 때 | 시킨 사람이 같을 때만 합친다 | 줄 선 run은 thread, agent, 시킨 사람마다 하나다 |
| J. 이벤트를 얼마나 둘 것인가 | 이벤트는 쓴 지 24시간 뒤에 지운다. 도는 run의 이벤트는 지우지 않는다. 감싸는 run의 이벤트도 같다. 대화 내역은 메시지에 남는다 | 지울 thread는 `st_threads.oldest_event_at`으로 찾는다. [저장부](storage.md#이벤트-지우기) |
| K. 클라이언트 도구 호출을 나타내는 방법 | 지금처럼 답 없는 호출을 남기고 끝낸다 | 웹을 바꾸지 않는다 |
| L. 누가 thread를 보고 있는지(O8) | 프레임워크가 구독자를 적어 `viewers(thread)`를 준다 | 첫 구현에는 넣지 않는다. 넣을 때는 출력부가 구독의 시작과 끝을 실행부에 알리고 실행부가 적는다. 쓰는 곳은 실행부 하나라는 규칙을 지킨다 |
| M. 이름 바꾸기 | [이름 검토](naming.md)의 표대로 바꾼다 | 스키마 4차 초안, 설계 문서, 예제, crate 폴더(`stonetread-engine`, `stonetread-agui`, `stonetread-model-provider`)에 반영했다 |

M에서 따로 남은 것이 하나 있다. wire의 이름(`metadata.stonetread` 아래의 `author`, `messageSeq`,
`incomplete`, `questionId`, 이벤트 이름 `stonetread.message`)은 웹도 함께 바뀌어야 한다. 웹은 지금
`metadata.author`를 읽는다(`nodeul-web/src/lib/messages.ts`). 서버가 새 이름을 내보내기 시작할 때 웹을
함께 바꾼다. 12가 더한 `allowedBy`와 `approvedBy`도 웹이 읽기 시작해야 한다.

이 결정들이 어디서 나왔는가.

- **E, F**는 1차 제안에 받은 답에서 생겼다. F는 [표준 클라이언트가 스트림에 요구하는
  것](output.md#표준-클라이언트가-스트림에-요구하는-것) 때문에 정해야 했다. 실제 클라이언트로 확인해 보니
  `isRunning`을 이벤트로 관리하는 것이 안전했고, run이 아닌 소식은 어느 쪽을 고르든 감싸는 run으로
  기록에 들어간다. 구독을 열어 두면 연결 하나로 끝나고, 알림을 받고 다시 붙는 지연이 없다. 다른
  thread의 읽지 않음 표시와 피드에는 여전히 앱의 알림이 필요하다.
- **G1~G4**는 질문을 던져 놓고 일을 계속하게 하려는 데서 생겼다.
- **H~L**은 설계 검토에서 생겼다. [사용 예제를 쓰며 찾은 것](review.md#확인이-필요한-것)과
  [독립 검토가 찾은 것](review.md#확인이-필요한-것-1)에 드러난 경위가 있다.
- **M**은 이름 검토에서 생겼다.

### N과 O: 스킬과 toolset

2026-11-15에 모두 제안대로 합의됐다. 설명과 그림, 그리고 Google ADK 2와 hcx-adk와 OpenBot이 스킬을 어떻게
했는지의 비교는 [스킬과 toolset](skills-and-toolsets.md)에 있다.

| 결정 | 답 |
| --- | --- |
| N1. 스킬을 모델에 주는 방법 | 목록만 지침에 싣고 본문은 도구(`read_skill`)로 읽는다. 스킬마다 미리 싣기를 고를 수 있다 |
| N2. 스킬에 딸린 파일과 스크립트 | 글 파일은 읽을 수 있다(`read_skill_file`). 스크립트는 실행하지 않는다 |
| N3. 스킬의 형식 | Agent Skills 규격의 `SKILL.md`. `allowed-tools`는 읽어 두기만 한다 |
| N4. 사람이 스킬을 직접 고르기 | 앱이 run을 시작하며 스킬 이름을 주면 그 run의 지침에 본문을 싣는다 |
| O1. toolset | 프레임워크가 trait `Toolset`과 MCP 구현 `McpToolset`(crate `stonetread-mcp`)을 준다 |
| O2. toolset 도구의 승인 | 기본은 모든 호출에 승인이다. 여는 것은 앱이 toolset에 주는 gate(toolset의 gate)뿐이고, Runtime에 주는 앱의 gate는 조이기만 한다. 서버가 붙인 표시는 믿지 않는다 |
| O3. 쓰는 도구 | toolset에 쓰는 도구도 붙일 수 있다 |
| O4. 첫 구현의 MCP 범위 | Streamable HTTP, 도구만. 규격은 2026-07-28 판과 2025년 판을 받는다(R2). 서버가 사람에게 묻기, tasks, resources, prompts, stdio는 나중 |

### Q: 권한

2026-11-15에 제안했고 같은 날 모두 제안대로 합의됐다. 도구 호출을 누가 어디서 허용하는지다. hcx-adk에는
권한이 있었고 StoneTread의 설계에는 승인의 gate 하나만 있어서, hcx-adk, OpenBot, Google ADK 2의 권한을 분석해
정했다. hcx-adk가 권한으로 하려던 것(묻고 기억하기, "할 수 있는가"와 "지금 해도 되는가"를 가르기, 실행할 때
다시 보기, 보여 준 계정으로만 실행하기)을 지키되 그 장치(capability, 정책 모드, group, 지문에 묶인 grant)는
가져오지 않는다. 설명, 그림, 세 곳의 비교, 예제 코드, MySQL에서 확인한 것은 [권한](permissions.md)에 있다.

| 결정 | 정한 것 |
| --- | --- |
| Q1. 거절하는 gate | `Gate::deny(reason)`을 넣는다. 실행하지 않고, 묻지 않고, 이유가 모델에게 간다 |
| Q2. 앱의 gate | Runtime에 함수 하나. 모든 도구 호출이 지나가고, 조이기만 한다. I/O를 해도 된다. 실패하면 거절이다 |
| Q3. 실행 직전에 다시 보기 | 승인된 호출을 실행하기 전에, 그리고 결과를 모르는 호출을 다시 실행하기 전에 도구, gate, 계정을 다시 본다. 마지막 검토 뒤로는 도구의 입력 schema도 본다(넷. 도구, schema, 계정, gate의 차례). 통과하는 것은 거절뿐이고 다시 묻지 않는다. 승인 질문은 도구와 인자를 보여 준다 |
| Q4. 누가 답할 수 있는가 | 기본은 계정의 주인, 없으면 시킨 사람, 둘 다 없으면 아무도. 앱이 `may_answer`로 바꾼다. `receive`의 `resume`과 `answer()`, 그리고 사람이 `receive`로 보낸 클라이언트 도구의 결과가 같은 확인을 지난다 |
| Q5. 승인을 기억하기 | 한 번, 이 thread에서 계속, 항상. 묻는 코드가 내놓을 때만 고를 수 있다. agent, 키, 계정, 시킨 사람, 어디서로 맞춘다. 거절을 넘지 못한다. 첫 구현에 넣는다 |
| Q6. 계정 | toolset에 계정의 주인을 적는다(`.account_owner`). 계정을 tool call에 적고, 실행 직전에 같은지 본다 |
| Q7. 기록 | tool call에 `allowed_by`, `grant_id`, `account`, 상태 `denied`. 도구는 `cx.approved_by()`를 읽는다. 감사 테이블은 두지 않는다 |
| Q8. 넣지 않는 것 | capability, 정책 타입, group, 지문에 묶인 grant, 실행 중에 바뀌는 정책, 스킬 승인, 모델이 하는 승인, 표현식 언어, 이름으로 알아보기 |

결정 13의 확장점 넷은 그대로다. Q로 앱은 Runtime에 함수 둘, 앱의 gate와 `may_answer`도 준다. 둘 다 Python으로
쓸 수 있다.

반영한 곳: [실행부](runtime.md)의 gate와 이어 가기, [Rust와 Python API](api.md)의 `receive`와 도구와 toolset,
[저장부](storage.md)(테이블 10개, 스키마 5차 초안), [스킬과 toolset 쓰기](../examples/skills-and-toolsets.md)와
[도구와 승인](../examples/tools.md)을 비롯한 예제.

### R: toolset

2026-11-15에 사용자가 정했다. 사용자가 설계를 ADK의 `McpToolset`, 그리고 Notion, GitHub, Slack이 공개한 MCP
서버와 견주어 보고 정한 것이다. 설명은 [스킬과 toolset](skills-and-toolsets.md)과
[Rust와 Python API](api.md#toolset)에 있다.

| 결정 | 정한 것 |
| --- | --- |
| R1. 프레임워크의 개념은 toolset이다 | toolset은 도구 서버에서 오는 도구 묶음이다. 프레임워크는 목록을 읽고, run에 고정하고, 호출마다 gate를 거치게 하고, 보내고, 실패를 다룬다. 커넥터는 Agent Navigator의 개념이다: 설치한 인스턴스에 연결한 외부 계정과 그 연결 화면, OAuth, 저장한 토큰. 앱은 `AgentResolver`에서 커넥터 하나로 `McpToolset` 하나를 만든다. 이름은 `Toolset`, `McpToolset`, `.toolset(..)`, `toolsets=[..]`, `ScriptedToolset`, 필드 `toolset`, `runs_on`의 `toolset`, `TOOLSET_*` 오류 코드다. crate `stonetread-mcp`, 기능 `mcp`, `.account`, `.account_owner`, `.credentials`, `.tools`, `.gate`, `.idempotent`, `.timeout`은 그대로다 |
| R2. 옛 MCP 판의 서버도 받는다 | 2026-07-28 판으로 먼저 붙고, 서버가 그것을 말하지 못하면 2025년 판(2025-11-25와 그 전의 Streamable HTTP 판)으로 붙는다. 전송은 Streamable HTTP뿐이다. 옛 판의 세션은 pod 안에서만 다시 쓰고 저장하지 않으며, 세션이 없어졌다고 하면 새로 열고 한 번 더 보낸다(보내지 못한 것으로 친다). 인계받은 pod는 자기 세션을 연다. 목록의 유효 시간을 알려 주지 않는 서버의 목록은 기본 5분(`.tool_list_ttl(d)`) 동안 계정마다 둔다. 어느 판으로 붙었는지는 agent 스냅숏에 적는다. 옛 판의 이어 받는 스트림은 쓰지 않는다 |
| R3. 고정 요청 헤더 | `.header(name, value)`(Python `headers={..}`)로 비밀이 아닌 고정 헤더를 요청마다 싣는다. GitHub의 서버가 도구 묶음과 읽기 전용을 이렇게 고른다(`X-MCP-Toolsets`, `X-MCP-Readonly`). 비밀은 `.credentials(f)`로만 준다 |

구현 전의 마지막 검토(2026-11-15)에서 고친 것은 [설계 검토](review.md#4-구현-전의-마지막-검토)에 적었다. 새 결정은
없고 결정의 수도 그대로다. J의 글만 그 검토에 맞춰 고쳤다.

### S: 구현 뒤에 정한 것

2026-11-16에 사용자가 정했다("작업 완료하자"). 구현 뒤의 성능 검토(F6)와 dogfooding(D25, D29)이 남긴 것, agent 하나인
서버의 지름길, `max_steps`의 마무리 차례다. 같은 날 바뀐 12는 위의 표에 있다.

| 결정 | 정한 것 |
| --- | --- |
| S1. 모델의 조각을 이어 붙여 쓴다 | 저장하기 전에 한 메시지(생각은 그 생각 메시지, 도구 인자는 그 호출)의 잇단 조각을 이벤트 하나로 이어 붙인다. 다른 이벤트, 구조가 바뀌는 쓰기, 글쓴이가 바뀌는 것, 쓰기 주기가 그 run의 묶음을 가져가는 것이 이어 붙이기를 끝낸다. 이은 글은 64 KiB까지이고, 조각 하나는 자르지 않는다. 순서를 바꾸거나 버리는 것은 없다. 언제나 켜져 있고 설정은 없다. 속도를 맞추는 길(`OutputSpeed`)은 그대로다. [실행부](runtime.md#이벤트-쓰기와-속도) |
| S2. 프레임워크가 쓴 메시지의 표시 | 프레임워크가 요청에 스스로 넣는 메시지는 메시지 자체에 그 종류를 적는다: user와 tool 메시지의 `framework`(`FrameworkMessage`의 숨은 메시지, 압축 요약, 압축 요청의 대화, 대신하는 결과, 이어 가라는 글). 모델이 읽는 글은 그대로이고 머리 글도 남는다. run 요약은 숨은 메시지와 같은 종류다. 저장된 도구의 결과는 프레임워크가 쓴 문장이어도 그 호출의 결과이므로 표시가 없다. 직렬화한 요청에는 그 열쇠가 남고, 제공자는 그것을 모델 API에 보내지 않는다. [API](api.md#모델) |
| S3. 글 여럿을 잇달아 받는 생성자 대신 빌더 | 빌더는 이름과 설명(한 가지를 말하는 글 같은 문자열 둘)이 나란히 있던 생성자를 대신한다: 둘을 바꿔 써도 컴파일되고, 모델이 읽는 것이 소리 없이 바뀌기 때문이다. `ToolSpec`, `ToolsetTool`, `Skill`, `Tool`은 `builder(name)`로 시작하고 설명과 schema나 본문을 이름 붙은 메서드로 준다(`ToolSpec::builder(n).description(d).parameters(s).build()`, `ToolsetTool::builder(n).description(d).input_schema(s).build()`, `Skill::builder(n).description(d).body(b).build()`와 `.loader(f)`, `Tool::builder(n).description(d).input_schema(s).function(f)`). 설명을 빼면 빈 글이고 schema를 빼면 인자가 없는 도구다. 확인하는 곳은 그대로다(설명이 빈 스킬은 `Agent::build()`가 거절한다). 옛 생성자 다섯(`ToolSpec`과 `ToolsetTool`의 `new`, `Skill`의 `new`와 `lazy`, `Tool`의 `function`)은 없앴다. 일부러 차례로 받는 채 두는 것은 넷이다. 바꿔 쓰면 드러나거나 바꿔 쓸 까닭이 없는 것이다: 이름표와 값의 짝(`Instruction::new(source, text)`, `SummaryOutput::new(request, response)`, `McpToolset::http(name, url)`, `.header(name, value)`, `.client_info(name, version)`), 모델이나 서버가 보낸 것을 그대로 옮기는 wire 기록(`ToolCallRequest::new(id, name, arguments)`, `ToolCall::new(id, name, arguments)`, `ChatMessage::tool(id, content)`), 바꿔 쓰면 첫 호출에서 주소가 아니어서 크게 실패하는 `OpenAiCompatible::new(name, base_url, api_key)`, 바꿔 쓰면 그것을 쓰는 시험이 실패하는 시험 도우미(`Reply::call_raw(name, arguments)`, `ScriptedToolset::tool(name, description)`). [API](api.md#도구) |
| S4. agent 하나인 서버의 지름길 | `Runtime::respond(&thread, agent, &request, &by, after) -> Subscription`을 더한다. `receive`처럼 요청을 저장하고, 사람의 새 메시지가 왔을 때만 그 agent의 run을 시작하고, thread가 한가해지면 끝나는 스트림을 준다. agent는 언제나 이름으로 주고, run은 화면이 그 요청에 내놓은 도구를 받는다. 저장과 시작은 쓰기 둘이고 그 틈은 받아들였다(손으로 쓴 두 단계도 같다). 두 단계(`receive`, `run`, `subscribe`)는 그대로 둔다: agent 여럿, 메시지마다 고르는 agent, run의 차례, 도구 거르기, 스킬, 스트림 없는 `POST /messages`가 그것을 쓴다. Python에는 아직 없다. [API](api.md#ag-ui-요청-받기) |
| S5. `max_steps`의 마무리 차례 | 지금은 두지 않는다. `max_steps`에 닿은 run은 지금처럼 `TOO_MANY_STEPS`로 실패한다. 코드는 바뀌지 않는다 |

## 결정이 필요한 것

### 이의가 없으면 제안대로 가는 것

1차에서 남은 것이고 기술적인 선택이다.

- **4. 실행부가 AG-UI를 직접 쓸 것인가.** (가) 내부 이벤트를 두고 출력부가 바꾼다 (나) 실행부가
  AG-UI 이벤트를 바로 낸다. 제안은 (가). 프로토콜이 바뀌어도 한 곳만 고친다. 타입이 두 벌이
  되는 것이 비용이다. 설계는 (가)로 쓰여 있다(`EventTranslator`). 2026-11-16에 ag-ui-rust `138a1e0`에 견주어 다시
  보았고 제안은 그대로다. 라이브러리가 서버에 주는 것(따라잡기, 검증기)은 어디서 왔든 이벤트 값을 받고, 실행부가
  라이브러리로 이벤트를 내기를 바라지 않는다. (나)가 코드를 줄일 곳은 인계 하나인데, 고치기에 필요한 것의 반만
  주고 잘못된 기록에서 멈춘다. alpha.3 뒤의 wire 변경은 (가)가 crate 하나에 가둔다. 저장소에는 AG-UI payload를
  두고 그것을 그대로 보낸다([출력부](output.md#ag-ui-rust에서-쓰는-것)).
- **10. 키.** (가) `BIGINT` 대리 키와 문자열 외부 키 (나) UUID를 `BINARY(16)`으로. 제안은 (가).
  AG-UI의 id는 클라이언트와 모델 제공자가 정하는 임의의 문자열이라서다. 외부 키는 공백 없는 인쇄할 수 있는
  ASCII 128자로 제한했다.
- **11. MySQL 버전.** 9.7 LTS(9.7.4)를 골랐다. innovation 릴리스(26.10)도 있다.
- **15. 서버 저장소.** 로컬 `~/github/nodeul/nodeul`의 crate 이름이 아직 `nodeul-core`,
  `nodeul-server`이고 GitHub의 `nodeul-ai/agent-navigator`는 비어 있다. 이름을 바꿀지, 서버를
  언제 시작할지.
