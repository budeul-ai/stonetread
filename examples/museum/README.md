# Catalogue reproductions

A registrar asks for a reproduction of one museum folio. The collection curator owns the account and must approve the exact edition. The app uses a tool-only agent with a local collection adapter. It needs no model provider, external service or credential.

Run from the repository root.

```sh
cargo run --locked --manifest-path examples/museum/Cargo.toml
```

The app reopens a runtime against the same in-memory store, rejects a decision from the requester, accepts the curator's decision and replays the initial submission. Only one copy is recorded. A second request loses authorization when the edition changes while the curator is deciding.

The host authenticates both people and checks the current exhibit record at the gate and inside the adapter. StoneTread keeps the original call, waits for a decision and resumes the same request. A persistent installation should use a durable store and make its own service-side effect and publication checks.

## Withdrawing one approval

The library receives two loan requests in one turn. When folio A goes into conservation, the host changes its live access policy and closes just that approval. After a restart the librarian can still approve folio B. The local adapter verifies the policy again before issuing the item. The example uses a scripted provider and needs no credentials.

~~~sh
cargo run --offline --locked --manifest-path examples/museum/Cargo.toml --example loans
~~~

The example checks the actual issue log and prints `Only folio B was issued.`

## Recalling a crate after the shipping desk restarts

The courier is awaiting approval. The conservator kept the original request ID but lost the Task ID. After restarting, the desk uses `task_for_request` to cancel that exact pickup. The condition survey in the same conversation stays complete. A visitor and an unknown request both receive no handle.

~~~sh
cargo run --offline --locked --manifest-path examples/museum/Cargo.toml --example recall_crate
~~~

The example checks that two tasks exist, the correct one was cancelled, and the courier received zero bookings. A real desk should serialize submission and cancellation of a given request so a late submission cannot race a missing lookup.

## Checking a return after a lost reply

The example tests also cover a curator who delegates a return. The application reopens the desk's task using the question's origin after a restart. The parent can see the pending question but cannot record the observation for its child.

The host uses `tool_dispatch` to check the original input, connection and approver even when `tool_result` has no response. Only the register can confirm the actual return.

A librarian approves one folio return. The desk records it, then loses the reply. The toolset forbids resends and marks just the return action with `observe_only_on_unknown()`. A new runtime reopens the same private task, checks `is_observation_only()` and rejects a resend approval. The host uses `retry_target` to recover the original approval and checks the call ID, caller, loan, item and time of receipt against the circulation register. It submits the one matching entry with `reconcile_retry`. A local scripted provider reads the private observation and reports the current state.

~~~sh
cargo run --offline --locked --manifest-path examples/museum/Cargo.toml --example return_check
cargo test --offline --locked --manifest-path examples/museum/Cargo.toml --example return_check
~~~

The example checks that the desk received one write, the original outcome remains unknown, `tool_result` is empty and `tool_observation` resolves the separate register entry. Only the final answer is published. The test proposes another return with a fresh call ID. The adapter checks `inspect_attempt` and refuses to send it when `prior_unknown` is true for the same loan and folio.

> The register now shows folio F-18 returned on loan L-17 (R-1). The original reply was lost.

The runtime and register share in-memory data across this local restart. A deployed host needs durable storage, current access checks and a reliable way to correlate the service record with the approved operation. If the evidence is missing or ambiguous, leave the verification pending or reject it to stop waiting.
