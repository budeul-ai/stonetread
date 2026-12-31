# Agent Navigator와 StoneTread

Agent Navigator는 프로젝트의 대화에서 사람과 agent 인스턴스가 협업하는 앱이다. StoneTread는 대화 또는 독립 작업에서 agent를 실행하고, 질문과 승인을 기록하고, 실행 결과를 전달한다.

| 앱의 기능 | Agent Navigator의 역할 | StoneTread의 역할 |
| --- | --- | --- |
| 대화 | 사용자 인증, 프로젝트 접근 권한, 참가자 표시, 이모티콘과 읽지 않음 표시 | 메시지 기록과 작성자, `metadata.stonetread.author`, 대화 스냅숏 |
| agent 실행 | 인스턴스 설정과 명시한 대상에 따라 응답할 agent 선택 | `AgentResolver`, 대화별 실행 순서와 워커 사이의 인계 |
| 도구 승인 | 누가 실행을 승인할 수 있는지 앱의 정책으로 지정 | gate, `may_answer`, 승인 질문과 도구 재개, 실행 기록 |
| 프로젝트 메모리 | 메모리 문서 및 접근 범위와 기록, 전달할 요약 선택 | `ContextSource`, `RunObserver`, 숨은 메시지와 run 요약 |
| 외부 계정 | 연결 화면, OAuth, 자격 증명 갱신, 계정 소유자 | `McpToolset`, 도구 목록과 실행, 호출마다 권한 확인 |
| 실시간 화면 | HTTP 서버와 구독 UI, 재접속 커서, 피드 | AG-UI 스냅숏·이벤트 순번·SSE, 저장 이벤트 재생 |

앱은 대화 접근 권한을 확인하고, 호명된 인스턴스 수에 따라 입력을 처리한다.

- 0개면 `append`로 사람의 메시지만 저장한다.
- 1개면 `respond_run`으로 요청을 접수하고 해당 `runId`의 결과를 보낸다. 재시도에는 같은 ID와 본문을 쓴다.
- 여러 개면 앱이 실행 순서를 정하고 `agui::dispatch`로 메시지와 실행 계획을 함께 저장한다. 화면은 대화 이벤트를 구독한다.

장기 기억은 앱에서 (프로젝트, 대화방, agent 인스턴스)별로 관리한다. `ContextSource`는 요청자에게 공개할 수 있는 자료만 읽고, `RunObserver`는 같은 run이 다시 전달돼도 한 번만 반영한다.

[요청과 구독](../components/streaming.mdx) · [여러 agent의 실행 계획](../design/multi-agent.md) · [기억 관리](../examples/memory.md)
