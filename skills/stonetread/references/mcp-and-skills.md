# MCP connections and runtime skills

## MCP

In Rust enable the `mcp` feature and import `stonetread::mcp::{McpToolset, McpToolsetConfig}`. In Python use `from stonetread.mcp import McpToolset` and pass a configuration dictionary to `McpToolset.from_config`.

1. Resolve the approved endpoint, workspace, account and owner in the app. Keep the opaque connection ID stable on token refresh. Distinguish it from a fixed execution target. An approval for a different connection, owner or target must not authorize a new call. Load credentials through the credentials callback.
2. Set `tools` to allowed **remote** names before any public prefix. An empty list exposes none. A missing list can include newly discovered tools.
3. Define a static policy or a dynamic toolset gate. The default MCP policy asks for approval. Treat server hints as untrusted unless the app has explicitly chosen to rely on them.

For example, expose `search` and `publish` on a trusted service. Allow search and ask before publishing. The fragments below describe the policy only.

```rust
config.tools = Some(vec!["search".into(), "publish".into()]);
config.policy = Some(ToolsetPolicy::ask().open(["search"]));
config.validate()?;
```

```python
config["tools"] = ["search", "publish"]
config["policy"] = {"default": "ask", "open": ["search"]}
```

Attach the validated toolset to the agent. Test a different account and a disconnected account. A failed credential lookup for a protected service must fail closed.

### Per-user toolsets

Register a shared service with `toolset`. When accounts differ, register a `toolset_provider` callback. Check the authenticated requester, choose an allowed connection and owner, and build the toolset with `McpToolset::http` and `for_account`. The SDK connects to a running HTTP server. Configure credentials in the host, never in the model arguments. The [offline room example](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/room-skills.rs) uses `ScriptedToolset` in place of the HTTP service.

For several existing HTTP servers use the Rust `mcp` feature. `McpServer::new(name, url).tools(["reserve"])` describes the allowed service. Its `provider` receives a callback that checks the requester and returns a scoped `McpBinding`. The [community hall example](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/community-hall.rs) runs on loopback with synthetic credentials. The host can limit changes to `observe_only_on_unknown(["reserve"])` so a lost response prompts verification without authorizing another write.

For a callback called `calendar_for_user`, use `AgentCatalog::builder().toolset_provider("calendar", calendar_for_user)` in Rust or `AgentCatalog(toolset_providers={"calendar": calendar_for_user})` in Python. Authenticate against the original requester. Treat a selector on the definition as an untrusted hint. A denied or absent connection must not switch to a shared account.

With the 0.4 SDK a Skill may refer to a registered dynamic provider's member directly. Declare the role's ordinary resources in `tools` and `toolsets` and its additional capabilities on the Skill. On SDKs with mixed provider support, select ordinary members explicitly, e.g. `toolsets: [{use: calendar, tools: [free]}]`. A Skill can additionally name `calendar__book`. A whole-provider default is rejected. Versions through 0.4.3 require separate providers for default and Skill members. On 0.3.17, dynamic providers cannot serve these direct references. Use a fixed authorized source when possible. Keep unavailable operations disabled.

## Runtime skills

The coding assistant's installed `stonetread` skill does not register skills with an app. To give a runtime agent a skill, choose a trusted package directory with `SKILL.md` and matching frontmatter name. Review its name and description because the model can see them before reading the body.

For content-specific approval of a static package, use `Skill::from_dir(&path)?.approval(Approval::new().remember_by_name()).pin_content()` or `Skill.from_dir(path, approval=Approval(remember=True), pin_content=True)`. Attach it to the agent with `.skill(skill)` or `skills=[skill]`.

The SDK offers `read_skill_file` only when at least one attached skill includes a readable text file besides `SKILL.md`. With a skill approval or Runtime gate, first call `read_skill` with `name`. After successful activation, a subsequent model request can use `read_skill_file` with that same `name` and the relative `path`. Reading one skill cannot unlock a different skill's files. Check each attached tool's own policy.

Do not combine preload with approval. For an approved lazy loader, declare an immutable revision of the body. App-selected skills are activated immediately, so authorize that selection before submitting it.

[MCP configuration](https://budeul-ai.github.io/stonetread/components/mcp/) · [Skill activation](https://budeul-ai.github.io/stonetread/components/skills/)

## Inspect the tools the model receives

Use a directory named `lookup` with this `SKILL.md`.

```markdown
---
name: lookup
description: Check meeting room availability.
metadata:
  adk_additional_tools: [calendar__free]
---
Check the calendar for the requested date.
```

Rust reads the member via `Skill::tool_refs`. Python exposes `Skill.tools`. Use `SkillToolset` to attach implementations scoped to a single Skill, or share registered candidates by reference. A preloaded Skill or a selection the host has authorized is active from the first model request. Otherwise `read_skill` must succeed before a later model request may call its extra tools. Multiple active Skills share one copy of a common member.

Test a plain request, a successful read, a refused read and a direct unoffered call. A hidden tool may still require provider setup and a list request. Measure those separately from the tool schema sent to the model.
