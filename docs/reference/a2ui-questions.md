# A2UI와 질문, 승인: 분석

StoneTread의 질문과 승인을 A2UI로 그릴 수 있는지, 그러려면 무엇이 드는지를 2026-11-16에 분석한 것이다. **이 가운데
구현한 것은 없다.** 무엇을 할지는 사용자가 정한다([정할 것](#사용자가-정할-것)). 코드와 문서는 바꾸지 않고 읽기만 했다.

견준 판: ag-ui-rust `main`의 `5837d33`, StoneTread `main`의 `eeecf1b`, nodeul-web의 `45d2f9b`, 그리고 nodeul-web의
`node_modules`에 깔린 꾸러미. 줄 번호는 모두 그 판의 것이다.

사실마다 어떻게 알았는지를 붙였다.

- **[읽음]**: 적은 파일의 그 줄에서 읽었다.
- **[돌림]**: 2026-11-16에 작은 탐침으로 돌려 보았다([돌려 본 것](#돌려-본-것)). nodeul-web에 깔린 꾸러미와 ag-ui-rust의
  복사본만 썼다. 네트워크도 부하 시험도 없다.
- **[추론]**: 읽거나 돌린 사실에서 이끈 결론이다. 직접 보지는 않았다.

경로의 약속: `a2ui/`는 ag-ui-rust의 `crates/ag-ui-a2ui/`이고, `web/`은 nodeul-web이다. 앞에 아무것도 없는 경로는 이
저장소(StoneTread)다. `REPORT`는 `conformance/agui-client/REPORT.md`다.

## 짧은 답

1. **`AskQuestions`나 `RequestPermission`이라는 이름은 어디에도 없다.** 두 흐름 모두 지금 A2UI가 아니다. StoneTread는 두
   흐름을 다른 이름으로 이미 가졌다: 도구 `ask_user`, `ToolContext::post_question`, `Gate::approval`, `Gate::input`. 화면에는
   AG-UI interrupt와 StoneTread의 activity 종류 `stonetread.question`으로 간다. ag-ui-rust에는 미리 만든 "묻기"나 "승인"
   surface가 없고, 그 예제들도 승인을 A2UI가 아니라 AG-UI interrupt로 묻는다.
2. **interrupt를 기록의 장치로 둔다. B는 하지 않는다.** 표준 클라이언트와 CopilotKit은 `pendingInterrupts`와 `resume` 위에
   동작을 쌓는다. AG-UI 위의 A2UI에는 질문과 짝지어지고, 확인되고, 한 번만 적용되는 답의 길이 없다.
3. **제안은 A2다.** 미리 만든 질문과 승인을 A2UI surface로 기술하고, 그 surface를 StoneTread가 이미 보내는 것 안에 싣는다:
   interrupt의 `metadata.stonetread.surface`와 `stonetread.question` 카드의 내용이다. 답은 지금처럼 `resume`,
   `metadata.stonetread.questionId`, `Runtime::answer`로 돌아온다. 화면은 질문의 종류마다 손으로 그린 카드 대신 일반
   컴포넌트 하나를 쓴다.
4. **첫걸음으로 기다리는 질문 옆에 따로 `a2ui-surface` activity를 보내지는 않는다(A1).** 거기서는 "따로 짤 코드가 없다"가
   서지 않는다: interrupt가 열려 있으면 CopilotKit의 A2UI renderer는 단추를 눌러도 요청을 보내지 않는다 **[돌림]**. 화면은
   어느 쪽이든 길을 고르는 코드가 있어야 한다.
5. **앱을 위한 일반 A2UI(C)는 반쯤 있다.** 도구는 지금도 `ToolContext::emit`으로 `a2ui-surface` activity를 보낼 수 있고,
   그것은 다른 activity처럼 늦게 붙는 화면과 인계를 지난다. 빠진 반은 돌아오는 길이다: `receive`는 `forwardedProps`를 읽지
   않으므로, 표준 renderer가 실어 보낸 클릭은 지금 버려진다 **[추론]**. 이것은 두 번째 걸음이고, 정할 것 둘이 먼저다.
6. **함수 호출(`callRendererFunction`, `callAgentFunction`)은 기다린다.** AG-UI에는 그것을 실을 자리가 없다: 어댑터가
   거절하고, 원래의 middleware는 그 이름을 모르며, CopilotKit 1.88에는 그 이름이 없다.

## 지금 있는 것과 그 이름

두 저장소와 nodeul-web에서 대소문자를 가리지 않고 `ask_questions`, `AskQuestion(s)`, `request_permission(s)`,
`RequestPermission`, `PermissionRequest`, `ask_user`, `AskUser`를 찾았다. **[읽음]**

| 물은 이름 | ag-ui-rust `5837d33` | StoneTread `eeecf1b` | nodeul-web |
| --- | --- | --- | --- |
| `AskQuestions` | 없다 | 없다 | 없다 |
| `RequestPermission` | 없다 | 없다. `PermissionRequested`가 다른 제품의 참고 보고서 둘에만 있다(`docs/reference/permissions-hcx-adk-report.md:111`) | 없다 |
| 사람에게 묻기 | 미리 만든 것은 없다. 기본 catalog에 부품은 있다(`Button`, `ChoicePicker`, `TextField`, `CheckBox`, `Modal`) | 도구 `ask_user`(`crates/stonetread-core/src/tool.rs:618-675`), `ToolContext::post_question`(`tool.rs:826`), `Question`(`question.rs:100-109`) | `stonetread.question`의 카드가 없다(`web/src`에 `stonetread`라는 글이 없다) |
| 승인 묻기 | 미리 만든 것은 없다. 예제는 이유 `tool_approval`의 AG-UI interrupt를 쓴다(`examples/review-desk/src/agent.rs:119-135`, `examples/task-board/tests/flows.rs:196-197`) | `Gate::approval`, `Gate::input`, `Ask`, `RememberOffer`(`crates/stonetread-core/src/gate.rs:21-73`), 기억한 승인, 실행 직전의 다시 보기 | interrupt로 그리는 자기 `Approval` 카드(`web/src/components/thread/approval.tsx:57-80`) |

그래서 "AskQuestions와 RequestPermission은 미리 만든 A2UI인가"의 답은: StoneTread에 위의 이름으로 미리 만들어져 있고,
어디서도 A2UI가 아니다.

### StoneTread의 질문

- **모양.** `QuestionKind`는 `Approval`, `Input`, `ClientTool`, `Retry`다(`crates/stonetread-core/src/question.rs:20-29`).
  저장하고 보내는 `QuestionBody`는 `message`, `choices`, `response_schema`, `tool`, `arguments`, `requested_by`,
  `toolset`, `account`, `account_owner`, `remember`다(`question.rs:157-187`). `PendingQuestion`이 `id`, `kind`,
  `blocking`, `gates_call`, `agent`, `run_id`, `tool_call_id`, `expires_at`을 더한다(`question.rs:193-230`). `Answer`는
  `Approve`, `Reject { reason }`, `Reply(value)`와 `remember`다. wire에서는 `{"approved": true, "remember"?}`,
  `{"approved": false, "reason"}`, 또는 답의 값 그대로다(`question.rs:238-261`, `:320-372`). **[읽음]**
- **누가 어떤 질문을 만드는가**(`crates/stonetread-engine/src/questions.rs`). **[읽음]**

| 들어오는 곳 | 종류 | 기다린다 | 호출을 막는다 | 내용 | 줄 |
| --- | --- | --- | --- | --- | --- |
| `Gate::approval` | approval | 예 | 예 | 글, 도구, 저장된 인자, 시킨 사람, toolset, 계정, 주인, 기억의 제안 | 446-495 |
| `Gate::input` | input | 예 | 예 | 같은 것에 `response_schema`, 기억은 없다 | 446-495 |
| 기다리는 `ask_user` | input | 예 | 아니오 | 글, 고를 것, 도구 `ask_user` | 498-520 |
| 기다리지 않는 `ask_user`, `cx.post_question` | input | 아니오 | 아니오 | 글, 고를 것, `response_schema` | 524-549 |
| 결과를 모르는 호출의 다시 실행 | retry | 예 | 예 | 승인과 같고 기억은 없다 | 575-600 |

- 엔진은 `response_schema`를 저장하고 나르지만, 답을 그것에 견주어 보는 곳은 찾지 못했다(`questions.rs:477`, `:540`, `:628`
  뿐이다). **[돌림: grep]**
- **저장과 한 번만, 인계.** 질문은 `st_questions`의 행이다. 기다리는 질문은 run의 끝이 쓰고 run은 interrupt로 끝나므로,
  기다리는 질문을 메모리에 쥔 프로세스가 없다(`questions.rs:1-5`). 기다리지 않는 질문은 그 카드와 한 트랜잭션에 쓴다.
  첫 답이 이긴다: 고치는 문장이 `WHERE status = 'pending'`이다. 카드의 메시지 행은 질문만 가리키고, 내용은 읽을 때마다
  저장된 질문으로 만든다(`crates/stonetread-agui/src/snapshot.rs:155-207`). interrupt는 `RUN_FINISHED`와 따라잡기마다 열린
  질문에서 다시 만든다(`translate.rs:53-62`, `:293-298`, `:317`; `projection.rs:70-74`, `:96`, `:138-148`). 그래서 인계에는
  질문을 위해 할 일이 없다. **[읽음]**
- **wire.** 기다리는 질문은 `RUN_FINISHED`의 `outcome: {type: "interrupt", interrupts: [..]}`다. interrupt마다 `id`(질문의
  id), `reason`(`approval` | `input` | `retry`), `message`, `toolCallId`, `responseSchema`, `expiresAt`, 그리고
  `metadata.stonetread`의 `agent`, `runId`, `requestedBy`, `tool`, `arguments`, `toolset`, `account`, `accountOwner`,
  `remember {key, anyRequester}`, `choices`다(`crates/stonetread-agui/src/wire.rs:186-240`). 기다리지 않는 질문은
  `ACTIVITY_SNAPSHOT`, `activityType: "stonetread.question"`, `messageId: card-<질문 id>`이고, 내용은 `questionId`,
  `message`, `choices`, `responseSchema`, `status`, `agent`, `runId`, `requestedBy`, `expiresAt`, `answeredBy`다
  (`wire.rs:21`, `:243-298`). **[읽음]**
- **답이 돌아오는 길.** 다음 run 요청의 `resume`(interrupt마다 하나, `request.rs:256-312`), 카드에는
  `metadata.stonetread.questionId`를 단 사람의 메시지(`request.rs:193-204`), 앱의 엔드포인트에서 `Runtime::answer`. 셋 모두
  `Questions::record`의 같은 확인을 지난다: 아직 열려 있는가, 이 사람이 답해도 되는가(`may_answer`), 기억을 내놓았는가,
  그리고 쓰기 하나(`crates/stonetread-engine/src/questions.rs:85-110`). **`receive`는 `forwardedProps`를 보지 않는다**
  (`request.rs:155-176`의 `read_request`는 `resume`, tool 메시지, user 메시지, `tools`만 읽는다). **[읽음]**
- **activity는 이미 끝까지 나른다.** 도구는 `cx.emit(ToolEvent::Activity { message, kind, content })`로 보낸다
  (`crates/stonetread-core/src/tool.rs:850`, `:871-899`). 엔진은 마지막 내용을 두고 `RunEvent::Activity`를 내며, run의 끝에
  메시지 행을 쓴다(`crates/stonetread-engine/src/tool_host.rs:144-171`). 출력부는 `ACTIVITY_SNAPSHOT`을 보내고
  (`translate.rs:177-184`), 붙는 화면의 대화를 도는 run의 이벤트로 채우며(`projection.rs:168-204`), 인계 때 activity를
  접는다(`translate.rs:428-456`). 뒤의 run이 앞의 run이 만든 activity를 바꿀 수도 있다(`tool_host.rs:153-156`,
  `:172-212`). 원래의 어댑터는 activity id가 tool call에 묶여 그렇게 하지 못한다(`a2ui/src/adapters/agui/activity.rs:150-156`).
  그래서 **내용이 `{"a2ui_operations": [..]}`인 `kind: "a2ui-surface"`는 프레임워크를 바꾸지 않고 지금 보낼 수 있다
  [추론. 엔진을 지나게 돌려 보지는 않았다]**. 제품의 요구도 바로 이것이다(`docs/reference/agent-navigator.md:218-225`).
  확인하는 것이 없고, 도구만 보낼 수 있다.
- **화면이 지금 스스로 해야 하는 것.** 기다리는 질문: `pendingInterrupts`를 읽고, `reason`으로 카드를 고르고, 글과 도구와
  인자와 계정과 주인과 시킨 사람과 고를 것 또는 `responseSchema`의 양식을 그리고, `remember`가 있으면 "이 thread에서"와
  "항상"을 더하고, 열린 interrupt마다 `resume` 항목 하나를 만들고(REPORT 10절), `CUSTOM stonetread.interrupts`에 쥔 것을
  갈아 끼운다. 카드: 상태에 따라 `stonetread.question`을 그리고, 답을 `metadata.stonetread.questionId`를 단 메시지로
  보낸다. 한가하면 `runAgent()`로, run이 도는 중이면 `POST /threads/{id}/messages`로 보낸다(REPORT 15절).

## ag-ui-rust `5837d33`이 A2UI에 주는 것

### 판과 안정성

- crate `ag-ui-a2ui`, workspace의 판 `0.5.0-alpha.3`(`Cargo.toml:6`). 태그가 없고 alpha.3 뒤로 낸 것이 없다. 코드는
  alpha.3에서 멀리 갔다: `docs/migration-0.5.md`의 "Changes after alpha.3 (unreleased)"가 152줄부터 1564줄까지다. **[읽음]**
- 모든 층이 A2UI `v0.9`, `v0.9.1`, `1.0`을 말한다. 따로 말하지 않으면 생성자가 `v0.9`를 찍는다(`a2ui/src/lib.rs:126-139`,
  `a2ui/src/protocol/version.rs:167`). **[읽음]**
- StoneTread가 고정한 판 뒤의 commit 셋이 모두 제목에 breaking을 단다: `30a443e` `fix(a2ui)!`, `263cbb3` `feat(a2ui)!`,
  `5837d33` `feat(a2ui)!`, 모두 2026-11-16이다. 합쳐서 `crates/ag-ui-a2ui`의 46개 파일, +10,634 / -1,598이다. **[돌림: git]**
- 공개 타입의 다수가 `#[non_exhaustive]`이고, compile-fail doctest가 그것을 지킨다(`a2ui/src/lib.rs:274-359`). 나중의 더하기가
  덜 깨뜨린다. **[읽음]**
- 어긋난 곳: crate README는 아직 `toolkit` 기능과 `A2uiRunContextExt::send_a2ui`를 말하는데(`a2ui/README.md:14`, `:161-167`)
  둘 다 `a2ui/Cargo.toml:18-41`에도 `src`에도 없다. `examples/README.md:24`는 `@a2ui/web_core@0.11.0`을 말하고 하네스는
  `0.15.0`에 고정한다. **[읽음]**
- 들여온 원래의 자료: A2UI의 schema와 적합성 묶음(원래의 commit `3ed9601`, 2026-11-14, Apache-2.0, `a2ui/schemas/README.md`).
  crate 자체는 MIT다. README가 적은 적합성: 948 통과, 예상한 어긋남 34, 건너뜀 1,053, 실패 3이다
  (`a2ui/tests/conformance/README.md`, "Totals"). **[읽음. 다시 돌리지 않았다]**

### 세 층

| 층 | 기능 | 무엇인가 | 파일 |
| --- | --- | --- | --- |
| 프로토콜 모듈 | 필요 없다 | 양쪽 wire 타입(`AgentMessage`, `RendererMessage`, `Component`, `Action`), 판, 판마다의 기본 catalog, 바인딩, 데이터 모델, surface의 상태 기계(`SurfaceStore`), renderer처럼 날것의 메시지를 받는 `MessageProcessor`, 의미를 보는 `Validator`, `rpc` | `a2ui/src/protocol/*.rs`, 표는 `a2ui/src/lib.rs:23-41` |
| agent 층(`263cbb3`이 v1.0으로 올렸다) | `agent`, 기본으로 켜짐 | 프레임워크가 모델 호출 둘레에 맡기는 것: catalog 맞추기, 지침 조각, 모델의 답을 통째로나 흘러오는 대로 읽기, renderer 상태의 거울, 다시 할지의 판단. 모델 호출도 I/O도 executor도 없다 | `a2ui/src/agent/mod.rs:24-34` |
| 어댑터 | `ag-ui`, `ag-ui-server`, `a2a` | 전송 하나마다의 약속. AG-UI는 원래의 TypeScript middleware(`@ag-ui/a2ui-middleware` 0.0.16)와 toolkit을 따른다. A2A는 JSON 도우미다 | `a2ui/src/adapters/agui/mod.rs:15-23`, `a2ui/src/adapters/a2a.rs:1-35` |

기능 `author`도 있다: 모델이 만들거나 고친 surface 하나를 JSON Schema에 맞춘다. `jsonschema =0.61.2`를 끌어온다
(`a2ui/Cargo.toml:27-30`, `:51`). **[읽음]**

### surface가 AG-UI wire에 사는 법

모두 **[읽음]**, `a2ui/src/adapters/agui/`.

- **만들기.** 동작 한 묶음은 이벤트 다섯이다(`mod.rs:50-61`): `TOOL_CALL_START render_a2ui`, `TOOL_CALL_ARGS {surfaceId,
  components, data}`, `TOOL_CALL_END`, `TOOL_CALL_RESULT {"a2ui_operations": [그 묶음]}`, 그리고 `activityType:
  "a2ui-surface"`, `messageId: a2ui-surface-<tool call id>`, `replace: true`, 내용 `{"a2ui_operations": [surface 전체]}`의
  `ACTIVITY_SNAPSHOT`. 도구 결과는 모델의 기록이고, 화면은 activity로 그린다(`mod.rs:63-69`, `activity.rs:31`, `:38-40`).
- **고치기.** 바뀐 것으로 보내고 surface 전체로 그린다. 같은 run에서는 activity를 그 자리에서 갈아 끼우고, 뒤의 run에서는 그
  run의 tool call 아래 두 번째 activity다(`activity.rs:139-156`).
- **그리기 전.** 같은 activity가 `{"status": "building" | "retrying" | "failed"}`를 보일 수 있다(`activity.rs:46-113`,
  `:315-321`).
- **지우기.** `deleteSurface`는 묶음 안의 동작이다. 살아 있지 않은 surface의 지우기는 넘긴다(`mod.rs:78-82`). AG-UI 자체에는
  activity 메시지를 없애는 이벤트가 없다.
- **run 사이의 상태.** 어댑터는 아무것도 두지 않는다. 요청의 메시지에서 surface를 다시 읽는다: 봉투를 담은 도구 결과, 그리고
  결과에 동작을 남기지 않은 호출이면 activity(`history.rs:1-23`). 클라이언트가 다음 요청에서 activity 메시지를 빼므로 서버는
  그것을 돌려받지 못한다(`history.rs:12-14`; REPORT 195줄).
- **사람의 동작.** AG-UI의 필드가 아니다. **다음 run 요청**의 `forwardedProps.a2uiAction.userAction`에 실린다: `{name,
  surfaceId, sourceComponentId, context, timestamp}`(`input.rs:39-58`, `:91-97`). `UserAction::as_user_text()`는 `A2UI
  user action:`에 JSON을 붙인 것이고, 원래의 middleware가 그렇게 모델에게 넘긴다(`input.rs:61-66`). 깔린 middleware에서도 같게
  읽었다: `processUserAction`이 id `a2ui-action-user-<run id의 sha256>`의 user 메시지를 붙인다(`web/node_modules/.pnpm/
  @ag-ui+a2ui-middleware@0.0.16*/node_modules/@ag-ui/a2ui-middleware/dist/index.mjs`, 줄여 쓴 코드). 그래서 원래의 쪽은
  동작을 **모델에게 하는 말**로 다룬다. 열린 질문에 묶는 것도, 한 번만 적용하는 것도 없다.
- **화면의 catalog.** 설명 글로 찾는 `context` 항목에 실린다(`input.rs:18`, `:233-240`). 그 항목의 `protocolVersion` 1.0이 A2UI
  1.0을 고르고, 그 밖에는 0.9다(`input.rs:162-188`).
- **renderer가 돌려보내는 데이터 모델**(`sendDataModel`): 타입은 있지만(`a2ui/src/protocol/message.rs:1142`) AG-UI 어댑터에
  읽는 곳이 없다(`adapters/agui`에서 찾아도 없다).

### `callRendererFunction`과 `callAgentFunction`

모두 **[읽음]**.

| | `callRendererFunction` | `callAgentFunction` |
| --- | --- | --- |
| 방향 | agent가 renderer에게. `rendererFunctionResponse`로 답한다 | renderer가 agent에게. `agentFunctionResponse`로 답한다 |
| 무엇인가 | agent가 화면에 catalog 함수(기기의 함수 같은 것)를 실행하고 값을 돌려 달라고 한다 | 화면이 구현을 갖지 않은 함수를 만나 agent에게 실행해 달라고 한다 |
| A2UI 판 | 1.0뿐이다. 앞의 판은 쓰지도 읽지도 않는다(`a2ui/src/lib.rs:141-146`) | 같다 |
| crate 안 | `agent::RendererCall`, `RendererCalls`(`a2ui/src/agent/calls.rs:33-52`, `:160-165`, `:284-329`)가 `rpc::PendingCalls` 위에 있다. 기다리는 호출의 표이고 기본 시간 한도 30초, 기다리는 것은 64개까지다(`a2ui/src/protocol/rpc.rs:83-88`). 시각은 인자로 받는다 | catalog에 적은 `agent::AgentFunction`. `RendererMessageRouter::route`가 `Routed::Call(AgentFunctionCall)`을 주고, `value`, `error`, `failed`가 답을 만든다(`a2ui/src/agent/functions.rs:52-69`, `:230-297`, `:334-339`) |
| 누가 함수를 실행하는가 | crate는 하지 않는다: "It holds no handler, awaits nothing, starts no timer"(`a2ui/src/lib.rs:148-166`) | 같다. 앱이 실행한다 |
| 확인 | surface가 살아 있고, catalog가 등록됐고, 함수를 적었고, 부르는 쪽이 허용되고(`agentOnly` 또는 `rendererOrAgent`), `requiresUserActivation`이 아니고, 인자를 풀 수 있는지(`docs/migration-0.5.md`; `a2ui/src/protocol/catalog.rs:447-464`) | agent가 적은 함수인지. 인자는 `checking_schemas()`를 청하고 기능 `schema-validation`이 켜졌을 때만 schema로 본다(`functions.rs:380-395`). `requiresUserActivation`은 renderer가 지킨다(`functions.rs:110-116`) |
| 모델이 쓸 수 있는가 | 있다: 1.0 세션에서는 지침 조각이 그것을 보이고 `RendererCalls::track`이 기다린다(`calls.rs:144-151`) | 해당 없다 |
| **AG-UI에서 무엇이 나르는가** | **없다.** `operations_envelope`, `SurfacePainter::settle`, `paint`가 그것을 담은 묶음을 일부러 거절한다: 원래의 middleware가 동작 넷의 이름만 알고 호출은 모른다(`a2ui/src/adapters/agui/mod.rs:37-48`, `envelope.rs:10-21`) | **없다.** 같은 까닭이다. A2A에서는 데이터 부분이 어느 메시지든 나른다(`a2ui/src/adapters/a2a.rs`) |

activity 이벤트도, custom 이벤트도, tool call도 아니다: AG-UI에는 나르는 것이 없다. `@copilotkit/react-core` 1.88.0과
`@copilotkit/a2ui-renderer` 1.88.0의 `dist`에는 네 메시지 이름이 하나도 없다 **[돌림: grep]**. renderer의 바탕인
`@a2ui/web_core` 0.15.0에는 `RpcHandler`(`src/rpc/rpc-handler.js`)와 `outboundListener` 선택(`src/processing/
message-processor.js:52-70`)이 있어서, 할 수 있는 것은 CopilotKit 아래에 있되 이어져 있지 않다. **[읽음]**

### catalog와 미리 만든 surface

- 판마다 기본 catalog를 들여왔다. v1.0은 컴포넌트 18개(`AudioPlayer`, `Button`, `Card`, `CheckBox`, `ChoicePicker`, `Column`,
  `DateTimeInput`, `Divider`, `Icon`, `Image`, `List`, `Modal`, `Row`, `Slider`, `Tabs`, `Text`, `TextField`, `Video`)와
  함수 14개이고, 사람의 손짓이 필요한 것은 `openUrl` 하나다(`a2ui/schemas/v1_0/catalog.json`). **[돌림: 스크립트로 세었다]**
- `Button`에는 `action`이 있어야 하고, 그것은 agent에게 가는 이벤트(`name`, `context`, 있어도 없어도 되는 `userMessage`)이거나
  화면 안의 함수 호출이다(`a2ui/schemas/v1_0/common_types.json`, `$defs/Action`). **[읽음]**
- **미리 만든 surface는 어떤 종류도 없다.** 질문이나 확인을 위한 것도 없다. `a2ui/src`에서 `permission`, `approval`,
  `confirm`을 찾으면 시험의 글 하나뿐이다(`protocol/rpc.rs:598`). **[돌림: grep]**
- v0.9의 기본 catalog의 id는 renderer마다 다르다: CopilotKit의 renderer는 toolkit의 id로, A2UI 프로젝트의 것은 공개된 id로
  등록한다. 1.0에서는 같다(`a2ui/src/adapters/agui/ops.rs:22-46`). **[읽음]** 탐침에서 `@a2ui/web_core` 0.15.0은 v0.9를
  `https://a2ui.org/specification/v0_9/catalogs/basic/catalog.json`으로 쥐었다. **[돌림]**

### 예제와 하네스

- `review-desk`: thread, AG-UI interrupt로 하는 승인 둘, `A2uiAuthor`로 만들고 고쳐 `SurfacePainter`로 그리는 카드 하나
  (`examples/review-desk/src/agent.rs:119-135`, `:172-176`). 브라우저 미리보기는 카드 한 종류를 그리고 일반 A2UI renderer를
  대신하지 않는다(`examples/README.md`). `task-board`는 보드를 `render_a2ui` 호출로 그리고(`examples/task-board/src/
  agent.rs:396-407`) 승인은 interrupt다. `board-watch`는 surface를 다시 읽는 남의 클라이언트 같은 것이다. **[읽음]**
- **사람의 동작을 받거나 함수 호출을 보내는 예제와 e2e 시험이 없다.** `examples`와 `e2e`에서 `user_action`, `a2uiAction`,
  `RendererMessageRouter`, `RendererCalls`를 찾아도 없다. **[돌림: grep]**
- **하네스**(`examples/review-desk/interop/`): Rust SDK가 내는 것을 공식 `@a2ui/web_core` **0.15.0**의 `MessageProcessor`에
  넣는다. wire 판 `v0.9.1`과 `1.0`으로 한 번씩, 13단계다(`src/interop.rs:79-170`). 단계마다 컴포넌트와 데이터 모델을 견주고,
  surface activity만으로도 같게 그려지는지 본다(`verify.mjs:108-140`). 위젯의 배치와 입력의 동작은 말하지 않고(`interop/
  README.md`의 마지막 문단), 동작과 함수 호출은 지나지 않는다. 이름 붙은 어긋남이 하나 있다: v0.9 surface의 경로에 쓴 `null`을
  SDK는 저장하고 그 renderer는 지운다(`interop/README.md:39-43`). **[읽음]**
- nodeul-web이 까는 `@copilotkit/a2ui-renderer` 1.88.0은 정확히 `@a2ui/web_core` 0.15.0에 기댄다(그 `package.json`). 그래서
  하네스는 nodeul-web이 돌리는 renderer의 바탕을 시험한다. **[읽음]**

## 클라이언트 쪽에서 본 것

### nodeul-web의 지금 **[읽음]**

- thread 백엔드는 브라우저에서 도는 흉내다(`web/src/data/thread-agent.ts:148`).
- 승인: CopilotKit의 `useInterrupt`와 자기 `Approval` 카드(`web/src/components/thread/conversation.tsx:42-52`,
  `approval.tsx`). `interrupt.message`와 흉내 필드 `metadata.detail`을 그리고 승인과 거절이 있다. 기억 단추, 고를 것, 입력,
  다시 실행, `stonetread.question` 카드, `stonetread.interrupts`는 없다.
- A2UI: 첫 화면의 위젯은 `@copilotkit/a2ui-renderer` 1.88.0으로 그리는 A2UI 1.0 surface이고, 자기 catalog와 자기
  `onAction`을 쓴다(`web/src/components/widget/surface.tsx:27`, `:75-91`).
- thread 안에서 모르는 종류의 activity는 실린 것을 그대로 보인다(`web/src/components/thread/agent-turn.tsx:67-70`). thread에서
  `a2ui-surface`를 그리는 것은 아직 없다(`web/docs/concept.md:391-393`).

### 표준 클라이언트와 CopilotKit이 바라는 것(REPORT)

- interrupt의 끝에는 interrupt가 하나 이상 있어야 하고, 각각 `id`와 `reason`이 있어야 한다. 남는 필드는 `id`, `reason`,
  `message`, `toolCallId`, `responseSchema`, `expiresAt`, `metadata`다(10절).
- interrupt가 열린 채 `runAgent()`를 부르려면 interrupt마다 `resume` 항목이 있어야 한다(10절).
- `resume`에 실은 `remember`는 바뀌지 않고 서버에 닿는다(16절).
- 같은 agent에서 run이 흐르는 동안 `runAgent()`를 부르면 안 된다: 두 번째 run의 메시지를 잃는다(15절).
- activity 메시지는 서버로 돌려보내지 않는다. 스냅숏은 activity 메시지를 싣거나 그렇다고 말할 때만 쥔 activity를 지운다(3절).
- CopilotKit은 `tool_call`이 아닌 interrupt로는 스스로 아무것도 하지 않는다(14u): 앱의 `useInterrupt`가 그리고 푼다.

### CopilotKit의 A2UI renderer가 클릭으로 하는 것

- **[읽음]** `createA2UIMessageRenderer`는 `activityType: "a2ui-surface"`에 등록하고 `content.a2ui_operations`를 그린다
  (`web/node_modules/@copilotkit/react-core/dist/copilotkit-CYqkB8Nv.mjs:2601-2607`, `:2496`).
- **[읽음]** 동작이 오면 `runA2UIAction`이 앱의 `onAction`을 먼저 부르고, 그것이 `null`을 돌려주면 나머지를 하지 않는다.
  아니면 `copilotkit.properties.a2uiAction`을 두고 `resume` 없이 `copilotkit.runAgent({ agent })`를 부른다(같은 파일,
  `:2709-2735`).
- **[돌림]** interrupt가 열려 있으면 그 기본 길은 **요청을 보내지 않는다.** `run()`이 불리지 않고, 부른 쪽에 던지는 것도 없으며,
  CopilotKit은 `onError`로 `Thread has 1 pending interrupt(s) not addressed by resume: q1`을 알린다. interrupt는 열린 채다.
- **[돌림]** interrupt가 없으면 같은 길이 `forwardedProps.a2uiAction.userAction`을 고스란히 실어 `run()`에 닿고, user 메시지는
  더하지 않는다. 그러면 StoneTread의 `receive`는 요청에서 새것을 찾지 못한다 **[추론]**.
- **[추론]** run이 도는 중이면 같은 길은 두 번째 `runAgent()`이고 메시지를 잃는다(REPORT 15절).

그래서 StoneTread에서 **기본 동작의 길은 세 경우 어디서도 되지 않는다**: interrupt가 열렸으면 클라이언트에서 막히고, run이
돌면 목록이 망가지고, 한가하면 서버가 무시한다. 어느 선택지든 화면이 `onAction`으로 클릭의 길을 스스로 고른다.

### 표준 클라이언트를 지나 남는 것 **[돌림]**

- interrupt에 넣은 `metadata.stonetread.surface`는 바뀌지 않고 `agent.pendingInterrupts`에 닿는다.
- 내용에 A2UI 동작을 함께 담은 `stonetread.question` activity가 통째로 남는다.
- `a2ui_operations` 옆에 다른 열쇠가 있는 `a2ui-surface` activity가 통째로 남는다.

### renderer의 바탕이 받는 것 **[돌림]**

- `@a2ui/web_core` 0.15.0은 기본 catalog로 만든 승인 surface(`Card`, `Text` 셋, `Row`, `Button` 넷)와 묻기 surface(`Text`,
  `ChoicePicker`, `TextField`, `Button`)를 1.0으로도 v0.9로도 오류 없이 받는다.
- **1.0에서는 컴포넌트 id가 식별자여야 한다.** `approve-label`은 `/components/7/id`에서 `VALIDATION_FAILED`로 거절된다.
  `ag-ui-a2ui`의 `MessageProcessor`도 같은 목록을 같은 까닭으로 거절하고, 고친 네 surface를 받는다. 이 여덟 경우에서 둘이
  같다.
- 단추의 동작은 surface가 쓴 context를 담은 `{name, surfaceId, sourceComponentId, timestamp, context}`로 나온다.

## 선택지

A1은 처음 물은 선택지 A를 그대로 읽은 것이다: surface를 interrupt 옆의 따로 된 `a2ui-surface` activity로 보낸다. A2는 제안하는
변형이다: 같은 surface를 interrupt와 카드 안에 싣는다.

- **A1: 질문마다 옆에 `a2ui-surface` activity.** 출력부가 surface를 만들고, interrupt를 처음 싣는 `RUN_FINISHED` 옆에
  activity를 내고, 질문이 닫히면 갈아 끼운다. 기다리는 질문에는 지금 카드 행이 없으므로, 엔진과 저장부가 모든 질문에 카드 행을
  주거나 출력부가 어느 행에도 없는 이벤트를 지어내야 한다. 기다리지 않는 카드는 wire의 종류를 바꾸고, `read_back`이 카드를 지금
  처럼 종류가 아니라 id로 알아보게 해야 한다(`translate.rs:427`). 얻는 것: 표준 A2UI renderer를 쓰는 CopilotKit 채팅이 그리는
  코드 없이 카드를 그린다. 잃는 것: interrupt가 열린 동안 단추가 아무것도 하지 않아 화면은 그래도 `onAction`이 있어야 하고,
  interrupt도 그리는 화면은 질문을 두 번 보인다. 닫힌 상태를 저장하지 않으면 지켜보는 화면과 늦게 붙는 화면이 다른 것을 본다
  (탐침 `r12`가 `answeredBy`에서 찾은 것과 같은 종류다, REPORT 17절). surface가 모든 pod에서 interrupt와 맞아야 한다.
- **A2: surface를 interrupt와 카드 안에(제안).** 출력부와 builder의 설정 하나만 바뀐다(아래 [첫걸음](#제안과-가장-작은-첫걸음)).
  얻는 것: 승인, 다시 실행, 입력, 고를 것, 카드를 모든 화면에서 일반 컴포넌트 하나로 그린다. 내놓았을 때만 있는 기억 단추까지
  그렇다. 새 질문의 모양에 웹의 일이 없다. 기록의 장치는 바뀌지 않는다. 잃는 것: 화면에 이음 코드가 든다(`surface`를 A2UI
  renderer에 주고, 동작을 `resume`이나 메시지로 바꾼다). interrupt가 열린 동안 `RUN_FINISHED`마다 다시 실리므로 surface도
  다시 실린다(매번 1~3 KB쯤 **[어림]**). 이벤트 기록은 쓸 때 만든 surface를 두고 스냅숏은 다시 만들므로, builder를 바꾼 뒤에는
  둘이 다르다(지금의 카드도 그렇다). 단추의 글이 저장된 이벤트에 박힌다. 새 wire 이름이 약속이 된다. A2UI renderer가 없는
  화면은 필드 하나를 무시하고 지금과 같은 것으로 그린다.
- **B: A2UI만 쓴다.** interrupt의 내용이나 interrupt 자체를 빼고, 답의 새 길을 `request.rs`에 둔다. 깨지는 것:
  모든 클라이언트의 `pendingInterrupts`, CopilotKit의 `useInterrupt`(nodeul-web은 thread와 피드에서 쓴다,
  `web/src/components/feed/feed-entry.tsx:60`), `remember`를 실은 `resume`(REPORT 16절), 다시 넣는 스트림과 `real/` 탐침.
  interrupt를 빼면 승인이 기다리는 동안 `RUN_FINISHED`가 성공이라고 말한다: 클라이언트는 thread가 한가하다고 믿고, 엔진은 그
  agent의 다음 run을 열린 질문 뒤에 줄 세운다. A2UI renderer가 없는 화면은 아무것도 보이지 않아, 질문이 만료될 때까지 아무도
  답하지 못한다. 답은 동작으로 와야 하는데, 되는 길이 없고 원래의 쪽에 한 번만의 규칙도 없다. 얻는 것은 wire의 모양 하나뿐이다.
- **C: 앱을 위한 일반 A2UI.** agent에서 화면으로는 있다(위의 activity). 나머지를 위해 바뀌는 것: `stonetread-core`와
  `ag-ui-a2ui`에 기대는 작은 선택 crate(이름은 이를테면 `stonetread-a2ui`)가 surface를 만들고, 앱의 catalog에 견주어
  `MessageProcessor`로 확인하고, `ToolEvent::Activity`를 돌려준다. 출력부의 `request.rs`가
  `forwardedProps.a2uiAction.userAction`을 읽어, 원래의 middleware처럼 사람의 메시지 `A2UI user action: {..}`로 저장한다.
  id는 요청에서 끌어내 되풀이된 요청이 한 번만 저장되게 한다. 얻는 것: `docs/reference/agent-navigator.md:225`의 요구를 확인과
  함께 채운다. 동작은 run이 다음 단계에서 읽는 보통의 입력이 된다. 잃는 것: alpha crate에 실행할 때 기댄다. 누가 클릭을 읽는지
  정해야 한다. 질문에 답하는 동작이 생기기 전에 아래 보안의 규칙이 있어야 한다. surface를 고치려는 도구는 surface가 무엇을 쥐는지
  알아야 하는데 `ToolContext`에는 저장된 activity를 읽는 길이 없어, 지금은 도구가 스스로 쥔다. A를 C의 한 쓰임으로 할 수도
  있지만 C를 먼저 할 까닭은 아니다.
- **D: 프레임워크에는 아무것도.** StoneTread는 바뀌지 않고 nodeul-web이 빠진 카드를 한 번 쓴다. 얻는 것: 의존도 새 wire 이름도
  없고 웹의 모양 그대로다. 잃는 것: 화면마다 같은 일을 되풀이하고, 새 질문의 모양마다 웹의 일이 들며, `response_schema`의
  양식은 화면이 JSON Schema에서 만들어야 한다.

| | A1 옆에 | **A2 안에** | B A2UI만 | C 일반 | D 아무것도 |
| --- | --- | --- | --- | --- | --- |
| 표준 클라이언트(`@ag-ui/client` 1.0.2) | 맞는다 | 맞는다 **[돌림]** | interrupt와 `resume`이 깨진다 | 맞는다 | 그대로 |
| CopilotKit 1.88 | 그린다. interrupt가 열린 동안 단추가 죽는다 **[돌림]** | 그리기와 답에 앱의 이음 코드 | `useInterrupt`가 없어진다 | 그린다. 클릭은 지금 서버가 무시한다 | 그대로 |
| 저장 | 기다리는 질문의 새 카드 행, 또는 행 없는 이벤트 | 없다 | 답의 길을 다시 쓴다 | 없다(activity가 있다) | 없다 |
| 스냅숏, 따라잡기 | 닫힌 상태를 더해야 한다 | 그대로: 질문에서 다시 만든다 | 다시 쓴다 | 그대로 | 그대로 |
| 인계 | `read_back`이 새 카드 종류를 배워야 한다 | 그대로 | 엔진은 그대로 | 그대로 | 그대로 |
| 답이 한 번만 적용된다 | 그대로(`resume`) | 그대로 | 다시 짓지 않으면 잃는다 | 답과 상관없다 | 그대로 |
| 누가 확인하는가 | 프레임워크의 시험, 다시 renderer | 프레임워크의 시험, 다시 renderer | 같다 | 내보낼 때 도우미, 다시 renderer | 아무도 |
| A2UI renderer가 없는 화면 | 모르는 activity와 되는 interrupt | 지금처럼 된다 | 답할 수 없다 | 모르는 activity | 된다 |
| `ag-ui-a2ui`에 기대는 것 | 시험에만 | **시험에만** | 시험에만 | 실행할 때 | 없다 |
| 크기 | 엔진, 저장부, 출력부 | 출력부만 | 출력부, 엔진, 모든 클라이언트 | 새 crate, 출력부 | 웹만 |
| 판단 | 첫걸음으로는 하지 않는다 | **제안** | 하지 않는다 | 두 번째 걸음 | A2를 하지 않는다면 |

## 제안과 가장 작은 첫걸음

| 걸음 | 무엇 | 프레임워크의 코드 | 먼저 있어야 하는 것 |
| --- | --- | --- | --- |
| 0 | 아래 [돌려 본 것](#돌려-본-것)의 탐침을 남는 탐침으로 바꾼다. 실제 클릭 하나의 DOM 탐침을 더한다. 정할 것을 정한다 | 없다 | 없다 |
| 1 | **A2**: 승인, 다시 실행, 입력, 기다리지 않는 카드의 미리 만든 surface를 안에 싣는다. 켜야 켜진다 | `stonetread-agui`, `stonetread`의 builder 설정 하나 | 정할 것 1~3 |
| 2 | **C**: 앱의 surface를 확인하고 보내는 선택 도우미, `receive`에서 실려 온 동작 읽기 | 새 선택 crate, `stonetread-agui`의 `request.rs` | 정할 것 4~6 |
| 3 | 고를 수 있는 것: 표준 renderer 화면을 위해 기다리지 않는 카드를 진짜 `a2ui-surface` activity로, 입력 질문에 도구의 양식 | `stonetread-agui`, core의 `Question` | 그것이 필요한 화면 |
| 하지 않는다 / 기다린다 | B. AG-UI 위의 함수 호출 | | 원래의 쪽이 wire를 줄 때 |

### 첫걸음(A2)이 하는 것

- `stonetread-agui`에 순수한 builder `PendingQuestion + 상태 -> surface` 하나. 종류마다 모양 하나: 승인(기억을 내놓았을 때만
  기억 단추 둘), 다시 실행, 고를 것이 있는 입력, 자유 글의 입력, 카드의 닫힌 상태(답함, 만료, 취소: 단추 없음).
- surface는 저장된 질문으로 이미 만드는 세 곳에 `surface: {"a2ui_operations": [..]}`로 더한다: `wire::interrupt`
  (`crates/stonetread-agui/src/wire.rs:186-240`), `wire::card_content`(`wire.rs:266-291`), 스냅숏의 `pending_view`
  (`crates/stonetread-agui/src/snapshot.rs:56-111`).
- 기본은 꺼져 있다. `Translator`는 지금 단위 struct이고(`translate.rs:26-27`) facade가 `crates/stonetread/src/builder.rs:371`에서
  만든다. 거기에 설정 하나가 생긴다. 끄면 wire는 지금과 바이트까지 같아서, 내보낸 스트림 99개와 탐침 `r01`~`r15`가 그대로 맞다.
- 동작의 약속을 문서로 둔다. 모든 단추의 동작은 이벤트 `stonetread.answer`이고, context는 `questionId`에 StoneTread가 이미
  읽는 값을 정확히 더한 것이다: `{"approved": true, "remember": "thread"}`, `{"approved": false}`, 또는 답의 `value`. 화면은
  열 줄쯤으로 그것을 바꾼다: 기다리는 질문은 `resume` 항목으로, 카드는 `metadata.stonetread.questionId`를 단 메시지로.
  **[돌림]**: `@a2ui/web_core` 0.15.0이 그런 단추에 정확히 이 context를 내고, 그것으로 만든 `copilotkit.runAgent({agent,
  resume})`가 interrupt를 푼다.

하지 않는 것: 새 이벤트, 새 메시지 id, 새 저장, 답의 새 길, 누가 답할 수 있는지의 바뀜은 없다.

### 크기

| 무엇 | 크기 |
| --- | --- |
| 바뀌는 crate | `stonetread-agui`: 새 모듈 하나, 200줄쯤. 설정이 부르는 곳 여덟에 닿는다(`wire::interrupt`는 `translate.rs:57`, `:294`, `projection.rs:155`; `wire::card_content`는 `translate.rs:201`, `:263`, `:278`, `snapshot.rs:203`; `pending_view`는 `snapshot.rs:56`). `subscribe.rs`에서 내려준다. `stonetread`: builder 메서드 하나 |
| 새 공개 항목 | 다섯쯤: `QuestionSurfaces` 값(catalog id, A2UI 판, 단추의 글), 기본 생성자, 직접 만든 builder를 받는 생성자, `Translator::with_question_surfaces`, facade의 builder 메서드 |
| 새 wire 이름 | `metadata.stonetread.surface`, 카드 내용의 `surface`, 스냅숏의 `pendingQuestions[].surface`, 동작 `stonetread.answer`, surface id `stonetread-question-<질문 id>` |
| 시험 | 단위 시험 15개쯤(종류마다, 상태마다, A2UI 판 둘)이 만든 surface를 들여온 기본 catalog에 견주어 `ag_ui_a2ui::MessageProcessor`로 확인한다. 살아 있는 카드와 붙는 화면의 스냅숏이 같은 surface를 싣는다는 시험 하나. `conformance/agui-client`에서 실제 클라이언트와 실제 renderer 바탕에 대한 탐침 하나. 설정을 켠 `real/` 탐침 하나 |
| 문서 | `docs/design/output.md`(카드, 승인, "웹이 할 일" 9와 10, ag-ui-rust 절), `docs/design/api.md`, `docs/design/decisions.md`, `docs/status.md`, `REPORT`(절 하나) |
| 의존 | `ag-ui-a2ui`를 **dev-dependency로만**, `default-features = false`, git rev `5837d33`. surface는 JSON으로 쓴 정해진 모양이고, alpha crate는 실행할 때의 의존이 아니라 시험의 판정자다 |

할 만한지가 첫 번째 결정이다. 분석의 판단: 두 번째 화면(모바일, CopilotKit 채팅, 다른 앱)이 생기거나 첫 양식 질문이 생길 때
값을 한다. nodeul-web 하나라면 지금은 D가 덜 든다: 웹이 빠진 카드를 한 번 쓴다.

### 고정한 `ag-ui` rev

- `138a1e0`에서 `5837d33`으로 옮겨도 동작은 바뀌지 않는다. `git diff --stat 138a1e0 5837d33 -- crates/ag-ui`가 비어 있다
  **[돌림]**.
- 첫걸음에는 **필요 없다**: 기능 `ag-ui` 없는 `ag-ui-a2ui`는 `ag-ui`에 기대지 않는다(`a2ui/Cargo.toml:18-41`. `cargo tree
  --offline`이 `jsonptr`, `serde`, `serde_json`, `thiserror`, `unicode-ident`만 보인다 **[돌림]**).
- StoneTread가 `adapters::agui`(기능 `ag-ui`)를 쓰는 순간 **필요해진다**. 그 기능은 같은 checkout에서 `ag-ui`를 가져온다. 한
  git 저장소의 두 rev는 Cargo에게 두 출처라서 빌드가 `ag-ui` 꾸러미 둘을 쥐고, 어댑터의 `ag_ui::Event`는 StoneTread의 것이
  아니게 된다 **[Cargo의 규칙에서 추론. 빌드하지 않았다]**. 그때는 둘을 한 rev로 한 번에 옮긴다.

## 보안

권한 설계는 물음 일곱 개다([권한](../design/permissions.md#한눈에)). 여기에 드는 것은: 도구가 agent에 붙어 있는가, gate가
무엇이라 하는가, 사람이 동의했는가, 그 사람이 답해도 되는가, 실행 직전의 다시 보기다.

- **agent가 부르는 renderer 함수(`callRendererFunction`).** 이름만 다른 클라이언트 도구 호출이다: 화면이 agent를 위해 무엇을
  실행하고 값을 돌려준다. StoneTread에는 그것이 모든 지킴과 함께 있다: `RunsOn::Client`, `client_tool` 질문, 시간 한도, 결과에
  대한 `may_answer`. 언젠가 wire가 생기면 프레임워크는: renderer 함수를 도구처럼 agent에 붙였을 때만 내놓고, 메시지가 나가기
  전에 gate를 거치게 하고(기기를 읽는 함수는 사람이 승인할 일이다), 호출을 행으로 저장하고(인계가 잃는 메모리의 표
  `PendingCalls`가 아니라. `a2ui/src/agent/calls.rs:245-258`도 두 번째 표가 id를 다시 쓰는 것을 경고한다), 첫 답만 받고, 값을
  모델에게 믿지 않는 글로 줘야 한다. 1.0 세션에서는 모델이 그런 호출을 스스로 쓸 수 있으므로(`calls.rs:144-151`) gate를 지침에
  맡길 수 없다. 지금은 막을 것이 없다: AG-UI에 나르는 것이 없다.
- **renderer가 부르는 agent 함수(`callAgentFunction`).** 사람의 브라우저가 클라이언트가 고른 인자로, 모델의 차례 밖에서 서버의
  코드를 바로 부르는 것이다. crate가 주는 대로면 StoneTread의 확인을 하나도 지나지 않는다: `AgentResolver`가 붙이지 않았고,
  gate도 승인도 계정도 다시 보기도 `allowed_by`의 기록도 없다. `requiresUserActivation`은 renderer만 지키므로 서버가 기댈 수
  없고(`a2ui/src/agent/functions.rs:110-116`), 인자는 `checking_schemas()`를 쓰지 않으면 확인 없이 온다. 언젠가 내놓는다면 새
  출처("이 사람이 화면에서 불렀다")의 도구 호출이어야 하고 권한 설계의 길을 모두 지나야 한다: 붙어 있고, 보낸 사람을 시킨
  사람으로 gate를 거치고, gate가 물으면 승인되고, 기록되고, 한도가 있다. 지금은 이것도 막을 것이 없다.
- **질문에 답하는 단추.** A2에서는 surface를 모델이 아니라 프레임워크가 저장된 질문으로 만든다. 그래서 Q3의 규칙이 지켜진다:
  질문은 실행될 저장된 도구와 인자를 보인다. 답은 있는 길로 가므로 `may_answer`와 기억의 확인을 그대로 지난다. 새 권한은 없다.
  **피할 위험:** 서버가 동작을 답으로 읽기 시작하면, agent가 쓸 수 있는 어느 surface든 "자세히"라고 쓴 단추에 다른 agent의
  승인에 답하는 동작을 실을 수 있다. 누르는 사람은 답해도 되는 사람이라 확인이 통과한다. `ToolEvent::Activity`는 자유로운
  JSON이고 고칠 수도 있어서(`tool.rs:871-899`) 내보낼 때 내용을 믿을 만하게 거를 수 없다. 그래서 첫걸음에서는 **화면만** 동작을
  답으로 바꾸고, 그것도 interrupt나 `stonetread.question` 카드에서 받은 surface에서만이다. 서버는 동작을 답으로 읽지 않는다.
  두 번째 걸음은 실려 온 동작을 **모델에게 하는 말**로만 읽는다.
- agent가 쓴 surface는 `openUrl`도 실을 수 있다. 그것을 막는 것은 앱의 catalog다(`CatalogConfig::keeping_functions`).
  nodeul-web은 surface의 링크를 이미 조심해서 다룬다(`web/docs/concept.md`의 `Links` 문단).

## 의존의 비용

| | |
| --- | --- |
| 가져오는 법 | git rev `5837d33`. `deny.toml:35-36`이 이 저장소를 이미 허락하고 rev를 요구한다 |
| 크기 | `a2ui/src`의 Rust 32,600줄쯤 **[돌림: wc]** |
| 기능 없이 끌려오는 것 | `serde`, `serde_json`, `thiserror`, `jsonptr 0.8.1`, `unicode-ident` **[돌림: cargo tree --offline]**. StoneTread의 lock에는 `jsonptr 0.8.1`만 빼고 다 있다. lock의 것은 `jsonptr 0.7.1`이라 두 번째 판이 생기고 `cargo deny`가 경고한다(`deny.toml`, `multiple-versions = "warn"`) |
| `ag-ui` 기능과 함께 | 같은 checkout의 `ag-ui`가 더해진다: 위의 [고정한 rev](#고정한-ag-ui-rev) |
| `schema-validation`이나 `author`와 함께 | `jsonschema =0.61.2`와 그 나무가 더해진다. 여기의 어느 걸음에도 필요 없다 |
| 여기서 빌드되는가 | 프로토콜 모듈은 `default-features = false`로 오프라인에서 빌드됐고 분석의 확인을 돌렸다 **[돌림]**. StoneTread를 그것에 붙여 빌드하지는 않았다 |
| 밝힌 안정성 | manifest의 `0.5.0-alpha.3`, 내지 않았다, 2026-11-16의 breaking commit 셋 |
| 그 셋이 crate의 사용자에게 깨뜨린 것 | `SurfaceSpec`이 non-exhaustive가 됐다. `FunctionResponse`, `FunctionCall`, `CallRendererFunction`의 모양이 바뀌었다. `AgentPayload::operation()`의 돌려주는 타입이 바뀌었다. `Operation`에 variant 둘이 생겼다. v0.9에서 없는 경로의 지우기가 바뀌었다. `unallowed_parent`와 `unallowed_child`가 코드가 됐다. 지침 조각의 글이 바뀌었다. 그린 `render_a2ui` 호출의 인자가 바뀌었다(`docs/migration-0.5.md`, `138a1e0`과 `5837d33` 사이에 더한 항목). StoneTread는 그 crate를 쓰지 않으므로 지금 닿는 것은 없다 |
| 라이선스 | crate는 MIT. 들여온 schema와 묶음은 Apache-2.0 |

첫걸음은 crate를 내보내는 빌드 밖에 둔다(dev-dependency). 실제 renderer의 바탕과 같게 판단하는 확인기라는 그 crate의 가장
강한 부분을 가장 싸게 쓰는 길이다.

## 모르는 것

| # | 모르는 것 | 싸게 알아내는 법 |
| --- | --- | --- |
| 1 | 실제 클릭이 무엇을 내는가: React renderer에서 바인딩을 푼 뒤의 context(친 글, 고른 것) | nodeul-web의 설정을 복사한 곳에서 jsdom으로 vitest 시험 하나: 미리 만든 surface로 `A2UIProvider`와 `A2UIRenderer`를 올리고, 누르고, `onAction`을 적는다. nodeul-web은 위젯을 이미 이렇게 시험한다(`web/src/pages/home.test.tsx:53`) |
| 2 | 미리 만든 surface가 CopilotKit의 renderer에서 기본 catalog로 어떻게 보이고 움직이는가 | 같은 시험과 브라우저에서 한 번 보기 |
| 3 | `A2UIProvider` 하나가 nodeul의 catalog와 기본 catalog를 함께 쥘 수 있는가. 바탕은 목록을 받는데(`web_core`의 `message-processor.js:52`) nodeul-web은 그 prop에 catalog 하나를 쓴다 | provider의 타입을 읽고 시험 하나 |
| 4 | `createA2UIMessageRenderer`가 붙을 때 `MESSAGES_SNAPSHOT`으로 온 surface와 내용에 다른 열쇠가 있는 surface를 그리는가 | `q14` 같은 실제 CopilotKit 바탕의 탐침. 표준 클라이언트는 둘 다 쥔다 **[돌림]** |
| 5 | 한 메시지 id 아래에서 activity의 종류가 바뀔 때, `deleteSurface`가 마지막 동작일 때, `a2ui_operations`에 `ACTIVITY_DELTA`가 올 때 클라이언트가 하는 것 | `qNN` 탐침의 경우 셋 |
| 6 | StoneTread의 엔진을 지나는 `a2ui-surface` activity: 살아서, 늦게 붙어서, 인계 뒤에 | 그것을 내는 도구로 `probe_server`에 대한 `real/` 탐침 하나. 분석은 코드의 길만 읽었다 |
| 7 | rev가 다를 때의 `ag-ui` 꾸러미 둘 | 의존을 이을 때 `cargo tree -d`. `5837d33`을 한 번 가져와야 한다 |
| 8 | 실제 renderer에 대한 함수 호출. 하네스가 지나지 않는다 | wire가 생길 때까지 범위 밖 |
| 9 | 원래의 middleware가 함수 호출을 나르게 되거나 동작의 길을 바꿀지. 깔린 0.0.16을 읽었다 | 웹의 꾸러미를 다음에 올릴 때 다시 읽는다 |
| 10 | 양식이 답을 만들게 되면 엔진이 답을 `response_schema`에 견줘야 하는가 | 걸음 3의 설계 문제다. 탐침이 아니다 |
| 11 | run이 도는 중의 CopilotKit 기본 동작의 길. interrupt가 열렸을 때와 한가할 때만 돌렸다 | 아래 탐침에 경우 하나 더 |

## 사용자가 정할 것

1. **A2를 하는가.** 모든 화면에 일반 renderer 하나(A2)인가, nodeul-web이 종류마다 손으로 그리는가(D). 둘 다 interrupt를 둔다.
2. **미리 만든 surface가 쓰는 catalog와 A2UI 판.** 기본 catalog는 웹 컴포넌트가 필요 없고 보기가 평범하다. nodeul-web은 A2UI
   1.0을 자기 catalog `nodeul://catalog/widgets/v1`로 그리고(`web/src/components/widget/catalog.tsx:22`,
   `web/src/components/widget/surface.tsx:27`), 그 `Button`은 기본의 것과 다르다. surface는 그것이 말하는 catalog id를 등록한
   renderer만 그린다(`a2ui/src/adapters/agui/ops.rs:22-46`). 분석의 제안: 기본은 1.0의 기본 catalog로 하고, 앱이 builder를 바꿀
   수 있게 한다.
3. **단추의 글.** 프레임워크에는 지역화가 없다. builder가 글을 받아야 한다.
4. **StoneTread가 실행할 때 `ag-ui-a2ui`에 기대도 되는가**(걸음 2). git rev로 가져오는 내지 않은 alpha이고, 마지막 commit 셋이
   모두 breaking이다.
5. **surface의 동작이 서버에서 질문에 답해도 되는가.** 제안은 지금은 아니다(위의 [보안](#보안)): 그러지 않으면 agent가 쓴
   surface가 다른 agent의 승인에 답하는 단추를 실을 수 있다.
6. **걸음 2에서, agent 여럿인 thread에서 누가 agent의 surface의 클릭을 읽는가.**

기다릴 것과 그 까닭:

- **함수 호출.** 원래의 AG-UI middleware가 그것을 나를 때까지. 그때까지 막을 wire가 없다. StoneTread에는
  `callRendererFunction`의 막힌 짝이 이미 있다: 클라이언트 도구다.
- **기다리는 질문에 A1.** A2UI 동작의 길이 interrupt에 답할 수 있는 클라이언트가 생길 때까지.
- **agent 층을 실행할 때 쓰는 것(지침, 모델의 A2UI 읽기, 다시 하기).** 모델이 surface를 쓰는 agent라는 제품의 필요가 생길 때까지.
- **`sendDataModel`에 기대는 것.** AG-UI 어댑터에 renderer가 돌려보내는 데이터 모델을 읽는 곳이 없다.

## 돌려 본 것

작업의 임시 디렉터리에서 돌렸고 남아 있지 않다. nodeul-web의 `node_modules`와 ag-ui-rust의 복사본을 읽었고, 자기 디렉터리 밖에는
아무것도 쓰지 않았다. 2026-11-16, nodeul-web에 깔린 꾸러미로 돌렸다.

| 탐침 | 무엇을 돌렸나 | 결과 |
| --- | --- | --- |
| `probe-client.mjs` | 실제 `@ag-ui/client` 1.0.2와 `@copilotkit/core` 1.88.0을 `conformance/agui-client/harness.mjs`와 `ck.mjs`로 | P1a: interrupt의 `metadata.stonetread.surface`가 바뀌지 않고 남는다. P1b, P1c: `stonetread.question` 내용 안의 A2UI 동작과 `a2ui-surface` 내용 안의 다른 열쇠가 남는다. P2a: interrupt가 열렸을 때 기본 A2UI 동작의 길은 요청을 보내지 않고 `onError`가 `Thread has 1 pending interrupt(s) not addressed by resume: q1`을 받는다. P2b: 동작의 context를 `resume` 항목으로 바꾸면 보내지고 interrupt가 풀린다. P2c: interrupt가 없으면 `forwardedProps.a2uiAction.userAction`이 바뀌지 않고 `run()`에 닿고 user 메시지는 더해지지 않는다 |
| `probe-renderer.mjs` | `@a2ui/web_core` 0.15.0의 `MessageProcessor`를 그 기본 catalog로, 1.0과 v0.9 | 승인과 묻기 surface를 두 판 모두 받는다. 컴포넌트 14개 가운데 14개, 7개 가운데 7개를 쥔다. 1.0에서 `-`가 든 id를 거절한다. 내보낸 동작은 surface가 쓴 context를 담는다 |
| `rs`(`cargo run --offline`) | `5837d33`의 `ag-ui-a2ui`, `default-features = false`, `Catalog::basic_for`로 `MessageProcessor` | 같은 네 surface를 받는다. `-`가 든 id를 1.0에서 `messages[0].createSurface.components[7].id`의 `invalid_value`로 거절하고 v0.9에서는 받는다 |
| `cargo tree --offline --locked -p ag-ui-a2ui` | 기능 없이, 기본 기능으로, `ag-ui`로 의존 목록 | 위의 [의존의 비용](#의존의-비용) |
| `git diff --stat 138a1e0 5837d33 -- crates/ag-ui` | | 비어 있다 |

탐침에 쓴 승인 surface, A2UI 1.0(줄였다):

```json
{"version": "1.0", "createSurface": {
  "surfaceId": "stonetread-question-<question id>",
  "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
  "dataModel": {"message": "Send the mail?", "tool": "send_mail", "arguments": "{\"to\":\"a\"}"},
  "components": [
    {"id": "root", "component": "Card", "child": "body"},
    {"id": "body", "component": "Column", "children": ["message", "tool", "arguments", "buttons"]},
    {"id": "message", "component": "Text", "text": {"@path": "/message"}},
    {"id": "buttons", "component": "Row", "children": ["approve", "thread", "always", "reject"]},
    {"id": "thread", "component": "Button", "child": "thread_label",
     "action": {"event": {"name": "stonetread.answer",
                          "context": {"questionId": "<question id>", "approved": true, "remember": "thread"}}}},
    {"id": "thread_label", "component": "Text", "text": "Approve in this thread"}
  ]}}
```

모델이나 사람에게서 온 글(질문의 글, 도구의 인자, 고를 것)은 데이터 모델에 두고 바인딩으로 읽으므로 컴포넌트의 나무를 바꿀 수
없다.
