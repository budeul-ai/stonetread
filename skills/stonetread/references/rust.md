# Rust apps

Use the public `stonetread` crate. `use stonetread::prelude::*;` brings in `Agent`, `Runtime`, `Approval`, `#[tool]` and `#[toolset]`. Import `stonetread::testing::ScriptedProvider` separately. The core, engine, store and macro crates are transitive dependencies.

The prelude covers normal runs, tools, approvals and task submission. Import extension traits explicitly, including `stonetread::definition::{AgentSource, AgentStore}` when calling their methods. Use `stonetread::store::MysqlStore` for durable storage, `stonetread::jobs::{job, Jobs}` for scheduling, `stonetread::agui` for HTTP streaming, and `stonetread::callbacks` for callback adapters. `WorkerSettings` and `ExecutionLimits` live at the crate root. The `telemetry`, `mcp` and `openai-responses` features enable their respective integrations.

## Run the offline example

Use Rust 1.100 or newer for the 0.4.5 SDK. Start a fresh binary with `cargo new note-agent` and `cd note-agent`. Copy [approval.rs](../assets/approval.rs) to `src/main.rs`. Use a scratch project for an existing application so its entrypoint stays intact.

Run `cargo add stonetread@0.4.5 --no-default-features`. With a local checkout use `cargo add stonetread --path /path/to/stonetread/crates/stonetread --no-default-features`. Point the path at the SDK crate directory.

```sh
cargo add tokio@1 --features macros,rt-multi-thread
cargo add serde_json@1
cargo run -- approve
cargo run -- reject
```

Tokio supplies `#[tokio::main]`. This example uses `serde_json::json!` to script a tool call. In an existing server, reuse its async runtime and dependencies.

The same project can run [selected.rs](../assets/selected.rs). Copy it to `src/bin/selected.rs`, run `cargo run --bin selected` and expect `tasks=2 replay=same tool=weekly`. No optional features are required.

## Adapt it

- `#[tool]` needs an async function with documentation. Register the generated factory with `.tool(append_note)`. The example registers `.data(notes.clone())` once. `Data<Notes>` injects that store and validates the dependency before use. Only `notebook` and `text` are model arguments.
- Use `.model("scripted")` for the bundled test. For a live provider register it with `.model_provider(...)` and use its matching model ID. The `openai-responses` feature enables `openai_responses()?` and the `openai-responses:` model prefix.
- MySQL is enabled by default. With defaults disabled, add the `mysql` feature to use `MysqlStore`. Add `mcp` for `stonetread::mcp`. The scripted provider works without the engine control feature `testing`.
- Check `run.wait().await?.outcome`. On interruption, answer the stored question and wait on the returned handle. Call `runtime.shutdown().await` when the app shuts down.

[Tools](https://budeul-ai.github.io/stonetread/components/tools/) · [Providers](https://budeul-ai.github.io/stonetread/components/model-provider/) · [Testing](https://budeul-ai.github.io/stonetread/components/testing/)
