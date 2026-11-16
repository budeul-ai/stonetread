# 전체 구조

StoneTread의 구조. 실행부가 가운데 있고 출력부, 저장부, 모델 제공자, 앱이 그 둘레에 붙는다. 부분마다의 컴포넌트와 요청 하나가 지나가는 길.

StoneTread의 가운데에는 실행부가 있다. run을 돌리고, run을 위한 것을 쓰는 곳은 실행부 하나다. 출력부,
저장부, 모델 제공자, 앱은 실행부의 둘레에 붙는다. 앱은 맨 위의 `Runtime` 하나만 본다.

```text
 app:  HTTP server, auth and visibility, who answers, memory policy, tools
   |                                               ^
   | receive, run, subscribe                       | AgentResolver, Tool,
   v                                               | ContextSource, RunObserver
+----------------------------------------------------------------------+
| Runtime                    stonetread (Rust), stonetread-py (Python) |
| assembles the parts below and starts the background work             |
+----------------------------------------------------------------------+
   |                                   |
   v                                   v
+--------------------+         +---------------------------------------+
| output             |  Event  | engine                                |
| stonetread-agui    | Transl. | stonetread-engine                     |
|                    | <------ |                                       |
| AG-UI in and out,  |         | +---------------+ +-----------------+ |
| delivery to        |         | | run lifecycle | | agent loop      | |
| subscribers        |         | | who runs when | | what a run does | |
+--------------------+         | +---------------+ +-----------------+ |
                               +---------------------------------------+
   :                                |                       |
   : Store                          | Store                 | ModelProvider
   : (read only)                    | (read and write)      |
   v                                v                       v
+--------------------------------------------+  +----------------------+
| storage                                    |  | model provider       |
| stonetread-store                           |  | stonetread-model-    |
| MysqlStore, MemoryStore, schema            |  | provider             |
+--------------------------------------------+  +----------------------+

 stonetread-core, used by every part: ids, messages, internal events,
 policy values, and the traits named on the arrows (EventTranslator is
 the one between engine and output).
```

화살표는 부르는 방향이고, 화살표 옆의 이름은 그때 쓰는 trait이다. 점선(`:`)은 읽기만 한다는 뜻이다.
출력부는 저장부를 읽기만 하고, 쓰는 것은 실행부뿐이다. 오른쪽 위의 화살표는 실행부가 앱이 구현해 넣은
것(`AgentResolver`, `ContextSource`, `RunObserver`, `Tool`)을 부르는 것이다. 앱의 `RunObserver`는 `Runtime`을
인자로 받으므로 crate `stonetread`에 있고, 실행부는 core의 `RunFinishedHandler`로 그것을 부른다. 앱의 gate(`.gate(f)`)와 답하는
사람의 규칙(`.may_answer(f)`)은 trait이 아니고 `Runtime`을 만들 때 주는 함수다. 실행부가 gate는 도구
호출마다, `may_answer`는 답을 저장하기 전에 부른다.

요구사항은 [Agent Navigator 기능 분석](../reference/agent-navigator.md)에서 왔다. 번호(O1, R6, S4
같은 것)는 그 문서의 요구사항 표를 가리킨다.

## 왜 층으로 쌓지 않았나

처음에는 출력부, 실행부, 저장부를 위아래로 쌓인 세 층으로 그렸다. 이름은 그대로 쓴다. 요구사항을
나누고 설명하는 데 잘 맞는다. 하지만 [설계 검토](review.md)에서 나온 결함은 대부분 그 층의
경계에서 났다.

- 출력부가 이벤트를 따로 쓰는 구조여서, `RUN_FINISHED`가 run을 끝내는 트랜잭션 밖에 있었다.
- 담당 확인이 실행부의 run 행에만 있고, 출력부가 쓰는 이벤트에는 없었다.
- 출력부라고 불렀지만 AG-UI의 입력(요청, 질문의 답, 클라이언트 도구의 결과)도 거기서 읽어야 했다.

그래서 세 가지를 바꿨다.

1. **쓰는 것은 실행부 하나다.** 메시지, run, 질문, 이벤트를 모두 실행부가 쓴다. run을 위한 쓰기는
   언제나 run의 확인과 한 트랜잭션이다. 출력부는 저장된 기록을 읽어 전달만 하고, DB에 아무것도 쓰지
   않는다.
2. **실행부는 두 부분이다.** run lifecycle은 "누가 언제 도는가"를 맡고, agent loop는 "run 하나가 무엇을
   하는가"를 맡는다. 검토에서 나온 결함이 이 둘로 갈렸고, run lifecycle 쪽이 훨씬 어렵다.
3. **출력부는 프로토콜과 전달이다.** AG-UI를 아는 곳은 여기뿐이고, 들어오는 것과 나가는 것을 모두
   맡는다.

## crate

| crate | 맡는 것 | 모르는 것 |
| --- | --- | --- |
| `stonetread-core` | 모든 부분이 함께 쓰는 어휘: id, `Message`, 내부 이벤트 `RunEvent`, `Agent`와 `Tool`의 정의, 스킬, 정책 값(`ContextPolicy`, `OutputSpeed`), 부분 사이의 trait | 네트워크와 DB의 I/O, 프로토콜. 파일을 읽는 것은 `Skill::from_dir`이 로컬 디렉터리를 읽는 것 하나뿐이다 |
| `stonetread-engine` | 실행부. run lifecycle과 agent loop. 타입 `Engine` 하나와 그 builder이고, `Runtime`이 그것을 감싼다. `RunHandle`, `Received`, `Incoming`도 여기 있고 `stonetread`가 다시 내보낸다 | AG-UI, SQL |
| `stonetread-agui` | 출력부. AG-UI와 맞닿는 것 전부, 그리고 구독 | 모델, 도구 |
| `stonetread-store` | 저장부. `Store` trait의 구현 둘과 스키마 | agent, 모델, AG-UI |
| `stonetread-model-provider` | 모델 제공자. 모델 요청 하나를 조각의 스트림으로 돌려준다 | 대화, 저장 |
| `stonetread-mcp` | MCP toolset(`McpToolset`). `rmcp`를 쓴다. 앱은 `stonetread`의 `mcp` 기능을 켜서 쓴다 | run, 저장 |
| `stonetread` | Rust 표면. `Runtime`, `#[tool]`, 공개 타입. 기능 `mysql`이 기본이고 `mcp`와 `testing`은 켜서 쓴다 | |
| `stonetread-macros` | `#[tool]` 매크로. proc macro는 따로 된 crate에 있어야 한다. `stonetread`가 다시 내보낸다 | run, 저장 |
| `stonetread-py` | Python 표면. PyO3 바인딩과 Python 패키지 | |

**부분끼리는 서로를 직접 부르지 않는다.** `stonetread-core`의 trait으로만 만나고, 조립은 `Runtime`이
한다.

| 부분 사이의 trait | 누가 구현하는가 | 누가 부르는가 |
| --- | --- | --- |
| `Store` | 저장부 | 실행부가 쓰고 읽는다. 출력부는 읽기만 한다 |
| `ModelProvider` | 모델 제공자 | 실행부 |
| `EventTranslator` | 출력부 | 실행부. 내부 이벤트를 내보낼 이벤트로 바꿀 때 부른다(`run_event`). 그때 그 run의 thread, run, agent(메시지에 서명하는 글쓴이)를 함께 준다(`RunScope`). 그래서 메시지와 tool call을 여는 이벤트에 `metadata.stonetread.author`를 싣는다. 인계받은 run은 저장된 이벤트를 거꾸로 내부 이벤트로 읽어(`read_back`) 어디까지 나갔는지와 공유 상태를 안다. 그때 차이가 적용될 바탕(thread의 공유 상태, 저장된 activity의 내용)을 함께 준다(`ReadBackBase`) |
| `AgentResolver`, `ContextSource`, `Tool`, `Toolset` | 앱 | 실행부 |
| `RunFinishedHandler` | crate `stonetread`. 앱의 `RunObserver`를 감싼다 | 실행부(`ObserverDispatcher`) |

그래서 실행부는 AG-UI를 모른다. 내부 이벤트를 `EventTranslator`에 넘겨 받은 것을 저장할 뿐이고,
그것이 AG-UI 이벤트라는 것은 출력부만 안다([결정 4](decisions.md)). 저장소를 MySQL에서
메모리로 바꿔도 다른 부분은 달라지지 않는다. 테스트가 이 성질에 기댄다.

## 컴포넌트

### 실행부: run lifecycle

누가 언제 도는가, 어느 pod가 run을 맡는가, run의 쓰기를 어떻게 저장하는가, 끝을 어떻게 알리는가.
자세한 것은 [실행부](runtime.md#run-lifecycle-누가-언제-도는가)에 있다.

| 컴포넌트 | 하는 일 |
| --- | --- |
| `RunQueue` | run을 줄에 세우고, thread마다 한 번에 하나씩 시작한다. 시작할 수 있는 run, 담당 기한이 지난 run, 답은 왔는데 이어 갈 run이 없는 agent, 답은 왔는데 읽을 run이 없는 기다리지 않는 질문을 주기적으로 찾는다. 같은 주기에 만료 시각이 지난 질문을 닫고, 24시간이 지난 이벤트를 지운다. 사람의 메시지와 그 이벤트를 요청의 트랜잭션에서 쓴다. run 밖의 소식이라 thread 행에서 도는 run을 읽어, 그 run 안이나 감싸는 run으로 쓴다 |
| `Lease` | 맡은 run의 담당 기한을 뒤로 미루고, 자기 시계로 기한을 지킨다. 종료할 때 도는 run마다 다음 단계가 저장되기를 `shutdown_timeout`만큼 기다린 뒤 담당을 내려놓는다 |
| `RunWriter` | 자기 pod가 맡은 run을 위한 모든 쓰기를 맡는다. run 밖의 소식은 쓰지 않는다. 쓰기 주기, 도구의 결과, 도구가 남기는 질문이 모두 이것 하나를 차례로 지난다. 쓰기마다 run 행의 `attempt`와 쓰기 번호(`write_seq`)를 확인하고, 고쳐진 행이 없으면 run 행을 읽어 run을 잃었는지, 이미 쓴 묶음인지 가른다. run의 시작과 끝을 각각 `RUN_STARTED`, `RUN_FINISHED`와 한 트랜잭션으로 쓰고, 그 사이의 이벤트를 쓰기 주기마다 묶어 쓴다. 쓰기 전에 한 메시지의 잇단 조각을 이벤트 하나로 이어 붙인다(64 KiB까지). 단계마다 읽는 경계를 올리는 것과 줄 선 run을 합치는 것도 한 트랜잭션이다 |
| `OutputThrottle` | 글자가 나가는 속도를 맞춘다. 쓰기 주기마다 쓸 글자 수를 정한다 |
| `ObserverDispatcher` | 끝난 run을 앱의 `RunObserver`에 적어도 한 번 알린다 |

`Questions`(아래 agent loop)의 run 밖의 반은 run lifecycle과 함께 만든다: 답과 그 확인, 클라이언트 도구의 결과,
사람의 메시지, 만료, 중지. 이 반은 agent loop에 기대지 않는다. run 안의 반(질문을 남기기, 승인된 호출을 이어 가기)은
agent loop와 함께다.

### 실행부: agent loop

run 하나가 무엇을 하는가.

| 컴포넌트 | 하는 일 |
| --- | --- |
| `RunLoop` | run 하나를 돌린다. agent 조립, context 구성, 모델 호출, 메시지 저장, 도구 실행을 답이 나올 때까지 단계마다 반복한다. 단계를 시작하기 전에 자기에게 온 새 입력(기다리지 않는 질문의 답, 같은 사람이 더 보낸 메시지의 run)을 읽는다. 인계받은 run은 저장된 것에서 어디까지 왔는지 계산해 거기서 잇는다 |
| `ContextBuilder` | thread의 기록을 agent 한 명의 눈으로 본 모델 요청으로 만든다. 남의 말을 user 역할로 바꾸고, 도구를 부른 답과 그 결과를 한 덩어리로 묶고, 압축 요약과 숨은 메시지를 끼운다. 스킬 목록을 지침 끝에 붙인다 |
| `Compactor`, `RunSummarizer` | `ContextPolicy`를 실행한다. 긴 대화의 앞부분을 압축 요약으로 대신하고, 끝난 run의 run 요약을 만든다 |
| `ToolExecutor` | 도구를 실행한다. 실행 전 판단(도구나 toolset의 gate, 그다음 앱의 gate. 더 엄한 쪽이 이긴다), 묻기 전에 기억한 승인 찾기, 승인된 호출을 실행 직전에 다시 보기(도구, 입력 schema, 계정, gate의 차례), 함께 불린 도구의 병렬 실행, 상태와 어떻게 허용됐는지(`allowed_by`)의 기록, 결과를 모르는 호출의 처리(다시 실행은 한 번이고 `retries`에 센다). toolset 도구는 gate, 인증 정보, 호출 순서로 실행하고, 실행 직전에 계정이 질문에 보여 준 것과 같은지 본다 |
| `Questions` | 질문(승인, 입력, 클라이언트 도구 호출, 결과를 모르는 호출을 다시 실행할지, 기다리지 않는 질문)을 남긴다. 답이 tool call을 실행시키는 질문인지(`gates_call`)를 적는다. 질문의 답, 만료, 중지로 닫힌 질문의 이벤트를 쓴다. run 밖의 소식이라 thread 행에서 도는 run을 읽어, 그 run 안이나 감싸는 run으로 쓴다. 승인 질문에는 도구, 저장된 인자, agent, 시킨 사람, toolset과 계정, 계정의 주인, 기억하게 내놓았는지가 실린다. 답은 답해도 되는 사람의 것만 받고(`may_answer`), 기억하라는 답이면 기억한 승인을 답과 한 트랜잭션으로 쓴다. 기다리는 질문이면 run을 끝내고, 답이 온 도구 호출은 그 agent의 다음 run이 먼저 실행한다. 기다리지 않는 질문이면 run은 계속하고, 답은 물은 run과 시킨 사람이 같은 run(물은 run, 그 사람의 도는 run이나 줄 선 run, 없으면 새 run)이 읽는다 |

### 출력부

프로토콜과 전달. 자세한 것은 [출력부](output.md)에 있다.

| 컴포넌트 | 하는 일 |
| --- | --- |
| `agui` | AG-UI를 아는 유일한 곳이다. 들어오는 것: 요청에서 새 메시지, 질문의 답, 클라이언트 도구의 결과를 읽는다(`receive`). decode는 ag-ui-rust의 호환 경계(`decode_with_warnings`)가 하고, 무엇이 새 메시지이고 답인지는 StoneTread가 가른다. 나가는 것: 내부 이벤트를 AG-UI 이벤트로 바꾸고(`EventTranslator`), 대화 스냅숏과 따라잡기 이벤트(`catch_up`)와 감싸는 run과 질문 카드를 만들고, SSE로 싣는다 |
| `EventTailer` | 저장된 이벤트 기록을 따라 읽는다. 같은 pod가 방금 쓴 것은 지름길로 받는다 |
| `ThreadProjection` | 지켜보는 thread마다 하나다. 도는 run의 이벤트를 ag-ui-rust의 `RunProgress`(무엇이 열려 있는가)와 클라이언트 `Applier`(나갔지만 저장되지 않은 것, activity, 공유 상태)로 접는다. 따라잡기 이벤트와 대화 스냅숏은 그 둘과 저장된 것에서 만든다. `verify`를 켠 `RunProgress`가 운영의 확인을 겸하고, 어긋나면 알리기만 한다 |
| `Subscriptions` | 구독을 만든다. 시작하는 방법 셋과 따라잡기 이벤트, 끝나는 방법 둘. 구독자마다 위치를 두고 바로 다음 순번만 보낸다 |

### 저장부

자세한 것은 [저장부](storage.md)에 있다.

| 컴포넌트 | 하는 일 |
| --- | --- |
| `Store` | 다른 부분이 저장소에 요구하는 것 전부를 적은 trait. 무엇이 한 트랜잭션인지가 여기서 정해진다 |
| `MysqlStore` | MySQL 구현. 순번, 담당, 쓰기 확인, 동시 실행 제한을 트랜잭션과 제약으로 지킨다 |
| `MemoryStore` | 메모리 구현. 테스트와 예제에 쓴다 |
| 계약 테스트 | 두 구현이 같은 규칙을 지키는지 확인하는 테스트 묶음 |

### 모델 제공자

| 컴포넌트 | 하는 일 |
| --- | --- |
| `ModelProvider` | 모델 요청 하나를 조각의 스트림으로 돌려주는 trait |
| `OpenAiCompatible` | OpenAI 호환 API 구현. Qwen Cloud가 그 설정 하나다 |
| `ModelSpec` | 모델마다 다른 것을 갖는다: context window 크기, thinking을 끌 수 있는지, 기본 출력 속도 |
| `ScriptedProvider` | 정해 둔 응답을 차례로 내는 테스트용 구현 |

## 누가 쓰고 누가 읽는가

| 저장되는 것 | 쓰는 곳 | 읽는 곳 |
| --- | --- | --- |
| 메시지, run, 도구 호출, 질문, 기억한 승인, 압축 요약 | 실행부 | 실행부. 출력부는 대화 스냅숏을 만들 때 읽는다 |
| 이벤트 기록 | 실행부 | 출력부. 실행부는 run을 인계받을 때 읽는다 |
| 끝난 run을 알릴 목록 | 실행부 | 실행부 |

출력부는 DB에 아무것도 쓰지 않는다. 같은 pod의 쓰기를 알아채려고 저장소를 감싸지만(`Waking`), 쓰는 것은
실행부다. 그래서 구독을 맡는 pod가 죽어도 저장된 것은 달라지지 않고,
클라이언트는 다른 pod에 붙어 같은 기록을 받는다.

## 요청 하나가 지나가는 길

사람의 메시지 하나에 agent가 도구를 한 번 쓰고 답하는 경우다.

| | 부분 | 컴포넌트 | 하는 일 |
| --- | --- | --- | --- |
| 1 | 앱 | | AG-UI 요청을 `Runtime::receive`에 넘기고, 답할 agent를 골라 `Runtime::run`을 부른다. agent가 하나면 `Runtime::respond` 한 번이다 |
| 2 | 출력부 | `agui` | 요청에서 새 메시지를 읽어 낸다 |
| 3 | 실행부 | `RunQueue` | 메시지를 저장하고, 다른 화면이 볼 수 있게 요청의 트랜잭션에서 기록에 쓴다. thread 행을 잡고 도는 run을 읽어, 있으면 그 run 안의 `CUSTOM`으로, 없으면 감싸는 run으로 쓴다 |
| 4 | 실행부 | `RunQueue` | run을 줄에 세운다. thread에 도는 run이 없으면 run을 맡아 시작한다. `RUN_STARTED`가 이때 쓰인다 |
| 5 | 실행부 | `RunLoop` | 앱의 `AgentResolver`로 agent를 조립하고, 붙어 있는 `ContextSource`를 부른다 |
| 6 | 실행부 | `RunLoop`, `ContextBuilder` | 단계를 시작한다. 자기에게 온 새 입력이 있으면 읽는 경계를 올리고, thread의 기록으로 모델 요청을 만든다 |
| 7 | 모델 제공자 | `ModelProvider` | 모델을 부른다. 답이 조각으로 온다 |
| 8 | 실행부 | `RunLoop`, `OutputThrottle` | 조각을 내부 이벤트로 만들고, `EventTranslator`로 내보낼 이벤트로 바꾸고, 속도를 맞춘다 |
| 9 | 실행부 | `RunWriter` | 한 메시지의 잇단 조각을 이어 붙이고, 쓰기 주기마다 묶어 `Store`에 쓴다. 순번이 이때 정해진다 |
| 10 | 출력부 | `EventTailer`, `Subscriptions` | 기록을 읽어 구독자에게 보낸다 |
| 11 | 실행부 | `ToolExecutor` | 모델이 부른 도구를 실행하고 결과를 저장한다. 6으로 돌아간다 |
| 12 | 실행부 | `RunWriter`, `RunQueue` | 답이 끝나면 run을 끝낸다. `RUN_FINISHED`, run 요약, 알릴 목록이 한 트랜잭션이다. 읽히지 않은 질문의 답이 있으면 그 agent의 run을 줄 세운다. 줄 선 다음 run을 시작한다 |
| 13 | 실행부 | `ObserverDispatcher` | 앱의 `RunObserver`에 알린다 |

gate가 거절하면 11에서 도구를 실행하지 않고 그 이유를 결과로 저장한 뒤 6으로 돌아간다. gate가 묻기로 하고
맞는 기억한 승인이 없으면 11에서 `Questions`가 질문을 남기고 12로 간다. 답해도 되는 사람의 답이 오면 그
agent의 run이 줄에 서고, 4부터 다시 시작해 그 도구를 다시 본 뒤 실행한다. 기다리지 않는 질문이면 11에서 질문을 남기고 6으로
돌아간다. 답이 오면 다음 6에서 읽는다. run이 이미 끝났으면 답이 그 agent의 새 run을 줄 세운다.
[도는 run에 온 입력과 기다리지 않는 질문](mid-run-input.md)에 있다.

## 뒤에서 도는 일

`Runtime`을 만들면 프로세스마다 아래 일이 뒤에서 돈다. `shutdown`은 새 run을 시작하지 않게 하고, 도는
run마다 다음 단계가 저장되기를 `shutdown_timeout`만큼 기다린 뒤(실행 중인 도구가 끝나는 것도 이 기다림에
든다), 이것들을 멈추고 담당을 내려놓는다.

| 일 | 컴포넌트 | 주기 |
| --- | --- | --- |
| 이벤트 묶어 쓰기 | `RunWriter` | 쓰기 주기 (기본 100ms) |
| 담당 기한 미루기, 중지 요청 보기 | `Lease` | 5초, 쓰기 주기 |
| 시작할 수 있는 run, 담당 기한이 지난 run, 이어 갈 run이 없는 agent, 읽을 run이 없는 질문의 답 찾기 | `RunQueue` | 2초(`sweep_interval`) |
| 만료 시각이 지난 질문 닫기, 24시간이 지난 이벤트 지우기 | `RunQueue` | 2초(`sweep_interval`) |
| 알리지 못한 끝난 run 다시 알리기 | `ObserverDispatcher` | 2초(`sweep_interval`) |
| 이벤트 기록 따라 읽기 | `EventTailer` | run이 도는 thread는 쓰기 주기, 나머지는 1초 |

## 앱이 채우는 자리

| 자리 | 앱이 주는 것 | 예제 |
| --- | --- | --- |
| 도구 | 모델이 부르는 함수. 도구의 gate로 인자를 보고 열지, 물을지, 거절할지를 정한다 | [도구와 승인](../examples/tools.md) |
| 앱의 gate | `Runtime`에 주는 함수 하나(`.gate(f)`). 모든 도구 호출이 지나가고, 묻게 하거나 거절하기만 한다 | [권한](permissions.md) |
| 답하는 사람의 규칙 | `Runtime`에 주는 함수(`.may_answer(f)`). 주지 않으면 기본 규칙(계정의 주인, 없으면 시킨 사람)이다 | [권한](permissions.md) |
| `AgentResolver` | run마다 agent를 조립한다: 지침, 모델, 도구 | [앱의 기억 정책](../examples/memory.md) |
| `ContextSource` | run이 시작할 때 더할 지침과 숨은 메시지 | [앱의 기억 정책](../examples/memory.md) |
| `RunObserver` | 끝난 run을 받아 할 일. 피드 쓰기, 다음 agent 부르기 | [여러 agent가 있는 thread](../examples/multi-agent.md) |
| HTTP 서버 | 엔드포인트, 로그인(`requested_by`와 `by`에 넣는 사람), 누가 thread를 보고 run을 시작하고 멈추는지 | [HTTP 서버에 붙이기](../examples/server.md) |
| 스킬 | 일하는 방법을 적은 `SKILL.md`. 목록은 지침에 실리고 본문은 모델이 필요할 때 읽는다 | [스킬과 toolset 쓰기](../examples/skills-and-toolsets.md) |
| toolset | 밖의 도구 서버(MCP)의 주소, 쓸 도구, 인증 정보를 주는 함수, gate, 계정의 이름표와 주인(`.account`, `.account_owner`) | [스킬과 toolset 쓰기](../examples/skills-and-toolsets.md) |

이 넷(도구, `AgentResolver`, `ContextSource`, `RunObserver`)은 Rust와 Python 어느 쪽으로도 구현할 수
있다. 앱의 gate와 `may_answer`도 두 언어 모두 함수로 준다. 모델 제공자와 저장소를 새로 만드는 것은 Rust로만 한다. 스킬과 toolset은 두 언어 모두 설정으로 주고,
toolset의 종류를 새로 만드는 것(`Toolset`)은 Rust로만 한다. 표면은 [Rust와 Python API](api.md)에, 스킬과
toolset의 설계는 [스킬과 toolset](skills-and-toolsets.md)에 있다.

## 여러 pod로 돌 때

모든 pod가 위의 컴포넌트를 똑같이 갖는다. pod끼리는 직접 이야기하지 않고 DB에서만 만난다.

- 이벤트의 순번은 DB가 준다. 다른 pod의 구독자는 기록을 따라 읽는다. [출력부](output.md)
- run은 그 run을 맡은 pod가 돌리고, 그 pod가 죽으면 다른 pod가 인계받는다.
  [실행부의 담당과 인계](runtime.md#담당과-인계)

## 참고한 것에서 얻은 결론

| 참고 | 가져올 것 | 따르지 않을 것 |
| --- | --- | --- |
| Google ADK 2.x (`adk-python` main, 2.14.1) | 원본을 지우지 않고 덧씌우는 압축, "멈춤은 tool call id, 재개는 그 결과"라는 한 가지 모델, 요청을 만들 때 이력을 고치는 것, 다른 agent의 말을 user 역할로 넣는 것 | run이 연결 하나에 묶인 제너레이터인 것, 타임스탬프를 순서 키로 쓰는 것, 동시 실행에서 진 쪽을 실패시키는 것, 이벤트를 다시 훑어 run 상태를 알아내는 것 |
| hcx-adk (이전 시도, 2.7만 줄) | 코드로 조립하는 agent와 run에 남기는 agent 스냅숏, 프로토콜을 모르는 내부 이벤트, `#[tool]` 매크로, 설정마다 한도와 검증 | Store 하나에 실행 Runtime 하나(전역 mutex), JSON blob 테이블과 코드에 박힌 DDL, AG-UI에 있는 기능을 custom 이벤트로 다시 만든 것, Python을 보지 않고 정한 Rust API |
| ag-ui-rust (`main`의 `138a1e0`, git revision으로 고정) | 프로토콜 타입과 값, 도는 run의 따라잡기(`RunProgress`, `Prelude`), 대화를 채우는 클라이언트 `Applier`, 검증기(시험의 `EventVerifier`와 클라이언트 `Verifier`, 운영의 `verify`를 켠 `RunProgress`), 요청의 decode(`decode_with_warnings`), 맞는 곳의 SSE frame | `Runner`, `into_parts`, `continue_run`으로 run을 돌리는 것, 형이 있는 emitter, transformer, 라이브러리의 SSE 응답(`id:`를 쓰지 않는다). 2026-11-16에 출력부와 인계를 이 커밋에 견주어 다시 보았다([출력부](output.md#ag-ui-rust에서-쓰는-것)) |

ADK에는 run 목록도, 여러 구독자도, 서버 사이의 인계도 없다. 이 요구사항들(O2, O9, R5, R12)은
참고할 구현이 없고 직접 풀어야 한다.
