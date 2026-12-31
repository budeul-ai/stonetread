# Tasks, collaboration and background work

## Start one root task

Check who may read the thread and use the selected agent. Enable the role as a task lead with `Collaboration`. For a dynamic role, bind a lead policy to authorized threads or opt in the exact key. See [selected.rs](../assets/selected.rs) and [selected.py](../assets/selected.py).

| Application intent | Rust | Python |
| --- | --- | --- |
| Admit a public question with its private task | `start_task(TaskRequest::for_message(&thread, agent, &actor, message).skill("weekly"))` | `start_task(thread, agent, message, by=actor, skills=["weekly"])` |
| Submit a private instruction | `start_task(TaskRequest::new(&thread, agent, &actor, key, text))` | `start_task(..., by=actor, request_id=key)` |
| Recover the original task after a lost response | `task_for_request` then `task_handle` | `task_for_request` then `task_handle` |
| Read changes for the requester | `watch_tasks(&thread, &by).await?` | `await rt.watch_tasks(thread, by=actor)` |

Replays use the same requester, thread, agent, question or instruction, key and options. Do not restart a task because a watcher disconnected. Check pending questions, tool outcomes and the final status. Use `publish_result` only for a result that everyone in the destination may read.

## Model-initiated tasks

Use `background_agent` to offer the existing conversation commands. For published roles or dynamic leads, add `background_task_policy`. Resolve the trusted requester, origin, logical lead and current permissions before selecting a private task request. The SDK checks this decision again before admission. Use a stable input key to cap duplicate calls at one root. Leading a dynamic task also requires `task_lead_policy` or a registered lead. Filter listings and authorize each targeted command against the actual stored lead. Keep task completion, publication and confirmation of external effects separate.

## Enable collaboration

Register allowed subagents with meaningful descriptions. The model can select `spawn_agent`, `wait_agent` and `followup_task` when the lead's collaboration configuration permits them.

- A new delegation starts a child with its own execution instance. A follow-up to a completed child within this team can retain that instance's private history and receives a new Task ID. Re-authorize the continuing context and tools.
- A new root does not silently inherit private execution history. For continuity through reviewed public messages, scope a thread to the intended audience and opt in to `inherit_context`. For explicit long-term memory, apply the host's own access and retention rules.
- Use `steer` for an additional instruction to the running task. Cancellation, closing a child instance and stopping a worker have different effects. Verify reconnects with the original task ID.
- Enable `delegated_approvals` only when an authorized actor can receive and answer questions. Scope stored grants separately. Exercise rejection and revocation. [Approval and recovery](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/runtime-task-approval.rs)

The [Rust and Python examples](https://budeul-ai.github.io/stonetread/design/collaboration/) show the tool names and team options. In a scripted check, assert that `followup_task` preserves the chosen child's `instance_id` and receives a distinct task ID. Re-evaluate destination and grant scope for the new task.

## Queue durable background work

Rust exposes `Jobs` and `JobQueue`. Register the typed handler with `Jobs::new().queue("index").on(index_document)`, then start it with the configured store. The [indexing example](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/app-index-jobs.rs) runs without external services.

Use an idempotent event key with `queue.emit(key, event).await?`. Keep the payload and delay stable across redelivery. Stage a follow-up in the current handler through `JobContext::emit` or `emit_after`. A worker can repeat an attempt. Protect external effects at the destination and use a stable request ID when creating a task. For database-backed recovery, test a restart using a dedicated migrated MySQL store. The Python SDK does not expose the Rust JobQueue API.
