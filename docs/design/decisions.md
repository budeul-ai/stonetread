# 설계 원칙

[오픈소스 채택 원칙](open-source.md)은 범용 라이브러리 활용 범위와 StoneTread가 직접 관리하는 실행 정책을 구분한다. [멀티 Agent 실행 계획](multi-agent.md)은 사용자 메시지와 순차 실행 예약을 같은 트랜잭션에 담는다.

## Runtime과 앱의 책임

앱은 인증한 사용자의 대화 접근 권한과 실행할 `Agent`를 결정한다. `Runtime`은 접수된 입력으로 작업을 예약하고, 모델 요청과 도구 실행을 기록한다. `ContextSource`는 앱이 허용한 자료를 모델에 전달하고, `RunObserver`는 실행 완료를 앱에 알린다. [전체 구조](overview.md) · [ContextSource & ContextPolicy](../components/context.mdx)

## Run과 AG-UI

- 이름 있는 대화에서는 한 번에 한 run이 실행된다. 같은 대화·agent·요청자의 입력은 실행 상태에 따라 대기하거나 병합될 수 있다. 독립 작업은 자체 범위를 가지며 루트 run ID로 조회한다. [Runtime & Run](../components/runtime.mdx)
- [독립 Task](task-and-run.md)는 인스턴스마다 실행 기록을 따로 둔다. 공개 질문과 Task는 함께 접수할 수 있다. 앱이 허용한 최종 답만 대화에 남긴다. 여러 Task를 기다리는 동안에는 대화의 실행 자리를 점유하지 않는다.
- 단일 agent가 화면 요청에 답할 때는 `respond`가 새 메시지와 응답 run 예약을 함께 저장한다. 여러 agent에 분배할 때는 `agui::dispatch`로 메시지와 실행 계획을 함께 저장한다. [원자적 접수](runtime.md#respond의-입력-접수와-run-예약)
- `Engine`이 저장한 이벤트를 `stonetread-agui`가 순서대로 전달한다. 연결을 끊어도 접수된 run은 계속된다. 여러 워커가 MySQL을 공유하면 담당권을 잃은 워커의 작업을 인계받을 수 있다. [AG-UI & SSE](../components/streaming.mdx) · [Engine](runtime.md)

## Permission

환불 정책 함수가 `PermissionDecision.approval(...)`을 반환하면 실행 전에 질문을 남긴다. `may_answer`는 답할 사용자를 검사하고, `Answer`는 그 사용자의 승인이나 거절을 담는다. `Grant`에 기록한 승인은 조건이 일치하는 후속 호출에 재사용할 수 있다. [Permission](../components/permissions.mdx)

`SkillToolset`은 특정 스킬에 연결한 도구를 언제 공개할지 정한다. `McpToolset`은 원격 서버에서 가져온 도구 정의를 run에 고정한다. 어떤 도구가 모델에 보이더라도 실행할 때는 해당 gate와 앱의 권한 정책을 확인한다. [Skill & SkillToolset](../components/skills.mdx) · [McpToolset](../components/mcp.mdx)
