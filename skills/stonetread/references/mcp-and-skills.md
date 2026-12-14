# MCP connections and runtime skills

## MCP

In Rust enable the `mcp` feature and import `stonetread::mcp::{McpToolset, McpToolsetConfig}`. In Python use `from stonetread.mcp import McpToolset` and pass a configuration dictionary to `McpToolset.from_config`.

1. Resolve the approved endpoint, workspace, account and owner in the app. Store an opaque connection ID in `account`. Keep it stable on token refresh. Rotate it when the actual account, owner or target changes. Load credentials through the credentials callback.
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

## Runtime skills

The coding assistant's installed `stonetread` skill does not register skills with an app. To give a runtime agent a skill, choose a trusted package directory with `SKILL.md` and matching frontmatter name. Review its name and description because the model can see them before reading the body.

For content-specific approval of a static package, use `Skill::from_dir(&path)?.approval(Approval::new().remember_by_name()).pin_content()` or `Skill.from_dir(path, approval=Approval(remember=True), pin_content=True)`. Attach it to the agent with `.skill(skill)` or `skills=[skill]`.

With a skill approval or Runtime gate, first call `read_skill` with `name`. After successful activation, a subsequent model request can use `read_skill_file` with that same `name` and the relative `path`. Reading one skill cannot unlock a different skill's files. Check each attached tool's own policy.

Do not combine preload with approval. For an approved lazy loader, declare an immutable revision of the body. App-selected skills are activated immediately, so authorize that selection before submitting it.

[MCP configuration](https://budeul-ai.github.io/stonetread/components/mcp/) · [Skill activation](https://budeul-ai.github.io/stonetread/components/skills/)
