# Tool permissions and consent

Start with the effect and the resource. Decide who may request it, who may answer, and whether approval can safely cover a later call.

## Choose the policy

| Requirement | Rust | Python |
| --- | --- | --- |
| Deliberately open a local tool | `#[tool(open)]` | `@tool(open=True)` |
| Ask on every call | `#[tool(approval)]` | `@tool(approval=True)` |
| Offer consent per notebook | `#[tool(approval(remember = "note.append.v1:{notebook}"))]` | `@tool(approval=Approval(remember="note.append.v1:{notebook}"))` |
| Decide from validated input | `#[tool(gate = check)]` | `@tool(gate=check)` |
| Recheck live membership or organization rules | `Runtime::builder().gate(...)` | `Runtime(..., gate=...)` |

For example, deny appends to archived notebooks in a gate and ask for approval on the remaining calls. A local tool can declare both `gate` and `approval`. An open decision from its gate falls through to its own approval. Other decisions stand. A group's default approval applies only to members with no explicit policy. A Runtime denial still blocks execution.

Inspect `agent.permissions()` to find declarations and omissions. It does not run gates or fetch a remote catalog. To require explicit local policies, use `.require_declared_permissions()` or `require_declared_permissions=True`. Review unclassified tools individually before enabling strict mode.

## Design a grant key

- `note.append.v1:{notebook}` permits reuse across different note texts in the same notebook when the remaining scope matches. If the exact text matters, ask every time. Avoid raw secrets or free-form text in keys.
- Scope keys to a stable action and resource. A tool name alone can group all its arguments. Different tools intentionally using the same key can share consent. Bind the service to a stable target when an account, workspace or backend can change.
- An invalid or missing template value removes the remember offer. Do not substitute a broader fallback key. A gate returning a dynamic decision provides the final key itself.
- `upto="thread"` is the default ceiling for **new answers**. It does not invalidate stored grants. When narrowing a policy, revoke applicable grants or change the key version. `expires_in` limits the question lifetime. `remember_expires_in` limits the resulting grant.

## Handle a pending question

Keep the requester, verified connection owner, actual approver and grant issuer distinct. A fixed tool target can also matter, such as a specific workspace. Test two connections to the same account and two targets behind one connection. Recheck membership and ownership after a restart and before disclosing the result.

In Rust, a local tool can declare a verified `ToolConnection` with `with_connection` and a stable `ToolTarget` with `with_target`. For an HTTP MCP client, bind the account and credential provider with `for_account` and use `target` for a fixed destination when applicable. Check request-specific resources, such as a document number, separately in the gate.

Use the actual question ID and run reference. Derive the answering identity from the authenticated session. By default an execution approval belongs to the account owner when present, otherwise the requester. A custom `may_answer` **replaces** that check. Preserve the intended restrictions.

Show the choices offered by this question. Omit `remember` for one-time consent. Do not offer persistence for a missing `remember` field. Answer with `run.answer(answers, &actor).await?` in Rust or `await run.answer(answers, by=actor)` in Python. Resume through the returned handle. Never invoke the tool directly to simulate resumption.

Test refusal, same-scope reuse, another requester or thread, revocation, and a changed live policy as applicable. Count side effects. A rejected call may still end in a successful model reply.

For a task, query `wait_for_questions` with the authenticated decision maker. Check the original task, tool and intended effect before answering. When a change may already have happened, inspect the source system and the recorded outcome. An observation-only question cannot authorize a resend. Keep remote transport retries distinct from the runtime's question about trying a call again.

[Permissions](https://budeul-ai.github.io/stonetread/components/permissions/) · [Policy details](https://budeul-ai.github.io/stonetread/design/declarative-permissions/)
