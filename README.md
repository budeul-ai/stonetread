<div align="center">

<img src="docs/static/img/stonetread.svg" alt="" width="60" />

# StoneTread

**StoneTread is a general-purpose, open-source Agent Framework for Rust and Python.**

Agents can pause for approval and resume where they left off.

[![Latest release](https://img.shields.io/github/v/release/budeul-ai/stonetread?label=release&color=087960)](https://github.com/budeul-ai/stonetread/releases/latest)
[![CI](https://github.com/budeul-ai/stonetread/actions/workflows/ci.yml/badge.svg?branch=main&event=push)](https://github.com/budeul-ai/stonetread/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/stonetread?logo=rust&color=ad5226)](https://crates.io/crates/stonetread)
[![PyPI](https://img.shields.io/pypi/v/stonetread?logo=pypi&logoColor=white&color=306998&label=PyPI)](https://pypi.org/project/stonetread/)
[![License](https://img.shields.io/badge/license-Apache--2.0-526373)](LICENSE)

[QuickStart](#quickstart) · [Skill](#skill-for-stonetread-users) · [Documentation (한국어)](https://budeul-ai.github.io/stonetread/) · [Examples](examples/handbook/README.md) · [Changelog](CHANGELOG.md)

</div>

**[0.4.5 breaks the previous API](https://github.com/budeul-ai/stonetread/blob/v0.4.5/docs/development/upgrade-0.4.5.md).** A Cargo requirement such as `"0.4"` can select this release during an update. Pin `stonetread = "=0.4.4"` or `stonetread==0.4.4` until you migrate.

StoneTread runs conversations and background jobs on one Rust engine. Stream a single
request or a shared room over AG-UI. With MySQL, another worker can resume a run after
a restart. Your app authenticates participants and decides who can approve an action.

## Install

| SDK | Add to your project | Reference |
| --- | --- | --- |
| Rust 1.100+ | `cargo add stonetread` | [docs.rs](https://docs.rs/stonetread/) |
| Python 3.14+ | `uv add stonetread` | [Python API](https://budeul-ai.github.io/stonetread/design/python-api.html) |

The Rust crate includes MySQL and the tool macros. Enable `mcp` or `openai-responses` as needed.
[Python wheels](https://pypi.org/project/stonetread/#files) support Linux x86_64 and macOS arm64, including free-threaded CPython.

Start Rust programs with `use stonetread::prelude::*;` and Python programs with
`from stonetread import Agent, MemoryStore, Runtime`. The Rust prelude includes
`AgentStore` for publishing definitions. In Python, import it from `stonetread.definition`.
See [the public import paths](docs/design/api.md#imports) and the runnable
[Rust](examples/handbook/src/bin/import-paths.rs) and [Python](examples/handbook/python/import-paths.py) examples.

## Agent definitions

Load a [YAML definition](examples/handbook/fixtures/agents/devops.yaml) from disk or use the
[HTTP examples](examples/handbook/README.md#agents) to publish, revise and run agents without restarting a worker.
The Rust SDK and Python bindings use the same parser, catalog and execution policies.
The host manages access to its editor and controls who can publish and run definitions.

## QuickStart

A writer agent wants to save **“Water basil”** in the Garden notebook. StoneTread pauses
before the write. The requester can reject it or allow future writes to *that notebook*
in *this conversation*. A different notebook needs a new approval.

The examples use a scripted model and an in-memory store. The command-line argument
stands in for the person’s answer. No API key or database is required.

| Run with | Result |
| --- | --- |
| `approve` | `writes=1 grants=1` |
| `reject` | `writes=0 grants=0` |

### Python

```python
@tool(approval=Approval(remember="note.append.v1:{notebook}", upto="thread"))
def append_note(ctx: ToolContext, notebook: str, text: str) -> str:
    """Append a note to a notebook."""
    ctx.data["notes"].append((notebook, text))
    return "Saved"
```

<details>
<summary>Answer the question and run the Python example</summary>

```python
[question] = (await run.wait()).interrupts
assert not notes
answer = (
    Answer.approve(question.id, remember="thread")
    if approve
    else Answer.reject(question.id)
)
resumed = await run.answer([answer], by=actor)
```

Save the [complete program](skills/stonetread/assets/approval.py) as `approval.py` and run it with [uv](https://docs.astral.sh/uv/).

```sh
uv run --python 3.14 --with stonetread approval.py approve
uv run --python 3.14 --with stonetread approval.py reject
```

</details>

### Rust

```rust
/// Append a note to a notebook.
#[tool(approval(remember = "note.append.v1:{notebook}", upto = "thread"))]
async fn append_note(
    saved_notes: Data<Notes>,
    notebook: String,
    text: String,
) -> ToolResult<String> {
    saved_notes
        .lock()
        .expect("notes lock")
        .push((notebook, text));
    Ok("Saved".into())
}
```

<details>
<summary>Answer the question and run the Rust example</summary>

```rust
let answer = if approve {
    Answer::approve(&question.id).remember(Remember::Thread)
} else {
    Answer::reject(&question.id)
};
let resumed = run.answer([answer], &actor).await?;
```

Create a binary with Tokio and JSON support. This example uses `MemoryStore`, so it can skip the default MySQL feature.

```sh
cargo new note-agent
cd note-agent
cargo add stonetread --no-default-features
cargo add tokio@1 --features macros,rt-multi-thread
cargo add serde_json@1
```

Save the [complete program](skills/stonetread/assets/approval.rs) as `src/main.rs`, then run both decisions.

```sh
cargo run -- approve
cargo run -- reject
```

</details>

## Add task leads at runtime

With an agent source or resolver, use [`task_lead_policy`](https://budeul-ai.github.io/stonetread/design/task-and-run/#task-lead-policy)
to authorize each independent task for an agent added after startup. The callback
receives the thread, agent key and requester. Return collaboration limits to allow
the request. Fixed agents and explicit task leads keep their existing settings.

## Approve delegated work

Enable `delegated_approvals` on the runtime to let an independent task or a
subagent ask for approval. Both SDKs default to off. A task can reuse grants from the
originating conversation only when you also opt in with `reuse_thread_grants`.

A completed task can include a rejected tool call. The [Rust](examples/handbook/src/bin/runtime-task-approval.rs)
and [Python](examples/handbook/python/runtime-task-approval.py) examples approve one recipient,
reject another and check each call with `tool_outcomes`. Both use an in-memory mailbox.
See [delegated approvals](https://budeul-ai.github.io/stonetread/design/delegated-approvals/)
for visibility rules, reconnects and migration from 0.2.x.

## Skill for StoneTread users

If you’re building an app with StoneTread, install the [skill](skills/stonetread/SKILL.md)
in your project. It helps Codex, Claude Code and Cursor write tools, configure approvals
and test the result offline.

```sh
npx skills add budeul-ai/stonetread
```

Try this in Codex.

> $stonetread Add a note tool to this project. Ask before writing, remember approval only
> for this notebook in the current conversation, and test both approval and rejection offline.

To give an agent instructions and tools inside your running app, see [runtime skills](https://budeul-ai.github.io/stonetread/components/skills/).

## Build on the example

- [Use native Gemini](https://budeul-ai.github.io/stonetread/components/model-provider/#gemini) with `GEMINI_API_KEY` and `gemini:<model-id>` in Rust or Python.
- [Connect a live model](https://budeul-ai.github.io/stonetread/components/model-provider/) and replace the scripted reply.
- [Add a gate](https://budeul-ai.github.io/stonetread/components/permissions/) when a decision depends on arguments or current user permissions.
- [Stream a response](https://budeul-ai.github.io/stonetread/components/streaming/) and reconnect from the last processed event.

[Contributing](CONTRIBUTING.md) · [Roadmap](ROADMAP.md) · [Security](SECURITY.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Apache-2.0](LICENSE)
