---
name: stonetread
description: Build, review or debug apps with StoneTread (스톤트레드) in Rust or Python. Covers YAML agents, catalogs, MCP, skill tools, task collaboration, approvals, recovery, Jobs and streaming.
license: Apache-2.0
---

# StoneTread

Inspect the app's manifest, lockfile, Runtime construction and tests. The examples target the 0.4.5 SDK. This patch changes public APIs. Pin 0.4.4 exactly if the application still needs the previous API. Check the installed version before using newer APIs. Keep the project's provider, storage and async framework.

## Prove one request offline

Start with [Rust](references/rust.md) or [Python](references/python.md). Pick the smallest observable behavior.

- [One approval in Rust](assets/approval.rs) or [Python](assets/approval.py). Run with `approve` for `writes=1 grants=1` and `reject` for `writes=0 grants=0`. The CLI choice simulates an authorized person.
- [One published role in Rust](assets/selected.rs) or [Python](assets/selected.py). Run without arguments for `tasks=2 replay=same tool=weekly`. Check the final model requests. Only the selected Skill exposes the counter.

Both use `MemoryStore` and `ScriptedProvider`. A network provider, database and paid credentials are optional follow-ups.

## Follow the relevant path

| Need | Read |
| --- | --- |
| Fixed Agent, YAML, published definitions, inventory and named resources | [Definitions](references/definitions.md) |
| Connect an existing MCP server, select a user's account or expose a tool through a runtime Skill | [MCP and runtime Skills](references/mcp-and-skills.md) |
| Tool policy, grants, revocation and pending answers | [Permissions](references/permissions.md) |
| Root and child tasks, shared context, cancellation and background Jobs | [Collaboration](references/collaboration.md) |
| Run handles, MySQL, AG-UI and SSE reconnection | [Runs and delivery](references/runs.md) |

## Check the boundary

The host authenticates actors, authorizes definitions, validates recipients and accounts and controls disclosure. The SDK runs the agent and persists its execution, questions and results. This installed guide is separate from the runtime Skills an application registers.

Test replay, denial and revoked access. A finished task may include a declined or unconfirmed external operation. Report the observed effect separately. Keep private content and credentials out of logs. State whether verification used scripts, a real model, a database or live services.
