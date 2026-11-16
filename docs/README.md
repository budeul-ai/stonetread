# StoneTread

Agent 플랫폼을 만드는 프레임워크. AG-UI 출력, agent 실행, 대화 저장을 맡는다.

API는 구현되어 있고, 이 문서들은 그것을 설명한다. 사용 예제는 시험으로 돌아간다. 실제로 돌려서 확인한 것과
그렇지 않은 것은 [지금 어디까지 왔나](status.md)에 나눠 적었다.

StoneTread는 agent 플랫폼 서비스를 만드는 프레임워크다. Rust로 구현하고 Python에서도 쓴다. 첫
서비스는 Agent Navigator다.

앱은 누가 무엇을 볼 수 있는지, 어느 agent가 답할지, 무엇을 기억할지를 정한다. StoneTread는 그
아래의 세 가지를 맡는다. 가운데에 실행부가 있고, 출력부와 저장부가 그 양쪽에 붙는다.

- **실행부**: run을 돌린다. run lifecycle이 누가 언제 도는지를 정한다: 한 agent가 여러 대화에서 동시에 일하고, 서버 pod가 죽으면 다른 pod가 이어서 한다. agent loop가 run 하나의 일을 한다: 모델을 부르고, 도구를 실행하고, 사람의 승인이 필요하면 멈춘다.
- **출력부**: AG-UI와 맞닿는 곳이다. 들어오는 요청을 읽고, 저장된 이벤트를 구독자에게 보낸다. 같은 대화를 보는 화면이 여럿이어도 같은 순서로 받고, 한쪽에서 승인하면 다른 쪽에서도 이어진다.
- **저장부**: 대화 내역, 압축한 context, run과 승인의 상태, 내보낸 이벤트를 MySQL에 둔다.

## 문서 목록

처음이면 [가장 작은 예제](examples/quickstart.md), [전체 구조](design/overview.md),
[결정 기록](design/decisions.md) 순서로 읽는다.

| 묶음 | 문서 | 내용 |
| --- | --- | --- |
| 시작 | [지금 어디까지 왔나](status.md) | 돌려서 확인한 것과 아닌 것, 시험 삼아 쓴 코드의 상태 |
| | [구현 계획](implementation-plan.md) | 일하는 방식, 0단계부터 10단계까지 단계마다 만드는 것과 닫는 것, 확인하는 방법, 시작할 때 사용자와 정할 것 |
| 설계 | [전체 구조](design/overview.md) | 실행부를 가운데 둔 구조, 부분마다의 컴포넌트, 요청 하나가 지나가는 길 |
| | [실행부](design/runtime.md) | run lifecycle(줄, 담당과 인계, 쓰기)과 agent loop(context, 도구, 승인, 압축) |
| | [출력부](design/output.md) | AG-UI 프로토콜과 전달. 구독, 표준 클라이언트가 요구하는 것 |
| | [저장부](design/storage.md) | 테이블 10개, 트랜잭션과 규칙 |
| | [기억과 context](design/memory.md) | 프레임워크가 주는 통로 둘과 앱의 정책 |
| | [Rust와 Python API](design/api.md) | 두 언어의 표면을 나란히 |
| | [도는 run에 온 입력과 기다리지 않는 질문](design/mid-run-input.md) | 도는 run이 단계마다 새 입력을 읽는 규칙과, 질문을 던져 놓고 일을 계속하는 동작 |
| | [스킬과 toolset](design/skills-and-toolsets.md) | agent에게 일하는 방법(스킬)과 밖의 도구(toolset, MCP)를 붙이는 방법 |
| | [권한](design/permissions.md) | 도구 호출을 누가 어디서 허용하는가: gate 셋, 답할 수 있는 사람, 기억한 승인, 계정. hcx-adk의 의도와 견줬다 |
| | [이름 검토](design/naming.md) | 바꾼 이름과 그대로 둔 이름, 한국어 용어 |
| | [결정 기록](design/decisions.md) | 정한 결정과 그 이유 |
| | [설계 검토](design/review.md) | 구현 전에 설계를 검토해 찾은 문제와 고친 것 |
| 사용 예제 | [가장 작은 예제](examples/quickstart.md) | agent 하나와 도구 하나 |
| | [도구와 승인](examples/tools.md) | 서버 도구, 승인이 필요한 도구, 거절하는 gate와 기억한 승인 |
| | [HTTP 서버에 붙이기](examples/server.md) | AG-UI 엔드포인트. Agent Navigator 서버가 이 모양이 된다 |
| | [앱의 기억 정책](examples/memory.md) | `AgentResolver`, `ContextSource`, `RunObserver` |
| | [여러 agent가 있는 thread](examples/multi-agent.md) | 줄 서기, 다음 agent 부르기 |
| | [클라이언트 도구](examples/client-tools.md) | 화면에서 도는 도구 |
| | [운영: pod, 속도, 압축](examples/operations.md) | 여러 pod, 종료, 출력 속도, 압축 설정 |
| | [앱 테스트하기](examples/testing.md) | 메모리 저장소와 `ScriptedProvider` |
| | [스킬과 toolset 쓰기](examples/skills-and-toolsets.md) | agent에 스킬과 MCP toolset을 붙이고 테스트하기 |
| 참고 | [Agent Navigator 기능 분석](reference/agent-navigator.md) | 요구사항(O, R, S 번호)이 나온 곳 |
| | [독립 검토 보고서 (원문)](reference/design-review-report.md) | 결함 26건과 실험 13개. 영어 |
| | [이름 검토 보고서 (원문)](reference/naming-review-report.md) | 이름에 대한 지적 18건과 용어 표 |
| | 스킬 분석 보고서 (원문): [Google ADK 2](reference/skills-adk-report.md), [hcx-adk](reference/skills-hcx-adk-report.md), [OpenBot](reference/skills-openbot-report.md) | 세 곳이 스킬을 어떻게 설계했는지. 영어 |
| | 권한 분석 보고서 (원문): [hcx-adk](reference/permissions-hcx-adk-report.md), [OpenBot](reference/permissions-openbot-report.md), [Google ADK 2](reference/permissions-adk-report.md) | 세 곳이 승인과 권한을 어떻게 설계했는지, 그리고 hcx-adk의 의도. 영어 |
| | [A2UI와 질문, 승인](reference/a2ui-questions.md) | 질문과 승인을 A2UI로 그릴 수 있는지의 분석(2026-11-16). 구현한 것은 없고, 정할 것은 사용자의 것이다 |

## 용어

| 말 | 뜻 |
| --- | --- |
| thread | 대화 하나. AG-UI의 `threadId`다. 프레임워크가 아는 기억의 단위다 |
| run | agent 하나가 요청 하나를 처리하는 일. AG-UI의 `runId`다 |
| run lifecycle | 실행부의 한 절반. 누가 언제 도는가를 맡는다: 줄(`RunQueue`), 담당과 인계, 이벤트 쓰기, 출력 속도, 종료. 한국어 글에서도 영어로 쓴다 |
| agent loop | 실행부의 다른 절반. run 하나가 무엇을 하는가를 맡는다: 단계마다 새 입력 읽기, context, 도구, gate와 승인, 질문, 압축과 run 요약 |
| 단계(step) | 모델 호출 하나와 그 호출이 부른 도구의 실행. 도는 run은 단계를 시작할 때마다 자기에게 온 새 입력을 읽는다 |
| agent | 지침, 모델, 도구를 묶은 정의. Agent Navigator에서는 인스턴스 하나다. agent를 가리키는 것은 키(`AgentKey`)이고, 이름은 표시 이름만 가리킨다 |
| 도구 | 모델이 부르는 함수. 서버에서 돌거나, 화면에서 돌거나, 사람의 승인을 거친다 |
| gate | 도구 호출을 실행하기 전에 여는지, 묻는지, 거절하는지 정하는 함수. 도구(또는 toolset)의 gate와 앱의 gate(`Runtime`에 하나)가 있고 더 엄한 쪽이 이긴다. 앱의 gate는 조이기만 한다 |
| 스킬 | 일하는 방법을 적은 Markdown(`SKILL.md`). 목록은 agent의 지침에 실리고, 본문은 모델이 필요할 때 `read_skill`로 읽는다. 스킬은 권한을 주지 않는다 |
| toolset | 밖에 있는 도구 서버(MCP)에서 오는 도구 묶음(`McpToolset`). 그 서버의 도구가 `toolset이름__도구이름`으로 agent의 도구가 된다. 프레임워크는 목록을 읽고, run에 고정하고, gate를 거치게 하고, 보내고, 실패를 다룬다. 기본으로 모든 호출이 승인을 거친다. 한국어 글에서도 영어로 쓴다 |
| 커넥터 | Agent Navigator의 개념. 설치한 인스턴스에 연결한 외부 계정과 그 연결 화면, OAuth, 저장한 토큰이다. 앱이 `AgentResolver`에서 커넥터 하나로 `McpToolset` 하나를 만든다. 프레임워크의 이름에는 쓰지 않는다 |
| 클라이언트 도구 | 화면에서 도는 도구. 코드의 `client_tools`, `client_tool_calls`다. "화면"은 그것이 실행되는 곳을 말할 때만 쓴다 |
| 질문 | run이 밖에 청한 것 전체: 승인(`approval`), 입력, 클라이언트 도구 호출, 결과를 모르는 호출을 다시 실행할지(`retry`), 기다리지 않는 질문. "승인"은 `approval` 종류만 가리킨다. 답하면 도구 호출이 실행되는 질문은 `gates_call`이다 |
| 기억한 승인 | 사람이 "이 thread에서 계속"이나 "항상"으로 답해 남긴 승인(`st_grants`). 앱이 설정 화면에서 넣을 수도 있다. 묻는 코드가 내놓을 때만 고를 수 있고, agent, 키, 계정, 시킨 사람, thread로 맞춘다. gate의 거절을 넘지 못한다 |
| interrupt | wire에 AG-UI interrupt로 나가는 질문. 기다리는 질문(승인, 입력)이 그렇다. 답이 오면 그 agent의 다음 run이 이어 간다 |
| 열린 | 상태가 `pending`인 것. "열린 질문"은 아직 답이 없는 질문이다 |
| 시킨 사람 | run을 시킨 사람(`requested_by`). 도구는 그 사람으로 실행한다 |
| 줄 선 run | 시작을 기다리는 run(`queued`). thread, agent, 시킨 사람마다 하나다 |
| 도는 run | 지금 돌고 있는 run(`running`). thread마다 하나다 |
| 숨은 메시지 | 앱이 run에 더한 메시지. 그 agent만 읽고 사람의 화면에는 나오지 않는다 |
| handle | `run()`이 돌려주는 `RunHandle`. run의 id와 상태를 갖고, `wait()`로 끝을 기다릴 수 있다 |
| 쓰기 주기 | 실행부가 쌓인 이벤트를 묶어 DB에 쓰는 주기(`flush_interval`). 이벤트는 쓰인 뒤에야 화면에 나간다 |
| run 요약(run summary) | 끝난 run이 무엇이었는지 요청과 응답을 잘라 적은 것. 다른 thread에 전하는 재료다 |
| 압축(compaction) | 긴 대화의 앞부분을 압축 요약으로 대신하는 것. 메시지는 지우지 않는다. 꾸밈 없는 "요약"은 쓰지 않는다 |
| agent 스냅숏, 대화 스냅숏 | agent 스냅숏은 run이 시작할 때 조립된 agent를 적어 둔 것이고, 대화 스냅숏은 사람이 보는 대화 전체(`snapshot()`, `MESSAGES_SNAPSHOT`)다. 스냅숏에는 언제나 이 꾸밈말을 붙인다 |
| 순번 | thread 안의 번호. 메시지와 이벤트가 따로 센다. 그것 자신의 순번은 `seq`다(`StoredMessage.seq`는 메시지 순번, `Frame.seq`는 이벤트 순번). 다른 것을 가리키는 `*_seq`는 메시지 순번이고, 이벤트 순번이면 이름에 `event`가 붙는다. `last_`로 시작하면 그 순번까지 포함이다 |
| 담당(lease) | run을 돌리는 pod는 어느 시각까지 그 run을 맡는다고 적어 두고, 살아 있는 동안 그 시각(담당 기한)을 계속 뒤로 미룬다. 기한이 지나면 다른 pod가 run을 인계받는다. 코드의 이름은 `lease_owner`, `lease_until`, `lease_duration`이다 |
| 인계(takeover) | pod가 다른 pod의 run을 맡아 이어 가는 것. agent 사이에 일을 넘기는 것은 "넘기기(handoff)"라고 부른다 |
| 따라잡기 이벤트 | run 중간에 붙은 화면이 먼저 받아 지금 상태를 따라잡게 하는 이벤트. 코드 이름은 `catch_up`이다 |
| 감싸는 run | run이 아닌 소식(사람의 메시지 같은 것)을 싣는 run. wire에서만 run이고 `st_runs`에는 없다 |
| 한가하다 | thread에 도는 run이 없고, 지금 시작할 수 있는 줄 선 run이 없고, 끝난 run의 observer를 모두 한 번씩 불러 본 상태. `until_idle`은 이때 끝난다 |
| 쓰다 만 메시지 | run이 중지되거나 인계될 때 화면에 나간 데까지만 저장된 메시지. wire에서는 `metadata.stonetread.incomplete`다 |
