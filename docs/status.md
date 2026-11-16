# 지금 어디까지 왔나

설계가 어디까지 합의됐는지, 그리고 저장소의 시험 구현에서 실제로 돌려 확인한 것과 설계와 맞지 않는 것.

**상태: 설계가 합의됐다.** 2026-11-15에 1차 초안에 받은 답 여섯 개를 반영해 2차 제안을 썼고, 거기서
생긴 결정 A~D가 합의됐다. 그 뒤 구현을 시작하기 전에 설계를 세 가지 방법으로 검토하고
([설계 검토](design/review.md)), 사용 예제 여덟 개를 쓰고, 이름을 검토했다([이름 검토](design/naming.md)).
거기서 생긴 결정 E~M도 같은 날 모두 제안대로 합의됐다. 그 뒤에 스킬과 toolset(MCP)를 설계에 넣었고, 그
결정 N과 O도 같은 날 제안대로 합의됐다([스킬과 toolset](design/skills-and-toolsets.md)). 마지막으로 권한의
결정 Q1~Q8이 같은 날 제안대로 합의됐고([권한](design/permissions.md)), 스키마는 5차 초안이 됐다. 같은 날
사용자가 toolset의 결정 R1~R3(프레임워크의 이름은 toolset, 옛 MCP 판의 서버도 받기, 고정 요청 헤더)도 정했다. 그 뒤
구현 전의 마지막 독립 검토가 28건을 찾았고, 모두 정해 설계에 반영했으며 스키마는 6차 초안이 됐다
([설계 검토](design/review.md#4-구현-전의-마지막-검토)). 결정의 수는 그대로다. 결정 12(승인된 호출의 결과 모양)는
2026-11-16에 제안대로 정해졌다. 남은 것은 이의가 없으면 제안대로 가는 기술적인 선택 넷이다
([결정 기록](design/decisions.md#결정이-필요한-것)).

남은 일이던 ag-ui-rust의 검토는 2026-11-16에 끝났다. 출력부와 run의 인계를 ag-ui-rust `main`의 `138a1e0`에
견주어 보았고, 그 결과를 설계 문서에 적었다([출력부](design/output.md#ag-ui-rust에서-쓰는-것)). 작업 공간은 낸 판이
그 커밋을 담을 때까지 git revision `138a1e0`으로 그 라이브러리를 고정한다. StoneTread는 그 라이브러리의 runner
(`Runner`, `into_parts`, `continue_run`)와 a2ui를 쓰지 않는다. 그 검토에서 정한 것 가운데 하나는 사용자에게 알리고
이의가 없으면 그대로 간다: run이 도는 중에 붙은 화면은 다른 agent의 열린 승인을 따라잡기 run으로 바로
받는다([구독](design/output.md#시작하는-방법)).

구현은 2026-11-16에 시작했다. 단계마다 어디까지 왔는지는 [구현](#구현)에 있다. 아직 다시 쓰지 않은 시험 코드는 1차
제안을 시험한 것이라 설계와 맞지 않는 부분이 있다. [시험 구현의 상태](#시험-구현의-상태)에 적었다.

## 확인한 것

코드를 쓰기 전에 실제로 돌려 본 것이다.

| 무엇을 | 어떻게 | 어디에 |
| --- | --- | --- |
| 스키마 6차 초안 | MySQL 9.7.4의 임시 데이터베이스에 적용하고 규칙 스물아홉 묶음을 SQL로 확인했다. 실패해야 하는 문장 10개(1062 아홉, 3819 하나)가 모두 실패했다 | [저장부](design/storage.md#확인한-것), `crates/stonetread-store/tests/schema_checks.sql` |
| 권한의 스키마 | 위의 17번부터 23번까지와 25번, 26번이 권한의 묶음이다: 거절한 호출, 답과 기억한 승인과 호출 상태의 한 트랜잭션, 기억한 승인이 맞추는 것, 살아 있는 행 하나와 갱신, 넓은 행과 좁은 행과 거두기와 만료, 기억한 승인으로 실행된 호출, thread와 함께 지워지기, "누가 시키든"의 컬럼, 결과를 모르는 호출의 다시 실행 | [권한](design/permissions.md#확인한-것) |
| 표준 클라이언트의 동작 | `@ag-ui/client` 1.0.2와 CopilotKit 1.88에 이벤트 순서를 직접 넣어 질문 15가지의 답을 받았다 | [설계 검토](design/review.md#1-실제-클라이언트로-확인한-것), `conformance/agui-client/` |
| 모델이 받는 메시지 순서 | Qwen Cloud의 두 모델에 도구 결과 뒤의 사람 메시지, 도구 호출과 결과 사이의 메시지, 빠진 결과를 보냈다 | [기다리지 않는 질문](design/mid-run-input.md#확인한-것과-못-한-것) |
| 마지막 독립 검토 | 설계한 쪽의 결론을 모르는 검토자가 설계 문서, 상태, 스키마 5차 초안과 검사, 예제의 일부를 읽고 28건을 찾았다. 여섯 가지는 MySQL 9.7.4에서 보였다 | [설계 검토](design/review.md#4-구현-전의-마지막-검토) |
| 공개 MCP 서버 셋 | Notion, GitHub, Slack의 공개 MCP 서버를 각자의 문서로 읽었다: 주소, 규격판, 인증, 걸리는 것. 실제로 붙여 보지는 않았다. GitHub와 Slack의 서버가 2026-07-28 판을 말하는지는 모른다. R2로 그 판을 말하지 않아도 된다 | [스킬과 toolset](design/skills-and-toolsets.md) |
| 쓰기 시간 | thread 1개, 50개, 200개의 이벤트를 한 번에 쓰는 시간을 쟀다 | [실행부](design/runtime.md#이벤트-쓰기와-속도) |
| `stonetread-core` (2026-11-16) | 시험 166개가 통과한다. 독립 검토가 34건을 찾았고 모두 정했다. 설계 문서에 들 것은 적었다 | `crates/stonetread-core` |
| `rmcp` 3.10.0 (2026-11-16) | 두 판의 MCP 서버를 프로세스 안에 띄워 시험 67개로 `rmcp`가 하는 것과 하지 않는 것을 보았다 | [스킬과 toolset](design/skills-and-toolsets.md#rmcp-위에서) |
| ag-ui-rust `138a1e0` (2026-11-16) | 그 커밋을 git 의존으로 붙여 따라잡기, 검증, 인계, 요청 읽기의 모양을 시험 23개로 보았고, 시험 구현의 `stonetread-agui`가 그 커밋에서 그대로 통과했다(단위 20, Hub 8, 모양 7). 같은 스트림을 표준 클라이언트(`@ag-ui/client` 1.0.2)에 14가지로 다시 넣어 보았다. `cargo deny check sources`는 git 저장소를 허용한 설정으로 통과한다. MySQL과 실제 저장소에는 돌리지 않았다 | [출력부](design/output.md#ag-ui-rust에서-쓰는-것) |
| `stonetread-mcp` (2026-11-16) | 같은 두 판의 서버에 대해 시험 83개가 통과한다. 엔진을 거치는 시험(승인, 실행 직전에 schema를 다시 보기, 결과를 모르는 호출, `TOOL_NAME_CONFLICT`)은 4단계를 기다린다 | `crates/stonetread-mcp` |

## 시험 구현의 상태

저장소의 코드는 1차 제안을 시험한 것이라 설계와 맞지 않는 부분이 있다. "확인"은 실제로 돌려서 본 것만
적었다. 이 표는 구현을 시작하기 전(2026-11-15)의 것이다. 다시 쓴 crate는 [구현](#구현)에 있다.

| crate | 줄 수 | 컴파일 | 확인한 것 | 설계와 맞는가 |
| --- | --- | --- | --- | --- |
| `stonetread-core` | 2,380 | 된다 | id 검증 테스트 4개 | 일부만. scope, 저널, 메모리에 관한 타입과 `Store`의 메서드가 빠져야 하고, 정책과 앱이 끼어드는 자리의 타입이 없다 |
| `stonetread-model-provider` | 865 | 된다 | 단위 테스트 10개. 실제 Qwen Cloud로 글자 스트리밍, tool call 두 개 동시, 사용량, 오류 두 가지. 재시도(429, 5xx)는 일어난 적이 없다 | 맞는다 |
| `stonetread-store` (메모리) | 약 1,500 (계약 테스트 포함) | 된다 | 계약 테스트의 규칙 11묶음 | 맞지 않는다. 1차 스키마의 계약이다 |
| `stonetread-store` (MySQL) | 약 1,839 | **안 된다** | 없다. 쓰다가 멈췄고 crate에 연결되지 않았다 | 맞지 않는다 |
| `stonetread-agui` | 2,425 | 된다 | 단위 20개, Hub 8개. 프로세스 하나 안에서만 확인했다 | AG-UI 변환, 출력 속도 조절(코드의 이름은 pacer, 설계의 `OutputThrottle`), SSE는 맞는다. Hub는 순번을 메모리에서 주는 구조라 다시 써야 한다 |
| `stonetread-engine` | 1,886 | **안 된다** (오류 5건) | 없다 | 맞지 않는다. 저널 전달과 메모리 도구가 들어 있고, 담당과 인계가 없다 |
| `stonetread` | 1 | 된다 | 없다 | 다른 crate를 다시 내보내기만 하는 crate다. 지금은 비어 있다. `src/lib.rs`에 문서 주석 한 줄뿐이고 아무 crate에도 기대지 않는다 |
| Python 바인딩 | 0 | | | 시작하지 않았다 |
| Agent Navigator 서버 | 0 | | | 시작하지 않았다 |

crate의 이름은 [이름 검토](design/naming.md)대로 바꿨다(`stonetread-model-provider`, `stonetread-agui`,
`stonetread-engine`). 코드 안의 이름은 바꾸지 않았다. 살릴 부분은 다시 쓸 때 새 이름으로 맞춘다.

살릴 것과 다시 쓸 것이다.

- **살린다**: `stonetread-model-provider` 전체, `stonetread-agui`의 AG-UI 변환과 출력 속도 조절(시험 코드의 pacer, 설계의 `OutputThrottle`)과 SSE,
  `stonetread-core`의 id, 메시지, 이벤트, 모델, 도구.
- **다시 쓴다**: 저장소 전체(계약 테스트부터), Hub, 실행부.

## 구현할 때 정하는 것

설계에서 이름만 정하고 모양은 구현할 때 정하는 것이다. 지금은 남은 것이 없다.

여기 있던 넷은 2026-11-16에 정했다. `Toolset` trait의 메서드는 1단계에서 정했고, 8단계에서 `rmcp`에 붙여 보아도
그대로다([스킬과 toolset](design/skills-and-toolsets.md#toolset-trait)). 호출마다 토큰을 주는 방법, "보내지 못했다"와
"보낸 뒤에 실패했다"를 가르는 법과 호출마다의 시간 한도, 요청 헤더를 싣는 방법은 8단계에서 정했다
([`rmcp` 위에서](design/skills-and-toolsets.md#rmcp-위에서)).

## 구현

2026-11-16에 사용자가 구현을 시작하라고 했다. 단계마다의 일은 [구현 계획](implementation-plan.md)에 있다.

- **0단계(준비)는 끝났다.** 작업 공간은 `stonetread-core`, `stonetread-model-provider`, crate `stonetread`로
  빌드된다. 시험 crate 셋(`stonetread-store`, `stonetread-agui`, `stonetread-engine`)은 그 단계가 올 때까지 빌드에서
  뺐다(루트 `Cargo.toml`의 `exclude`). MySQL 이미지는 `mysql:9.7.4`로 고정했고, `scripts/schema-checks.sh`가 빈
  데이터베이스에서 검사 29묶음을 돌린다.
- **1단계(`stonetread-core`)는 끝났고 검토를 거쳤다.** 시험 166개가 통과한다. 독립 검토가 34건을 찾았고 모두
  정했다. 그 지시서와 검토에서 정한 것(`Store`와 `Toolset`의 메서드, 기본값, 오류 코드 `INVALID_ARGUMENT`와
  `AGENT_SETUP_FAILED` 같은 것)은 설계 문서에 적었다.
- **2단계(저장부)를 하고 있다.**
- **실행부의 지시서 둘(3단계 run lifecycle, 4단계 agent loop)은 정해졌다.** 거기서 정한 동작, 수, API는 설계
  문서에 적었다. 결정 12(승인된 호출의 결과 모양)는 4단계가 제안대로 만들었고, 2026-11-16에 그대로
  정해졌다([결정 기록](design/decisions.md#합의된-것)).
- **5단계(ag-ui-rust의 마지막 커밋에 견주어 다시 보기)는 끝났다(2026-11-16).** 설계 문서를 고쳤다. core에 둘이 더해진다:
  `EventTranslator::run_event`가 run의 글쓴이를 받고(`RunScope`), `read_back`이 차이의 바탕을 받는다(`ReadBackBase`).
  Part B의 이름 바꾸기와 함께 한다. 6단계(출력부)의 범위는 [구현 계획](implementation-plan.md)에 있다.
- **8단계(`stonetread-mcp`)의 crate는 만들었다.** 두 판의 MCP 서버를 프로세스 안에 띄워 그것만으로 시험 83개가
  통과한다. 엔진을 거치는 시험은 4단계를 기다린다.
- **9단계(Python 바인딩)는 2026-11-16부터 멈춰 있다.** Rust API가 정해질 때까지다. 있는 것은 첫 판과 그 뒤의 고침이다:
  Python 3.14와 3.11, MySQL에서 시험 297개가 통과하고 2개가 기대보다 먼저 통과한다(xpassed. `impl-python`이 알린 수로,
  다시 돌려 보지는 않았다). 첫 판은 `mypy --strict`와 stubtest도 통과했다. 독립 검토가 찾은 프로세스를 죽이는 것 둘은
  모두 고쳤다: 순환하거나 아주 깊은 값, 그리고 도는 run이 있는데 `shutdown()` 없이 끝나는 것이다. 바인딩이 자기
  tokio runtime을 갖고, interpreter가 끝나는 중이면 그 thread가 Python에 들어가지 않는다. 시험 하나가 세 경우마다 짧은
  프로그램 60개를 돌려 한 번도 죽지 않고, 검토자의 탐침은 고치기 전에 40번에 1번 죽다가 고친 뒤에는 180번에 0번이다.
  빈틈이 하나 남았다: 끝날 때 아직 도는 그냥 `def` hook이 끝나는 것을 늦춘다(바인딩이 자기 thread pool을 두는, 아직
  적용하지 않은 결정이 그것을 없앤다). 그 밖에 정한 것 스무 가지쯤은 아직 적용하지 않았다. crate는 workspace에 남지만
  CI는 그것을 빌드하지도 시험하지도 않는다. 남은 목록은 `crates/stonetread-py/README.md`에 있다.

## 구현을 시작하면

아래 순서는 2026-11-15에 사용자가 확인했다. 위의 "살린다, 다시 쓴다"와 [전체 구조](design/overview.md)의 의존
방향(모든 부분이 `stonetread-core`를 쓰고, 부분끼리는 core의 trait으로만 만나며, 조립은 `Runtime`이 한다)을
따른다. 구현은 2026-11-16에 사용자가 시작하라고 해서 시작했다. 아래는 짧게 적은 순서다. 단계마다 무엇을 만들고 어떻게
테스트하며 언제 끝난 것으로 보는지, 일하는 방식, 시작할 때 사용자와 정할 것은 [구현 계획](implementation-plan.md)에
있다.

1. `stonetread-core`. 빠질 타입을 빼고, 정책, 앱이 끼어드는 자리, 스킬과 권한의 타입을 넣는다.
2. 저장부. 계약 테스트부터 쓰고, 메모리 저장소와 MySQL 저장소를 스키마 6차 초안과 `schema_checks.sql`에 맞춘다.
3. 실행부. run lifecycle을 먼저, 그다음 agent loop(gate, 질문, 기억한 승인을 포함한다).
4. 출력부와 인계를 ag-ui-rust의 최종판에 맞춰 다시 본다. 저장부와 실행부는 이것을 기다리지 않는다. 2026-11-16에
   `138a1e0`에 견주어 끝냈다.
5. 출력부. `EventTailer`, `ThreadProjection`, 구독.
6. `Runtime`(crate `stonetread`)과 `stonetread::testing`.
7. `stonetread-mcp`.
8. Python 바인딩(`stonetread-py`).
9. Agent Navigator 서버.
