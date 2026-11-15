# 독립 검토 보고서 (원문)

설계를 쓰지 않은 검토자가 2차 제안과 스키마 2차안을 읽고 쓴 보고서의 원문. 영어다.

이 보고서는 설계를 쓰지 않은 검토자가 2026-11-15에 쓴 원문이고, 고치지 않고 그대로 둔다. 검토한 것은
2차 제안과 스키마 2차안이어서 파일 이름(`docs/architecture.md`, `docs/agent-navigator-analysis.md`)과
스키마가 지금과 다르다. 여기서 나온 것을 설계에 어떻게 반영했는지는 [설계 검토](../design/review.md)에 있고,
지금의 스키마는 3차안이다([저장부](../design/storage.md)).

Reviewed on 2026-11-15: `docs/architecture.md` (second proposal), `migrations/0001_init.sql`
(draft 2) and `docs/agent-navigator-analysis.md`. The Rust code under `crates/` was not used.

Two things were checked beyond reading:

- **Database behavior**, on the MySQL 9.7.4 container (`REPEATABLE-READ`,
  `innodb_lock_wait_timeout=50`, `wait_timeout=28800`), in a scratch database `st_review` loaded
  from the draft schema. Thirteen experiments, E1 to E13, are in [Appendix A](#appendix-a-experiments)
  with their SQL and output. `st_review` has been dropped.
- **Standard client behavior**, in the installed `@ag-ui/client` 1.0.2
  (`nodeul-web/node_modules`), whose source map carries the TypeScript sources. The lines relied on
  are in [Appendix B](#appendix-b-what-the-standard-client-does).

No file in the repository was changed.

## How to read this

Severity:

- **Blocks implementation**: it changes the schema, the `Store` contract or the stream protocol, so
  it has to be settled before those are written. Implemented as the document reads, it fails.
- **Must fix before production**: it can be built as written and passes a single-process test. It
  fails under the conditions named.
- **Worth noting**: smaller, or outside what the document claims.

Certainty is **certain** when an experiment or the client source shows it, or when it follows
directly from a sentence in the document. It is **plausible** when it depends on an implementation
choice the document leaves open. Each plausible finding says what would confirm it.

## Findings at a glance

| # | Finding | Severity | Certainty |
| --- | --- | --- | --- |
| 1 | A client that reconnects in the middle of a run cannot continue with `After(n)` | Blocks implementation | Certain (client source) |
| 2 | The `attempt` fence protects `st_runs` only; a stale process still writes events | Blocks implementation | Certain (E1) |
| 3 | Nothing owns starting a queued run, so a run can wait forever | Blocks implementation | Certain (E7, and by reading) |
| 4 | "One queued run per agent" collides with interrupts and drops request data | Blocks implementation | Certain (E4, client source) |
| 5 | `RUN_FINISHED` is written outside the transaction that finishes the run | Blocks implementation | Certain as written |
| 6 | State and activity changed during a run have no durable home | Blocks implementation | Certain from the schema |
| 7 | One tick transaction for every run on a pod: one bad thread fails or stalls all of them | Must fix | Certain (E8, E10, E12) |
| 8 | Lease time: session time zones, no local deadline, take-over after a database outage | Must fix | Certain (E2) and by construction |
| 9 | Two answers to two interrupts of one run can leave it never resumed | Must fix | Certain for the usual code shape (E3) |
| 10 | Taking a run over: finished answers are re-requested, `lost` calls are repeated, no limit on attempts | Must fix | Certain / plausible, per part |
| 11 | A message stored between a tool call and its result breaks the next model request | Must fix | Plausible; one request to Qwen Cloud confirms |
| 12 | Compaction is stored per thread, the context is built per agent | Must fix | Certain from the schema |
| 13 | A finished run's digest can fail to reach a later run | Must fix | Plausible; depends on how "not yet delivered" is computed |
| 14 | The outbox delivers twice in the normal case and has no rule for failing or slow observers | Must fix | Certain as written |
| 15 | Two delivery paths in the hub can skip or reorder events; polling cost grows with open threads | Must fix | Plausible (hub) / certain (E11) |
| 16 | Pruning deadlocks with the tick, can leave a silent gap, and the log is 20 times the transcript | Must fix | Certain (E5) |
| 17 | Deleting a thread while a run is in it | Must fix | Certain (E8, E13) |
| 18 | Cancellation: stored text differs from shown text, queued runs, tools that keep going | Must fix | Certain as written |
| 19 | Deadlocks are an ordinary result of these statements and need one handling rule | Must fix | Certain (E3, E5, E6, E9) |
| 20 | Other clients do not see the message that started a run; O7 and O8 are not met | Must fix | Certain (client source, by reading) |
| 21 | Provider tool-call ids are used as a unique key | Worth noting | Plausible |
| 22 | Usage of interrupted model responses is never recorded | Worth noting | Certain |
| 23 | Subagents (R10) have no design | Worth noting | Certain |
| 24 | The standard client sends its whole message list with every run | Worth noting | Certain (client source) |
| 25 | `run_key` is client-chosen and unique across all threads | Worth noting | Certain from the schema |
| 26 | `MESSAGES_SNAPSHOT` at take-over: what the client keeps, and its size | Worth noting | Certain (client source) |

What held up when checked: sequence numbers taken under the thread row lock are gap-free and
commit in order, as long as every writer uses the counter and rolls the whole transaction back on
any error (see finding 7 for the exception); a guarded `UPDATE st_runs … WHERE attempt = ?`
changes nothing after a take-over (E1); the two unique indexes refuse a second running run and a
second queued run of one agent (E4, E6).

---

## Blocks implementation

### 1. A client that reconnects in the middle of a run cannot continue with `After(n)`

**What breaks.** `After(n)` gives a returning client the events after n. The standard client
builds a new verifier for every `connectAgent()` call, and a new verifier refuses any first event
other than `RUN_STARTED` or `RUN_ERROR` (Appendix B, items 1 and 2). A reconnect that lands inside
a run therefore ends in an error. Reconnecting inside a run is exactly what a pod death, a deploy
or a network blip produce, so the client half of R12, O4 and O9 does not work as drawn. The
document lists this rule itself (constraint 2) but applies it only to out-of-run events.

**Scenario.**

1. Run R starts in thread T: seq 100 `RUN_STARTED`, 105 `TEXT_MESSAGE_START(m1)`, 106 to 120
   `TEXT_MESSAGE_CONTENT(m1)`. Client C, attached to pod 1, has applied everything through 120.
2. Pod 1 dies. C's stream ends. `ThreadAgent` calls `connectAgent()`, and its `connect()` asks pod
   2 for `/threads/T/events?after=120`.
3. Pod 2 sends seq 121, a `TEXT_MESSAGE_CONTENT(m1)`.
4. The new verifier throws `First event must be 'RUN_STARTED'`. The pipeline ends through
   `onError`, `isRunning` becomes false, and the rest of the run is not shown.

If the server instead rewinds to seq 100 to satisfy the verifier, the reducer finds m1 already in
the client's list, reuses it, and appends every delta a second time (Appendix B, item 3). The text
is doubled.

Two more gaps in the same sketch:

- **`this.lastSeq` has no source on the standard path.** The standard SSE parser ignores `id:`
  (Appendix B, item 4). `runAgent()` "as standard" never learns a sequence number, so after a run
  received over POST the cursor is stale, and the next `connect(after=lastSeq)` replays events the
  client already applied.
- **One client cannot watch and send.** The agent object has one pipeline slot (Appendix B, item
  5). A client watching a run through `connect()` that sends a message must drop that stream to
  call `runAgent()`. Its new run is queued behind the running one, and the POST stream carries
  "that run's events" only. The rest of the run it was watching reaches it by no path.

**Severity.** Blocks implementation. It changes the subscribe protocol and what "웹에서 바뀌는 것은
클래스 하나" has to contain.

**Certainty.** Certain. Read from `@ag-ui/client` 1.0.2. The document says the web has not been
attached yet; attaching it and cutting the connection mid-answer reproduces step 4.

**Smallest fix.**

- Make every attach start at a run boundary, which `Snapshot(s)` already does. When a client
  attaches while a run is in progress, replay that run from `first_event_seq`, and have the client
  drop that run's messages first (reset to the snapshot). Keep `After(n)` only for an n at or after
  the last `RUN_FINISHED` or `RUN_ERROR`. The server can tell by comparing n with the running run's
  `first_event_seq`, and answers "resynchronize" otherwise.
- Put the sequence number in the event JSON, or read `id:` in `ThreadAgent`'s own SSE reader.
- Have `ThreadAgent.run()` start the run with POST and then read the thread stream until that run's
  `RUN_FINISHED`. Then there is one cursor and one stream, and a queued sender keeps seeing the run
  in front of it.

### 2. The `attempt` fence protects `st_runs` only; a stale process still writes events

**What breaks.** "모든 쓰기는 자기 `attempt`가 아직 유효한지 확인한다" has a column to check against
only in `st_runs`. Events, messages, tool calls and interrupts carry no attempt. Checking by
reading the run row first does not help: under REPEATABLE READ the read comes from the
transaction's snapshot, and at any isolation level a check that takes no lock can be overtaken
before the write.

**Scenario** (E1).

1. Pod 1 runs R (attempt 1) and opens a tick transaction. It reads `attempt` = 1.
2. Pod 1 stalls for longer than the lease.
3. Pod 2 claims R (attempt 2) and writes the event that closes what pod 1 left open: seq 1.
4. Pod 1 resumes inside its transaction and reads `attempt` again. It still sees 1. It writes its
   text event, seq 2, and commits.
5. Every client receives pod 2's `TEXT_MESSAGE_END` and then pod 1's `TEXT_MESSAGE_CONTENT` for a
   message that is closed. The verifier rejects it (`No active text message found`), on every
   client of the thread. The same hole lets a stale process store a tool result or an assistant
   message after the new process has moved on.

**Severity.** Blocks implementation. It decides the shape of every write in the `Store` contract.

**Certainty.** Certain for the read-then-write shape (E1). E1 also shows the shape that works: the
guarded `UPDATE st_runs … WHERE attempt = 1` changed 0 rows.

**Smallest fix.** One rule in the contract: every transaction that writes for a run begins with
`UPDATE st_runs SET <counter> = <counter> + 1 WHERE id = ? AND attempt = ? AND status = 'running'`
and stops if no row changed. An `UPDATE` reads the latest committed row and takes the row lock that
a take-over needs too, so the two cannot interleave. Make the statement change a value, so the
row count does not depend on the client's found-rows setting; the flush counter of finding 7 serves.
Add the E1 interleaving as a contract test.

### 3. Nothing owns starting a queued run, so a run can wait forever

**What breaks.** A queued run is started by one of two processes: the one that received the
request ("이 thread에 도는 run이 없으면 바로 시작") or the one that finished the previous run ("이
thread에 줄 선 run을 시작"). If neither does, nothing else will. A queued run has no lease
(`lease_until` NULL), and the lease scan looks only at running runs.

**Scenario A, a process stops between two writes.**

1. Thread T, one person and agent A. Run R1 is running on pod 1. The person sends a second
   message; R2 is recorded as queued.
2. Pod 1 commits the transaction that finishes R1 and dies before it starts R2 (the document
   places the observer call between those two steps, which widens the window).
3. R2 stays queued. The person writes again: "같은 agent가 이미 줄 서 있으면 새 메시지는 쌓이기만
   하고", so no start is attempted. A never answers in T again. In a thread with a second agent,
   R2 is released only when some other agent's run happens to finish there.

**Scenario B, a race with no failure** (E7).

1. R1 (agent A) is running in T on pod 1. Pod 2 receives a request for agent B and, in one
   transaction, looks the thread up, stores the message and records R2 as queued.
2. Pod 1 finishes R1 and looks for a waiting run. R2 is not committed yet; it finds none.
3. Pod 2, still in its transaction, checks whether a run is running. Its snapshot was fixed by the
   thread lookup, so it still sees R1 running, leaves R2 queued and commits.
4. R2 is queued, nothing runs in T, and no process knows.

**Scenario C.** "개수 제한은 설정": a pod at its limit cannot start the run it just queued or
finished into, and no other pod is told.

**Severity.** Blocks implementation. The contract needs a query that finds startable runs.

**Certainty.** A is certain from the document's own step order. B is certain for a request
handled in one REPEATABLE READ transaction that reads before it checks (E7). C follows from having
a limit.

**Smallest fix.** Add a sweep to every pod, on the timer that scans leases: queued runs whose
thread has no running run, oldest first, each started by attempting the transition and letting
`uq_runs_one_running` decide. The request path and the finish path stay as fast paths. Never decide
"something is running" by reading; attempt the `UPDATE` and treat a duplicate-key error as "wait".

### 4. "One queued run per agent" collides with interrupts and drops request data

**What breaks.** Two things. A run that waits for agent X while X's approval is open either starts
when it must not, or blocks the answer to that approval. And a request absorbed by a run that is
already queued loses everything it carried except its message.

**Scenario 1** (E4).

1. Thread T. Agent A's run R1 is running. A second request for A arrives (another person's
   client, or nodeul calling A from another thread); R2 is queued.
2. R1 calls `send_mail`, the gate asks for approval, R1 ends `interrupted`.
3. The process that finished R1 starts what waits, which is R2. There are two ways to go on:
   - **(a) R2 starts.** A now answers a new message while its approval is open, which the analysis
     (section 4) says must not happen. R2's request contains the `send_mail` call with no result,
     so the design puts in a stand-in result and the model carries on as if the question were
     settled. When the person approves later, the resuming run sends the mail and stores the real
     result after R2's messages. E4 ends in this state: run 31 running with one open approval.
   - **(b) The framework holds R2 back.** The person approves. The resuming run is "recorded as
     queued" first, and the insert fails:
     `Duplicate entry '3-A' for key 'st_runs.uq_runs_one_queued'`. If resolving the interrupt and
     inserting the run are separate transactions, the approval is used up and nothing resumes.

**Scenario 2.** Agent B is running in T. Person U1 mentions A; R2 is queued with initiator U1 and
U1's client tools. Person U2 mentions A; nothing is created. R2 later answers both, and tools that
check `initiator` (R8, connector tools) act with U1's authority on U2's instruction. What U2's POST
receives is not defined: its `runId` never becomes a run.

**Scenario 3, the approval card disappears on live clients.** The standard client keeps the open
interrupts of a thread as "those of the last run that finished": every `RUN_FINISHED` replaces
`pendingInterrupts`, with an empty list unless that run ended in an interrupt (Appendix B, item
10). The web draws approval cards from that list and uses it to decide whether a message may start
a run (`conversation.tsx:82`, `thread-agents.ts:220`).

1. Agent A's run ends `interrupted`. Every client shows the approval card.
2. Another run in T starts and finishes with success: agent B's, which waited in the queue
   (decision B), or A's own R2 from scenario 1.
3. Every attached client sets `pendingInterrupts` to an empty list. The card is gone, and the next
   message from that client starts a plain run with no `resume`.
4. `st_interrupts` still has the approval pending. A client that reloads gets it from the snapshot
   and shows the card. Live and reloaded clients disagree, and live ones cannot answer.

**Severity.** Blocks implementation. It changes the unique index or what a run's `request` means.

**Certainty.** Certain (E4 for scenario 1; scenario 2 follows from `request` and `initiator` being
single values on the run; scenario 3 from the client and web source).

**Smallest fix.**

- Make resuming a property of what is stored in the thread, not of a second run row. An answer
  writes onto the interrupt (the columns exist) and creates a run only if that agent has none
  queued. Any run of agent X begins by executing X's resolved, not yet executed tool calls, then
  reads new messages.
- The queue skips X's waiting run while X has a pending interrupt or an unanswered client tool call
  in the thread. Other agents' runs proceed.
- For merged requests, either add `initiator` to `uq_runs_one_queued` so that requests from
  different people are not merged, or record the initiator per input message and define what a
  merged run passes to tools. Return the id of the absorbing run to the absorbed request.
- For scenario 3, `ThreadAgent` keeps the thread's open interrupts itself (from the snapshot, from
  each `RUN_FINISHED` that carries interrupts, closed by the `TOOL_CALL_RESULT` of their tool
  calls) and writes them back to `pendingInterrupts` after every `RUN_FINISHED`.

### 5. `RUN_FINISHED` is written outside the transaction that finishes the run

**What breaks.** The document's order is "run 종료, 요약, 승인을 한 트랜잭션으로 저장 → RUN_FINISHED".
Between the two the run is finished in `st_runs` and unfinished in the event log, and the thread is
free for the next run.

**Scenario 1, a process stops between two writes.** Pod 1 commits the finishing transaction and
dies before its next tick. The run is not `running`, so no pod takes it over, and nobody ever
writes `RUN_FINISHED`. Attached clients show "작업 중" until they reload. When the next run starts,
they receive `RUN_STARTED` while their verifier still has the old run open and fail with
`Cannot send 'RUN_STARTED' while a run is still active`.

**Scenario 2, two healthy pods.**

1. Pod 1 commits the finishing transaction of R1. `RUN_FINISHED` waits for pod 1's next tick.
2. Inside that tick a request for T reaches pod 2. Nothing is running, so pod 2 starts R2 at once
   and its tick writes `RUN_STARTED(R2)` as seq 201.
3. Pod 1's tick writes `RUN_FINISHED(R1)` as seq 202.
4. Every client of T fails as in scenario 1, and the stored log is permanently out of order.

There is also a conflict with finding 2: once the status has changed, a fence on
`status = 'running' AND attempt = ?` refuses pod 1's own `RUN_FINISHED` write.

**Severity.** Blocks implementation. It sets the signature of "finish a run" in the contract.

**Certainty.** Certain as the document orders the steps. If the arrow only meant "then sent", the
document should say that the event is inside the transaction.

**Smallest fix.** The finishing transaction contains the remaining events, `RUN_FINISHED`,
`last_event_seq`, the status, the digest, the interrupts and the outbox row. The mirror rule at the
start: a process that takes a run over writes `RUN_STARTED` only if `first_event_seq IS NULL`.

### 6. State and activity changed during a run have no durable home

**What breaks.** `st_threads.state` is "as the last finished run left it". Changes made during a
run exist as `STATE_DELTA` events and in the running pod's memory. An activity's content is the one
thing "rewritten" in `st_messages`, and the document does not say when. Both choices fail
somewhere.

**Scenario 1, take-over loses finished steps.**

1. Run R, step 1: the tool `write_doc` adds section 1 to the shared document. Clients apply the
   `STATE_DELTA`. The tool result "wrote section 1" is stored.
2. Step 2 is in progress when the pod dies.
3. The new pod loads `st_threads.state`, which has no section 1, and continues. Its later deltas
   are computed against a document without section 1. Clients apply them to a document with it; a
   patch that does not fit is dropped with a console warning (Appendix B, item 6).
4. At the end the pod's version is stored. Live clients and a reloaded client show different
   documents, and the transcript says section 1 was written. The table of what is never lost names
   "끝난 단계의 메시지와 도구 결과"; state changed by a finished step is lost.

**Scenario 2, a late joiner applies changes twice.**

1. Run R1 creates a plan activity P and ends `interrupted`. After approval, R3 continues and
   patches P: `add /steps/-`.
2. If P's row is rewritten when the patch is made, a client that joins now gets P in the snapshot
   with the new step, then replays R3 from `first_event_seq` and applies `add /steps/-` again. The
   plan shows the step twice. "겹치지도 빠지지도 않는다" holds for messages a run creates, not for a
   row an earlier run created and this run changes.
3. If P's row is rewritten only when the run ends, scenario 1 applies to activities.

**Severity.** Blocks implementation. It decides what the snapshot reads and what a take-over
loads.

**Certainty.** Certain from the schema comments and the take-over description, which restores
messages only.

**Smallest fix.** Keep one rule: rows a snapshot reads (`st_threads.state`, an activity's content)
change only in the finishing transaction. A process that takes a run over rebuilds the working
copies by folding that run's own `STATE_*` and `ACTIVITY_*` events from `first_event_seq`. The
events are durable and are exactly what clients applied. No schema change; it needs the events of a
running run never to be pruned (finding 16).

---

## Must fix before production

### 7. One tick transaction for every run on a pod: one bad thread fails or stalls all of them

**What breaks.** The tick writes the events of all the pod's runs in one transaction. Five
separate problems follow.

**(a) One failing thread fails the batch** (E8). Thread t8 is deleted while a run is in it. The
tick's multi-row insert carries events for t8 and t9 and fails as a whole with error 1452. The
event for t9 is not stored. If the code retries the same batch, it fails forever and no run on the
pod makes output. MySQL also leaves the transaction open after a failed statement: in E8 the
counter update had succeeded, the script went on to COMMIT, and t9 ended with `event_seq = 1` and
no event row. That is a permanent gap, which the design says a reader never sees.

**(b) A process that goes silent inside a tick holds its locks** (E10).

1. Pod 1 sends the first statements of a tick (fence on the run row, counter on the thread row)
   and then its node loses power or network. No TCP reset reaches the database.
2. The server keeps the transaction open, with both rows locked, until it notices. With this
   server's settings that is `wait_timeout`, 8 hours (or the operating system's TCP keepalive,
   about 2 hours with Linux defaults).
3. Fifteen seconds later pod 2 tries to claim the run. In E10 the claim waited for the lock and
   failed with error 1205; a person's message to the same thread waited too. With the default lock
   wait of 50 seconds every attempt costs 50 seconds.
4. The run is not taken over. R12 fails for the failure it exists for. A killed process is not
   affected (the kernel closes the socket and the server rolls back); a lost node, a partition or a
   frozen process is. The chance per incident is the share of time a pod spends inside a tick
   transaction, and it applies to every run in that batch at once.

**(c) A commit whose result is unknown.** The connection drops while COMMIT is in flight. If the
pod writes the batch again and the first commit had succeeded, every client receives the same text
twice. If it does not and the commit had failed, the text has a hole, possibly a missing
`TEXT_MESSAGE_END`.

**(d) Overlapping ticks reorder text** (E12). If a tick is still open when the next fires on
another connection, the later tick can take a thread's sequence number first. E12 stored "lo" as
seq 1 and "Hel" as seq 2.

**(e) One lock wait stalls everything.** In E8 the tick waited 0.49 s for the delete of t8 (a
400,000-event thread deletes in 0.77 s on this machine), and t9's events waited with it. A lock
left behind as in (b) costs a full lock wait. If lease renewal shares the transaction or the
connection, every lease on the pod lapses meanwhile.

**Severity.** Must fix before production. Parts (a) and (c) touch the `Store` contract.

**Certainty.** (a), (b), (d) and (e) are certain (E8, E10, E12). (c) is certain by construction;
killing the connection during COMMIT in a test confirms it.

**Smallest fix.** Keep the batching and add:

- A per-run flush counter in `st_runs`, raised by the guarded `UPDATE` of finding 2 with the
  expected old value in the `WHERE`. A repeated batch then changes 0 rows and is recognized, which
  settles (c); the same statement is the fence.
- Send a tick as one round trip with COMMIT included (multi-statement or a stored procedure), so
  the server never holds locks while waiting for the client. This is also the shape the
  document's measurement used; with one round trip per statement the measured times do not apply.
- On these connections set `innodb_lock_wait_timeout` to 1 or 2 seconds and `wait_timeout` to
  about twice the lease.
- On any error roll the whole transaction back, then retry thread by thread and drop the run whose
  thread or run row is gone.
- One flush at a time per pod. Renew leases on another connection.

### 8. Lease time: session time zones, no local deadline, take-over after a database outage

**What breaks.**

**(a) `NOW(6)` depends on the session** (E2). `DATETIME` stores no zone and `NOW(6)` returns
session-local time. The document allows StoneTread to share a database, and so possibly a
connection pool, with the application.

1. Pod 1, on a UTC session, renews its lease: `lease_until` = 08:28:28.
2. Pod 2's session has `time_zone = '+09:00'`. Its `NOW(6)` is 17:28:13, the lease looks 9 hours
   old, and its claim takes the run a moment after pod 1 renewed it.
3. The lease pod 2 writes is 17:28:28. To any UTC session it stays valid for 32,414 seconds. If
   pod 2 dies, nobody takes the run over for 9 hours.

**(b) The holder has no deadline of its own.** "임대 시각은 DB의 시계로만 비교한다" covers the
process that claims. The holder learns it lost the run only at its next write.

1. Pod 1 passes the fence and marks `send_mail` as running.
2. Before the tool starts, pod 1 freezes for 20 seconds (CPU throttling, a stopped process, a
   stalled node).
3. Pod 2 takes the run over, records the call as `lost`, and tells the model.
4. Pod 1 thaws and runs the tool. The mail goes out. The stored record says the result is unknown,
   and the model may call the tool again.

**(c) An outage longer than the lease hands healthy runs around.** The database is unreachable
for 16 seconds. Every lease lapses. When it returns, whichever pod scans first claims the runs of
pods that are alive and working. Each claim discards a model response in flight and records
in-flight tool calls as `lost` although they are executing normally on the original pod.

**Severity.** Must fix before production.

**Certainty.** (a) certain (E2). (b) and (c) certain by construction.

**Smallest fix.**

- Use `UTC_TIMESTAMP(6)` in every lease statement and for the column defaults (E2 shows it is the
  same in both sessions), or set and assert the session time zone on every connection.
- The holder keeps a deadline on its own monotonic clock: the time it sent its last successful
  renewal plus the lease, less a margin. It checks the deadline before starting a tool and before
  a model request, and stops the run locally when it has passed. For a tool that must not repeat,
  pass `tool_call_key` to the tool as an idempotency key; that is the only complete protection.
- A pod claims other pods' runs only after its own database calls have succeeded without a break
  for one full lease period, and only leases expired by more than a grace margin.

### 9. Two answers to two interrupts of one run can leave it never resumed

**What breaks.** A run can end with several interrupts, and `runtime.answer` takes several
answers. The document guards each interrupt (`WHERE status = 'pending'`) but not the decision to
start the resuming run. From the web, the standard client makes one request cover every open
interrupt (Appendix B, item 10), so two screens send the same full set and one wins. The case
below needs answers that arrive one interrupt at a time, which `runtime.answer` allows and which
the analysis expects: an action through a connector is to need its owner's approval as well as the
asking person's (section 8), so one run waits for two people.

**Scenario** (E3, third form).

1. Run 20 ended with interrupts i1 (for the person who asked) and i2 (for the connector's owner).
   A answers i1 and B answers i2 at the same moment.
2. Each transaction looks its interrupt up by key, resolves it, and counts what is still pending
   for run 20. Each sees the other's interrupt as pending.
3. Neither creates the resuming run. Both interrupts are resolved, `resumed_run_id` is NULL, and
   the run is never resumed. Both clients were told their answer was accepted.

The outcome depends on the shape of the code. With `INSERT … SELECT` over the interrupts, one
answer died in a deadlock and was rolled back. With no read before the update, it worked.

Two neighbors of the same problem: if resolving and creating the run are separate transactions, a
process that stops between them uses the approval up and resumes nothing; and the client whose
answer loses needs something to attach to, since the standard client expects a run's stream from
its POST.

**Severity.** Must fix before production. It belongs in the contract for "answer".

**Certainty.** Certain for the lookup-then-count shape (E3).

**Smallest fix.** The answer transaction first locks the interrupted run's row
(`SELECT … FOR UPDATE`), then resolves, then counts, then creates the resuming run, all in one
transaction. Add interrupted runs with no pending interrupt and no resuming run to the sweep of
finding 3. Define a partly applicable answer set as all or nothing.

### 10. Taking a run over: finished answers are re-requested, `lost` calls are repeated, no limit on attempts

**(a) A run whose answer is complete is asked again.** "가져간 pod는 thread의 메시지로 context를
다시 만들고 반복을 잇는다."

1. The model has finished its answer and the message is stored. The run is waiting for the paced
   text to go out, which takes seconds at 40 characters a second.
2. The pod dies, or receives the signal to stop and releases its leases at once.
3. The new pod builds the request, which now ends with the run's own assistant message, and sends
   it. The project's notes on Qwen Cloud record that a request ending on an assistant message is
   refused with 400.
4. The person saw a complete answer, then an error.

Fix: derive the position from stored rows. If the run's last stored message is an assistant
message without tool calls, go straight to finishing. Certain as written.

**(b) A `lost` call is repeated by the model.** Decision D (가) keeps the framework from running a
call twice. It does not keep the model from asking again once told "result unknown", with a new
call id. For a gated tool the person is asked to approve the same mail a second time, with nothing
to show that the first may have gone out. Fix: for a tool with a gate, turn a `lost` call into an
interrupt that says so and asks whether to run it again, using the existing interrupt path.
Plausible; depends on the model.

**(c) Every deploy produces `lost` calls.** "pod는 종료 신호를 받으면 임대를 바로 내려놓는다." A
tool that runs for 40 seconds, on a fleet of six pods restarted a minute apart: a run with several
such calls is handed over up to six times, and each time the call in flight becomes `lost`. Fix: on
the signal, stop starting runs, let each run reach its next stored step boundary, then release;
release at once only at the end of the grace period. Certain as written.

**(d) No limit on `attempt`.** A run that makes its process die is taken over, kills the next
process, and so on through the fleet. Each death also costs every other run on that pod its step
in progress. Triggers: a tool result too large for memory; a stored message the context builder
cannot handle; the take-over's own `MESSAGES_SNAPSHOT` exceeding `MEDIUMTEXT` (finding 26). A run
that can never finish also blocks its thread's queue for good. Fix: past a set `attempt`, mark the
run failed with an error code and write `RUN_ERROR`. Certain: nothing in the design stops it.

**Severity.** Must fix before production.

### 11. A message stored between a tool call and its result breaks the next model request

**What breaks.** Messages are ordered by `seq`, and anyone can write to the thread while a tool
call is open. The analysis states that this happens: "새 메시지는 thread에 쌓이고, 승인에 답한 뒤의
run이 함께 읽는다".

**Scenario.**

1. Run R1 stores an assistant message with the call `send_mail` (seq 5) and ends `interrupted`.
2. While the approval is open, the person writes two messages. The web adds them to its local
   list only (`thread-agents.ts:216` to `220`: no run is started while an approval is open).
3. The person approves. The resuming request carries the client's whole message list, so the
   server stores the two messages now (seq 6 and 7). The run then executes the tool and stores the
   result (seq 8).
4. The next request is built in order: assistant with `tool_calls` (5), user (6), user (7),
   tool (8). OpenAI-compatible services require a tool message to follow the assistant message
   that called it; the request is refused with 400, in this run and in every later run of this
   agent in the thread.

The same order arises without an interrupt when a person writes during a long tool call; the
running run does not see it (`input_through_seq`), the next run does. `keep_recent(20)` can cut
between a call and its result in the same way.

**Severity.** Must fix before production.

**Certainty.** Plausible. The stored order is certain with the web as it is; whether Qwen Cloud
refuses it is not in the project's notes (they record only the rule about the last message). One
request with that order confirms it.

**Smallest fix.** When building a request, treat an assistant message and the results of its tool
calls as one unit: emit the results directly after it and move anything stored in between to after
the unit. Never place a compaction boundary inside a unit.

### 12. Compaction is stored per thread, the context is built per agent

**What breaks.** `st_compactions` is keyed `(thread_id, through_seq)` and has no agent. The
request is built per agent: own messages as assistant, others' as named user messages, others'
tool calls and reasoning left out, hidden messages only for their audience.

**Scenario.**

1. Thread T has agents A and B. A's run crosses the threshold and writes a summary of the first
   200 messages, made from A's view.
2. B's next run uses that summary in place of those messages. It contains what A's hidden messages
   said, which breaks "숨은 메시지는 그 agent만 읽고". It does not contain B's own tool calls and
   results, which A's view left out. B has forgotten its own work.

**Severity.** Must fix before production. It is a schema change, so cheapest to make now.

**Certainty.** Certain from the schema and the context rule.

**Smallest fix.** Add `agent_key` to `st_compactions` and to its unique key, and build each summary
from that agent's view.

### 13. A finished run's digest can fail to reach a later run

**What breaks.** "1과 2 사이에 틈이 없다" is true of when the digest is stored. `RecentRuns` must
also decide which digests thread B has "아직 전하지 않은", and the document does not say how. Reading
every finished run of the agent in the project at every run start grows without bound, so an
implementation will keep a position. Both obvious positions lose digests.

**Scenario 1, position by run id.** Run 10 (thread A, long) was created before run 11 (thread C,
short). Run 11 finishes. A run of the agent starts in B, delivers 11 and remembers 11. Run 10
finishes. The next run in B asks for ids above 11. Run 10's digest is never delivered, with no
error.

**Scenario 2, position by `finished_at`.** Run X sets `finished_at` to .100 inside its finishing
transaction and commits at .300, having waited for a lock. A run in B starts at .200, sees run Y
(.150) and remembers .150. X becomes visible with .100 and is never delivered.

**Scenario 3, an application that remembers what it returned.** The `ContextSource` marks digests
as delivered in its own tables. The pod dies after it returns and before the hidden messages are
stored. The take-over calls it again and gets nothing.

**Scenario 4, a resumed run.** "Send the report to Kim" ends `interrupted`; the approval starts a
resuming run whose request is `{"approved": true}`. A digest cut from "요청과 답" of that run reads
"요청: (승인) / 답: 보냈습니다". Whether interrupted, failed and cancelled runs write a digest is not
stated: a fact told in a run the person then cancelled does not reach B.

**Severity.** Must fix before production (R6).

**Certainty.** Plausible. Scenarios 1 to 3 depend on implementation choices the document leaves
open; scenario 4 follows from the digest rule as written. A test that finishes two runs out of
creation order confirms 1.

**Smallest fix.** Compute "not yet delivered" by key: a hidden message `digest:<run_key>` not
present in B. Bound the search by `finished_at` later than the start of the agent's previous run in
B less a margin longer than the lock wait timeout, or by the newest N for the first run in a
thread. State that a `ContextSource` must not record anything. Cut a resumed chain's digest from
its first request (follow `parent_run_id`) and its last answer, and say which end states write one.

### 14. The outbox delivers twice in the normal case and has no rule for failing or slow observers

**What breaks.**

**(a) Two deliveries when nothing failed.** The finishing transaction inserts the row with
`claimed_until` NULL, and the finishing pod then calls the observers itself. Another pod's sweep,
which must exist for the crash case, sees an unclaimed row and delivers it too. Every run produces
two "작업 완료" feed items unless the application removes duplicates.

**(b) A slow observer runs twice at the same time.** An observer that updates memory with a model
call takes 60 seconds. The claim runs out, a second pod starts the same observer for the same run
while the first is still working. "두 번 불려도 괜찮게" is usually written for one call after
another; check-then-insert in the application fails when both run together.

**(c) One failing observer repeats the others.** With `observers=[feed, memory]`, `memory` raises.
The row stays ("deleted once every observer has returned"), and each retry calls `feed` again.
`attempts` counts and nothing uses it: no delay and no limit.

**(d) Observers stand between a finished run and the next one.** The order is "RunObserver를
부른다 → 이 thread에 줄 선 run을 시작". An observer that never returns blocks the thread's queue.

**(e) No order.** Run 2's observer can complete before run 1's. An observer that writes "latest
state" writes the older one last.

**Severity.** Must fix before production.

**Certainty.** (a) certain given the default NULL and any sweep. (b) to (e) certain as written.

**Smallest fix.** Insert the row already claimed by the finishing process. Extend the claim while
observers run. Record which observers have completed (a row per run and observer, or a list in the
row). On failure push `claimed_until` forward by a growing delay; past a limit stop and keep the
row for inspection. Start the next queued run without waiting for observers. Document that order
across runs is not guaranteed.

### 15. Two delivery paths in the hub can skip or reorder events; polling cost grows with open threads

**What breaks.**

**(a) A subscriber that joins while a batch is pushed.** Client C subscribes on the writing pod
with a cursor of 120. The hub reads 121 to 130 from the database. Before C is added to the
thread's subscriber list, a tick commits 131 to 133 and pushes them to the subscribers present. C
receives 121 to 130 and then 134. Adding C first instead gives it 131 to 133 before 121 to 130.

**(b) A second writer on a thread the pod writes itself.** "같은 pod의 구독자는 방금 쓴 묶음을 바로
받는다." During a take-over with the old pod still alive (finding 2), or in the cross-pod order of
finding 5, another pod's events sit between this pod's batches. Pushed batches reach local
subscribers without them.

**(c) Polling cost** (E11). "구독자가 보는 thread들의 순번을 tick마다 한 번의 조회로 확인." The
document measured 50 threads. Measured here, server side only, per poll: 50 threads 1.2 ms, 1,000
threads 4.7 ms, 10,000 threads 24.6 ms, 50,000 threads 184 ms. At 10,000 open threads a pod spends
a quarter of every tick, and a quarter of a database core, on threads where nothing is happening.
At 50,000 the poll is longer than the tick. With decision F (가), an open tab is an open
subscription. With F (나) only threads with a run in progress are watched, and the cost stays
small.

**Severity.** Must fix before production.

**Certainty.** (a) and (b) plausible; the hub is not specified. A test that subscribes during a
burst confirms (a). (c) certain.

**Smallest fix.** One rule for the hub: each subscriber has a cursor and receives an event only if
its seq is the cursor plus one; anything else makes the hub read from the database after the
cursor. Pushed batches are then only a shortcut. For polling, poll at tick rate only the watched
threads that have a running run (one indexed read of `st_runs`), and the rest once a second or
slower.

### 16. Pruning deadlocks with the tick, can leave a silent gap, and the log is 20 times the transcript

**What breaks.** Pruning is "not yet"; only `event_floor` exists. Three things to settle before it
is written.

**(a) Deadlock with the tick** (E5).

1. The pruner deletes a thread's events up to its newest one, which locks the end of that thread's
   range in the index.
2. A tick takes the thread row and tries to insert the next event. It waits for the pruner.
3. The pruner updates `event_floor` on the thread row. It waits for the tick. Deadlock; in E5 the
   tick was the victim and lost its batch.

Pruning up to seq 50 of 100 did not collide. The collision needs the delete to reach the newest
event, which is the normal case for an old, idle thread at the moment someone writes in it again.

**(b) A silent gap for a slow reader.** A subscriber's cursor is 50. The pruner raises the floor
to 80. The pod's next read, `seq > 50`, returns 81 onward. Nothing fails; the client is missing 30
events.

**(c) What must not be pruned.** The events of a running run (a late joiner replays it from
`first_event_seq`, and finding 6 rebuilds state from them).

**(d) Size.** Measured: an event row of streamed text takes 244 bytes on disk (E8 setup). At four
characters per tick that is about 60 bytes per character, against 3 bytes for the same Korean text
in `st_messages`: 20 times. The document says in decision C that all events are kept and in the
schema that they can be pruned; one of the two has to be chosen before production.

**Severity.** Must fix before production.

**Certainty.** (a) certain (E5). (b) certain for a reader that does not compare. (d) measured.

**Smallest fix.** The pruner takes the thread row first (write `event_floor`, then delete), which
is the writers' order; it never deletes up to the tail or into a running run; it deletes in small
batches. Readers apply the rule of finding 15: if the first row returned is not the cursor plus
one, resynchronize.

### 17. Deleting a thread while a run is in it

**What breaks.** The schema supports deletion by cascade and its header lists it as verified. S7
asks for archiving. The document says nothing about a run that is in the thread.

**Scenario** (E8).

1. Pod 1 runs R in thread T. The application deletes T on pod 2. The cascade removes the run row
   and 400,000 events in 0.77 s.
2. Pod 1's tick waits for the delete, then finds no thread row and fails the insert for T, and
   with it the events of its other threads in that batch (finding 7a).
3. R's task goes on in memory: it requests the model and starts tools, with their side effects,
   for a thread that no longer exists, until a write of its own is refused. With the fence of
   finding 2, "0 rows" covers a deleted run; without it, only the foreign key stops it.
4. Subscribers of T are polled for a row that is gone. What they receive is not defined.
5. A thread created again with the same key starts at `event_seq` 0 (E13). A client that kept its
   cursor of 500 receives nothing until the new thread passes 500, then continues from 501.

**Severity.** Must fix before production.

**Certainty.** Certain (E8, E13).

**Smallest fix.** Define deletion as steps: mark the thread (`archived_at` or a deleting mark) so
no run starts; cancel or fence its active run and wait until none is running; delete children in
batches and the thread row last. A tick treats a missing run or thread as "stop this run" and keeps
the rest of the batch. Do not reuse a key, or include the thread's numeric id in the cursor.

### 18. Cancellation: stored text differs from shown text, queued runs, tools that keep going

**What breaks.**

**(a) What was stored and what was shown differ.** A message is stored when the model finishes it;
its text goes out at the paced rate afterwards.

1. The model writes 2,000 characters in 8 seconds. The message is stored.
2. At 10 seconds the person has seen 400 characters and presses stop.
3. The run closes the message and ends `cancelled`. Live clients show 400 characters. A reload
   shows 2,000, and the model's next request contains 2,000. "클라이언트가 본 것은 모두 저장된
   것이다" holds; the reverse does not, and the person believes the answer was cut short.

If the model was still streaming at the stop, the document does not say whether the partial
message is stored. If not, live clients show text that a reload does not.

**(b) A queued run.** "run을 돌리는 pod가 다음 tick에 본다." No pod runs a queued run. A person
sends a message behind a long run, then stops it; the mark is set and nothing happens. Minutes
later the run starts and answers a request that was withdrawn.

**(c) A tool that cannot be stopped.** The call is recorded `cancelled` ("중단됨") while a Python
tool finishes sending the mail. Later the model is told the call was cancelled.

**Severity.** Must fix before production.

**Certainty.** Certain as written. `max_lag` bounds the size of (a); it does not remove it.

**Smallest fix.** On cancel, send the rest of an already stored message in one event before
closing it, and store a partial message exactly as far as it was sent. Cancel a queued run by a
direct transition (`WHERE status = 'queued'`), and check the mark when a run starts. Record an
interrupted tool call as `lost` unless the tool reports that it stopped.

### 19. Deadlocks are an ordinary result of these statements and need one handling rule

**What breaks.** Four of the experiments ended in error 1213 with nothing wrong in the logic:

- **E6**: pod 1 finishes run 60 and starts run 61 in one transaction; pod 2 tries to start 61.
- **E9**: pod 2's scan `UPDATE … WHERE status = 'running' AND lease_until < NOW(6)` meets pod 1
  renewing a lease that had just lapsed. The scan locks the index entry and then the row; the
  holder locks the row and then the index entry.
- **E5**: pruner and tick.
- **E3**, first form: two answers.

In each, InnoDB picked the cheaper transaction as the victim. With other weights the victim is the
finishing transaction or the lease renewal.

**Scenario.** Pod 1's renewal is the victim in E9 and the code treats any error on renewal as
"lost the lease". It abandons a run it still holds; the run restarts its step on another pod for
no reason. Or the finishing transaction is the victim in E6 and the error is reported as the run's
failure after the answer was complete.

**Severity.** Must fix before production.

**Certainty.** Certain that the deadlocks occur (four experiments). The damage depends on the
error handling, which is not specified.

**Smallest fix.** One rule in the store: errors 1213 and 1205 mean "run the transaction again",
never "the lease is lost" and never a run failure. And avoid the shapes: claim by primary key after
a plain `SELECT` of candidates; do not start the next run inside the finishing transaction; lock
the run row before the thread row everywhere.

### 20. Other clients do not see the message that started a run; O7 and O8 are not met

**What breaks.**

**(a) The question is missing.** Clients C1 and C2 have thread T open. C1 sends "안녕". C2
receives `RUN_STARTED`, then the assistant's text. The person's message is not an AG-UI event, so
C2 shows an answer with no question until it reloads. O2 and the analysis ("한쪽에서 메시지를 보내
시작된 run이 다른 쪽에도 보인다") are met for the answer only.

**(b) Three orders for one thread.** With decision F (나), a message that starts no run travels on
the application's channel. A person writes while a run is between two steps: assistant with a tool
call (seq 5), the person's message (seq 6), tool result (7), answer (8). A live client places 6
where it arrived. A client that joins during the run gets 6 in the snapshot and then replays 5, 7
and 8 after it. A reload after the run shows 5, 6, 7, 8. O7 asks for the same stream so that this
cannot happen.

**(c) O8 has no design.** Subscribers are known to the pod they are attached to. The observer runs
on the pod that finished the run. A person watching through pod 2 is invisible to pod 1, and gets
a feed item for something they were looking at.

**Severity.** Must fix before production.

**Certainty.** (a) certain; the client's reducer has a place for it (Appendix B, item 7). (b)
follows from F (나). (c) certain: the document never mentions O8.

**Smallest fix.** Put the run's new input messages in `RUN_STARTED.input.messages`; the standard
reducer adds those it does not have. Give out-of-run messages a seq in the same log and let
`ThreadAgent`, which reads the stream before the verifier does, hand them to the page. For O8,
either a small table of who watches which thread, refreshed with the tick, or a statement that
presence is the application's.

---

## Worth noting

### 21. Provider tool-call ids are used as a unique key

`uq_tool_calls_key (thread_id, tool_call_key)` takes the id from the model provider. Qwen Cloud's
are random (`call_` plus 24 hex digits, per the project's notes). Other OpenAI-compatible servers
return `call_0`, an empty string or a repeated id. Scenario: with such a provider (R9), step 1
stores `call_0`; step 2's message with `call_0` hits the unique key and the run fails at "메시지
저장". Plausible; depends on the provider. Fix: the framework gives each call its own key and maps
it back when building requests.

### 22. Usage of interrupted model responses is never recorded

Usage arrives on the last chunk. A response cut by a take-over or by cancel has none, so no
`st_model_calls` row (S6). Scenario: a person stops every answer just before it ends and is never
charged. Certain. Fix: write the row when the request starts and fill in an estimate if the
response does not complete.

### 23. Subagents (R10) have no design

`subagent_key` and `SUBAGENT_*` exist; nothing says how a subagent runs. Scenario: the parent
calls agent B as a tool; B makes three tool calls, two with side effects; the pod dies. Is B's
work one `lost` call, or does the take-over continue inside B? Are B's messages in the thread, and
do other agents read them? Take-over, snapshot and the context rule each need an answer before the
executor is written.

### 24. The standard client sends its whole message list with every run

`HttpAgent` serializes all of `input.messages` (Appendix B, item 8). The server has to find the new
ones by key. It also has to refuse roles other than `user`, and `tool` for a pending client tool
call. Scenario: a client posts a list containing an `assistant` or `system` message with an unseen
id, and it is stored in the shared thread for every agent to read. The schema allows those roles
with `run_id` NULL.

### 25. `run_key` is client-chosen and unique across all threads

A POST retried with the same `runId` gets error 1062. Define the retry as attaching to the existing
run. A `runId` that exists in another thread fails the same way; scoping the key to the thread
avoids that.

### 26. `MESSAGES_SNAPSHOT` at take-over: what the client keeps, and its size

- The standard reducer keeps reasoning and activity messages that a snapshot does not carry,
  unless the snapshot contains at least one message of that role (Appendix B, item 9). Scenario:
  the first step is taken over while the model is thinking; no reasoning is stored yet, so the
  half-written "생각" stays on live clients next to the new one, and is absent after a reload.
- The event holds the visible thread in one row. For a long thread that is megabytes per
  take-over, replayed to everyone who joins during that run. Above 16 MB (`MEDIUMTEXT`) the insert
  fails on every attempt (finding 10d). What the snapshot contains (whole thread or the window the
  client has loaded) is not stated.

---

## Requirements against the design as written

| Requirement | State | Findings |
| --- | --- | --- |
| O2, O9 same order for every client | Broken by a stale writer, by cross-pod finish and start, and by out-of-run messages | 2, 5, 15, 20 |
| O4 replay for late or returning clients | Broken for a return inside a run | 1, 6 |
| O6 an answer shows everywhere | Answer path can strand the run | 4, 9 |
| O7 out-of-run news in the same stream | Not met under F (나) | 20 |
| O8 who is watching | No design | 20 |
| R4 stop at approval, continue from stored | Queue and concurrent answers break it | 4, 9, 11 |
| R6 digest with the run, hand to the next run | Stored correctly; delivery has holes | 13, 14 |
| R7 compaction | Wrong across agents | 12 |
| R10 subagents | No design | 23 |
| R12 take-over | Holes on both the server and the client side | 1, 2, 3, 6, 7, 8, 10 |
| S5 events kept for replay | Size and pruning unsettled | 16 |
| S7 archive, do not delete | Schema deletes | 17 |

The analysis (section 2) also asks that different agents can run together in a thread. Decision B
(가) gives that up; the document says so, so it is not listed as a finding.

## Unstated assumptions and missing pieces

Each of these has to be written down before the store contract and the executor can be
implemented. The finding that shows why is in brackets.

1. Which writes form one transaction at each stage: request (message and run), start, step,
   finish, answer. [3, 5, 9]
2. The lock order (run row, then thread row) and which errors mean "retry". [19]
3. How a process that takes a run over, or resumes one, derives where the loop stands from stored
   rows. [10a]
4. The sweeps and their intervals and batch limits: expired leases, startable queued runs, the
   outbox, interrupted runs with nothing pending, expired interrupts. A pod that dies with 200 runs
   hands all 200 to the first pod that scans unless claims are limited. [3, 9, 14]
5. What the run POST returns when the run is queued, absorbed by a queued run, or a retry. [4, 25]
6. That the snapshot is read in one consistent read. Read as separate statements, a run can finish
   in between; its messages are then in the snapshot and replayed as events.
7. Whether hidden messages stored at a run's start fall inside `input_through_seq`. If the value is
   fixed first, the run cannot read its own hidden messages.
8. That ticks do not overlap and that a pod's event buffer has a bound while the database is slow.
   [7]
9. That the holder of a lease has its own deadline. [8]
10. Whether an open interrupt blocks that agent's new runs, and who enforces it. [4]

---

## Appendix A: experiments

All in database `st_review`, loaded from `0001_init.sql`, on MySQL 9.7.4 at the default
REPEATABLE READ. Two sessions are two `podman exec … mysql` processes; `SELECT SLEEP(n)` holds one
session while the other acts. Output is trimmed to the lines that matter.

### E1. A check by reading does not stop a stale writer

Setup: thread 1; run 1 `running`, `worker='pod1'`, `attempt=1`, lease already expired.

Session A (pod 1, stale):

```sql
BEGIN;
SELECT attempt FROM st_runs WHERE id=1;                 -- start of tick
SELECT SLEEP(3);                                        -- stalled
SELECT attempt FROM st_runs WHERE id=1;                 -- re-check just before writing
UPDATE st_threads SET event_seq = event_seq + 1 WHERE id=1;
INSERT INTO st_events (thread_id, seq, run_id, event_type, payload)
  SELECT 1, event_seq, 1, 'TEXT_MESSAGE_CONTENT', '{"from":"pod1 (stale)"}' FROM st_threads WHERE id=1;
COMMIT;
BEGIN;
UPDATE st_runs SET last_event_seq = 99 WHERE id=1 AND attempt=1;   -- the guarded form
SELECT ROW_COUNT();
ROLLBACK;
```

Session B (pod 2), one second after A began:

```sql
UPDATE st_runs SET worker='pod2', attempt=attempt+1, lease_until=NOW(6)+INTERVAL 15 SECOND
 WHERE id=1 AND status='running' AND lease_until < NOW(6);
BEGIN;
UPDATE st_threads SET event_seq = event_seq + 1 WHERE id=1;
INSERT INTO st_events (thread_id, seq, run_id, event_type, payload)
  SELECT 1, event_seq, 1, 'TEXT_MESSAGE_END', '{"from":"pod2 closes what pod1 left open"}' FROM st_threads WHERE id=1;
COMMIT;
```

Output:

```
B: claimed rows                                             1
A: attempt seen at start of tick                            1
A: attempt re-checked just before writing (plain SELECT)    1
A: committed
A: rows changed by guarded UPDATE ... WHERE attempt=1       0

seq  event_type            payload
1    TEXT_MESSAGE_END      {"from":"pod2 closes what pod1 left open"}
2    TEXT_MESSAGE_CONTENT  {"from":"pod1 (stale)"}

worker  attempt
pod2    2
```

### E2. `NOW(6)` and the session time zone

```sql
SET time_zone = '+00:00';                               -- pod 1 renews
UPDATE st_runs SET worker='pod1', attempt=3, lease_until = NOW(6) + INTERVAL 15 SECOND WHERE id=1;
SELECT NOW(6), lease_until FROM st_runs WHERE id=1;
SET time_zone = '+09:00';                               -- pod 2's session
SELECT NOW(6), lease_until, lease_until < NOW(6) FROM st_runs WHERE id=1;
UPDATE st_runs SET worker='pod2', attempt=attempt+1, lease_until = NOW(6) + INTERVAL 15 SECOND
 WHERE id=1 AND status='running' AND lease_until < NOW(6);
SELECT ROW_COUNT();
SET time_zone = '+00:00';                               -- pod 1 looks at pod 2's lease
SELECT NOW(6), lease_until, TIMESTAMPDIFF(SECOND, NOW(6), lease_until) FROM st_runs WHERE id=1;
SET time_zone = '+09:00'; SELECT UTC_TIMESTAMP(6);
SET time_zone = '+00:00'; SELECT UTC_TIMESTAMP(6);
```

```
pod1 NOW(6)                  lease_until
2026-11-15 08:28:13.027096   2026-11-15 08:28:28.025962

pod2 NOW(6)                  lease_until                  pod2 sees lease expired?
2026-11-15 17:28:13.027293   2026-11-15 08:28:28.025962   1

pod2 claimed a run whose lease pod1 renewed a moment ago     1

pod1 NOW(6)                  lease_until                  seconds until pod1 considers it expired
2026-11-15 08:28:13.028880   2026-11-15 17:28:28.027418   32414

utc in +09:00 session        2026-11-15 08:28:13.029085
utc in +00:00 session        2026-11-15 08:28:13.029184
```

### E3. Two answers to two interrupts of one run

Setup: thread 2; run 20 `interrupted`; interrupts `i1` and `i2` pending for run 20. Session A
answers `i1` with resume run id 21; session B starts 0.5 s later and answers `i2` with id 22. Each
runs:

```sql
BEGIN;
SELECT id, run_id, status INTO @iid, @rid, @st FROM st_interrupts WHERE interrupt_key='i1';  -- 'i2' in B
UPDATE st_interrupts SET status='resolved', response='{"approved":true}', resolved_at=NOW(6)
 WHERE id=@iid AND status='pending';
SELECT ROW_COUNT();
SELECT SLEEP(1.5);
SELECT COUNT(*) INTO @pending FROM st_interrupts WHERE run_id=@rid AND status='pending';
SELECT @pending;
INSERT INTO st_runs (id, run_key, thread_id, agent_key, parent_run_id, status, request)
  SELECT 21, 'resume-21', 2, 'A', 20, 'queued', '{}' FROM DUAL WHERE @pending = 0;           -- 22 in B
SELECT ROW_COUNT();
COMMIT;
```

```
A: resolved rows                                                       1
A: interrupts of run 20 still pending, as this transaction sees it     1
A: resume runs created                                                 0
B: resolved rows                                                       1
B: interrupts of run 20 still pending, as this transaction sees it     1
B: resume runs created                                                 0

st_interrupts:  id 1 resolved, resumed_run_id NULL;  id 2 resolved, resumed_run_id NULL
st_runs:        id 20 interrupted                    (no resume run)
```

Two other forms of the same scenario gave other outcomes, both run before this one:

- Count inside `INSERT … SELECT … WHERE (SELECT COUNT(*) FROM st_interrupts …) = 0`, no lookup
  first: session B failed with `ERROR 1213 (40001): Deadlock found when trying to get lock`; its
  answer was rolled back, `i2` stayed pending, and no resume run existed.
- Count by plain `SELECT` with no lookup at the start: A saw 1 pending, B saw 0 and created run 22.
  It worked, because B's snapshot was taken after A committed.

### E4. A queued run of the same agent meets an interrupt

```sql
INSERT INTO st_threads (id, thread_key) VALUES (3,'t3');
INSERT INTO st_runs (id, run_key, thread_id, agent_key, status, request, worker, attempt, lease_until)
VALUES (30,'r30',3,'A','running','{}','pod1',1, NOW(6)+INTERVAL 15 SECOND);
INSERT INTO st_runs (id, run_key, thread_id, agent_key, status, request) VALUES (31,'r31',3,'A','queued','{}');
UPDATE st_runs SET status='interrupted', finished_at=NOW(6) WHERE id=30 AND attempt=1;
INSERT INTO st_interrupts (id, interrupt_key, thread_id, run_id, agent_key, tool_call_key, reason)
VALUES (30,'i30',3,30,'A','call_1','approval');
-- branch (b): run 31 is held back; the person approves; the resuming run is recorded as queued
BEGIN;
UPDATE st_interrupts SET status='resolved', response='{"approved":true}' WHERE id=30 AND status='pending';
INSERT INTO st_runs (id, run_key, thread_id, agent_key, parent_run_id, status, request)
VALUES (32,'r32',3,'A',30,'queued','{"resume":[{"interruptId":"i30","approved":true}]}');
ROLLBACK;
-- branch (a): nothing holds run 31 back
UPDATE st_runs SET status='running', worker='pod1', attempt=attempt+1, lease_until=NOW(6)+INTERVAL 15 SECOND
 WHERE id=31 AND status='queued';
SELECT r.id, r.agent_key, r.status,
       (SELECT COUNT(*) FROM st_interrupts i WHERE i.thread_id=r.thread_id AND i.agent_key=r.agent_key
          AND i.status='pending') AS open_approvals_of_this_agent
  FROM st_runs r WHERE r.thread_id=3;
```

```
ERROR 1062 (23000) at line 14: Duplicate entry '3-A' for key 'st_runs.uq_runs_one_queued'

id   agent_key  status       open_approvals_of_this_agent
30   A          interrupted  1
31   A          running      1
```

### E5. Pruning while a tick writes

Setup: thread 5 with events 1 to 100, `event_seq=100`, `event_floor=0`.

Session P (pruner):

```sql
BEGIN;
DELETE FROM st_events WHERE thread_id=5 AND seq <= 100;
SELECT ROW_COUNT();
SELECT SLEEP(2);
UPDATE st_threads SET event_floor=100 WHERE id=5;
COMMIT;
```

Session T (tick), 0.7 s later:

```sql
BEGIN;
UPDATE st_threads SET event_seq = event_seq + 1 WHERE id=5;
SELECT event_seq FROM st_threads WHERE id=5;
INSERT INTO st_events (thread_id, seq, event_type, payload) VALUES (5, 101, 'RUN_STARTED', '{}');
COMMIT;
```

```
P: events deleted                100
P: floor recorded
T: took sequence number          101
ERROR 1213 (40001) at line 4: Deadlock found when trying to get lock; try restarting transaction

id  event_seq  event_floor  event_rows
5   100        100          0
```

The same pair on thread 4 with `seq <= 50` (half the thread) did not collide: the pruner deleted 50
rows and the tick stored event 101.

### E6. Finishing a run and starting the next, while another process starts it

Setup: thread 6; run 60 (agent A) `running` on pod1, attempt 1; run 61 (agent B) `queued`.

Session pod1:

```sql
BEGIN;
UPDATE st_runs SET status='succeeded', finished_at=NOW(6) WHERE id=60 AND attempt=1 AND status='running';
SELECT SLEEP(1.5);
UPDATE st_runs SET status='running', worker='pod1', attempt=attempt+1, lease_until=NOW(6)+INTERVAL 15 SECOND
 WHERE id=61 AND status='queued';
COMMIT;
```

Session pod2, 0.5 s later:

```sql
UPDATE st_runs SET status='running', worker='pod2', attempt=attempt+1, lease_until=NOW(6)+INTERVAL 15 SECOND
 WHERE id=61 AND status='queued';
```

```
pod1: finished run 60     1
pod1: started run 61      1
pod2: ERROR 1213 (40001) at line 1: Deadlock found when trying to get lock; try restarting transaction

id  status     worker  attempt
60  succeeded  pod1    1
61  running    pod1    1
```

### E7. A run is queued at the moment the running run finishes

Setup: thread 7 (`thread_key='t7'`); run 70 (agent A) `running` on pod1.

Session pod2 (request for agent B):

```sql
BEGIN;
SELECT id INTO @tid FROM st_threads WHERE thread_key='t7';
UPDATE st_threads SET message_seq = message_seq + 1 WHERE id=@tid;
INSERT INTO st_messages (thread_id, seq, message_key, role, content)
  SELECT id, message_seq, 'm-new', 'user', '@B ...' FROM st_threads WHERE id=@tid;
INSERT INTO st_runs (id, run_key, thread_id, agent_key, status, request) VALUES (71,'r71',@tid,'B','queued','{}');
SELECT SLEEP(1.5);
SELECT COUNT(*) FROM st_runs WHERE thread_id=@tid AND status='running';
COMMIT;
```

Session pod1, 0.5 s later:

```sql
UPDATE st_runs SET status='succeeded', finished_at=NOW(6) WHERE id=70 AND attempt=1 AND status='running';
SELECT COUNT(*) FROM st_runs WHERE thread_id=7 AND status='queued';
```

```
pod1: finished run 70                                              1
pod1: runs waiting in the thread                                   0
pod2: runs running in the thread, as this transaction sees it      1

id  agent_key  status     worker  lease_until
70  A          succeeded  pod1    2026-11-15 08:30:13.850041
71  B          queued     NULL    NULL
```

### E8. Deleting a large thread while a tick writes to it and to another thread

Setup: thread 8 with 400,000 `TEXT_MESSAGE_CONTENT` events (payload 146 bytes on average, four
Korean characters of text each) and a running run 80; thread 9 with a running run 90 and no events.

```
TABLE_ROWS  DATA_LENGTH  bytes_per_row
394332      96124928     244
```

Session D:

```sql
SELECT NOW(3);
DELETE FROM st_threads WHERE id=8;
SELECT NOW(3);
```

Session T (pod 1's tick), 0.3 s later, run so that it continues after an error:

```sql
SELECT NOW(3);
BEGIN;
UPDATE st_threads SET event_seq = event_seq + 1 WHERE id IN (8, 9);
SELECT NOW(3), ROW_COUNT();
INSERT INTO st_events (thread_id, seq, run_id, event_type, payload) VALUES
  (9, 1, 90, 'TEXT_MESSAGE_CONTENT', '{"thread":"t9"}'),
  (8, 400001, 80, 'TEXT_MESSAGE_CONTENT', '{"thread":"t8"}');
COMMIT;
SELECT COUNT(*) FROM st_events WHERE thread_id=9;
```

```
D: delete starts               2026-11-15 08:30:25.799
D: delete committed            2026-11-15 08:30:26.570
T: tick starts                 2026-11-15 08:30:26.084
T: sequence numbers taken      2026-11-15 08:30:26.570     thread_rows_changed 1
ERROR 1452 (23000) at line 5: Cannot add or update a child row: a foreign key constraint fails
  (`st_review`.`st_events`, CONSTRAINT `fk_events_thread` FOREIGN KEY (`thread_id`)
  REFERENCES `st_threads` (`id`) ON DELETE CASCADE)
T: events stored for thread 9 by this tick     0

id  event_seq
9   1                          (no event row with seq 1 exists)
runs_left_in_thread_8          0
```

### E9. A scan that claims expired leases meets the holder renewing

Setup: 20,000 finished runs so the table is not tiny; run 500000 `running` on pod1, attempt 1,
lease expired one second ago; no other running run.

Session pod1:

```sql
BEGIN;
UPDATE st_runs SET steps = steps + 1 WHERE id=500000 AND attempt=1;      -- fence; locks the row
SELECT SLEEP(1.5);
UPDATE st_runs SET lease_until = NOW(6) + INTERVAL 15 SECOND WHERE id=500000 AND attempt=1;
COMMIT;
```

Session pod2, 0.5 s later:

```sql
UPDATE st_runs SET worker='pod2', attempt=attempt+1, lease_until=NOW(6)+INTERVAL 15 SECOND
 WHERE status='running' AND lease_until < NOW(6);
```

```
pod1: fence check passed, run row locked      1
pod1: lease renewed                           1
pod2: ERROR 1213 (40001) at line 1: Deadlock found when trying to get lock; try restarting transaction

id      worker  attempt  steps  lease_valid
500000  pod1    1        1      1
```

### E10. A process goes silent inside a tick transaction

Setup: thread 9; run 500001 `running` on pod1, attempt 1, lease ending in 3 s.

Session pod1 sends this and then nothing for 14 s, with the connection left open:

```sql
BEGIN;
UPDATE st_runs SET steps = steps + 1 WHERE id=500001 AND attempt=1;
UPDATE st_threads SET event_seq = event_seq + 1 WHERE id=9;
```

Session pod2, 4 s later:

```sql
SELECT trx_state, TIMESTAMPDIFF(SECOND, trx_started, NOW()) AS open_for_s, trx_rows_locked
  FROM information_schema.innodb_trx;
SELECT lease_until < NOW(6) FROM st_runs WHERE id=500001;
SET SESSION innodb_lock_wait_timeout = 5;
SELECT NOW(3);
UPDATE st_runs SET worker='pod2', attempt=attempt+1, lease_until=NOW(6)+INTERVAL 15 SECOND
 WHERE id=500001 AND status='running' AND lease_until < NOW(6);
SELECT NOW(3);
UPDATE st_threads SET message_seq = message_seq + 1 WHERE id=9;          -- a person's message
SELECT NOW(3);
SELECT @@global.wait_timeout;
```

```
trx_state  open_for_s  trx_rows_locked
RUNNING    3           2
lease expired?                                 1
pod2: claim starts                             2026-11-15 08:31:28.687
ERROR 1205 (HY000) at line 5: Lock wait timeout exceeded; try restarting transaction
pod2: claim returned                           2026-11-15 08:31:33.702
pod3: message insert starts                    2026-11-15 08:31:33.707
pod3: message insert returned                  2026-11-15 08:31:38.513   (when pod1's connection closed)
server closes an idle connection after (s)     28800

id      worker  attempt
500001  pod1    1
```

### E11. Cost of the per-tick poll

Setup: 60,000 thread rows. For n randomly chosen ids, 20 runs of
`SELECT COUNT(*), SUM(event_seq) INTO @c, @s FROM (SELECT id, event_seq FROM st_threads WHERE id IN (…n ids…)) x`
after one warm-up, timed with `NOW(6)` around the 20. Server side only: no rows are sent to the
client.

```
threads_watched  rows_read  avg_ms_per_poll
50               50         1.17
1000             1000       4.68
10000            10000      24.61
50000            50000      184.17
```

### E12. Overlapping ticks

Tick k (opened first; touches thread 20, is slow, then writes "Hel" to thread 21):

```sql
BEGIN;
UPDATE st_threads SET event_seq = event_seq + 1 WHERE id=20;
INSERT INTO st_events (thread_id, seq, event_type, payload)
  SELECT 20, event_seq, 'TEXT_MESSAGE_CONTENT', '{"delta":"(other thread)"}' FROM st_threads WHERE id=20;
SELECT SLEEP(1);
UPDATE st_threads SET event_seq = event_seq + 1 WHERE id=21;
INSERT INTO st_events (thread_id, seq, event_type, payload)
  SELECT 21, event_seq, 'TEXT_MESSAGE_CONTENT', '{"delta":"Hel"}' FROM st_threads WHERE id=21;
COMMIT;
```

Tick k+1, 0.4 s later, on another connection:

```sql
BEGIN;
UPDATE st_threads SET event_seq = event_seq + 1 WHERE id=21;
INSERT INTO st_events (thread_id, seq, event_type, payload)
  SELECT 21, event_seq, 'TEXT_MESSAGE_CONTENT', '{"delta":"lo"}' FROM st_threads WHERE id=21;
COMMIT;
```

```
seq  payload
1    {"delta":"lo"}
2    {"delta":"Hel"}
```

### E13. A thread key used again after deletion

```sql
INSERT INTO st_threads (thread_key, event_seq) VALUES ('same-key', 500);
SELECT id, thread_key, event_seq FROM st_threads WHERE thread_key='same-key';
DELETE FROM st_threads WHERE thread_key='same-key';
INSERT INTO st_threads (thread_key) VALUES ('same-key');
SELECT id, thread_key, event_seq FROM st_threads WHERE thread_key='same-key';
```

```
id       thread_key  event_seq
1060001  same-key    500
1060002  same-key    0
```

---

## Appendix B: what the standard client does

`@ag-ui/client` 1.0.2 as installed in `nodeul-web/node_modules/@ag-ui/client`. Sources were read
from `dist/index.mjs.map`; line numbers are those of the embedded TypeScript files.

1. **The first event of a stream must be `RUN_STARTED` or `RUN_ERROR`.** `src/verify/verify.ts`
   254 to 258:
   ```ts
   if (!firstEventReceived) {
     firstEventReceived = true;
     if (eventType !== EventType.RUN_STARTED && eventType !== EventType.RUN_ERROR) {
       return throwError(() => new AGUIError(`First event must be 'RUN_STARTED'`));
     }
   ```
   Lines 259 to 268 refuse a `RUN_STARTED` while a run is active; 428 refuses
   `TEXT_MESSAGE_CONTENT` for a message that is not open.
2. **Each `connectAgent()` call builds a new pipeline with a new verifier.**
   `src/agent/agent.ts` 445 to 453: `pipe(() => defer(() => this.connect(input)), …,
   transformChunks(…), verifyEvents(this.debugLogger), …)`. The verifier's state lives in that
   call's closure.
3. **Replayed text is appended.** `src/apply/default.ts` 234 to 268: `TEXT_MESSAGE_START` for an
   id already in the list reuses the message. Line 318:
   `targetMessage.content = \`${existingContent}${delta}\``.
4. **The SSE parser drops `id:`.** `src/transform/sse.ts` 25: "Non-data fields (event, id, retry)
   are ignored".
5. **One pipeline slot per agent.** `src/agent/agent.ts` 129: `private activeRunDetach$?:
   Subject<void>`, assigned by both `runAgent()` (330) and `connectAgent()` (439); both set
   `isRunning` and neither checks it.
6. **A state patch that does not apply is dropped.** `src/apply/default.ts` 728 to 740: the
   `applyPatch` call is in a `try`, and the `catch` only logs `Failed to apply state patch`.
   `ACTIVITY_DELTA` (961 to 992) patches the existing content in the same way.
7. **`RUN_STARTED` can carry input messages.** `src/apply/default.ts` 1060 to 1076: messages in
   `event.input.messages` whose id is not present are appended.
8. **Every run sends the whole list.** `src/agent/http.ts` 53 to 63:
   `body: JSON.stringify(sanitizeOutgoingInput(input))`.
9. **`MESSAGES_SNAPSHOT` keeps some local messages.** `src/apply/default.ts` 809 to 820: a local
   message missing from the snapshot is removed, except an activity or reasoning message when the
   snapshot carries none of that role.
10. **Open interrupts are those of the last finished run, and a new run must answer all of them.**
    `src/apply/default.ts` 1125 to 1139: on every `RUN_FINISHED`, `agent.pendingInterrupts` becomes
    that run's interrupts if its outcome is an interrupt, and `[]` otherwise.
    `src/agent/agent.ts` 611 to 619: `runAgent()` throws
    `Thread has N pending interrupt(s) not addressed by resume` unless `input.resume` names every
    pending interrupt. `connectAgent()` is exempt.

Two places in the web (`nodeul-web/src`) that depend on item 10:

- `components/thread/conversation.tsx:82`: the tool calls shown as waiting for approval are taken
  from `agent.pendingInterrupts`.
- `store/thread-agents.ts:216` to `220`: `send` adds the message to the agent's local list and
  calls `runAgent` only when `agent.pendingInterrupts.length === 0`. Its comment: "AG-UI refuses a
  run on a thread with open approvals unless it answers them, so until then the message is only
  added."
