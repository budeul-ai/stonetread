# AG-UI client probe: what `@ag-ui/client` 1.0.2 does with server event sequences

Everything below was established against the real packages in `nodeul-web/node_modules` (nothing there was changed):
`@ag-ui/client` 1.0.2, `@ag-ui/core` 1.0.2, `@copilotkit/core` 1.88.0, Node v26.7.0.

- **[run]** = observed by running a probe script. **[source]** = read in the package source (from the source maps), not run.
- Scripts: this directory — `harness.mjs` (scripted `AbstractAgent` subclass, recorder subscriber), `ck.mjs` (loads the real CopilotKit core), one `qNN-*.mjs` per question, `x-http-sanity.mjs` (same sequences over real SSE on 127.0.0.1). `./run-all.sh` re-runs all of them and writes the raw output to `out/*.txt`. Case numbers below (`1c`, `13b`, …) are the headings in those outputs.
- The TypeScript sources quoted below were read from the `sourcesContent` of the packages' source maps (`dist/index.mjs.map`); they are not copied here.

## Background that applies to every answer

**The pipeline [source: `src/agent/agent.ts`].** `runAgent()` and `connectAgent()` run the same stages: stream from `run()`/`connect()` → `enforceEvents` (schema check per event) → `transformChunks` → `verifyEvents` (sequence rules) → `takeUntil(detach)` → reducer (`apply/default.ts`) + subscriber callbacks. An error in any stage rejects the promise, after calling `onRunFailed` and logging `Agent execution failed:` to `console.error`. Events before the failing one stay applied **[run 6e]**.

**Schema stage [run 3n, 3o, 6g, 6i, 9c, 9d, 10a].** An unknown property on a known event or message is removed with a `console.warn` (`[ag-ui][enforce] Removed unrecognised material at '/author' on TEXT_MESSAGE_START…`). An event with an unknown `type` is dropped with a warning (`[ag-ui][enforce] Dropping unrecognised event 'PRESENCE': no middleware translated it and the protocol does not describe it.`) before the sequence rules see it, so it is harmless anywhere, including outside a run, but no subscriber ever receives it (not even `onEvent`). A wrong value on a known field is fatal (`ZodError`).

**Subscribers [run 6h].** A subscriber callback that throws is logged (`Subscriber error: …`) and skipped; the stream continues.

**The agent subclass owns the stream.** `run()` and `connect()` return an Observable the subclass builds, so a subclass can read any wire format and reshape it before the pipeline sees it. Every probe here works that way.

**Which pipeline nodeul-web gets.** nodeul-web registers its own `AbstractAgent` subclasses with CopilotKit (`src/data/thread-agent.ts`, `src/store/thread-agents.ts`), so the verified pipeline above applies to both `runAgent` and `connectAgent` **[run 13e, through the real CopilotKit core]**. CopilotKit's own `ProxiedCopilotRuntimeAgent` (the agent you get from a `runtimeUrl`) is different: its `connectAgent` goes through `ɵconnectWithoutEventVerification`, which skips both `enforceEvents` and `verifyEvents` **[source: `@copilotkit/core` `src/utils/connect-replay.ts`, `src/agent.ts:562`]**. On that path the sequence rules of Q1, Q4, Q5 and Q6 do not apply to a connect stream; I did not run that path.

**Transport [run X1–X6, source `transform/sse.ts`, `agent/http.ts`].** The SSE parser reads only `data:` lines; comment lines (`: keepalive`) and `id:` / `event:` fields are ignored. The stock `HttpAgent` has no `connect()`: `connectAgent()` on it makes no request and resolves with `{"newMessages":[]}`. The promise of `runAgent()` / `connectAgent()` resolves when the stream **ends**, not at `RUN_FINISHED`. A non-2xx response rejects with the body in the message (`HTTP 409: {"error":"run already active"}`, `onRunFailed` 1); a connection cut mid-message rejects with `TypeError: terminated` and leaves the partial message in place. The request the stock `HttpAgent.run()` sends is `POST` with `Accept: text/event-stream` and body keys `threadId, runId, protocolVersion, state, messages, tools, context, forwardedProps` (plus `resume` when given).

---

## 1. Joining a run in progress (`connectAgent`)

| Case | Sequence | Result [run] |
|---|---|---|
| 1a | `TEXT_MESSAGE_CONTENT(m1)`, `TEXT_MESSAGE_END(m1)`, `RUN_FINISHED` | Rejected: `First event must be 'RUN_STARTED'`. Messages `[]`. Callbacks: `onRunInitialized` 1, `onRunFailed` 1, `onRunFinalized` 1. |
| 1b | `RUN_STARTED`, `TEXT_MESSAGE_CONTENT(m1)`, … | Rejected: `Cannot send 'TEXT_MESSAGE_CONTENT' event: No active text message found with ID 'm1'. Start a text message with 'TEXT_MESSAGE_START' first.` |
| 1c | `RUN_STARTED`, `MESSAGES_SNAPSHOT([u1,a0])`, `TEXT_MESSAGE_START(m1)`, `CONTENT("Hel")` (text so far), `CONTENT("lo wor")`, `CONTENT("ld")`, `END`, `RUN_FINISHED` | Accepted. `[{"id":"u1","role":"user","content":"hi"},{"id":"a0","role":"assistant","content":"earlier answer"},{"id":"m1","role":"assistant","content":"Hello world"}]` |
| 1d | `RUN_STARTED`, `START(m1)`, `CONTENT(so far)`, delta, `END`, `RUN_FINISHED` (no history) | Accepted. `[{"id":"m1","role":"assistant","content":"Hello"}]` — only the open message. |
| 1n | `RUN_STARTED{input:{threadId,runId,messages:[u1,a0]}}`, `START(m1)`, `CONTENT(so far)`, … | Accepted, same messages as 1c. History arrives in the `RUN_STARTED` echo. |
| 1e / 1l | snapshot that already contains `m1` with the text so far, then `START(m1)`, only the **new** deltas, `END` | Accepted, `m1` = `"Hello"` / `"Hello world"`. `START` on an id the client holds creates nothing; it only re-opens the id for the verifier. |
| 1f | snapshot contains partial `m1`, then `CONTENT(m1)` with no `START` | Rejected, same error as 1b. |
| 1j | client already holds partial `m1="Hel"`; `RUN_STARTED`, `START(m1)`, `CONTENT("Hello wor")`, `CONTENT("ld")`, `END` — no snapshot | Accepted, but `m1` = `"HelHello world"` (doubled). |
| 1k | same holdings; snapshot `[u1,a0]` omitting `m1`, then `START(m1)`, `CONTENT("Hello wor")`, … | `m1` = `"Hello world"`. |
| 1i | stream ends cleanly after `RUN_STARTED`, `START(m1)`, `CONTENT("Hel")` | No error. `m1` stays `"Hel"`; no `onNewMessage`, no `onRunFinishedEvent`; `onRunFinalized` fires. |

Other things that can be open at the join **[run 1g, 1o, 1p, 1q]**:

- Tool call still streaming: `TOOL_CALL_START(tc1)` again, one `TOOL_CALL_ARGS` with the args so far, then live events (1g). If the snapshot already carries the call with its args so far, `TOOL_CALL_START(tc1)` again plus only the remaining args gives the right arguments (1p).
- Tool call closed, result pending: nothing to re-open; a bare `TOOL_CALL_RESULT` is accepted and lands after the assistant message that holds the call (1o).
- Without re-opening, these are rejected: `TOOL_CALL_ARGS` / `TOOL_CALL_END` (`No active tool call found with ID 'tc1'…`), `STEP_FINISHED` (`Cannot send 'STEP_FINISHED' for step "plan" that was not started`), `REASONING_MESSAGE_CONTENT` (`No active reasoning message found with ID 'rs1'…`), `REASONING_END` (`No active reasoning span found with ID 'rs1'…`).
- `ACTIVITY_DELTA` for an activity the client does not hold is silently ignored; `STATE_DELTA` against missing state only logs `Failed to apply state patch`.

**Conclusion.** The smallest prelude is `RUN_STARTED` → history (`MESSAGES_SNAPSHOT`, or `RUN_STARTED.input.messages`) → for each open entity its `*_START` plus one content event carrying what was produced so far → live events. Use a snapshot rather than the echo whenever the client may already hold the open message, because only a snapshot resets it.

## 2. Replay onto messages the agent already holds

Agent holds `u1`, `m1="Hello world"` (via `initialMessages`). Same results through `connectAgent` and `runAgent`; no error in any case **[run]**.

| Case | Replayed | Result |
|---|---|---|
| 2a | `START(m1)`, `CONTENT("Hello world")`, `END(m1)` | No duplicate message. Content doubled: `{"id":"m1","role":"assistant","content":"Hello worldHello world"}`. `onNewMessage` fires again for `m1`. `newMessages` = `[]`. |
| 2b | `START(m1)`, `END(m1)` | Unchanged. `onNewMessage` still fires. |
| 2c | `MESSAGES_SNAPSHOT([u1, m1 with content ""])`, then the full replay | `m1` = `"Hello world"` (exact). |
| 2d | agent holds `a1{toolCalls:[tc1]}`, tool message `r1`; replay `TOOL_CALL_START/ARGS/END`, `TOOL_CALL_RESULT(r1)` | One tool call, arguments doubled: `"arguments":"{\"q\":\"cats\"}{\"q\":\"cats\"}"`. **Two** tool messages with id `r1`: `…{"id":"r1","role":"tool","toolCallId":"tc1","content":"3 results"},{"id":"r1","toolCallId":"tc1","role":"tool","content":"3 results"}…` |
| 2e | `TOOL_CALL_START(tc1)`, `TOOL_CALL_END(tc1)` only | Unchanged. `onNewToolCall` fires again. |
| 2f | `TOOL_CALL_RESULT(r1)` only | Second message with id `r1` inserted. |
| 2g | `TOOL_CALL_START(tc1)` under another name | Name updated, with `console.warn`: `TOOL_CALL_START: tool call 'tc1' already exists with name 'search' — updating it to 'lookup'`. |

**Conclusion.** Replay is not idempotent: `*_START` is, `CONTENT`/`ARGS` append, `TOOL_CALL_RESULT` adds a second message with the same id. Send a snapshot first, or do not replay what the client holds.

## 3. `MESSAGES_SNAPSHOT`

**It replaces by id, but keeps the client's order [run 3a, 3b, 3p; source `apply/default.ts` 746–833].**

- A held message whose id is in the snapshot is replaced whole by the snapshot's object (3p: held `a1` had `name`, `metadata`, `toolCalls`; after a snapshot with only content → `{"id":"a1","role":"assistant","content":"new text"}`).
- A held message whose id is not in the snapshot is removed, except activity and reasoning messages (below).
- Snapshot messages with new ids are appended **at the end**, in snapshot order. Held messages keep their existing position. 3b: held `[a,b,c]`, snapshot `[c,x,a]` → `[a,c,x]`. 1m: held `[u1,a0]`, snapshot `[u0,u1,a0]` → `[u1,a0,u0]`.
- Applying the same snapshot twice changes nothing (3q).

**Where it is accepted [run].** Anywhere inside a run: between messages (3c), while a text message is open (3d, 3e), while a tool call is open (3m). Not as the first event and not after `RUN_FINISHED` (Q6).

**While a message is open.**

- Snapshot omits the open `m1` (3d): `m1` is removed. Later `CONTENT(m1)` and `END(m1)` pass verification and are dropped by the reducer with `console.warn` `TEXT_MESSAGE_CONTENT: No message found with ID 'm1'` / `TEXT_MESSAGE_END: No message found with ID 'm1'`. Final messages `[u1]`. Same for an open tool call (3m).
- Snapshot includes `m1="par"` (3e): later `CONTENT("tial")` appends → `"partial"`.

**What happens to messages the snapshot omits [run].**

| Held message | Result |
|---|---|
| user message added locally with `agent.addMessage()` (3f) | removed |
| partial assistant message (3g) | removed |
| activity message, snapshot has no activity (3h) | kept |
| activity message, snapshot carries any activity message (3i) | removed (snapshot's activity appended at the end) |
| reasoning message, snapshot has no reasoning (3h) | kept |
| reasoning message, snapshot carries any reasoning message (3j) | removed |
| empty snapshot `[]` (3l) | everything removed except reasoning and activity |

A snapshot can declare what it owns for activity through event metadata **[run 3k]**: `metadata: {"@ag-ui/client": {"authoritativeActivityTypes": null}}` removes all omitted activity; `["progress"]` removes only omitted `progress` activity; `[]` removes none. There is no equivalent for reasoning **[source]**.

Malformed content **[run 3n, 3o]**: a message with an unknown `role` is dropped from the snapshot with a warning; unknown message fields (`author`, `createdAt`) are stripped with a warning; `metadata` and `name` survive.

**Conclusion.** A snapshot is authoritative for content and for removal of text, tool and user messages, but it never reorders what the client holds and never removes reasoning (or activity, unless it says so).

## 4. Several runs in one stream, one after another

Sequence: `RUN_STARTED(run-1)`, text `m1`, `RUN_FINISHED(run-1)`, `RUN_STARTED(run-2)`, text `m2`, `RUN_FINISHED(run-2)`, stream ends. Identical through `connectAgent` and `runAgent` **[run 4a, 4d]**.

- Accepted. Messages `[m1, m2]`; `newMessages` = `["m1","m2"]`.
- Callbacks: `onRunInitialized` 1 (before the stream opens), `onRunStartedEvent` 2, `onRunFinishedEvent` 2, `onRunFinalized` 1 (when the stream ends).
- `isRunning`: `false` before the call, `true` from the call onward, including before the first event, between the runs and after the last `RUN_FINISHED` while the stream is open; `false` once the stream ends. The promise is pending the whole time.
- A run that ends in `RUN_ERROR` can be followed by a new `RUN_STARTED` (4b). `RUN_ERROR` does **not** reject the promise and does not call `onRunFailed`; `onRunErrorEvent` fires (4c). The half-written `m2` of the errored run stays in `agent.messages` as `{"id":"m2","role":"assistant","content":"half"}`.

**Conclusion.** Back-to-back runs are fine on both entry points; the client treats the whole stream as one "run" for `onRunInitialized` / `onRunFinalized` / `isRunning`.

## 5. Overlapping runs

`RUN_STARTED(run-1)`, text `m1`, `RUN_STARTED(run-2)` … **[run 5a]** — rejected on both entry points with:

```
Cannot send 'RUN_STARTED' while a run is still active. The previous run must be finished with 'RUN_FINISHED' before starting a new run.
```

`m1` stays applied; `onRunFailed` 1, `onRunFinalized` 1; the stream is torn down (as measured in 6f). The same error for `RUN_STARTED` twice with the same `runId` (5b). The `runId` on `RUN_FINISHED` and the `threadId` on either event are not compared with anything (5c, 5d accepted).

**Conclusion.** One stream can carry only one open run at a time; a second concurrent run needs its own stream or must wait.

## 6. Events outside a run

**[run 6a–6f]**, identical through `connectAgent` and `runAgent`.

| Event | As the first event | After `RUN_FINISHED` (no new `RUN_STARTED`) | After `RUN_ERROR` |
|---|---|---|---|
| `MESSAGES_SNAPSHOT`, `STATE_SNAPSHOT`, `STATE_DELTA`, `CUSTOM`, `RAW`, `ACTIVITY_SNAPSHOT`, `TEXT_MESSAGE_START`, `TOOL_CALL_RESULT`, `STEP_STARTED`, `RUN_FINISHED` | rejected: `First event must be 'RUN_STARTED'` | rejected: `Cannot send event type 'CUSTOM': The run has already finished with 'RUN_FINISHED'. Start a new run with 'RUN_STARTED'.` (type name varies) | rejected: `Cannot send event type 'CUSTOM': The run has already errored with 'RUN_ERROR'. No further events can be sent.` |
| `RUN_ERROR` | accepted | accepted | rejected (same message as the column) |
| `RUN_STARTED` | accepted | accepted | accepted |

- A stream with no events at all is accepted (6d).
- One rejected event ends the stream for good (6f, live stream): the source is unsubscribed, the promise rejects, `isRunning` becomes `false`, and a valid `run-2` sent afterwards on the same stream is never seen.
- An event with an unknown `type` (`PRESENCE`) before the first `RUN_STARTED` or between runs is dropped with a warning and the stream survives (6i). It reaches no callback.

**Conclusion.** Of the known event types, only `RUN_STARTED` and `RUN_ERROR` may travel outside a run; a state, snapshot or custom event between runs must be wrapped in a run (or handled by the agent subclass before it enters the pipeline), and a single stray known event kills a long-lived stream.

## 7. Delivering a message nobody's run produced

Agent holds `[u1, a1]`. Same results through both entry points **[run 7a–7e]**.

**Option a — tiny run with a user text message.** `RUN_STARTED`, `TEXT_MESSAGE_START{messageId:"u2", role:"user", name:"Kim"}`, `CONTENT`, `END`, `RUN_FINISHED`.

- Accepted. Resulting message: `{"id":"u2","role":"user","content":"message from another person","name":"Kim"}`, appended at the end. `metadata` on the `START` would land on the message (Q9).
- Roles accepted on `TEXT_MESSAGE_START`: `developer`, `system`, `assistant`, `user`. `tool`, `reasoning`, `activity` or anything else is a fatal `ZodError` (`Invalid option: expected one of "developer"|"system"|"assistant"|"user"`).
- Callbacks: `onRunStartedEvent`, `onTextMessageStartEvent`, `onTextMessageContentEvent`, `onTextMessageEndEvent`, `onNewMessage{u2}`, 2× `onMessagesChanged`, `onRunFinishedEvent{outcome:"success", pendingToolCallIds:[]}`. `newMessages` = `["u2"]`.
- Only string content can be streamed.

**Option b — `RUN_STARTED`, `MESSAGES_SNAPSHOT([u1,a1,u2])`, `RUN_FINISHED`.**

- Accepted. `u2` appended: `{"id":"u2","role":"user","name":"Kim","content":"message from another person"}`. Array content works (7d).
- Callbacks: `onRunStartedEvent`, `onMessagesSnapshotEvent`, 1× `onMessagesChanged`, `onRunFinishedEvent`. No `onNewMessage`. `newMessages` = `["u2"]`.
- Carries the snapshot side effects of Q3: removes held messages it omits (a locally added, not-yet-sent user message included).

**Option c — `RUN_STARTED{input.messages:[u2]}`, `RUN_FINISHED`** (7c): `u2` appended; only 1× `onMessagesChanged`, no `onNewMessage`; never removes or changes anything.

**Side effects common to all three.**

- `isRunning` does not change because of the run: in the stock client it is `true` for the whole call regardless (Q12).
- A `RUN_FINISHED` with a success (or absent) outcome clears `agent.pendingInterrupts` **[run 7e]**. Holding `[int-1]` and receiving the tiny run → `[]`. Ending the tiny run with `outcome:{type:"interrupt", interrupts:[…same…]}` keeps them.

**Conclusion.** Option a is the cheapest and announces the message through `onNewMessage`; whichever option is used, the delivery run must restate open interrupts in its `RUN_FINISHED` or the client forgets them.

## 8. `RUN_STARTED` input echo

**[run 8a–8f; source `apply/default.ts` 1055–1081]**

- 8a: client holds `[u1,a1]`; `RUN_STARTED.input.messages = [u1 (different content), u-new]` → `u-new` is appended at the end; held `u1` keeps its own content. `newMessages` = `["u-new"]`. One `onMessagesChanged`; no `onNewMessage`.
- Conditions: `input` is present with a `messages` array; the message id is not already held; no subscriber returned `stopPropagation` from `onRunStartedEvent` (8f: nothing added). It works on any `RUN_STARTED` of the stream, including a later run (8d), and on both entry points.
- `input` must be a valid `RunAgentInput`: without `messages` the event is fatal — `ZodError … "path":["input","messages"], "message":"Invalid input: expected array, received undefined"` (8c). `threadId` and `runId` are required too **[source]**.
- `input.state` is ignored: state stayed `{"local":1}` (8b).
- Unknown fields inside echoed messages are stripped with a warning; `metadata` survives (8e).

**Conclusion.** The echo is add-only, by id, at the end of the list; it cannot update, remove or reorder.

## 9. Event metadata

Sequence 9a **[run]**: metadata on `TEXT_MESSAGE_START {author:"instance:1"}`, two `CONTENT` (`{chunk:1}`, `{chunk:2}`), `END {finishReason:"stop", author:"instance:2"}`, `TOOL_CALL_START {author:"instance:1", startedAt:1}`, `ARGS {argsMeta:true}`, `END {endedAt:2}`, `TOOL_CALL_RESULT {author:"tool-runner:9", ms:12}`, and on `RUN_STARTED` / `RUN_FINISHED`. Result:

```json
[{"id":"m1","role":"assistant","content":"Hello",
  "metadata":{"author":"instance:2","chunk":2,"finishReason":"stop"},
  "toolCalls":[{"id":"tc1","type":"function","function":{"name":"search","arguments":"{}"},
    "metadata":{"author":"instance:1","startedAt":1,"argsMeta":true,"endedAt":2}}]},
 {"id":"r1","toolCallId":"tc1","role":"tool","content":"done","metadata":{"author":"tool-runner:9","ms":12}}]
```

- Text events: metadata is shallow-merged onto the **message**, key by key, last write wins (the `END` overwrote `author`).
- `TOOL_CALL_START/ARGS/END`: metadata goes onto the **tool call** object, not the assistant message — also when there is no `parentMessageId` and the message is created for the call (9b).
- `TOOL_CALL_RESULT`: onto the tool message. `ACTIVITY_SNAPSHOT`: onto the activity message (9d).
- `RUN_STARTED` / `RUN_FINISHED` metadata reaches no message.
- A `START` for a message the client already holds merges into its metadata: `{author:"instance:1", keep:1}` + `{author:"instance:2"}` → `{"author":"instance:2","keep":1}` (9e). A snapshot replaces metadata whole (Q3).
- `metadata: null` is fatal (`ZodError … "path":["metadata"]`); a top-level `author` field is stripped with a warning (9c, 9d).
- The metadata goes back to the server: the next `RunAgentInput.messages` carried `{"id":"m1",…,"metadata":{"author":"instance:1"}}` and `{"id":"u2",…,"metadata":{"author":"user:42"}}` (9f). Activity messages are left out of the input.

**Conclusion.** `metadata` is the only place for extra per-message data such as an author; it survives on messages, tool calls and tool results, and round-trips.

## 10. How a run ends

**Accepted `RUN_FINISHED.outcome` shapes [run 10a].**

| `outcome` | Result | `onRunFinishedEvent` params | `pendingInterrupts` after |
|---|---|---|---|
| absent | accepted | `{"outcome":"success","pendingToolCallIds":[]}` | `[]` |
| `{type:"success"}` | accepted | same | `[]` |
| `{type:"success", pendingToolCallIds:["tc9"]}` | accepted | `{"outcome":"success","pendingToolCallIds":["tc9"]}` | `[]` |
| `{type:"interrupt", interrupts:[{id,reason}]}` | accepted | `{"outcome":"interrupt","interrupts":[{"id":"int-1","reason":"approval"}]}` | the interrupts |
| `{type:"interrupt", interrupts:[]}` | fatal `ZodError`: `Too small: expected array to have >=1 items` | — | — |
| `{type:"interrupt"}` | fatal `ZodError`: `path ["outcome","interrupts"] … expected array, received undefined` | — | — |
| interrupt without `reason` | fatal `ZodError`: `path ["outcome","interrupts",0,"reason"] … expected string` | — | — |
| `{type:"cancelled"}` | accepted | `{"outcome":"cancelled"}` | `[]` |
| `{type:"cancelled", reason:"user"}` | accepted, `reason` stripped with a warning | `{"outcome":"cancelled"}` | `[]` |
| `{type:"error"}`, `{type:"paused"}`, `{}` | accepted; whole outcome stripped with a warning and **read as success** | `{"outcome":"success","pendingToolCallIds":[]}` | `[]` |
| `"success"` (string) | fatal `ZodError`: `expected object, received string` | — | — |
| `null` | accepted as absent, with a deprecation warning | success | `[]` |

Interrupt fields kept on `agent.pendingInterrupts`: `id`, `reason`, `message`, `toolCallId`, `responseSchema`, `expiresAt`, `metadata` (10c). `RUN_FINISHED.result` is returned by `runAgent()` only for a success outcome (10b). `RUN_FINISHED` with a text message, tool call or step still open is rejected (`Cannot send 'RUN_FINISHED' while text messages are still active: m1`), also for `cancelled`; `RUN_ERROR` is accepted with things open (10h).

**How `pendingInterrupts` is set and cleared [run 10d, 10e].** Each `RUN_FINISHED` replaces it: an interrupt outcome sets it to that outcome's list; a success or cancelled outcome sets it to `[]`. `RUN_ERROR`, a stream that ends without `RUN_FINISHED` and an empty stream leave it unchanged. In a multi-run stream the last `RUN_FINISHED` wins. `connectAgent()` works with pending interrupts and needs no `resume` (10c).

**`runAgent()` with pending interrupts [run 10c, 10f].**

- Without `resume`: throws before `run()` is called and before any callback — `Thread has 2 pending interrupt(s) not addressed by resume: int-1, int-2`.
- With `resume` covering only one: `Thread has 1 pending interrupt(s) not addressed by resume: int-2`.
- `resume` must contain one entry per pending interrupt id: `{interruptId, status: "resolved" | "cancelled", payload?, metadata?}`. Extra entries for unknown ids pass through. The entries go to the server unchanged in `RunAgentInput.resume`; `pendingInterrupts` is cleared only by the next run's `RUN_FINISHED`.
- An expired interrupt (`expiresAt` in the past) answered with `resolved`: `Interrupt int-1 expired at 2020-01-01T00:00:00Z and can no longer be answered. Cancel it to continue the thread.` Answered with `cancelled`: runs.
- `HttpAgent` validates the outgoing input (10i): a `status` other than `resolved`/`cancelled`, or a missing `interruptId`, is rejected before sending; `payload: null` is dropped silently; unknown entry fields are stripped.
- The client exports `buildResumeArray(interrupts, responsesById)` (10g).

**Conclusion.** Three outcomes exist (success, interrupt with ≥1 interrupts each having `id` and `reason`, cancelled); anything else is silently a success, so a server must not invent an outcome type.

## 11. Rewinding a half-written answer

Agent holds `[u1]`. Sequence: `RUN_STARTED`, `START(m2)`, `CONTENT("A half-written ans")`, `END(m2)`, `MESSAGES_SNAPSHOT([u1])`, `START(m3)`, `CONTENT("The real answer.")`, `END(m3)`, `RUN_FINISHED` **[run 11a]**, same on both entry points:

```json
[{"id":"u1","role":"user","content":"question"},{"id":"m3","role":"assistant","content":"The real answer."}]
```

`m2` is gone. `onNewMessage` had already fired for `m2` at its `END`; there is no removal callback, only `onMessagesChanged`. `newMessages` = `["m3"]`.

Variants **[run]**:

- 11b — `m2` never ended: messages come out right, but `RUN_FINISHED` is rejected: `Cannot send 'RUN_FINISHED' while text messages are still active: m2`.
- 11c — snapshot while `m2` is open, `END(m2)` afterwards: accepted; `console.warn` `TEXT_MESSAGE_END: No message found with ID 'm2'`.
- 11d — reuse the id: after the snapshot removed `m2`, `START(m2)` again with new text → `m2="The real answer."`.
- 11e — keep `m2` open and restate it in the snapshot with content `""`: later `CONTENT` continues from empty → `m2="The real answer."`.
- 11f — a completed tool call and its result are removed by the snapshot the same way.
- 11g — a streamed reasoning message and an activity message are **not** removed by a snapshot that carries neither role (Q3).

**Conclusion.** `END` the half-written message, send a snapshot without it, then start the new one; the message disappears, reasoning does not.

## 12. `isRunning` on a long-lived `connectAgent()` stream

**Stock client [run 12a, 12e].** `false` before the call; `true` synchronously from the call, with no event yet; stays `true` after `RUN_STARTED`, after `RUN_FINISHED`, between runs, after `RUN_ERROR`; `false` only when the stream ends, is detached or is rejected. Inside callbacks: `onRunInitialized` true, `onRunStartedEvent` / `onRunFinishedEvent` / `onRunErrorEvent` true, `onRunFailed` false, `onRunFinalized` false.

**A subclass that sets it from events [run 12b, 12c, 12f].**

- Nothing breaks. The client never reads `isRunning`; it only writes it (true at the start of `runAgent`/`connectAgent`; false on error, at stream end and in `finally`) and copies it in `clone()` **[source: no other reference in `@ag-ui/client`]**. Events keep applying whatever its value, and `runAgent()` runs when it is `true` (12c).
- The subclass has to undo the unconditional `true` set at the start of the call (12b does it in `onRunInitialized`). With a subscriber registered in the constructor that sets `true` on `RUN_STARTED` and `false` on `RUN_FINISHED` / `RUN_ERROR`, the field read `false` before the first event and between runs, `true` during each run, and later subscribers saw the new value inside the same callback.
- Subscribers are not told about the field: there is no callback for it. `RUN_FINISHED` alone fires only `onEvent` and `onRunFinishedEvent` (12f).
- CopilotKit's React `useAgent` re-renders on `onRunInitialized`, `onRunStartedEvent`, `onRunFinalized`, `onRunFailed`, `onRunErrorEvent`, `onMessagesChanged`, `onStateChanged` — not on `onRunFinishedEvent` **[source: `react-core` `src/v2/hooks/use-agent.tsx` 402–418]**. So a flip to `false` at `RUN_FINISHED` is not rendered until one of those fires. One lever that works **[run 12f]**: if the subclass's `onRunFinishedEvent` returns `{messages: [...messages]}`, `onMessagesChanged` fires right after it.
- CopilotKit does the same thing itself for its own agents: its connect helper sets `agent.isRunning = true` on `RUN_STARTED` and `false` on a live `RUN_ERROR` **[source: `connect-replay.ts`]**.

**Conclusion.** On a stream that stays open the stock flag means "stream attached", not "a run is active"; driving it from events is safe, but React needs a separate nudge at `RUN_FINISHED`.

## 13. `runAgent()` while a `connectAgent()` stream is open on the same agent

**Plain client, no detach [run 13a].** Both pipelines run at once. Each keeps its own copy of the message list and overwrites `agent.messages` on every event, so they erase each other:

```
connect: START(fromConnect), CONTENT('A')      -> ["u1:hi","fromConnect:A"]
runAgent() + run: START(fromRun), CONTENT('R') -> ["u1:hi","fromConnect:A","u2:second question","fromRun:R"]
connect: CONTENT('B')                          -> ["u1:hi","fromConnect:AB"]            (u2 and fromRun gone)
run: CONTENT('S')                              -> ["u1:hi","fromConnect:A","u2:second question","fromRun:RS"]
```

When the run's stream ends, `isRunning` becomes `false` although the connect stream is still attached, and `detachActiveRun()` no longer reaches the connect stream (it stays subscribed, its promise pending). No error is raised.

**Plain client, `detachActiveRun()` first [run 13b].** The connect promise resolves, the source is unsubscribed, `onRunFinalized` fires, `isRunning` is `false`. Events emitted before the detach call are applied (`m1="Hello"`); events emitted after it are dropped (`CONTENT(' LATE')`, `END`, `RUN_FINISHED` changed nothing). The open message stays as a partial with no `END` and no `onNewMessage`. A following run whose stream sends `START(m1)`, `CONTENT('lo world')` appends to that partial → `"Hellolo world"` (the Q1/Q2 doubling).

**CopilotKit core 1.88 [source `run-handler.ts` 772–794; run 13c].** `copilotkit.runAgent({agent})` awaits `agent.detachActiveRun()` before it calls `agent.runAgent()`. Observed order: `detachActiveRun() called` → `onRunFinalized` → `detachActiveRun() resolved` (connect source unsubscribed, `copilotkit.connectAgent` promise resolved) → `onRunInitialized` → `agent.run()`. After the run, the old connect stream is not re-opened; events sent on it are dropped. Nothing in the core's run path reconnects **[source]**; the application has to call `connectAgent` again.

Related, `copilotkit.connectAgent({agent})` **[run 13d, 13e; source `run-handler.ts` 579–716]**:

- It also detaches first. On the first connect of a thread it calls `agent.setMessages([])` and `agent.setState({})` before opening the stream: an agent holding `[u1]` and `{held:true}` reached `connect()` with `input.messages=[]`, `input.state={}`. A second connect on the same thread keeps what is held. `pendingInterrupts` was not cleared.
- A stream the verifier rejects does not reject `copilotkit.connectAgent`: it resolved with `{"newMessages":[]}` and reported `agent_run_failed_event: First event must be 'RUN_STARTED'` and `agent_connect_failed: First event must be 'RUN_STARTED'` through `onError`.

**Conclusion.** A run and a connect stream cannot share an agent; CopilotKit always cuts the connect stream first, so after every run the client must reconnect and the server must be able to rebuild the client's view (Q1).

## 14. Tool calls

**Shapes [run 14a–14j].**

- `TOOL_CALL_START` without `parentMessageId` (14a): a new assistant message whose id is the `toolCallId`: `{"id":"tc1","role":"assistant","toolCalls":[{"id":"tc1","type":"function","function":{"name":"search","arguments":"{\"q\":\"cats\"}"}}]}`. Two such calls give two assistant messages (14d).
- `parentMessageId` naming no existing message (14b): a new assistant message with that id, `{"id":"a1","role":"assistant","toolCalls":[…]}`.
- `parentMessageId` naming an existing assistant message (14c): the call is added to it — `{"id":"a1","role":"assistant","content":"Let me look.","toolCalls":[tc1, tc2]}`.
- `parentMessageId` naming a non-assistant message (14e): falls back to a new message with id = `toolCallId`, with `console.warn` `TOOL_CALL_START: parentMessageId 'u1' matches a 'user' message, not assistant — falling back to toolCallId`.
- `TOOL_CALL_ARGS` appends to `function.arguments` (a string; invalid JSON is kept as is, 14j). `TOOL_CALL_END` changes no data; it fires `onNewToolCall`.
- `TOOL_CALL_RESULT{messageId, toolCallId, content}`: `{"id":"r1","toolCallId":"tc1","role":"tool","content":"3 results"}`, inserted right after the assistant message that holds the call and after tool messages already there — even if a later text message exists (14f), so results keep arrival order (14c: `a1, r2, r1, a2`). For an unknown `toolCallId` it is appended at the end (14f). It is accepted before `TOOL_CALL_END` (14g). `content` may be a string or an array of content parts; an object is a fatal `ZodError`; an `error` field on the event is stripped with a warning (14h, 14i).

**What the plain client reports [run 14k].** `onRunFinishedEvent.pendingToolCallIds` = the outcome's `pendingToolCallIds` if it names any, otherwise every tool call started in **that run** with no `TOOL_CALL_RESULT`. The plain client executes nothing.

**A tool the client executes — real CopilotKit core 1.88 with a registered frontend tool `getWeather` [run 14l–14u; source `run-handler.ts` `processAgentResult`].**

- Run to send (14l): `RUN_STARTED`, `TOOL_CALL_START(tc1, getWeather, parentMessageId a1)`, `TOOL_CALL_ARGS`, `TOOL_CALL_END`, no `TOOL_CALL_RESULT`, `RUN_FINISHED`, **then end the stream**. The handler ran once with `{"city":"Seoul"}`.
- The handler runs only after `agent.runAgent()` resolves. With the stream held open after `RUN_FINISHED`: handler calls 0, promise pending; after the stream ended: handler called, second run started (14m).
- What the client does next: adds `{"id":"<uuid>","role":"tool","toolCallId":"tc1","content":"{\"tempC\":21}"}` (handler result as a JSON string) after the assistant message, then calls `run()` again with a new `runId`, no `resume`, and `messages` = `[u1, a1{toolCalls:[tc1]}, that tool message]`.
- `outcome.pendingToolCallIds` makes no difference to CopilotKit (14n). A tool registered with `followUp:false` is executed but no second run is started (14o). A call the server answered in-stream is not executed (14p).
- The handler also ran, and a follow-up run started, after `RUN_ERROR` (14q) and after `RUN_FINISHED{cancelled}` (14r).
- Interrupt outcome naming the call, `interrupts:[{id:"i1", reason:"tool_call", toolCallId:"tc1"}]` (14t): handler ran; the follow-up run carried `resume=[{"interruptId":"i1","status":"resolved","payload":"{\"tempC\":21}"}]` plus the tool message. With an interrupt that is not a `tool_call` interrupt (14u): handler ran and the tool message was added, but no follow-up run; `pendingInterrupts` stayed `["i1"]`.
- The same tool call arriving over `copilotkit.connectAgent()` is not executed (14s). On that path CopilotKit runs handlers only for `human-in-the-loop` tools or tools with `reconnectBehavior: "resume-pending"`, and only after the connect stream has ended **[source]**.

**Conclusion.** For a client-side tool: stream the call, send no result, finish the run and close that run's stream; the client answers with a new run whose `messages` end in the tool message.

---

## 15. Sending while a run is in progress

Stock `HttpAgent` against a real SSE response on 127.0.0.1 (`q15-mid-run.mjs`).

Outgoing message fields **[run 15a]**: a user message held by the client with `name`, `metadata` and an unknown field `extra`, sent by `runAgent()` with `forwardedProps`.

- Request body: `{"id":"u1","role":"user","name":"kim","metadata":{"answerTo":"q-1","n":1},"content":"Staging first."}`. `name` and `metadata` reach the server; `extra` is removed with the warning `[ag-ui][enforce] Removed unrecognised material at '/messages/0/extra' from the outgoing input.`
- `forwardedProps` arrives unchanged.

A second `runAgent()` during a run **[run 15b]**: the first response sends `RUN_STARTED`, the start of `m1`, then stays open for 300 ms; at 80 ms the test adds user message `u2` and calls `runAgent()` again; the second response is a complete run producing `m2`.

- `isRunning` was `true` when the second call was made. Nothing rejects the call.
- Two HTTP requests go out; the second carries `["u1","m1","u2"]` (the half-written `m1` included). The client does not close the first response.
- The second promise resolves while the first run is still streaming, and `isRunning` turns `false` at that moment.
- When the first run finishes, `agent.messages` is `[u1, m1]`: `u2` and `m2` are gone. No error, no warning.

**Conclusion.** `metadata` is a usable carrier from client to server, not only from server to client. A screen must not call `runAgent()` while a run is streaming on the same agent; a message written during a run has to go out as a plain request, with the stream that is already open delivering what follows.

---

## 16. `remember` in `resume`

Stock `HttpAgent` against a real SSE response on 127.0.0.1 (`q16-resume-remember.mjs`, 2026-11-16, `@ag-ui/client` 1.0.2). The first response ends with an approval interrupt `call-1`; the agent then answers it.

- By hand **[run 16a, 16b]**: `runAgent({resume: [{interruptId: "call-1", status: "resolved", payload: {approved: true, remember: "thread"}}]})`. The server receives `resume=[{"interruptId":"call-1","status":"resolved","payload":{"approved":true,"remember":"thread"}}]`: `payload.remember` arrives as `"thread"`. The next `RUN_FINISHED` (success) clears `pendingInterrupts`.
- Through `buildResumeArray` **[run 16c, 16d]** (CopilotKit 1.88 imports the same helper from `@ag-ui/client`): `buildResumeArray(pendingInterrupts, {"call-1": {status: "resolved", payload: {approved: true, remember: "thread"}}})` gives the same entry, and the server receives it unchanged.

**Conclusion.** The answer's `remember` reaches the server both ways; nothing on the client strips or validates it.

## 17. Against StoneTread's real output (`real/`, `rust-replay.mjs`)

Run on 2026-11-16 with `@ag-ui/client` 1.0.2 and `@copilotkit/core` 1.88.0 against `crates/stonetread-agui/examples/probe_server.rs` (two engines, the scripted model, the output part as the facade will assemble it). Every probe of `real/` passes (`sh run-real.sh`, outputs `out/real-rNN.txt`), and the 99 streams the Rust tests of groups A, B and F exported replay through the real client with the same messages, state and pending interrupts as the Rust client (`sh run-replay.sh`, `out/rust-replay.txt`). What the stock client accepts without a warning: `RUN_STARTED` with `protocolVersion: "1.0"`, a wrapping run's `RUN_STARTED.input` with empty `tools` and `context` (r04), the catch-up run before a running run's prelude (r13: the joining screen holds the waiting agent's interrupt at once), `RUN_FINISHED` of a cancelled run carrying interrupts, the `id:` of a catch-up's last frame repeating the position the screen sent (r02).

Two things the web's agent class has to do, found here:

1. **`CUSTOM stonetread.message` must go through a subscriber.** A message added with `addMessage()` while a stream is open is lost: the client applies each event to its own copy of the message list and writes that back (r05, r12, first attempt). `thread-agent.mjs` returns `{messages: [...messages, value]}` from `onCustomEvent`, which the client keeps. Likewise a person's message sent to `/messages` during a run is not added locally first; the open stream brings it back, once.
2. **A frontend tool's `parameters` must be a Standard Schema** in `CopilotKitCore.addTool` (a JSON Schema object fails the run with `Cannot read properties of undefined (reading 'vendor')`); without `parameters` the handler gets the call's arguments as an object (r07).

A stream closed for a reason (the dogfooding ruling D3/S14; r14, r15): the stock client takes `CUSTOM stonetread.closing` inside a run and a response that then ends without `RUN_FINISHED` with no error, keeping the half-written text; between runs the closing run (`RUN_STARTED{catch-up ..}`, the `CUSTOM`, `RUN_FINISHED` restating the open interrupts) keeps its `pendingInterrupts`. `thread-agent.mjs` reconnects from `lastEventSeq` after `shutdown` (another engine serves and has taken the run over) and stops after `thread_deleted`; a reconnect to a deleted thread is 410.

The result of a call that ran is the tool's own output, and it carries how the call came to run and who approved it in `metadata.stonetread` (`allowedBy`: `approval`, `grant` or `gate`; `approvedBy`: `{"id", "name"?}` with `approval` and `grant`), live on `TOOL_CALL_RESULT` and on the tool message in a snapshot alike; the stock client keeps it on the tool message (r06, 2026-11-16).

One finding about the output part, fixed: a card answered while a screen watched showed `answeredBy: {id, name}` (from the answering message's author), and the same card in a later join's snapshot showed `{id}` only (the question row keeps the id): two screens held different cards (r12). The snapshot now takes `answeredBy` from the answering message's author too (engine test `d6`).

---

## Surprising

1. **A snapshot does not reorder.** Held ids keep their position and new ids go to the end (1m, 3b, 3c). A snapshot that inserts an older message gives the wrong order unless the client starts empty.
2. **A snapshot removes a locally added user message** that the server has not seen yet (3f), but cannot remove a reasoning message (11g).
3. **Any successful or cancelled `RUN_FINISHED` clears `pendingInterrupts`** (7e, 10d) — including a tiny "delivery" run and replayed history. The last `RUN_FINISHED` of a stream decides.
4. **An unknown `outcome.type` is read as success** (10a), with only a console warning.
5. **`RUN_ERROR` does not reject** `runAgent()` / `connectAgent()`, does not call `onRunFailed`, and leaves the half-written message in place (4b, 4c).
6. **Replay duplicates silently**: doubled text, doubled tool arguments, two tool messages with one id (2a, 2d). No error, no warning.
7. **One stray known event between runs kills a long-lived stream** and everything after it is lost (6f); an event of an unknown type is only dropped (6i).
8. **`runAgent()` without detaching corrupts `agent.messages`** and orphans the connect stream, with no error (13a).
9. **CopilotKit runs frontend tools only when the run's stream ends** (14m), and still runs them after `RUN_ERROR` or a cancelled run (14q, 14r).
10. **CopilotKit's `connectAgent` empties messages and state on a thread's first connect** (13d) and reports a rejected stream only through `onError` (13e).
11. **CopilotKit's own runtime agents skip verification on connect** [source], so behaviour seen with a `runtimeUrl` agent does not predict what a plain `AbstractAgent`/`HttpAgent` subclass accepts.
12. **Stock `isRunning` stays `true` for as long as a connect stream is open** (12a); nodeul-web reads it as "running" in three components.
13. **Extra top-level fields are stripped** from events and messages (`author`, `createdAt`, `error`); `metadata` is the only carrier, and `metadata: null` is fatal (9c).
14. **`HttpAgent.connectAgent()` is a silent no-op** — `HttpAgent` implements no `connect()` (X5).
15. **A second `runAgent()` during a run loses the second run's messages** and flips `isRunning` to `false` while the first run still streams, with no error (15b).
