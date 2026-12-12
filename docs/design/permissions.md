# Permission

Permission은 도구 실행과 질문 응답의 정책을 다룬다. 환불을 예로 들면 `gate` 콜백은 금액을 보고 바로 실행할지, 사람에게 승인·입력을 요청할지, 거절할지를 `PermissionDecision`으로 반환한다. `may_answer`는 답할 사람을 검사하고, `Answer`는 실제 응답을 담는다. 이후 호출에도 사용할 승인은 `Grant`로 기록한다. [Rust·Python 사용법](../components/permissions.mdx)

## 한눈에

| 판단 | 적용 시점 | 설정 |
| --- | --- | --- |
| 어떤 도구를 쓸 수 있는가 | Agent를 구성하고 모델 요청을 만들 때 | Agent에 등록한 도구와 Toolset, run에서 활성화한 Skill |
| 어떤 호출을 허용하는가 | 호출 인자를 받은 뒤, 실행하기 전 | Tool 또는 Toolset의 호출 정책과 Runtime의 호출 정책 |
| 누가 어떤 질문에 답하는가 | 승인·입력·재실행 답변을 받을 때 | 기본 소유자 규칙 또는 앱의 `may_answer` |
| 이미 한 동의를 재사용하는가 | 현재 정책이 기억 가능한 승인을 요청할 때 | 정책 함수가 승인 요청에 포함한 키와 저장된 Grant |
| 누가 대화를 보고 실행을 시작·취소하는가 | HTTP 또는 앱 서비스 진입 시 | 앱의 인증과 접근 제어 |

## 설계

### Tool과 Runtime의 호출 정책 조합 {#gate는-셋이고-더-엄한-쪽이-이긴다-q1-q2}

Tool의 호출 정책은 검증한 인자와 `ToolContext`를 읽는다. Toolset의 호출 정책은 선택된 도구의 이름·힌트와 `ToolContext`를 읽는다. Runtime의 호출 정책은 호출 이름·인자·실행 위치·계정·요청자를 받아 앱의 역할이나 DB 상태를 확인할 수 있다. Tool의 기본값은 허용이고 Toolset 도구는 승인 요청이다.

| Tool 또는 Toolset의 결정 | 앱의 결정 | 결과 |
| --- | --- | --- |
| 허용 | 허용 | 실행 |
| 허용 | 승인 또는 입력 필요 | 앱이 만든 질문을 열고 대기 |
| 승인 또는 입력 필요 | 허용 | 도구가 요구한 질문으로 대기 |
| 승인 또는 입력 필요 | 승인 또는 입력 필요 | 두 정책의 문구를 함께 보여 주고 한 번 응답받는다. 입력이 있으면 그 값이 필요하며, 두 입력 스키마가 다르면 호출을 거절한다. 두 승인이 같은 기억 조건을 제시한 경우에만 Grant를 재사용한다. |
| 어느 한쪽에서 거절하거나 정책 확인 실패 | | 호출을 `denied`로 기록하고 모델에 사유 전달 |

Tool에 `approval`과 인자별 호출 정책을 함께 지정하면 거절, 입력, 승인, 허용 순서로 적용한다. `gate`가 Rust의 `PermissionDecision::input(..)` 또는 Python의 `PermissionDecision.input(...)`을 반환하면 사용자가 입력을 보낸다. 그 값은 Tool 본문에서 `cx.input()` 또는 `ctx.input`으로 읽는다. 클라이언트 도구와 내장 도구(`ask_user`, `read_skill`, `read_skill_file`)에 앱의 호출 정책이 승인이나 입력을 요구하면 해당 호출은 거절된다.

### 승인은 저장된 호출 하나에 붙고, 실행 직전에 다시 본다 (Q3)

승인 질문에는 도구 이름, 호출 ID, 모델이 보낸 인자 원문, 요청자가 들어간다. Rust의 `#[arg(default = …)]` 또는 Python의 `@tool(expose_defaults=True)`로 공개한 기본값을 적용하면 자동 승인 문구에 그 값도 표시한다. [기본값과 검증 순서](../components/tools.mdx#tool-arguments) 로컬 도구에 지정한 실행 대상과 외부 Toolset의 계정은 각각 승인 질문의 `account`에 표시한다. 승인 대기가 시작되면 질문을 낸 run은 `Interrupted`로 끝난다. 답이 들어오면 이어지는 run이 저장한 인자로 호출을 실행한다. 모델이 인자를 다시 생성할 필요가 없다.

승인 후 실행하거나 결과가 불명확한 호출을 재시도할 때는 도구와 Skill 연결, 입력 스키마, 실행 대상, 현재 gate를 다시 확인한다. 로컬 도구는 호출 당시와 현재의 `ToolTarget`과 그룹 멤버 정보를 대조한다. 공개명이 같아도 그룹 이름·설명, 멤버명, 지연 로딩 후보 여부 중 하나가 달라지면 기존 호출을 실행하지 않는다. [실행 직전 재검사](runtime.md#실행-직전에-다시-본다)

Python에서 검증한 인자나 당시 승인 문구·기억 조건이 달라진 경우에도 실행을 차단한다. 두 사람이 동시에 답하면 먼저 반영된 답만 유효하다.

### 누가 답할 수 있는가 (Q4)

| 질문 | 기본 응답 권한 |
| --- | --- |
| 승인, 호출 정책이 요청한 입력, 재실행 질문(`gates_call = true`) | 계정 소유자가 있으면 그 소유자. 없으면 호출의 요청자. 둘 다 없으면 기본 규칙으로 답할 수 없다. |
| 일반 질문, 클라이언트에서 발생한 도구 결과(`gates_call = false`) | 앱이 해당 대화에 접근하도록 허용한 사용자 |

앱이 `may_answer(question, answer, by)`를 등록하면 그 함수가 응답 권한을 결정한다. 일회성 승인과 여러 대화에 적용되는 승인을 구분하려면 `answer.remember`를 확인한다. Rust는 비동기 함수를, Python은 `def` 또는 `async def` 함수를 등록할 수 있다. 정책이 거절하거나 실패하면 `ANSWER_NOT_ALLOWED`이고 요청에 함께 들어온 메시지와 답도 기록되지 않는다.

화면의 AG-UI `resume`을 처리하는 `receive`와 직접 호출하는 `answer`가 같은 확인을 거친다. 인증된 사용자가 `receive`로 보내는 클라이언트 도구 결과도 이 정책을 적용한다. 앱이 자체적으로 결과를 제출하는 `submit_tool_results`에는 사용자 인자가 없다.

질문의 만료 시간은 호출 정책의 반환값 또는 질문에 지정하는 `expires_in`으로, 공통 기본값은 Runtime의 `question_timeout`으로 지정한다. 둘 다 생략하면 자동 만료 시한이 없다. 응답 기한이 지난 승인·실행 전 입력·재실행 질문과 대기 호출은 `expired`가 되고 Agent는 만료 사실을 도구 결과로 전달받는다.

### 승인을 기억한다 (Q5)

`gate` 콜백이 `remember` 키를 포함한 승인 요청을 반환하면 사용자는 일회성 승인, 이 실행 범위에서의 승인(`thread`), 모든 범위에서의 승인(`always`) 중 하나를 선택할 수 있다. 거절, 입력, 재실행 질문에는 기억을 적용할 수 없다. 제안이 없는 답에 기억을 붙이면 `REMEMBER_NOT_OFFERED`다.

| 일치 조건 | 예 |
| --- | --- |
| Agent와 키 | `notes` Agent의 `notion.write`. 저장소별로 제한하려면 `github.push:acme/site`처럼 대상도 키에 포함한다. |
| 실행 대상 | 로컬 도구의 `ToolTarget` 키 또는 외부 Toolset의 계정 이름표가 일치해야 한다. 둘 다 없는 호출은 대상이 없는 Grant를 찾는다. |
| 요청자 | 기본은 처음 요청한 사람. 앱이 승인 요청에 `any_requester`를 설정한 경우 여러 요청자에게 적용할 수 있다. |
| 범위 | `thread`는 질문의 실행 범위 하나, `always`는 같은 Agent·키·실행 대상·요청자 조건에 맞는 모든 범위다. |
| 유효 기간 | `remember_expires_in`이 있으면 해당 기간까지만 유효하다. 거둔 Grant는 사용할 수 없다. |

요청자가 없는 run은 질문에 기억 선택지를 싣지 않는다. 이런 호출이 기존 Grant를 쓰려면 Grant가 모든 요청자에게 적용되어야 한다. 현재 호출 정책이 거절하면 Grant 조회로 넘어가지 않는다. 이미 열려 있는 질문은 나중에 같은 조건의 Grant가 생겨도 직접 답해야 한다.

설정 화면에서는 `grants`로 조회하고 `revoke_grant`로 철회한다. 관리자가 `grant`로 사전 승인을 등록할 때도 요청자와 실행 범위를 명시한다. 철회와 호출 시작이 경합하면 Store가 실행 직전까지 Grant의 유효성을 확인한다.

### 어느 계정으로 하는가 (Q6)

로컬 도구는 서비스가 실제로 사용할 계정과 리소스를 고정한 설정에서 `ToolTarget`을 만든다. 예를 들어 `ToolTarget::new("issues", "org-7/repo-42/user-3")?`를 지정하면 승인 질문에 `local:v1:issues:org-7/repo-42/user-3`이 표시된다. 같은 `grant_key`를 쓰더라도 `repo-43`에는 기존 승인을 재사용할 수 없다. 실행 대상 키가 승인자를 정하지는 않는다. [실행 대상 설정과 업그레이드](../components/permissions.mdx#tool-target)

앱은 외부 계정 연결 시 얻은 토큰을 관리한다. Toolset에는 사용자가 식별할 수 있는 `account`와 승인할 `account_owner`를 등록한다. 자격 증명 콜백은 목록을 읽거나 호출을 보낼 때 그 계정의 토큰을 제공한다. 승인 뒤 이름표가 달라지면 실행을 중단하고 `TOOLSET_ACCOUNT_CHANGED`를 기록한다. [McpToolset](../components/mcp.mdx)

### 기록 (Q7)

`requested_by`는 원래 호출의 요청자다. 도구가 실행될 때 `approved_by`는 일회성으로 승인한 사람이나 재사용한 Grant를 만든 사람이다. gate가 즉시 허용한 호출에는 승인자가 없다. 승인 결과를 읽는 UI는 실제로 실행해 반환된 도구 결과의 `metadata.stonetread.allowedBy`와 `approvedBy`를 확인할 수 있다.

### 모델이 듣는 말

| 상황 | 호출 상태와 후속 행동 |
| --- | --- |
| 호출 정책의 거절 | `denied`. 모델이 정책의 거절 사유를 읽는다. |
| 사용자가 이번 실행을 거절 | `rejected`. 거절 사유가 모델에 전달된다. |
| 외부 서비스의 처리 여부를 알 수 없음 | `unknown`. 멱등성을 선언한 호출은 현재 권한이 유효하면 최대 한 번 자동 재실행한다. 그 외에 사람이나 Grant가 승인한 호출은 `retry` 질문으로 확인하고, 호출 정책이 즉시 허용한 호출은 불명확한 결과를 모델에 전달한다. |

재실행 질문에는 기존 Grant로 답할 수 없다. 사용자가 재실행을 거절하면 원래 호출 결과는 `unknown`으로 남는다. 재실행 뒤에도 결과를 모르면 다시 묻지 않는다. [Tool 재실행 예제](../examples/tools.md#결과를-모를-때)

## 권한 판단 예시 {#네-가지-경우}

민수가 지영의 계정으로 Notion 페이지 작성을 요청했다. 현재 `gate` 콜백이 승인을 요청하면 기본 규칙상 지영이 답한다. 이어지는 호출에서 `requested_by`는 민수이고 `approved_by`는 지영이다. 그동안 계정이 바뀌었거나 앱의 호출 정책이 민수의 프로젝트 접근을 거절하면 요청을 보내지 않는다. 다른 워커가 실행을 맡아도 같은 호출과 질문을 Store에서 복구한다.

## 앱의 접근 제어 {#앱의-몫과-넣지-않는-것-q8}

로그인, 대화 조회·구독, 실행 시작·취소, Grant 관리와 외부 계정 연결의 접근 권한은 앱 진입점에서 확인한다. 응답 처리기는 인증된 사용자를 `by`에 전달한다. 취소 처리기는 대상 run에 대한 권한을 확인한 뒤 Rust의 `runtime.cancel(&run_ref)` 또는 Python의 `await runtime.cancel(run)`을 호출한다.

## API

대화 전체에서 질문을 찾으려면 Rust의 `Runtime::answer(&ThreadId, answers, &Author)` 또는 Python의 `await runtime.answer(thread, answers, by=user)`를 쓴다. 특정 run에서 나온 질문과 독립 실행의 질문에는 Rust의 `answer_run(&RunRef, ...)` 또는 Python의 `answer(run_handle_or_ref, ...)`가 맞는다. 반환된 핸들은 첫 번째 답을 이어서 처리할 run을 가리킨다. [Permission](../components/permissions.mdx)

## 저장 기록

`st_tool_calls`는 허용 경로(`allowed_by`), 실행 대상(`account`), 적용한 승인(`grant_id`)과 호출 상태를 기록한다. `st_questions`에는 답한 사람과 시각, 선택값이 남는다. `st_grants`에서 Grant의 생성·만료·철회 정보를 읽는다. [Store](storage.md)

수동 Rust 도구와 Toolset 도구의 인자는 호출 정책과 도구 실행 전에 JSON Schema로 검사한다. 질문의 response schema는 답을 제출할 때 검증한다. 스키마 안의 참조는 사용할 수 있고, 네트워크와 로컬 파일을 읽어야 하는 외부 참조는 거절된다. 질문의 choices는 화면에서 선택할 수 있는 제안이며, 선택값을 강제하려면 응답 스키마의 enum을 지정한다.

실행 결과가 불명확해 재승인을 받은 경우에도 입력은 최초 입력 질문에 사람이 제출한 값을 사용한다. 재실행 승인자는 재실행 질문에 답한 사람이다. 기본 승인 문구가 200자를 넘으면 마지막에 생략을 표시하고 전체 저장 인자는 해당 질문의 arguments에서 확인한다.
