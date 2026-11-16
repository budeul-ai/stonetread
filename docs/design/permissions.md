# 권한

**상태: 합의됨(2026-11-15).** Q1~Q8이 모두 제안대로 합의됐다. 정한 것은 [맨 아래](#정한-것)에 있고 [결정 기록](decisions.md#q-권한)에도 같은 표가 있다.

도구 호출 하나를 "해도 되는가"를 누가 어디서 정하는지를 다룬다. hcx-adk가 권한으로 하려던 것을 먼저
정리하고, StoneTread가 그때까지 하던 것과 빠져 있던 것을 가른 뒤, 더한 것을 적는다. OpenBot과 Google ADK 2는
비교로 봤다. 세 분석의 원문은 참고에 있다:
[hcx-adk](../reference/permissions-hcx-adk-report.md),
[OpenBot](../reference/permissions-openbot-report.md),
[Google ADK 2](../reference/permissions-adk-report.md).

## 한눈에

권한은 물음 일곱 개다. 물음마다 답하는 쪽이 다르고, 한 물음의 답이 다른 물음의 답을 대신하지 않는다.

| 물음 | 누가 정하는가 | 어디서 | 설계 |
| --- | --- | --- | --- |
| 이 agent가 이 도구를 쓸 수 있는가 | 앱 | `AgentResolver`가 agent에 붙인 도구와 toolset | 붙은 도구가 한계다 |
| 이 호출을 지금 이 사람의 일로 해도 되는가 | 코드(도구, toolset, 앱) | gate | 열기, 묻기, 거절. 앱의 gate는 조이기만 한다(Q1, Q2) |
| 사람이 동의했는가 | 사람 | 질문과 답 | 질문은 저장된 호출 하나에 붙는다(Q3) |
| 그 사람이 답해도 되는가 | 앱 | 답을 받는 곳 | 기본 규칙과 `may_answer`. `receive`와 `answer()`가 같은 확인을 지난다(Q4) |
| 같은 것을 또 물어야 하는가 | 사람이 고른다. 코드가 내놓을 때만 | 기억한 승인 | 한 번, 이 thread에서 계속, 항상(Q5) |
| 어느 계정으로 하는가 | 앱 | toolset의 `credentials`, `account`, `account_owner` | 실행 직전에 다시 본다(Q3, Q6) |
| 누가 thread를 보고, run을 시작하고, 멈추는가 | 앱 | 앱의 HTTP 층 | 프레임워크 밖이다(Q8) |

도구 호출 하나는 이 길을 지나간다.

```
 모델이 도구를 부른다
        |
        v
 [1] agent에 붙은 도구인가 ----- 아니다 ---> 모델에게 "없는 도구다"
        |                                    (붙은 도구가 그 agent가 할 수 있는 일의 한계다)
        v
 [2] gate를 본다: 도구(또는 toolset)의 gate, 그다음 앱의 gate. 더 엄한 쪽이 이긴다
        |
        +-- 거절 ----------------------------> 실행하지 않는다. 사람에게 묻지도 않는다
        |                                       모델에게 "허용되지 않았다: 이유"
        +-- 연다 ----------------------------------------------------------+
        |                                                                  |
        +-- 묻는다                                                         |
               |                                                           |
               v                                                           |
        [3] 기억한 승인이 있는가 ----- 있다 -------------------------------+
               |                                                           |
               없다                                                        |
               v                                                           |
        [4] 질문을 연다. run은 Interrupted로 끝난다                        |
               |                                                           |
               v                                                           |
        [5] 답이 온다. 이 사람이 답해도 되는가 --- 아니다 --> 답을 받지 않는다
               |                                                           |
               +-- 거절 --> 모델에게 "사람이 거절했다"                     |
               |                                                           |
               +-- 승인 (한 번 / 이 thread에서 계속 / 항상)                |
                      |                                                    |
                      v                                                    |
        [6] 그 agent의 다음 run이 실행 직전에 다시 본다                    |
            도구가 아직 붙어 있는가, gate가 지금은 거절하는가,             |
            계정이 질문에 보여 준 그 계정인가 --- 아니다 --> 실행하지 않는다
                      |                                                    |
                      v                                                    v
                 저장된 인자 그대로 실행한다 <-----------------------------+
                 어떻게 허용됐는지를 tool call에 적는다 (gate / 승인 / 기억한 승인)
```

**실행하다 결과를 모르게 되면**(`unknown`) 호출은 많아야 한 번 다시 실행된다. 그 한 번은 tool call에 센다
(`st_tool_calls.retries`, 0 또는 1).

- `idempotent`로 선언한 도구는 누가 허용했든 스스로 한 번 다시 실행한다.
- 아니면 `allowed_by`가 정한다. `approval`이나 `grant`면 사람에게 한 번 묻는다: 결과를 알 수 없는데 다시
  실행할까. `gate`면(gate가 연 호출) 모델이 "결과를 알 수 없다"를 받는다.
- 이 질문은 따로 된 종류 `retry`다. 기다리는 질문이고 wire에서는 interrupt이며, 키는 `<tool call 키>:retry`이고
  호출마다 하나뿐이다. 기억을 내놓지 않고, 기억한 승인이 답하지 않는다. 답할 수 있는 사람은 승인과 같다.
- 상태는 `unknown` → `awaiting_approval` → `approved` → `running`(`retries` 1) → 결과다. 거절하면 호출은
  `unknown`에 남고, 모델은 결과를 모르며 다시 실행하지 않았다는 것을 받는다. 제때 답이 없으면 승인과 같은 규칙이다:
  질문과 호출이 `expired`가 되고, 모델은 결과를 모르고 다시 실행할지 아무도 답하지 않아 다시 실행하지 않았다는 것을
  받으며, 그 agent의 run이 줄에 서서 이어 간다.
  다시 실행한 뒤에도 결과를 모르면 마지막 `unknown`이고 모델이 그것을 받는다. 두 번째 질문은 없다.
- 그래서 호출이 `approved`에서 `running`으로 가는 것은 질문마다 한 번, 모두 해서 많아야 두 번이다.

## hcx-adk가 하려던 것

### 의도

저자가 문서에 적은 말로 옮긴다. 출처의 줄 번호는 [분석 원문](../reference/permissions-hcx-adk-report.md)의
3장에 있다.

| | 의도 | 저자의 말 |
| --- | --- | --- |
| 1 | 호출할 때 물을지, 허락을 어디까지 기억할지를 정한다. 한 번, 이 thread, 항상 | "사용자가 원하는 policy는 **호출할 때 물을지, 허락을 어디까지 기억할지**입니다." "Session의 기본 의미는 현재 Thread입니다." |
| 2 | "할 수 있는가"와 "지금 해도 되는가"를 가른다. 묻는다고 금지된 것이 풀리지 않는다 | "앱이 허용하지 않는 접근은 Ask로 우회하지 않고 거절합니다." "저장한 grant와 Allow는 현재 ACL·명시적 Deny를 우회하지 않습니다." |
| 3 | 승인은 지금의 접근권을 대신하지 않는다. 실행할 때 다시 본다 | "접수 시점의 허용이나 저장한 grant는 이후 모든 동작을 허용하는 증표가 아닙니다. Runtime은 각 dispatch와 재시도에서 현재 authorization·permission policy·유효한 grant를 재검사합니다." |
| 4 | 승인은 저장된 명령 하나에 붙는다 | "승인은 특정 Run의 특정 준비된 command와 인자에 결속합니다. 일반 채팅이나 업무 State의 `approved` 값을 정식 승인으로 간주하지 않습니다." |
| 5 | 보여 준 계정으로만 실행한다 | "credential resolver가 매 호출 현재 기본 계정을 선택하면 Run 중 외부 실행 계정이 달라질 수 있음" "이름이 같은 최근 계정이나 기본 계정을 추측해 선택하지 않고" |
| 6 | 모델은 자기에게 권한을 주지 못한다 | "모델·Skill·client 입력은 자신에게 권한을 부여하지 않습니다." "일반 채팅 메시지를 승인으로 추측하지 않고 authenticated decision API로 받습니다." |
| 7 | 결과를 모르는 쓰기는 다시 보내지 않는다 | HTTP 500, 끊긴 연결, 시간 초과는 "적용되지 않았다"가 아니다 |
| 8 | 기억한 허락은 조용히 넓어지지 않는다 | "범위를 넓혀 등록 도구가 늘면 grant를 조용히 확장하지 않습니다." |

문서에 없는 것도 둘 있다. **prompt injection**이라는 말은 설계 문서 어디에도 없다. **감사(audit)** 는
기능이 아니다. run이 안에 기록을 갖지만 문서가 "안정된 공개 schema·감사 조회 API가 아님"이라고 적었다.

### 만든 것과 무거워진 곳

의도는 여덟 가지인데 층은 일곱 개가 됐다. 라이브러리 약 4,750줄에 테스트 7,100줄이고, 예제는 모두
기본값을 덮어쓴다.

| 층 | 하는 일 | 어떻게 됐나 |
| --- | --- | --- |
| capability | agent가 가질 수 있는 권한 문자열의 상한. 도구는 `.requires(..)`로 요구한다 | 반드시 적어야 하는데, 이 층만 막는 경우가 실제로는 없다. agent에 붙은 도구 목록이 이미 같은 말을 한다 |
| host authorization | 앱의 함수 하나가 동작 16가지에 허용이나 거절을 답한다. 기본은 거절 | 의도 2와 3을 지킨다. 도구 실행뿐 아니라 run 읽기, 중지, 커넥터 탐색까지 모두 지나간다 |
| permission policy | Ask, Allow, Deny. 정확한 규칙, 종류별 규칙, 기본값(Ask) 순서 | 의도 1의 앞 절반. 실행 중에 바꿀 수 있어서 revision 번호와 열린 질문의 재평가가 따라왔다 |
| grant | 기억한 허락. 주인, 그리고 agent의 지문까지 든 대상으로 맞춘다 | 의도 8을 지키려다 **프롬프트를 고치면 "항상 허용"이 사라지게** 됐다 |
| permission group | 여러 도구를 묶은 동의. 설정 화면에서 미리 동의 | grant가 약해져서 생겼다. 약 2,000줄이고, 두 번째 동의 프로토콜이다 |
| write tool | 준비, 저장된 명령 보여 주기, 그 명령만 보내기, 결과를 모르면 맞춰 보기 | 의도 4와 7. 견고하지만 런타임 1,300줄과 예제 어댑터 1,270줄이 든다 |
| 커넥터 | 승인한 연결을 고정한다. 계정 정보와 비밀을 따로 묻는다 | 의도 5. 읽기 전용이다 |

정리하면 이렇다. **의도는 옳고, 지킬 것이다. 무거워진 것은 의도가 아니라 장치다.** 같은 뜻을 capability와
authorization과 policy가 세 번 적게 했고, grant를 agent의 지문에 묶은 결정이 group을 불렀고, 정책을
실행 중에 바꿀 수 있게 한 것이 revision 번호를 불렀다. 그리고 답할 수 있는 사람이 물은 사람 하나뿐이어서,
남의 계정을 쓰는 일을 계정의 주인이 승인하는 경우를 나타내지 못한다.

## 다른 두 곳

| | OpenBot | Google ADK 2 |
| --- | --- | --- |
| 누가 정하는가 | 서버의 gate 하나. 도구의 코드가 아니다. 통제 일곱 개를 정해진 순서로 본다 | 도구마다 `require_confirmation`(값이나 함수). 호출 전후의 hook |
| 누가 답하는가 | 그 run이 권한을 빌린 사람 한 명. 관리자도 대신 답하지 못한다 | 정해져 있지 않다. 답은 이름 없는 user 이벤트다 |
| 기억 | 한 번, 이 대화, 항상. Bot, 도구, 효과, 대상, **계정**으로 맞춘다 | 없다. 매번 묻는다 |
| 겪은 일 | 0.3.0에서 민감한 동작은 "매번 묻고 기억하지 않는다"로 조였다가 1.0.1에서 되돌렸다: "Approving every message in a back-and-forth on Slack was tiring." 계정은 1.0.0에서 뒤늦게 키에 넣었다 | 멈추고 이어 가는 장치를 넣은 뒤 위조된 답, 두 번 온 답, 두 번 실행을 막는 데 릴리스 열 번쯤이 들었다 |
| 가져올 것 | gate와 승인을 층으로 가르고 순서를 고정한다. 범위 셋, 좁은 키, 계정을 키에. 실행 직전에 다시 본다. 모델에게 "묻는 것은 시스템이다"라고 알린다 | 답을 저장된 질문 하나에 묶고 한 번만 쓴다. 거절은 예외가 아니라 도구의 결과로 준다 |
| 피할 것 | 이름으로 민감한 동작 알아보기, 겹치는 스위치 여러 개, 모델이 하는 승인, 표현식 언어 | 누가 답했는지 적지 않는 것, 대화 상태에 든 토큰 |

## StoneTread가 하던 것과 빠져 있던 것

Q1~Q8을 정하기 전의 설계와 견준 것이다.

| hcx-adk의 의도 | Q 전의 StoneTread | 정한 것 |
| --- | --- | --- |
| 물을지는 코드가 정한다. 모델과 지침은 바꾸지 못한다 | 있다(R3) | 그대로 |
| 답은 인증된 API로 온다. 모델은 자기를 승인하지 못한다 | 있다. `answer()`와 `receive`만 답을 받는다. 기다리지 않는 승인은 없다(G4) | 그대로 |
| 스킬은 권한을 주지 않는다 | 있다(N) | 그대로 |
| 비밀은 저장하지도 모델에 보이지도 않는다 | 있다. 인증 정보는 호출마다 앱에게 묻는다(O) | 그대로 |
| 기다리는 질문은 worker를 잡지 않고, 만료되고, 재시작을 넘긴다 | 있다. run이 끝나고 질문은 행이다 | 그대로 |
| 결과를 모르는 쓰기는 다시 보내지 않는다 | 있다(`unknown`, `idempotent`, 사람에게 묻기) | 그대로. 맞춰 보기는 도구의 코드에 둔다 |
| 금지된 것은 묻지 않고 거절한다 | **없다.** gate는 열거나 물을 수만 있다. 남이 쓴 도구의 gate는 앱이 덮지 못한다 | Q1, Q2 |
| 실행할 때 지금의 접근권을 다시 본다 | **없다.** 승인과 실행 사이는 몇 분일 수도 며칠일 수도 있고, pod도 다를 수 있다 | Q3 |
| 승인은 저장된 호출 하나에 붙는다 | 절반. 질문은 tool call에 묶이고 저장된 인자로 실행한다. 질문이 인자를 보여 준다는 말이 없다 | Q3 |
| 답할 수 있는 사람이 정해져 있다 | **구멍.** `answer()`는 앱의 엔드포인트 뒤에 있지만, `receive`는 요청의 `resume`을 앱이 볼 틈 없이 저장한다 | Q4 |
| 한 번, 이 thread, 항상 | **없다.** toolset은 기본이 승인이라 매번 묻는다 | Q5 |
| 보여 준 계정으로만 실행한다 | 절반. 질문에 계정이 실린다. 실행할 때 같은지 보지 않는다 | Q6 |
| 누가 어떻게 허용했는지 남는다 | 절반. `st_questions.answered_by`와 tool call의 상태 | Q7 |
| capability, 정책 모드, group, 지문에 묶인 grant, 실행 중에 바뀌는 정책, 스킬 승인 | 없다 | 넣지 않는다(Q8) |

## 설계

### gate는 셋이고, 더 엄한 쪽이 이긴다 (Q1, Q2)

**거절이 있다.** `Gate::deny(reason)`. 호출은 실행되지 않고 사람에게 묻지도 않는다. 이유가 그 호출의
결과로 모델에게 간다. run은 계속된다.

**앱의 gate가 있다.** 앱이 Runtime에 함수 하나를 준다. 모든 도구 호출이 그 함수를 지나간다: 서버 도구,
toolset 도구, 클라이언트 도구, Python으로 쓴 도구, 프레임워크의 도구(`ask_user`, `read_skill`)까지.

| gate | 누가 쓰는가 | 무엇을 보는가 | 할 수 있는 것 |
| --- | --- | --- | --- |
| 도구의 gate | 도구를 쓴 사람 | 인자 | 연다, 묻는다, 거절한다 |
| toolset의 gate | 앱. toolset을 붙일 때 | 도구 이름, 서버가 붙인 표시 | 연다(기본은 묻기다), 묻는다, 거절한다 |
| 앱의 gate | 앱. Runtime에 하나 | 호출 전체: 이름, 인자, 어디서 도는지, toolset과 계정, thread, agent, 시킨 사람 | **조이기만 한다**: 묻게 하거나 거절한다 |

```
   도구(또는 toolset)의 gate       앱의 gate           결과
   ------------------------        ---------           -------------------------------
   연다                            연다                실행한다
   연다                            묻는다              앱의 질문으로 묻는다
   묻는다                          연다, 묻는다        도구의 질문으로 한 번 묻는다
   어느 한쪽이 거절                                    거절한다. 다른 쪽은 보지 않아도 된다
```

- **앱의 gate는 열지 못한다.** 도구가 묻기로 한 것을 앱의 gate가 열 수 있으면, 도구를 쓴 사람이 건 안전
  장치가 다른 곳에서 꺼진다. toolset 도구를 여는 것은 toolset의 gate가 하고, 그것도 앱의 코드다.
- **앱의 gate는 I/O를 해도 된다.** 참여자인지, 이 agent를 쓸 수 있는지를 DB에서 본다. 그래서 비동기다.
  도구의 gate는 인자만 보는 동기 함수다. 호출마다 불리므로 앱이 필요하면 캐시한다.
- **gate가 실패하면 거절이다.** 앱의 gate가 오류를 내면 그 호출은 "권한을 확인하지 못했다"로 거절되고
  run은 계속된다. 예외로 run을 끝내지 않는다. 그 글은 `stonetread::sentences::PERMISSION_NOT_CHECKED`이고, 예외를 낸
  Python의 gate도 같은 글로 거절된다. gate가 내놓은 기억의 키가 id의 규칙에 맞지 않는 것도 gate의
  실패다. 어느 gate가 주었든, 그 질문이 실제로 물을 것이든 아니든, 처음 볼 때든 다시 볼 때든 같은 거절이다.
- **도구의 `approval()`과 `gate(f)`를 함께 쓰면** 더 엄한 쪽이다(거절, 입력, 승인, 연다의 차례). 부른 차례는
  상관없다.
- **입력을 받는 질문은 승인을 겸한다.** 도구의 gate가 `Gate::input`으로 묻고 앱의 gate도 물으면 질문은
  도구의 것 하나다. 사람이 그 호출에 답했다는 것이 동의다. 그래서 그 질문은 `gates_call`이고, 답할 수 있는
  사람은 승인과 같다(Q4).
- **클라이언트 도구와 프레임워크의 도구에는 거절만 한다.** 앱의 gate는 클라이언트 도구 호출과 프레임워크의
  도구(`ask_user`, `read_skill`, `read_skill_file`)에는 거절만 할 수 있다. "묻는다"고 답하면 그 호출은 "이 도구에는
  승인을 물을 수 없다"로 거절된다. 기다리는 `ask_user`가 사람에게 묻는 것은 그 도구가 하는 일이지 gate의 결정이
  아니다. gate를 지난 클라이언트 도구 호출과 기다리는 `ask_user`는 `allowed_by = gate`로 적힌다.
- **이 함수 하나가 hcx-adk의 세 층을 대신한다.** capability(이 agent는 메일을 보내지 못한다), host
  authorization(이 사람은 이 일을 시킬 수 없다), permission policy의 Deny가 모두 여기서 나온다.

### 승인은 저장된 호출 하나에 붙고, 실행 직전에 다시 본다 (Q3)

- **질문은 무엇을 승인하는지를 보여 준다.** 승인 질문에는 도구의 이름, 저장된 인자, agent, 시킨 사람,
  toolset과 계정이 실린다. 화면은 그것을 그린다.
- **실행하는 것은 저장된 호출이다.** 답이 오면 `st_tool_calls`의 인자를 그대로 실행한다. 모델이 다시
  만들지 않는다. 질문과 tool call은 하나씩 묶여 있고, 답은 먼저 온 하나만 받고, `approved`에서 `running`으로
  가는 것은 질문마다 한 번이다.
- **실행 직전에 넷을 다시 본다.** 호출의 첫 시작이 아닌 시작마다 이 차례로 본다: 승인된 호출을 이어 가는 run이
  실행할 때, 그리고 결과를 모르는 호출을 다시 실행할 때마다다(`idempotent`인 것도, 인계 뒤의 같은 run에서든 나중
  run에서든). 싸고 로컬인 것이 먼저이고, I/O를 할 수 있는 gate가 마지막이다.

| 차례 | 다시 보는 것 | 아니면 |
| --- | --- | --- |
| 1 | 도구가 지금도 그 agent에 붙어 있는가 | 서버 도구면 거절: "이 도구는 더 없다". toolset 도구면 `TOOLSET_TOOL_CHANGED`. 그 run이 그 toolset의 목록을 읽지 못했으면 `TOOLSET_UNAVAILABLE`이고 호출은 `failed`다 |
| 2 | 그 도구의 입력 schema가 그 호출을 만든 run의 agent 스냅숏에 있던 것과 같은가 | 서버 도구면 거절: "승인한 뒤에 도구가 바뀌었다". toolset 도구면 `TOOLSET_TOOL_CHANGED`. 호출을 보내지 않는다 |
| 3 | toolset의 계정이 질문에 보여 준 계정과 같은가 | 거절: `TOOLSET_ACCOUNT_CHANGED`. 아무것도 보내지 않는다 |
| 4 | gate가 지금은 거절하는가. 저장된 인자로 gate 둘을 다시 부른다 | 거절: gate가 준 이유 |

다시 볼 때의 거절은 `denied`이고 이유는 `error`에 있다. `TOOLSET_UNAVAILABLE`만 `failed`다. 도구는 이름과 입력
schema만 견준다. 설명, 제목, 출력 schema, 서버가 붙인 표시는 견주지 않는다: 질문은 이름과 저장된 인자를 보여 주고,
표시는 믿지 않는다.

- **다시 볼 때 묻지는 않는다.** gate가 다시 "묻는다"고 해도, 사람이 승인한 호출과 기억한 승인이 연 호출은 그대로
  지난다(기억한 승인이 연 것은 그 승인으로). 막는 것은 거절뿐이다. gate가 연 호출은 사람이 승인한 적이 없으므로,
  다시 실행하려는데 gate가 이제 "묻는다"고 하면 다시 실행하지 않고 모델은 "결과를 모른다"를 읽는다.
- 앱의 gate는 이때 누가 승인했는지를 볼 수 있다(`cx.approved_by()`). 승인한 사람이 그사이에 권한을 잃었으면
  거절할 수 있다.

### 누가 답할 수 있는가 (Q4)

Q4 전에는 프레임워크가 정하지 않고 앱의 엔드포인트가 정했다. 구멍이 하나 있었다. thread 화면에서 한 답은
`/runs` 요청의 `resume`에 실려 오고, `receive`가 그 요청을 통째로 받아 저장한다. 앱이 답한 사람을 확인하려면
`receive`를 부르기 전에 AG-UI 요청을 직접 뜯어 봐야 했다. 그것은 출력부의 일이다. 그래서 확인을 프레임워크로
옮겼다.

**답은 두 길로 오고, 두 길이 같은 확인을 지난다.**

```
   thread 화면의 승인 카드 ---- POST /runs (resume) ----> receive() --+
                                                                      |--> may_answer(질문, 답, 답한 사람)
   피드, 설정 화면, 알림 ------ 앱의 엔드포인트 --------> answer() ---+        |
                                                                              +-- 된다 --> 답을 적는다
                                                                              +-- 안 된다 --> ANSWER_NOT_ALLOWED
                                                                                   아무것도 저장하지 않는다
```

**기본 규칙.** 앱이 함수를 주지 않으면 이렇게 한다.

규칙은 질문의 종류가 아니고, 답하면 도구 호출이 실행되는가로 가른다. 질문이 그것을 적는다
(`st_questions.gates_call`): 승인, `retry`, gate가 물은 입력은 1이고, `ask_user`, 도구가 올린 질문, 클라이언트 도구
호출은 0이다.

| 질문 | 답할 수 있는 사람 |
| --- | --- |
| `gates_call`. 그 호출이 쓰는 계정에 주인이 적혀 있다 | 계정의 주인 |
| `gates_call`. 그 밖 | 물은 run을 시킨 사람 |
| `gates_call`. 계정의 주인도 시킨 사람도 없다 | 아무도 없다. 앱이 규칙을 줘야 한다 |
| `gates_call`이 아닌 질문(`ask_user`, 도구가 올린 질문) | 앱이 들여보낸 사람 누구나 |

- **기본이 닫혀 있다.** 승인은 누군가의 권한을 쓰는 일이다. 주인이 정해지지 않은 승인을 thread에 들어온
  아무나 누를 수 있게 두지 않는다. hcx-adk와 OpenBot의 규칙(물은 사람만)이 기본이고, 거기에 "계정의 주인"을
  더했다. hcx-adk가 뒤로 미룬 경우다.
- **앱이 바꾼다.** `may_answer(질문, 답, 답한 사람)`을 주면 그 함수가 정한다. 답도 받으므로 "한 번은 시킨
  사람도 되지만 '항상'은 주인만" 같은 규칙을 쓸 수 있다. 함수가 실패하면 안 된다로 본다.
- **안 되는 답이 든 요청은 통째로 받지 않는다.** `receive`는 그 요청의 메시지도 저장하지 않고 오류를
  돌려준다. 절반만 저장된 요청이 생기지 않는다.
- **답할 사람이 답하지 않으면** 질문은 다른 질문처럼 만료로 닫히거나, run이나 thread를 중지할 때 닫힌다.
  만료는 묻는 코드가 정한다: `Gate::approval(..).expires_in(d)`, `Gate::input(..).expires_in(d)`,
  `Question::new(..).expires_in(d)`(Python `expires_in=`). 주지 않으면 `Runtime`의 `question_timeout`이고, 그것도 기본은
  없다. 답할 수 있는 사람이 한 명으로 좁아지므로 승인에는 만료를 주는 것이 좋다. 답이 호출을 실행시키는 질문(승인,
  gate가 물은 입력, 다시 실행할지 묻는 질문)이 만료되면 질문과 호출이 `expired`가 되고, 모델이 그것을 받으며(승인이면
  승인이 만료되어 실행하지 않았다는 것, 입력이면 입력이 제때 오지 않아 실행하지 않았다는 것, 다시 실행할지 묻는
  질문이면 결과를 모르고 다시 실행할지 아무도 답하지 않아 다시 실행하지 않았다는 것), 거절 뒤와 같이 그
  agent의 run이 줄에 서서 이어 간다.
- **클라이언트 도구의 결과는 기본으로 막지 않는다.** 결과는 화면에서 일어난 일을 알리는 글이고, 누구의 권한도
  쓰지 않는다. thread의 참여자가 쓰는 메시지와 같은 무게라서 앱이 들여보낸 사람이면 누구나 보낼 수 있다. 앱이
  `may_answer`를 주었으면 사람이 `receive`로 보낸 결과도 답처럼 본다(클라이언트 도구의 질문과
  `Answer::reply(question_id, 결과의 글)`). 안 되면 요청이 `ANSWER_NOT_ALLOWED`로 실패하고 아무것도 저장하지 않는다.
  사람이 없는 `submit_tool_results`(앱 자신의 부름)는 보지 않는다. 먼저 온 것만 받는 규칙은 그대로다.

### 승인을 기억한다 (Q5)

toolset 도구는 기본이 승인이다. 기억이 없으면 같은 것을 매번 묻는다. OpenBot이 그렇게 냈다가 되돌렸다.

**답은 넷이다.** 거절, 한 번, 이 thread에서 계속, 항상. 뒤의 둘은 **묻는 코드가 내놓았을 때만** 고를 수
있다. gate가 `Gate::approval(..).remember(key)`로 물으면 질문에 "기억할 수 있다"가 실리고, 화면이 단추를
더 그린다. 내놓지 않은 질문에 "항상"으로 답하면 받지 않는다(`REMEMBER_NOT_OFFERED`). 거절에 기억을 붙여도,
승인이 아닌 질문에 붙여도 같다. 승인이 아닌 gate에 `.remember(key)`를 붙이면 아무 일도 하지 않는다.

**기억한 승인은 행 하나다**(`st_grants`). 무엇에 맞는지가 다섯 가지로 정해진다.

| 맞추는 것 | 값 | 누가 정하는가 |
| --- | --- | --- |
| agent | 물은 agent | 프레임워크. 언제나 맞춘다 |
| 키 | gate가 준 문자열. `notion.write`, `github.push:acme/site` | 묻는 코드 |
| 계정 | 그 호출이 쓰는 계정. 없으면 빈 값 | 프레임워크. 언제나 맞춘다 |
| 시킨 사람 | 물은 run을 시킨 사람. 코드가 "누가 시키든"으로 넓힐 수 있다(`st_grants.any_requester`) | 기본은 프레임워크, 넓히는 것은 묻는 코드 |
| 어디서 | 이 thread, 또는 모든 thread | 답한 사람 |

- **키는 코드가 고른다.** 도구 여럿이 같은 키를 주면 한 번의 동의가 그 도구들을 덮는다. hcx-adk의 group이
  하던 일이다. 키는 id와 같은 규칙(공백 없는 인쇄할 수 있는 ASCII 1~128자)이고, 계정은 255자까지다. 인자를 키에 넣으면("이 저장소에 push") 범위가 좁아진다. 도구의 뜻이 바뀌어 다시 묻고 싶으면
  키를 바꾼다.
- **agent의 지침에는 묶지 않는다.** 프롬프트를 고쳐도 "항상 허용"은 남는다. hcx-adk의 grant가 약해진
  자리다.
- **넓어지지 않는다.** 다른 agent, 다른 계정, 다른 키에는 맞지 않는다. 계정이 바뀌면 다시 묻는다. OpenBot이
  뒤늦게 넣은 것이다.
- **"항상"의 끝은 agent 키다.** 프레임워크에는 thread보다 큰 범위가 없다(결정 1). 그래서 "모든 thread"는
  그 agent 키를 쓰는 모든 thread다. Agent Navigator에서는 agent 키가 인스턴스 하나라 인스턴스 안에 머문다.
  여러 조직이 같은 agent 키를 나눠 쓰는 앱은 "누가 시키든"(`any_requester`)을 "항상"과 함께 내놓지 않는다.
- **거절을 넘지 못한다.** gate가 거절하면 기억한 승인을 찾아보지도 않는다. 순서는 언제나 gate가 먼저다.
- **거절은 기억하지 않는다.** "항상 거절"은 답이 아니다. 늘 거절할 것은 앱의 gate가 거절한다.
- **시킨 사람이 없는 run.** 그런 run의 질문에는 gate가 무엇이라 하든 기억이 실리지 않는다. 그런 run에는 "누가
  시키든"인 기억한 승인만 맞는다. 기억한 승인에서 빈 시킨 사람(`''`)은 언제나 "누구든"이고 `any_requester` 1과
  함께 간다. 둘을 묶는 제약이 있다.
- **결과를 모르는 호출에는 쓰지 않는다.** "결과를 알 수 없는데 다시 실행할까"(`retry`)는 기억한 승인으로 답하지
  않고 언제나 사람에게 묻는다.
- **거두기는 바로 듣는다.** 기억한 승인으로 호출을 `running`으로 두는 쓰기가 같은 문장에서 그 승인이 아직 살아
  있는지 본다. 바로 앞에 커밋된 거두기가 호출을 멈춘다.
- **답과 한 트랜잭션에 쓴다.** 같은 것을 두 번 승인해도 살아 있는 행은 하나다. 두 번째는 그 행을 갱신한다.
- **끝이 있다.** 수명은 gate가 정한다: `.remember(key).remember_expires_in(d)`(Python `remember_expires_in=`). 주지
  않으면 끝이 없다. 거둘 수 있다(`revoke_grant`). thread의 것은 thread의 내용과 함께 지워진다. 거둔 행은 남아서
  누가 언제 거뒀는지를 말한다.
- **설정 화면.** 앱은 기억한 승인을 읽고(`grants`), 거두고(`revoke_grant`), 질문 없이 미리 넣을 수
  있다(`grant`). 미리 넣는 것은 hcx-adk의 group이 하던 "설정 화면에서 동의"다. 미리 넣을 때는 누구의 일에
  맞는지(`.requested_by(author)` 또는 `.any_requester()`)와 어디서 맞는지(`.thread(&thread)` 또는 `.every_thread()`)를
  반드시 말한다. 빠지면 오류다. 수명은 `.expires_in(d)`로 준다. 저장소는 `expires_at = 지금 + expires_in`을 적는다.
- **열려 있던 다른 질문은 그대로다.** 기억한 승인이 생겨도 이미 열린 질문을 대신 닫지 않는다. 사람이 보지
  않은 호출이 실행되지 않게 한다.

```
   1번째 호출  notion__create_page ---> 묻는다 ---> 지영: "이 thread에서 계속"
                                                      |
                                                      +--> st_grants: notebot, notion.write,
                                                           jiyoung@example.com, 민수가 시킨 것, 이 thread
   2번째 호출  notion__update_page ---> 묻는다 ---> 기억한 승인이 맞는다 ---> 바로 실행
               (같은 키 notion.write)

   다른 thread에서, 또는 다른 사람이 시켜서 ---> 맞지 않는다 ---> 묻는다
   지영이 Notion 계정을 바꿨다 ----------> 맞지 않는다 ---> 묻는다
   앱의 gate가 민수를 거절한다 ----------> 기억한 승인을 보지 않는다 ---> 거절
```

### 어느 계정으로 하는가 (Q6)

toolset은 계정 하나로 붙는다. 그 계정이 누구의 것인지를 toolset에 적을 수 있게 한다.

- **`.account(label)`** 은 비밀이 아닌 이름표이고 질문에 실린다. 다시 볼 때 견주는 것이 이 이름표라서,
  `.credentials(f)`로 호출마다 인증 정보를 받는 toolset에는 이름표가 있어야 한다. 없으면 `McpToolset::build()`가
  `INVALID_ARGUMENT`다. 고정 헤더만 쓰는 toolset에는 없어도 된다.
- **`.account_owner(author)`** 는 그 계정의 주인이다. 질문에 함께 실리고, 승인의 기본 답하는
  사람이 된다(Q4). 화면은 "지영님의 승인을 기다린다"를 그릴 수 있고, 앱은 누구의 피드에 올릴지 안다.
- **계정은 tool call에 적힌다**(`st_tool_calls.account`). 호출이 gate를 지날 때 적으므로 gate가 연 호출에도
  있다. 실행 직전에 지금 조립한 toolset의
  이름표와 견준다. 다르면 실행하지 않는다(Q3). 주인이 승인한 뒤에 계정을 바꿔 붙였을 때 다른 계정에
  쓰이는 것을 막는다.
- **시킨 사람마다 계정이 다른 앱**은 `AgentResolver`에서 한다. run을 시작할 때 시킨 사람을 받으므로 그
  사람의 계정으로 toolset을 조립한다. 프레임워크에 따로 장치를 두지 않는다.
- 토큰이 정말 그 계정의 것인지는 프레임워크가 알 수 없다. 이름표와 토큰을 함께 내는 것은 앱이다.

### 기록 (Q7)

감사 테이블은 따로 두지 않는다. 이미 있는 행에 빠진 것만 더한다.

| 알고 싶은 것 | 어디에 있나 |
| --- | --- |
| 어떻게 허용됐는가 | `st_tool_calls.allowed_by`: `gate`(gate가 열었다. gate를 지난 클라이언트 도구 호출과 기다리는 `ask_user`도), `approval`(사람이 승인했다), `grant`(기억한 승인). wire에서는 실행하고 돌아온 호출의 결과가 `metadata.stonetread.allowedBy`로 같은 값을 싣는다(`ask_user`와 클라이언트 도구의 결과에는 없다) |
| 어느 기억한 승인인가 | `st_tool_calls.grant_id` |
| 누가 승인했는가, 언제, 무엇이라 답했는가 | `st_questions.answered_by`, `answered_at`, `answer` |
| 누가 기억하게 했고 누가 거뒀는가 | `st_grants.granted_by`, `question_id`, `revoked_by`, `revoked_at` |
| 어느 계정으로 했는가 | `st_tool_calls.account` |
| 누가 시킨 일인가 | `st_runs.requested_by` |
| gate가 거절했는가, 사람이 거절했는가 | `st_tool_calls.status`: `denied`(gate), `rejected`(사람). 이유는 `error` |

도구는 실행될 때 누가 승인했는지를 읽는다: `cx.approved_by()`. 승인으로 왔으면 답한 사람이고, 기억한
승인으로 왔으면 그 승인을 준 사람이고, gate가 열었으면 없다. 화면은 같은 사람을 그 결과의
`metadata.stonetread.approvedBy`로 읽는다.

### 모델이 듣는 말

- **gate가 거절했을 때.** "허용되지 않았다"와 이유. 사람의 결정이 아니라 규칙이라는 것, 같은 일을 다른
  방법으로 하려 하지 말라는 것.
- **사람이 거절했을 때.** 사람이 거절했다는 것과 이유. 사람이 다시 말하기 전에는 같은 뜻의 일을 다시
  시도하지 말라는 것. 둘은 다른 문장이다.
- **승인이 만료됐을 때.** 승인이 만료되어 실행하지 않았다는 것. gate가 물은 입력이 만료됐으면 입력이 제때 오지 않아
  실행하지 않았다는 것.
- **실행한 호출.** 누가 열었든(사람의 승인, 기억한 승인, gate) 모델은 도구의 결과 그대로를 읽는다
  ([결정 12](decisions.md)). 화면은 누가 열었는지를 그 결과의 `metadata.stonetread`(`allowedBy`, `approvedBy`)에서
  읽는다. 그 둘은 실행하고 돌아온 호출의 결과에만 있다: 성공했든 실패했든, 도구가 스스로 멈췄다고 했든
  ("Stopped: ..", 상태 `cancelled`) 그렇다. 돌아오지 않은 결과 대신 프레임워크가 쓴 결과(결과를 모른다는 문장)에는
  둘 다 없고, 거절(gate의 것도 사람의 것도), 만료, `ask_user`, 클라이언트 도구의 결과(화면의 것이다)에도 없다.
- **결과를 모를 때.** 결과를 알 수 없다는 것. 사람이 다시 실행하지 않기로 했으면 다시 실행하지 않았다는 것.
- **묻는 것은 시스템이다.** 승인을 거칠 수 있는 도구가 있는 agent의 지침 끝에 한 줄을 붙인다: 승인이 필요한
  일은 도구를 그냥 부르면 되고, 사람에게는 시스템이 묻는다. 말로 먼저 허락을 구하면 사람이 두 번 답하게
  된다. OpenBot이 0.3.3에서 고친 것이다. "승인을 거칠 수 있는 도구가 있다"는 서버 도구 가운데 gate나
  `approval()`이 있는 것이 있거나, toolset 도구가 하나라도 붙어 있거나, 앱의 gate가 있다는 뜻이다.

모델에게 가는 글은 엔진의 영어 상수이고, 이 문서는 무엇을 알리는지만 정한다
([실행부](runtime.md#모델이-듣는-말)).

## 네 가지 경우

**한 thread에 사람 여럿과 agent 여럿.** 질문은 물은 agent와 run을 갖고, 열린 승인은 그 agent의 run만
붙잡는다(결정 H). 기억한 승인은 agent로 맞추므로 A의 도구를 승인한 것이 B에게 가지 않는다. 누가 동의했는지는
`granted_by`에 남는다.

**민수가 시키고, toolset은 지영의 계정을 쓴다.** 노트봇의 Notion 계정은 Agent Navigator의 커넥터이고, 앱이 그
커넥터로 `McpToolset`을 만든다.

```
   민수: "@노트봇 회의록을 Notion에 올려 줘"
     |
     v
   노트봇의 run (시킨 사람: 민수)
     |-- notion__search ------- toolset의 gate: 연다. 앱의 gate: 민수는 참여자다, 연다 --> 실행
     |-- notion__create_page -- toolset의 gate: 묻는다(기억할 수 있다: notion.write)
     |                          기억한 승인: 없다
     v
   질문: "jiyoung@example.com의 Notion에 create_page를 실행할까요?"
         계정의 주인: 지영.  run은 Interrupted로 끝난다
     |
     +-- 민수가 카드를 누른다 --> may_answer: 주인이 아니다 --> ANSWER_NOT_ALLOWED
     +-- 지영이 "이 thread에서 계속"으로 승인한다 --> 답과 기억한 승인을 함께 쓴다
     v
   노트봇의 다음 run: 다시 본다(도구, schema, 계정, gate) --> 지영의 토큰으로 실행 --> 민수에게 답한다
         tool call: allowed_by = approval, account = jiyoung@example.com
         도구가 읽는 cx.approved_by() = 지영, cx.requested_by() = 민수
```

**물은 사람이 아닌 사람이 답한다.** 위의 경우가 그것이다. 프레임워크는 답한 사람을 시킨 사람에 묶지 않는다.
기본 규칙이 계정의 주인을 먼저 보고, 앱이 `may_answer`로 바꿀 수 있다.

**run이 pod를 옮겨 다닌다.** 판단에 쓰는 것은 모두 행(질문, 기억한 승인, tool call)이거나 코드(gate,
`may_answer`)다. 메모리에 든 정책이 없다. 질문을 `pending`에서 먼저 옮긴 쪽이 답한 것이고, tool call을
`approved`에서 `running`으로 옮기는 것은 담당을 가진 pod 하나다. 다시 보기는 실행하는 pod가 그때 한다.

## 앱의 몫과 넣지 않는 것 (Q8)

**앱이 한다.**

- 로그인, 그리고 `requested_by`와 `by`에 넣는 사람이 누구인지.
- 누가 thread를 보고, run을 시작하고, 멈추는지. 프레임워크의 API는 부른 쪽을 믿는다.
- 참여자, 역할, 어느 agent를 누가 쓸 수 있는지(`AgentResolver`와 앱의 gate 안에서).
- 계정 연결, OAuth, 토큰의 저장과 갱신.
- 어느 호출을 묻고 질문에 무엇이라 쓸지. 무엇을 기억하게 할지와 그 키.
- 기억한 승인을 보여 주고 거두는 설정 화면.
- 결과를 모르는 쓰기를 밖의 시스템과 맞춰 보기.

**넣지 않는다.**

| 넣지 않는 것 | 이유 |
| --- | --- |
| capability 문자열 | agent에 붙은 도구 목록이 한계다. 분류가 필요하면 앱의 gate가 도구 이름으로 본다 |
| Ask, Allow, Deny 규칙을 담는 정책 타입 | 정책은 코드(gate)이고 기억은 행(`st_grants`)이다. 둘로 충분하다 |
| permission group, scope, 자원 집합 | 같은 키를 주는 것으로 묶는다 |
| agent의 지문에 묶인 grant | 프롬프트를 고치면 허락이 사라진다 |
| 실행 중에 바뀌는 정책과 revision 번호 | gate는 코드라 배포로 바뀌고, 다시 보기가 그때의 코드로 한다 |
| 스킬과 커넥터 탐색의 승인(hcx-adk) | 스킬은 글이다. toolset을 붙일지는 앱이 조립할 때 정한다 |
| 모델이 하는 승인(auto-review) | 결정적이지 않고, 그 앞에 또 안전 장치가 든다 |
| 규칙을 쓰는 표현식 언어 | 규칙은 앱의 코드다 |
| 이름으로 민감한 동작 알아보기 | 틀린다. 선언(gate)과 "toolset은 기본이 승인"으로 한다 |
| 준비, 보내기, 맞춰 보기로 나눈 쓰기 도구 | `unknown`과 `idempotent`와 사람에게 묻기로 한다 |
| 감사 테이블 | 있는 행에 컬럼 셋을 더한다(Q7) |

## API

**앱의 gate와 답하는 사람의 규칙**

```rust
let db = app.db.clone();
let runtime = Runtime::builder()
    .store(store)
    // 모든 도구 호출이 지나간다. 조이기만 한다.
    .gate(move |call: ToolCall, cx: ToolContext| {
        let db = db.clone();
        async move {
            let Some(who) = cx.requested_by() else {
                return Gate::deny("시킨 사람이 없는 run은 도구를 쓰지 못한다");
            };
            if !db.is_member(cx.thread_id(), who).await {
                return Gate::deny("이 thread의 참여자가 아니다");
            }
            if call.name == "send_mail" && !db.may_send_mail(who).await {
                return Gate::deny("메일을 보낼 권한이 없다");
            }
            Gate::Open
        }
    })
    // 주지 않으면 기본 규칙이다: 계정의 주인, 없으면 시킨 사람.
    .may_answer(|question: &PendingQuestion, answer: &Answer, by: &Author| {
        let allowed = match (&question.account_owner, answer.remember) {
            (Some(owner), _) => owner == by,                    // 남의 계정을 쓰는 일은 주인만
            (None, Some(Remember::Always)) => false,            // 주인 없는 "항상"은 받지 않는다
            (None, _) => question.requested_by.as_ref() == Some(by),
        };
        async move { allowed }
    })
    .build()?;
```

```python
async def app_gate(call, ctx):
    who = ctx.requested_by
    if who is None:
        return Gate.deny("시킨 사람이 없는 run은 도구를 쓰지 못한다")
    if not await db.is_member(ctx.thread_id, who):
        return Gate.deny("이 thread의 참여자가 아니다")
    if call.name == "send_mail" and not await db.may_send_mail(who):
        return Gate.deny("메일을 보낼 권한이 없다")
    return Gate.open()


async def may_answer(question, answer, by):
    if question.account_owner is not None:
        return question.account_owner == by
    if answer.remember == "always":
        return False
    return question.requested_by == by


runtime = Runtime(store=store, gate=app_gate, may_answer=may_answer)
```

앱의 gate가 받는 `ToolCall`과 `may_answer`가 받는 `PendingQuestion`은 두 언어 모두 필드로 읽는다(`call.name`,
`question.account_owner`). 필드의 목록은 [Rust와 Python API](api.md#권한)에 있다.

**기억하게 내놓는 gate, 계정의 주인**

```rust
let notion = McpToolset::http("notion", "https://mcp.example.com/mcp")
    .credentials(/* ... */)
    .account("jiyoung@example.com")
    .account_owner(Author::user("jiyoung"))            // 승인은 기본으로 이 사람이 한다
    .gate(|tool, _cx| match tool.name() {
        "search" | "fetch" => Gate::Open,
        // 쓰는 도구들이 키 하나를 나눠 쓴다. 한 번 "계속"이라고 하면 셋 다 묻지 않는다.
        _ => Gate::approval(format!("Notion에서 {}을 실행할까요?", tool.name()))
            .remember("notion.write"),
    })
    .build()?;

// 도구의 gate도 같다. 인자를 키에 넣어 범위를 좁힌다.
fn push_gate(args: &PushArgs, _cx: &ToolContext) -> Gate {
    if args.branch == "main" {
        return Gate::deny("main에는 직접 push하지 않는다");
    }
    Gate::approval(format!("{}에 push할까요?", args.repo)).remember(format!("github.push:{}", args.repo))
}
```

```python
def notion_gate(tool, ctx):
    if tool.name in ("search", "fetch"):
        return Gate.open()
    return Gate.approval(f"Notion에서 {tool.name}을 실행할까요?", remember="notion.write")

notion = McpToolset(
    "notion", "https://mcp.example.com/mcp",
    credentials=notion_token,
    account="jiyoung@example.com",
    account_owner="user:jiyoung",
    gate=notion_gate,
)
```

`Gate::approval(..).remember("notion.write").any_requester()`(Python
`Gate.approval(.., remember="notion.write", any_requester=True)`)로 물으면 기억한 승인이 누가 시킨 일에든
맞는다. 주지 않으면 물은 run을 시킨 사람의 일에만 맞는다.

**답하기**

```rust
let answer = match body.choice {
    Choice::Once => Answer::approve(&question_id),
    Choice::Thread => Answer::approve(&question_id).remember(Remember::Thread),
    Choice::Always => Answer::approve(&question_id).remember(Remember::Always),
    Choice::Reject => Answer::reject(&question_id).reason(body.reason.unwrap_or_default()),
};
// 답해도 되는 사람인지는 runtime이 본다. 안 되면 ANSWER_NOT_ALLOWED다.
let handle = app.runtime.answer(&thread, [answer], &me.author()).await?;
```

```python
reply = {
    "once": Answer.approve(question_id),
    "thread": Answer.approve(question_id, remember="thread"),
    "always": Answer.approve(question_id, remember="always"),
    "reject": Answer.reject(question_id, reason=body.reason),
}[body.choice]
handle = await runtime.answer(thread, [reply], by=me.author)   # 안 되면 AnswerNotAllowedError
```

thread 화면에서 답하면 `resume`에 `{"approved": true, "remember": "thread"}`가 실려 오고, `receive`가 같은
확인을 한다. 그래서 [스킬과 toolset 쓰기](../examples/skills-and-toolsets.md#누가-승인하는가)의 답 엔드포인트는
주인을 따로 확인하지 않는다.

**기억한 승인을 보고 거두기, 도구가 승인한 사람을 읽기**

| 하는 일 | Rust | Python |
| --- | --- | --- |
| 기억한 승인을 읽는다 | `grants(GrantQuery::new().granted_by(&me)) -> Vec<Grant>` | `grants(granted_by=me) -> list[Grant]` |
| 질문 없이 넣는다 | `grant(NewGrant::new(agent, key).account(..).requested_by(author)` 또는 `.any_requester()`, `.thread(&thread)` 또는 `.every_thread()`, `.granted_by(&me)`, 있어도 없어도 되는 `.expires_in(d)`) `-> Grant` | `grant(agent, key, account=…, requested_by=…` 또는 `any_requester=True`, `thread=…` 또는 `every_thread=True`, `granted_by=me`, `expires_in=…`(초나 `timedelta`)) `-> Grant` |
| 거둔다 | `revoke_grant(grant.id, &me)` | `revoke_grant(grant.id, by=me)` |
| 도구가 승인한 사람을 읽는다 | `cx.approved_by() -> Option<&Author>` | `ctx.approved_by` |

`Grant`의 필드는 `id`, `agent`, `key`, `account`, `requested_by`, `any_requester`, `thread`, `granted_by`,
`question_id`, `created_at`, `expires_at`, `revoked_at`, `revoked_by`이다.

**새 오류**

| 코드 | 뜻 |
| --- | --- |
| `ANSWER_NOT_ALLOWED` | 이 사람은 이 질문에 답할 수 없다. 아무것도 저장되지 않았다 |
| `REMEMBER_NOT_OFFERED` | 기억하게 내놓지 않은 질문에 "계속"이나 "항상"으로 답했다. 거절에 기억을 붙이거나, 승인이 아닌 질문에 붙여도 이것이다 |
| `TOOLSET_ACCOUNT_CHANGED` | 승인한 뒤에 toolset의 계정이 바뀌었다. 호출은 보내지 않았다 |

## 저장소에 바뀌는 것

스키마 6차 초안(`crates/stonetread-store/migrations/0001_init.sql`)에 들어 있다. 권한이 더한 테이블은
`st_grants` 하나이고, 테이블은 모두 10개다.

```sql
-- st_tool_calls: 어떻게 허용됐는지와 어느 계정인지
--   status      에 'denied'(gate가 거절했다. 'rejected'는 사람이 거절한 것)와
--               'expired'(승인에 제때 답이 없었다)가 있다
--   account     VARCHAR(255) NULL                         -- 이 호출이 쓰는 계정의 이름표. gate를 지날 때 적는다
--   allowed_by  ENUM('gate', 'approval', 'grant') NULL
--   grant_id    BIGINT UNSIGNED NULL                      -- 외래 키가 아닌 기록이다
--   retries     TINYINT UNSIGNED NOT NULL DEFAULT 0       -- 결과를 모른 뒤 다시 실행한 횟수. 0 또는 1
-- st_questions: kind 에 'retry'가 있다. gates_call TINYINT(1) -- 답하면 도구 호출이 실행되는가

CREATE TABLE st_grants (
  id            BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  agent_key     VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  grant_key     VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,  -- 묻는 코드가 고른다
  account       VARCHAR(255) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL DEFAULT '',
  requested_by  VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL DEFAULT '',  -- '': 누가 시키든
  any_requester TINYINT(1) NOT NULL DEFAULT 0,                                 -- 1: 누가 시키든
  thread_id     BIGINT UNSIGNED NULL,                                          -- NULL: 모든 thread
  granted_by    VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  question_id   BIGINT UNSIGNED NULL,                                          -- NULL: 설정 화면에서 넣었거나 질문이 지워졌다
  created_at    DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  expires_at    DATETIME(6) NULL,
  revoked_at    DATETIME(6) NULL,
  revoked_by    VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NULL,
  thread_scope  BIGINT UNSIGNED GENERATED ALWAYS AS (IFNULL(thread_id, 0)) VIRTUAL,
  live          TINYINT GENERATED ALWAYS AS (IF(revoked_at IS NULL, 1, NULL)) VIRTUAL,
  PRIMARY KEY (id),
  -- 같은 것에 살아 있는 행은 하나다. 거둔 행은 막지 않는다.
  UNIQUE KEY uq_grants_live (agent_key, grant_key, account, requested_by, thread_scope, live),
  KEY ix_grants_granted_by (granted_by, revoked_at),
  KEY ix_grants_thread (thread_id),
  CONSTRAINT fk_grants_thread FOREIGN KEY (thread_id) REFERENCES st_threads (id) ON DELETE CASCADE,
  CONSTRAINT fk_grants_question FOREIGN KEY (question_id) REFERENCES st_questions (id) ON DELETE SET NULL,
  -- '' 은 언제나 "누구든"이고 any_requester 1과 함께 간다. "아무도 시키지 않았다"의 뜻이 없다.
  CONSTRAINT ck_grants_requester CHECK ((any_requester = 1 AND requested_by = '')
                                        OR (any_requester = 0 AND requested_by <> ''))
) ENGINE = InnoDB;
```

질문이 기억하게 내놓은 것(키, 누가 시키든인지)과 계정의 주인은 `st_questions.body`에 든다. 한 번 쓰고
통째로 읽는 내용이라 JSON이다.

질문의 외래 키는 `SET NULL`이다. 모든 thread에 걸친 기억한 승인은 그것을 만든 질문보다 오래 산다. thread의
내용을 지우면 질문은 없어지고, 그 승인은 남아 `question_id`가 비워진다. `st_tool_calls.grant_id`는 외래 키가
아니다. thread의 기억한 승인은 thread의 내용과 함께 지워지고, 그 thread의 tool call도 함께 지워진다.

묻기 전에 하는 조회는 하나다. 좁은 행(이 thread, 이 사람)이 넓은 행보다 먼저 잡힌다. 시킨 사람이 없는 run은
시킨 사람 자리에 `''`를 넣으므로 "누가 시키든"인 행만 맞는다.

```sql
SELECT id FROM st_grants
 WHERE agent_key = ? AND grant_key = ? AND account = ?
   AND requested_by IN (?, '') AND thread_scope IN (?, 0)
   AND live = 1 AND (expires_at IS NULL OR expires_at > UTC_TIMESTAMP(6))
 ORDER BY thread_scope DESC, requested_by DESC LIMIT 1;
```

### 확인한 것

MySQL 9.7.4의 빈 DB에 스키마 6차 초안을 올리고 `crates/stonetread-store/tests/schema_checks.sql`의
스물아홉 묶음을 돌린다. 권한의 규칙은 17번부터 23번까지와 25번, 26번이다. 실패해야 하는 문장은 모두 실패하고, 나머지는 모두
원하는 대로 나온다.

| | 확인한 것 | 결과 |
| --- | --- | --- |
| 17 | gate가 거절한 호출은 `denied`이고 그 호출에는 질문이 없다. 사람이 승인한 호출은 어떻게 허용됐는지와 어느 계정인지를 적는다 | 원하는 대로 |
| 18 | 답, 기억한 승인, 호출의 새 상태(`approved`)가 한 트랜잭션이다. 승인된 호출은 `approved`에서 `running`으로 한 번만 간다 | 원하는 대로 |
| 19 | 기억한 승인은 agent, 키, 계정, 시킨 사람, thread로 맞춘다. 하나만 달라도 맞지 않고, 계정은 바이트로 견준다(대소문자가 다르면 맞지 않는다) | 원하는 대로 |
| 20 | 같은 것에 살아 있는 행은 하나다. 두 번째는 막히고(1062), `ON DUPLICATE KEY UPDATE`로 넣으면 그 행이 갱신된다 | 원하는 대로 |
| 21 | "모든 thread, 누가 시키든"인 행은 다른 thread의 다른 사람에게도 맞고, 좁은 행이 있으면 좁은 행이 먼저 잡힌다. thread가 `NULL`인 행도 두 번 넣으면 막힌다. 거두거나 만료되면 맞지 않고, 거둔 행은 새로 넣는 것을 막지 않는다 | 원하는 대로 |
| 22 | 기억한 승인으로 실행된 호출은 `allowed_by = 'grant'`와 그 승인의 `grant_id`를 적고, 두 번째 질문이 없다. 조회는 `uq_grants_live`를 쓴다 | 원하는 대로 |
| 23 | thread의 기억한 승인은 thread의 내용과 함께 지워진다. 모든 thread에 걸친 것은 남고, 지워진 질문을 더는 가리키지 않는다(`question_id`가 `NULL`이 된다) | 원하는 대로 |
| 25 | "누가 시키든"은 따로 된 컬럼이다. 빈 시킨 사람은 언제나 그것과 함께 가고(어기면 3819), 시킨 사람이 없는 run에는 "누가 시키든"인 행만 맞는다 | 원하는 대로 |
| 26 | 결과를 모르는 호출: 한 번의 다시 실행을 호출에 세고, "다시 실행할까"는 키와 종류가 따로 있으며, 호출마다 하나뿐이다 | 원하는 대로 |

gate, `may_answer`, 다시 보기는 `stonetread-engine`에 구현되어 있고 그 시험이 본다: gate와 더 엄한 쪽이 이기는 규칙,
기억한 승인, 승인된 호출을 실행하기 전과 다시 실행할 때마다의 네 가지 다시 보기, 기본 규칙과 `may_answer`로 정하는
누가 답할 수 있는가. facade의 시험이 예제 페이지를 그대로 돌려 보고, MCP toolset의 시험이 엔진을 거쳐 계정이나
schema가 바뀐 호출이 아무것도 보내기 전에 거절되는 것을 본다.

### 확인하지 못한 것

- 답할 수 없는 사람의 화면에도 interrupt가 열려 보인다. 표준 클라이언트는 열린 interrupt가 있으면 새
  메시지를 막는다([출력부](output.md)). 그 사람의 화면이 카드를 어떻게 그리고 입력을 어떻게 둘지는 웹에서
  정해야 한다. 질문에 실린 계정의 주인과 시킨 사람으로 그릴 수 있다.
- OpenBot의 승인 서버는 공개되어 있지 않다. 계약과 문서와 변경 기록으로 읽었다.

## 정한 것

2026-11-15에 모두 제안대로 합의됐다.

| 결정 | 정한 것 |
| --- | --- |
| Q1. 거절하는 gate | `Gate::deny(reason)`을 넣는다. 실행하지 않고, 묻지 않고, 이유가 모델에게 간다 |
| Q2. 앱의 gate | Runtime에 함수 하나. 모든 도구 호출이 지나가고, 조이기만 한다. I/O를 해도 된다. 실패하면 거절이다 |
| Q3. 실행 직전에 다시 보기 | 승인된 호출을 실행하기 전에, 그리고 결과를 모르는 호출을 다시 실행하기 전에 도구, gate, 계정을 다시 본다. 마지막 검토 뒤로는 도구의 입력 schema도 본다(넷. 도구, schema, 계정, gate의 차례). 통과하는 것은 거절뿐이고 다시 묻지 않는다. 승인 질문은 도구와 인자를 보여 준다 |
| Q4. 누가 답할 수 있는가 | 기본은 계정의 주인, 없으면 시킨 사람, 둘 다 없으면 아무도. 앱이 `may_answer`로 바꾼다. `receive`의 `resume`과 `answer()`, 그리고 사람이 `receive`로 보낸 클라이언트 도구의 결과가 같은 확인을 지난다 |
| Q5. 승인을 기억하기 | 한 번, 이 thread에서 계속, 항상. 묻는 코드가 내놓을 때만 고를 수 있다. agent, 키, 계정, 시킨 사람, 어디서로 맞춘다. 거절을 넘지 못한다. 첫 구현에 넣는다 |
| Q6. 계정 | toolset에 계정의 주인을 적는다(`.account_owner`). 계정을 tool call에 적고, 실행 직전에 같은지 본다 |
| Q7. 기록 | tool call에 `allowed_by`, `grant_id`, `account`, 상태 `denied`. 도구는 `cx.approved_by()`를 읽는다. 감사 테이블은 두지 않는다 |
| Q8. 넣지 않는 것 | capability, 정책 타입, group, 지문에 묶인 grant, 실행 중에 바뀌는 정책, 스킬 승인, 모델이 하는 승인, 표현식 언어, 이름으로 알아보기 |

새로 생긴 이름: `Gate::deny`, `.gate(f)`(Runtime), `.may_answer(f)`, `.remember(key)`와
`.any_requester()`, `Remember::Thread`와 `Remember::Always`, `.account_owner(..)`, `cx.approved_by()`, `grants`와 `grant`와
`revoke_grant`, 테이블 `st_grants`, 컬럼 `allowed_by`, 상태 `denied`, 한국어 "기억한 승인".
