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

## Checking a return after a lost reply

A librarian approves one folio return. The desk records it, then loses the reply. A new runtime opens the same private task while a retry is pending. The host uses `retry_target` to recover the original approval and checks the call ID, caller, loan, item and time of receipt against the circulation register. It submits the one matching entry with `reconcile_retry`. A local scripted provider reads the private observation and reports the current state. No retry is approved or sent.

~~~sh
cargo run --offline --locked --manifest-path examples/museum/Cargo.toml --example return_check
~~~

The example checks that the desk received one write, the original outcome remains unknown, `tool_result` is empty and `tool_observation` resolves the separate register entry. Only the final answer is published.

> The register now shows folio F-18 returned on loan L-17 (R-1). The original reply was lost.

The runtime and register share in-memory data across this local restart. A deployed host needs durable storage, current access checks and a reliable way to correlate the service record with the approved operation. If the evidence is missing or ambiguous, leave the retry pending for review.
