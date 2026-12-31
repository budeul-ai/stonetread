# ContextSource와 프로젝트 메모리

대화에서 시작한 run은 해당 thread에 저장된 기록으로 모델 요청을 만든다. 독립 run은 처음 받은 메시지와 자기 실행 범위의 기록을 사용한다. 팀 지침, 프로젝트 문서, 다른 대화의 결정 사항을 전달하려면 앱이 읽기 범위를 정하고 Agent에 연결한다. [ContextSource & ContextPolicy](../components/context.mdx)

[백그라운드 작업](jobs.md)을 등록하면 긴 문서 요약과 색인 갱신을 실행 완료 알림에서 분리할 수 있다.

## 범위와 판본으로 기억 고르기

[`MemoryIndex`](../../crates/stonetread/src/memory.rs)는 앱이 가져온 짧은 기록에서 모델 요청 한 번에 넣을 항목을 고른다. 수집·보관·공개 판정은 앱이 맡는다. 범위는 소유자가 확인된 서버 상태에서 정한다. 질문 본문이나 모델이 제시한 ID로 읽기 범위를 넓히지 않는다.

```rust
use stonetread::{memory::{MemoryIndex, MemoryRecord}, TokenCounter};

let index = MemoryIndex::new([
    MemoryRecord::new("east", "water", 1, "log-01", "아침에 물 주기"),
    MemoryRecord::new("east", "water", 2, "log-19", "오늘은 급수 생략"),
    MemoryRecord::withdrawn("west", "water", 5, "log-27"),
])?;
let notes = index.recall(["east"], 4, 128, &TokenCounter::default(), |record| {
    readable_now(record.source()).then_some(record.revision())
});
```

1. `(scope, key)`마다 가장 큰 판본만 고른다. 순서가 바뀌어도 같은 결과다. 동일 판본에서 원본이나 내용이 다르면 입력을 거절한다. 이전 기록이 다시 도착할 수 있으면 철회 판본도 함께 보관한다.
2. 허용한 범위의 최신 항목에만 앱의 점수 함수를 호출한다. 원문을 읽을 수 없거나 만료됐으면 `None`을 반환한다. 철회·거절·예산 초과가 발생해도 이전 판본으로 돌아가지 않는다. 같은 점수는 범위와 키의 사전순으로 정렬한다.
3. 완성된 JSON 배열의 토큰 수를 계산한다. 큰 항목을 자르지 않고 건너뛰어 다음 항목을 검토한다. `notes.json()`은 본문만 담고 비어 있으면 빈 문자열이다. 모델에는 참고 자료로만 표시한다. 출처와 판본은 앱이 `notes.entries()`에서 확인할 수 있다.
4. 범위별로 후보 수와 길이를 제한해 읽는다. 저장 직전에는 원본 판본을 다시 확인한다. 모델 요청을 만들 때도 현재 권한으로 새로 선택한다. 권한 변경 후에도 계속 남는 대화 이력에 회수 가능한 외부 자료를 복사하지 않는다.

[온실 예제](../../examples/handbook/src/bin/app-greenhouse.rs)는 식물 관리 기록을 이벤트로 갱신한다. 변경 직후 워커가 아직 문서를 고치지 않았을 때도 이전 기록을 넘기지 않는다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin app-greenhouse
```

## run 전후의 확장 지점

| 확장 지점 | 호출 시점 | 저장되는 것 |
| --- | --- | --- |
| `AgentResolver` | 고정 등록되지 않은 키로 run을 시작할 때 | 모델, 지침, 도구 선언, 정책 등 조립한 AgentSnapshot. 다른 워커가 인계받으면 이 설정을 유지하면서 현재 실행할 도구 코드를 가져온다. |
| `ContextSource` | Agent를 조립하고 첫 모델 요청을 준비할 때 | `ContextAddition`의 지침은 AgentSnapshot에, 숨은 메시지는 실행 범위의 이력에 저장한다. 준비가 끝난 run을 인계받으면 소스를 다시 호출하지 않는다. 소스가 실패하면 어느 소스에서 실패했는지 담은 `AGENT_SETUP_FAILED`로 run을 끝낸다. |
| `RunObserver` | run이 끝난 뒤 | run 종료와 함께 저장한 알림 행을 보고 앱에 `FinishedRun`을 전달한다. 앱은 피드 또는 자체 메모리 테이블을 갱신한다. |
| `run_summaries` | 앱이 요약을 조회할 때 | 성공한 run의 종료 트랜잭션에서 기록한 요약을 조회한다. Agent와 허용된 thread 목록으로 범위를 정할 수 있다. |

전달이 실패하면 Runtime이 간격을 늘려 RunObserver를 다시 호출한다. `worker.observer_retry_for`의 기본값은 run 종료 후 24시간이다. 이 기간을 지난 뒤에도 실패하면 행에 `abandoned_at`과 마지막 오류를 남긴다. 앱은 같은 run이 두 번 전달돼도 같은 결과가 되도록 쓴다. [완료 알림의 전달 규칙](runtime.md#끝난-run-알리기)

## 지침과 숨은 메시지의 수명

| | 지침 | 숨은 메시지 |
| --- | --- | --- |
| 사례 | 팀의 출력 양식, 메모리 색인 | 이전 회의의 결정, 새 프로젝트 공지 |
| 모델에 전달할 위치 | system 메시지에 출처별로 배치한다. | 사용자 요청 뒤에 추가한다. 모델 요청에서 프레임워크가 전달한 user 역할의 메시지로 표시한다(`framework = hidden_message`). |
| 변경·반복 | 새로운 run을 준비할 때 설정을 다시 읽는다. 이번 run의 AgentSnapshot은 유지된다. | 같은 대상 Agent와 메시지 ID의 조합은 실행 범위에 한 번 저장한다. 다른 Agent는 같은 ID를 각각 받을 수 있다. |
| 조회 | run의 AgentSnapshot | 대화의 `stored_messages`에서 읽을 수 있다. 화면에 공개하는 ThreadSnapshot에서는 숨긴다. |
| 모델 서버의 접두부 캐시 | 지침을 바꾸면 바뀐 위치부터 요청의 접두부가 달라진다. | 새 사실이 대화 끝에 붙으므로 앞선 접두부를 재사용할 수 있다. 실제 캐시 적중 여부는 모델 서버가 정한다. |

앱은 장기 메모리 문서와 수정 이력을 앱 데이터베이스에 둔다. Agent Navigator는 `MEMORY.md` 색인을 run의 지침으로 제공하고, 본문은 Agent가 `memory_read`와 `memory_write` 도구로 읽고 쓴다. [앱의 기억 정책 예제](../examples/memory.md)

## 성공한 run에서 요약을 만드는 범위

- **요청**은 해당 Agent가 이번 작업에서 읽은, 화면에 보이는 사람 메시지다. 승인 뒤 이어지는 run은 `continues_run_id`를 따라 최초 run까지 하나의 작업으로 본다. 이전 작업들이 읽은 가장 늦은 위치 다음부터 현재 run의 마지막 입력 경계까지 읽으며, 도중에 추가된 사람 메시지도 포함한다. 메시지를 줄바꿈으로 잇고 기본 400자를 넘으면 앞을 줄여 마지막 요청을 남긴다.
- **응답**은 해당 run의 마지막 답이다. 기본 800자를 넘으면 앞부분을 남긴다.
- 기본 `SummaryPolicy::cut()`은 이 두 문자열을 모델 호출 없이 만든다. 정책을 끄면 성공한 run도 요약을 남기지 않는다. Rust는 `SummaryPolicy::custom`으로 자르기 전 요청·응답을 받아 직접 요약하거나 생성을 건너뛸 수 있다. [요약 정책](runtime.md#압축과-run-요약-contextpolicy)

## 다른 대화로 전달할 요약 고르기

1. Agent AA가 대화 A에서 끝낸 작업의 요청·응답 요약을 run 종료와 같은 트랜잭션에 저장한다.
2. AA가 대화 B에서 새 run을 시작하면 `RecentRuns`가 앱이 허용한 대화들의 **같은 Agent** 요약을 읽는다. B 자신은 제외한다. 목록이 비었거나 run이 대화 밖에서 시작했으면 조회를 건너뛴다.
3. 최신 요약부터 최대 `limit`개를 고른다. 기본값은 20이다. 그중 B에서 AA에게 이미 전달한 항목은 생략한다. 요약의 숨은 메시지 ID는 원래 thread와 run ID에서 만든다(`rs-`와 SHA-256의 16진수 40자리).
4. 남은 항목을 B에 저장한다. 메시지에는 원래 대화, run의 종료 시각(UTC), 요청, 응답이 들어간다. B의 모델 요청에는 이 내용이 들어가고 B의 화면에는 나타나지 않는다.

이 방식에는 전달 위치를 따로 적는 커서가 없다. B가 쉬는 동안 다른 대화에서 `limit`를 넘는 작업이 끝나면 오래된 항목은 전달 대상에서 벗어날 수 있다. 직접 구현한 `ContextSource`도 이미 전달했는지를 별도 테이블에 쓰지 않고 안정된 메시지 ID를 사용하면 된다.

요약을 직접 조회하는 `run_summaries`는 thread 필터를 생략하면 모든 **이름 있는 대화**를 검색한다. 읽을 수 있는 대화가 하나도 없는 사용자에게는 빈 목록을 전달한다. 독립 작업의 요약은 그 작업의 RunObserver가 받을 수 있다. [저장된 요약 조회](../components/store.mdx)
