# 이벤트로 실행하는 백그라운드 작업

Rust 앱은 대화가 끝난 뒤 검색 색인을 갱신하거나 문서가 바뀌었을 때 알림을 준비할 수 있다. 앱이 이벤트와 함수를 정한다. SDK는 호출을 기록하고 실행 중 워커가 사라지면 다른 워커에 넘긴다. [독립 Task](collaboration.md)는 모델이 대화와 도구를 사용하며 진행하는 업무다. Job은 서버가 등록한 일반 비동기 함수다. 모델에는 도구나 호출 권한이 생기지 않는다.

## 등록과 시작

```rust
#[derive(serde::Serialize, serde::Deserialize)]
struct PageChanged { id: String, revision: u64 }

#[job]
async fn index_page(cx: JobContext, event: PageChanged) -> JobResult {
    let pages = cx.data::<Pages>()?;
    pages.reindex(&event.id, event.revision).await
}

let jobs = Jobs::new().data(pages).on(index_page).start(store).await?;
jobs.emit("change-42", PageChanged { id: "guide".into(), revision: 7 }).await?;
jobs.shutdown().await;
```

- 함수는 이벤트 하나를 받으며 앞에 `JobContext`를 선택적으로 둔다. 매크로가 이벤트 타입을 읽는다. 여러 함수가 같은 타입을 받아도 된다. 기본 이름은 함수명이고 기본 버전은 1이다. 저장한 요청을 호환되게 읽을 수 없다면 `#[job(name = "index", version = 2)]`처럼 버전을 올린다.
- 앱에서 직접 `emit`하거나 [RunObserver](memory.md)에서 실행 결과를 이벤트로 바꾼다. 실행 완료와 공개 시점이 다르면 앱의 게시 기록을 기준으로 한다. 등록만 기다리고, 처리 결과는 작업 ID로 확인한다. 다른 DB에 기록한 사건은 앱이 원본과 등록 여부를 대조하거나 자체 outbox를 사용한다.
- 함수 안에서 `cx.emit`으로 다음 단계를 예약한다. 부모 성공과 예약한 작업들을 함께 커밋한다. 실패한 시도의 후속 작업은 버린다. 등록 순서와 실행 순서는 무관하다. 순서가 필요하면 다음 이벤트를 명시한다.

## 저장과 인계

1. 메모리 저장소는 프로세스 안에서, MySQL은 전용 테이블에서 작업을 관리한다. 큐, 함수명, 버전, 이벤트 키를 조합해 중복을 제거한다. 같은 키로 다른 원문을 보내면 거절한다. 안정된 식별자와 판본만 보내고 권한이 바뀔 수 있는 원문은 앱에서 다시 읽는다.
2. 워커는 자신이 실행할 수 있는 버전만 선점한다. 실행 시도마다 새 번호를 부여한다. 시간 제한을 넘기거나 워커가 중단되면 만료 후 다시 선점할 수 있다. 취소되거나 실행권을 잃은 시도는 성공과 후속 작업을 기록할 수 없다.
3. 재시도 가능 오류는 간격을 늘려 다시 시도한다. 영구 오류와 시도 소진은 종료한다. 워커 동시성, 실행 기한, 시도 횟수와 이벤트 크기를 제한한다. 종료한 작업은 입력 본문을 비우고 중복 확인용 지문과 상태를 유지한다. 보존 기한이 지난 기록은 앱이 정리할 수 있다.
4. 함수는 중복 호출될 수 있다. 외부 쓰기는 작업 ID를 중복 방지 키로 사용하거나 원본 판본이 바뀌지 않았을 때만 반영한다. 외부 효과의 성공 여부를 확인할 수 없는 경우 자동 재시도하지 않는다. 작업 취소로 이미 실행한 외부 변경이 취소되지는 않는다.

앱의 자료 접근, 언어 모델, 검색 방식과 요약 정책은 함수 안에 둔다. 모델 호출이 필요 없는 앱도 같은 실행기를 쓴다.

## 실행 알림에서 시작하기

```rust
let runtime = Runtime::builder()
    .observer("index", jobs.observer(|run| {
        let thread = run.scope.conversation_id()?;
        Some(RunEnded {
            thread: thread.to_string(),
            run: run.run_id.to_string(),
        })
    }))
    // 앱의 저장소, 모델, 에이전트를 설정한다.
    .build().await?;
```

`RunEnded`는 앱에서 정의해서 등록한 이벤트다. 앱이 필요한 종료 상태만 고른다. SDK는 실행 범위와 실행 ID로 중복을 처리한다. 같은 이벤트가 다시 와도 본문이 같아야 한다. `ids_for_run::<RunEnded>(&run.run_ref())`로 상태 조회에 필요한 ID를 얻는다. SDK의 완료 알림은 [재시도 기한과 중복 전달](storage.md#observer)을 따른다. 종료할 때는 런타임의 알림을 먼저 마치고 작업 큐를 종료한다.

## 운영 기준

- 메모리는 `MemoryJobs::new()`, MySQL은 `MysqlStore::migrate()`를 먼저 실행한 뒤 `store.jobs()`를 사용한다. 기존 DB에는 0011에서 `st_jobs` 한 개를 추가한다. `Jobs::queue`에 같은 이름을 준 워커끼리 등록한 함수와 버전에 맞는 작업을 나눠 처리한다.
- 기본은 워커 1개, 외부 작업 확인 간격 1초다. `concurrency`로 1~256개, `poll_interval`로 10ms~60초를 지정한다. 한 큐에 함수 64개, 이벤트 하나에 JSON 64 KiB, 단계마다 후속 작업 64개, 깊이 8단계까지 허용한다.
- `#[job(attempts = 3, timeout_ms = 30000)]`이 기본이다. 첫 실행을 포함한 횟수다. `JobError::retry("busy")` 또는 시간 초과면 1초부터 최대 256초까지 대기 시간을 두 배로 늘린다. 실행권은 제한 시간 5초 뒤까지 유효하다. `JobError::stop("unknown")`과 패닉은 즉시 실패로 기록한다. 자동 재실행을 허용할 수 없는 작업은 `attempts = 1`을 지정한다.
- `emit`은 등록 순서대로 ID를 돌려준다. `ids::<PageChanged>("change-42")`로 다시 계산하고 `status`로 조회하거나 `wait`로 기다린다. 대기를 중단해도 작업은 계속된다. `cancel`은 대기·실행 중인 작업의 완료와 후속 등록을 차단한다. `prune`은 지정한 기간이 지난 종료 기록만 제거하며 이후 같은 키를 재사용할 수 있다.
