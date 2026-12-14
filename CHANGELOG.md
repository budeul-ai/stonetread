# Changelog

## 0.1.0

The first [Rust](https://crates.io/crates/stonetread) and [Python](https://pypi.org/project/stonetread/) release.

- Run agents in a conversation or as standalone jobs. Use memory for tests or MySQL for durable execution and worker handoff.
- Stream one AG-UI request with `respond_run` or a conversation with `respond_thread` in either SDK.
- Declare tool and skill approvals, limit consent with `upto` and add dynamic checks with `gate`. Inspect agent permissions and reject undeclared tools in strict mode.
- Configure remote tools with `McpToolsetConfig` and `ToolsetPolicy`. Saved consent is scoped to the connection and account.
- Install the [skill for StoneTread users](README.md#skill-for-stonetread-users) to run offline approval and rejection examples.

[QuickStart](README.md#quickstart) · [Supported platforms and compatibility](docs/development/release.md) · [Apache-2.0](LICENSE)
