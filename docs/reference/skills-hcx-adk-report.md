# 스킬 분석 보고서: hcx-adk (원문)

이전 시도인 hcx-adk가 스킬을 어떻게 다뤘는지를 소스에서 읽은 보고서의 원문이다. 영어이고 고치지 않고 그대로 둔다. hcx-adk는 공개되지 않은 저장소다. 세 곳을 비교한 결과와 StoneTread의 제안에 반영한 것은
[스킬과 toolset](../design/skills-and-toolsets.md#세-곳은-스킬을-어떻게-했나)에 있다.

보고서의 원래 제목: Skills in hcx-adk: design and runtime behaviour

Source: `<analysis workspace>/refs/hcx-adk` (below, paths are relative to this root). Read-only; nothing was built or run. Line numbers are from the checked-out HEAD (`d0e0142`) unless a commit is named. Deleted design docs are quoted from git history with the command to reproduce. Korean quotes are followed by a short English gloss.

## Summary

- A skill is four strings: name, description, body, digest. It is attached to an agent in code and nowhere else.
- Skills are preload-only. Before the first model call, the runtime activates every skill on the agent, one at a time, and from then on appends each full body to the system text on every model step.
- The description is never sent to the model. There is no catalog, no on-demand read, no bundled-file access and no script execution.
- Activating a skill is a stored per-run "operation" that passes host authorization (`SkillUse`) and the user permission policy (`PermissionKind::Skill`). Any refusal fails the run before the model is called.
- Skill content is pinned through the whole-agent fingerprint, not through a per-skill check. Changing one skill body interrupts every waiting run of that agent and voids that agent's remembered grants.

---

## 1. What a skill is

### The type

`crates/core/src/agent.rs:22-28`:

```rust
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub digest: String,
}
```

All four fields are public. There are two public names for it:

- `hcx_adk_core::Skill`, re-exported by the facade as `SkillDefinition` (`crates/hcx-adk/src/lib.rs:12-13`).
- `hcx_adk::Skill`, a facade newtype that adds the file loader and derefs to the core type (`crates/hcx-adk/src/skills.rs:7`, `:71-81`).

### Validation in `from_parts`

`crates/core/src/agent.rs:30-51`:

```rust
let (name, description, body) = (name.into(), description.into(), body.into());
if name.trim().is_empty() || body.trim().is_empty() {
    return Err(Error::Configuration("Skill name/body must not be empty".into()));
}
if body.len() > 256 * 1024 {
    return Err(Error::Configuration("Skill body exceeds 256 KiB".into()));
}
let digest = fingerprint(&json!({"name":name,"description":description,"body":body}));
```

What it checks: name not blank, body not blank, body at most 256 KiB.

What it does not check (not in the code):

- No rule on the name's characters or length, and no check that the name matches the directory name.
- No check on the description at all in the core constructor. Only the file loader rejects a blank description (`crates/hcx-adk/src/skills.rs:50-52`).
- No limit on description length.

### The digest

`fingerprint` is SHA-256, hex-encoded, over the JSON value with object keys sorted (`crates/core/src/lib.rs:37-62`). For a skill the input is `{"name", "description", "body"}` (`agent.rs:44`).

Where the digest is used:

| Use | Location |
|---|---|
| Stored in the agent snapshot, so it is part of the agent fingerprint | `agent.rs:81`, `:112`, `:121-123` |
| Sent as the arguments of the activation operation: `arguments: json!({"digest":skill.digest})` | `crates/agent-runtime/src/engine.rs:2776` |
| Through those arguments, shown in the permission prompt and kept in the operation record | `crates/agent-runtime/src/engine/permissions.rs:558-565`; `engine.rs:3497-3512` |

Where it is not used: nothing in the runtime compares a skill's digest with a stored value, and nothing recomputes it. A search for `digest` in `engine.rs` finds only line 2776 for skills. The compatibility check the docs describe is done on the whole-agent fingerprint (section 4).

### Validation in `AgentBuilder::build`

`agent.rs:250-258` is the entire skill check:

```rust
names.clear();
for skill in &a.skills {
    if !names.insert(skill.name.clone()) {
        return Err(Error::Configuration(format!("Duplicate skill: {}", skill.name)));
    }
}
```

Only duplicate names are rejected. `Runtime` start re-runs the same check through `agent.validate()` (`engine.rs:390`; `agent.rs:87-89`). Because `Skill` fields and `Agent.skills` are public, a skill built as a struct literal with a blank body, an oversized body or a wrong digest passes both.

### What the file loader adds

`crates/hcx-adk/src/skills.rs:9-58` (`Skill::from_directory`):

- Rejects a symlinked package directory (`:12-16`) and a symlinked or non-regular `SKILL.md` (`:19-24`).
- Checks the canonical path stays inside the package root (`:25-27`).
- Caps the file at 256 KiB, reading with `take(MAX_BYTES + 1)` (`:10`, `:28-34`).
- Normalises `\r\n` to `\n` (`:35`).
- Requires the file to start with `---\n` and the frontmatter to close with `\n---\n` (`:36-41`).
- Parses only `name` and `description` (`:42-49`). The struct has no `deny_unknown_fields`, so other frontmatter keys are silently ignored.

---

## 2. How skills reach the model

### The exact assembly

`crates/agent-runtime/src/engine.rs:3129-3147`, inside the model step of `run_loop`:

```rust
let mut system = agent.system_prompt.clone();
for skill in agent
    .skills
    .iter()
    .filter(|s| run.active_skills.contains(&s.name))
{
    system.push_str(&format!("\n\nSkill {}:\n{}", skill.name, skill.body));
}
system.push_str(&format!(
    "\n\nApplication-provided execution context (data, not authorization):\n{}",
    run.input.context
));
system.push_str("\n\nTool execution permission is checked by the runtime. ...");
```

So the body goes into `ModelRequest.system`, not into a message. The order is:

1. The agent's `system_prompt`.
2. Each active skill, in registration order, as `\n\nSkill <name>:\n<body>`.
3. The application context JSON.
4. A fixed runtime paragraph about permissions, then any unavailable connectors (`:3141-3147`).
5. If context management is on, two more fixed paragraphs appended later (`crates/agent-runtime/src/engine/context.rs:568-571`).

Both HTTP adapters turn `system` into one `{"role":"system"}` message (`crates/hcx-adk/src/models/openai_compatible.rs:258`; `hcx.rs:126`).

Things to note:

- The wrapper is only the line `Skill <name>:`. There is no closing delimiter and no framing text.
- The description is not sent. No code reads `skill.description` at run time.
- The system text is rebuilt on every loop iteration, so every body is sent on every model step.
- The filter on `active_skills` rarely excludes anything: the loop cannot reach the model step until every registered skill is active (`engine.rs:2762-2791` runs first), and a failed activation fails the run.

### Counting against the context budget

With a `ContextConfig`:

- The whole request is measured, system text included: `model.measure_input(&request)` (`context.rs:592`). The docs say the same: "입력 예산은 메시지 본문만이 아니라 system 지침·Skill·Tool schema … 를 포함한 **최종 ModelRequest 전체**에 적용합니다" (`docs/content/context-management.md:233-234`; the budget applies to the whole final request including Skill text).
- The default estimate is `bytes / 3 + 16` tokens (`crates/core/src/context.rs:424-432`).
- Skill text cannot be compacted or dropped. Compaction and history dropping only replace `request.messages` (`context.rs:591`, `:603`, `:618`, `:647`).
- If the request is still over the limit, the step fails: `Error::ContextBudget("Protected Context exceeds the effective input budget")` (`context.rs:651-655`).
- The report stores one `system_estimate` figure for the whole system text (`context.rs:665-669`, `:708-711`). Skills are not itemised.

Without a `ContextConfig`, nothing is measured: the request is returned unchanged (`context.rs:538-540`).

The only size limits are 256 KiB per body (`agent.rs:41`). There is no limit on the number of skills or their total size.

The compaction summariser uses its own fixed system text and does not receive skills (`crates/agent-runtime/src/engine/context/summaries.rs:65-69`).

---

## 3. Bundled files and scripts

Confirmed: nothing beyond `SKILL.md` is read, and nothing is run.

- The loader opens exactly one path, `root.join("SKILL.md")` (`skills.rs:18`, `:28-31`). There is no directory walk.
- Executing a skill operation returns a constant: `OperationKind::Skill { name } => Ok(json!({"activated":name}))` (`engine.rs:2647`).
- The runtime exposes no skill tool to the model. The only runtime-provided tools are `history_search` and `history_read` (`engine.rs:3196-3206`; `crates/core/src/context.rs:498-502`).
- `OperationKind` has five variants: `Skill`, `Discover`, `Local`, `History`, `Remote` (`crates/agent-runtime/src/types.rs:418-439`). None reads a skill resource.
- Both sample packages contain only `SKILL.md` (`examples/sample-platform-app/skills/issue-briefing/`, `issue-review/`).

What the current docs say:

- `docs/content/skills.mdx:129-131`: "패키지 안의 `references/`·`assets/`를 자동 읽거나 스크립트를 실행하지 않습니다. 동적 Skill 검색·lazy load·resource 읽기는 후속 설계이며 현재 호출할 수 있는 API로 사용하지 않습니다." (References and assets are not read, scripts are not run; dynamic search, lazy load and resource reading are a later design.)
- `docs/content/tools-skills.md:85-86`: "`references/`, `assets/`, `scripts/`를 순회해 읽거나 모델용 resource API를 자동으로 등록하지 않습니다."
- `docs/content/limitations.md:20`: "Skills | 등록한 지침 preload. lazy discovery·resource/script 실행 없음".

What was planned is in section 8.

---

## 4. State and lifecycle

### The types involved

| Name | What it is | Location |
|---|---|---|
| `OperationKind::Skill { name }` | The activation operation | `types.rs:421-423` |
| `StoredRun.active_skills: BTreeSet<String>` | Names activated in this run | `types.rs:284` |
| `AuthorizationAction::SkillUse` | The host authorization action | `crates/core/src/authorization.rs:18` |
| `PermissionKind::Skill` | The user-permission category | `crates/core/src/permissions.rs:17` |

There is no type called `SkillUse` other than the authorization action. `skill-use` is the ID prefix of the operation (`engine.rs:2770`).

### One activation, step by step

Each pass of `run_loop` does one thing, so a skill takes three passes.

1. **Prepare.** If no operation is pending, pick the first registered skill not yet in `active_skills` and store an operation (`engine.rs:2762-2791`; `prepare` at `:2437-2450`). The target is `Self::target(&run, PermissionKind::Skill, &skill.name, 1, None)`; the contract revision is the constant `1`.
2. **Gate.** On the next pass, `gate` decides Wait, Retry, Reject or Execute (`engine/permissions.rs:461-616`; section 6).
3. **Execute and complete.** Execution returns `{"activated": name}`. `complete_operation` appends an `OperationRecord` to the run history, inserts the name into `active_skills`, clears the operation and sets the run to `Running` (`engine.rs:3497-3512`, `:3524-3528`, `:3586-3587`).

That is three store transactions per skill per run (prepare; the claim inside `gate` at `permissions.rs:506-520`; completion), all before the first model call.

`active_skills` starts empty on every submit (`engine.rs:1827`). Every run in a thread activates every skill again.

### What is stored

- The run row holds the full agent snapshot, `definition: AgentSnapshot` (`types.rs:274`), which includes every skill's body and digest. When the row is encoded, only `operation` and `history` are stripped out (`crates/agent-runtime/src/persistence.rs:374-376`). Each run therefore carries its own copy of every skill body.
- `active_skills` holds names only.
- One operation record per activation: arguments `{"digest": …}`, result `{"activated": …}`, any error code, the grant ID and the permission basis.
- Audit entries on the run: `PermissionRequested` (`permissions.rs:598-601`), `PermissionResolved` (`:109-110`), `OperationDispatched` (`:517`).

### What is visible from outside

- `RunSnapshot` has no skills field. Its `tool_results` deliberately exclude activations; the comment reads "Skill 활성화와 Connector 발견, 브라우저 동작은 서버 Tool 성공이 아니다" (`types.rs:360-361`; skill activation is not a server tool success).
- While pending, the operation shows in `active_operation` (`types.rs:412-417`) and the prompt in `pending_permissions`.
- No `Observation` event is emitted for an activation. `complete_operation` emits `ToolResult` only for local, remote and history operations (`engine.rs:3611-3632`). The only events are `hcx.permission.requested` / `hcx.permission.resolved` when a prompt is involved (`permissions.rs:124-130`, `:608-614`; `engine.rs:3608`).
- Tracing: a span `hcx.operation.execute` named `hcx.execute_operation <skill>` (`engine.rs:2619-2626`).

### Resume, recovery and changed skills

The check is on the agent fingerprint, which covers the system prompt, every tool definition, every skill and every connector (`agent.rs:104-123`).

- **On every loop pass**: `if agent.fingerprint() != run.fingerprint { return Err(Error::Configuration("Agent definition changed".into())); }` (`engine.rs:2550-2553`). The run fails.
- **On submit**: an `Agent` that differs from the registered one is refused (`engine.rs:1749-1754`).
- **On process start, for each loaded run**: if a registered agent has the same ID and the same `revision` but a different fingerprint, `start()` itself fails with "Existing Agent revision has a different definition; increment revision" (`engine.rs:555-561`). Row stores load only non-terminal and unsettled runs at start (`persistence.rs:888-894`); snapshot stores load all.
- **On process start, for each non-terminal run**: it is kept only if it sits at a restorable boundary and the build ID, model identity, agent fingerprint, context fingerprint and permission manifests all match; otherwise it becomes `Interrupted` (`engine.rs:574-600`).
- **Restorable boundary** means waiting for a permission answer, or approved and not yet dispatched (`engine.rs:71-82`). A run that stopped mid-activation outside those states is `Interrupted`.

So a run waiting on a skill prompt survives a restart only if nothing in the agent changed. The docs put it as: "바뀐 Skill로 대기 중인 Run을 조용히 재개하지 않습니다" (`skills.mdx:123-124`; a waiting run is not silently resumed with a changed skill) and "Skill이 바뀌면 Agent 정의의 fingerprint도 바뀌므로…" (`tools-skills.md:97-98`).

A pending prompt also expires: default `request_timeout` is 900 s (`crates/core/src/permissions.rs:96`), after which the run fails with `PERMISSION_EXPIRED` (`engine/permissions.rs:357-398`).

### Context compaction

- Skill bodies live in the system text, which compaction never touches (section 2).
- Activation records are not context sources. Sources are taken only from operations with a model tool-call ID (`context.rs:321`), and skill operations have `model_tool_call_id: None` (`engine.rs:2771`). They are never summarised or searchable.

---

## 5. Scoping and attachment

Per agent only.

- Skills are a field of `Agent` (`agent.rs:61`), added with `.skill(...)` (`agent.rs:150-153`).
- `RunInput` has no skills field (`types.rs:27-52`).
- Agents are registered only on the builder (`engine.rs:262-265`, `:388-400`). `Runtime::agent` and `Runtime::agents` are read-only (`engine.rs:840-849`). There is no function that adds or removes a skill or an agent after start.
- `submit` rejects an agent whose definition differs from the registered one (`engine.rs:1749-1754`), so a per-request variant cannot be passed in.
- The docs: "현재 Agent에는 `skills` 목록이 있으며 별도의 동적 탐색·선택·로드 목록은 없습니다" (`tools-skills.md:100`).

Two things come close but are not selection:

- A host can register several agents and route each request to one. The sample registers two agents, each with its own skill (`examples/sample-platform-app/src/main.rs:104`, `:111`, `:124`, `:127`), and picks one per request with `app.runtime.agent(&target.agent_id)?` (`:407`).
- A host can deny `SkillUse` for a principal, or a user can deny the prompt. Either fails the run; it does not run the agent without that skill (`engine.rs:3636-3638`).

There is no per-user, per-thread or per-run attachment in the code.

---

## 6. Permissions and security

### The gate for one activation

`engine/permissions.rs:461-616`, in order:

1. A stored user choice of Deny rejects (`:472-474`).
2. Host authorization: `authorize_operation` sends `AuthorizationAction::SkillUse` with `tool_name` set to the skill name and the digest as arguments (`:420-460`). The default `AuthorizationPolicy` is `deny_all` (`crates/core/src/authorization.rs:107-111`).
3. Policy mode: `mode_for` looks for an exact rule for (kind, agent, name), then `skill_mode`, then `default_mode` (`crates/core/src/permissions.rs:116-128`). `Deny` rejects (`engine/permissions.rs:485-489`).
4. `Allow`, a one-time approval or a matching stored grant leads to Execute (`:495-542`; `match_permission_basis` at `:619-664`).
5. Otherwise a `PermissionPrompt` is stored and the run becomes `WaitingForPermission` (`:551-616`). The message is `format!("Allow {} for this resource?", op.target.name)` (`:566`). The prompt's arguments are just `{"digest": …}`; it carries no description or body.

The default policy asks. `PermissionPolicy::default()` has `default_mode: Ask` and `skill_mode: None` (`crates/core/src/permissions.rs:80-99`). An agent with N skills under the default policy produces N prompts in sequence, because a run has one operation at a time. Every example in the repo turns this off with `.skills(PermissionMode::Allow)` (`examples/sample-platform-app/src/policy.rs:30`, `:49`; `docs/content/skills.mdx:115-119`).

Configuration surface: `.skills(mode)` for the kind and `.skill(agent, name, mode)` for one skill (`crates/core/src/permissions.rs:170-173`, `:192-199`). A rule naming a skill that is not registered on that agent is rejected at start and on `set_permission_policy` (`engine.rs:88-119`, line 106).

### Choices, grants and lifetimes

| Choice | Effect for a skill | Location |
|---|---|---|
| `AllowOnce` | This activation in this run | `engine/permissions.rs:633-635` |
| `AllowSession` | A grant scoped to this user and thread (`GrantScope::Thread` with a generation counter) | `:111-119` |
| `AllowAlways` | A grant for this user across threads (`GrantScope::Always`) | `:111-119` |
| `Deny` | The run fails | below |

Grants can be listed, revoked, and ended per thread (`:135-236`).

A grant matches only when the stored target equals the current target exactly (`crates/core/src/permissions.rs:325-344`). The target contains the agent ID, the host's binding ID, the skill name, the contract revision, the host's `resource_scope`, and `definition_digest = fingerprint({"agent": run.fingerprint, "model": run.model_identity})` (`engine/permissions.rs:400-419`). Consequences:

- A remembered skill grant stops matching when anything in the agent definition or the model configuration changes.
- The same `target` function builds targets for local read tools (`engine.rs:2869-2875`), so editing one skill body also voids that agent's remembered tool grants.

Permission groups do not apply to skills. The skill operation is created with `consent: None` (`engine.rs:2785`), and `bind_operation` is called only for model tool calls (`engine.rs:3057`, `:3090`).

### What a denial does

All three refusal paths (user Deny, policy Deny, host authorization) end the same way. `gate` returns `Reject`; `complete_operation` records the failed operation once and then returns `Err(Error::Execution("Required Skill use was denied".into()))` (`engine.rs:3636-3638`). The worker marks the run `Failed` with code `EXECUTION_ERROR` and the public message "The operation could not be completed" (`crates/core/src/error.rs:73`, `:96`). The model is never called.

This differs from tools on purpose. From the initial design (`git show 'f19722b:docs/content/permission-policy.md'`, lines 217-218): "거절한 Tool/원격 호출은 안전한 실패 결과로 모델에 전달해 … 필수 Skill 거절은 실행 실패로 처리합니다." (A denied tool call is returned to the model as a safe failure; a denied required skill fails the run.)

### Why reading instructions needs permission: what the author recorded

- The requirement came from the user. `git show '40da1c2^:docs/content/design-review.md'`, lines 35-38: "사용자가 권한 policy의 의도를 명확히 했습니다: 앱 ACL만의 Allow/Deny가 아니라 Tool·Skill·Connector에 대한 Ask/Allow/Deny, 한 번·현재 Thread·항상 허용과 종류별 질문 생략입니다." (The user clarified that the policy means Ask/Allow/Deny over Tool, Skill and Connector, with once / this thread / always, and per-kind skipping.)
- The boundary is use, not loading. `f19722b:docs/content/permission-policy.md`, lines 161-163: "Skill loader가 서버의 로컬 패키지를 검증하는 것과 사용자 Run의 모델 문맥에 Skill을 넣는 것을 구분합니다. Ask는 후자의 사용 경계에서 적용합니다. … 거절한 필수 지침을 조용히 빼고 실행하지 않습니다." (Validating the package on the server is distinct from putting the skill into a user's run; Ask applies to the latter; a refused required instruction is not silently dropped.)
- The same file, line 143, defines the category: "Skill | 본문을 이번 Run의 모델 문맥에 활성화하기 전 | 이번 Run에서의 해당 Skill 활성화 하나; 매 모델 단계마다 재질문하지 않음". (Boundary: before the body is activated in this run's model context. Once means one activation in this run, not a prompt per model step.)
- The authorization action is described as a resource right: "SkillUse | 등록 Skill을 해당 Run 문맥에 활성화할 자원 권한" (`git show '40da1c2^:docs/content/implementation-v1.md'`, line 277).

Not in the docs: I found no threat model for it. Nothing says the skill text is confidential, or names a risk that the prompt mitigates. The recorded reasoning is the uniform three-kind requirement plus the load-versus-use distinction.

One related defect note, DF-020 (`40da1c2^:docs/content/implementation-feedback.md`, line 39): a review worried that denying a required skill could re-prompt forever; the existing failure path already prevented it, and four regression tests were added.

### Other security-relevant statements

- Skill text grants nothing. "Skill 지침으로 capability나 사용자 데이터 접근 권한을 넓힐 수 없습니다" (`skills.mdx:122`); "Skill 본문이나 Tool 결과는 새로운 capability·계정 접근권·Tool 구현을 만들지 않습니다" (`tools-skills.md:27-28`). In code this holds because tools are registered separately and a skill has no executable part.
- The sample skill repeats it to the model: "이 지침은 도구·연결 사용 권한을 부여하지 않는다" (`examples/sample-platform-app/skills/issue-briefing/SKILL.md:14`).
- The body is not sanitised or delimited. It is treated as trusted host content.

---

## 7. Developer API: the smallest real example

In code, `crates/hcx-adk/tests/public_api.rs:5-9`:

```rust
let agent = Agent::builder("reader")
    .model("chat")
    .skill(Skill::from_parts("guide", "A guide", "Use verified results.").unwrap())
    .build()
    .unwrap();
```

From a file, `examples/sample-platform-app/src/main.rs:127` with `examples/sample-platform-app/skills/issue-review/SKILL.md`:

```rust
.skill(Skill::from_directory(root.join("skills/issue-review"))?)
```

```markdown
---
name: issue-review
description: 명시한 이슈 한 건의 상태와 확인할 항목을 정리하는 읽기 지침.
---

# Issue Review

- 사용자가 지정한 이슈 ID를 `get_issue`로 조회한다. ...
```

The policy line that makes it usable without prompts, `examples/sample-platform-app/src/policy.rs:30`:

```rust
.skills(PermissionMode::Allow)
```

A complete runtime wiring with one skill is in `crates/agent-runtime/tests/skill_permissions.rs:79-102`.

---

## 8. Maturity and gaps

### What the tests cover

| File | Tests | Covers |
|---|---|---|
| `crates/agent-runtime/tests/skill_permissions.rs:168-244` | 4 | Ask then Deny fails once with no model call; policy Deny fails with no prompt; host authorization denial is not bypassed by Allow; Allow activates once and the body appears once in `system` |
| `crates/hcx-adk/tests/storage_skills.rs:160-191` | 2 | Loader parses frontmatter, digest changes with content, non-skill file rejected; symlinked `SKILL.md` rejected |
| `crates/hcx-adk/tests/public_api.rs:3-19` | 1 | The types can be named through the facade |
| `crates/agent-runtime/tests/independent_contracts.rs:1877-1881`, `:1979-2040` | 2 (shared) | A rule for an unknown skill is rejected; a rule for a registered skill is accepted |

Not covered by any test I could find: an agent with more than one skill; `AllowSession` or `AllowAlways` for a skill; restart while a skill prompt is pending; a changed skill body interrupting a run; a budget failure caused by skill size; the order of skills in the system text.

### Limits the docs state

- `limitations.md:20`: preload only; no lazy discovery; no resource or script execution.
- `skills.mdx:126-131`: only the body is provided, before execution; `Skill::preload()` was removed.
- `tools-skills.md:100`, `:129`: no dynamic list; no catalog search, resource/script execution or dynamic tool exposure.
- `core-model.md:61`: "lazy Skill catalog는 공개 API에 없습니다."
- `runtime.md:74-75`: "모델이 목록에서 선택해 읽는 동적 로드 경로는 없습니다." (There is no path where the model picks from a list and reads.)
- `context-management.md:319`: skill lazy loading is out of scope.

History: the facade once had `pub fn preload(self) -> Self { self }` (`git show 'f19722b:crates/hcx-adk/src/skills.rs'`, lines 70-72). It was removed as a misleading no-op (DF-041, `implementation-feedback.md` line 61).

### The open question on dynamic skill selection

`git show '40da1c2^:docs/content/decisions.md'`:

- Line 41, under "Current Proposals": "Dynamic Skill | 필요한 Skill의 선택적 탐색/활성화와 manifest resource 읽기 | 등록 기능 검증·내용 고정·Run 수명·permission과의 분리". (Proposal: selective discovery/activation and reading manifest resources. Remaining work: verifying registered capabilities, pinning content, run lifetime, separation from permission.)
- Line 61, under "Open Questions": "동적 Skill 선택/활성화와 필요한 Tool/capability 검증을 어떤 간단한 사용법으로 표현할 것인가?" (How to express dynamic skill selection/activation, and verification of the tools and capabilities it needs, in a simple usage?)

`git show '40da1c2^:docs/content/future-roadmap.md'`, line 23: "Lazy Skill and resources | `Skill`은 고정한 지침 본문을 preload. metadata 탐색·load/read·스크립트 실행 없음 | 선택·권한·내용/version snapshot·Run 활성 수명을 어떻게 검증할 것인가".

### The option that was written down

The only concrete design is in the first version of `tools-skills.md`. It was dropped from the docs in commit `9fe5a16`; read it with `git show 'f19722b:docs/content/tools-skills.md'`.

- **Package layout** (lines 81-95): `SKILL.md`, `references/`, `assets/`. "스크립트가 포함돼도 파일 존재만으로 실행 권한이 생기지 않습니다." (A script being present grants no right to run it.) Script execution and dynamic tool exposure are "별도 확장".
- **Two lists on the agent** (lines 102-122):
  ```yaml
  agent:
    tools: [sales.query]
    preloaded_skills: [writing-style]
    lazy_skills: [sales-report, source-review]
  ```
  Preload stays even after lazy exists: "Agent 역할·필수 제약과 항상 적용할 지침을 모델의 선택에만 맡기지 않습니다" (line 111; role, mandatory constraints and always-on instructions are not left to the model's choice).
- **Catalog first** (lines 125-126): "모델은 호스트가 허용한 catalog에서만 Skill을 선택합니다. 초기에는 이름·설명만 제공하고 본문과 자료를 필요할 때 읽는 방식으로 문맥 크기를 조절할 수 있습니다."
- **Three proposed operations** (lines 128-132): `skills.list` (name, description, exact version reference), `skills.load` (activate in this run), `skills.read_resource` (a permitted reference file of an active skill).
- **Activation and recovery** (lines 147-160): the loaded instruction is stored as run state with package identity, version, digest and a snapshot; the load receipt and the active state commit together; reloading does not duplicate; a package update does not change a running run; "새 Run의 동적 활성 목록은 기본적으로 비어 있으며, 다른 Run이나 자식 실행에 자동 복사하지 않습니다"; a missing resource is never replaced by another version or a similar skill.
- **Step boundary** (lines 162-166): a load takes effect from the next model step; an already prepared model input is left alone.
- **References** (lines 173-174): Google ADK Skills and Toolsets are named for comparison.

The initial `runtime.md` describes the same intent (`git show 'f19722b:docs/content/runtime.md'`, lines 53-57): lazy skills' metadata plus preloaded skills' bodies in the first model call, and "xx를 로드한 다음 모델 단계부터 그 본문도 적용합니다."

No other options were recorded. None of this was implemented.

---

## 9. For StoneTread

Your draft (catalog in the instructions, body read on demand through a built-in tool, bundled files readable, scripts not executed) matches what this author planned and never built. The implemented preload path is mostly a list of costs to avoid.

### Take

| What | Why |
|---|---|
| The loader's file checks: no symlinked directory or file, regular file only, read with a hard cap, canonical path inside the package root (`skills.rs:12-34`) | You will read `references/` and `assets/` too. Apply the same containment and size checks to every bundled file read, not only to `SKILL.md`. |
| A per-skill content digest over name, description and body (`agent.rs:44`) | Record it in the run when a body is read, so a transcript says which version the model saw. |
| "Skill text grants nothing": tools and capabilities are registered separately (`tools-skills.md:26-28`) | It keeps a skill that names a tool from implying the tool exists or is allowed. |
| Reject configuration that names an unknown skill at startup (`engine.rs:88-119`) | The author's reason: "잘못 적은 Deny가 조용히 무시되지 않습니다" (`permission-policy.md:36`; a mistyped Deny is not silently ignored). |
| Measure the whole request, catalog included, and report a component estimate (`context.rs:592`, `:665-669`) | The catalog is a fixed cost on every step; make it visible, and itemise skills, which hcx does not. |
| From the unbuilt design: per-run active list that starts empty and is not inherited; a load applies from the next model step; never substitute another version; a script file being present does not make it runnable | These are the lifecycle rules your read-on-demand tool needs, already thought through by the same author. |
| Keep an explicit always-on option beside lazy skills (`f19722b` `tools-skills.md:109-111`) | Mandatory instructions should not depend on the model choosing to read them. |
| The built-in tool precedent, `history_read`: runtime-owned definition, paginated (`offset_chars`, `limit_chars` capped at 64000), a per-run call quota, a name-collision check against agent tools at start (`crates/core/src/context.rs:498-502`; `engine.rs:425-430`) | Your skill-read tool is the same kind of thing: bounded output, pagination for large bodies, and a clear error if an agent tool has the same name. |
| Keep skill reads out of "business tool succeeded" logic (`types.rs:360-361`) | A skill read is not evidence that work was done. |

### Avoid

| What hcx-adk does | Why to avoid it |
|---|---|
| Appends every full body to the system text on every model step (`engine.rs:3129-3136`) | Cost grows with skill count times size per step, the text cannot be compacted, and an oversized set fails the run (`context.rs:651-655`). |
| Asks the user before each skill is used, by default (`permissions.rs:80-99`); one prompt per skill per run | No recorded threat model justifies it, and every example disables it. Reading host-registered instructions should be allowed by default; keep prompts for actions with effects. |
| Fails the whole run when a skill is refused (`engine.rs:3636-3638`) | That only makes sense for mandatory preload. For on-demand reads, return an error to the model, as hcx does for tools. |
| Pins skill content through the whole-agent fingerprint (`engine.rs:2550-2553`, `:555-561`; `permissions.rs:415-417`) | Editing one `SKILL.md` interrupts every waiting run of the agent, can block startup until the revision is bumped, and voids remembered grants for the agent's tools as well. Version skills individually. |
| Copies every skill body into every run row (`types.rs:274`; `persistence.rs:374-376`) | Up to 256 KiB per skill per run. Store name and digest in the run; keep bodies once. |
| Accepts any non-blank name, ignores unknown frontmatter keys, does not compare the name with the directory (`agent.rs:36`; `skills.rs:42-49`) | You are adopting the Agent Skills format; enforce its name and description rules at load so packages stay portable, and decide explicitly what happens to unknown keys. |
| Requires a description but never shows it to the model | In your design the description is the catalog entry. Validate that it is present and bounded. |
| Public fields with validation only in the constructor (`agent.rs:22-28`, `:250-258`) | A struct literal bypasses the size and digest checks. Keep fields private or re-validate at registration. |
| Wraps a body as `Skill <name>:\n<body>` with no end marker (`engine.rs:3135`) | The body runs straight into the runtime's own text. Delimit skill content clearly, in the catalog and in read results. |
| Shows nothing about active skills in the run snapshot or event stream | With a built-in read tool you get this for free as an ordinary tool-call event; keep it visible to the UI. |
| Skills attach to an agent only, with no runtime registration | If StoneTread needs per-user or per-thread skills, hcx-adk offers no precedent; this would be new design. |

---

## Could not determine

- Why the user wanted Ask/Allow/Deny to cover skills. The docs record that the user asked for it, not the motive.
- Whether any deployment ran skills under Ask. All examples and docs use Allow.
- How the planned `skills.load` would have interacted with permissions. `decisions.md` lists "permission과의 분리" (separation from permission) as remaining work without detail.
