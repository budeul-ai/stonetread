# Runs, persistence and delivery

Keep the thread ID (shared conversation), message ID (one input), run ID (execution), and question ID (one pending decision) distinct. Retain the returned handle or its reference when the UI may reconnect.

## Match the entry point to the request

| Intent | Rust | Python |
| --- | --- | --- |
| Record conversation without an agent reply | `append(&thread, messages)` | `append(thread, messages)` |
| Ask one agent | `run(RunRequest::new(&thread, key).message(message))` | `run(thread, key, messages=[message])` |
| Run once without a conversation | `run(RunRequest::threadless(key).run_id(id).messages(input))` | `run(agent=key, threadless=True, run_id=id, messages=input)` |
| Reattach to a conversation run without reading storage | `run_handle(&RunRef::new(&thread, id))` | `run_handle(RunRef(thread, id))` |
| Reattach to a standalone run without reading storage | `run_handle(&RunRef::threadless(id))` | `run_handle(RunRef(None, id))` |
| Execute a defined sequence of agents | `dispatch(&thread, message, plan)` | `dispatch(thread, message, plan=plan)` |

For independent agent tasks and queued background work, see [Collaboration](collaboration.md).

`run_handle` returns immediately with `status` set to `None`. It accepts an address without checking access or existence. Verify access in the host, then call `current_status()` for that exact run or `run.progress(&by).await?` in Rust and `await run.progress(by=user)` in Python for the requester's current continuation and usage. Await the other calls in the table.

For redelivered external events, use `accept_message` with an `ExternalMessage` and the same stable source and event key. For a lost response, look up the original execution before starting another one.

In shared rooms the application decides who can read the room, who authored each message and which agents were addressed. Keep private long-term memory scoped to the correct tenant, room and agent instance. Do not feed private notes into the public transcript by default.

## Persistence and recovery

- `MemoryStore` suits local tests. Use a shared `MysqlStore` for durable recovery across processes. Reuse the application's migration process. Rust connects with `MysqlStore::connect(&url).await?`, Python with `MysqlStore(url)`. Run `migrate` only against the intended environment.
- `wait()` can return an interruption. Persist the scope and question ID. Resume via [the answer API](permissions.md), or explicitly cancel if requested.
- If an external write may already have committed, reconcile its result before retrying. Mark a tool idempotent only if that promise holds at the destination.
- Observer callbacks can repeat and arrive out of order. For a conversation feed, deduplicate by thread and run ID. In tests, wait for `observers_delivered` before checking the feed.

## AG-UI and SSE

Authorize the thread on the server and supply the authenticated actor. Import `stonetread::agui` in Rust or `from stonetread import agui` in Python. Pass the running runtime first, as in `agui::respond_run(&runtime, &thread, key, &input, &actor).await?` or `await agui.respond_run(runtime, thread, key, body, by=actor)`.

- Use `respond_run` to follow one POST, even without a protocol version. Match the route to `threadId` and retry with the same `runId` and body. `respond` selects this path for AG-UI 1.0 without a cursor.
- For multiple screens following the same conversation use `respond_thread`. For a separate long-lived subscription, open it before submitting work. Resume from the last processed SSE event ID.
- For explicit plans use `agui::dispatch` with a Rust routing function or a Python `plans` dictionary keyed by message ID. Use `receive` to accept input when the app selects responders.

An SSE response may end while the thread is waiting for input. Disconnecting a client does not cancel a run.

[Runtime](https://budeul-ai.github.io/stonetread/components/runtime/) · [Storage](https://budeul-ai.github.io/stonetread/components/store/) · [Streaming](https://budeul-ai.github.io/stonetread/components/streaming/) · [Server example](https://budeul-ai.github.io/stonetread/examples/server/)
