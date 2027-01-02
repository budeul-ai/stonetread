# Changelog

## 0.5.4

- Read up to 100 authorized conversations at once with Rust `Runtime::tasks_by_thread` and `Runtime::latest_message_pages`. Results follow the input order. Check application permissions before and after reads. See the [circulation desk example](examples/handbook/src/bin/circulation-inbox.rs).
- `RunProgress::has_task_launch` reports whether the verified request chain recorded a launch. The destination and requester still need verification before loading any task.
- Avoid repeated deadline checks against storage while a task is paused for a decision. No schema migration is required.

## 0.5.3

- Rust callers can use `RunHandle::admitted_input()` to recognize a single newly stored public message in a conversation when its author matches the requester. Replayed and absorbed submissions expose no new input. See the [ticket example](examples/deskhand/examples/ticket_admission.rs).
- Reduce redundant progress, subscription and MySQL message reads. Custom stores inherit the default event range read. Preserve deletion checks, isolation, durable replay and writer fencing.
- Reuse locked state for MySQL writes. Validate queued delegate bindings before merging. No schema migration is required.
- Optional local debug spans on the `stonetread_db` target distinguish writer barriers and background job polls and attempts. Statement logging remains disabled for framework-owned pools.

## 0.5.2

- Identify a conversation instance conflict in Rust and Python without parsing a message. The error code remains `INVALID_ARGUMENT`. An unbound history cannot be reassigned.
- Check for an exact run or the agent's first conversation binding with `Store::run_admission`. An existing run still requires the original caller and replay proof. The check reserves nothing. The store rechecks the binding at admission.
- Observe accepted, replayed, rejected and failed submissions with `stonetread.admission`. Link background execution to scheduling and task creation without exporting request text. Pending conversation links are best effort on the local worker.
- No schema migration is required. See the [ticket example](examples/deskhand/examples/ticket_admission.rs).

## 0.5.1

- Read exact public messages, selected task families and run progress in batches. Watch one task with the same file access checks as a conversation subscription.
- Inspect the requesting agent's task context on a verified question page. Recheck pending decisions without fetching an unchanged team's full state twice.
- Open a task with its checked snapshot. Correlate completion events with the launching request, accepted background tasks and completed descendants.
- Inspect tool outcomes on runs and tasks, including the authenticated connection, fixed destination and approver of verified results. Keep failed or uncertain calls visible to the host.
- Rust and Python include independent examples of these reads and observer hooks. No database migration is required.

## 0.5.0

Breaking release for Rust and Python. See the [0.5 upgrade guide](docs/development/upgrade-0.5.0.md).

- Bind a stable, host-selected agent instance to runs, tasks and delegated roles. Keep execution journals and remembered consent isolated.
- Load pending decisions for the authenticated respondent with `questions_for` and narrow the page by thread, run, task, agent instance or kind. Use the asking run’s reference to answer once.
- Reconnect to run text by `RunRef`. Hosts can explicitly allow background starts from independent runs and correlate completed roots with their request.
- Register a job in the same MySQL transaction as the application change with `emit_in`.
- Apply migrations 0013 and 0014 for question lookup and instance-scoped grants before starting new workers.

- Send ordered file references in a Run or Task, return files from a model or tool, and reauthorize selected editions at each use. See the [attachment guide](docs/components/attachments.mdx).
- Rust callers constructing public message, output and task records directly must account for the new fields. Exhaustive model event matches must handle `ModelEvent::File`. `ModelToolContext` may hold host callbacks and no longer implements `UnwindSafe` or `RefUnwindSafe`. Existing text builders remain valid.
- No new SQL tables are needed. Upgrade all workers sharing an execution store before accepting files. Older workers cannot preserve the new fields.

## 0.4.5

**Breaking patch release for Rust and Python.** Cargo requirements such as `stonetread = "0.4"` can resolve to this version on a fresh build or lockfile update. Projects using the old API should pin `stonetread = "=0.4.4"` in Cargo or `stonetread==0.4.4` in Python until they follow the [migration guide](docs/development/upgrade-0.4.5.md).

- Replace `AgentUses` with `AgentResources`. Inspect declarations separately from resolved resources. A missing toolset, an explicit empty selection and all tools are distinct.
- Register implementations once. Defaults belong to the agent and conditional members to Skills. Host restrictions on Skill-only implementations still apply.
- Apply the runtime resource policy to fixed, sourced and custom-resolved agents. Keep authorization before SDK-managed provider calls and check changed resources.
- Attach a Run handle synchronously from its reference. A reattached handle has no submission status. Read current state or progress with the original requester. Rust and Python no longer read the run twice to reconnect and check progress.
- Pass the message or instruction and options directly on `TaskRequest`. Use the `agui` module for transport operations. Configure optional worker settings and execution limits together.
- Import specialized APIs explicitly and inject the writable definition store only at publication sites.
- Validate agent definitions without starting a worker. Supply a batch of trusted candidate references to check the declared delegates without an extra lookup per candidate.
- Use typed catalog inventory and read complete default and per-Skill tool requirements from a checked draft. Listing requirements does not activate a Skill or grant access.
- Use `AgentValidator.check` for draft checks. Python now supports candidate batches and immutable installs through the same native code.
- Allow a published conversation role to select a registered `background_agent`. A separate host policy authorizes model-initiated work. Reattach through an authorized task thread and inspect the durable origin after restart.
- Share immutable application data during a single assembly attempt. The host still checks live authority before model and tool calls and disclosure.
- `AgentStore::install` checks immutable deployment keys before creating missing definitions, with bounded head reads on MySQL. Identical batches can be retried after a partial write.
- No database migration is required.

## 0.4.4

- Removed the standalone `stonetread-admin` console for Rust and Python. Hosts can build their editors with the existing catalog, validation and `AgentStore` APIs.
- Applications can return direct candidate summaries with the selected agent. Active pinned revisions can be read together. The selected child still resolves against current authority at execution.
- A dynamic toolset can serve explicit default members and additional members referenced by active Skills. Hosts can load a Skill document with text attachments in memory.
- Rust hosts can page conversation messages in either direction and follow the original run through continuations with cumulative usage. The host must recheck access before displaying messages.
- Task tool dispatch facts can be checked independently of a final response. Apps remain responsible for reconciling uncertain external effects.
- Root task observers can receive retried completion notifications. Run observers can opt into explicit queued and interrupted stops. Drain older workers before switching a persistent worker pool to the new observer configuration. The new notifications are not backfilled for already admitted tasks.
- Existing applications keep the default observer behavior. No new SQL migration is required.

## 0.4.3

- Rust and Python can subscribe to the text of one existing conversation run with `Runtime::subscribe_run_text` or `Runtime.subscribe_run_text`. Resume after the last applied text event without submitting input again. The subscription stays on that run through worker handoff and stops at its terminal status, including interruption. A host must authenticate the requester and recheck access before displaying drafts.
- `AgentStore::get_revision` in Rust and `AgentStore.get_revision` in Python read one exact revision or deletion record without changing the active definition. Memory and MySQL perform a direct lookup. Custom stores inherit a default implementation over their revision history.
- Python delivers synchronous hook completions through the existing event loop bridge. A late worker can now finish while a cancelled waiter’s event loop closes without posting an unhandled callback error.
- No store schema changes are required.

## 0.4.2

- When the HTTP MCP transport refreshes its tool list, it checks that the selected member still matches the accepted definition before sending. An expired listing cannot authorize another call.
- Rust model providers can read `ModelToolContext::run_start()` to recheck access before each request. The engine supplies the caller and execution scope for conversations, standalone runs and tasks. Built-in compaction keeps that scope and is marked by `is_compaction()`.
- A pending retry for a call that has already started now reports `ToolOutcomeReason::ResultUnknown` until the approved retry begins. A host can distinguish a lost reply from the initial approval even if a task ends before the retry question closes.
- Resuming an approved Toolset call now rechecks the displayed description and tool hints as well as the input schema and host effect. Long descriptions use the same UTF-8 cutoff as the original approval.
- MCP listings for runs now omit every occurrence of a repeated name across all pages, including duplicates beyond the default first 64. The default selection does not fill empty slots. Direct catalog inspection still reports ambiguous names as an error.
- No store schema changes are required.

## 0.4.1

- Set per-role delegation limits at admission with `TaskOptions::subtree_limits`. Each delegated task and its descendants share that budget. Sibling assignments can continue after a branch reaches its limit.
- Use `TaskHandle::context_agents` to recheck the delegating roles and sources of delivered child reports before continuing a task. Applications retain control over resource access and disclosure.
- Optionally key an answer or steering command with `Runtime::answer_once`, `Runtime::answer_run_once` or `TaskHandle::steer_once`. Memory and MySQL use the conversation's existing receipts to reject a different target or decision under the same key.

## 0.4.0

- Use `AgentCatalog`, `AgentCatalogBuilder`, `toolset_provider` and `ToolsetRequest` in Rust. In Python import `AgentCatalog` and `ToolsetRequest` and pass `toolset_providers=`. The previous names were removed.
- Select skills when starting a root task with `TaskOptions::skill` or `skills=` in Python. Rust `TaskOptions` now owns that selection and implements `Clone` without `Copy`. A skill may name individual tools from a dynamic provider. The host still decides which tools each connection can use.
- Use `ToolConnection` for the authenticated connection and its owner, and `ToolTarget` for a fixed destination. Approval, grant, tool call and observation records distinguish them. Review code constructing these records or matching grants.
- Use `McpServer` with `McpBinding` to supply per-request credentials, a tool allowlist and policy. A pre-dispatch callback can recheck access on each call. A write marked `observe_only_on_unknown` requires an observation after an ambiguous result. Hosts can reconcile delegated calls with `RetryAccess::delegated`.
- Rust model providers can use `ModelToolContext::team()` to locate the current task and instance across worker handoff. The standard HTTP adapters omit this local routing information. A role with no readable skill files no longer receives the file reader.
- MySQL users should back up their store and stop old writers before upgrading. Apply migration 0012 through the SDK migrator before starting new writers. It revokes grants whose original connection owner and destination cannot be established. Ask for fresh approval in those cases.

## 0.3.17

- A Rust toolset that opts into `observe_only_on_unknown()` can now wait for a host observation in a child task after a one-time owner approval. Previously a lost reply ended the call without waiting for the host.
- Use the task ID from the pending question's origin to reopen the child after a restart. The original call stays unknown, the observation is recorded separately and the operation cannot be resent. The [museum example](examples/museum/examples/return_check.rs) exercises this flow.
- No store migration is required.

## 0.3.16

- Rust and Python applications can give independent tasks a shared resource key with `TaskNode::exclusive` or `TaskNode(..., exclusive=...)`. For example, the [print shop](examples/handbook/src/bin/print-shop.rs) can print labels while a map uses the scanner. A photo can use that scanner once the map scan ends, even if it was cancelled.
- `TaskGraph` counts reservations, pending approvals and cancellations in progress before choosing starts. Dependencies still determine which results a task needs. Resource decisions apply to the supplied graph snapshot. The host commits its reservations before dispatch.
- Existing nodes keep their previous behavior. This release requires no store migration.

## 0.3.15

- Rust applications can use `Runtime::public_message` to check a single conversation message by its ID after losing an acknowledgement. Authorize access to the conversation first, then compare the stored author, content and metadata with the intended message. See the [document notice example](examples/handbook/src/bin/document-notice.rs).
- The lookup excludes hidden messages and messages directed to an agent. Memory and MySQL use the existing index. Store wrappers can opt into indexed reads by forwarding `supports_public_id_hint` when they preserve the hint. Other stores keep their filters and support lookup through bounded pages.
- No store schema changes are required.

## 0.3.14

- Rust and Python hosts can use `Runtime.task_for_request` to look up the root task for an original request ID after losing its receipt. The lookup works for active and finished tasks and performs no submission.
- Pass the authenticated requester after checking conversation access. Unknown requests and other requesters return `None`. Coordinate pending submissions with cancellation in the host. See the [museum example](examples/museum/examples/recall_crate.rs).
- No store schema changes are required.

## 0.3.13

- A Rust host can verify a lost reply without offering another send. Mark selected tools with `ToolsetToolBuilder::observe_only_on_unknown()` on a toolset that disallows unknown retries. This applies to one-time owner approvals on independent root tasks.
- Use `PendingQuestion::is_observation_only()` to show the option to stop waiting. The existing `retry_target` and `reconcile_retry` APIs record the observation separately and keep the original result unknown. The [museum example](examples/museum/examples/return_check.rs) demonstrates recovery after a lost reply.
- No store schema changes are required.

## 0.3.12

- A running Rust tool can check the approval or grant behind its current start with `ToolContext::inspect_admission()`. `inspect_attempt()` also checks for earlier unknown outcomes in the same task or chain of continuations. The methods return execution metadata and leave permission checks and external reconciliation with the caller. The `bicycle-station` example exercises both methods.
- The Python runtime now releases cancelled stream waiters and idle task watchers, and closes a coroutine returned by a cancelled synchronous hook. `Runtime.respond_with()` accepts per-run AG-UI options and supports replay after disconnect. The `trail-notice` example resumes a single notice without a second model request.
- No store schema changes are required.

## 0.3.11

- The Rust MCP client rejects duplicate JSON keys in HTTP and SSE replies before interpreting the result or renegotiating a request. Invalid tool listings retire the affected cached selection. Other credentials and unrelated tool selections keep their own listings.
- A Rust tool or toolset can call `ToolContext::forbid_unknown_retry()` before returning an unknown outcome. The runtime commits that decision and the result together, including for idempotent tools. An independent lookup can confirm the service state. A new call or a worker lost before that commit still requires normal reconciliation.
- These changes preserve the existing storage schema. The `rain-gauge` and `exhibit-pass` examples exercise both the MCP client and the agent loop without live accounts.

## 0.3.10

- New run snapshots record the built-in `read_skill` and `read_skill_file` calls as `read_only`. Reading a skill still honors its approval policy. Each tool exposed by the skill retains its own effect.
- Stored calls without an effect remain `unknown`, including after a worker handoff. No schema change is needed.

## 0.3.9

- A Rust host can check a pending retry against an independent read of the original resource. `TaskHandle::retry_target`, `reconcile_retry` and `tool_observation` let the same task resume without resending the action. The original result stays unknown. A separate observation records the current state.
- Memory and MySQL keep the observation, closed retry and continuation together using the current schema. Upgrade every worker that can take over a task before enabling this operation. Other stores must opt in.
- The museum's `return_check` example exercises a lost reply, a restart, and an independent check against the circulation register after a single visit to the return desk.

## 0.3.8

- `MemoryIndex` selects the latest authorized records within an input budget. The greenhouse example checks corrections, late arrivals and withdrawal across plots.
- Rust hosts can withdraw a pending tool approval using the original run and question. This closes only that unstarted call. Other questions, grants and user decisions are preserved. Repeating the same withdrawal is safe after a lost reply or worker handoff.
- Memory and MySQL stores support withdrawal without a schema change. Update all workers that can resume a run before enabling it. A custom store must implement the operation to support it.
- Release verification checks the Python installer index as well as the release metadata before installing the published wheels.

## 0.3.7

- Inspect a task input and the run reserved for it in Rust and Python. A reserved run or a reply does not establish that the instruction was followed. Run preparation now exposes the task's team link.
- Verify a persisted tool result against its original call, approval and reply. Follow run relationships across continuations without parsing stored messages.
- Submit one host-selected server tool in Rust without a model step. The existing permission gate, answer and recovery paths handle it. Read its private result with the authenticated account owner, or the requester for an unbound call. Recheck remembered grants before delivery and disclosure.
- Use isolated HTTP sessions and explicitly configured bearer-free accounts in agent MCP toolsets. An application with its own authorization and request ledger can make a single owner-scoped MCP call.
- Configure Chat Completions headers, per-model response delivery, media selection and transport limits. Interrupted streams and incomplete responses are reported as failures.
- Supply a job backend and schedule delayed jobs or follow-ups against the storage clock. A duplicate submission preserves the first deadline. Workers recheck the lease before entering a handler.
- Align retention and deletion in memory and MySQL. No additional schema migration is required from 0.3.6. Upgrade all execution and recovery workers before admitting host-selected tool invocations. Drain those requests before rolling back.

## 0.3.6

- Plan independent root tasks with `TaskGraph` in Rust and Python. Evaluate dependencies, usable results, capacity and pending cancellation from the application's current snapshot. The graph keeps no additional execution state.
- Set `task_timeout` to bound elapsed task time while retaining a separate active execution budget. With no explicit deadline the existing behavior is preserved.
- Offer time-limited approval of an action on a specific resource revision. Root tasks must explicitly opt in to reuse it. Default grant listings omit expired approvals. Request `include_revoked` for historical rows.
- Identify the original toolset and host-declared `ToolEffect` in task outcomes. Older records and undeclared effects are unknown. A declaration does not grant permission or change retry behavior.
- Recover job leases consistently across workers, honor the store's next retry time, and commit each result together with its follow-up jobs.
- Run the field guide proofing desk and observatory timetable examples without credentials. Upgrade all workers sharing a store before using new task options. No additional database migration is required from 0.3.5.

## 0.3.5

- Opt into an isolated MCP 2025-11-25 HTTP session for each tool discovery or direct call. The session stays with that operation and is closed on a best-effort basis. Expired sessions do not cause another tool call.
- Use an explicit account and owner without sending a Bearer credential to servers that do not accept one. The default transport remains stateless.

## 0.3.4

- Register typed background work with Rust `#[job]` and `Jobs::new().on(handler)`. An event can start multiple handlers. A successful handler can schedule the next steps atomically. Workers support bounded retries, lease recovery, cancellation and status checks.
- Apply the additive MySQL migration 0011 with `MysqlStore::migrate` before enabling jobs. The in-process queue needs no database.

## 0.3.3

- Rust and Python applications can deliver an event reference to an independent task, then look up the input receipt after a disconnect. Delivery is scoped to the requester and the original task. An event cannot answer an approval.
- In Rust, inspect an MCP server before starting a run with `discover_once` or `discover`. Inspection checks the account owner and returns the negotiated protocol revision and the selected tool definitions. It neither runs a tool nor populates the shared tool cache.

## 0.3.2

- Configure an MCP protocol revision and a dedicated TLS trust root on the Rust `McpToolset` builder. Keep the default 2026-07-28 behavior or select 2025-11-25 for servers that use initialization.
- Opt into `ProtocolRevision::Auto` to negotiate before listing tools. Only a recognized legacy discovery rejection permits initialization. Auto never replays a tool call.
- Bind a per-user account with `McpToolset::http(...).for_account(...).build()` and register multiple toolsets with `AgentBuilder::toolsets`. `McpToolsetBuilder::call_once` consumes a `CallAccount` for one authorized operation and skips retries. Both account declarations keep the existing protocol default. Select `ProtocolRevision::Auto` explicitly for negotiation.
- Reuse an isolated HTTPS transport for up to 30 seconds on successful single calls. Each call still negotiates and reads the current tool list before dispatch. Expired listings are checked again on negotiated agent calls.
- Use `McpToolset::call_raw` for one tool call from an application approval flow. It checks the configured tool list, schema, credentials, gate and the application's final authorization before dispatch. The result stays available for application-specific filtering.
- Use `retry_calls(false)` to disable call retries. The existing defaults and the Python API are unchanged.

## 0.3.1

- Authorize independent tasks for agents added after startup with [`task_lead_policy`](docs/design/task-and-run.md#task-lead-policy) in Rust and Python. The application checks the thread, agent key and requester on each submission. Existing registrations keep their policies. Recovery uses the limits saved at admission.

## 0.3.0

- Independent tasks and subagents can pause for tool approvals, gated input and retry decisions. Enable `delegated_approvals` to opt in. `refuse_questions` keeps unattended work from asking. A task reuses conversation grants only with `reuse_thread_grants`. Existing global grants retain their scope.
- Use `questions_for` and `wait_for_questions` to find visible questions. `may_view_question` controls visibility and `may_answer` checks a submitted answer. `CallOrigin` links the question and tool context to the originating conversation and delegation path.
- `TaskStatus::WaitingInput` (`waiting_input`) identifies a task waiting for a person. Check individual calls with `tool_outcomes`, including rejections, expiry and unknown results. A task can complete even when a tool did not run.
- `respond_run` can return subagent interrupts. Replaying the same request respects its saved response boundary and current visibility. Independent tasks use `answer` separately. [AG-UI behavior](docs/design/delegated-approvals.md#agui)
- **Upgrading from 0.2.x**  Update Rust matches on `TaskStatus`, use `PendingQuestion::new` when constructing questions, and check custom store support before enabling delegated approvals. Upgrade workers together. [Migration guide](docs/design/delegated-approvals.md#upgrade)

## 0.2.1

- Reconnect after a client tool response with a new request ID to receive the final answer. Replaying the original request ID still returns its saved response boundary.
- Read usage for the subscribed task without scanning the entire thread in the built-in memory and MySQL stores. Custom stores keep the existing fallback. No database migration is required.
- Preserve cache write retention buckets when an earlier provider field is empty. Explicit zero counts remain distinct from unreported usage.
- Add OpenTelemetry GenAI attributes for agent invocations, inference, compaction and individual tool executions. Separate reported and estimated usage, retain links across worker handoffs and exclude pending or rejected approvals from tool execution counts. [Tracing guide](docs/components/runtime.mdx)

## 0.2.0

- Return pending client tool IDs when the last blocking approval is resolved. Retrying a queued request replays the original outcome, even after the client has submitted its result.
- Rebuild model input for each dispatched question using saved run associations, including after approval and compaction. Later queued questions stay out of the current turn. A custom store can override `Store::dispatch_links` to avoid listing every run in a thread. [Dispatch](docs/design/multi-agent.md)
- Replay pending interruptions at the boundary of the accepted request. Answered, declined and expired cards close without disclosing another requester's questions. Built-in stores persist this boundary in the existing receipt. Custom stores that omit `Store::response_boundary` keep the previous replay behavior. [AG-UI output](docs/design/output.md)
- Hand a team command that lost its worker lease back to recovery. A lease renewal racing the failed reservation can no longer turn that interruption into a permanent failure.

- Distinguish reported, estimated and historical usage in Rust and Python. Read optional cache totals and retention buckets without counting alternate spellings twice. Existing JSON records and the four positional Python fields remain readable. [Accounting guide](docs/components/model-provider.mdx#cache-usage)
- Map mixed text and media input in its original order with `agui::media::map_content`. The application supplies the media policy. Publish a tool call's state and execution time with `agui::ToolActivity`, and restore A2UI surfaces at their place in a conversation with `a2ui::surface_positions`.
- Use the native Gemini Developer API from Rust or Python with `gemini()` and a `gemini:<model-id>` agent. Stream text, call functions and resume after approval. Signed function turns stay in the model call record. [Provider guide](docs/components/model-provider.mdx#gemini)
- Enable independent tasks for catalog or resolver agents with Rust `task_lead` or Python `task_leads`. When both a question and its public reply are in view, the model sees the recipient even if replies finished out of order.
- Mount `RunApi` separately to create conversations, admit messages idempotently and resume the exact interrupted run. Read `run_snapshot` for the applied definition revision, visible response and continuation links.
- Use `Admin::from_runtime(runtime, authenticate)` in Rust or `Admin(runtime, authorize=authenticate)` in Python to share the configured definition source and catalog. The API returns a revision ETag for conditional updates, deletes and preview runs.
- Mount the optional `stonetread-admin` console from the v0.2.0 source tree in Axum or ASGI. The host provides authentication, permissions, catalog scope and optional test execution. The SDK has no dependency on the console.
- Rust code constructing `AgentSnapshot` directly must initialize `definition_revision` and `tool_budget`. Legacy serialized snapshots can omit both. Handle `ModelError::UnknownProvider` in exhaustive matches.
- Load YAML or JSON agent definitions through a catalog and a directory, custom source, memory or MySQL. Migration 0010 adds agent revisions. Deleted keys stay reserved.
- Check publishing and execution policies independently. A recovered run keeps its original model, instructions and limits, and respects newly restricted tools and delegations.
- Rust consumers must pin `ag-ui` and, if used, `ag-ui-a2ui` to `=1.0.0-alpha.4`. Read `frame.event()?` as an option, or use `frame.text()` to forward extensions. Python keeps a dictionary.
- Add an opt-in Rust `a2ui` feature and Python `stonetread.a2ui`. Rendered activities commit with tool results.
- Explicit provider prefixes and repeated resolver registrations are now checked. Add the provider prefix to model IDs that contain a colon.
- Rust and Python can admit a public question and its independent task together with `start_task_for_message`. A task can inherit recent public conversation text and share its completed answer automatically or after review.
- Use `wait_tasks` to read terminal snapshots in input order, or `wait_for` to submit a conversation run after the selected tasks succeed. [Task and run examples](docs/design/task-and-run.md)
- Follow one independent task across turns in Rust and Python with `subscribe_task`. Resume after the last applied event without exposing the private journal to conversation subscribers. [Examples](docs/design/collaboration.md#task-events)
- Tools on a linked root task can read the verified source message ID and sequence from `task_source`. Shared task messages stay out of unrelated AG-UI response streams.

## 0.1.0

The first [Rust](https://crates.io/crates/stonetread) and [Python](https://pypi.org/project/stonetread/) release.

- Run agents in a conversation or as standalone jobs. Use memory for tests or MySQL for durable execution and worker handoff.
- Stream one AG-UI request with `respond_run` or a conversation with `respond_thread` in either SDK.
- Declare tool and skill approvals, limit consent with `upto` and add dynamic checks with `gate`. Inspect agent permissions and reject undeclared tools in strict mode.
- Configure remote tools with `McpToolsetConfig` and `ToolsetPolicy`. Saved consent is scoped to the connection and account.
- Install the [skill for StoneTread users](README.md#skill-for-stonetread-users) to run offline approval and rejection examples.

[QuickStart](README.md#quickstart) · [Supported platforms and compatibility](docs/development/release.md) · [Apache-2.0](LICENSE)
