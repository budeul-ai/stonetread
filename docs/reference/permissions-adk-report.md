# Permission to act in Google ADK 2.x — comparison input for StoneTread

Source: `adk-python` main @ `d05e482`, version `2.14.1`. Clone at `<analysis workspace>/refs/adk-python`. Read-only; nothing was executed.
Paths are relative to `src/google/adk/` unless they start with `CHANGELOG.md` or `docs:`. `docs:` files are text copies of adk.dev pages under `<analysis workspace>/scratch-adk/`.

**Short answer.** ADK's model is close to StoneTread's: a tool (or a predicate attached to it) decides that a call needs a person, the question is stored as an event, and whoever can call the runner for that session answers it. ADK adds three things we lack: a hook before every tool call, strict checking that an answer matches the stored question, and a per-user credential store. It lacks the same things we lack: remembered grants, per-user policy, an audit table, and any record of who answered.

| StoneTread today | ADK |
|---|---|
| Tool code decides whether a call needs a person | Same, plus a per-tool predicate and a framework gate that applies it to every tool |
| Question is stored; anyone the app lets through may answer | Same. The answer is a user-authored event with no approver identity |
| Every run knows who asked | A run has one opaque `user_id` string, not authenticated by ADK |
| MCP tools ask by default | MCP tools do **not** ask by default (`require_confirmation=False`) |
| No remembered grants | None |
| No per-user policy | None |
| No hook before every tool call | `before_tool_callback`, on plugins and on agents |
| No audit table | None; the event log is the only record |

---

## 1. Tool confirmation

### How a call comes to need confirmation

| Route | Where |
|---|---|
| `FunctionTool(func, require_confirmation=True)` | `tools/function_tool.py:186–209` |
| `FunctionTool(func, require_confirmation=callable)`; the callable gets the call's arguments (and the tool context) and returns a bool | `tools/function_tool.py:425–449` |
| The tool body calls `tool_context.request_confirmation(hint=..., payload=...)` | `agents/context.py:703–733` |
| Any tool overrides `BaseTool.check_require_confirmation(args, tool_context) -> bool` | `tools/base_tool.py:205–209` |

Since 2.10.0 the framework applies the check itself, before `run_async`, for every tool (`apply_confirmation_gate`, `tools/_confirmation_utils.py:25–72`; called at `flows/llm_flows/tools/_caller.py:578–589`). The comment there: "the gate holds for every tool rather than only the ones that check it themselves". Only a literal `True` holds the call (`_confirmation_utils.py:51–54`).

Built-in users of the mechanism:
- `McpToolset(require_confirmation=...)` and `McpTool`, default `False` (`tools/mcp_tool/mcp_toolset.py:166`, `mcp_tool.py:334`).
- `ExecuteBashTool` always asks (`tools/bash_tool.py:233–245`).
- The computer-use tool asks when the model's own `safety_decision` says `require_confirmation` (`tools/computer_use/computer_use_tool.py:108–129`).
- Workflow nodes: `@node(require_confirmation=...)` and `FunctionNode` (`workflow/_node.py:61`, `workflow/_function_node.py:268`).

### The data

`ToolConfirmation` (`tools/tool_confirmation.py:25–41`): `hint: str = ""`, `confirmed: bool = False`, `payload: Any | None`.

- `payload` is free JSON in both directions: the tool can send a template, and the answer can carry structured data (the docs example returns `{"approved_days": 5}`).
- There is no schema for the payload. The separate workflow type `RequestInput` has `response_schema`; `ToolConfirmation` does not.

### How the request travels

1. The tool (or the gate) records `actions.requested_tool_confirmations[function_call_id] = ToolConfirmation(...)` on the function-response event.
2. The original call is answered with a placeholder: `{'error': 'This tool call requires confirmation, please approve or reject.'}`, and `skip_summarization=True` so the model is not called again (`_confirmation_utils.py:57–69`, `_caller.py:586–589`).
3. `generate_request_confirmation_event` (`flows/llm_flows/tools/_functions.py:204–246`) emits a model-role event holding a synthetic function call:
   - name `adk_request_confirmation`, a fresh client id;
   - args `{'originalFunctionCall': {...}, 'toolConfirmation': {...}}`;
   - the id is listed in `long_running_tool_ids`, which ends the run as a pause.

### How the answer comes back

- The client starts a new run whose message is a function response: `{"id": <request id>, "name": "adk_request_confirmation", "response": {"confirmed": true, "payload": {...}}}` (`docs:docs-http/tools-custom_confirmation.txt`, "Remote confirmation with REST API").
- The runner stores it as a user-authored event and routes to the agent that made the call.
- The `request_confirmation` request processor (`flows/llm_flows/tools/_confirmation.py:259–403`) reads the last user event, parses each answer, and drops answers already acted on.
- It then validates each answer against history (`_resolve_confirmation_targets`, `_confirmation.py:73–218`):
  - the original call id exists in session history;
  - that call was authored by the current agent (`127–131`, `164–168`);
  - the tool is still registered;
  - the tool requires confirmation for those arguments, or asked for it dynamically (`176–195`);
  - the tool name and arguments in the answer equal those in history (`197–211`).
- Any failed check raises `ValueError` and aborts the run.
- The original call is then re-executed with `tool_context.tool_confirmation` set. The tool body runs again from the top (`tools/function_tool.py:533–554`). A rejection returns `{'error': 'This tool call is rejected.'}`.

### MCP tools and toolsets

Same mechanism. One flag or one predicate on the toolset applies to every tool it exposes (`mcp_toolset.py:210–211`, `548–553`; `mcp_tool.py:596–642`). There is no per-tool map on the toolset.

### "Remember this answer"

**Not in the code.** A search of `tools/`, `flows/`, `agents/`, `plugins/`, `auth/` and `workflow/` for always-allow, remember, auto-approve, pre-approve and granted found nothing related. Every call that requires confirmation asks again. An application could build it with a `require_confirmation` callable that reads its own state.

---

## 2. Hooks that can block or change a call

### Order for one tool call — `flows/llm_flows/tools/_caller.py:522–589`

1. Plugin `before_tool_callback`, each plugin in registration order.
2. Agent `before_tool_callback`s.
3. Confirmation gate.
4. `tool.run_async`.
5. `on_tool_error_callback` if it raised (plugins, then agent).
6. Plugin `after_tool_callback`, then agent `after_tool_callback`s.

The first non-None return at step 1 or 2 wins and skips the rest of that stage and the tool.

### What each hook can do

| Hook | Signature | Can |
|---|---|---|
| `before_tool_callback` | `(tool, tool_args, tool_context) -> dict \| None` | **Deny or substitute:** a returned dict "will stop the tool execution and return this response immediately". **Rewrite arguments:** mutate `tool_args` in place. **Abort the run:** raise. (`plugins/base_plugin.py:306–328`) |
| `after_tool_callback` | `(tool, tool_args, tool_context, result) -> dict \| None` | **Replace the result** (`base_plugin.py:330–355`) |
| `on_tool_error_callback` | `(tool, tool_args, tool_context, error) -> dict \| None` | Turn an exception into a result |
| `before_model_callback`, `after_model_callback` | | Skip the model call or replace its response |

A `before_tool_callback` has the tool context, so it could call `request_confirmation` itself and return a placeholder. That is my inference from the code paths; I found no sample or test doing it.

### What ships in the repo

| Component | What it does | Where |
|---|---|---|
| `ToolCallIntegrityPlugin(secret_key)` | Stamps each stored function call with an HMAC and refuses to run a call whose stamp is missing or wrong. Threat stated in the docstring: "Anyone who can write to the session store can change a stored call's arguments before that happens." | `plugins/_tool_call_integrity_plugin.py:15–33`, `147–179`, `326–380` |
| `ModelArmorPlugin` | Screens user input, model output and tool output with Google Cloud Model Armor, through `before_model`, `after_model` and `after_tool` | `integrations/model_armor/_plugin.py:73`, `106`, `139`, `222` |
| `BashToolPolicy` | Per-tool settings for one tool: allowed command prefixes, blocked operators, resource limits | `tools/bash_tool.py:62–87` |
| `tool_filter` on toolsets | Decides which tools exist for an agent | `tools/base_toolset.py` |

**Not in the code:** a policy engine, a security or authorization plugin, per-user or per-role rules, allow/deny lists by user, or an audit log table. A search of `src/` for policy engine, guardrail, security plugin, in-tool auth, permission, access control and RBAC found only the items above. The docs' "in-tool guardrails" is a pattern (a policy dict placed in session state and read by the tool), not a component (`docs:docs-perm/safety.txt:288–305`).

---

## 3. Credentials and whose account

### Model

`AuthConfig` (`auth/auth_tool.py:53–96`): `auth_scheme`, `raw_auth_credential`, `exchanged_auth_credential`, `credential_key`. If no key is given, one is derived from a digest of the scheme and raw credential.

### Asking for a credential

- A tool calls `tool_context.request_credential(auth_config)`, which records `actions.requested_auth_configs[function_call_id]` (`agents/context.py:675–697`).
- Or it subclasses `BaseAuthenticatedTool`, whose `CredentialManager` loads, exchanges, refreshes and saves, and requests one only when nothing usable exists (`tools/base_authenticated_tool.py:80–100`; `auth/credential_manager.py:229–402`).
- A toolset can require a credential before its tools are even listed, which is how MCP servers behind OAuth are handled (`flows/llm_flows/tools/_toolset_auth.py:42–123`).

On the wire it is the same pause protocol as confirmation: a synthetic function call named `adk_request_credential` listed in `long_running_tool_ids` (`flows/llm_flows/tools/_functions.py:116–201`). The client runs the OAuth redirect and replies with a function response.

### Handling the response — `auth/auth_preprocessor.py:118–211`, `auth/_auth_resume.py:146–237`

- An answer for a request id the session never issued is ignored.
- The OAuth `state` value must round-trip; the PKCE verifier is restored server-side (`_auth_resume.py:195–226`).
- The code is exchanged for tokens, and the original tool call is re-executed.
- The client secret is never trusted from, or sent to, the client (`auth/auth_handler.py:153–169`, `225–252`).

### Where tokens are stored and how they are keyed

`BaseCredentialService` (`auth/credential_service/base_credential_service.py:29–79`): `load_credential(auth_config, callback_context)`, `save_credential(auth_config, callback_context)`.

| Implementation | Keyed by | Notes |
|---|---|---|
| `InMemoryCredentialService` | `[app_name][user_id][credential_key]` | Per user, process memory only (`in_memory_credential_service.py:56–66`). What the CLI server uses (`cli/fast_api.py:320`). |
| `SessionStateCredentialService` | session state under `credential_key` | Per session. Docstring: "store credential in session may not be secure, use at your own risk"; user tokens "are kept in clear text" (`session_state_credential_service.py:32–41`, `117–119`). |
| none (the `Runner` default) | `temp:<credential_key>` in session state | Lives for one invocation; not persisted. My reading of `auth_handler.py:158–169` and `credential_manager.py:557–565`; not tested. |

- No database-backed or secret-manager-backed credential service ships.
- A custom provider interface exists: `BaseAuthProvider` with `CustomAuthScheme`; one implementation, `GcpAuthProvider` (`integrations/agent_identity/gcp_auth_provider.py:32`).
- Refresh and exchange are serialised by a lock per `(app_name, user_id, credential_key)` (`credential_manager.py:136–153`).
- A revoked refresh token evicts the stored credential and asks the user again (`credential_manager.py:333–382`).

### MCP

`McpToolset(auth_scheme, auth_credential, credential_key, header_provider)`.
- The resolved credential becomes an `Authorization` header (`tools/mcp_tool/mcp_tool.py:937` onward).
- `header_provider(ReadonlyContext) -> dict` lets the application supply per-request headers itself (`mcp_tool.py:704–705`).

### How a tool learns which user it acts for

`tool_context.user_id` (`agents/readonly_context.py:67–69`), which is the `user_id` passed to `run_async`. The credential bucket follows the same value. The docs separate "Agent-Auth" (the agent's own service identity) from "User Auth" (the controlling user's OAuth token) as a design choice per tool (`docs:docs-perm/safety.txt:279–286`).

---

## 4. Identity

- **`user_id` is an opaque string** supplied by whoever calls `run_async`. ADK does not authenticate it. The bundled server says so: "The served endpoints are unauthenticated" (`cli/api_server.py:1030`; also `cli/fast_api.py:229–231`).
- **One session has one `user_id`.** The session key is `(app_name, user_id, session_id)`. There is no participant list.
- **Events carry no person.** All human input is stored with `author='user'` (`runners.py:681–710`). `Event` has no user or actor field.
- **A confirmation answer is not attributed.** It is one more user-authored event. Whoever can start a run on that session with the right function-call id can answer.
- **The only attribution hook** is `RunConfig.custom_metadata`, which is merged into every event of that run (`runners.py:166–180`). An application could put the sender's identity there; ADK does not.
- **Multi-agent sessions:** an answer is processed only by the agent that authored the original call (`_confirmation.py:127–131`).

---

## 5. Gaps and churn

**Status.**
- `FeatureName.TOOL_CONFIRMATION` is `STABLE`, default on (`features/_feature_registry.py:277–279`).
- The docs say "Supported in ADK Python v1.14.0" and "Experimental in TypeScript, Go, and Kotlin".
- The docs' known limitations: "`DatabaseSessionService` is not supported by this feature. `VertexAiSessionService` is not supported by this feature." (`docs:docs-http/tools-custom_confirmation.txt:483–488`). Nothing in the source enforces or explains that.
- The docs call `AuthenticatedFunctionTool` "experimental" (`docs:docs-perm/tools-custom_authentication.txt:726`); the feature registry marks it `STABLE` (`_feature_registry.py:133–135`).

**Confirmation history** (`CHANGELOG.md`):

| Release | Entry | Line |
|---|---|---|
| 1.14.0 | "Add a tool confirmation flow that can guard tool execution with explicit confirmation and custom input" | 3906 |
| 1.17.0 | "Add require_confirmation param for MCP tool/toolset" | 3713 |
| 2.5.0, 2.6.0 | "Prevent continuation forgery in tool confirmation" | 1933, 1829 |
| 2.6.0 | "resolve tool confirmation resumption failure in production" | 1836 |
| 2.6.1, 2.7.0 | "Stop re-validating already-consumed tool confirmations" | 1725, 1645 |
| 2.8.0 | "reject tool confirmations arriving over A2A", then "revert the A2A guard that broke every HITL tool confirmation" | 1373, 1383 |
| 2.9.0 | "skip summarization when a tool call pauses for confirmation" | 1159 |
| 2.10.0 | "hold a tool call that requires confirmation in the framework" | 925 |
| 2.10.0 | "skip confirmation requests authored by other agents before resolving history" | 916 |
| 2.11.0 | "persist sibling tool results before a tool confirmation request" | 782 |
| 2.11.0 | "add optional ToolCallIntegrityPlugin" | 746 |
| 2.12.0 | "run a confirmed tool once per approval" | 635 |

The pattern: the pause protocol was easy to add and took about ten releases to make safe against forged, replayed and duplicated answers.

**Credential history** is mostly leak fixes:
- "stop sending the OAuth client secret to the client" (2.9.0, line 1207).
- "keep the OAuth2 client secret out of session state" (2.10.0, line 902).
- "stop OAuth2 secrets from leaking over /run, /run_sse, /run_live, dev_server, and session endpoints" (2.12.0, line 656).
- "serialize credential lifecycle by key" (2.12.0, line 643).
- "encrypt google credential in session" (2.12.0, line 517; KMS wrapper used at `tools/_google_credentials.py:159–163`).
- "stop persisting an OAuth2 credential whose code was never redeemed" (2.13.0, line 436).

**Docs warning on storage:** "Storing sensitive credentials such as access tokens and especially refresh tokens directly in the session state can pose security risks" (`docs:docs-perm/tools-custom_authentication.txt:297–298`). The same page advises storing tokens "against an authenticated user identifier in an encrypted database" (line 307), which ADK itself does not provide.

**Missing, stated plainly:** remembered grants; per-user or per-role policy; approver identity; an audit table; a durable credential store; authentication of `user_id`.

---

## 6. For StoneTread

### Take

| What | Why |
|---|---|
| A framework-level gate that evaluates a per-tool predicate over the call's arguments before the tool runs | ADK moved the check out of tool bodies in 2.10.0 so it holds for every tool. It keeps "the tool decides" but makes it uniform and testable. |
| Bind every answer to its stored question: same call id, same tool, same arguments, tool still present and still requiring approval, consumed once | ADK added each of these after "continuation forgery" and duplicate-answer bugs. We store the question already; these checks are cheap for us. |
| A `before_tool` hook with ADK's contract: return nothing to proceed, return a value to answer instead of the tool, mutate arguments to rewrite; application-wide hooks run before agent-level ones; first answer wins | This is the "hook before every tool call" we lack, and one seam serves deny, rewrite and policy checks. |
| An `after_tool` hook that can replace the result | Needed for output screening and redaction. |
| Persist completed sibling tool results before pausing a batch for approval | ADK lost them until 2.11.0. |
| Credentials in their own store keyed by application, user and credential key, with a per-key lock around refresh | Keeps tokens out of conversation state and stops concurrent runs racing on refresh. |
| OAuth hygiene: pin the response to the issued request (`state`, PKCE), never send or accept the client secret through the client, redact credentials on every outbound path | Each was a shipped leak or forgery fix in ADK. |
| An optional integrity stamp on stored tool calls | Worth having if the conversation store is ever less trusted than the runtime. |

### Avoid

| What | Why |
|---|---|
| MCP tools that run without approval by default | We already ask by default; ADK's default is the weaker one. |
| No record of who answered | ADK stores an approval as an anonymous user event. We know who asked for each run; record who answered each question the same way. |
| Treating `user_id` as identity without authenticating it, and one user per conversation | ADK leaves both to the application. Our conversations can have several people, so the answerer must be a real, checked identity. |
| Encoding a pause as a fake error result plus a synthetic tool call, then re-running the tool body from the top | It forces every tool to be written re-entrant and produced the `skip_summarization` and run-once fixes. An explicit pending-approval record is simpler. |
| Tokens in conversation state | Per conversation instead of per user, readable through conversation reads, clear text. ADK's own docs warn against it. |
| Policy as scattered callbacks only | ADK has no declarative rules, no per-user policy and no audit. If we add any of these, design the audit record first; ADK offers nothing to copy. |
| An untyped approval payload | ADK's `payload` has no schema, while its newer `RequestInput` has one. Use a schema from the start. |
| A hook that denies by raising | In ADK a raised plugin error aborts the whole run. Make deny an ordinary tool result. |
| Remembered grants bolted on later | ADK has none, so every call asks again. If we want them, define scope (tool, arguments, conversation or user, expiry) as part of the first design. |

---

## Not verified

- Nothing was run. Behaviour is read from source and tests were not executed.
- The `before_tool_callback` → `request_confirmation` combination in section 2 and the no-credential-service behaviour in section 3 are inferences from the code.
- The docs claim that `DatabaseSessionService` is unsupported for confirmation could not be confirmed or refuted from source.
- The BigQuery analytics plugin, the OpenAPI tool auth handler, A2A auth, and the remote auth-manager integrations were not read.
- Only the Python ADK was read.
