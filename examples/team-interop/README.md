# StoneTread 작업을 A2A로 호출하기

[A2A 1.0 JSON-RPC](https://a2a-protocol.org/latest/specification/#9-json-rpc-protocol-binding)의 텍스트 작업 네 가지를 구현한 독립 예제다. `cargo run`은 임시 로컬 포트에서 서버를 시작하고, 클라이언트가 Agent Card를 읽은 뒤 작업을 보내고 최종 결과를 조회하면 종료한다. 모델은 `ScriptedProvider`, 저장소는 `MemoryStore`를 쓴다.

```sh
cd examples/team-interop
cargo run --locked
cargo test --locked
```

| 외부 요청 | StoneTread 동작 |
| --- | --- |
| `GET /.well-known/agent-card.json` | 서버가 지원하는 인터페이스, 버전, 인증 방식을 공개한다. |
| `SendMessage` | `messageId`로 `start_task`를 호출한다. 진행 중인 작업의 `taskId`가 있으면 `steer`로 지시를 보낸다. `configuration.returnImmediately`가 참이면 바로 응답하고, 기본값이면 끝날 때까지 기다린다. |
| `GetTask` | `snapshot`의 상태와 완료된 답을 `artifacts`에 담아 돌려준다. |
| `ListTasks` | 요청자가 맡긴 루트 작업을 ID 순으로 나눠 보여 준다. `contextId`, `status`, `includeArtifacts`, `pageSize`, `pageToken`을 받는다. |
| `CancelTask` | 진행 중인 루트 작업과 그 자식을 함께 중지한다. |

`POST /rpc`는 `A2A-Version: 1.0`과 Bearer 토큰을 요구한다. 서버가 토큰마다 대화와 사용자를 지정한다. 다른 사용자의 작업과 자식 작업은 조회하거나 변경할 수 없다. 자식 결과를 기다릴 때는 `TASK_STATE_WORKING`, 사람의 입력을 기다릴 때는 `TASK_STATE_INPUT_REQUIRED`, 만료는 `TASK_STATE_FAILED`로 표시한다. 이 예제에서는 위임 승인을 기본값인 꺼짐으로 둔다. 위임 승인을 켠 앱은 [승인 화면](../../docs/design/delegated-approvals.md)을 별도로 제공해야 한다.

이 예제는 루프백 HTTP 전용이다. 스트리밍, 푸시, 파일, 대화 이력, 시간순 조회는 지원하지 않는다. 운영 환경의 TLS와 인증 서비스 연동, 규격 전체 적합성 시험은 범위에서 제외했다.

## ACP v1 표준 입출력

```sh
cargo run --locked --bin acp
```

[Agent Client Protocol v1](https://agentclientprotocol.com/protocol/v1/overview)의 [표준 입출력 전송](https://agentclientprotocol.com/protocol/v1/transports)을 사용한다. 한 연결에서 로컬 사용자 한 명과 대화 하나에 연결한다. 클라이언트는 UTF-8 JSON-RPC 메시지를 한 줄씩 보내고, 마지막 응답을 받을 때까지 표준 입력을 열어 둔다.

1. `initialize`의 `protocolVersion`은 1이다. 클라이언트가 `clientCapabilities.subagents`에 객체를 보낸 경우에만 자식 상태를 알린다.
2. `session/new`에 절대 경로인 `cwd`와 빈 `mcpServers`를 보낸다. 서버가 만든 대화 ID가 부모의 `sessionId`다.
3. `session/prompt`의 `prompt`는 텍스트 블록 배열이다. 요청 하나가 독립된 루트 작업 하나가 된다. 부모의 최종 답은 `session/update`의 `agent_message_chunk`로 보내고 원래 요청에 `stopReason`이 `end_turn`인 응답을 보낸다.
4. [자식 상태 알림](https://agentclientprotocol.com/protocol/v1/subagents)은 부모의 `session/update` 안에서 `sessionUpdate`를 `subagent_update`로 지정한다. 바깥쪽 `sessionId`는 부모, 안쪽은 자식의 `instance_id`다. 실행 중인 자식만 `capabilities.cancel`을 제공한다.
5. `session/cancel`은 요청 ID가 없는 알림이다. 부모를 지정하면 대기 중인 프롬프트가 `cancelled`로 끝난다. 자식만 중지하면 그 자식이 `idle`과 `cancelled`를 보고하고 부모는 계속한다.

예제 모델에는 프롬프트 한 번을 처리할 응답이 준비되어 있다. 자식은 한 단계로 제한한다. 상태는 작업 변경 알림마다 최신 저장값을 읽으므로 아주 짧은 단계는 합쳐질 수 있다. 세션 재개, 파일과 터미널, MCP 서버, 자식에 대한 직접 프롬프트, 자식의 원문·중간 메시지 전송은 지원하지 않는다. `tests/acp.rs`에서 양방향 바이트 스트림으로 권한 협상과 양쪽 중지를 검사한다.
