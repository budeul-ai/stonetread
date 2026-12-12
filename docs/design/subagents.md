# Subagent

Subagent는 한 Agent가 일의 일부를 다른 Agent에게 맡기고 그 결과를 도구 결과로 받는 기능이다. 조사 담당 셋에게 자료 찾기를 나눠 주고 돌아온 요약으로 보고서를 쓰는 경우에 쓴다. 맡긴 일은 별도 run으로 저장되고 실행되므로, 맡긴 쪽이나 맡은 쪽의 워커가 죽어도 다른 워커가 저장된 기록에서 이어 간다. [Runtime](runtime.md) · [Permission](permissions.md)

이 문서는 한 단계에서 맡긴 일을 모두 기다리는 `delegate_task`를 다룬다. 부모가 계속 일하거나 추가 지시를 주고받는 경우는 [비동기 협업](collaboration.md)을 참고한다.

## 한눈에

| 항목 | 첫 버전의 동작 |
| --- | --- |
| 모델이 보는 것 | 도구 하나, `delegate_task(agent, task)`. 결과는 맡은 Agent의 마지막 답이다. |
| 병렬 | 한 단계에서 `delegate_task`를 여러 번 부르면 자식들이 동시에 돈다. 부모는 모두 끝나야 다음 모델 요청으로 간다. |
| 자식의 문맥 | 기본은 `task` 글과 자식 Agent 자신의 지침·도구뿐이다. `SubagentContext::Conversation`으로 등록한 Subagent의 자식은 부모 대화의 사본을 배경으로 먼저 읽는다. |
| 자식의 실행 | 독립 실행 범위의 run. 자기 lease, 인계, 단계 한도, 예산을 가진다. |
| 사람에게 묻기 | 자식은 묻지 못한다. 승인이 필요한 호출은 거절되고 그 사실이 자식의 모델에 전해진다. |
| 깊이 | 1. 자식에게는 `delegate_task`를 주지 않는다. |
| 기다림 | 자식이 도는 동안 부모 Agent의 run은 그 대화에서 시작하지 않는다. 그사이 온 메시지는 결과와 함께 이어 가는 run이 읽는다. |
| 화면 | 부모 대화의 스트림에 `SUBAGENT_STARTED`, `SUBAGENT_FINISHED`, `SUBAGENT_ERROR`가 나간다. 멈춘 자식도 스트림에서 닫히고, 나중에 들어온 화면도 일하는 자식을 본다. 자식의 글은 부모 스트림에 섞지 않는다. |

## 선언

Rust와 Python SDK에서 Subagent를 등록할 수 있다. 아래는 Rust 예시다.

Agent는 맡길 수 있는 Agent의 키를 등록한다. 맡을 Agent는 `Runtime`이 여느 run처럼 고정 Agent나 `AgentResolver`에서 찾는다.

```rust
let lead = Agent::builder("lead")
    .model("qwen:qwen4-max")
    .subagent(
        Subagent::new("researcher")
            .description("문서에서 근거를 찾아 출처와 함께 요약한다")
            .context(SubagentContext::Conversation),
    )
    .subagent(Subagent::new("reviewer").description("초안을 읽고 빠진 점을 짚는다").timeout(Duration::from_secs(300)))
    .build()?;
```

- `Subagent::new(key)`의 키는 Agent 키의 규칙을 따른다. `description`은 필수이고 최대 1,024자다. 설명이 없거나 같은 키를 두 번 등록하면 `Agent::build()`가 `INVALID_ARGUMENT`로 거절한다.
- `timeout`을 생략하면 `EngineSettings::subagent_timeout`(기본 30분)을 쓴다.
- `context`는 자식이 무엇에서 시작하는지 정한다(아래 "자식의 문맥"). 생략하면 `SubagentContext::Task`다. 모델은 이것을 바꿀 수 없다.
- Subagent가 하나라도 있으면 프레임워크가 `delegate_task` 도구를 그 Agent의 도구 목록에 더한다. 그 Agent 자신의 도구가 `delegate_task`라는 이름이면 `Agent::build()`가 `INVALID_ARGUMENT`로 거절한다(Subagent가 없는 Agent는 그 이름을 쓸 수 있다). Client Tool과 Toolset 도구는 run을 조립할 때에야 알 수 있으므로, 그 이름이면 그 run이 `TOOL_NAME_CONFLICT`로 실패한다.
- 등록한 Subagent의 키와 설명, 기한, 문맥은 `AgentSnapshot`에 저장한다(`SubagentSnapshot`). 기한은 run이 시작할 때의 값으로 채워 둔다(`timeout_ms`). 인계받은 워커와 이어 가는 run은 스냅숏의 목록을 쓰므로, 그 사이에 Agent 정의가 바뀌어도 세워 둔 호출에는 영향이 없다.

### 모델이 받는 도구

```json
{
  "name": "delegate_task",
  "description": "Hand one self-contained task to another agent and get its final answer back. ...",
  "parameters": {
    "type": "object",
    "properties": {
      "agent": { "type": "string", "enum": ["researcher", "reviewer"] },
      "task":  { "type": "string" }
    },
    "required": ["agent", "task"],
    "additionalProperties": false
  }
}
```

설명 글은 `sentences.rs`에 두고 다음을 말한다. 맡은 Agent가 `task`만 읽어도 되도록 필요한 사실을 적을 것. 서로 독립인 일은 한 응답에서 여러 번 불러 동시에 맡길 것. 바로 다음 단계가 그 결과에 달린 급한 일과 사람의 승인이 필요한 일은 직접 할 것. 그 뒤에 `- researcher: 설명` 꼴로 목록을 붙인다.

## 호출 하나가 지나가는 길

| 순서 | 담당 | 저장되는 것 |
| --- | --- | --- |
| 1. 모델이 `delegate_task`를 부른다 | 부모 run | 단계의 assistant 메시지와 tool call |
| 2. 인자를 검사하고 gate를 본다 | 부모 run | 인자는 여느 도구처럼 위의 선언한 스키마로 먼저 검사한다. `task`가 글이 아니거나 스키마에 없는 속성이 있으면 잘못된 인자이고, 문자열 `agent`가 어느 Subagent도 아니면 맡길 수 있는 Agent를 나열하는 글이 결과다. 잘못된 인자, 모르는 `agent`, 빈 `task`, 한도 초과, gate의 거절은 여느 도구처럼 실패·거절 결과가 된다(아래 "gate") |
| 3. 호출을 세워 둔다 | 부모 run | 저장소의 `park_subagents` 한 번으로: tool call은 `awaiting_subagent`, 질문은 호출의 질문 ID(`QuestionId::for_call`)로 `kind = subagent`·기다림·`expires_at = 지금 + timeout`이고 맡긴 일(`SubagentTask`)을 싣는다. `SUBAGENT_STARTED`가 나간다 |
| 4. 자식 run을 접수한다 | 부모 run | 자식의 독립 실행 범위(부모 범위에 이어 둔다)와 줄 선 run. 3이 커밋된 뒤 접수 트랜잭션에서 부모가 보관·삭제되지 않았고 해당 질문이 열려 있고 기한이 남았는지 확인한다 |
| 5. 부모 run이 끝난다 | 부모 run | 같은 단계의 다른 도구가 모두 끝나면 `succeeded`로 끝난다. 끝내기 전에 `SUBAGENT_FINISHED(suspended)`가 나간다. 끝 상태가 무엇이든 같다 |
| 6. 자식이 돈다 | 자식 run | 자식 범위의 메시지와 도구 호출 |
| 7. 자식이 끝난다 | 자식 run | 끝내는 트랜잭션이 `stonetread.subagent` 완료 알림 행을 함께 쓴다 |
| 8. 결과를 부모에 전한다 | 완료 알림 | 부모 범위에 도구 결과 메시지, tool call의 끝난 상태, 질문의 답. 마지막 결과가 오면 이어 가는 run을 예약한다. 일반 대화에서 부모가 아직 실행 중이면 예약은 부모가 끝날 때까지 미룬다 |
| 9. 부모가 이어 간다 | 이어 가는 run | 세워 둔 호출이 모두 결과를 얻었으면 시작한다. 묻던 run을 잇는 첫 run만 `SUBAGENT_STARTED`(같은 ID)와 `SUBAGENT_FINISHED` 또는 `SUBAGENT_ERROR`, 이어서 `TOOL_CALL_RESULT`를 낸다. 묻던 run의 단계 수를 물려받는다 |

#### gate

`delegate_task`도 여느 도구처럼 앱의 gate(`Agent::gate`)를 지난다. 다만 사람의 답을 기다릴 수 없는 도구이므로 묻지 않는다.

| gate의 답 | 결과 |
| --- | --- |
| 허락 | 3으로 간다 |
| 거절 | 실행하지 않고 "Not allowed: {이유}"가 도구 결과가 된다 |
| 승인이나 입력을 요구 | 묻지 않고 거절한다. 모델은 "Not allowed: approval cannot be asked for this tool. …"을 읽는다 |

### 세워 두기

`delegate_task` 호출은 Client Tool 호출과 같은 길을 간다. 실행하지 않고 세워 두며, 결과는 run 밖에서 온다. 다른 점은 셋이다.

- 결과를 넣는 것은 엔진뿐이다. `submit_tool_results`와 AG-UI 요청의 tool 메시지로 온 결과는 `awaiting_subagent` 호출에 닿지 못하고 `TOOL_CALL_NOT_FOUND`로 거절한다. `answer`도 `kind = subagent` 질문을 받지 않는다(`INVALID_ARGUMENT`).
- 화면에 답을 요구하지 않는다. `RUN_FINISHED`의 interrupt 목록, `RunResult`의 기다리는 질문과 Client Tool 호출, `snapshot()`의 `pending_questions`에 들지 않는다.
- 기한은 `client_tool_timeout`이 아니라 그 Subagent의 `timeout`이다.

같은 단계에 서버 도구와 `delegate_task`가 섞여 있으면 서버 도구는 그 단계에서 실행하고, `delegate_task`만 세워 둔다. 한 단계의 `delegate_task`가 `max_subagents_per_step`(기본 8)을 넘으면 넘는 호출은 실행하지 않고 "Not run: at most {n} sub-agents can be started in one step."으로 실패한다.

부모 run은 Client Tool을 기다릴 때처럼 `succeeded`로 끝난다. 세워 둔 질문은 기다리는 질문이므로, 그것이 열려 있는 동안 그 Agent의 run은 그 대화에서 하나도 시작하지 않는다(O3). 사람이 그사이 새 메시지를 보내면 메시지는 저장되고 run은 줄을 선다. 같은 요청자의 줄 선 run이 있으면 그 run에 합쳐진다(R3). 마지막 결과(또는 마지막 만료)가 그 줄 선 run을 이어 가는 run으로 고르므로(C1), 그 run이 결과와 새 메시지를 함께 읽는다. 다른 Agent의 run은 자식이 도는 동안에도 시작한다.

`RunHandle::wait()`는 열린 기다림이 모두 자식일 때만 끝난 run에서 멈추지 않는다. 그때는 자식이 끝나기를 기다렸다가 그 결과를 읽는 이어 가는 run을 따라가고, 그 run의 결과를 돌려준다(병합된 run의 handle이 실행을 맡은 run을 따라가는 것과 같다). 같은 run이 호출자가 할 일(Client Tool 결과, 승인, 입력)도 기다리면 따라가지 않고 그 run의 결과를 바로 돌려준다. 세워 둔 호출이 멈춰 닫혔으면 결과는 `Outcome::Cancelled`다. 따라가는 동안 저장소가 실패(`STORE_FAILED`)하면 기다림을 끝내지 않고 다시 읽는다. `ThreadActivity`에 `subagents_pending`을 더해, 세워 둔 호출이 있는 대화는 한가하지 않은 것으로 본다. 그래서 `respond`의 응답 스트림은 자식이 도는 동안 닫히지 않는다.

자식이 도는 동안 부모 run이 실패나 멈춤으로 끝나면(끝내기가 거절되어 실패로 다시 끝낼 때처럼) 끝내는 쓰기가 세워 둔 호출을 닫으므로(F6) 이어 갈 run이 없다. 그래서 엔진은 끝낸 뒤 그 run의 닫힌 `subagent` 질문의 자식만 멈춘다(아래 "부모의 중지"의 규칙으로). 그 run을 다시 멈추지는 않는다. 다시 멈추면 그 run을 잇는 run까지 멈추는데, 그 run은 사람의 새 메시지를 들고 있을 수 있다. 멈춤으로 끝난 run에는 멈춤을 한 번 더 적용한다. 멈춤의 유예 동안 도구가 올린 질문을 닫기 위해서다. 멈춤 요청을 받은 뒤 세운 호출이 닫힌 채 저장되면(SP3) 엔진은 자식을 접수하지 않고 run은 그대로 끝나며, `wait()`는 `Outcome::Cancelled`를 돌려준다. 끝내는 쓰기와 자식을 멈추는 일 사이에 프로세스가 죽으면 그 자식은 멈추지 않고 자기 한도까지 돈 뒤 끝나고, 결과는 버려진다(질문이 이미 닫혀 기한도 그 자식을 멈추지 않는다). 대화나 그 run을 멈추면 그때 닿는다.

### 자식 run

- **범위와 ID.** 자식은 `ExecutionScope::Standalone(child_run_id)`에서 돈다. `child_run_id`는 부모의 범위, 호출을 만든 run의 ID, tool call ID에서 계산한 값이다(`sub-` + SHA-256 앞 32자). 같은 호출을 다시 접수하면 같은 run이 돌아오므로, 4에서 죽은 뒤 인계받은 워커가 다시 접수해도 자식은 하나다. 저장소는 자식의 범위를 부모의 범위에 이어 둔다(D2). 부모의 범위가 없으면 `THREAD_NOT_FOUND`, 지웠으면 `THREAD_DELETED`로 접수를 거절하므로, 부모를 비우기 시작한 뒤에는 자식이 생기지 않는다.
- **입력.** 메시지는 아래 "자식의 문맥"을 따른다. `requested_by`는 부모 run의 것을 그대로 물려받는다. 부모 run에 없으면 자식에도 없다(첫 사용자 메시지에서 찾지 않는다). Client Tool과 고른 Skill은 없다.
- **부모의 표시.** 자식 run은 요청에 부모를 적어 둔다(`SubagentParent`: 부모 범위, 부모 run, tool call, 질문, 문맥). `RunRecord`에서 읽을 수 있고 MySQL에서는 run의 요청과 함께 저장한다. 앱은 이 값을 줄 수 없다. 도구는 `ToolContext::subagent_parent()`로, resolver와 context source는 `RunStart::subagent_parent()`로 부모를 읽는다. 부모 대화에 속한 앱 데이터(작업의 파일 같은 것)를 자식의 도구가 찾을 때 쓴다.
- **제한.** 부모가 적힌 run에서는 엔진이 다음을 적용한다.
  - `delegate_task`와 `ask_user`를 도구 목록에서 뺀다. 자식 Agent가 Subagent를 등록했어도 쓰지 않는다(자식의 스냅숏에는 Subagent가 없다).
  - 시스템 메시지에 승인 안내 줄을 넣지 않는다. 대신 아래 "자식의 문맥"의 줄을 붙인다.
  - gate가 승인이나 입력을 요구하면 묻지 않고 거절한다. 기억한 승인(`Grant`)을 찾을 때는 부모 대화를 범위로 쓴다. 맞는 것이 있으면 실행한다. 없으면 모델은 "Not run: this call needs a person's approval, and a sub-agent cannot ask for one. Report this to the agent that gave you the task."를 읽는다.
  - 결과를 모르는 호출을 다시 실행할지 묻지 않는다. 멱등으로 선언한 호출만 다시 실행하고, 나머지는 결과를 모른다는 글이 도구 결과가 된다. 인계 뒤 gate를 다시 볼 때도 기억한 승인은 부모 대화에서 찾는다. 사라졌으면 묻지 않고 위의 글로 거절한다.
  - 도구가 `ToolContext`로 질문을 올리면(`post_question`) 아무것도 쓰지 않고 "a sub-agent cannot ask a person, so no question can be posted" 오류를 돌려준다.
  - 그래서 자식 run은 `interrupted`로 끝나지 않는다.
- **그 밖에는 여느 run이다.** `max_steps`, 작업 예산(`operation_*`), 압축, lease와 인계, `max_concurrent_runs`가 그대로 적용된다. 자식의 사용량은 자식의 `FinishedRun`에 있고 부모의 합계에는 넣지 않는다.

#### 단계 한도

부모의 `max_steps`는 위임으로 이어진 사슬 전체에 걸린다. 위임할 때마다 새 run이 이어 가므로, run마다 따로 세면 `delegate_task`만 되풀이하는 모델이 끝나지 않기 때문이다.

- 호출을 세워 둘 때 질문의 `SubagentTask::steps`에 그때까지의 단계 수를 적는다. 묻던 run이 물려받은 수와 그 run이 스스로 쓴 단계 수의 합이다.
- 이어 가는 run은 읽는 결과의 `steps` 가운데 가장 큰 값을 물려받는다(첫 run만 물려받는다).
- 물려받은 수와 그 run의 단계 수의 합이 `max_steps`에 닿으면 여느 run처럼 `TOO_MANY_STEPS`로 실패한다.

자식 run은 자기 `max_steps`를 따로 센다.

#### 자식의 문맥

자식이 처음 읽는 것은 Subagent마다 고른다. 모델은 고를 수 없다.

| `SubagentContext` | 자식의 첫 요청 |
| --- | --- |
| `Task` (기본) | 시스템 메시지, 그리고 `task` 메시지 |
| `Conversation` | 시스템 메시지, 부모 대화의 사본(배경 메시지), 그리고 `task` 메시지. 사본이 비면 `task` 메시지만 |

- **`task` 메시지.** 역할은 `user`, 글쓴이는 부모 Agent(`Author::new(키).name(스냅숏의 이름)`), 글은 `task` 그대로다. 그래서 자식의 모델은 `[Lead] <task>`를 읽는다.
- **배경 메시지.** 역할은 `developer`이고 글쓴이가 없다. 글은 `SUBAGENT_BACKGROUND_PREFIX`("The conversation this task comes from, copied for background. It is not addressed to you; your task is the message after it.") 뒤에 빈 줄 하나를 사이에 둔 항목들이다.
- **시스템 메시지.** 모든 자식의 시스템 메시지 끝에 "You are doing a task that another agent gave you. Your final answer goes back to that agent as a tool result and may be visible to the user. Include the information the agent needs and omit private details."를 붙인다.
- **자식의 결과**는 `FinishedRun::text()`, 곧 자식의 마지막 답이다.

배경에 들어가는 것과 들어가지 않는 것은 다음과 같다. 모두 부모 범위에서 읽는다.

| 들어간다 | 들어가지 않는다 |
| --- | --- |
| 부모 Agent의 압축이 있으면 그 요약(`COMPACTION_PREFIX` + 요약), 그리고 압축이 남긴 사람의 메시지 | 도구 호출과 도구 결과, reasoning, activity |
| 압축이 덮은 seq 뒤부터 `delegate_task`를 부른 assistant 메시지 앞까지의 `user`·`assistant` 메시지 가운데 보이고, 부모 모델이 읽었고, 글이 있는 것. `[이름] 글` 꼴이다 | `system`·`developer` 메시지, 숨긴 메시지, 끊긴(incomplete) 메시지, 다른 Agent에게만 간 메시지 |
| 부모 Agent의 이전 답 | `delegate_task`를 부른 메시지 자체, 답한 질문을 알리는 `(answering "…")` 머리말 |

부모 모델이 위임을 결정한 단계의 입력 경계(`input_through_seq`)를 적용한다. 그 뒤 기록에서는 같은 부모 run이 위임 전에 쓴 메시지만 복사한다. 모델이 응답하는 동안 온 사용자 메시지는 자식의 배경에 들어가지 않는다. 한 단계의 `delegate_task` 호출은 모두 같은 배경을 받고, 배경은 접수할 때 한 번 만든다. 인계받은 워커가 다시 접수해도 저장된 것에서 같은 요청을 만들고, 자식이 이미 있으면 그대로 둔다.

### 결과 전달

자식 run을 끝내는 트랜잭션은 `RunFinish::observers`에 `stonetread.subagent`를 더한다. 이 이름은 엔진이 등록한 내부 처리기의 것이고, `stonetread.`로 시작하는 observer 이름은 앱이 등록할 수 없다. 처리기는 끝난 자식에서 결과를 만들어 부모 범위에 기록한다.

| 자식의 끝 | 부모의 tool call | 모델이 읽는 글 |
| --- | --- | --- |
| `succeeded` | `succeeded` | 자식의 마지막 답. 답이 비었으면 "The sub-agent finished without an answer." |
| `failed` | `failed` | "The sub-agent failed ({code}): {message}" |
| `cancelled` | `cancelled` | "The sub-agent was stopped before it finished." |

어느 글이든 부모 Agent의 `tool_result_limit`으로 자르고, tool call의 오류 글은 오류 글의 한도로 자른다. 그래서 자식의 오류 글이 아무리 길어도 전달이 크기 때문에 거절되지 않는다.

결과 메시지의 ID는 서버가 예약한 공간의 `st-msg-{자식 run ID}`(`MessageId::for_subagent_result`)이고 글쓴이는 부모 Agent다. 저장소는 이 공간의 ID를 서브에이전트 결과에서만 받으므로, 앱이나 화면이 보낸 메시지가 결과의 ID를 먼저 차지할 수 없다. 입력을 낸 쪽(`by`)은 자식 Agent다. 줄 선 채로 멈춘 자식은 취소 트랜잭션에 같은 내부 완료 알림을 기록한다. 취소한 엔진이 먼저 전달을 시도하고 실패하면 다른 워커가 재시도할 수 있다. 실행하지 않은 자식의 취소는 앱 observer에 보내지 않는다.

기록은 `Store::record_input`의 새 입력 `subagent_results`로 한다. 저장소는 Client Tool 결과와 같은 규칙으로 도구 메시지를 저장하고, 호출의 상태를 바꾸고, 질문을 답한 것으로 닫고, 이어 갈 run을 고르거나 만든다. 질문이 이미 닫혔으면(부모가 멈췄거나 이미 만료 처리됐다면) 아무것도 바꾸지 않고 성공으로 돌아온다. 그래서 완료 알림이 두 번 전달돼도 결과는 한 번만 들어간다. 같은 run이 세워 둔 호출이 여럿이면 아직 기다리는 호출이 있는 동안 온 결과는 기록만 하고, 마지막 결과 또는 만료 시점에 이어 갈 run을 고른다. 일반 대화의 부모가 아직 실행 중이면 부모가 성공하거나 사람의 답을 기다리며 끝날 때 예약한다.

완료 알림은 끝낸 워커가 바로 전달하고, 실패하면 기존 규칙대로 다시 시도한다. 전달이 끝내 안 되어도 질문의 기한이 지나면 부모는 아래의 기한 규칙으로 이어 간다.

### 기한과 중지

- **기한.** `kind = subagent` 질문이 만료되면 호출은 `expired`가 되고 모델은 "The sub-agent did not finish in time."을 읽는다. 엔진은 그 자식 run의 중지를 요청한다. 결과를 기록할 때도 저장소 시각이 `expires_at`에 도달했으면 만료 처리한다. 정기 만료 검사가 시작되기 전에도 늦은 결과는 버린다.
- **접수하지 못할 때.** 저장소나 엔진이 자식의 접수를 거절하면(요청이 규칙에 맞지 않을 때, 배경이 너무 클 때, 부모 범위가 없거나 지워졌을 때) 그 호출은 바로 `failed`로 끝난다. 결과는 끝난 자식의 결과처럼 전하고, 모델은 "The sub-agent could not be started: {이유}"를 읽는다. 전달마저 실패하면 기한이 지난 뒤 기한 규칙으로 이어 간다. `STORE_FAILED`는 거절이 아니다. 다시 시도하고, 계속 실패하면 부모 run이 멈추고 인계받은 워커가 다시 접수한다. 등록되지 않은 Agent 키도 접수 실패가 아니다. 자식은 접수되고 시작할 때 `AGENT_NOT_FOUND`로 실패하므로, 부모는 바로 "The sub-agent failed (AGENT_NOT_FOUND): …"를 읽는다.
- **실패하거나 멈춘 부모.** 부모 run이 `failed`나 `cancelled`로 끝나면 끝내는 쓰기가 아직 열린 세워 둔 호출과 질문을 함께 `cancelled`로 닫는다(F6). 멈춤 요청을 받은 run이 그 뒤에 세우는 호출은 닫힌 채 저장된다(SP3). 그래서 잘 끝나지 못한 run의 호출이 열린 채 남아 그 Agent를 막거나, 뒤늦은 결과가 멈춘 일을 이어 가는 경우가 없다.
- **부모의 중지.** `cancel(run)`이나 `cancel_thread`가 세워 둔 호출의 질문과 호출을 `cancelled`로 닫으면(X1), 엔진은 그 자식 run의 중지를 요청한다. 이어 갈 run은 없고, 부모 run의 handle의 `wait()`는 `Outcome::Cancelled`를 돌려준다. 스트림에서는 그 자식을 닫는다(아래 "AG-UI").
  - **연쇄 위임.** A가 위임하고 그 결과를 읽은 B가 다시 위임해 C가 실행 중이면 `cancel(A)`는 C까지 멈춘다. `wait()`처럼 각 위임의 결과를 읽는 첫 후속 run을 따라간다. 비차단 질문에 나중에 온 답을 읽는 run까지 연쇄적으로 따라가지는 않는다.
  - **멈추는 자식.** `cancel(run)`, `cancel_thread`, `archive_thread`, 계획의 `cancel()`은 대상의 끝나지 않은 자식을 모두 멈춘다. 이 멈춤이 닫은 `subagent` 질문의 자식, 그리고 앞서 `cancelled`나 `expired`로 닫혔는데 자식 run이 아직 줄 서 있거나 도는 질문의 자식이다. run이 대상이면 그 run(병합된 run이면 합쳐진 run), 그 run이 잇는 run, 그 run을 잇는 run과 위임 결과를 따라간 후속 run의 질문이고(X1이 닿는 run들), 대화나 계획이 대상이면 그 대화의 질문이다. 앞서 닫힌 질문은 가장 최근의 64개까지만 본다.
  - **다시 멈추면 닿는다.** 그래서 멈춤의 뒷일이 끊겨도(프로세스가 죽거나, 질문 읽기나 자식의 멈춤이 실패해도) 같은 멈춤을 다시 하면 남은 자식에 닿는다. 이미 끝난 자식은 건드리지 않는다. 읽기가 `STORE_FAILED`로 실패하면 엔진의 쓰기 재시도 간격(50, 200, 800ms)으로 다시 읽고, 그래도 안 되면 기록을 남기고 자식은 다음 멈춤까지 돈다. 실패나 멈춤으로 끝난 run 뒤에 엔진이 자식을 멈출 때는 그 run의 질문만 본다.
- **보관과 삭제.** `archive_thread`는 같은 쓰기에서 세워 둔 호출과 질문을 `cancelled`로 닫고(K6) 엔진이 자식을 멈춘다. 승인을 먼저 받아 위임 결과를 기다리던 후속 run도 함께 취소하므로 그 handle의 `wait()`도 끝난다. 보관한 대화에서 세워 두는 호출은 닫힌 채로 저장되고(SP3) 자식을 접수하지 않는다. `delete_thread`는 대화를 멈추므로(X1) 세워 둔 호출이 닫히고 자식이 멈춘다. 지운 대화를 비우면(`purge_thread`) 이어 둔 자식의 범위를 먼저 비우고 부모의 행을 지운다(D2). 독립 실행 범위의 부모를 비우는 `purge_standalone`도 같다.

### 실행 계획 안의 delegate_task

[실행 계획](multi-agent.md)의 단계를 맡은 Agent도 `delegate_task`를 부를 수 있다. 세워 둔 호출의 질문은 차단 질문이므로, run이 성공으로 끝나도 그 단계는 끝난 것이 아니고 다음 단계는 시작하지 않는다.

| 그 단계의 run이 기다리는 것 | 계획과 단계의 상태 | `job.wait()` |
| --- | --- | --- |
| 서브에이전트뿐 | `running`. 아무에게도 묻지 않으므로 `waiting_input`이 아니다 | 돌아오지 않고 계속 기다린다 |
| 승인·입력·Client Tool 결과(서브에이전트와 함께여도) | `waiting_input` | 돌아온다. 답한 뒤 다시 부른다 |
| 없음 | 이어 가는 run이 `ready`가 되어 시작한다 | 계획이 끝날 때까지 기다린다 |

- **이어 가기.** 마지막 결과(또는 마지막 만료)가 고르는 이어 가는 run은 계획의 run이다. 계획 ID를 물려받고, 그 run이 성공해야 다음 단계가 시작한다. 같은 단계에서 승인도 기다렸다면 둘이 모두 닫힌 뒤에 시작하며, 어느 쪽이 먼저 닫혀도 이어 가는 run은 하나다.
- **중지.** 계획을 멈추면(`job.cancel()`) 세워 둔 호출과 질문이 `cancelled`로 닫히고, 엔진이 대화의 끝나지 않은 자식 run의 중지를 요청한다(위 "부모의 중지"). 남은 단계는 `skipped`가 된다.
- **호출이 닫히면 계획도 끝난다.** 세워 둔 호출이 `cancelled`로 닫힌 단계는 성공할 수 없다. 대화를 보관하거나(K6), 멈춤이나 보관 뒤에 세우려 해서 닫힌 채 저장되면(SP3) 그 계획은 `cancelled`가 된다. 그 단계의 run이 실패하면 계획은 `failed`가 된다. 계획이 끝나면 그 단계를 이어 가려고 예약해 둔 run도 함께 `cancelled`가 되고, 그 단계에 남아 있던 다른 질문은 기한이 지나면 만료만 된다.
- **run이 끝나기 전에 온 결과.** 자식이 아주 빨리 끝나면 마지막 결과가 부모 run이 끝나기 전에 온다. 이어 가는 run은 그때 예약하지만, 단계는 부모 run이 끝날 때까지 그 run의 것이다. 부모 run이 끝날 때 승인을 묻고 있으면 `waiting_input`이 되고, 아무것도 기다리지 않으면 예약한 run이 바로 이어 간다.
- **기한.** 서브에이전트의 기한이 지나도 계획은 실패하지 않는다. 호출이 `expired`가 되고, 이어 가는 run의 모델이 그 사실을 읽고 단계를 계속한다.
- **자식.** 자식 run은 계획에 속하지 않는다. 계획은 대화에서만 시작하고 자식은 독립 실행 범위에서 돈다.

## 죽었을 때

| 죽는 때 | 일어나는 일 |
| --- | --- |
| 1의 단계가 저장되기 전에 부모의 워커가 죽는다 | 인계받은 워커가 모델에 다시 묻는다 |
| 1과 3 사이 | 단계와 tool call은 저장됐고 세워 두지 않았다. 인계받은 워커가 그 호출을 다시 검사하고 세워 둔 뒤 4로 간다 |
| 3과 4 사이 | tool call은 `awaiting_subagent`이고 자식이 없다. 인계받은 워커는 세워 둔 호출마다 스냅숏의 Subagent와 질문에 남은 `task`로 자식을 다시 접수하고(같은 ID라 있으면 그대로다) 부모 run을 끝낸다 |
| 4의 응답을 잃는다 | 다시 접수한다. 같은 요청이라 저장소는 같은 접수로 보고 자식은 하나다 |
| 5 뒤 | 부모는 돌고 있지 않다. 잃을 것이 없다 |
| 6에서 자식의 워커가 죽는다 | 여느 run의 인계다 |
| 7과 8 사이 | 완료 알림 행이 남아 있다. 다른 워커가 전달한다 |
| 8의 응답을 잃는다 | 다시 전달하면 질문이 이미 닫혀 있어 아무것도 바뀌지 않는다 |

| 멈춤과 그 소식 사이 | 없다. 닫는 소식은 질문을 닫은 트랜잭션(멈춤, 보관, 또는 묻던 run의 끝)이 함께 쓴다 |
| 부모 대화를 비우는 중 | 자식의 범위가 남은 동안 `purge_thread`는 true를 돌려주고 부모의 행을 남긴다. 다음 호출이 이어서 비운다 |

인계받은 워커가 부모 run을 끝낼 때는 앞선 워커가 연 subagent를 `SUBAGENT_FINISHED(suspended)`로 닫는다.

호출을 세운 뒤 인계받은 run은 세워 두던 run이 끝났을 것처럼 끝난다. 자식은 `suspended`로 두고 run은 `succeeded`다. 그사이 기한이 지났거나 결과가 온 호출이라도 그 run은 자기가 세워 둔 호출의 결과와 닫힘을 쓰지 않는다. 그것은 그 run을 잇는 run이 쓴다(결과가 온 호출은 9처럼 알리고, 기한이 지난 호출은 `SUBAGENT_ERROR`와 만료의 결과로 닫는다). 아직 기다리는 호출의 자식은 다시 접수한다. 그래서 한 run 안에서 자식은 한 번 열리고 한 번 닫히며, 세워 둔 단계를 이어 가는 run은 하나다.

## AG-UI

| 내부 이벤트 | 나가는 이벤트 | 때 |
| --- | --- | --- |
| `RunEvent::SubagentStarted { run, agent, name, description, tool_call, message }` | `SUBAGENT_STARTED`(`subagentRunId` = 자식 run ID, `name` = Agent 키, `description`, `parentToolCallId`, `parentMessageId`) | 호출을 세워 둘 때, 그리고 이어 가는 run이 결과를 읽을 때 |
| `RunEvent::SubagentFinished { run, agent, end: Suspended }` | `SUBAGENT_FINISHED`(`outcome.type = suspended`) | 부모 run이 끝나기 직전. 끝 상태와 상관없다 |
| `RunEvent::SubagentFinished { run, agent, end: Succeeded }` | `SUBAGENT_FINISHED`(`outcome.type = success`) | 이어 가는 run, `TOOL_CALL_RESULT` 앞 |
| `RunEvent::SubagentFinished { run, agent, end: Failed { code, message } }` | `SUBAGENT_ERROR`(`message`, 있으면 `code`) | 자식이 실패했거나 접수되지 못했을 때. 자식의 오류 코드와 메시지 |
| `RunEvent::SubagentFinished { run, agent, end: Cancelled { message } }` | `SUBAGENT_ERROR`(`code` = `CANCELLED`, "The sub-agent was stopped before it finished.") | 자식이 멈췄을 때 |
| `RunEvent::SubagentFinished { run, agent, end: Expired { message } }` | `SUBAGENT_ERROR`(`code` = `EXPIRED`, "The sub-agent did not finish in time.") | 호출의 기한이 지났을 때 |
| `ThreadNews::Closed`(멈춰 닫힌 `subagent` 질문) | `SUBAGENT_STARTED`(같은 필드와 표시) 뒤 `SUBAGENT_ERROR`(`code` = `CANCELLED`, "The sub-agent was stopped before it finished.") | 아래 "멈춘 자식" |

화면은 `SUBAGENT_ERROR`의 `code`로 멈춤(`CANCELLED`)과 기한(`EXPIRED`)을 실패와 가른다. 글을 읽지 않아도 된다. 실패한 자식은 자기 오류 코드를 그대로 싣는다.

AG-UI는 시작한 subagent를 `RUN_FINISHED` 전에 닫게 하고, 멈춘 subagent의 ID를 다음 run이 다시 여는 것을 허용한다. 그래서 부모 run은 `suspended`로 닫고 이어 가는 run이 같은 ID로 다시 연다. 다시 여는 것은 묻던 run을 잇는 첫 run뿐이다. 그 뒤의 run(이어 간 run이 또 이어질 때)은 다시 알리지 않는다. 자식은 실제로는 돌고 있으므로 `SUBAGENT_STARTED`와 `suspended`의 `metadata.stonetread.subagent`에 `{ "agent": 키, "runId": 자식 run ID, "state": "running" }`을 싣는다. 세워 두고 끝난 run은 `SUBAGENT_FINISHED(suspended)` 뒤에 `RUN_FINISHED`(기다리는 interrupt가 없으면 success)로 끝난다. 화면은 표시의 `state`로 자식이 아직 일하는 것을 안다. 독립 실행 범위의 부모에는 이벤트가 나가지 않는다(지금의 독립 실행과 같다).

**멈춘 자식.** 세워 둔 호출의 질문이 멈춰 닫히고 그것을 알릴 run이 없으면(부모 run의 `cancel`, `cancel_thread`, `archive_thread`, `delete_thread`) 엔진은 그 순간 대화의 스트림에 run 밖의 소식으로 그 자식을 닫는다. 같은 ID의 `SUBAGENT_STARTED`, 이어서 `SUBAGENT_ERROR`다. AG-UI 층은 이것을 여느 소식처럼 짧은 자기 run으로 감싸고, 다른 run이 돌고 있으면 그 run 안에 넣는다. 소식은 질문을 닫은 트랜잭션의 plan이 쓰므로 멈춤과 함께 저장되거나 함께 저장되지 않는다. 묻던 run이 아직 도는 동안 닫혔으면(그 run이 세워 두던 단계에서 멈춤이 왔을 때) 그 소식은 run 안에서 `suspended`보다 먼저 나가게 되므로 쓰지 않는다. 대신 그 run을 끝내는 트랜잭션이 run의 닫힌 `subagent` 질문을 소식으로 넘기고(F6), 끝내는 plan이 `RUN_FINISHED` 뒤에 같은 두 이벤트를 쓴다. 그래서 호출마다 한 번씩 닫힌다. 기한이 지나거나 결과가 온 호출은 지금처럼 이어 가는 run이 알린다.

**요청 하나의 응답.** 커서 없는 AG-UI 1.0 요청에 `respond`가 내는 응답(요청별 응답, [Runtime](runtime.md#respond의-입력-접수와-run-예약))은 일을 답까지 따라간다. 따라가는 run이 `succeeded`로 끝났고 서브에이전트만 기다리면 응답은 끝나지 않는다. 그 run의 `SUBAGENT_FINISHED(suspended)`를 내보내지 않고 들고 있다가, 같은 깨움으로 기다려 그 run을 잇는 run이 생기면 그 run의 이벤트로 이어 간다. 이어 가는 run이 들고 있던 자식을 다시 알리는 `SUBAGENT_STARTED`는 뺀다. 그래서 응답(화면에는 run 하나) 안에서 자식마다 한 번 시작하고 한 번 끝나고, `delegate_task`의 `TOOL_CALL_RESULT`와 답이 같은 응답에 이어진다. 위임이 사슬로 이어져도 같게 따라간다.

- 세워 둔 호출이 닫히고 이어 갈 run이 없으면(멈춤, 보관, 끝난 계획) 들고 있던 자식마다 `SUBAGENT_ERROR`(`code` = `CANCELLED`, 멈춤의 글)를 내고 `RUN_FINISHED`(outcome `cancelled`)로 끝난다.
- 그 run이 Client Tool 결과, 승인, 입력도 기다리면 따라가지 않고 바로 끝난다. 들고 있던 `suspended`를 끝 프레임 앞에 낸다. 답을 보내는 다음 요청의 응답이 이어 가는 run을 따라간다.
- 같은 요청을 나중에 다시 읽어도 응답은 그때 끝난 곳에서 끝난다. Client Tool 결과를 기다리며 끝난 run은 그 결과가 이미 왔더라도 이어 가는 run으로 넘어가지 않는다.
- 나중에 기록에서 다시 만드는 응답(같은 요청을 다시 보낼 때)도 같고, 이벤트가 지워져 메시지를 복원하는 응답도 run마다 같은 길로 간다.

**나중에 들어온 화면.** `join`의 따라잡기는 아직 일하는 자식(대화의 `pending`인 `subagent` 질문)을 모두 알린다. 대화에 도는 run이 없으면 따라잡기 run의 스냅숏 뒤에, 자식마다 살아 있는 이벤트와 같은 필드와 표시(`state: "running"`)의 `SUBAGENT_STARTED`와 `SUBAGENT_FINISHED(suspended)`를 넣는다. 호출을 세워 두는 run이 도는 중에 들어오면, 그 run의 되풀이가 이미 나간 `SUBAGENT_STARTED`를 다시 내므로 뒤이어 오는 `SUBAGENT_FINISHED(suspended)`가 맞는다. 그 run이 열어 두지 않은 자식(앞선 run이 세워 둔 것)은 따라잡기 run에 넣는다. 어느 쪽이든 나중에 이어 가는 run의 다시 알림도 맞는 스트림이다.

`delegate_task` 호출 자체는 여느 도구 호출처럼 `TOOL_CALL_START`·`TOOL_CALL_ARGS`·`TOOL_CALL_END`로 나간다. 인계의 `read_back`은 세 이벤트를 내부 이벤트로 되읽는다.

## 앱이 읽는 것

| 호출 | 돌려주는 것 |
| --- | --- |
| `Runtime::subagent_runs(&thread)` | 대화에서 맡긴 일의 목록(`SubagentRun`): tool call, Agent 키, 맡긴 부모 run, 자식의 `RunRef`, 자식 run의 지금 상태(접수 전이면 `None`) |
| `Runtime::run_messages(&run_ref)` | 독립 실행 범위에 저장된 메시지. 자식의 진행을 화면에 보일 때 쓴다. 대화의 run이면 `INVALID_ARGUMENT`, 없는 run이면 `RUN_NOT_FOUND` |
| `Runtime::run_handle(&run_ref)` | 자식 run의 handle |
| `Runtime::thread_activity(&thread)` | 대화가 아직 일하는지(`ThreadActivity`): 도는 run, 지금 시작할 수 있는 줄 선 run, 아직 시도하지 않은 observer, 자식을 기다리는 `delegate_task` 호출(`subagents_pending`). `is_idle()`은 넷 다 아닐 때 참이고, `until_idle`이 스트림을 닫는 기준과 같다 |

`RunObserver`는 자식 run의 끝도 받는다. `FinishedRun::parent()`가 `Some`이면 서브에이전트의 run이다. `snapshot()`은 세워 둔 호출의 질문을 보이지 않는다. 일하는 자식은 `subagent_runs`와 스트림의 `SUBAGENT_*`로 본다.

## 설정

| 설정 | 기본값 | 뜻 |
| --- | --- | --- |
| `subagent_timeout` | 30분 | Subagent에 `timeout`이 없을 때의 기한. 1초에서 24시간 |
| `max_subagents_per_step` | 8 | 한 단계에서 세워 둘 수 있는 `delegate_task` 호출의 수. 1에서 64 |

`RuntimeBuilder`에도 같은 이름의 메서드가 있고, 범위를 벗어나면 `build()`가 `INVALID_ARGUMENT`로 거절한다.

## 저장소

두 저장소(`MemoryStore`, `MysqlStore`)가 같은 규칙을 따른다. 같은 시험으로 두 저장소의 동작을 확인한다. 규칙의 전문은 `Store`의 문서에 있다.

| 규칙 | 내용 |
| --- | --- |
| SP1 | `park_subagents(run, fence, SubagentPark)`: 울타리 안에서 `subagent` 질문, `pending`에서 `awaiting_subagent`로 가는 호출, 이벤트를 한 트랜잭션에 쓴다. 같은 호출의 `subagent` 질문이 이미 있으면 다시 쓰지 않고 호출도 그대로 둔다(응답을 잃고 다시 세울 때). `subagent` 질문을 쓰는 것은 이 메서드뿐이다. `finish_run`과 `post_question`은 거절한다 |
| SP2 | `subagent`가 아니거나, 기다림이 아니거나, tool call이나 기한이 없거나, ID가 호출의 질문 ID가 아닌 질문, 대화가 다른 것으로 쓰는 ID, 대화에 없거나 `pending`이 아닌 호출은 `INVALID_ARGUMENT`이고 아무것도 쓰지 않는다 |
| SP3 | 보관한 대화에서, 또는 멈춤 요청을 받은 run이 세우면 질문과 호출을 `cancelled`로 쓴다(K6나 X1이 닫았을 것처럼). 그 run의 계획도 멈춘다 |
| A11 | `record_input`의 `subagent_results`: 질문을 답한 것으로 닫고 호출을 결과의 상태로 바꾸고 `st-msg-{자식 run ID}`로 도구 메시지를 쓴다. 이 공간의 ID는 이 입력만 쓴다. 질문이 닫혀 있으면 아무것도 쓰지 않고 `ignored_tool_results`에 든다. 마지막 질문이 닫히면 후속 run을 예약한다. 일반 대화의 부모가 아직 실행 중이면 성공 또는 중단(`interrupted`)으로 끝나는 쓰기에서 예약한다(C1) |
| A6, A8 | `awaiting_subagent` 호출에 온 Client Tool 결과는 `TOOL_CALL_NOT_FOUND`, `subagent` 질문의 `Answer`는 `INVALID_ARGUMENT` |
| O3 | `pending`인 `subagent` 질문은 기다리는 질문이다. 자식이 도는 동안 그 Agent의 run은 그 대화에서 하나도 시작하지 않는다. 다른 Agent의 run은 시작한다 |
| X1, X2 | 멈춤은 `subagent` 질문과 `awaiting_subagent` 호출을 `cancelled`로 닫는다. 만료는 둘을 `expired`로 바꾸고, 묻던 run의 마지막 `subagent` 질문이면 이어 갈 run을 고른다 |
| F2, F6 | `finish_run`은 `subagent` 질문을 받지 않는다. 실패나 멈춤으로 끝내는 쓰기는 그 run의 열린 `subagent` 질문과 `awaiting_subagent` 호출을 `cancelled`로 닫는다. 끝내는 plan의 소식에는 그 run의 `cancelled`인 `subagent` 질문(이 끝내기가 닫은 것, SP3가 닫힌 채 쓴 것, run이 도는 동안 멈춤이 닫은 것)이 든다 |
| K5, K6 | 보관하거나 지운 대화는 결과를 받지 않는다(`THREAD_ARCHIVED`, `THREAD_DELETED`). 보관은 세워 둔 호출과 예약된 후속 run을 취소하고 plan으로 알린다 |
| D1, D2 | 자식의 범위는 부모의 범위에 이어 둔다. 부모가 없거나 보관·삭제됐으면 접수하지 않는다. 새 자식은 부모의 해당 질문이 열려 있고 기한이 남은 동안만 접수한다. 부모를 비울 때 자식의 범위를 먼저 닫고 비운다 |
| V4 | `thread_activity().subagents_pending` |
| W1 | `park_subagents`는 울타리를 보는 메서드다 |
| 읽기 | `QuestionQuery::kind`, `QuestionQuery::run`으로 종류와 묻던 run을 고른다 |

MySQL은 `0008_subagents.sql` 한 번으로 `st_tool_calls.status`에 `awaiting_subagent`, `st_questions.kind`에 `subagent`를 더하고, `st_execution_scopes`에 부모 범위를 가리키는 `parent_scope_id`(색인과 외래 키)를 더한다. 이 이전은 중간에 멈췄다가 다시 돌아도 같은 결과가 되게 쓴다. 자식의 끝은 여느 observer 행(`stonetread.subagent`)으로 남는다.

## 다른 설계에서 가져온 것

- **Google ADK 2.x.** 위임을 도구 호출로 두고 자식 run의 ID를 그 호출에서 얻는다. 자식은 기본적으로 인자만 본다. ADK의 `single_turn`처럼 자식이 사람과 대화하지 않고 병렬로 일한다. `transfer_to_agent`식 넘겨주기는 돌아올 지점이 없어 승인과 인계에 맞지 않는다.
- **Codex.** [MultiAgent V2의 `wait_agent`](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/multi_agents_v2/wait.rs#L65-L105)는 입력 알림을 구독해 수신함 변경, 사용자 추가 지시, 시간 만료에 반응한다. StoneTread의 `delegate_task`는 부모의 대기를 질문으로 저장하고, 저장된 자식 완료 알림으로 부모를 이어 간다.
- **AG-UI 1.0.** subagent는 귀속과 수명주기만 정한다. 실행과 저장은 프레임워크의 일이다.
- **자식에게 넘기는 문맥.** Codex의 [전체 문맥 상속](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/agent/history.rs#L55-L94)은 설정과 항목별 보존 여부에 따라 도구 호출과 그 출력도 넘길 수 있다. Google ADK는 다른 Agent의 차례를 이름을 붙인 인용 문맥으로 보인다. StoneTread는 부모가 읽은 대화의 공개 텍스트를 같은 꼴(`[이름] 글`)로 옮기되, 넘길지는 Subagent마다 고르고 사본은 배경 메시지 하나로 준다.

## `delegate_task`의 범위

- 부모 스트림에는 자식의 중간 글과 도구 호출을 싣지 않는다. 최종 답은 부모의 `TOOL_CALL_RESULT`로 전달되므로 사용자에게 보일 수 있다.
- 자식이 사람에게 직접 승인이나 답을 구하는 기능은 제공하지 않는다.
- 비동기 위임, 추가 지시, 동료 간 메시지는 [비동기 협업](collaboration.md)에서 별도로 설정한다.
- 결과를 읽는 run이 시작할 때 `SUBAGENT_FINISHED`와 `TOOL_CALL_RESULT`를 함께 낸다. 그래서 여럿에게 맡기면 가장 늦은 자식이 끝나야 화면이 앞선 자식들의 끝을 안다. 그 전에 알려면 앱이 `Runtime::subagent_runs`를 읽는다. 같은 까닭으로, 결과가 모두 들어온 뒤 이어 가는 run이 시작하기 전에 멈추면 보고 있던 화면에는 그 자식들이 `suspended`로 남는다. 새로 들어오거나 다시 읽는 화면은 스냅숏의 호출 결과를 보고, 일하는 자식이 없다고 안다.
- 앱에서 결과 형식을 검증해야 한다. 자식의 마지막 답은 문자열이며 검증 실패를 자식에게 자동으로 돌려보내지 않는다.
- 위임 깊이는 1이다. 자식 사용량은 자식 run에 따로 기록한다.
