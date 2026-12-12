---
sidebar_label: AG-UI Client Probes
---

# AG-UI Client Probes {#ag-ui-클라이언트-검증-보고서}

StoneTread 어댑터의 JavaScript 검증은 `crates/stonetread-agui/tests/js/`에서 실행한다. HTTP·SSE 테스트는 실제 Rust 서버에 연결하고, 스트림 재생 테스트는 Rust가 내보낸 이벤트를 실제 JS 클라이언트에 적용한다. [재현 명령](#재현-명령)

아래 관찰 번호는 `@ag-ui/client` 1.0.2, `@ag-ui/core` 1.0.2, `@copilotkit/core` 1.88.0, Node.js 26.7.0에서 기록한 초기 조사 결과를 가리킨다. StoneTread 서버를 통해 다시 검증하는 시나리오는 [StoneTread 서버에서 검증한 흐름](#17-against-stonetreads-real-output-real-rust-replaymjs)에 정리했다.

## SSE 구독과 재접속 {#1-joining-a-run-in-progress-connectagent}

| 작업 | 관찰 | 초기 관찰 번호 |
| --- | --- | --- |
| SSE 위치 보관 | 기본 파서는 `data:`를 읽고 `id:`, `event:`, keep-alive 주석을 건너뛴다. 기본 `HttpAgent.connectAgent()`는 HTTP 요청 없이 빈 결과를 반환한다. | X1–X6 |
| 응답 완료와 연결 오류 구분 | `runAgent()`의 완료 시점은 HTTP 스트림이 끝날 때다. 비정상 HTTP 상태는 응답 본문을 포함한 오류로 전달된다. 전송 도중 끊긴 응답에는 일부 텍스트가 화면에 남을 수 있다. | X1–X6 |
| 실행 중인 run에 접속 | 먼저 `RUN_STARTED`가 필요하다. 열린 메시지의 델타를 보내려면 `TEXT_MESSAGE_START`로 메시지를 열어야 한다. 도구 호출의 인자, reasoning, step에도 각각 시작 이벤트가 필요하다. | 1a–1g, 1p–1q |
| 열린 메시지 복원 | 스냅숏으로 이전 메시지를 맞추고, 열린 메시지를 다시 시작한 뒤 필요한 텍스트만 보낸다. 스냅숏에 열린 메시지의 일부가 이미 들어 있으면 이후 델타만 적용한다. 완료된 도구 호출의 결과는 호출을 다시 열지 않고 받을 수 있다. | 1c–1e, 1j–1p |

<a id="5-overlapping-runs"></a>
<a id="6-events-outside-a-run"></a>
<a id="12-isrunning-on-a-long-lived-connectagent-stream"></a>

### 이벤트 순서와 실행 상태 {#4-several-runs-in-one-stream-one-after-another}

아래 결과는 이벤트 순서를 검증하는 `AbstractAgent` 경로에서 얻었다.

| 입력 또는 상태 | 관찰 | 초기 관찰 번호 |
| --- | --- | --- |
| 한 스트림에서 여러 run | 이전 run이 끝난 뒤 새 `RUN_STARTED`를 받는다. 앞 run이 열린 동안 두 번째 `RUN_STARTED`를 보내면 스트림 검증이 실패한다. | 4a–4d, 5a–5d |
| run 사이의 스냅숏·델타·`CUSTOM` | 검증에 실패하면 스트림을 종료하고 이미 적용한 이벤트는 유지한다. 클라이언트가 모르는 이벤트 종류는 스키마 단계에서 경고와 함께 버리므로 순서 검증까지 가지 않는다. | 6a–6i |
| `RUN_ERROR`와 검증 오류 | `RUN_ERROR`는 `onRunErrorEvent`를 호출한다. 같은 스트림에서 다음 run을 시작할 수 있다. 스키마나 순서 검증에 실패한 경우는 `onRunFailed`를 호출하고 스트림이 종료된다. | 4b–4c, 6e–6f |
| 장기 구독 상태 | 기본 `isRunning`은 스트림이 열린 동안 참이다. 하위 클래스가 `RUN_STARTED`·`RUN_FINISHED`·`RUN_ERROR`로 상태를 관리할 수 있다. React `useAgent`의 갱신 조건은 `src/v2/hooks/use-agent.tsx`에서 확인했다. | 12a–12f |

## 메시지 재생과 화면 복원 {#2-replay-onto-messages-the-agent-already-holds}

<a id="3-messages_snapshot"></a>
<a id="7-delivering-a-message-nobodys-run-produced"></a>
<a id="8-run_started-input-echo"></a>
<a id="9-event-metadata"></a>
<a id="11-rewinding-a-half-written-answer"></a>

| 작업 | 관찰 | 초기 관찰 번호 |
| --- | --- | --- |
| 마지막 적용 위치에서 재생 | 이미 반영한 텍스트와 도구 인자 델타를 다시 보내면 내용이 두 번 붙는다. `TOOL_CALL_RESULT`를 다시 보내면 같은 ID의 결과 메시지가 두 개 생길 수 있다. | 2a–2g |
| 스냅숏으로 복원 | `MESSAGES_SNAPSHOT`은 같은 ID의 메시지를 교체하고 기존 순서는 유지한다. 새 ID는 목록 끝에 붙고, 빠진 사용자·텍스트·도구 메시지는 제거된다. 스냅숏 구성과 `authoritativeActivityTypes` 설정에 따라 기존 activity나 reasoning이 남을 수 있다. | 3a–3q |
| 실행 주체가 없는 새 메시지 전달 | 감싸는 run 안에서 `TEXT_MESSAGE_*`, `MESSAGES_SNAPSHOT`, 또는 `RUN_STARTED.input.messages`로 전달할 수 있다. `input.messages`는 새 ID만 끝에 추가한다. | 7a–7e, 8a–8f |
| 일부만 출력한 답을 교체 | 메시지를 닫고 해당 메시지를 뺀 스냅숏을 보내면 그 메시지가 사라진다. 열린 메시지가 있는 상태에서 `RUN_FINISHED`를 보내면 순서 검증에 실패한다. | 11a–11g |
| 작성자나 앱 정보 보존 | 텍스트 이벤트의 `metadata`는 메시지에서 키 단위로 합쳐진다. 도구 호출 이벤트의 `metadata`는 호출에, 결과 이벤트의 `metadata`는 결과 메시지에 붙는다. 임의의 최상위 `author`는 제거되고 `metadata: null`은 스키마 오류다. | 9a–9f |

## 실행 중에 메시지 보내기 {#15-sending-while-a-run-is-in-progress}

<a id="13-runagent-while-a-connectagent-stream-is-open-on-the-same-agent"></a>

| 실행 경로 | 관찰 | 초기 관찰 번호 |
| --- | --- | --- |
| 기본 `HttpAgent`에서 `runAgent()` 두 번 호출 | 먼저 시작한 스트림을 읽는 도중 두 번째 요청을 보내면 두 요청이 모두 처리된다. 그 실험에서는 두 번째 요청이 먼저 끝나면서 `isRunning`이 거짓이 됐고, 이후 첫 스트림이 메시지 목록을 덮어쓰면서 두 번째 사용자 메시지와 응답이 사라졌다. 요청의 `name`, `metadata`, `forwardedProps`는 서버에 도착했다. | 15a–15b |
| 같은 `AbstractAgent`에서 run과 connect를 겹침 | 두 스트림이 메시지 목록을 각자 갱신해 서로 덮어썼다. 먼저 `detachActiveRun()`을 호출하면 구독이 해제되고 이전까지 받은 일부 텍스트가 남는다. | 13a–13b |
| `copilotkit.runAgent()`와 `copilotkit.connectAgent()` | CopilotKit Core는 run 전에 기존 구독을 끊는다. 이후 구독을 재개하는 것은 앱의 일이다. thread에 처음 연결할 때 메시지와 상태를 초기화하며, 검증 오류는 `onError`로 전달했다. | 13c–13e |

[StoneTread의 추가 입력 설계](../design/scheduling.md)는 `POST /messages`로 입력을 받고 이미 열린 스트림으로 전달한다. 검증용 `ThreadAgent`는 `stonetread.message`를 받으면 `onCustomEvent`에서 갱신한 메시지 목록을 반환한다. 열린 스트림 도중 `addMessage()`로 직접 추가했을 때는 이후 이벤트가 목록을 덮어썼다. `real/r05-message-during-a-run.mjs`와 `real/r12-question-card.mjs`에서 동작을 확인했다.

## 승인과 질문 답변 {#16-remember-in-resume}

<a id="10-how-a-run-ends"></a>

| 작업 | 관찰 | 초기 관찰 번호 |
| --- | --- | --- |
| 열린 interrupt 보존 | 각 `RUN_FINISHED`가 `pendingInterrupts`를 갱신한다. `interrupt`는 목록을 설정하고, `success`나 `cancelled`는 목록을 비운다. `RUN_ERROR` 또는 `RUN_FINISHED` 없이 끝난 스트림에서는 목록이 남았다. 별도 메시지를 전달하는 감싸는 run도 같은 규칙을 따른다. | 7e, 10a, 10c–10e |
| 항목별 답변 전송 | 기본 `runAgent()`는 열린 interrupt마다 `resume` 항목을 요구한다. `status`는 `resolved` 또는 `cancelled`다. 만료된 항목은 `cancelled`를 사용할 수 있다. 연결만 하는 `connectAgent()`는 `resume` 없이 열 수 있었다. | 10c, 10f–10i |
| 승인 범위 기억 | 기본 `HttpAgent`는 직접 구성한 `resume`과 `buildResumeArray()`로 만든 `resume` 모두에서 `payload.remember: "thread"`를 서버에 전달했다. | 16a–16d |
| 종료 결과 타입 | 이 클라이언트는 `success`, `interrupt`, `cancelled`를 읽는다. `interrupt` 목록에는 `id`와 `reason`이 있는 항목이 하나 이상 필요하다. 알 수 없는 결과 타입은 경고와 함께 제거됐고 성공으로 처리됐다. | 10a |

## Client Tools 실행하기 {#14-tool-calls}

| 실행 경로 또는 설정 | 관찰 | 관찰 근거 |
| --- | --- | --- |
| 기본 AG-UI 클라이언트 | 도구 호출을 assistant 메시지에 붙이고 결과를 별도의 `tool` 메시지로 표시한다. 종료 이벤트 콜백의 `pendingToolCallIds`로 대기 호출을 확인할 수 있다. | 14a–14k |
| CopilotKit Core의 `runAgent()` | 결과가 없는 등록 도구의 handler는 응답 스트림이 닫힌 뒤 실행됐다. 기본 후속 요청은 새 run ID와 `toolCallId`로 연결한 `tool` 메시지를 포함했다. `RUN_FINISHED` 뒤 스트림을 열어 두면 handler는 대기했다. | 14l–14n |
| 후속 요청 조건 | `followUp: false`로 등록한 도구는 실행 후 요청을 생략했다. 서버가 결과를 보낸 호출은 브라우저 실행 대상에서 빠졌다. 결과 없는 호출의 handler가 `RUN_ERROR`나 취소 뒤에도 실행되는 케이스를 확인했다. | 14o–14r |
| 승인과 같은 스트림에서 종료 | `tool_call` interrupt 케이스는 handler 결과를 `resume`과 `tool` 메시지로 보냈다. 일반 승인 interrupt 케이스는 handler가 실행되고 결과 메시지를 추가했지만, 승인이 열린 동안 후속 요청은 보내지 않았다. | 14t–14u |
| CopilotKit의 `connectAgent()` | 기본 등록 도구의 handler는 실행되지 않았다. 소스에는 `human-in-the-loop` 도구 또는 `reconnectBehavior: "resume-pending"`에서 스트림 종료 후 실행하는 경로가 있다. | 14s, CopilotKit Core `run-handler.ts` |
| Client Tool의 인자 스키마 | 초기 검증에서 `CopilotKitCore.addTool()`의 `parameters`에 JSON Schema 객체를 넘기면 실패했다. 등록 타입은 Standard Schema다. 현재 스크립트는 `parameters`를 생략하고 handler에서 인자 객체를 확인한다. | CopilotKit Core `src/types.ts`, `real/r07-client-tool.mjs` |

## StoneTread 서버에서 검증한 흐름 {#17-against-stonetreads-real-output-real-rust-replaymjs}

`probe_server.rs`는 스크립트 모델과 두 실행 프로세스 역할을 하는 Engine을 띄운다. `real/`의 검증은 `thread-agent.mjs`가 SSE 위치와 앱 전용 이벤트를 해석하는 경로를 사용한다.

| 작업 | 관찰 | `real/` 케이스 |
| --- | --- | --- |
| 처음 연결하거나 적용한 위치에서 다시 연결 | 최초 연결과 정리된 위치의 재접속은 현재 상태를 복원한다. 유효한 위치의 재접속은 따라잡기 마지막에 해당 `id:`를 반환하고 이후 이벤트를 한 번씩 전달한다. | r01, r02, r09, r11 |
| 한 스트림에서 run과 메시지 전달 | 두 agent의 run이 차례로 전달됐다. 감싸는 run은 별도로 도착한 메시지를 전송했고, 실행 중 추가 입력은 두 화면에서 한 번씩 적용됐다. | r03, r04, r05 |
| 승인·질문 상태 유지 | `remember: "thread"` 승인 후 grant가 저장됐다. 이어지는 도구 결과의 `metadata.stonetread`에서 `allowedBy`와 `approvedBy`를 읽었다. 질문 카드의 `answeredBy`는 응답 메시지의 작성자에서 가져왔다. 다른 agent가 실행 중일 때 새로 구독한 화면도 열린 승인을 바로 받았다. | r06, r12, r13 |
| Client Tool의 결과로 이어가기 | thread가 브라우저 결과를 기다리면 요청 스트림이 닫혔다. CopilotKit이 handler를 실행했고 후속 요청으로 run을 이어갔다. | r07 |
| 인계 및 연결 닫기 | 인계 중이던 텍스트에 미완료 표시를 적용했다. run 사이에 서버가 연결을 닫을 때는 열린 interrupt가 유지됐다. 실행 중 `shutdown`을 받으면 마지막 위치로 재접속했다. 같은 `Engine`과 다른 Engine의 삭제 모두 `thread_deleted`를 받으면 구독을 중단했고, 삭제 후 연결은 HTTP 410을 반환했다. | r08, r14–r16 |
| 메시지 메타데이터 | 스냅숏에서 표시 이름과 `metadata.stonetread.author`, `messageSeq`를 읽었다. | r10 |

Rust 출력 재생은 Rust 구독 테스트가 내보낸 이벤트를 같은 JavaScript 클라이언트에 적용하고 메시지, 공유 상태, 열린 interrupt를 비교한다. SSE 서버 검증과 재생 검증은 각각 아래 명령으로 실행한다.

## 재현 명령

저장소 루트에서 실행한다. 두 테스트 모두 Node.js와 Rust 툴체인을 사용하며, 재생 테스트에는 `cargo nextest`가 필요하다. 기본값은 저장소 옆의 `../agent-navigator-web/node_modules`다. 다른 설치를 사용하려면 `WEB_NODE_MODULES`를 해당 `node_modules`의 절대 경로로 지정한다.

```sh
sh crates/stonetread-agui/tests/js/run-real.sh
sh crates/stonetread-agui/tests/js/run-replay.sh
```

| 명령 | `crates/stonetread-agui/tests/js/` 기준 결과 위치 |
| --- | --- |
| `run-real.sh` | `out/real-rNN.txt`에 시나리오별 결과, `out/probe-server.log`에 서버 주소와 로그가 남는다. |
| `run-replay.sh` | `out/rust-streams/`에 이번 실행의 스트림, `out/rust-replay.txt`에 클라이언트 비교 결과가 남는다. |

StoneTread의 이벤트 생성과 구독 정책은 [AG-UI & SSE 설계](../design/output.md), 앱 핸들러의 Rust·Python 예제는 [AG-UI & SSE](../components/streaming.mdx)에 있다.
