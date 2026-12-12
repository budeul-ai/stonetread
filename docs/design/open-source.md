# 오픈소스 채택 원칙

**기능별로 판단한다.** 예를 들어 SQLx는 쿼리 바인딩에 적극 활용한다. 같은 트랜잭션에 어떤 상태와 이벤트를 기록할지는 StoneTread가 결정한다. 기존 구현과 동작이 크게 달라도 같은 사례에서 개선이 확인되고 전환 경로가 있으면 교체할 수 있다.

## 네 가지 등급

| 등급 | 적용 기준 | 결정할 내용 |
| --- | --- | --- |
| **A. 적극 활용** | 성숙한 범용 기능. Serde, schemars, strum, SQLx, Tokio | 중복 코드를 줄인다. 기존 입력·저장 형식과의 호환성을 시험한다. |
| **B. 필요 시 활용** | 특정 문제를 해결하는 전문 기능. moka, tokenizers, proptest, OpenTelemetry | 필요한 크레이트와 기능에 한정한다. 테스트 전용, 선택 기능, 앱 연동 중 하나를 고른다. |
| **C. 비교 검증 후 채택** | 기존 동작과 차이가 큰 대체재. async-openai, pyo3-async-runtimes | 같은 입력으로 두 경로를 비교한다. 달라지는 동작, 사용자 이점, 이전 데이터 처리와 복귀 방법을 적는다. |
| **D. 자체 구현** | RunLoop, Lease, Takeover, Permission, Context의 실행 정책 | 상태 전이와 복구 결과를 StoneTread에서 정의하고 테스트한다. 내부의 범용 작업은 A~C로 나눠 판단한다. |

이 등급은 검토 방법을 정한다. 아래 표는 `79ab3ed`에서 출발해 구현과 통합 검증을 마친 범위를 설명한다. 후보가 `Cargo.lock`에 있어도 제품에서 직접 사용하는지는 별도로 확인한다.

## 영역별 결정

| 영역 | 등급과 적용 결과 | StoneTread가 유지할 책임 |
| --- | --- | --- |
| Tool & Macros | **A** · [schemars](https://docs.rs/schemars/1.2.3/schemars/)와 [serde_path_to_error](https://docs.rs/serde_path_to_error/0.1.20/serde_path_to_error/)를 복합 입력부터 활용 | 단순 `#[tool]` 문법, 인자 검증 시점, 오류 표시 |
| Core | **A** · [strum](https://docs.rs/strum/0.28.0/strum/)과 [hex](https://docs.rs/hex/0.4.3/hex/)로 반복 변환 제거 | 공개 메서드, SQL·JSON 문자열과 기존 지문 표현 |
| Context | **B / D** · [tiktoken-rs](https://docs.rs/tiktoken-rs/0.12.1/tiktoken_rs/)와 [tokenizers](https://docs.rs/tokenizers/0.23.2/tokenizers/)를 모델별 선택 기능으로 지원 | 문맥 범위, 예산, 압축 시점, 인계 시 동일한 추정 방식 |
| Runtime | **D / B / C** · Tokio와 현재 큐 유지. [backon](https://docs.rs/backon/1.7.0/backon/)은 기존 정책과 비교한 뒤 보류. [Apalis](https://docs.rs/apalis/1.3.0/apalis/)로 큐 교체는 보류 | 대화 직렬화, 병합, 선행 조건, 담당권과 인계 |
| Model Provider | **A / C** · [LinesCodec](https://docs.rs/tokio-util/0.7.20/tokio_util/codec/struct.LinesCodec.html) 부분 활용. [async-openai](https://docs.rs/async-openai/0.43.0/async_openai/)는 Responses 전용 어댑터로 적용 | 모델 옵션, 조각 결합, 중간 실패와 사용량 처리 |
| MCP | **B** · [rmcp](https://docs.rs/rmcp/3.10.0/rmcp/service/struct.Peer.html) 연결 유지. [lru](https://docs.rs/lru/0.19.2/lru/)는 마지막 목록에 한정. [moka](https://docs.rs/moka/0.12.16/moka/future/struct.Cache.html)는 동시 조회 묶기에 적용 | 목록별 만료·최대 개수, 이전 목록 사용 조건과 표시 |
| Storage | **A / D** · [SQLx QueryBuilder](https://docs.rs/sqlx/0.9.0/sqlx/struct.QueryBuilder.html)로 동적 바인딩 간소화 | 실행 범위 잠금, 원자적 기록, 일괄 쓰기, 재시도 가능 오류 |
| SDK | **B / C** · Rust 함수 어댑터를 채택하고 [async-trait](https://docs.rs/async-trait/0.1.92/async_trait/)는 보류. [pyo3-async-runtimes](https://docs.rs/pyo3-async-runtimes/0.30.0/pyo3_async_runtimes/)는 Future 변환에 적용 | Rust·Python의 동일한 실행 결과, 대기 취소와 실제 취소 구분 |
| Observability | **B** · [tracing-opentelemetry](https://docs.rs/tracing-opentelemetry/0.34.0/tracing_opentelemetry/)와 OTLP는 앱에서 선택 | 실행 단계, 상태와 측정 단위, 완료 이력 |
| Testing | **B** · [proptest](https://docs.rs/proptest/1.12.0/proptest/)를 우선 도입. [wiremock](https://docs.rs/wiremock/0.6.5/wiremock/)은 일반 HTTP 응답에 사용 | 실행 불변 조건, 실제 DB·스트림 중단·프로세스 복구 시험 |

## 실행과 검증 결과

### 실행 규칙을 먼저 테스트한다

[저장소 차등 테스트](../../crates/stonetread-store/tests/queue_fence_differential.rs)의 연산과 상태 비교 코드를 재사용했다. MemoryStore와 MySQL 9.7.4에서 매 연산 뒤 Run 상태, 선행·병합 대상, 담당 워커, 시도·쓰기 순번, 메시지와 이벤트를 비교했다.

| 입력 생성 | 사례 | 비교한 단계 | 결과 |
| --- | ---: | ---: | --- |
| 기존 seed 7, 19, 61, 113 | 4 | 192 | 일치 |
| proptest 1.12.0, seed 1212, 개별·대화 취소를 포함한 입력 | 32 | 902 | 일치 |

고정 회귀 사례는 유지한다. 생성 연산은 접수·재전송, 시작, 쓰기, 인계, 취소와 종료다. 실패한 입력의 길이와 선택값을 줄여 재현한다. 이번에 비교한 연산에서는 두 저장소의 동작 차이가 발견되지 않았다. 두 구현이 같은 실수를 할 수 있으므로 **성공 조건을 못 채운 요약 호출은 0회** 같은 기대 결과도 별도로 검사한다.

차단과 재개, 두 요청의 의존성 충돌은 별도의 SDK 테스트로 확인한다. 유효한 다음 입력을 만드는 코드가 복잡해지면 [proptest-state-machine](https://docs.rs/proptest-state-machine/0.9.0/proptest_state_machine/)으로 순차 상태 전이를 비교한다. 워커 동시 경합은 별도 실제 연결로 재현한다. HTTP 상태·헤더·JSON은 wiremock으로 만들고 소켓 중간 종료와 워커 강제 종료는 기존 실제 경로를 유지한다.

### 예약과 재시도

[Apalis MySQL](https://docs.rs/apalis-mysql/1.4.0/apalis_mysql/)은 작업 저장과 워커 호출을 제공한다. 현재 [입력 접수](runtime.md)와 [대기열](scheduling.md)은 메시지·실행·이벤트를 같은 트랜잭션에서 갱신한다. 별도 작업을 커밋 뒤 발행하면 예약 누락 구간이 다시 생긴다. 실제 MySQL에서 Apalis의 하위 API로 같은 트랜잭션에 기록해 함께 롤백할 수 있었다. 다만 기본 워커 동시성을 2로 두면 같은 대화의 두 작업이 동시에 실행됐고 앞선 검색 실패 후에도 요약이 완료됐다. 별도의 실행 순서 제어가 필요해 기존 큐를 유지한다.

[MySQL 재시도](../../crates/stonetread-store/src/mysql/mod.rs)는 1205와 1213만 대상으로 한다. 총 5회 이내이며 경과 시간과 다음 대기의 합이 6초 미만이어야 한다. 대기 간격은 10·20·30·40ms다. backon 1.7.0을 10ms부터 2배씩 4회로 설정하면 약 10·20·40·80ms가 된다. 이 설정으로 기존 정책을 일괄 교체할 근거는 없다. backon 어댑터로 기존 대기 간격과 11,264가지 오류·마감 조합을 재현했다. 실제 MySQL에서도 양쪽 모두 잠금 대기 오류는 한 번 재시도하고 중복 키는 즉시 반환했다. 기존 코드보다 줄어드는 부분이 작아 Store 정책을 유지했다. 다음 세 가지 재시도는 서로 다른 원인과 마감 시간을 갖는다.

| 경로 | 재시도 단위 | 기본 대기 간격 |
| --- | --- | --- |
| DB 잠금 충돌 | 전체 트랜잭션 | 10·20·30·40ms |
| 쓰기 결과 불확실 | 같은 `attempt`·`write_seq`와 동일한 내용 | 50·200·800ms |
| 완료 알림 실패 | 영속 알림 행 | 1초부터 두 배씩 최대 5분. 기본 재시도 기간 24시간 |

[동적 읽기 쿼리](../../crates/stonetread-store/src/mysql/reads.rs)에서 Run·질문 필터를 `QueryBuilder::push_bind`로 전환했다. 작은 집합에서는 인덱스를 활용하고, 큰 집합에는 `JSON_TABLE` 단일 문장과 전역 정렬·LIMIT을 유지한다. 필터 크기 경계 양쪽에서 결과와 실행 계획을 비교한다.

### 실행 추적과 두 SDK

[WorkerStatus](../../crates/stonetread-engine/src/status.rs)는 워커의 최근 대기 시간, 보유 Run 수, 인계·재시도 횟수와 미전달 알림 수를 제공한다. 앱이 `tracing` 구독자를 연결하면 다음 span과 속성을 수집할 수 있다.

| span | 속성 |
| --- | --- |
| `stonetread.dispatch`, `stonetread.answer` | 각각 계획 단계 수(`steps`), 답변 수(`count`) |
| `stonetread.schedule`, `stonetread.takeover` | `run_id` |
| `stonetread.run` | `run_id`, `attempt`, `agent` |
| `stonetread.model`, `stonetread.tool` | 각각 `model_call_id`, 도구 호출 수(`count`) |
| `stonetread.observer` | `run_id`, `observer`, 이번 전달 전까지의 실패 횟수(`failures`) |

Run은 독립적인 최상위 span을 만들고 스케줄링 또는 인계 span에 링크를 남긴다. 요청 span은 백그라운드 실행 중에도 끝날 수 있다. 모델과 도구 호출은 Run의 자식 span이다. 대화·Run ID는 메트릭의 분류 차원에서 제외한다. 전송기를 끄거나 전송에 실패해도 실행 완료와 DB 커밋은 같아야 한다.

Rust는 `agent_resolver_fn`, `context_source_fn`, `run_observer_fn`을 지원한다. [실행 예제](../../examples/handbook/src/bin/async-hooks.rs)에서 확인할 수 있다. 기존 trait과 async-trait, 함수 어댑터의 차이가 작아 별도 속성 매크로를 추가하지 않았다.

Python은 [rt.rs](../../crates/stonetread-py/src/rt.rs)에서 pyo3-async-runtimes의 Future 변환을 기존 Tokio 런타임과 연결한다. 루프가 만든 Future의 취소 상태 확인과 결과 전달은 해당 루프에서 처리한다. [bridge.rs](../../crates/stonetread-py/src/bridge.rs)는 콜백의 원래 이벤트 루프와 종료 처리를 맡는다. `wait()` 취소는 실행을 유지하며 명시적인 `cancel()`만 실행 중지로 전달한다.

Rust 앱은 `telemetry`로 [OpenTelemetry 레이어](../../crates/stonetread/src/telemetry.rs)를 기존 구독자에 추가한다. `otlp`는 HTTP 전송을 더한다. [통합 시험](../../crates/stonetread/tests/telemetry.rs)은 로컬 HTTP 수신, 부모와 자식 span, 전송 실패 시 실행 결과를 확인한다.

## 범용 기능의 교체 실험

### Tool 입력과 Core

[Rust 매크로](../../crates/stonetread-macros/src/expand.rs)는 단순 인자의 타입, 설명과 `#[arg]` 제약에서 스키마를 만든다. `&ToolContext`와 `Data<T>`는 모델 인자에서 제외한다. 복합 구조체에는 `#[derive(Deserialize, JsonSchema)]`와 `Input<T>`를 사용한다. 두 방식 모두 [입력 검사](../../crates/stonetread-core/src/tool.rs)를 통과해야 도구의 권한 검사를 시작한다. [실행 예제](../../examples/handbook/src/bin/tool-input.rs)

1. `Input<T>`는 schemars의 `inline_subschemas` 설정으로 중첩 객체를 해당 필드 안에 펼친다. 루트의 `$schema`와 `title`은 생략하고 재귀 타입에 필요한 `$ref`는 유지한다. 등록 시 오프라인 검증기로 한 번 컴파일한다. 새 속성을 쓰지 않은 단순 함수와 직접 지정한 스키마는 그대로 사용한다.
2. 입력을 받을 때 JSON Schema 제약과 역직렬화를 모두 통과시킨다. 범위 오류에는 위반한 필드를, 변환 오류에는 `serde_path_to_error`의 경로를 표시한다. 한 번의 실행 시도에서는 기본값을 적용한 입력 하나를 도구의 권한 검사와 본문이 공유한다. 승인 후 재개하거나 재시도·인계할 때는 저장된 JSON을 다시 검사한다. 역직렬화와 기본값은 같은 입력에서 항상 같은 결과를 내야 한다. 역직렬화 중 패닉은 해당 호출의 입력 오류로 처리한다.
3. 중첩 `$ref`, Enum, 추가 필드, 생략과 null, 정수 범위, 기존 저장 스키마로 재개하는 경우를 검사한다. 기존 스키마와 달라지면 새 입력 방식에만 적용하고 보존된 스키마를 임의로 재작성하지 않는다.

중첩 필드 `info.limit: u8`에 범위 1~10과 기본값 5를 지정한 실험에서 생략한 값은 5, 명시한 7은 7이었다. **11은 Serde에서 허용됐고 StoneTread의 스키마 검사에서 거절됐다.** 300과 null의 변환 오류 경로는 `info.limit`, 추가 키의 경로는 `info.extra`였다. [실행 검증](../../crates/stonetread/tests/structured_tool.rs)은 입력 오류의 경로, 등록·호출과 재개를 포함한다.

[RunStatus](../../crates/stonetread-core/src/run.rs) 7개 값은 strum 변환과 기존 SQL·JSON 문자열이 일치했다. hex 소문자 출력도 0~255의 모든 바이트에서 기존 두 자리 형식과 일치했다. 기존 `as_str`·`parse`·`ALL`의 사용법과 알 수 없는 값의 반환 규칙은 유지하고 열거형 10종과 16진수 변환 6곳에 적용했다.

### 모델별 토큰 추정과 문맥 조회

[문맥](../../crates/stonetread-engine/src/context.rs), [실행](../../crates/stonetread-engine/src/run_loop.rs), [압축](../../crates/stonetread-engine/src/compactor.rs), [인계](../../crates/stonetread-engine/src/takeover.rs)의 바이트 추정식을 먼저 한곳에 모은다. 보고된 사용량이 있으면 우선한다. 호출 전 예산 계산과 사용량 누락 시에는 저장된 모델·인코딩 버전에 맞춰 추정하고, 알 수 없는 모델은 기존 방식을 쓴다.

| 본문만 계산한 예시 | UTF-8 바이트 수 ÷ 3 올림 | cl100k_base | o200k_base |
| --- | ---: | ---: | ---: |
| 지난주 회의록을 찾아서 세 줄로 요약해 주세요. | 22 | 24 | 16 |
| `async fn run(id: u64) -> Result<()> { Ok(()) }` | 16 | 16 | 16 |
| 84바이트의 도구 입력 스키마 | 28 | 21 | 22 |

두 인코딩은 tiktoken-rs 0.12.1로 계산했다. 이 표에는 채팅 메시지 포맷과 제공자 사용량이 포함되지 않는다. Hugging Face tokenizers에 실제 다국어 BERT 어휘를 넣은 결과 첫 문장은 20토큰이었다. Rust 기능 `tiktoken` 또는 `huggingface`를 켜고 [모델별 계산기](../components/context.mdx)를 등록한다. 선택 기준은 실제 보고량과의 오차, 압축 경계 변화, 첫 호출과 반복 호출 지연, 상주 메모리다.

토큰 계산을 바꿔도 불필요한 DB 조회는 남는다. 다른 Agent 전용 기록 1,000건을 둔 세 단계에서 Store가 반환한 행은 총 3,009건이고 모델이 받은 메시지는 9건이었다. Agent 필터와 실행 중 증분 읽기를 적용한 뒤 두 Store 모두 반환한 행이 1·2·2건, 합계 5건으로 줄었다. 모델 입력은 이전과 같았다. 압축·인계 시 경계를 복원하고 기존 모델 입력 순서와 내용을 대조한다.

### Model Provider의 스트림 해석

[`data_lines`](../../crates/stonetread-model-provider/src/sse.rs)는 줄마다 `data:`를 읽는다. 한 바이트씩 나눈 입력을 길이 제한이 있는 LinesCodec과 기존 줄 해석기의 조합에 통과시켰다. [sse-stream 0.2.6](https://docs.rs/sse-stream/0.2.6/sse_stream/)에는 같은 본문을 한 번에 전달했다.

| 입력 | 기존과 LinesCodec 조합 | sse-stream |
| --- | --- | --- |
| 한국어와 CRLF | 서울 | 서울 |
| 연속한 두 `data:` 줄 뒤에 빈 줄 | a, b 두 건 | 줄바꿈을 포함한 한 건 |
| 마지막 개행 없이 종료 | 끝 한 건 | 0건 |
| `event: error` 뒤 데이터, 별도 `[DONE]` 사례 | 오류 표시와 종료 문자열을 유지 | 오류 표시와 종료 문자열을 유지 |

LinesCodec은 실험 상한 64바이트에서 65바이트 줄을 거부했다. 제품은 `MAX_PAYLOAD_BYTES`로 한 줄의 버퍼를 제한한다. [SSE 단위 테스트](../../crates/stonetread-model-provider/src/sse.rs)는 잘못된 UTF-8과 줄 길이 초과를, [제공자 테스트](../../crates/stonetread-model-provider/tests/protocols.rs)는 중간 단절과 부분 전송 뒤 재시도 금지를 확인한다. 줄 단위 서버 호환을 유지하기 위해 줄 버퍼부터 교체하고, 표준 이벤트 단위 해석은 제공자별로 선택한다. [기존 제공자](../../crates/stonetread-model-provider/src/openai.rs)의 `Retry-After` 초 단위 처리에는 HTTP 날짜 파싱을 추가했다.

async-openai의 타입을 사용하는 Responses 어댑터는 Rust의 `openai-responses` 기능과 Python `openai_responses()`로 제공한다. SSE 주석, keepalive 이벤트, 새로 추가된 이벤트 종류는 건너뛴다. 사용 중인 이벤트의 필수 값이 빠졌거나 종료 이벤트 전에 스트림이 끊기면 오류를 반환한다. 이미 출력을 전달한 요청은 재시도하지 않는다.

Responses 요청은 명시한 `reasoning` 설정을 우선한다. 선택적 추론을 지원하는 모델에서 `thinking`을 지정한 경우에만 `true`를 `medium`으로, `false`를 `none`으로 매핑한다. 자동 압축의 요약 요청은 모델의 기본 설정을 따른다. `none`을 지원하지 않는 모델에는 이를 강제하지 않는다.

### MCP 목록 보관

[현재 연결](../../crates/stonetread-mcp/src/connect.rs)은 Peer별 응답 캐시를 끄고 [프로세스 공유 목록](../../crates/stonetread-mcp/src/registry.rs)을 쓴다. 최신 목록은 가져온 시점, 마지막으로 쓴 목록은 접근 순서로 퇴출한다. 둘을 일괄 LRU로 바꾸면 최신 목록의 동작까지 달라진다.

마지막 목록에만 lru 0.19.2를 적용하는 실험에서 1,000개를 채우고 0번을 다시 조회한 다음 하나를 추가하자 1번이 제거됐다. 페이지별 최소 TTL, 마지막 목록 24시간, 기존 키 구분과 이전 목록 표시 규칙은 그대로 둔다. moka는 진행 중인 동일 조회만 묶는다. TTL이 0인 응답은 조회자끼리 공유하지 않는다. 처음에는 TTL을 알 수 없어 대기 중이던 요청이 개별 조회를 한다. 같은 자격과 도구 선택으로 마지막에 받은 목록의 TTL이 0이면 이후 요청은 바로 개별 조회를 시작한다. TTL이 양수인 3쪽의 목록을 32개 요청이 동시에 읽는 시험에서 서버에는 페이지별 한 번씩 총 3회 요청했다.

## 통합 측정에서 확인한 비용

동일한 로컬 장비에서 실행한 비교다. 외부 모델의 생성 시간과 네트워크 지연은 포함하지 않는다. 빌드 경합이 있는 개발 환경이어서 작은 시간 차이보다 요청 수와 결과 보존을 우선한다.

| 대상 | 비교 조건 | 측정 결과와 해석 |
| --- | --- | --- |
| MCP | 같은 목록 최초 조회 32개, 한 페이지 | 서버 요청 32회에서 1회. 유효 목록과 이전 목록은 서로 다른 퇴출 규칙을 유지한다. |
| Responses | 로컬 HTTP, SSE 256조각, dev 프로필 | 완료 p50은 전용 어댑터 1.370ms, 전체 SDK 직접 호출 8.063ms였다. Chat 경로는 0.943ms에서 1.004ms로 늘었다. |
| OpenTelemetry | 200개 Run, 메모리 exporter, 최적화 빌드 36쌍 | 비활성 98.324ms, 활성 116.665ms가 각 모드의 중앙값이다. 사용자가 구독자를 붙일 때만 수집한다. |
| Tool | 기존 단순 입력과 구조체 입력의 검증·판단·본문 호출 | dev 프로필에서 약 0.58µs와 5.69µs였다. 범위·중첩 검증이 필요할 때 구조체 입력을 사용한다. |
| Rust 콜백 | 기존 trait, async-trait, 함수 어댑터 | 약 69.94ns, 71.61ns, 72.13ns였다. 함수 어댑터는 등록 코드를 단순하게 만든다. |

## 의존성과 전환 비용

- 적용 PR에서 직접·간접 의존성, 기능 플래그, [저장소 라이선스 기준](../../deny.toml), 변경 이력과 유지보수 상태를 확인한다. 라이브러리별로 교체할 코드, 의도한 동작 변화, 마이그레이션과 롤백 방법을 기록한다.
- 후보별 실험은 기본 SDK와 격리한다. 확인한 버전에서 schemars·strum·lru·tiktoken-rs는 MIT, serde_path_to_error·hex·proptest는 MIT 또는 Apache-2.0이다. 의존성 전체의 판정은 실제 채택 조합을 대상으로 다시 수행한다.
- 아래는 macOS arm64, Rust 1.100, `dev debug=0`, 오프라인 4개 작업, 매번 비어 있는 빌드 디렉터리에서 실행한 단일 측정이다. 작은 빈 실행 파일에 Serde와 serde_json을 넣고 각 행의 의존성만 추가했다. 프로젝트 전체의 증가량이나 런타임 메모리를 뜻하지 않는다.

| 격리된 빌드 | 루트 포함 패키지 수 | 빌드 디렉터리 KiB | 1회 소요 |
| --- | ---: | ---: | ---: |
| 기본 | 12 | 36,020 | 4.09초 |
| 기본 + schemars·strum·serde_path_to_error·hex | 24 | 60,776 | 4.55초 |
| 기본 + proptest 단독, std 사용 | 26 | 77,468 | 4.01초 |
| 기본 + tiktoken-rs | 24 | 86,684 | 4.18초 |

단일 측정의 작은 시간 차이로 성능 우위를 판단하지 않는다. 실제 PR에서는 기본·전체 기능·Python wheel을 구분해 반복 측정한다. 기존 버전과 새 경로의 결과가 의도와 다르면 기능 선택을 원복하고 원래 저장 형식으로 읽을 수 있어야 한다.
