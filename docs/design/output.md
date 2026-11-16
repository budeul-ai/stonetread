# 출력부

프로토콜과 전달. AG-UI를 아는 유일한 곳으로, 들어오는 요청을 읽어 실행부에 넘기고 저장된 이벤트 기록을 읽어 구독자에게 보낸다. DB에 아무것도 쓰지 않는다.

출력부는 프로토콜과 전달을 맡는다. AG-UI를 아는 곳은 여기뿐이다. 들어오는 요청을 읽어 실행부에
넘기고, 저장된 이벤트 기록을 읽어 구독자에게 보낸다. **출력부는 DB에 아무것도 쓰지 않는다.** 메시지,
run, 질문, 이벤트를 쓰는 것은 [실행부](runtime.md)다. 컴포넌트는 `agui`, `EventTailer`,
`ThreadProjection`, `Subscriptions`다([전체 구조](overview.md#출력부)).

**출력은 thread에 붙고, thread의 이벤트 기록은 DB에 있다.** run은 이벤트를 내고, 클라이언트는
thread를 구독한다. 어느 pod에 붙어도 같은 이벤트를 같은 순서로 받는다(O2, O9). run은 연결과 따로
살고(O3), 한쪽의 승인 답이 다른 쪽에도 보인다(O6).

## 들어오는 것

`receive`는 AG-UI 요청을 여기서 읽는다(`agui`). 요청에서 질문의 답, 결과를 기다리던 클라이언트 도구
호출의 결과, 사람의 새 메시지, 화면이 내놓은 도구를 읽어 실행부에 넘긴다. 기다리는 질문의 답은 요청의
`resume`에 실려 오고, 기다리지 않는 질문의 답은 `metadata.stonetread.questionId`가 붙은 사람의 메시지로
온다. 저장은 실행부가 한다. 클라이언트는 메시지 목록 전체를 보내므로, 그 밖의 메시지는 읽지 않고
버린다. 무엇을 저장하는지는 [실행부의 run lifecycle](runtime.md#run-lifecycle-누가-언제-도는가)에 있다.

- **본문은 ag-ui-rust의 호환 경계로 읽는다**(`agui::decode`, axum extractor `agui::Input`). 그냥 serde가 받지 않는 것
  (`forwardedProps: null` 같은 것)도 받고, `Content-Type`이 없어도 읽는다. 그 경고는 `tracing`으로 남긴다. `Input`의
  본문 한도는 16 MiB이고 route가 `agui::InputLimit`으로 바꿀 수 있다. 넘으면 413이다. 표준 클라이언트는 요청마다
  서버 도구의 결과까지 메시지 목록 전체를 보내므로 긴 thread의 요청은 크다([API](api.md#ag-ui-요청-받기)).
- **사람의 메시지는 모두 넘긴다.** 무엇이 새것인지는 저장소가 id로 가른다(이미 그 thread에 있는 id는 다시 저장하지
  않는다). 저장소에는 id로 메시지를 찾는 읽기가 없다. 글이 없는 메시지는 빠지고 그림 같은 내용 조각은 버린다.
  `metadata.stonetread`에서는 `questionId`만 읽고, 메시지의 다른 `metadata` 열쇠는 둔다.
- **tool 메시지는 그 thread에서 지금 결과를 기다리는(`awaiting_client`) 클라이언트 도구 호출을 가리킬 때만 결과다.**
  요청은 그런 호출을 한 번 읽어 그것과 맞추고, 결과는 그 메시지의 id로 저장한다. 화면은 서버 도구의 결과도 되돌려
  보내고 이미 결과가 있는 호출의 tool 메시지도 다시 보내므로, 그 밖의 tool 메시지는 오류 없이 버린다. tool 메시지의
  id가 그 thread에 저장된 다른 메시지의 것이면 요청 전체가 `INVALID_ARGUMENT`이고 아무것도 저장하지 않는다.
- **보지 않는 것:** `threadId`, `runId`, `parentRunId`, `state`, `context`, `forwardedProps`. 공유 상태는 run만 바꾼다.
- `resume`의 `remember`가 `"thread"`도 `"always"`도 아니면 요청 전체가 `INVALID_ARGUMENT`다.

`resume`으로 온 답도 `answer()`와 같은 확인을 지난다(`may_answer`,
[누가 답할 수 있는가](runtime.md#누가-답할-수-있는가)). 답마다 보는 차례는 셋이다.

1. **질문이 아직 열려 있는가.** 이미 닫힌 질문의 답은 건너뛰고 요청의 나머지를 처리한다. 건너뛴 것은
   `Received.skipped_answers`에 있다. 두 화면이 같은 승인에 답했을 때 늦은 쪽의 새 메시지를 잃지 않는다.
2. **보낸 사람이 답해도 되는가.** 안 되면 요청을 통째로 받지 않는다(`ANSWER_NOT_ALLOWED`).
3. **기억하게 내놓은 질문인가.** 아니면 요청을 통째로 받지 않는다(`REMEMBER_NOT_OFFERED`).

통째로 받지 않을 때는 그 요청의 메시지도 저장하지 않는다. `answer()`는 닫힌 질문에 `QUESTION_NOT_PENDING`을
돌려준다.

- **`status: cancelled`인 `resume` 항목은 건너뛴다.** 아무것에도 답하지 않고 질문은 열린 채다. 거절은 `resolved`
  항목의 `{"approved": false}`다. 표준 클라이언트는 열린 interrupt마다 항목을 하나씩 보내므로, 한 agent의 승인에
  답한 사람은 다른 agent의 것에도 `cancelled` 항목을 보낸다.
- **아무것도 가져오지 않은 요청도 스트림을 받는다.** 항목이 모두 건너뛰어지고 다른 것도 없으면, 열린 interrupt를 싣는
  `RUN_FINISHED`로 끝나는 따라잡기 run 하나가 나간다(아래 [끝나는 방법](#끝나는-방법)). 아무것도 저장하지 않는다.
- **클라이언트 도구의 결과도 `may_answer`를 지난다.** 앱이 `may_answer`를 주었으면 사람이 이 요청으로 보낸 결과도 답처럼
  본다. 안 되면 요청을 통째로 받지 않는다(`ANSWER_NOT_ALLOWED`). 앱이 부르는 `submit_tool_results`는 보지 않는다.

## 이벤트 기록

- **순번은 DB가 준다.** 이벤트는 저장될 때 thread 안의 이벤트 순번을 받고, 커밋된 뒤에야 구독자에게
  나간다. SSE의 `id:`가 이 이벤트 순번이다. 이벤트를 쓰는 것은
  [실행부](runtime.md#이벤트-쓰기와-속도)다.
- **그래서 클라이언트가 본 것은 모두 저장된 것이다.** pod가 죽어도 화면과 기록이 어긋나지 않고,
  끊겼다 돌아온 클라이언트의 위치는 어느 pod에서나 통한다.
- **다른 pod의 구독자는 기록을 따라 읽는다.** pod는 자기에게 붙은 구독자가 보는 thread들의 순번을
  한 번의 조회로 확인하고, 움직인 thread의 새 이벤트만 읽는다. 움직인 thread들은 16개까지 함께 읽으므로 느린 읽기
  하나는 자기 thread만 늦춘다. run이 도는 thread는 쓰기 주기마다,
  나머지는 1초에 한 번 확인한다. 같은 pod의 구독자는 방금 쓴 묶음을 바로 받는다.
  ([결정 C](decisions.md))
- **보내는 규칙은 하나다.** 구독자마다 위치가 있고, 이벤트는 그 순번이 위치 + 1일 때만 보낸다.
  아니면 DB에서 읽는다. 방금 쓴 묶음을 같은 pod의 구독자에게 바로 주는 것은 이 규칙 위의 지름길이다.
  그래서 길이 둘이어도 이벤트를 건너뛰거나 순서가 바뀌지 않는다.
- **지연.** run이 도는 thread에서 같은 pod는 한 쓰기 주기, 다른 pod는 두 쓰기 주기 안이다. 100ms라면
  0.1~0.2초다. run이 없는 thread의 소식은 다른 pod에서 1초쯤 늦을 수 있다.
- **저장하는 단위와 보내는 단위가 같다.** 한 행이 이벤트 하나다. 이벤트 하나가 모델의 조각 하나는 아니다: 실행부가
  한 메시지의 잇단 조각을 이어 붙여 쓴다([실행부](runtime.md#이벤트-쓰기와-속도)).
- **이벤트는 쓰인 지 24시간 뒤에 지운다. 도는 run의 이벤트는 지우지 않는다([결정 J](decisions.md)).** 감싸는 run의 이벤트도 같다. 대화 내역은 메시지에 남는다.
  어디까지 지웠는지는 `last_pruned_event_seq`에 있다.

## 표준 클라이언트가 스트림에 요구하는 것

웹이 쓰는 `@ag-ui/client` 1.0.2에 이벤트 순서를 직접 넣어 확인했다. 무엇을 어떻게 확인했는지는
[설계 검토](review.md)에 있다. 구독은 아래 규칙을 지킨다.

| 표준 클라이언트의 동작 | 설계가 따르는 방법 |
| --- | --- |
| 스트림의 첫 이벤트는 `RUN_STARTED`여야 한다 | 구독은 run의 처음에서 시작하거나, 따라잡기 이벤트를 먼저 보내고 시작한다 |
| run 밖에는 `RUN_STARTED`와 `RUN_ERROR`만 올 수 있다. 다른 이벤트 하나가 끼면 스트림 전체가 거부되고 그 뒤는 모두 잃는다 | 사람의 메시지는 run 밖이면 감싸는 run의 `RUN_STARTED`에 싣고, run 도중이면 그 run의 `CUSTOM` 이벤트로 보낸다 |
| 한 스트림에서 run이 겹칠 수 없다. 차례로 이어지는 것은 받는다 | thread는 run을 한 번에 하나만 돌린다 ([결정 B](decisions.md)) |
| 이미 가진 내용을 다시 받으면 글자와 인자가 두 번 붙는다. 오류도 경고도 없다 | 클라이언트가 가진 것을 다시 보내지 않는다. 무엇을 가졌는지 모르면 대화 스냅숏으로 맞춘다 |
| `MESSAGES_SNAPSHOT`은 id가 같은 메시지를 바꾸고, 빠진 메시지를 지운다. 순서는 바꾸지 않고 새 메시지는 끝에 붙인다. 생각(reasoning) 메시지는 지우지 않는다 | 대화 스냅숏에는 메시지를 전부 싣는다. 메시지마다 `metadata.stonetread.messageSeq`를 실어 웹이 순서를 맞출 수 있게 한다 |
| 성공이나 취소로 끝난 `RUN_FINISHED`는 클라이언트가 기억하던 열린 interrupt를 지운다 | `RUN_FINISHED`는 run의 상태가 무엇이든 thread의 열린 interrupt를 모두 싣는다. 열린 interrupt가 없을 때만 `outcome`이 `success`나 `cancelled`다 |
| interrupt가 열려 있으면 클라이언트는 모든 interrupt에 답하는 요청만 보낼 수 있다 | 답은 질문에 적히고, 그 agent의 다음 run이 답이 온 도구 호출부터 이어 간다. 기다리는 질문이 열린 동안 그 agent의 run은 줄에서 기다리고, 다른 agent의 run은 나아간다([결정 H](decisions.md)) |
| `outcome`은 `success`, `interrupt`, `cancelled` 셋뿐이다. 모르는 값은 `success`로 읽힌다 | 실패는 `RUN_ERROR`로 낸다. 새 `outcome`을 만들지 않는다 |
| 글쓴이 같은 추가 정보는 `metadata`에만 실린다. 다른 필드는 버려지고, `metadata: null`은 스트림을 깨뜨린다 | 글쓴이는 `metadata.stonetread.author`다 |
| `metadata`는 열쇠 하나씩 얕게 합친다 | `metadata.stonetread`는 보낼 때마다 통째로 보낸다. 일부만 보내면 앞에 보낸 것이 지워진다 |
| SSE의 `id:`를 표준 파서는 읽지 않는다 | 이벤트 순번은 웹의 agent 클래스가 스트림을 직접 읽어 기억한다 |
| CopilotKit은 run의 스트림이 **끝난 뒤에야** 클라이언트 도구를 실행한다 | run 요청의 응답은 thread가 화면을 기다리게 되면 끝난다 |

StoneTread가 `metadata`에 싣는 것은 모두 `metadata.stonetread` 아래에 있다: `author`, `messageSeq`,
`incomplete`, `questionId`, `allowedBy`, `approvedBy`. 뒤의 둘은 그 호출이 어떻게 허용됐는지(`approval`, `grant`,
`gate`)와 누가 승인했는지이고, tool 메시지에만 실린다. 그것도 실행하고 돌아온 호출의 결과에만 있다: 성공했든
실패했든, 도구가 스스로 멈췄다고 했든("Stopped: ..", 상태 `cancelled`) 그렇다. 돌아오지 않은 결과 대신
프레임워크가 쓴 결과(결과를 모른다는 문장)에는 둘 다 없고, 거절(gate의 것도 사람의 것도), 만료, `ask_user`,
클라이언트 도구의 결과(화면의 것이다)에도 없다. 살아 있는 `TOOL_CALL_RESULT`와 스냅숏의 tool 메시지에 같게
실린다. `approvedBy`는 `approval`과 `grant`와 함께만 있고 지금은 `{"id"}`다: 두 저장소가 답한 사람과 기억한
승인을 준 사람의 id만 두므로 이름이 따라오지 않는다(모양은 이름을 둘 수 있다). 앱이 보내는 메시지에는 이 둘을
둘 수 없다. `metadata`, custom 이벤트의 이름, activity의 종류는 앱도 쓰는 열린 자리라서
StoneTread의 것은 그 열쇠 아래에 두거나 `stonetread.`를 붙인다(`stonetread.message`, `stonetread.interrupts`,
`stonetread.question`). 그래서 도구가 보내는 custom 이벤트(`ToolEvent::Custom`)의 이름이 `stonetread.`로 시작하면
화면에 보내지도 저장하지도 않고, 호출마다 WARN 한 줄(thread, run, 호출, 이름)을 남긴다. AG-UI도 자기 몫을
`ag-ui` 열쇠 하나 아래에 둔다. 메시지가 가진 앱의 `metadata` 열쇠는 그대로
두고 `"stonetread"`만 StoneTread의 것이다. tool call의 시작에는 StoneTread의 `metadata`를 싣지 않는다. 클라이언트가
그것을 메시지가 아니고 호출에 붙이기 때문이다.

스킬을 읽는 것(`read_skill`, `read_skill_file`)과 toolset 도구를 부르는 것(`notion__search` 같은 것)은 화면에
보통의 도구 호출로 나간다. wire에 새로 생기는 것은 없다([스킬과 toolset](skills-and-toolsets.md)).

**단계의 이벤트.** 모델 호출마다 `STEP_STARTED`, `STEP_FINISHED`를 내지 않는다. 압축만 이름 `compaction`의
`STEP_STARTED`와 `STEP_FINISHED`로 감싼다.

## 구독

구독은 thread 하나의 이벤트를 받는 스트림이다. 시작하는 방법이 셋이고, 끝나는 방법이 둘이다.

### 시작하는 방법

| | 언제 | 받는 것 |
| --- | --- | --- |
| `join` | 화면을 처음 열 때. 클라이언트가 무엇을 가졌는지 모르거나 믿을 수 없을 때 | 지금 상태 전체, 그리고 그 뒤의 이벤트 |
| `after(n)` | 이벤트 순번 n까지 정확히 적용한 클라이언트가 돌아왔을 때 | n 다음의 이벤트 |
| `beginning` | 기록 전체를 다시 볼 때. 도구와 테스트에서 쓴다 | 지운 범위(`last_pruned_event_seq`) 뒤의 첫 `RUN_STARTED`부터. 머리가 지워진 run의 나머지는 건너뛴다 |

스트림이 run 중간에서 시작하면 표준 클라이언트가 받지 못한다. 그래서 그 화면이 지금 상태를
따라잡도록 **따라잡기 이벤트**(`catch_up`)를 먼저 보낸다. 따라잡기 이벤트는 thread의 이벤트 기록과 저장된 것으로
만들므로 어느 pod에서 만들어도 같다. 기록에 없는 것이라 순번이 없다. 도는 run의 따라잡기는 ag-ui-rust의
`RunProgress`와 `Prelude`가 만들고, 그 밖의 따라잡기는 StoneTread가 저장된 것에서 만든다.

`join`인데 run이 돌고 있을 때:

```
RUN_STARTED                         도는 run의 것
MESSAGES_SNAPSHOT                   저장된 메시지와, 도는 run이 내보냈지만 저장하지 않은 것
                                    (지금 단계의 생각과 답, 그 tool call과 인자)
                                    activity는 위치 k의 내용
STATE_SNAPSHOT                      끝난 run이 남긴 공유 상태에
                                    도는 run의 상태 이벤트를 k까지 적용한 것
TEXT_MESSAGE_START    m7            쓰는 중인 메시지를 다시 연다
TEXT_MESSAGE_CONTENT  m7  "지금까지 쓴 글자 전부"
                                    열려 있는 tool call, 생각, step도 같은 방식으로 다시 연다
...                                 그 뒤의 이벤트
```

- **만드는 법.** 도는 run의 `RUN_STARTED`부터 위치 k까지의 이벤트를 `RunProgress`로 접고(저장된 대화로 먼저
  채운다), `Prelude`가 이벤트를 만든다. 대화는 저장된 메시지에, 같은 이벤트를 ag-ui-rust의 클라이언트
  `Applier`로 접은 것을 더해 채운다. `Applier`는 저장된 activity와 thread의 공유 상태로 시작한다. 거기서
  저장되지 않은 메시지를 더하고, activity와 공유 상태는 `Applier`의 것으로 바꾼다. 단계의 생각과 답은 응답이
  끝난 뒤에야 저장되고, activity와 공유 상태는 run이 끝날 때만 행에 쓰이기 때문이다. 열린 것의 글은 `Prelude`가
  목록에서 빼고 다시 열므로 두 번 가는 것이 없다. `Applier`가 나타내지 못하는 경우가 나오면 그 라이브러리를 고쳐
  쓰지 않고 알린다. 따라잡기의 `RunProgress`와 `Applier`는 시작마다 저장소를 읽어 새로 만든다. 운영의 확인에 쓰는
  thread의 것은 대화를 읽은 위치보다 늦을 수 있어 쓰지 않는다.
- **읽는 차례.** `join`은 대화를 한 순간에 한 번 읽는다(`Store::conversation`,
  [저장부](storage.md#한-트랜잭션에-드는-것)). thread 행(k, 공유 상태, 도는 run), 보이는 메시지, 그리고 열린 질문과 기다리지 않는
  질문(카드)이다. 모두 k의 것이다. 답한 카드, run의 끝이 바꾼 activity, 저장된 메시지는 모두 이 읽기에 들거나(k 앞)
  실시간으로 온다(k 뒤). 두 순간에 나누어 읽으면 붙는 화면에 카드나 activity가 낡은 채 남았다.
  - `after(n)`은 thread 행과 이벤트를 읽고, 대화는 그것이 `join`으로 바뀔 때만 읽는다. run을 다시 여는 것은 대화
    없이 그 run을 다시 보내고, 보이는 메시지는 그 run이 앞의 run의 호출에 답할 때만 읽는다.
  - `beginning`과 `watch`는 대화를 읽지 않는다.
- **다른 agent의 기다리는 질문이 열려 있으면** 따라잡기는 먼저 따라잡기 run 하나를 보낸다. 그 run의 `RUN_FINISHED`가
  열린 interrupt를 싣는다. 그다음 도는 run의 따라잡기를 보낸다. thread를 연 화면은 열린 승인을 도는 run이 끝날 때가
  아니라 바로 본다. 표준 클라이언트(`@ag-ui/client` 1.0.2)는 그 interrupt를 다음 `RUN_STARTED` 뒤에도 쥐고 있다.

`join`인데 도는 run이 없을 때:

```
RUN_STARTED                         따라잡기 run. 저장된 run이 아니다
MESSAGES_SNAPSHOT
STATE_SNAPSHOT
RUN_FINISHED                        열린 interrupt가 있으면 outcome: interrupt로 싣는다
...                                 그 뒤의 이벤트
```

이 따라잡기는 이벤트를 접어 만들지 않고 저장된 것에서 만든다. 열린 interrupt는 질문에서 읽는다. 그래서 마지막
run이 무엇으로 끝났든(`RUN_ERROR`여도) 열린 interrupt가 실리고, 이벤트가 지워졌어도 된다. 따라잡기 run의 id는
`"catch-up {thread_id} {위치}"`다. thread와 위치에서 정해지므로 어느 pod가 만들어도 같고, 공백이 있어서 저장된 run의
id와 부딪칠 수 없다. 위의 다른 agent의 interrupt를 싣는 따라잡기 run도 같은 id를 쓴다. 공백이 든 run id는 이것과
감싸는 run의 id(아래 [run이 아닌 소식](#run이-아닌-소식)) 둘뿐이다. id의 규칙(`INVALID_ID`)은 StoneTread가 저장하고
받는 id의 것이다. 클라이언트가 이 id를 되돌려 보내도(`parentRunId`로) `receive`가 그것을 읽지 않으므로 해가 없다. `join`은 언제나
`STATE_SNAPSHOT`을 보내고, thread에 공유 상태가 없으면 `{}`다. 붙는 클라이언트가 가진 상태는 믿지 않는다.

`after(n)`인데 n이 run 중간일 때:

```
RUN_STARTED                         n이 든 run의 것
TEXT_MESSAGE_START    m7            n 시점에 열려 있던 것을 다시 연다. 내용은 보내지 않는다
...                                 n 다음의 이벤트
```

n이 든 run의 `RUN_STARTED`부터 n까지를 `RunProgress`로 접어, 열린 것의 `START`만 다시 보낸다(`reopen_only()`).
클라이언트가 이미 가진 id의 `START`는 아무것도 만들지 않고 검증기에게만 "열려 있다"고 알린다.
그래서 내용을 다시 보내지 않아도 n 다음의 글자가 이어 붙는다. 감싸는 run 안이면 그 `RUN_STARTED`만 다시
보낸다.

- n이 run의 끝 이벤트이거나 n 다음이 `RUN_STARTED`이면 따라잡기 이벤트가 없다.
- n 다음의 이벤트가 이미 지워졌으면(n이 `last_pruned_event_seq`보다 작으면) `after(n)`은 `join`으로 바뀐다. n이 마지막
  이벤트 순번보다 크면 `join`과 같다.
- n이 든 run의 `RUN_STARTED`가 이미 지워졌으면 `after(n)`은 `join`으로 바뀐다. run 중간에서 시작하는 스트림은
  검증기도 표준 클라이언트도 받지 않는다.

run 요청의 응답도 구독이다. 클라이언트가 보낸 위치(`after`)에서 시작하고, 위치가 없으면 `join`으로
시작한다.

- **프레임의 순번.** 저장된 이벤트의 프레임은 자기 순번을 싣는다(`Frame.seq`, SSE의 `id:`). 따라잡기의 프레임에는
  순번이 없고, 마지막 프레임만 따라잡기가 데려다 주는 위치를 싣는다(`join`은 k, `after(n)`은 n). 그래서 한가한
  thread에 `join`한 클라이언트도 그 위치로 다시 붙을 수 있다.
- **보던 중에 다음 이벤트가 지워졌으면** 그 구독은 끝난다. 하루 넘게 뒤처진 구독자만 이것을 만난다. 클라이언트는
  `after`로 다시 붙고 그것이 `join`으로 바뀐다. run 중간의 스트림에 `join` 따라잡기를 끼우면 클라이언트가 받지 않는다.
  지운 자리(`last_pruned_event_seq`)보다 위의 구멍은 지운 것이 아니다. 구독은 주기마다 다시 읽고, 2초 뒤에도 구멍이
  그대로면 `STORE_FAILED`와 오류 기록으로 끝난다. 기록을 따라 읽는 것은 구멍을 넘어가지 않는다.
- **읽지 못하는 저장된 이벤트**는 그 구독자에게 건너뛰고 기록을 남긴다. 저장소를 읽는 것이 실패하면 세 번(50, 200,
  800ms) 더 해 보고, 그래도 안 되면 `STORE_FAILED`로 구독이 끝난다.
  - 따라잡기는 자기 위치까지의 이벤트를 모두 가졌는지 본다. 모자란 읽기는 한 번 더 읽고, 그래도 모자라면 시작이
    `STORE_FAILED`로 실패한다.
  - 따라잡기 안의 읽지 못하는 이벤트는 세고 기록을 남긴 뒤 그것 없이 보낸다. 저장된 이벤트 하나를 읽지 못해도(판이
    섞인 배포 중에) thread에 붙을 수 있다.
- **지운 thread**를 구독하거나 스냅숏을 읽으면 `THREAD_DELETED`다. 없는 thread는 비어 있고, 보관한 thread는 읽을 수
  있다. 열린 구독은 그 thread가 지워지면 `stonetread.closing`으로 끝난다. 지우는 프로세스의 구독은 지우기 앞의 이벤트를 다
  받은 뒤에 끝나지만, 다른 프로세스의 화면은 마지막 이벤트 없이 닫힘을 받을 수 있다: 지우기가 그 프로세스의 tailer가
  읽기 전에 그것들을 지우기 때문이다. thread를 일부러 지우는 것이라 이것은 고칠 결함이 아니고 지우기의 한계다. 다시 붙으면
  `THREAD_DELETED`다. `watch`는 지운 thread에 `deleted`가 참인 `ThreadUpdated`를 한 번 내고 그 thread를 뺀 뒤 다른
  thread를 계속 본다. `shutdown`은 그 프로세스의 구독을 모두 `stonetread.closing`으로 끝내고, 끝내기가 시작된 때부터(끝내는 동안과
  끝낸 뒤) 만드는 구독과 watch는 `SHUT_DOWN`이다(서버는 503).
- **닫는 까닭을 알린다(`stonetread.closing`).** 한가해져서나 run이 끝나서가 아닌 까닭으로 닫는 스트림은 끝나기 전에
  그렇다고 말한다: `CUSTOM` `stonetread.closing` 하나이고 값은
  `{"reason": "shutdown" | "thread_deleted", "lastEventSeq": <위치>}`다.
  - run 안이면 그다음에 `RUN_FINISHED` 없이 스트림이 끝난다. run 사이면 닫는 run 하나가 그 이벤트를 싣고 열린
    interrupt를 다시 싣는다. 마지막 프레임의 `id:`가 그 위치다.
  - 화면은 `shutdown`이면 `Last-Event-ID`로 다시 붙고, `thread_deleted`면 멈춘다.
  - 죽는 프로세스는 아무 말도 하지 않는다. 그래서 지켜보던 스트림이 어떻게든 끝나거나 run 요청의 스트림이 run
    도중에 끝나면, 그것도 "다시 붙어라"다.
- **SSE.** 보낼 것이 15초 동안 없으면 keep-alive 주석을 보낸다. 응답은 `Last-Event-ID` 헤더를 읽지 않는다. 그 헤더를
  따르려는 handler는 `agui::last_event_id`로 위치를 얻는다([API](api.md#ag-ui-요청-받기)). 구독이 `STORE_FAILED`로
  끝나면 SSE 응답은 이벤트 없이 끝나고 클라이언트가 다시 붙는다. `RUN_ERROR`는 run이 실패했다고 말하기 때문이다.

**스트림을 확인한다.**

- **시험에서는 스트림을 만드는 곳마다 본다.** 시작하는 방법마다 구독자의 스트림 전체(따라잡기와 그 뒤)를
  ag-ui-rust의 `EventVerifier`(저장된 대화로 먼저 채운다)와 클라이언트 검증기로 보고, thread의 기록 전체를 그
  thread의 첫 이벤트부터 검증기 하나로 본다. Rust가 만든 스트림을 표준 클라이언트에 다시 넣어 보는 탐침도
  `conformance/agui-client/`에 둔다. Rust의 클라이언트는 `RUN_STARTED`마다 interrupt를 지워서 웹과 다르게 보이므로,
  interrupt는 그 탐침으로 본다.
- **운영에서는 지켜보는 thread마다 하나다.** 그 thread의 `RunProgress`가 `verify`를 켠 채 확인을 겸한다. 구독자는
  모두 같은 이벤트를 받으므로 구독자마다 보지 않는다. 따라잡기는 만들 때 한 번, 디버그 빌드와 시험에서 본다.
- **어긋나면 알리기만 한다.** thread, 이벤트 순번, 어긴 규칙을 담은 `tracing` 오류와 수를 세는 counter다. 스트림을
  끊지 않고 그 이벤트도 보낸다. 확인은 시작할 때, 곧 처음 읽는 `RUN_STARTED`에서 그때 읽은 저장된 대화로 채우고
  거기서부터 본다. 따라 읽는 thread가 한가한 동안에는 아무것도 읽거나 쥐지 않는다. 따라 읽기 시작할 때 채우면 run이
  뒤에 저장한 것을 놓쳐서, "run 중간에 붙고, 승인하고, 이어 간" 뒤마다 틀린 실패를 알렸다. 어긋난 뒤에는 다음
  `RUN_STARTED`부터 새로 채워 다시 본다. 그래서 잘못된 이벤트 하나는 알림 하나다.

### 끝나는 방법

| | 언제 끝나는가 | 쓰는 곳 |
| --- | --- | --- |
| 열어 둔다 | 클라이언트가 끊을 때 | 열려 있는 화면이 thread를 계속 지켜볼 때 |
| `until_idle` | thread가 한가해질 때 | run 요청의 응답 |

`until_idle`은 구독이 따라잡았고 thread 행에 도는 run이 없을 때 본다. 한가하면 thread 행의 마지막 이벤트 순번을 다시
읽어, 그대로면 끝나고 움직였으면 계속 보낸다. 한가한지는 쓰기 주기마다 thread 하나에 한 번 읽고, 그 thread의 `until_idle`
구독자 모두가 그 읽기를 함께 쓴다. 처음 보는 것은 구독을 만들 때가 아니고 처음 읽을 때다. 그래서 구독을 먼저 만들고
run을 시작해도 된다.

구독은 끝내기(`shutdown`)와 thread의 지우기로도 끝나고, 그때는 `stonetread.closing`을 먼저 보낸다(위의
[닫는 까닭을 알린다](#시작하는-방법)).

`until_idle` 구독은 빈 채로 끝나지 않는다. 아무것도 보내지 않고 끝나게 되면(한가한 thread의 끝에서 시작한
`after(n)`, `resume` 항목이 모두 건너뛰어진 요청 같은 것) 먼저 따라잡기 run 하나를 보낸다. 따라잡기 id의 `RUN_STARTED`,
그리고 열린 interrupt를 싣는(없으면 `success`) `RUN_FINISHED`이고, 마지막 프레임이 위치를 싣는다. 아무것도 저장하지
않는다.

thread가 한가하다는 것은 셋이 모두 맞을 때다. 도는 run이 없다. 지금 시작할 수 있는 줄 선 run이 없다.
thread의 끝난 run마다 그 observer를 모두 한 번씩 불러 보았다. 실패한 시도도 한 번으로 센다. 그래서
실패하는 observer가 응답을 붙잡아 두지 않는다. 기다리는 질문의 답을 기다리는 run은 지금 시작할 수
없으므로 응답을 붙잡지 않는다. 열린 기다리지 않는 질문은 한가한지를 정하는 데 들지 않는다. 구독이
질문 때문에 열려 있지 않는다.

**누가 보고 있는지(O8).** 프레임워크가 구독자를 적어 `viewers(thread)`를 준다. 정했지만 첫 구현에는
넣지 않는다([결정 L](decisions.md)).

## run이 아닌 소식

agent가 답하지 않는 메시지도 같은 thread를 보는 화면에 나가야 한다(O7). 여러 사람이 있는
thread에서는 호명하지 않은 메시지가 대부분이다. run을 시작한 메시지도 그 run을 시작하지 않은 화면에
나가야 한다. 질문의 답, 만료, 중지로 닫힌 질문도 같다. 이런 소식을 보내는 방법은 그때 run이 도는지에 따라
둘이다.

**어느 쪽인지는 쓰는 쪽이 thread 행에서 정한다.** 이 이벤트는 그 run을 맡지 않은 프로세스(요청을 받은 pod,
만료를 찾은 pod)도 쓴다. 사람의 메시지는 `RunQueue`가, 질문의 답과 만료와 중지로 닫힌 질문은 `Questions`가 쓴다.
`RunWriter`는 자기 pod가 맡은 run을 위해서만 쓴다. 그 쓰기는 thread 행을 잡고, 그 잠금 아래에서 thread의 도는 run
(`st_threads.running_run_id`)을 읽는다. 도는 run은 시작하는 트랜잭션이 적고 끝내는 트랜잭션이 비우며, 둘 다 같은
thread 행을 잡는다. 그래서 다른 pod가 막 run을 시작하거나 끝내도 차례가 어긋나지 않는다. 이 쓰기는 run 행과
쓰기 번호를 건드리지 않는다([저장부](storage.md#한-트랜잭션에-드는-것)).

| 일 | 도는 run이 없을 때 | 도는 run이 있을 때 |
| --- | --- | --- |
| 사람의 메시지 | 감싸는 run(`RUN_STARTED`의 `input.messages`, `RUN_FINISHED`) | 그 run 안의 `CUSTOM` `stonetread.message` |
| 기다리는 질문의 답 | 감싸는 run. `RUN_FINISHED`는 아직 열린 interrupt를 싣는다: 남아 있으면 outcome `interrupt`, 없으면 성공 | 그 run 안의 `CUSTOM` `stonetread.interrupts`. 값은 `{"interrupts": [..]}`, 바뀐 뒤의 열린 interrupt 전부다. 지금 쓴다면 `RUN_FINISHED`가 실을 목록과 같다 |
| 기다리지 않는 질문의 답 | 감싸는 run에 답한 사람의 메시지와 바뀐 카드 | 그 run 안의 `CUSTOM` `stonetread.message`와 바뀐 카드 |
| 만료, 중지로 닫힌 질문 | 감싸는 run에 바뀐 카드나 닫힌 interrupt | 그 run 안의 바뀐 카드나 `CUSTOM` `stonetread.interrupts` |
| 클라이언트 도구의 결과 | 감싸는 run. `RUN_STARTED`의 `input.messages`에 그 tool 메시지 | 그 run 안의 `CUSTOM` `stonetread.message`에 그 tool 메시지 |

만료되거나 닫힌 클라이언트 도구의 질문은 이벤트를 쓰지 않는다. 그 결과는 이어 가는 run이 쓴다.
`stonetread.interrupts`는 목록 전체를 실으므로 몇 번 받아도 같고, 웹의 agent 클래스는 가진 열린 interrupt를 그
값으로 바꾼다.

**run 밖이면 감싸는 run의 `RUN_STARTED`에 싣는다.** 표준 클라이언트는 run 밖의 이벤트를 받지
않으므로 감싸는 run으로 감싸고, 메시지는 `RUN_STARTED`의 `input.messages`에 넣는다.

```
RUN_STARTED           input.messages: [{ id: u9, role: user, content: "내일 회의 몇 시지?",
                                         metadata: { stonetread: { author: "user:2" } } }]
RUN_FINISHED                        열린 interrupt가 있으면 outcome: interrupt로 다시 싣는다
```

표준 클라이언트는 가지지 않은 id의 메시지만 끝에 더한다. 그래서 보낸 사람의 화면에는 두 번 나오지
않는다.

**run 도중이면 그 run의 `CUSTOM` 이벤트로 보낸다.** 이름은 `stonetread.message`이고, 웹의 agent
클래스가 받아 메시지 목록에 더한다. 이 이벤트는 보낸 사람의 화면에도 간다. 웹의 agent 클래스는 이미
가진 id의 메시지는 건너뛴다.

```
CUSTOM                name: stonetread.message
                      value: { id: u9, role: user, content: "...", metadata: { stonetread: { author: "user:2" } } }
```

**`TEXT_MESSAGE` 이벤트로 보내지 않는다.** `role: user`인 `TEXT_MESSAGE_START`와 `CONTENT`로 보내면 보낸
사람의 화면에서 글이 두 번 붙는다.

- 감싸는 run은 wire에서만 run이다. 그 이벤트도 기록에 들어가고 순번을 받지만, `st_runs`에는 없다. 그 id는
  `"news "`와 UUID v7이다. 공백이 있어서 저장된 run의 id와 부딪칠 수 없다(id는 공백을 받지 않는다). 따라잡기 run의
  id와 함께 wire에만 있는 id다([시작하는 방법](#시작하는-방법)). 계획은 이벤트의
  순번을 미리 알 수 없어서 id를 순번에서 정하지 않는다. 저장소가 트랜잭션을 다시 하면 계획이 다시 불릴 수 있고,
  쓰이는 것은 결과 하나뿐이다. 그래서 감싸는 run의 새 UUID는 해가 없다.
- `receive`와 `Runtime::append`가 저장한 사람의 메시지가 이렇게 나간다.

## 질문 카드

기다리지 않는 질문은 AG-UI의 interrupt가 아니다. 화면에는 activity 메시지 하나로 나간다. 이것이 질문
카드다. 자세한 동작은 [도는 run에 온 입력과 기다리지 않는 질문](mid-run-input.md)에 있다.

- **종류는 `stonetread.question`이다.** 카드에는 질문과 선택지, 그리고 상태(열림, 답함, 만료, 취소)가
  실린다. 내용은 저장된 질문에서 읽어 만든다. 대화 스냅숏의 카드도 같은 곳에서 나온다
  ([저장부](storage.md#질문)).
- **상태는 같은 id의 activity 메시지를 갈아 끼워 바꾼다.** 카드의 id는 `card-`에 질문의 id를 붙인 것이다. 질문을
  남긴 단계에서 카드가 처음 나간다.
  그 뒤의 변화(답, 만료, 취소)는 위의 규칙을 따른다: 그때 도는 run이 있으면 그 run 안에, 없으면 감싸는 run
  안에 싣는다.
- **`RUN_FINISHED`에 싣지 않는다.** interrupt가 아니므로 클라이언트가 새 메시지를 막지 않는다. 사람은
  카드가 열려 있어도 계속 말할 수 있다.
- **답은 사람의 메시지로 온다.** 화면은 메시지의 `metadata.stonetread.questionId`에 질문의 id를 실어
  보낸다. 먼저 온 답 하나만 받는다. 이미 닫혔거나 없는 질문을 가리키는 메시지는 보통 메시지가 된다. 그 메시지는
  실시간으로도 스냅숏에서도 `metadata.stonetread.questionId` 없이 나간다. 그것을 싣는 것은 질문에 답한 메시지뿐이다.

## 승인 질문이 싣는 것

승인은 AG-UI interrupt로 나간다. 질문은 무엇을 승인하는지를 보여 준다([gate와 승인](runtime.md#gate와-승인)).
보내는 내용은 저장된 질문의 `body`다([저장부](storage.md#질문)). 결과를 모르는 호출을 다시 실행할지 묻는
질문(`retry`)도 interrupt로 나가고 같은 것을 싣는다. 종류가 `retry`라서 화면은 "다시 실행할까"를 승인과
다르게 그릴 수 있고, 기억할 수 있다는 것은 싣지 않는다.

| 싣는 것 | 뜻 |
| --- | --- |
| 도구 | 도구의 이름 |
| 인자 | `st_tool_calls`에 저장된 인자 그대로. 승인되면 이것이 실행된다 |
| agent | 물은 agent |
| 시킨 사람 | 물은 run을 시킨 사람 |
| toolset과 계정 | toolset 도구면 그 toolset의 이름(필드 `toolset`)과 계정의 이름표(`.account`) |
| 계정의 주인 | toolset에 `.account_owner`가 적혀 있으면 그 사람. 기본으로 이 사람이 답한다 |
| 기억할 수 있는지 | gate가 `.remember(key)`로 물었으면 "기억할 수 있다"와 그 키, "누가 시키든"(`any_requester`)인지 |

wire의 모양이다. interrupt의 `reason`은 질문의 종류(`approval`, `input`, `retry`)다. `"tool_call"`은 쓰지 않는다.
CopilotKit이 그 이유의 interrupt를 클라이언트 도구로 실행하기 때문이다. 위의 것은 interrupt의 `metadata.stonetread`에
`agent`, `runId`, `requestedBy`, `tool`, `arguments`, `toolset`, `account`, `accountOwner`,
`remember`(`{"key", "anyRequester"}`), `choices`로 실린다. 해당하는 것만 싣는다. 사람(`requestedBy`, `accountOwner`, 카드의 `answeredBy`)은
`{"id", "name"?}`이라서 화면이 "지영님의 승인을 기다린다"를 그릴 수 있다. 메시지의 `metadata.stonetread.author`는
글쓴이의 id이고, 표시 이름은 AG-UI 메시지의 `name`에 실린다. 질문 카드의 내용은 `questionId`, `message`,
`choices`, `responseSchema`, `status`(`pending`, `answered`, `expired`, `cancelled`), `agent`, `runId`, `requestedBy`,
`expiresAt`, `answeredBy`다. 빈 interrupt 목록은 성공으로 보낸다. 클라이언트가 빈 목록의 `interrupt`를 받지
않는다.

- **답의 모양.** thread 화면에서 승인하면 `resume`의 값에 `{"approved": true, "remember": "thread"}`처럼
  실려 온다. `remember`는 `thread`(이 thread에서 계속)나 `always`(항상)이고, 없으면 한 번이다. 기억하게
  내놓지 않은 질문에 `remember`를 실으면 받지 않는다(`REMEMBER_NOT_OFFERED`).
- **표준 클라이언트는 `remember`를 그대로 보낸다.** `@ag-ui/client` 1.0.2의 `HttpAgent`에 손으로 쓴 `resume`도,
  `buildResumeArray`(CopilotKit도 이것을 쓴다)로 만든 것도 `remember`가 서버에 그대로 온다. 클라이언트는 그 값을
  지우거나 보지 않는다(2026-11-16, `conformance/agui-client`의 `q16`).
- **웹이 정할 것.** 답할 수 없는 사람의 화면에도 interrupt가 열려 보이고, 표준 클라이언트는 열린 interrupt가
  있으면 새 메시지를 막는다. 그 사람의 화면이 카드를 어떻게 그리고 입력을 어떻게 둘지는 웹에서 정한다.
  질문에 실린 계정의 주인과 시킨 사람으로 그릴 수 있다.

## 기다리는 질문이 열려 있는 동안

- 답은 질문에 적힌다. 이어 가는 것은 따로 된 run이 아니다. 그 agent의 기다리는 질문에 모두 답이 오면
  그 agent의 run이 시작할 수 있고, 그 run은 답이 온 도구 호출부터 실행한 뒤 새 메시지를 읽는다. 일부만
  오면 적어 두고 기다린다.
- 기다리는 질문이 열린 agent의 run은 그 thread에서 줄에 남아 기다린다. 그동안 다른 agent의 run은
  나아간다([결정 H](decisions.md)). 클라이언트 도구의 결과를 기다릴 때도 같은 규칙이다. 웹에서 새
  메시지를 보내는 것은 interrupt가 열려 있는 동안 표준 클라이언트가 막는다.
- 그 사이에 사람들이 쓴 메시지는 위의 감싸는 run이나 도는 run의 `CUSTOM` 이벤트로 나간다. interrupt가
  열린 동안 나가는 `RUN_FINISHED`는 모두 열린 interrupt를 다시 싣는다. 그러지 않으면 클라이언트는
  interrupt가 없어졌다고 본다.
- 기다리는 질문 하나에 답이 오면 그것도 이벤트를 쓴다(위의 표). 승인 둘 가운데 하나에 답하면 다른 화면도
  그 카드가 닫힌 것을 바로 본다. 다음 `RUN_FINISHED`를 기다리지 않는다.
- 클라이언트 도구 호출의 시계는 thread에 열린 interrupt가 없을 때만 간다. 표준 클라이언트가 모든 interrupt에
  답하기 전에는 아무것도 보내지 않기 때문이다. 기다리는 interrupt가 새로 생기면 시계는 멈추고, 마지막 interrupt가
  닫히면 처음부터 다시 간다([실행부](runtime.md#agent-loop-run-하나가-무엇을-하는가)).

## pod가 run을 인계받았을 때

나간 것이 저장된 것이다. 인계받은 pod는 쓰다 만 메시지를 화면에 나간 데까지 저장하고
`metadata.stonetread.incomplete`로 표시한다. 모델은 이 메시지를 읽지 않는다. `MESSAGES_SNAPSHOT`은
보내지 않는다.

```
TEXT_MESSAGE_END      m7            열려 있던 것을 닫는다. m7은 나간 데까지 저장되어 있다
TEXT_MESSAGE_START    m8            저장된 것에서 계산한 자리부터 이어 쓴다
```

닫는 이벤트도 인계받은 pod의 실행부가 기록에 쓴다. 출력부는 그것을 다른 이벤트와 똑같이 읽어 보낸다. 닫는 차례는
안쪽부터이고, ag-ui-rust가 이어 받은 run을 닫는 차례와 같다: 메시지, tool call, 생각 메시지, 생각 블록, step.

- **메시지는 그 글이 모두 나간 뒤에 저장된다.** 그래서 저장된 메시지의 글은 모두 기록에 있다. 인계받은 pod는 기록의
  이벤트를 출력부의 `EventTranslator`로 되읽어(`read_back`) 어디까지 나갔는지와 공유 상태를 안다.
- **저장되지 않은 단계의 tool call**은 저장하지도 실행하지도 않는다. wire에 열려 있던 그 호출은 닫는 이벤트만 쓴다.
  글은 다 나갔는데 그 단계가 저장되지 않았으면 그 글을 `incomplete`로 저장한다.

쓰다 만 답은 화면에 그대로 남는다. 대화 스냅숏을 쓰지 않는 이유는 긴 thread에서는 수 MB가 되어 한
행에 들어가지 않을 수 있고, 화면에 나간 글과 저장된 글이 언제나 같으면 되감을 것이 없기 때문이다.

run을 중지할 때는 아직 나가기를 기다리던 글을 바로 내보내고, 그 메시지를 그대로 `incomplete`로 저장한 뒤 닫는다.
메시지는 그 글이 나간 뒤에야 저장되므로 "끝까지 저장됐는데 일부만 나간" 메시지는 없다.

쓰다 만 메시지를 닫는 이벤트(`TEXT_MESSAGE_END`, 생각이면 `REASONING_MESSAGE_END`)는 `metadata.stonetread`에
`incomplete: true`와 글쓴이를 싣는다. 클라이언트는 메시지 이벤트의 `metadata`를 메시지에 합치고 `metadata.stonetread`는
통째로 바뀌므로 글쓴이를 다시 싣는다. 그래서 지켜보던 화면도 그 표시를 바로 받는다.

## 웹이 할 일

thread 구독 때문에 웹의 `api.agent`가 표준 `HttpAgent` 그대로가 아니게 된다. 치명적이지 않다.
웹이 쓰는 `@ag-ui/client`의 `AbstractAgent`에는 thread에 다시 붙는 `connect()`와 `connectAgent()`가
이미 있고, `HttpAgent`가 그것을 구현하지 않았을 뿐이다. 웹은 `api.agent`의 타입을 이미
`AbstractAgent`로 두고 있어서 바뀌는 것은 클래스 하나다.

```ts
class ThreadAgent extends HttpAgent {
  private lastSeq = 0;

  // run 요청: POST /threads/{id}/runs. 자기 위치를 실어 보내고, 응답은 거기서부터 온다.
  run(input: RunAgentInput): Observable<BaseEvent> {
    return readSse(`${base}/threads/${input.threadId}/runs${this.at()}`, { method: "POST", body: input },
      (seq) => (this.lastSeq = seq));
  }

  // 다시 붙기: GET /threads/{id}/events
  protected connect(input: RunAgentInput): Observable<BaseEvent> {
    return readSse(`${base}/threads/${input.threadId}/events${this.at()}`, { method: "GET" },
      (seq) => (this.lastSeq = seq));
  }

  // 두 스트림 모두 SSE를 직접 읽어 id: 줄의 이벤트 순번을 기억한다. 표준 파서는 id:를 버린다.
  private at(): string {
    return this.lastSeq ? `?after=${this.lastSeq}` : "";
  }
}
```

그 클래스와 그것을 쓰는 코드가 맡을 일이다.

1. **`run()`과 `connect()` 둘 다 SSE를 직접 읽는다.** 그래서 클래스는 언제나 자기 위치를 안다. run
   요청에도 그 위치를 실어 보내므로, 응답은 그 다음 이벤트부터 온다.
2. **run이 끝나면 다시 붙는다.** CopilotKit은 `runAgent()`를 부르기 전에 열려 있던 `connect`
   스트림을 끊고, run이 끝나도 다시 붙지 않는다.
3. **`isRunning`을 이벤트로 관리한다.** 표준 클라이언트는 스트림이 붙어 있는 동안 내내 true로
   둔다. 구독을 열어 두려면 `RUN_STARTED`에서 켜고 `RUN_FINISHED`와 `RUN_ERROR`에서 끈다. 클라이언트
   안에서 이 값을 읽는 곳이 없어 안전하다. React가 다시 그리게 하려면 `onRunFinishedEvent`에서
   메시지 목록을 돌려준다.
4. **중지는 따로 요청한다.** 연결을 끊어도 run은 계속된다. 중지 버튼은 중지 엔드포인트를 부른다.
5. **메시지를 `metadata.stonetread.messageSeq`로 정렬한다.** 대화 스냅숏은 클라이언트가 가진 메시지의
   순서를 바꾸지 않는다. 두 사람이 거의 동시에 쓴 메시지는 화면마다 순서가 다를 수 있다. 실시간으로 오는
   메시지는 저장되기 전이라 `messageSeq`가 없다. 그런 메시지는 `messageSeq`가 있는 것들 뒤에 둔다.
6. **처음 붙을 때는 비어 있다.** CopilotKit은 thread에 처음 `connectAgent()`할 때 메시지와 상태를
   비운다. `join`이 전부를 준다.
7. **`CUSTOM`의 `stonetread.message`를 메시지 목록에 더한다.** run 도중에 들어온 사람의 메시지가 이렇게
   온다. 보낸 사람의 화면에도 오므로, 이미 가진 id의 메시지는 건너뛴다. `CUSTOM`의 `stonetread.interrupts`를 받으면
   가진 열린 interrupt를 그 값으로 바꾼다.
8. **run이 도는 중에는 `runAgent()`를 또 부르지 않는다.** 실제 클라이언트로 확인했다. 부르면 요청은
   둘 다 나가지만, 먼저 run이 끝날 때 두 번째 메시지와 그 답이 화면에서 사라지고 `isRunning`도 먼저
   꺼진다. run이 도는 중에 사람이 쓴 메시지와 질문의 답은 SSE를 돌려주지 않는
   `POST /threads/{id}/messages`로 보내고, 이미 열려 있는 스트림이 그 뒤를 전한다. 질문의 답은 메시지의
   `metadata.stonetread.questionId`에 질문의 id를 싣는다. 이 엔드포인트는
   [도는 run에 온 입력과 기다리지 않는 질문](mid-run-input.md#일하는-중에-화면이-보내는-방법)에 있다.
9. **질문 카드를 그린다.** activity 종류 `stonetread.question`의 메시지다. 같은 id로 다시 오면 갈아
   끼운다.
10. **승인 카드는 질문에 실린 것을 그린다.** 도구, 인자, 계정과 계정의 주인을 보여 주고, 기억할 수 있는
    질문이면 "이 thread에서 계속"과 "항상" 단추를 더 그린다. 고른 것은 `resume`의 `remember`에 싣는다
    ([승인 질문이 싣는 것](#승인-질문이-싣는-것)). 결과 카드에 "누가 승인했다"를 그리려면 tool 메시지의
    `metadata.stonetread.allowedBy`와 `approvedBy`를 읽는다. 결과의 글을 풀어 읽지 않는다.
11. **스트림이 끝나면 까닭을 본다.** `CUSTOM` `stonetread.closing`의 `reason`이 `shutdown`이면 그 `lastEventSeq`로
    다시 붙고(`Last-Event-ID`), `thread_deleted`면 멈춘다. 죽는 프로세스는 아무 말도 하지 않으므로, 지켜보던 스트림이
    어떻게든 끝나거나 run 요청의 스트림이 run 도중에 끝나도 다시 붙는다.

화면이 열려 있는 동안 웹은 구독을 열어 두고, agent 클래스가 `isRunning`을 이벤트로 관리한다
([결정 F](decisions.md)). 다른 thread의 읽지 않음 표시와 피드에는 앱의 알림을 쓴다. 프레임워크는
thread가 한가해지면 닫고 알림으로 다시 붙는 쪽도 할 수 있다.

## ag-ui-rust에서 쓰는 것

설계는 ag-ui-rust의 `main`을 `138a1e0`(`138a1e009c25d4ff8de923c1ca65528d7fe0226b`)에서 쓴다. 출력부와 run의 인계를
2026-11-16에 이 커밋에 견주어 다시 보았다. 낸 판이 이 커밋을 담을 때까지 작업 공간은 git revision으로 고정한다
(`ag-ui = { git = .., rev = "138a1e0..", default-features = false }`, `deny.toml`은 이 git 저장소만 받고 revision을
요구한다). 그 판이 나오면 한 줄과 `deny.toml`의 한 항목으로 돌아간다. 저장소의 manifest는 아직
`0.5.0-alpha.3`이라고 적혀 있지만 alpha.3이 아니다. 결정 4(내부 이벤트를 두고 출력부가 바꾼다)는 이 커밋에 견주어도
제안대로다([결정 기록](decisions.md)).

| 쓰는 것 | 어디에 |
| --- | --- |
| 타입과 이벤트, 메시지 값, JSON | 번역과 저장한 payload. 이벤트는 값으로 만들어 `metadata.stonetread`를 싣는다 |
| `RunProgress`와 `Prelude` | 도는 run의 따라잡기(`join`, run 안의 `after(n)`) |
| 클라이언트 `Applier` | `join`의 대화를 도는 run의 이벤트로 채우기 |
| `EventVerifier`(`seed`, `replay`)와 클라이언트 `Verifier` | 시험의 확인 |
| `verify`를 켠 `RunProgress` | 운영의 확인. thread마다 하나이고 알리기만 한다 |
| `axum::extract::decode_with_warnings` | run 요청 읽기(`receive`). 경고는 `tracing`으로 |
| `encode::sse` | 맞는 곳의 SSE frame과 keep-alive |

쓰지 않는 것: `Runner`, `into_parts`, `continue_run`, 형이 있는 emitter, transformer, 라이브러리의 SSE 응답이다.
StoneTread는 agent를 그 라이브러리의 driver에서 돌리지 않는다. emitter는 메시지의 시작에 `metadata`를 싣지
못하고 task 사이에 넘길 수 없다. 라이브러리의 SSE 응답은 `id:` 줄을 쓰지 않는다.

StoneTread의 것으로 남는 것이다.

- 요청 읽기의 분류: 새 메시지, 답(`resume`의 항목, `metadata.stonetread.questionId`가 붙은 메시지), 클라이언트 도구의
  결과, 무시할 역할. `may_answer`와 보는 차례. decode만 라이브러리가 한다.
- 내부 이벤트와 소식의 번역(`metadata.stonetread`), 그리고 `read_back`.
- SSE의 `id:` 줄, `Last-Event-ID`와 `?after=`, keep-alive, 헤더.
- 여러 pod의 구독자에게 나누기: `EventTailer`, `Subscriptions`, 위치, 다음 순번만 보내기, 같은 pod의 지름길,
  `until_idle`.
- 감싸는 run과 run 안의 `CUSTOM` 소식, 열린 interrupt를 싣는 모든 `RUN_FINISHED`.
- 대화 스냅숏(저장된 메시지, `st_questions`에서 만든 질문 카드, `messageSeq`, 저장되지 않은 것의 보충, 읽는 차례)과
  따라잡기의 정책(시작마다의 모양, `join`으로 바뀌는 때, `beginning`의 건너뛰기, 따라잡기 run과 그 id).
- 인계의 고치기, `incomplete` 표시, 닫는 이벤트.
- 질문 카드와 승인의 payload, 속도(`OutputThrottle`), 확인의 정책.
- 저장한 payload를 그대로 보내는 것. 접을 때만 너그럽게 decode한다. 그래서 라이브러리의 나중 판이 decode를 바꿔도
  나가는 것은 바뀌지 않는다.

확인하지 못한 것이다.

- 표준 클라이언트는 프로세스 안에서 탐침의 harness로 몰았다. HTTP로, CopilotKit으로, 웹의 `ThreadAgent`로는 보지
  않았다(아직 없다).
- `join`의 대화가 저장된 것보다 늦는 틈(단계의 생각과 답이 wire에서는 끝났는데 저장되지 않은 동안)은 4단계의
  지시서에서 읽은 것이다. 4단계의 코드가 정한다.
- MySQL과 실제 저장소에 대해서는 아무것도 돌리지 않았다. 읽는 차례의 규칙은 접기와 표준 클라이언트로 보였다.
- 확인의 메모리는 재지 않았다. 비용은 개발 기계 하나와 delta가 많은 합성 기록에서 쟀다(이벤트 하나에 수십 ns).
- 하위 agent와 `*_CHUNK` 이벤트는 시험하지 않았다. 새 core에는 둘 다 없다.
- `cargo deny check`의 `bans`와 `licenses`는 새 의존으로 돌리지 않았다(`sources`만).
- 그 커밋을 담은 판이 언제 나올지.
- 표준 클라이언트가 `resume`에 `remember`를 싣는지는 6단계의 탐침으로 본다.
