# StoneTread

StoneTread runs agents with persistent conversations, tool approvals, and resumable
work in Rust and Python. Use the `stonetread` crate in applications. It re-exports
the public API and the `#[tool]` and `#[toolset]` macros.

**[0.4.5 breaks the previous API](https://github.com/budeul-ai/stonetread/blob/v0.4.5/docs/development/upgrade-0.4.5.md).** Cargo can select this patch for `"0.4"`. Pin `stonetread = "=0.4.4"` until you migrate.

```sh
cargo add stonetread@0.1
```

The default build includes MySQL. For an in-memory app, use
`cargo add stonetread@0.1 --no-default-features`. Enable `mcp` for remote
toolsets or `openai-responses` for the Responses API.

[Get started without an API key](https://budeul-ai.github.io/stonetread/examples/quickstart/) ·
[Rust API](https://docs.rs/stonetread/) ·
[Tool approvals](https://budeul-ai.github.io/stonetread/components/permissions/) ·
[Source and license](https://github.com/budeul-ai/stonetread)

The component crates (`stonetread-core`, `stonetread-engine`, `stonetread-store`,
`stonetread-model-provider`, `stonetread-mcp`, `stonetread-agui`, and
`stonetread-macros`) ship together with the SDK. Use matching versions if you
depend on a component directly.

Licensed under Apache-2.0.
