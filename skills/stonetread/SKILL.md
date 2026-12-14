---
name: stonetread
description: Build, review, or debug applications using the StoneTread (스톤트레드) Rust or Python SDK. Use for StoneTread agents, tools and approvals, MCP connections, runtime skills, run recovery, and AG-UI streaming.
license: Apache-2.0
---

# StoneTread

Help the developer build an application with StoneTread. This package guides a coding assistant. The app separately depends on the SDK and chooses which runtime skills its agents can read.

## Start in the application

- Inspect the manifest, lockfile, existing Runtime setup and tests. Keep the project's language, dependency source, async framework, provider and store. These examples target StoneTread 0.1. Check the installed SDK when versions differ.
- For a new example, prove one request with `MemoryStore` and `ScriptedProvider` before adding network services. Reuse an existing runtime in a server. The app authenticates callers, checks access to the conversation, selects the agent and resolves external accounts.
- For tools, start with a declarative policy. Add a tool gate for argument-dependent rules and a Runtime gate for live access checks. Keep remote accounts separate.
- Identify the observable result. An interrupted run may need an answer, and a successful run can include a declined tool call. Check the tool's effect separately.

## Choose only the relevant material

| Task | Read |
| --- | --- |
| Add the SDK, define a tool, run an offline example | [Rust](references/rust.md) or [Python](references/python.md) |
| Choose `Approval` or a gate, answer a question, scope or revoke a grant | [Permissions](references/permissions.md) |
| Choose a run API, handle retries, connect MySQL, stream or reconnect | [Runs and delivery](references/runs.md) |
| Configure an MCP account or load a protected runtime skill | [MCP and skills](references/mcp-and-skills.md) |

For a complete approval example, open [approval.rs](assets/approval.rs) or [approval.py](assets/approval.py) relative to this file. Run the two choices separately. `approve` should give `writes=1 grants=1` and `reject` should give `writes=0 grants=0`. The CLI choice simulates a person in an offline test. In a service, wait for an authorized person's decision.

## Verify the change

Test the requested behavior using the app's own build and test commands. For a side effect, cover refusal as well as success. For recovery, keep the original identity and check for duplicate writes. Report which paths ran with scripted responses, a database, or a live provider. Keep credentials out of prompts, source and logs.

[SDK overview](https://budeul-ai.github.io/stonetread/components/) · [API reference](https://budeul-ai.github.io/stonetread/design/api/) · [Source](https://github.com/budeul-ai/stonetread)
