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

서버가 사용자의 대화 접근 권한을 확인한 뒤 요청을 `Runtime.receive` 또는 `Runtime.respond`에 전달한다. 대화에 여러 인스턴스가 응답하는 경우 앱은 인스턴스마다 run을 요청한다. 이어지는 작업에서 최초 요청자가 필요하면 해당 run의 `requested_by`를 전달한다. 대화 밖의 작업에는 앱이 별도의 루트 run ID로 독립 실행을 요청할 수 있다. [HTTP 서버 예제](../examples/server.md) · [여러 agent가 있는 thread](../examples/multi-agent.md) · [독립 실행](../examples/memory.md#대화-없이-위키-초안-만들기)
