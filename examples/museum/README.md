# Catalogue reproductions

A registrar asks for a reproduction of one museum folio. The collection curator owns the account and must approve the exact edition. The app uses a tool-only agent with a local collection adapter. It needs no model provider, external service or credential.

Run from the repository root.

```sh
cargo run --locked --manifest-path examples/museum/Cargo.toml
```

The app reopens a runtime against the same in-memory store, rejects a decision from the requester, accepts the curator's decision and replays the initial submission. Only one copy is recorded. A second request loses authorization when the edition changes while the curator is deciding.

The host authenticates both people and checks the current exhibit record at the gate and inside the adapter. StoneTread keeps the original call, waits for a decision and resumes the same request. A persistent installation should use a durable store and make its own service-side effect and publication checks.
