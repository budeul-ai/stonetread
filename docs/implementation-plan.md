# 구현 계획

설계를 코드로 옮기는 순서, 단계마다 만드는 것과 시험, 단계가 끝나는 때, 그리고 일하는 방식.

이 쪽은 구현을 맡는 세션과 그 세션이 지시서를 써서 맡기는 구현자가 보고 일하는 곳이다. 설계를 다시 적지 않는다.
규칙마다 그것이 적힌 설계 문서의 절을 가리킨다. 지금 어디까지 확인했는지는 [지금 어디까지 왔나](status.md)에
있다.

**어디까지 했나(2026-11-17, `main`의 `2e3f022`).** 0단계부터 8단계까지 끝났고, 2026-11-16에 사용자가 정한 여섯 가지도 구현했다. 9단계(Python 바인딩)는 사용자가
2026-11-16에 멈췄고, 10단계(Agent Navigator 서버)는 시작하지 않았다. 단계가 끝난 뒤에 검토 셋(단순하게 하기, 승인을
이어 가는 논리의 구조, 성능)과 dogfooding을 했다. 수는 [status.md](status.md#구현)에 있다. 스키마는 `crates/stonetread-store/migrations/0001_init.sql`(6차 초안)이고 그 검사는
`crates/stonetread-store/tests/schema_checks.sql`(29묶음)이다.

## 1. 일하는 방식

2026-11-15에 사용자가 정한 방식이다. 다시 해석하지 않는다.

- **설계 문서가 기준이다.** 설계에 없는 동작은 구현하는 쪽이 정하지 않는다. 멈추고 묻는다. 답은 먼저 설계
  문서에 적고, 그다음 구현한다.
- **누가 무엇을 하는가.** 메인 세션(Claude Fable 5.2)이 설계의 결정, 검토, 분석을 한다. 일마다 지시서를 쓴다:
  범위, 고칠 파일, 타입과 trait의 모양, 통과해야 할 시험, 범위 밖인 것. 결과는 메인 세션이 직접 확인한다: diff를
  읽고, 시험을 돌리고, 설계와 견준다. 구현과 문서 쓰기는 Claude Opus 5.5의 subagent가 xhigh effort로 한다. 그보다
  낮은 모델은 코드도 문서도 쓰지 않는다. 예외는 웹 페이지 읽기 같은 단순한 조회뿐이다.
- **가장 어려운 곳은 시험부터 쓴다.** 다음 곳은 지시서를 내보내기 전에 메인 세션이 시험할 경우를 적는다: 담당과
  인계, 쓰기 확인, 답의 트랜잭션, run 밖의 소식, 승인된 호출을 실행 직전에 다시 보기. 같은 곳이 논리 오류로 두 번
  돌아오면 메인 세션이 직접 구현한다.
- **crate 하나씩.** 구현자는 서로 다른 crate에서만 동시에 일한다. 이 작업 공간에서는 git worktree를 쓰지 않는다.
- **시험이 계약이다.** 저장부는 두 저장소보다 먼저 쓰는 계약 시험과 SQL 검사 29묶음이다. 실행부는 메모리 저장소와
  정해 둔 응답을 내는 모델(`ScriptedProvider`)로 도는 시나리오다. `docs/examples/`의 쪽마다 통합 시험이 된다.
  `conformance/agui-client/`의 AG-UI 클라이언트 탐침은 출력부가 바뀔 때마다 다시 돌린다.
- **단계는 늘 같은 방식으로 끝난다.** 그 단계의 시험이 메인 세션이 돌렸을 때 통과한다. [status.md](status.md)를
  고친다: 무엇을 확인했는지, 무엇이 "확인하지 못한 것"과 "구현할 때 정하는 것"에서 빠졌는지. 사용자에게 무엇을
  만들었고 무엇을 만들지 않았는지 알린다.
- **commit, branch, push는 사용자가 정한다.** 묻지 않고 push하거나 merge하지 않는다. 시작할 때 확인할 제안:
  단계마다 branch 하나, 그 단계의 시험이 통과하면 commit, 사용자가 말하면 merge.
- **구현은 사용자가 시작하라고 할 때 시작한다.**

## 2. 단계

순서는 2026-11-15에 사용자가 확인했다([status.md](status.md#구현을-시작하면)). 모든 부분이 `stonetread-core`를
쓰고, 부분끼리는 core의 trait으로만 만나며, 조립은 `Runtime`이 한다([전체 구조](design/overview.md#crate)).

```
 0 준비
   |
 1 stonetread-core
   |
   +---------------------> 8 stonetread-mcp (엔진을 거치는 시험은 4 뒤)
   |
 2 저장부
   |
 3 run lifecycle
   |
 4 agent loop
   |
 5 ag-ui-rust 최종판 검토 (2026-11-16에 138a1e0에 견주어 끝냈다)
   |
 6 출력부
   |
 7 Runtime과 stonetread::testing
   |
   +---------------------> 9 Python 바인딩
   |
 10 Agent Navigator 서버 (결정 15가 먼저)
```

5가 ag-ui-rust를 기다리는 동안 8과 9의 일부를 먼저 할 수 있다. 저장부와 실행부는 5를 기다리지 않는다. 5는
2026-11-16에 끝났다.

| 단계 | 만드는 것 | 기대는 것 | 끝나는 때 | 상태 |
| --- | --- | --- | --- | --- |
| 0. 준비 | 빌드되는 작업 공간, 녹색 CI, MySQL과 모델 키 | 없다 | 작업 공간이 빌드되고 CI가 녹색이며, 빈 데이터베이스에서 SQL 검사 29묶음이 통과한다 | 끝났다 |
| 1. `stonetread-core` | 공통의 타입과 trait. `Store`와 `Toolset`의 메서드 | 0 | core의 시험이 통과하고, 다른 crate가 core의 trait으로 만날 수 있다 | 끝났다 |
| 2. 저장부 | 계약 시험, `MemoryStore`, `MysqlStore` | 1 | 계약 시험이 두 저장소에서 통과하고, 두 연결의 경우가 MySQL에서 통과한다 | 끝났다 |
| 3. run lifecycle | `RunQueue`, `Lease`, `RunWriter`, `OutputThrottle`, `ObserverDispatcher` | 2 | 한 데이터베이스에 붙은 runtime 둘의 시나리오가 통과한다 | 끝났다 |
| 4. agent loop | `RunLoop`, `ContextBuilder`, `Compactor`, `RunSummarizer`, `ToolExecutor`, `Questions` | 3 | 정해 둔 모델로 도는 시나리오가 통과한다 | 끝났다 |
| 5. ag-ui-rust 최종판 검토 | 만드는 것은 없다. 출력부와 인계를 최종판과 견주고 설계 문서를 고친다 | 4, ag-ui-rust의 작업이 끝나는 것 | 고친 설계 문서를 사용자가 보았다 | 끝났다 |
| 6. 출력부 | `agui`, `EventTailer`, `ThreadProjection`, `Subscriptions`, SSE | 4, 5 | 출력부의 시험과 클라이언트 탐침이 실제 출력에 대해 통과한다 | 끝났다 |
| 7. `Runtime`과 `stonetread::testing` | crate `stonetread`, 시험용 도구들, 예제의 통합 시험 | 6 | 예제 쪽마다의 통합 시험이 통과한다 | 끝났다 |
| 8. `stonetread-mcp` | `McpToolset` | 1. 엔진을 거치는 시험은 4 | 두 판의 MCP 서버를 프로세스 안에 띄운 시험이 통과한다 | 끝났다 |
| 9. Python 바인딩 | `stonetread-py` | 7 | 같은 시나리오가 두 API로 통과한다(pytest) | 2026-11-16부터 멈춰 있다 |
| 10. Agent Navigator 서버 | 서버의 첫 엔드포인트, 웹의 wire 이름 | 7, 결정 15 | 지시서를 쓸 때 정한다 | 시작하지 않았다 |

### 0. 준비

**만드는 것.**

- 작업 공간이 빌드되고 CI(`.github/workflows/ci.yml`)가 지금 있는 것에 대해 녹색이다. 시험 crate 셋
  (`stonetread-store`, `stonetread-agui`, `stonetread-engine`)은 그 단계가 올 때까지 빌드에서 뺐다(루트
  `Cargo.toml`의 `exclude`). 빌드에 남은 것은 core, `stonetread-model-provider`, crate `stonetread`다.
- MySQL은 `compose.yaml`로 띄운다. 이미지는 스키마를 확인한 판 `mysql:9.7.4`로 고정했다.
  `scripts/schema-checks.sh`가 빈 데이터베이스에서 검사 29묶음을 돌린다.
- 모델 키는 환경 변수 `QWEN_API_KEY`, `QWEN_BASE_URL`에서 읽는다([실행부](design/runtime.md#모델-제공자)).
  저장소에 적지 않는다.
- 시험 코드의 이름은 그 코드를 살리거나 다시 쓰는 단계에서 설계의 이름으로 바꾼다. 그전에는 바꾸지 않는다.

**살리는 것과 다시 쓰는 것.** 이 단계에서는 고치지 않는다. [시험 구현의 상태](status.md#시험-구현의-상태)에 있다.

**시험.** `cargo build`, `cargo test`, CI. 빈 데이터베이스 `st_check`에 마이그레이션을 올리고
`schema_checks.sql`을 `mysql --force`로 돌린다([저장부](design/storage.md#확인한-것)).

**끝나는 때.** 위의 셋이 메인 세션이 돌렸을 때 통과한다. 0단계는 끝났다.

**정한 것.** MySQL의 이미지는 `mysql:9.7.4`로 고정했다. CI에는 저장부의 시험이 MySQL을 필요로 하는 2단계에서
MySQL을 넣는다.

### 1. `stonetread-core`

**만드는 것.** 모든 부분이 함께 쓰는 어휘다([전체 구조](design/overview.md#crate)).

| 무엇 | 설계가 정의하는 곳 |
| --- | --- |
| id, `Message`, 내부 이벤트 `RunEvent` | [전체 구조](design/overview.md#crate), [API: 메시지, run, 구독](design/api.md#메시지-run-구독) |
| `Agent`, `Tool`, 스킬(`Skill`) | [API: agent](design/api.md#agent), [API: 도구](design/api.md#도구), [API: 스킬](design/api.md#스킬) |
| `Gate`(연다, 묻는다, 입력, 거절, 기억), `ToolCall`, `PendingQuestion`, `QuestionKind`, `Answer`, `Remember`, `Grant` | [API: 권한](design/api.md#권한), [실행부: gate와 승인](design/runtime.md#gate와-승인) |
| 정책 값 `ContextPolicy`, `OutputSpeed` | [API: 정책](design/api.md#정책), [실행부: 압축과 run 요약](design/runtime.md#압축과-run-요약-contextpolicy) |
| 부분 사이의 trait `Store`, `ModelProvider`, `EventTranslator` | [전체 구조: 부분 사이의 trait](design/overview.md#crate) |
| 앱이 구현하는 trait `AgentResolver`, `ContextSource`, `Toolset`, 그리고 실행부가 끝난 run을 알리는 `RunFinishedHandler`. 앱의 `RunObserver`는 `Runtime`을 받으므로 crate `stonetread`(7단계)에 있다 | [API: 앱이 끼어드는 자리](design/api.md#앱이-끼어드는-자리), [API: toolset](design/api.md#toolset), [기억과 context](design/memory.md) |
| 오류와 `ErrorCode` | [API: 오류](design/api.md#오류) |

**살리는 것과 다시 쓰는 것.** 살린다: 시험 코드의 id, 메시지, 이벤트, 모델, 도구. 뺀다: scope, 저널, 메모리에
관한 타입과 `Store`의 메서드. 더한다: 정책, 앱이 끼어드는 자리, 스킬과 권한의 타입
([시험 구현의 상태](status.md#시험-구현의-상태)).

**이 단계의 지시서에서 정한다.**

- `Store`의 메서드. [한 트랜잭션에 드는 것](design/storage.md#한-트랜잭션에-드는-것)의 줄이 메서드가 된다.
- `Toolset` trait의 메서드. 정했고 [스킬과 toolset](design/skills-and-toolsets.md#toolset-trait)에 적었다. 8단계에서
  `rmcp`에 붙여 보고 맞지 않으면 설계 문서를 먼저 고친다.

**시험.** id의 규칙(공백 없는 인쇄할 수 있는 ASCII 1~128자, 벗어나면 `INVALID_ID`, [저장부](design/storage.md#이름의-규칙)),
오류 코드가 [API: 오류](design/api.md#오류)의 표와 같은 것, 정책 값의 기본(`OutputSpeed::Unlimited` 등,
[run lifecycle](design/runtime.md#이벤트-쓰기와-속도)). 그 밖의 경우는 지시서를 쓸 때 정한다.

**끝나는 때.** core의 시험이 통과하고, 저장부와 실행부가 core의 trait만으로 서로를 부를 수 있다. 1단계는 끝났다.
시험 166개가 통과하고, 독립 검토가 찾은 34건은 모두 정했다(2026-11-16).

**닫는 것.** `Toolset` trait의 메서드(구현할 때 정하는 것). 닫았다.

**위험.** `Store`의 메서드가 트랜잭션의 단위와 어긋나면 2단계와 3단계가 그것을 메우려고 트랜잭션을 나누게 된다.
메서드 하나가 표의 한 줄이어야 한다.

### 2. 저장부

**만드는 것.** 계약 시험, 그다음 `MemoryStore`, 그다음 6차 초안에 맞춘 `MysqlStore`. 계약 시험은 두 저장소에
대해 돈다([전체 구조: 저장부](design/overview.md#저장부)).

**살리는 것과 다시 쓰는 것.** 다시 쓴다: 저장부 전체를 계약 시험부터. 메모리 저장소의 시험 코드는 1차 스키마의
계약이고, MySQL 저장소의 시험 코드는 컴파일되지 않는다([시험 구현의 상태](status.md#시험-구현의-상태)).

**시험.** 계약 시험은 아래에서 온다.

- [한 트랜잭션에 드는 것](design/storage.md#한-트랜잭션에-드는-것)의 줄마다: 요청, 시작, 단계의 시작, 단계, 쓰기
  주기, 끝, 답, run 밖의 소식, 중지, 만료.
- 저장부의 규칙: [쓰기 확인](design/storage.md#쓰기-확인), [질문](design/storage.md#질문),
  [tool call이 어떻게 허용됐는가](design/storage.md#tool-call이-어떻게-허용됐는가),
  [결과를 모르는 호출](design/storage.md#결과를-모르는-호출), [기억한 승인](design/storage.md#기억한-승인),
  [합쳐진 run](design/storage.md#합쳐진-run), [다른 run 뒤에 시작하는 run](design/storage.md#다른-run-뒤에-시작하는-run),
  [잠그는 순서와 다시 하기](design/storage.md#잠그는-순서와-다시-하기), [쓰기 주기](design/storage.md#쓰기-주기),
  [키](design/storage.md#키), [모델 호출과 압축](design/storage.md#모델-호출과-압축), [observer](design/storage.md#observer),
  [보관과 삭제](design/storage.md#보관과-삭제), [이벤트 지우기](design/storage.md#이벤트-지우기).
- [확인한 것](design/storage.md#확인한-것)의 29묶음. 각 묶음이 계약 시험 하나 이상이 된다: 1 UTC, 2 thread에 도는
  run 하나, 3 줄 선 run은 thread와 agent와 시킨 사람마다 하나, 4 run의 키, 5 쓰기 확인, 6 agent마다의 숨은 메시지,
  7 한 번만 답하기, 8 끝내는 트랜잭션, 9 다음 run의 시작, 10 agent마다의 압축, 11 때가 된 observer 행, 12 기다리지
  않는 질문, 13 합쳐진 run, 14 다른 run 뒤에 시작하는 run, 15 모델 호출이 읽은 범위, 16 지운 thread, 17 gate가
  거절한 호출, 18 답과 기억한 승인과 호출 상태의 한 트랜잭션, 19 기억한 승인이 맞추는 것, 20 살아 있는 행 하나,
  21 모든 thread와 누가 시키든, 22 기억한 승인으로 허용된 호출, 23 thread와 함께 지워지는 기억한 승인, 24 thread
  행이 말하는 도는 run, 25 "누가 시키든"의 컬럼, 26 결과를 모르는 호출, 27 이어 가는 run은 기다리지 않는다,
  28 thread로 찾는 이벤트 지우기, 29 넘긴 담당은 실패로 세지 않는다.
- 두 연결이 필요한 경우(MySQL): thread에 도는 run 하나, thread와 agent와 시킨 사람마다 줄 선 run 하나, 쓰기 확인,
  run 밖의 소식, 답의 트랜잭션, 기억한 승인의 조회와 `running`으로 두는 쓰기.

**끝나는 때.** 계약 시험이 `MemoryStore`와 `MysqlStore`에서 통과하고, SQL 검사 29묶음이 빈 데이터베이스에서
통과하고(실패해야 할 문장 10개), 두 연결의 경우가 MySQL에서 통과한다. 2단계는 하고 있다.

**위험.**

- run 밖의 소식은 thread 행의 잠금 아래에서 `running_run_id`를 읽어야 한다. 그냥 읽으면 REPEATABLE READ의
  스냅숏을 본다([설계 검토 4절의 1번](design/review.md#4-구현-전의-마지막-검토)).
- 잠그는 순서(run 행, 그다음 thread 행)와 1213, 1205의 다시 하기([저장부](design/storage.md#잠그는-순서와-다시-하기)).

**지시서를 쓸 때 정한다.**

- `MemoryStore`가 두 연결의 경주를 어떻게 보여 주는지. 계약 시험의 두 연결 경우를 메모리 저장소에서도 돌릴지.
- 마이그레이션을 거는 도구.

### 3. 실행부: run lifecycle

**만드는 것.** `RunQueue`, `Lease`, `RunWriter`, `OutputThrottle`, `ObserverDispatcher`
([전체 구조](design/overview.md#실행부-run-lifecycle), [실행부](design/runtime.md#run-lifecycle-누가-언제-도는가)).
그리고 `Questions`의 run 밖의 반이다: 답과 그 확인, 클라이언트 도구의 결과, 사람의 메시지, 만료, 중지. 이 단계의
소식과 중지의 시험이 답을 필요로 하고, 이 반은 agent loop에 기대지 않는다. run 안의 반은 4단계다.

**살리는 것과 다시 쓰는 것.** 다시 쓴다: 실행부. 시험 코드에는 저널 전달과 메모리 도구가 들어 있고 담당과 인계가
없다. 살린다: 시험 코드의 출력 속도 조절(pacer). 그 코드는 지금 `stonetread-agui`에 있고, 설계는
`OutputThrottle`을 실행부의 컴포넌트로 둔다([시험 구현의 상태](status.md#시험-구현의-상태)).

**시험.** 한 데이터베이스에 붙은 runtime 둘로 돈다. 아래의 각 줄이 시나리오 하나 이상이다.

- 줄 서기, 합치기, 줄 선 run이 받는 요청(스킬은 더하고, `starts_after`는 바꾸되 이어 가는 run이면 버리고, 앱의
  `run_id`는 `merged` 행으로 남는다)([run lifecycle](design/runtime.md#run-lifecycle-누가-언제-도는가),
  [합쳐진 run](design/storage.md#합쳐진-run)).
- `starts_after`: 앞의 run이 줄에 있거나 돌거나 기다리는 질문이 열린 동안 기다린다. `continues_run_id`가 있는
  run에는 `starts_after_run_id`가 없다([다른 run 뒤에 시작하는 run](design/storage.md#다른-run-뒤에-시작하는-run)).
- 담당 기한이 지난 뒤의 인계, 담당을 잃은 pod의 쓰기가 막히는 것, `max_attempts`(기본 5)와
  `TOO_MANY_ATTEMPTS`([담당과 인계](design/runtime.md#담당과-인계)).
- 쓰기 확인의 세 경우: 담당을 잃었다, 이미 쓴 묶음이다, 그 밖이다. 한 pod의 쓰기는 모두 `RunWriter` 하나를
  차례로 지난다([쓰기 확인](design/storage.md#쓰기-확인)).
- run 밖의 소식: 사람의 메시지는 `RunQueue`가, 답과 만료와 중지로 닫힌 질문은 `Questions`가 쓴다. 도는 run이
  있으면 그 안에, 없으면 감싸는 run으로([출력부: run이 아닌 소식](design/output.md#run이-아닌-소식)). `Questions`의
  run 안의 반과 권한의 경우들은 4단계에서 시험한다.
- 중지와 그것이 닫는 것: 열린 기다리는 질문, `awaiting_approval`, `awaiting_client`, `approved`인 호출. 질문으로 끝난
  run의 중지([run lifecycle](design/runtime.md#run-lifecycle-누가-언제-도는가)).
- 종료: `shutdown_timeout`(기본 20초) 안에서 받고 있는 모델 응답과 실행 중인 도구를 기다리고, 담당을 내려놓는다.
- 주기적으로 찾는 것: 시작할 수 있는 run, 담당 기한이 지난 run, 만료, 이벤트 지우기
  ([주기적으로 찾는 것](design/storage.md#주기적으로-찾는-것)).
- 끝난 run 알리기: 적어도 한 번, 합쳐진 run은 한 번만([observer](design/storage.md#observer)).
- 쓰기 주기(기본 100ms)와 속도(`OutputSpeed`, `max_lag`)([이벤트 쓰기와 속도](design/runtime.md#이벤트-쓰기와-속도)).

**끝나는 때.** 위의 시나리오가 메모리 저장소와 MySQL에서 통과한다. 인계의 시나리오는 MySQL에서 runtime 둘로
통과한다.

**위험.** 시계. 담당 기한은 DB의 시계로만 잰다. 시험에서 기한이 지나기를 기다리는 시간을 줄이는 방법이
필요하다.

**지시서에서 정했다.** 3단계의 지시서는 정해졌고, 거기서 정한 것은 설계 문서에 적었다.

- `OutputThrottle`은 실행부(`stonetread-engine`)에 둔다.
- 시험의 시계: 엔진의 시계는 `Instant`에 저장소의 `ClockOffset`을 더한 것이라, 시험 하나가 저장소의 시계와 엔진의
  셈을 함께 옮긴다. 이 crate의 시험은 손으로 주기를 돌리는 것이 기본이다([담당과 인계](design/runtime.md#담당과-인계)).

### 4. 실행부: agent loop

**만드는 것.** `RunLoop`, `ContextBuilder`, `Compactor`, `RunSummarizer`, `ToolExecutor`, `Questions`
([전체 구조](design/overview.md#실행부-agent-loop), [실행부](design/runtime.md#agent-loop-run-하나가-무엇을-하는가)).

**살리는 것과 다시 쓰는 것.** 다시 쓴다(실행부). `stonetread-model-provider`는 그대로 쓴다.

**시험.** `ScriptedProvider`와 메모리 저장소로 돈다.

- 단계와 단계마다 읽는 것: 자기에게 온 입력이 있을 때만 경계를 올리기, 같은 사람의 줄 선 run을 합치기,
  `read_messages_while_running(false)`, `max_steps`, 마지막 응답 중에 온 입력을 잃지 않기
  ([도는 run에 온 입력](design/mid-run-input.md), [실행부](design/runtime.md#agent-loop-run-하나가-무엇을-하는가)).
- context 만들기: 남의 말은 이름을 붙인 user, 남의 tool call과 생각은 빼기, 도구 호출과 결과를 한 덩어리로, 결과
  없는 호출에 대신할 결과, 쓰다 만 메시지는 읽지 않기, 숨은 메시지, 스킬 목록, 압축 요약.
- gate와 그 결합: 도구나 toolset의 gate, 그다음 앱의 gate, 더 엄한 쪽이 이긴다. 거절, 앱의 gate는 조이기만 하기,
  실패하면 거절, 입력이 승인을 겸하기, 클라이언트 도구와 프레임워크의 도구에는 거절만
  ([gate와 승인](design/runtime.md#gate와-승인), [권한](design/permissions.md)).
- 기다리는 질문과 기다리지 않는 질문, 그리고 답을 읽는 run(시킨 사람이 같은 run만)
  ([도는 run에 온 입력](design/mid-run-input.md), [설계 검토 4절의 7번](design/review.md#4-구현-전의-마지막-검토)).
- 도구가 남기는 질문의 두 모양과 키 `<tool call 키>:q<n>`(검토 14번).
- `may_answer`의 두 길(`receive`의 `resume`과 `answer()`), 기본 규칙(`gates_call`), 보는 차례(열려 있는가,
  답해도 되는가, 기억을 내놓았는가), `Received.skipped_answers`, `ANSWER_NOT_ALLOWED`, `REMEMBER_NOT_OFFERED`
  ([누가 답할 수 있는가](design/runtime.md#누가-답할-수-있는가)).
- 기억한 승인: 다섯 가지 맞추기, 시킨 사람이 없는 run, `.remember_expires_in(d)`, 거두기가 바로 앞에 커밋된 경우
  ([기억한 승인](design/runtime.md#기억한-승인)).
- 실행 직전의 다시 보기 넷: 도구, 입력 schema, 계정, gate의 차례. 다시 묻지 않기
  ([실행 직전에 다시 본다](design/runtime.md#실행-직전에-다시-본다)).
- 결과를 모르는 호출과 `retry` 질문: `retries`, `idempotent`, `allowed_by`에 따른 길, 상태의 길, 거절과 만료
  ([결과를 모르는 호출](design/storage.md#결과를-모르는-호출)).
- 만료: 승인, gate가 물은 입력, `retry`의 만료가 호출을 `expired`로 두고 모델에게 알리고 run을 이어 가게 하기,
  `question_timeout`.
  클라이언트 도구 호출과 기다리는 `ask_user`의 만료는 run을 줄 세우지 않고 그 agent의 다음 run이 읽는다.
- 클라이언트 도구와 그 시계: 열린 interrupt가 없을 때만 간다, interrupt가 생기면 멈추고 다시 처음부터
  ([실행부](design/runtime.md#agent-loop-run-하나가-무엇을-하는가)).
- 모델이 듣는 말: gate의 거절과 사람의 거절은 다른 문장, 지침 끝의 한 줄([모델이 듣는 말](design/runtime.md#모델이-듣는-말)).
- 스킬: 목록, 두 도구, 미리 싣기, 사람이 고르기, 지문이 바뀐 경우([스킬과 toolset](design/skills-and-toolsets.md#스킬)).
- 압축과 run 요약([압축과 run 요약](design/runtime.md#압축과-run-요약-contextpolicy), [기억과 context](design/memory.md)).

**끝나는 때.** 위의 시나리오가 통과하고, 인계를 지나는 시나리오(답이 온 호출, 결과를 모르는 호출)가 3단계의
runtime 둘로 통과한다.

**닫는 것.** 권한의 "확인하지 못한 것"에 있던 "gate, `may_answer`, 다시 보기는 설계다. 엔진이 아직 없어 돌려 보지
않았다". 엔진의 시험으로 닫혔다([권한: 확인한 것](design/permissions.md#확인한-것)).

**위험.** 다시 보기와 기억한 승인의 경주. 두 pod, 거두기, 만료가 겹치는 경우는 메인 세션이 시험을 먼저 적는다(1절).

**지시서에서 정했다.** 4단계의 지시서는 정해졌고, 거기서 정한 것은 설계 문서에 적었다.

- 모델에게 주는 문장은 엔진의 영어 상수다. 설계는 무엇을 알리는지만 정한다([모델이 듣는 말](design/runtime.md#모델이-듣는-말)).
- `Compaction::auto()`의 토큰 세기는 UTF-8 바이트의 3분의 1에 고정된 덧셈을 더한 것이다
  ([압축과 run 요약](design/runtime.md#압축과-run-요약-contextpolicy)).
- 결정 12: 실행하고 돌아온 호출의 결과는 누가 열었든 도구의 출력 그대로다. 누가 열었는지와 누가 승인했는지는 tool
  메시지와 그 이벤트의 `allowed_by`, `approved_by`(wire의 `metadata.stonetread.allowedBy`, `approvedBy`)에 싣는다.
  4단계는 처음에 `{"approved": true, "result": ..}`로 만들었고, 2026-11-16의 결정으로 바꿨다.

### 5. ag-ui-rust의 최종판에 견주어 다시 보기

**만드는 것은 없다.** 출력부와 인계를 다 만든 라이브러리가 주는 것과 견주고, 라이브러리가 대신하는 곳은 설계
문서를 고친다. 볼 것은 셋이다: 붙는 클라이언트의 따라잡기 이벤트, 다른 pod가 이어 가는 run을 두 번째
`RUN_STARTED` 없이 검증하기, HTTP 응답에 묶이지 않는 run([출력부](design/output.md#ag-ui-rust에서-쓰는-것)).

**끝났다(2026-11-16).** ag-ui-rust `main`의 `138a1e0`에 견주었다. 정한 것이다.

- 그 커밋을 git revision으로 고정해 쓴다. 낸 판이 그 커밋을 담으면 그 판으로 돌아간다.
- 쓰는 것: 타입과 값, 도는 run의 따라잡기(`RunProgress`, `Prelude`), 대화를 채우는 클라이언트 `Applier`, 시험의
  `EventVerifier`와 클라이언트 `Verifier`, 운영의 `verify`를 켠 `RunProgress`, 요청의 `decode_with_warnings`. 쓰지
  않는 것: `Runner`, `into_parts`, `continue_run`, 형이 있는 emitter, transformer, 라이브러리의 SSE 응답.
- 결정 4는 제안대로다.
- 구독의 새 규칙: 도는 run이 없는 `join`은 저장된 것에서 만들고 열린 interrupt를 질문에서 읽는다. `join`의 대화는
  도는 run의 이벤트로 채우고, 대화를 먼저 읽은 뒤 위치를 정한다. 다른 agent의 기다리는 질문이 열려 있으면 따라잡기 run을
  먼저 보낸다. `after(n)`은 n이 든 run의 `RUN_STARTED`가 지워졌으면 `join`이 되고, n이 run의 끝이면 따라잡기가 없다.
  `beginning`은 지운 범위 뒤의 첫 `RUN_STARTED`부터다. 따라잡기 run의 id는 thread와 위치에서 정해진다.
- 운영의 확인은 알리기만 한다. 인계의 닫는 차례는 그 라이브러리의 것이다.
- core에 둘이 더해진다: `run_event`가 `RunScope`(run의 글쓴이)를, `read_back`이 `ReadBackBase`(차이의 바탕)를
  받는다. Part B의 이름 바꾸기와 함께 하고, 3단계의 인계 코드가 그것을 쓴다.

**끝나는 때.** 고친 설계 문서를 사용자가 보았다.

**닫는 것.** status.md의 "남은 일"(ag-ui-rust의 최종판에 맞춰 다시 보기). 닫았다.

### 6. 출력부(`stonetread-agui`)

**먼저 core에.** `EventTranslator::run_event`가 run의 글쓴이를 받고(`RunScope`), `read_back`이 차이의 바탕을
받는다(`ReadBackBase`). 둘 다 3단계의 인계에 닿으므로 그 코드가 굳기 전에 한다.

**만드는 것.** 요청 읽기(`receive`), 번역(`EventTranslator`), `EventTailer`, `ThreadProjection`(따라잡기 이벤트),
`Subscriptions`, SSE([전체 구조: 출력부](design/overview.md#출력부), [출력부](design/output.md)).

- 시험 코드의 번역을 새 core의 `EventTranslator`(`run_event`, `news`, `read_back`)로 옮긴다: `metadata.stonetread`,
  `QuestionCard`, 앞의 값이 있는 `State`는 차이로.
- `receive`의 decode는 `decode_with_warnings`로 하고, 경고는 `tracing`으로 보낸다.
- 지켜보는 thread마다 `ThreadProjection` 하나: `RunProgress`(저장된 대화로 먼저 채우고 `verify`를 켠다)와
  `Applier`(저장된 activity와 thread의 공유 상태로 시작한다)에 도는 run의 이벤트를 순번대로 준다. 시작하는 방법마다의
  따라잡기를 [구독](design/output.md#시작하는-방법)의 규칙대로 만든다. 확인은 알리기만 한다.
- SSE는 시험 코드의 `sse.rs`(`id:`가 순번이다)에서 가져오고, Hub는 계획대로 다시 쓴다.
- Cargo: 의존 한 줄(git revision `138a1e0`), `stonetread-agui`의 기능(`server`, `sse`, `verify`, `client`, `axum`),
  `deny.toml`의 git 허용과 revision 요구.

**살리는 것과 다시 쓰는 것.** 살린다: 시험 코드의 AG-UI 변환과 SSE. 다시 쓴다: Hub. 순번을 메모리에서 주는
구조다([시험 구현의 상태](status.md#시험-구현의-상태)). 시험 코드는 `138a1e0`에서도 그대로 통과한다. 바뀌는 것은
라이브러리가 아니고 새 core다.

**시험.**

- [표준 클라이언트가 스트림에 요구하는 것](design/output.md#표준-클라이언트가-스트림에-요구하는-것)의 줄마다.
- 구독의 세 시작(`join`, `after(n)`, `beginning`)과 따라잡기 이벤트, 지워진 범위의 `after(n)`이 `join`이 되기,
  `until_idle`과 한가함의 정의([구독](design/output.md#구독)).
- run 밖의 소식의 표([run이 아닌 소식](design/output.md#run이-아닌-소식)), 질문 카드, 승인과 `retry`의 wire
  ([승인 질문이 싣는 것](design/output.md#승인-질문이-싣는-것)), 답한 카드가 다른 화면에서 바로 닫히기, 인계받았을 때의
  화면([pod가 run을 인계받았을 때](design/output.md#pod가-run을-인계받았을-때)).
- `conformance/agui-client/`의 탐침(q01~q15)을 실제 출력에 대해 돌린다. `resume`에 `remember`를 싣는지 보는 탐침을
  하나 더한다([출력부](design/output.md#승인-질문이-싣는-것)).
- 따라잡기의 시작마다 하나씩: 구독자의 스트림을 Rust 검증기 둘로 보고, 처음부터 지켜본 화면이 가진 것과 견준다.
  thread의 기록 전체를 검증기 하나로 본다.
- Rust가 만든 스트림을 표준 클라이언트에 다시 넣는 탐침을 `conformance/agui-client`에 더한다(따라잡기의 모양,
  `RUN_STARTED`를 넘는 interrupt).

**끝나는 때.** 위의 시험과 탐침이 메인 세션이 돌렸을 때 통과한다.

**닫는 것.** 표준 클라이언트가 `resume`에 `remember`를 실어 보내는지([권한](design/permissions.md#확인하지-못한-것)).

**지시서를 쓸 때 정한다.** 5단계에서 정한 것 밖의 것. 대화를 채우는 것은 `Applier`이고, `Applier`가 나타내지 못하는
경우가 나오면 알린다. 따라잡기 run의 id의 정확한 모양은 지시서가 준다.

### 7. `Runtime`과 `stonetread::testing`

**만드는 것.** 앱이 쓰는 crate `stonetread`(지금은 비어 있다), `Runtime`과 그 builder, `stonetread::testing`의
`ScriptedProvider`, `ScriptedToolset`, `run_start`, `observers_delivered`([API: Runtime](design/api.md#runtime),
[API: 테스트용](design/api.md#테스트용)).

**시험.** `docs/examples/`의 쪽마다 통합 시험이 된다: [가장 작은 예제](examples/quickstart.md),
[도구와 승인](examples/tools.md), [HTTP 서버에 붙이기](examples/server.md), [앱의 기억 정책](examples/memory.md),
[여러 agent가 있는 thread](examples/multi-agent.md), [클라이언트 도구](examples/client-tools.md),
[운영](examples/operations.md), [앱 테스트하기](examples/testing.md), [스킬과 toolset 쓰기](examples/skills-and-toolsets.md).

**끝나는 때.** 예제 쪽마다의 통합 시험이 통과한다.

**지시서를 쓸 때 정한다.** 예제가 쓰는 HTTP 서버(axum)를 시험에서 어떻게 띄울지. toolset 예제의 시험은 8단계가
끝난 뒤에 돌릴지.

### 8. `stonetread-mcp`

**만드는 것.** `rmcp` 위의 `McpToolset`([스킬과 toolset](design/skills-and-toolsets.md#toolset),
[API: toolset](design/api.md#toolset)).

- 두 판: 2026-07-28을 먼저 쓰고 2025년 판으로 내려가기, Streamable HTTP만([MCP에서 쓰는 것](design/skills-and-toolsets.md#mcp에서-쓰는-것)).
- 세션은 pod 안에서만, 저장하지 않기, 세션이 없어졌다는 답에 한 번 더 보내기.
- 도구 목록의 캐시(`ttlMs`, `cacheScope`, 기본 5분, `.tool_list_ttl(d)`)와 그 키(주소, 고정 헤더, 계정의 이름표, 인증
  정보의 지문).
- 고정 헤더(`.header(name, value)`), 호출마다의 인증 정보(`.credentials(f)`).
- 실패의 규칙: `TOOLSET_UNAVAILABLE`과 `unknown`의 갈림, `TOOLSET_UNAUTHORIZED`(401에 한 번 더),
  `TOOLSET_TOOL_CHANGED`, `TOOL_NAME_CONFLICT`, 결과의 모양과 크기 한도
  ([규칙](design/skills-and-toolsets.md#규칙)).

**시험.** `rmcp`로 프로세스 안에 띄운 MCP 서버를 두 판으로 돌린다.

**끝나는 때.** 위의 시험이 통과하고, 엔진을 거치는 시나리오(승인, 다시 보기의 schema, 결과를 모르는 호출)가 4단계
뒤에 통과한다. crate는 만들었고, 두 판의 서버에 대해 그것만으로 시험 83개가 통과한다(2026-11-16). 엔진을 거치는
시나리오가 남았다.

**닫는 것.** "구현할 때 정하는 것" 가운데 `rmcp`의 셋: 호출마다 토큰을 주는 방법, "보내지 못했다"와 "보낸 뒤에
실패했다"를 가르는 것과 호출마다의 시간 한도, 요청 헤더를 싣는 방법
([스킬과 toolset](design/skills-and-toolsets.md#구현할-때-정하는-것)). 1단계에서 정한 `Toolset`의 메서드를 여기서
다시 본다. 실제 MCP 서버에 붙여 보지 않은 것. 앞의 넷은 닫았다([`rmcp` 위에서](design/skills-and-toolsets.md#rmcp-위에서)).
실제 MCP 서버는 아직 열려 있다.

**위험.** `rmcp`가 토큰을 전송의 설정에 고정한다. 토큰마다 클라이언트를 하나 두는 것으로 풀었고, 설계의 열쇠가
원래 그것을 바랐으므로 설계 문서는 바뀌지 않았다.

**지시서를 쓸 때 정한다.**

- 실제 서비스(Notion, GitHub, Slack)에 붙여 볼지와 그 계정. 아직 정하지 않았다.
- 규격의 취소, 진행 알림, 페이지 나누기, tasks 확장 가운데 첫 구현이 따라야 할 것. 정했다: 취소와 페이지 나누기는
  따르고, 진행 알림, tasks 확장, `input_required`, 구독은 따르지 않는다.

### 9. Python 바인딩(`stonetread-py`)

**2026-11-16부터 멈춰 있다.** 사용자가 Rust API에 힘을 모으려고 멈췄다. 있는 것과 남은 목록은
[status.md](status.md#python-바인딩)와 `crates/stonetread-py/README.md`에 있다.

**만드는 것.** 도구, `AgentResolver`, `ContextSource`, `RunObserver`, 앱의 gate와 `may_answer`를 Python 함수로
쓰는 바인딩([API: Python에서 구현할 수 있는 것](design/api.md#python에서-구현할-수-있는-것)). maturin으로 빌드한다
(`Cargo.toml`).

**시험.** 같은 시나리오를 Rust와 Python의 두 API로 돌린다(pytest).

**끝나는 때.** 두 API의 시나리오가 같은 결과로 통과한다.

**지시서를 쓸 때 정한다.** 5단계를 기다리는 동안 먼저 할 수 있는 부분이 어디까지인지. 같은 시나리오를 두 API로
어떻게 나눠 적을지.

### 10. Agent Navigator 서버

**먼저.** 결정 15: 서버의 저장소와 crate의 이름([결정 기록](design/decisions.md#결정이-필요한-것)).

**만드는 것.** 서버의 첫 엔드포인트([HTTP 서버에 붙이기](examples/server.md)). 웹은 서버가 새 wire 이름
(`metadata.stonetread` 아래)을 내보내기 시작할 때 함께 바꾼다([결정 기록: M](design/decisions.md#e부터-m까지)).

**닫는 것.** 답할 수 없는 사람의 화면이 승인 카드와 입력을 어떻게 둘지
([권한](design/permissions.md#확인하지-못한-것)). CopilotKit이 activity 메시지를 질문 카드로 그리는 것과, run이 도는
중에 입력창이 보내기를 막는지([도는 run에 온 입력](design/mid-run-input.md#확인한-것과-못-한-것)).

**지시서를 쓸 때 정한다.** 첫 엔드포인트의 범위와 끝나는 때.

## 3. 단계마다 닫는 것

"확인하지 못한 것"과 "구현할 때 정하는 것"의 항목마다 어느 단계가 닫고 무엇으로 보이는지다.

| 항목 | 어디에 적혀 있나 | 닫는 단계 | 무엇으로 보이나 |
| --- | --- | --- | --- |
| `Toolset` trait의 메서드 | [status.md](status.md#구현할-때-정하는-것), [스킬과 toolset](design/skills-and-toolsets.md#구현할-때-정하는-것) | 1(정한다), 8(다시 본다). 닫았다 | core의 trait, `McpToolset`이 그것을 구현하는 것 |
| `rmcp`로 호출마다 토큰을 주는 방법 | 같은 곳 | 8. 닫았다 | 프로세스 안의 MCP 서버에 토큰 둘로 호출하는 시험 |
| `rmcp`의 오류가 "보내지 못했다"와 "보낸 뒤에 실패했다"를 가르는지, 호출마다의 시간 한도 | 같은 곳 | 8. 닫았다 | 연결이 안 되는 서버와 답하지 않는 서버에 대한 시험 |
| `rmcp`로 요청 헤더를 싣는 방법 | 같은 곳 | 8. 닫았다 | 서버가 받은 헤더를 보는 시험 |
| ag-ui-rust의 최종판에 맞춰 출력부와 인계를 다시 보기 | [status.md](status.md) | 5. 닫았다 | 고친 설계 문서 |
| gate, `may_answer`, 다시 보기는 설계이고 돌려 보지 않았다 | [권한](design/permissions.md#확인한-것) | 4. 닫았다 | 엔진의 시험, 예제 쪽의 시험, 엔진을 거치는 MCP의 시험 |
| 표준 클라이언트가 `resume`에 `remember`를 실어 보내는지 | [출력부](design/output.md#승인-질문이-싣는-것) | 6. 닫았다 | `conformance/agui-client`의 탐침 `q16`: 그대로 온다 |
| 답할 수 없는 사람의 화면이 카드와 입력을 어떻게 둘지 | [권한](design/permissions.md#확인하지-못한-것) | 10 | 웹의 결정과 화면. 프레임워크가 정할 일이 아니다 |
| OpenBot의 승인 서버는 공개되어 있지 않다 | [권한](design/permissions.md#확인하지-못한-것) | 열린 채 남는다 | 남의 코드를 읽은 방법에 대한 적음이라 닫을 일이 없다 |
| 실제 MCP 서버에 붙여 보지 않았다 | [스킬과 toolset](design/skills-and-toolsets.md#확인한-것과-못-한-것) | 8은 프로세스 안의 서버를 두 판으로만 닫았다. 실제 서비스는 열린 채 남는다 | 실제 서비스에 붙여 본 것. 계정이 필요하다 |
| GitHub과 Slack의 서버가 2026-07-28 판을 말하는지 | 같은 곳 | 8, 실제 서비스에 붙일 때만 | 실제 서비스에 붙여 본 판. 계정이 없으면 열린 채 남는다. R2로 말하지 않아도 된다 |
| 규격의 취소, 진행 알림, 페이지 나누기, tasks 확장 문서를 읽지 않았다 | 같은 곳 | 8(지시서를 쓰기 전에 읽는다). 닫았다. tasks 확장의 본문은 읽지 않았다 | 읽은 것과 첫 구현이 따를 것을 설계 문서에 적은 것 |
| Qwen이 도구 schema 수십 개를 받을 때의 한도와 비용 | 같은 곳 | 열린 채 남는다. 잴 단계가 정해지지 않았다 | 실제 모델에 대한 측정. 키가 필요하다 |
| CopilotKit이 activity 메시지를 질문 카드로 그리는 것 | [도는 run에 온 입력](design/mid-run-input.md#확인한-것과-못-한-것) | 10 | 웹의 화면 |
| CopilotKit의 입력창이 run이 도는 중에 보내기를 막는지, 막는다면 푸는 방법 | 같은 곳 | 10 | 웹의 화면 |
| pod와 DB 사이의 네트워크 왕복을 넣은 쓰기 시간 | [실행부](design/runtime.md#이벤트-쓰기와-속도) | 열린 채 남는다 | 운영 환경에서 다시 잰다. 구현의 단계에는 운영 환경이 없다 |

## 4. 확인하는 방법

| 무엇을 | 무엇으로 | 언제 |
| --- | --- | --- |
| crate마다의 단위 시험 | `cargo test` | 단계마다, 지시서의 결과를 받을 때마다 |
| 스키마 | 빈 데이터베이스 `st_check`에 마이그레이션을 올리고 `schema_checks.sql`을 `mysql --force`로 | 0단계, 그리고 마이그레이션이 바뀔 때마다 |
| 저장소의 계약 | 계약 시험을 `MemoryStore`와 `MysqlStore`에. MySQL에서는 두 연결 | 2단계부터 |
| 담당과 인계 | 한 데이터베이스에 붙은 runtime 둘 | 3단계부터 |
| agent loop | 메모리 저장소와 `ScriptedProvider`의 시나리오 | 4단계부터 |
| AG-UI 클라이언트 | `conformance/agui-client/run-all.sh` | 6단계부터, 출력부가 바뀔 때마다 |
| 예제 | 예제 쪽마다의 통합 시험 | 7단계부터 |
| MCP | `rmcp`로 프로세스 안에 띄운 서버, 두 판 | 8단계 |
| 실제 모델 | Qwen Cloud에 대한 짧은 시험. 키(`QWEN_API_KEY`)가 있어야 하고, 하지 않아도 된다 | 사용자가 원할 때 |
| Python 바인딩 | pytest | 9단계 |

## 5. 구현을 시작할 때 사용자와 정할 것

- **branch와 commit.** 정했다: 2026-11-16부터 일은 branch `implement-framework`(draft PR #1)에 push해 CI가 돌게 했고,
  사용자가 말해 `main`에 올렸다(`2e3f022`).
- **결정 15.** 서버의 저장소와 그 crate의 이름, 서버를 언제 시작할지([결정 기록](design/decisions.md#결정이-필요한-것)).
- **ag-ui-rust의 작업이 언제 끝날지.** 정했다: `main`의 `138a1e0`을 쓰고, 낸 판이 그것을 담으면 그 판으로 돌아간다.
- **0단계의 시험 crate.** 정했다: 시험 crate 셋을 그 단계까지 빌드에서 뺐다.

이 쪽에 없는 것: 걸리는 시간의 어림, 사람을 나누는 계획, 프레임워크와 서버의 첫 엔드포인트 밖의 제품.
