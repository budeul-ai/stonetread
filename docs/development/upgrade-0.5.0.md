# StoneTread 0.5.0 전환

0.4.5로 실행하던 앱에서 다음 항목을 확인한다. [Rust 변경 목록](../../scripts/rust-0.5.0.txt)과 [Python 변경 목록](../../scripts/python-0.5.0.txt)은 이전 판본과 대조하는 검증 자료다.

## 모델 입력과 실행 범위

`RunRequest::new`는 대화의 이력을 잇고 `RunRequest::threadless`는 독립 실행 범위를 만든다. 같은 역할을 사용하는 여러 담당자를 구분하려면 호스트가 인증한 담당자 ID를 `agent_instance`로 지정한다. 다른 담당자의 권한과 이력을 가져오는 용도로 사용하지 않는다. `TaskSnapshot.instance_id`는 한 팀에서 후속 업무와 비공개 이력을 연결한다. 장기 담당자 ID는 `agent_instance`로 구별한다.

독립 실행에서 백그라운드 업무를 허용하려면 Agent의 `background_agent`, Runtime의 `allow_threadless_tasks(true)`와 `background_task_policy`가 필요하다. 호스트는 원 요청과 요청자를 검사해 대상 Thread와 안정적인 요청 ID를 결정한다. 단발 실행 전체에 자동으로 협업 도구가 추가되지 않는다. [독립 예제](../../examples/handbook/src/bin/standalone-letter.rs)를 참고한다.

## 승인함과 정확한 응답

`questions_for`의 첫 인자는 인증한 사용자다. 과거의 대화별 조회는 Rust의 `.thread(&thread)` 또는 Python의 `thread=thread`로 제한한다. `items`를 처리한 뒤 `next`가 있으면 동일한 필터와 함께 `after`로 전달한다. 빈 페이지에도 다음 위치가 있을 수 있다. 사용자의 현재 접근을 확인하고 그 사용자가 볼 수 있는 정보만 표시한다.

```rust
let page = runtime.questions_for(&reader).limit(30).await?;
for question in page.items {
    // 사용자가 실제로 응답한 뒤 원래 실행에 같은 요청 ID로 제출한다.
    if let Some((id, answer)) = decision(&question).await? {
        runtime.run_handle(&question.run_ref())
            .answer_once(&id, [answer], &reader).await?;
    }
}
```

```python
page = await runtime.questions_for(reader, limit=30)
for question in page.items:
    response = await decision(question)
    if response is not None:
        request_id, answer = response
        run = runtime.run_handle(question.run_ref)
        await run.answer_once([answer], by=reader, request_id=request_id)
```

`decision`은 앱에서 준비한다. 조회 권한과 실제 답변 제출 권한은 별도로 검사한다. 호스트의 맞춤 정책이 응답 후보를 바꾸면 대화 또는 정확한 Run을 명시한다. [도서관 예제](../../examples/handbook/src/bin/circulation-inbox.rs)는 서로 다른 데스크에서 같은 Run ID를 사용해도 한 곳에만 답변이 적용되는지 검사한다.

## 본문 재구독

Rust는 `agui::subscribe_run_text(&runtime, &run.run_ref(), &reader, cursor.as_ref())`를 사용한다. Python은 `agui.subscribe_run_text(runtime, run.run_ref, by=reader, after=cursor)`를 사용한다. 마지막으로 반영한 커서를 보존하고 다른 실행에는 재사용하지 않는다. 권한 회수와 공개 조건은 앱에서 매 전송 전에 확인한다.

## DB와 파일

모든 기존 워커가 멈춘 상태에서 복구점을 확인하고 기본 MySQL 마이그레이션을 적용한다. 0013은 기존 질문 본문에서 기본 응답 대상과 조회 인덱스를 구성한다. 0014는 동의의 담당자 범위를 분리한다. 기존 동의가 새 담당자에게 확대되지 않는다. 접수 기록과 Job을 같은 MySQL 트랜잭션에 넣으려면 [Job 안내](../design/jobs.md)를 확인한다.

모든 워커가 새 메시지와 실행 자료를 읽을 수 있는지 확인한 후 [파일 첨부](../components/attachments.mdx)를 허용한다. 기존 버전은 새 필드를 보존하지 못한다. 모델 어댑터가 `supports_files`를 선언하면 `ModelToolContext`의 위치와 파일 권한 검사도 보존해야 한다. 파일 업로드, 모델 전송, 결과 공개와 다운로드는 각각 실제 접근 시점에 권한을 확인한다.
