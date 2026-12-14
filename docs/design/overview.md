---
sidebar_position: 1
---

# 전체 구조

앱은 `Runtime`에 `Store`, `ModelProvider`, `Agent`를 등록한다. Rust SDK와 Python SDK를 통해 시작한 run은 같은 Rust `Engine`에서 실행된다. 앱이 사용자와 대화 접근 권한을 확인하면 `Engine`은 입력, 호출, 승인과 결과를 기록하고, `stonetread-agui`는 기록된 이벤트를 화면에 전달한다. [Components](../components/index.mdx)

## 실행 설계 읽는 순서

| 설계 | 먼저 볼 질문 |
| --- | --- |
| [Runtime](runtime.md) | 어느 시점까지 저장됐고 재시작 후 어떻게 찾는가? |
| [Scheduling](scheduling.md) | 같은 대화에 추가 요청이 오면 합칠지, 대기할지 어떻게 결정하는가? |
| [Multi-Agent 실행 계획](multi-agent.md) | 검색이 성공한 경우에만 요약하려면 어떤 기록이 필요한가? |
| [오픈소스 채택 원칙](open-source.md) | 어떤 기능에 라이브러리를 쓰고 어떤 동작을 직접 관리하는가? |

[두 SDK 예제](multi-agent.md#호출-방법)에서 같은 메시지를 재전송하고 계획을 다시 조회하는 방법을 확인할 수 있다.

## 요청 하나가 지나가는 길

회의실 예약을 예로 들면 사용자의 요청, 모델의 도구 호출, 담당자의 답은 서로 다른 시점에 들어온다. 다음 순서로 기록을 따라갈 수 있다.

| 단계 | 담당 | 기록 또는 결과 |
| --- | --- | --- |
| 1. 신청 접수 | 앱과 `Runtime.respond` | 앱이 확인한 사용자와 thread ID로 AG-UI 요청을 전달한다. 새 사용자 메시지와 응답 run 예약이 같은 트랜잭션에서 커밋된다. |
| 2. 실행 시작 | Engine · `Store` | 워커가 run의 담당권을 얻는다. `Engine`이 `Agent`를 찾고 모델, 도구, 스킬과 입력 문맥을 준비한다. |
| 3. 모델 호출 | Engine · `ModelProvider` | `Engine`이 메시지와 사용 가능한 도구 목록을 보낸다. `ModelProvider`는 답변 조각 또는 도구 호출을 반환한다. |
| 4. 도구 실행 판단 | Engine · `Approval`과 `gate` | 예약에 승인이 필요하면 질문을 저장하고 run을 `interrupted`로 끝낸다. 화면은 구독에서 승인 요청을 받는다. |
| 5. 승인 후 재개 | 앱 · Engine | 담당자가 답하면 권한과 질문 상태를 확인한다. 후속 run이 승인 조건을 재검사한 뒤 예약 도구를 실행하고 그 결과를 모델에 전달한다. |
| 6. 결과 전달 | Engine · AG-UI | `Engine`이 최종 결과를 저장한다. 구독자는 저장된 순서대로 이벤트를 받고, 등록한 observer는 앱의 완료 처리 작업을 수행한다. |

HTTP 연결이 끊겨도 이미 접수된 run은 계속된다. 화면은 마지막으로 적용한 이벤트 순번으로 재접속한다. 독립 작업은 대화 행 없이 같은 `Engine`에서 실행되며 루트 run ID로 다시 조회한다. [회의실 예약 앱](../demos/room-booking.md) · [Runtime.respond](runtime.md#respond의-입력-접수와-run-예약) · [독립 실행](../components/runtime.mdx)

## 컴포넌트

### Engine

- `RunQueue`와 lease 처리는 대기 중인 run, 실행 순서, 담당 워커와 인계를 관리한다. 여러 워커가 같은 MySQL 저장소에서 작업할 때는 담당권과 쓰기 순번을 확인하고 커밋한다.
- `RunLoop`는 agent를 준비하고 모델 요청, 도구 실행, 다음 모델 요청을 반복한다. 사람의 답을 기다리는 지점이나 완료 지점에서 run 상태를 저장한다.
- `OutputThrottle`은 글자 전달 속도를 조정한다. `RunWriter`는 이벤트를 모아 쓰기 주기마다 저장하고, `ObserverDispatcher`는 완료 알림을 전달한다.

[실행과 인계](runtime.md) · [모델 문맥](../components/context.mdx) · [Permission](permissions.md)

### AG-UI {#ag-ui}

`stonetread-agui`는 AG-UI 요청에서 사용자 메시지·질문 응답·클라이언트 도구 결과를 읽는다. `EventTailer`는 저장된 이벤트의 추가를 감지하고, `Subscriptions`는 재생 위치에 맞춰 각 구독자에게 프레임을 보낸다. 진행 중인 run에 새 화면이 합류하면 대화 스냅숏과 아직 진행 중인 출력을 조합해 현재 상태를 구성한다. [구독과 SSE](../components/streaming.mdx) · [출력 설계](output.md)

### Store

`MemoryStore`와 `MysqlStore`는 같은 `Store` 인터페이스를 구현한다. 저장 범위에는 실행 순서, 메시지, 질문, 도구 호출, 이벤트와 완료 알림이 속한다. MySQL은 이 범위를 `st_execution_scopes`에 기록하고 이름이 있는 대화만 `st_threads`에 표시한다. [Store](../components/store.mdx) · [스키마와 트랜잭션](storage.md)

## Crates

| 코드 위치 | 역할 |
| --- | --- |
| [stonetread](../../crates/stonetread/src/lib.rs) | 앱이 사용하는 Rust SDK. Runtime을 조립하고 하위 계층의 공개 타입을 내보낸다. |
| [stonetread-py](../../crates/stonetread-py/src/lib.rs) | Python API, 타입 변환, `asyncio`와 Rust 작업의 연결 |
| [stonetread-core](../../crates/stonetread-core/src/lib.rs) | 메시지·실행 범위·질문·정책 타입과 `Store`·`ModelProvider`·`Tool` 인터페이스 |
| [stonetread-engine](../../crates/stonetread-engine/src/lib.rs) | 실행 예약, 모델·도구 실행, 승인, 중지, 인계 |
| [stonetread-store](../../crates/stonetread-store/src/lib.rs) | 메모리·MySQL 저장소와 공통 저장 규칙 |
| [stonetread-agui](../../crates/stonetread-agui/src/lib.rs) | AG-UI 입력 해석, 이벤트 변환, 화면 스냅숏과 SSE 구독 |
| [stonetread-model-provider](../../crates/stonetread-model-provider/src/lib.rs) | OpenAI Chat Completions 호환 제공자와 테스트용 `ScriptedProvider` |
| [stonetread-mcp](../../crates/stonetread-mcp/src/lib.rs) | MCP 도구 검색·호출, 인증, 목록 캐시 |
| [stonetread-macros](../../crates/stonetread-macros/src/lib.rs) | Rust 함수에서 서버 도구 정의를 만드는 `#[tool]` 매크로 |

## 앱이 구현하는 부분

앱은 인증·접근 제어, 업무 데이터, agent 선택 정책, 외부 계정과 자격 정보를 관리한다. 두 SDK에서 서버 도구, resolver, context source, gate, 승인자 정책과 observer를 작성할 수 있다. 저장 방식이나 모델 통신 방식을 새로 구현하려면 Rust의 `Store` 또는 `ModelProvider` trait을 사용한다. [공개 API](api.md) · [프로젝트 메모리 예제](../examples/memory.md) · [외부 계정 연결](../components/mcp.mdx)
