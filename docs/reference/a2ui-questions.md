# A2UI로 질문과 승인 그리기

개발 버전의 [render_a2ui](../design/ag-ui-a2ui-upgrade.md#surface-tool)는 모델이 위젯을 표시하는 선택 도구다. 노트 수나 조회 결과 같은 데이터를 대화에 남긴다. 사용자 동작은 앱이 검사하며 화면을 그려도 대기 중인 승인은 처리되지 않는다.

앱에서 A2UI를 사용하면 StoneTread가 기록한 질문에 대한 화면을 그릴 수 있다. StoneTread의 질문 기록이 질문 ID, 허용한 응답, 권한, 상태를 결정한다. 앱의 AG-UI 클라이언트가 그 기록에 대응하는 A2UI surface를 만들고 사용자 동작을 서버의 응답 경로로 변환한다.

| 질문 | 화면이 읽는 값 | 답을 전달하는 경로 |
| --- | --- | --- |
| 기다리는 승인·질문 | `RUN_FINISHED`의 `outcome.interrupts` 또는 재접속 시 남아 있는 질문 | AG-UI `resume` 또는 앱의 `Runtime.answer()` 경로 |
| 기다리지 않는 질문 | `stonetread.question` activity와 질문 ID | 질문 ID를 `metadata.stonetread.questionId`에 넣은 사용자 메시지 또는 앱의 `Runtime.answer()` 경로 |

`onAction`에서 받은 surface ID와 동작은 앱이 저장한 질문과 선택사항에 대조한다. 요청자의 신원은 앱에서 확인하고, 서버에서 StoneTread의 `may_answer` 및 현재 질문 상태를 검사한다. 승인·거절·만료가 기록되면 화면이 질문 상태를 반영한다.

클라이언트는 표시 텍스트와 검증된 컴포넌트의 렌더링을 A2UI에 맡길 수 있다. 화면에 표시할 도구 이름·인자·계정은 현재 질문에서 가져온다. 서버가 사용자 신원과 현재 질문 상태를 다시 확인한 뒤에만 실행을 이어간다. [출력부](../design/output.md) · [승인 응답 예제](../components/permissions.mdx) · [기다리지 않는 질문](../design/scheduling.md)
