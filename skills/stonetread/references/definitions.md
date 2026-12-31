# Definitions and named resources

Use a fixed `Agent::builder` or Python `Agent(...)` when code owns the role. The [approval example](../assets/approval.rs) starts with a single tool. For file-backed or editable roles, register implementations once in an `AgentCatalog` and choose them by name in `AgentSpec`. Keep published definitions and their revisions in `AgentStore`.

## Load one definition

The [Rust](../assets/selected.rs) and [Python](../assets/selected.py) programs publish this role and run a task twice with one message ID.

```yaml
key: desk
model: local
instructions: Help with deliveries.
skills: [weekly]
```

1. Register a model alias, a Skill named `weekly`, and its tool candidate `delivery_count` in the catalog. Treat model IDs and data sources as host-controlled resources.
2. Read YAML with `AgentSpec::from_yaml` or `AgentSpec.from_yaml`. For a directory of trusted files use [AgentDir](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/agents-yaml.rs).
3. Give the runtime the catalog and an agent source. For editable roles, get the source from `store.agents()`. Authorize the editor and tenant, obtain an `AgentValidator` with `builder.build_validator().await?` or `runtime.validator()?`, call `validator.check(spec).await?`, then call `create` or supply the expected revision to `update`. Re-read on conflict.
4. Resolve the applicable revision on execution. A source returning the latest definition can change between submission and the first run. If exact revision pinning matters, pass an immutable key the host maps to the authorized revision. Recheck access on each attempt.

## Choose an implementation

| Registration in Rust | Selection |
| --- | --- |
| `tool` or `tool_group` | Agent's ordinary `tools`. A group selects its registered members. |
| `toolset` | A shared toolset chosen in `toolsets`. |
| `background_agent(key)` | One logical lead a definition may select for independent work in ordinary chat. |
| `toolset_provider` | A callback checks the requester on `ToolsetRequest` and supplies a toolset for that execution. |
| `skill_only(name)` | Restrict a registered tool, group or toolset to Skill references. The host controls this choice. |
| `skill` (accepts a `SkillToolset`) | Agent's `skills`. See [activation and approvals](mcp-and-skills.md). |

For an editor, filter `catalog.inventory()` by the editor's access. Read the typed fields directly (`inventory.tools` in Rust, `inventory["tools"]` in Python). Exclude entries marked `skill_only` from default selections. Dynamic account membership and the remote service's current listing still require runtime checks. Keep secrets out of YAML. Use `agent_policy` for access decisions and `source_layer` for trusted additions. An agent source and a custom agent resolver cannot be installed on the same runtime.

Publishing another combination of registered names needs no new implementation. For a new name, validate a new catalog before starting a replacement worker. Ensure pending tasks can recover the original binding, and honor revocations across workers. Try [catalog-turns](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/catalog-turns.rs) with the same database in two processes.

## Background work from a published chat

Declare `background_agent: research` after registering the logical name in the catalog. If only the host may choose it, omit the YAML field and return `AgentLayer::new().background_agent(lead)` from `source_layer`. A conflicting binding fails assembly. Keep `subagents` for synchronous delegation. Check the effective lead in `agent_policy` and authorize each model command through `background_task_policy`. The latter is required for source-backed launchers. [Library example](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/library-chat.rs).
