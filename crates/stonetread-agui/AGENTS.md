# AG-UI

[출력 설계](../../docs/design/output.md) · [실제 클라이언트 테스트](tests/js/README.md)

- `src/request.rs`에서 원본을 해석한다. 현재 대기 중인 호출에 보낼 결과와 요청 재전송을 판별할 원본 자료를 구분한다. `tests/request.rs`, SDK의 `tests/sdk_response.rs`로 확인한다.
- `src/subscribe.rs`는 대화 구독과 재접속, `src/response.rs`는 한 요청에 대한 응답을 담당한다. 최초 후속 실행 ID는 `first_continuation`으로 조회한다. 후속 실행을 어디까지 따라갈지는 각 경로에서 결정한다.
- 구독은 `SubscriptionReads`로 조회한다. 저장 후 구독자에게 알리는 동작은 `src/waking.rs`에 둔다. 페이지가 짧아도 바이트 제한 때문일 수 있으므로 마지막 순번을 확인한다.
- 재접속 변경은 `tests/start.rs`, `tests/tail.rs`, SDK의 `tests/respond_subagents.rs`를 확인한다. [JS 패키지 준비](../../docs/development/testing.md) 후 루트의 `./scripts/check agui`로 실제 HTTP/SSE와 스트림 재생을 검사한다.
