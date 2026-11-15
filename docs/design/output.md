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

`resume`으로 온 답도 `answer()`와 같은 확인을 지난다(`may_answer`,
[누가 답할 수 있는가](runtime.md#누가-답할-수-있는가)). 답마다 보는 차례는 셋이다.

1. **질문이 아직 열려 있는가.** 이미 닫힌 질문의 답은 건너뛰고 요청의 나머지를 처리한다. 건너뛴 것은
   `Received.skipped_answers`에 있다. 두 화면이 같은 승인에 답했을 때 늦은 쪽의 새 메시지를 잃지 않는다.
2. **보낸 사람이 답해도 되는가.** 안 되면 요청을 통째로 받지 않는다(`ANSWER_NOT_ALLOWED`).
3. **기억하게 내놓은 질문인가.** 아니면 요청을 통째로 받지 않는다(`REMEMBER_NOT_OFFERED`).

통째로 받지 않을 때는 그 요청의 메시지도 저장하지 않는다. `answer()`는 닫힌 질문에 `QUESTION_NOT_PENDING`을
돌려준다.

## 이벤트 기록

- **순번은 DB가 준다.** 이벤트는 저장될 때 thread 안의 이벤트 순번을 받고, 커밋된 뒤에야 구독자에게
  나간다. SSE의 `id:`가 이 이벤트 순번이다. 이벤트를 쓰는 것은
  [실행부](runtime.md#이벤트-쓰기와-속도)다.
- **그래서 클라이언트가 본 것은 모두 저장된 것이다.** pod가 죽어도 화면과 기록이 어긋나지 않고,
  끊겼다 돌아온 클라이언트의 위치는 어느 pod에서나 통한다.
- **다른 pod의 구독자는 기록을 따라 읽는다.** pod는 자기에게 붙은 구독자가 보는 thread들의 순번을
  한 번의 조회로 확인하고, 움직인 thread의 새 이벤트만 읽는다. run이 도는 thread는 쓰기 주기마다,
  나머지는 1초에 한 번 확인한다. 같은 pod의 구독자는 방금 쓴 묶음을 바로 받는다.
  ([결정 C](decisions.md))
- **보내는 규칙은 하나다.** 구독자마다 위치가 있고, 이벤트는 그 순번이 위치 + 1일 때만 보낸다.
  아니면 DB에서 읽는다. 방금 쓴 묶음을 같은 pod의 구독자에게 바로 주는 것은 이 규칙 위의 지름길이다.
  그래서 길이 둘이어도 이벤트를 건너뛰거나 순서가 바뀌지 않는다.
- **지연.** run이 도는 thread에서 같은 pod는 한 쓰기 주기, 다른 pod는 두 쓰기 주기 안이다. 100ms라면
  0.1~0.2초다. run이 없는 thread의 소식은 다른 pod에서 1초쯤 늦을 수 있다.
- **저장하는 단위와 보내는 단위가 같다.** 한 행이 이벤트 하나다.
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
| 성공이나 취소로 끝난 `RUN_FINISHED`는 클라이언트가 기억하던 열린 interrupt를 지운다 | 열린 interrupt가 있는 thread에서 나가는 `RUN_FINISHED`는 열린 interrupt를 다시 싣는다 |
| interrupt가 열려 있으면 클라이언트는 모든 interrupt에 답하는 요청만 보낼 수 있다 | 답은 질문에 적히고, 그 agent의 다음 run이 답이 온 도구 호출부터 이어 간다. 기다리는 질문이 열린 동안 그 agent의 run은 줄에서 기다리고, 다른 agent의 run은 나아간다([결정 H](decisions.md)) |
| `outcome`은 `success`, `interrupt`, `cancelled` 셋뿐이다. 모르는 값은 `success`로 읽힌다 | 실패는 `RUN_ERROR`로 낸다. 새 `outcome`을 만들지 않는다 |
| 글쓴이 같은 추가 정보는 `metadata`에만 실린다. 다른 필드는 버려지고, `metadata: null`은 스트림을 깨뜨린다 | 글쓴이는 `metadata.stonetread.author`다 |
| `metadata`는 열쇠 하나씩 얕게 합친다 | `metadata.stonetread`는 보낼 때마다 통째로 보낸다. 일부만 보내면 앞에 보낸 것이 지워진다 |
| SSE의 `id:`를 표준 파서는 읽지 않는다 | 이벤트 순번은 웹의 agent 클래스가 스트림을 직접 읽어 기억한다 |
| CopilotKit은 run의 스트림이 **끝난 뒤에야** 클라이언트 도구를 실행한다 | run 요청의 응답은 thread가 화면을 기다리게 되면 끝난다 |

StoneTread가 `metadata`에 싣는 것은 모두 `metadata.stonetread` 아래에 있다: `author`, `messageSeq`,
`incomplete`, `questionId`. `metadata`, custom 이벤트의 이름, activity의 종류는 앱도 쓰는 열린 자리라서
StoneTread의 것은 그 열쇠 아래에 두거나 `stonetread.`를 붙인다(`stonetread.message`,
`stonetread.question`). AG-UI도 자기 몫을 `ag-ui` 열쇠 하나 아래에 둔다.

스킬을 읽는 것(`read_skill`, `read_skill_file`)과 toolset 도구를 부르는 것(`notion__search` 같은 것)은 화면에
보통의 도구 호출로 나간다. wire에 새로 생기는 것은 없다([스킬과 toolset](skills-and-toolsets.md)).

## 구독

구독은 thread 하나의 이벤트를 받는 스트림이다. 시작하는 방법이 셋이고, 끝나는 방법이 둘이다.

### 시작하는 방법

| | 언제 | 받는 것 |
| --- | --- | --- |
| `join` | 화면을 처음 열 때. 클라이언트가 무엇을 가졌는지 모르거나 믿을 수 없을 때 | 지금 상태 전체, 그리고 그 뒤의 이벤트 |
| `after(n)` | 이벤트 순번 n까지 정확히 적용한 클라이언트가 돌아왔을 때 | n 다음의 이벤트 |
| `beginning` | 기록 전체를 다시 볼 때. 도구와 테스트에서 쓴다 | 남아 있는 처음부터 |

스트림이 run 중간에서 시작하면 표준 클라이언트가 받지 못한다. 그래서 그 화면이 지금 상태를
따라잡도록 **따라잡기 이벤트**(`catch_up`)를 먼저 보낸다. 따라잡기 이벤트는 thread의 이벤트 기록을
접어서 만들므로 어느 pod에서 만들어도 같다. 기록에 없는 것이라 순번이 없다.

`join`인데 run이 돌고 있을 때:

```
RUN_STARTED                         도는 run의 것
MESSAGES_SNAPSHOT                   끝난 메시지 전부. 이 run에서 이미 끝난 것도 들어 있다
STATE_SNAPSHOT                      공유 상태
TEXT_MESSAGE_START    m7            쓰는 중인 메시지를 다시 연다
TEXT_MESSAGE_CONTENT  m7  "지금까지 쓴 글자 전부"
                                    열려 있는 tool call, 생각, step도 같은 방식으로 다시 연다
...                                 그 뒤의 이벤트
```

`join`인데 도는 run이 없을 때:

```
RUN_STARTED
MESSAGES_SNAPSHOT
STATE_SNAPSHOT
RUN_FINISHED                        열린 interrupt가 있으면 outcome: interrupt로 싣는다
...                                 그 뒤의 이벤트
```

`after(n)`인데 n이 run 중간일 때:

```
RUN_STARTED                         도는 run의 것
TEXT_MESSAGE_START    m7            n 시점에 열려 있던 것을 다시 연다. 내용은 보내지 않는다
...                                 n 다음의 이벤트
```

클라이언트가 이미 가진 id의 `START`는 아무것도 만들지 않고 검증기에게만 "열려 있다"고 알린다.
그래서 내용을 다시 보내지 않아도 n 다음의 글자가 이어 붙는다. n이 run 사이라면 따라잡기 이벤트가 필요
없다.
n 다음의 이벤트가 `RUN_STARTED`로 시작하기 때문이다.

n 다음의 이벤트가 이미 지워졌으면(n이 `last_pruned_event_seq`보다 작으면) `after(n)`은 `join`으로
바뀐다.

run 요청의 응답도 구독이다. 클라이언트가 보낸 위치(`after`)에서 시작하고, 위치가 없으면 `join`으로
시작한다.

### 끝나는 방법

| | 언제 끝나는가 | 쓰는 곳 |
| --- | --- | --- |
| 열어 둔다 | 클라이언트가 끊을 때 | 열려 있는 화면이 thread를 계속 지켜볼 때 |
| `until_idle` | thread가 한가해질 때 | run 요청의 응답 |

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
| 기다리는 질문의 답 | 감싸는 run. `RUN_FINISHED`는 아직 열린 interrupt를 싣는다: 남아 있으면 outcome `interrupt`, 없으면 성공 | 그 run 안의 `CUSTOM` |
| 기다리지 않는 질문의 답 | 감싸는 run에 답한 사람의 메시지와 바뀐 카드 | 그 run 안의 `CUSTOM`과 바뀐 카드 |
| 만료, 중지로 닫힌 질문 | 감싸는 run에 바뀐 카드나 닫힌 interrupt | 그 run 안의 바뀐 카드나 `CUSTOM` |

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

- 감싸는 run은 wire에서만 run이다. 그 이벤트도 기록에 들어가고 순번을 받지만, `st_runs`에는 없다.
- `receive`와 `Runtime::append`가 저장한 사람의 메시지가 이렇게 나간다.

## 질문 카드

기다리지 않는 질문은 AG-UI의 interrupt가 아니다. 화면에는 activity 메시지 하나로 나간다. 이것이 질문
카드다. 자세한 동작은 [도는 run에 온 입력과 기다리지 않는 질문](mid-run-input.md)에 있다.

- **종류는 `stonetread.question`이다.** 카드에는 질문과 선택지, 그리고 상태(열림, 답함, 만료, 취소)가
  실린다. 내용은 저장된 질문에서 읽어 만든다. 대화 스냅숏의 카드도 같은 곳에서 나온다
  ([저장부](storage.md#질문)).
- **상태는 같은 id의 activity 메시지를 갈아 끼워 바꾼다.** 질문을 남긴 단계에서 카드가 처음 나간다.
  그 뒤의 변화(답, 만료, 취소)는 위의 규칙을 따른다: 그때 도는 run이 있으면 그 run 안에, 없으면 감싸는 run
  안에 싣는다.
- **`RUN_FINISHED`에 싣지 않는다.** interrupt가 아니므로 클라이언트가 새 메시지를 막지 않는다. 사람은
  카드가 열려 있어도 계속 말할 수 있다.
- **답은 사람의 메시지로 온다.** 화면은 메시지의 `metadata.stonetread.questionId`에 질문의 id를 실어
  보낸다. 먼저 온 답 하나만 받는다. 이미 닫힌 질문을 가리키는 메시지는 보통 메시지가 된다.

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

- **답의 모양.** thread 화면에서 승인하면 `resume`의 값에 `{"approved": true, "remember": "thread"}`처럼
  실려 온다. `remember`는 `thread`(이 thread에서 계속)나 `always`(항상)이고, 없으면 한 번이다. 기억하게
  내놓지 않은 질문에 `remember`를 실으면 받지 않는다(`REMEMBER_NOT_OFFERED`).
- **확인하지 않은 것.** 표준 AG-UI 클라이언트가 `resume`에 `remember`를 실어 보내는지는 확인하지 않았다.
  `resume`의 값은 앱이 정하는 JSON이라 실릴 것으로 본다. 구현할 때 `conformance/agui-client`에 물음 하나를
  더한다.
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

닫는 이벤트도 인계받은 pod의 실행부가 기록에 쓴다. 출력부는 그것을 다른 이벤트와 똑같이 읽어 보낸다.

쓰다 만 답은 화면에 그대로 남는다. 대화 스냅숏을 쓰지 않는 이유는 긴 thread에서는 수 MB가 되어 한
행에 들어가지 않을 수 있고, 화면에 나간 글과 저장된 글이 언제나 같으면 되감을 것이 없기 때문이다.

run을 중지할 때도 같다. 쓰다 만 메시지는 나간 데까지 저장한다. 메시지가 이미 끝까지 저장됐는데
화면에는 일부만 나간 채 중지되면, 나머지를 이벤트 하나로 보낸 뒤 메시지를 닫는다.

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
   순서를 바꾸지 않는다. 두 사람이 거의 동시에 쓴 메시지는 화면마다 순서가 다를 수 있다.
6. **처음 붙을 때는 비어 있다.** CopilotKit은 thread에 처음 `connectAgent()`할 때 메시지와 상태를
   비운다. `join`이 전부를 준다.
7. **`CUSTOM`의 `stonetread.message`를 메시지 목록에 더한다.** run 도중에 들어온 사람의 메시지가 이렇게
   온다. 보낸 사람의 화면에도 오므로, 이미 가진 id의 메시지는 건너뛴다.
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
    ([승인 질문이 싣는 것](#승인-질문이-싣는-것)).

ag-ui-rust는 계속 쓴다. 타입, AG-UI 이벤트를 SSE로 싣는 코드, 검증기, 상태 diff를 쓴다. run을 `Runner`로
돌리지는 않는다. alpha.3의 `Runner`는 run을 HTTP 응답 하나에 묶기 때문이다. 이것을
[ag-ui-rust#63](https://github.com/KimSoungRyoul/ag-ui-rust/issues/63)에 적어 두었다.

이 문서들의 설계는 이 저장소가 고정해 둔 `ag-ui` 0.5.0-alpha.3(`ag-ui = "=0.5.0-alpha.3"`)을 두고 썼다.

ag-ui-rust는 지금 늘어나는 중이다. #63은 그 저장소의 `main`에 들어갔고(`1274ba5`), 더 하는 일이 진행 중이다.
낸 판은 아직 없다. `main`에 들어간 것은 셋이다.

- **`EventVerifier::seed`와 `EventVerifier::replay`.** 이미 보낸 이벤트로 검증기를 채운다. 다른 pod가 이어
  가는 run을 두 번째 `RUN_STARTED` 없이 검증할 수 있다.
- **`RunProgress`와 `Prelude`.** 붙는 클라이언트가 받아야 할 이벤트를 만든다. 위치를 아는 클라이언트에는
  `reopen_only()`를 쓴다.
- **`Runner::into_parts`와 `Runner::continue_run`.** HTTP 응답에 묶이지 않는 run, 그리고 그 run을 이어 가기.

그 일이 끝나면 출력부와 run 인계를 마지막 판에 견주어 다시 검토한다. 그때 라이브러리가 주는 것 가운데
따라잡기 이벤트를 만드는 것, 다른 pod가 이어 가는 run을 검증하는 것, HTTP 응답에 묶이지 않는 run을 보고,
그 가운데 이 설계가 직접 만드는 것을 대신할 것이 있는지 본다. 이 검토는 출력부를 구현하기 전에 한다.
그때까지 이 문서의 어떤 것도 내지 않은 API에 기대지 않는다. alpha.3 뒤의 깨지는 변경은 그 저장소의
`docs/migration-0.5.md`, "Changes after alpha.3 (unreleased)" 절에 있다.

화면이 열려 있는 동안 웹은 구독을 열어 두고, agent 클래스가 `isRunning`을 이벤트로 관리한다
([결정 F](decisions.md)). 다른 thread의 읽지 않음 표시와 피드에는 앱의 알림을 쓴다. 프레임워크는
thread가 한가해지면 닫고 알림으로 다시 붙는 쪽도 할 수 있다.
