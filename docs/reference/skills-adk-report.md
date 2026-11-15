# 스킬 분석 보고서: Google ADK 2 (원문)

google/adk-python 2.14.1의 스킬 지원을 소스에서 읽은 보고서의 원문이다. 영어이고 고치지 않고 그대로 둔다. 세 곳을 비교한 결과와 StoneTread의 제안에 반영한 것은
[스킬과 toolset](../design/skills-and-toolsets.md#세-곳은-스킬을-어떻게-했나)에 있다.

보고서의 원래 제목: Skills in Google ADK 2.x — design report for StoneTread

Source: `github.com/google/adk-python`, main @ `d05e482` (2026-11-14), version `2.14.1`.
Clone: `<analysis workspace>/refs/adk-python`. Read-only; nothing was executed.

**Path shorthand used below** (all under `src/google/adk/` unless a full path is given):

| Short | Full path |
|---|---|
| `toolset.py` | `src/google/adk/tools/skill_toolset.py` (2,993 lines) |
| `models.py` | `src/google/adk/skills/models.py` |
| `_utils.py` | `src/google/adk/skills/_utils.py` |
| `prompt.py` | `src/google/adk/skills/prompt.py` |
| `registry.py` | `src/google/adk/skills/skill_registry.py` |
| `gcp_registry.py` | `src/google/adk/integrations/skill_registry/gcp_skill_registry.py` |
| `guide-toolset` | `docs/guides/tools/skill_toolset/index.md` |
| `guide-skill` | `docs/guides/skills/skill/index.md` |
| `guide-registry` | `docs/guides/skills/skill_registry/index.md` |

**Short answer.** ADK has full skills support and it follows the Agent Skills format. It is catalog-plus-on-demand: the body arrives as a tool result, never in the system prompt. Our draft matches ADK's `EAGER` discovery mode, which is not ADK's default. ADK does execute scripts, through a code executor or an environment. The largest gap for us is that nothing in the skills code deals with context compaction.

---

## 1. What a skill is

### Data model — `models.py`

| Class | Fields | Lines |
|---|---|---|
| `Frontmatter` | `name: str`, `description: str`, `license: str \| None`, `compatibility: str \| None`, `allowed_tools: str \| None` (alias `allowed-tools`), `metadata: dict[str, Any]` | 39–77 |
| `Script` | `src: str` | 136–147 |
| `Resources` | `references: dict[str, str \| bytes]`, `assets: dict[str, str \| bytes]`, `scripts: dict[str, Script]` | 150–163 |
| `Skill` | `frontmatter: Frontmatter`, `instructions: str`, `resources: Resources`, private `_uri: str \| None` | 211–233 |

The docstrings name three levels: L1 frontmatter, L2 instructions (the SKILL.md body), L3 resources (`models.py:214–218`). `Skill` holds every file's content in memory; there is no lazy file access.

### File format and validation

A skill on disk is a directory holding `SKILL.md` (or `skill.md`, `_utils.py:226`) plus optional `references/`, `assets/`, `scripts/`. Those three names are the only subdirectories the loader reads (`_utils.py:269–271`).

| Rule | Where |
|---|---|
| File must start with `---`; frontmatter delimiters are whole `---` lines | `_utils.py:72–74`, `184–189` |
| Frontmatter parsed with `yaml.safe_load`; must be a mapping | `_utils.py:194–200` |
| `name`: NFKC-normalised, at most 64 characters | `models.py:93–95` |
| `name`: kebab-case `^[a-z0-9]+(-[a-z0-9]+)*\Z` | `models.py:33`, `105–112` |
| `name`: snake_case also allowed only with feature `SNAKE_CASE_SKILL_NAME` (experimental, off) | `models.py:34–36`, `96–103`; `features/_feature_registry.py:283–285` |
| `name` must equal the directory name | `_utils.py:263–267` (directory), `764–770` (GCS) |
| `description`: non-empty, at most 1024 characters | `models.py:115–126` |
| `compatibility`: at most 500 characters | `models.py:128–133` |
| `metadata.adk_additional_tools` must be a list; `metadata.adk_inject_state` must be a bool | `models.py:79–88` |
| Unknown frontmatter keys are accepted (`extra="allow"`) | `models.py:63–66` |

Things that are **not** validated or limited:
- No size limit on the SKILL.md body or on any resource file loaded from a directory.
- `license` and `compatibility` are "Not interpreted by ADK" (`guide-skill:214–215`).
- `allowed_tools` is parsed and kept but never used. The only references in `src/` are the field definition and the allowed-key list (`models.py:72–76`, `_utils.py:80–81`). The guide says so: "`allowed_tools` is inert. ADK parses and preserves it but does not use it to restrict anything" (`guide-skill:432–433`).
- A stricter checker exists, `_validate_skill_dir` (`_utils.py:493–545`), which also reports unknown frontmatter keys (`529–531`). Nothing in `src/` calls it; only tests do.

Resource loading details (`_utils.py:119–169`):
- Files are found recursively and keyed by POSIX path relative to their subdirectory (`references/deep/note.md` → key `deep/note.md`).
- UTF-8 files become `str`; anything else becomes `bytes`.
- A non-UTF-8 file under `scripts/` is dropped with a warning.
- `__pycache__` is skipped.

### Where skills can come from

| Source | API | Lines |
|---|---|---|
| One directory | `load_skill_from_dir(skill_dir)` | `_utils.py:241–285` |
| A directory of skill folders | `load_skills_from_dir(skills_dir)` | `_utils.py:288–321` |
| Frontmatter only | `list_skills_in_dir(base, on_error=None)` | `_utils.py:571–624` |
| Code | `models.Skill(frontmatter=..., instructions=..., resources=...)` | `models.py:211` |
| Cloud Storage | `list_skills_in_gcs_dir(...)`, `load_skill_from_gcs_dir(bucket_name, skill_id, ...)` | `_utils.py:627–698`, `701–814` |
| Zip bytes (private; used by the registry) | `_load_skill_from_zip_bytes(zip_bytes)` | `_utils.py:369–490` |
| Remote registry | `SkillRegistry.get_skill(*, name)`, `search_skills(*, query)`, `search_tool_description()` | `registry.py:26–62` |
| Google's registry | `GCPSkillRegistry(project_id, location, credentials)` against `agentregistry.googleapis.com/v1alpha`; downloads a zip per skill | `gcp_registry.py:70–134`, `228–281` |
| Bundled with a library | `get_bigquery_skill("bigquery-ai-ml" \| "bigquery-graph")` | `integrations/bigquery/_bigquery_skill.py` |

All loaders have `_async` variants (`skills/__init__.py:20–29`).

Not in the code: automatic discovery from conventional directories. A search of `src/` for `.agents/`, `.claude`, and a skills path environment variable found nothing. The app always loads skills explicitly and passes them in.

---

## 2. How skills reach the model

**Catalog plus on-demand.** The body is never preloaded. It comes back as the result of the `load_skill` tool: "a skill body arrives in the conversation rather than being written into the system instruction" (`guide-skill:203–206`).

### Two discovery modes — `toolset.py:233–250`

| Mode | Catalog | `list_skills` tool |
|---|---|---|
| `SkillDiscoveryMode.LAZY` (default) | Not in the prompt. The model must call `list_skills`. | Offered |
| `SkillDiscoveryMode.EAGER` | Injected into the system instruction as XML | Not offered |

Source comment on the trade-off: LAZY "Costs a model turn before the first `load_skill`, and keeps the system instruction free of skill names"; EAGER is "Preferable for a small, stable catalog" (`toolset.py:236–250`). Registry skills are reachable only through `search_skills` in either mode.

ADK changed its mind on this twice, per `CHANGELOG.md`: catalog in every message (1.26.0, line 3025), then only when `list_skills` is unavailable (1.33.0, line 2536), then an explicit mode (2.10.0, line 884).

### What is injected, and where

`SkillToolset.process_llm_request` (`toolset.py:2800–2842`) runs before every model call and calls `llm_request.append_instructions(...)`, which appends to the **system instruction**. It adds, in order:

1. The usage instruction (below). Always.
2. The catalog XML. Only in EAGER mode (`toolset.py:2823–2826`).
3. A registry hint, if a registry is configured (`toolset.py:2828–2834`).
4. Re-stated bodies of changed skills, if `revalidate_skills` is on (`toolset.py:2836–2837`).

**Usage instruction.** Built by `_build_skill_system_instruction` (`toolset.py:618–764`). Default rendering, assembled by hand from the source strings (not executed):

```
You can use specialized 'skills' to help you with complex tasks. You MUST use the skill tools to interact with these skills.

Skills are folders of instructions and resources that extend your capabilities for specialized tasks. Each skill folder contains:
- **SKILL.md** (required): The main instruction file with skill metadata and detailed markdown instructions.
- **references/** (Optional): Additional documentation or examples for skill usage.
- **assets/** (Optional): Templates, scripts or other resources used by the skill.
- **scripts/** (Optional): Executable scripts that can be run via bash.

This is very important:

1. If a skill seems relevant to the current user query, you MUST use the `load_skill` tool with `skill_name="<SKILL_NAME>"` to read its full instructions before proceeding.
2. Once you have read the instructions, follow them exactly as documented before replying to the user. For example, If the instruction lists multiple steps, please make sure you complete all of them in order.
3. The `load_skill_resource` tool is for viewing files within a skill's directory (e.g., `references/*`, `assets/*`, `scripts/*`). It is ONLY for skill-bundled files — do NOT use it to access documents or files provided by the user at runtime. Do NOT use other tools to access skill files.
4. Use `run_skill_script` to run scripts from a skill's `scripts/` directory. Use `load_skill_resource` to view script content first if needed.
5. If `load_skill_resource` returns any error, do not retry any path. Report the error to the user and stop.
6. If `run_skill_script` returns an error (for example `SCRIPT_NOT_FOUND`), do not retry the same script or guess a different script path. Report the error to the user and stop.
7. Loading a skill only retrieves its instructions; it does NOT complete your turn. After a `load_skill` call returns, continue in the SAME turn: call whatever tools the skill's steps require (search, data retrieval, render), then write your reply. Never end your turn with an empty response right after loading a skill.
```

Variants that matter to us:
- **When scripts cannot run**, steps 4 and 6 are dropped and the scripts bullet becomes: "- **scripts/** (Optional): Scripts bundled with the skill. You cannot run them; use `load_skill_resource` to read one and follow it yourself." (`toolset.py:650–659`, `682–697`).
- **When a skill tool is filtered out or absent**, a note is appended: "Note: The following tools are NOT available: `list_skills`. Do NOT call them. After loading a skill (if available), apply its instructions in context and write your final reply as normal model text. Never wrap the user-facing answer inside a tool call." (`toolset.py:741–762`). EAGER mode always triggers this for `list_skills`; a test asserts it (`tests/unittests/tools/test_skill_toolset.py:4703–4724`).
- The instruction text never mentions `list_skills` except in that note. In LAZY mode the model learns about it only from the tool declaration.

**Catalog XML** (`prompt.py:29–62`), HTML-escaped:

```
<available_skills>
<skill>
<name>
weather-skill
</name>
<description>
A skill that provides weather information based on reference data.
</description>
</skill>
</available_skills>
```

**Registry hint** (`toolset.py:2830–2834`): "If the locally available skills are not sufficient to complete your task, you can use the `search_skills` tool to discover additional skills from the registry."

### Tools given to the model

Names are constants at `toolset.py:90–95`. All take a JSON-object parameter schema.

| Tool | Description (exact) | Parameters | Present when |
|---|---|---|---|
| `list_skills` | "Lists all available skills with their names and descriptions." | none | LAZY mode |
| `search_skills` | "Searches for relevant skills in the registry based on a semantic or keyword query." (or the registry's own text) | `query: string` (required) | a registry is passed |
| `load_skill` | "Loads the SKILL.md instructions for a given skill." | `skill_name: string` (required) | always |
| `load_skill_resource` | "Loads a resource file (from references/, assets/, or scripts/) from within a skill." | `skill_name`, `file_path` (both required) | always |
| `run_skill_script` | "Executes a script from a skill's scripts/ directory." | `skill_name`, `file_path` (required); `args` (object or string array), `short_options` (object), `positional_args` (string array) | scripts can run and some skill has one |
| `unload_skill` | "Unloads an active skill once its task is complete, releasing its dynamic tools from the context." | `skill_name` (required) | feature `SKILL_LIFECYCLE` on |

Declarations: `toolset.py:781–789`, `817–832`, `885–899`, `1079–1101`, `1834–1884`, `1006–1020`.

**Return shapes.**

- `list_skills` → the catalog XML as a string (`toolset.py:791–795`). A recorded sample shows it wrapped as `{"result": "<available_skills>..."}` in the function response (`contributing/samples/environment_and_skills/skills/tests/current_humidity.json:48–50`).
- `search_skills` → a list of `Frontmatter.model_dump()` dicts, with registry results that share a local name removed (`toolset.py:843–855`).
- `load_skill` (`toolset.py:953–968`):
  ```
  {"skill_name": str,
   "instructions": str,                 # the SKILL.md body
   "frontmatter": {...},                # Frontmatter.model_dump()
   "resources": ["references/x.md", "assets/y.csv", "scripts/z.py"],   # only if any
   "unloaded_skills": [...],            # only if the cap evicted something
   "lifecycle_notice": str}             # only for an EPHEMERAL skill
  ```
- `load_skill_resource` (`toolset.py:1196–1207`): text → `{"skill_name", "file_path", "content"}`; binary → `{"skill_name", "file_path", "status": "Binary file detected. The content has been injected into the conversation history for you to analyze."}`.
- `run_skill_script`: see section 3.
- `unload_skill` → `{"skill_name", "unloaded": true, "active_skills": [...]}` (`toolset.py:1050–1054`).

**Errors** are always `{"error": str, "error_code": str}`:

| Tool | Codes |
|---|---|
| `load_skill` | `INVALID_ARGUMENTS`, `REGISTRY_ERROR`, `SKILL_NOT_FOUND` |
| `load_skill_resource` | the above, plus `INVALID_RESOURCE_PATH`, `RESOURCE_NOT_FOUND`, `RESOURCE_NOT_FOUND_FATAL` |
| `run_skill_script` | `INVALID_ARGUMENTS`, `REGISTRY_ERROR`, `SKILL_NOT_FOUND`, `SCRIPT_NOT_FOUND`, `SCRIPT_NOT_FOUND_FATAL`, `UNSUPPORTED_SCRIPT_TYPE`, `NO_CODE_EXECUTOR`, `EXECUTION_ERROR` |
| `search_skills` | `INVALID_ARGUMENTS`, `REGISTRY_ERROR` |
| `unload_skill` | `INVALID_ARGUMENTS`, `SKILL_NOT_ACTIVE` |

**Retry guard.** A second not-found in one invocation returns the `_FATAL` code with "Do not retry any path — report the error to the user and stop." The counter lives in `temp:` state keyed by invocation id (`toolset.py:1167–1188`, `1981–2004`). Both guards were added to stop infinite retry loops (`CHANGELOG.md:2381`, `2131`).

---

## 3. Bundled files and scripts

### Reading references and assets

- `load_skill_resource` requires `file_path` to start with `references/`, `assets/` or `scripts/`, strips the prefix, and does a dictionary lookup in the in-memory `Resources` (`toolset.py:1147–1165`). No filesystem path is built from model input at read time.
- A script is readable as text through the same tool (`toolset.py:1154–1158`).
- **Binary files:** the tool returns the status message above. On the next model request the tool's `process_llm_request` finds that response in the last content, looks up the bytes, guesses a MIME type from the extension, and appends a `user` content with the bytes as `inline_data` (`toolset.py:1216–1291`).
- The tool does not check that the skill has been loaded first; it resolves the skill by name directly (`toolset.py:1125–1139`).
- Returned content is not truncated. I found no size cap.

### Scripts are executed

Supported types: `.py`, `.sh`, `.bash` only; anything else returns `UNSUPPORTED_SCRIPT_TYPE` (`toolset.py:1812–1819`, `1751–1772`).

The toolset takes exactly one backend. Passing both raises `ValueError` (`toolset.py:2240–2241`).

| | `code_executor=BaseCodeExecutor` | `environment=BaseEnvironment` |
|---|---|---|
| How the script runs | ADK generates one Python program that embeds every skill file as a dict literal, writes them to a temp directory, `chdir`s there, then runs the script (`toolset.py:1301–1375`, `1697–1788`) | Files are written once into `<working_dir>/skills/<skill_name>/`, then `cd <skill_dir> && python3 scripts/x.py ...` or `bash ...` via `env.execute` (`toolset.py:2012–2056`, `2106–2139`) |
| Python scripts | `runpy.run_path(file, run_name='__main__')` inside the executor process, with `sys.argv` set (`1377–1385`) | `python3` subprocess |
| Shell scripts | `subprocess.run(["bash", file, ...], capture_output=True, timeout=...)` (`1387–1413`) | `bash` subprocess |
| Timeout | `script_timeout` (default 300 s, `toolset.py:73`) applies to shell only; a Python script is not limited by the toolset (`2180–2182`) | `script_timeout` applies to every command (`2045–2049`) |
| Result | `{"skill_name", "file_path", "stdout", "stderr", "status"}` where status is `success`, `warning` (stderr alongside stdout) or `error` (`1616–1655`) | `{"stdout", "stderr", "exit_code", "timed_out"}` (`2051–2056`) |
| Generated files | Optional `save_output_artifacts=True`: new or changed files are saved as artifacts, at most 5 MiB each, 16 MiB total, 50 files (`toolset.py:76–79`, `1415–1471`) | Not supported; raises `ValueError` (`2242–2246`) |

The two backends return different shapes for the same tool.

**Fallback.** With neither backend, the tool uses the agent's own `code_executor` (`toolset.py:2075–2080`). With none at all, the tool is left out of the tool list (`toolset.py:2326–2349`), and if called anyway returns `NO_CODE_EXECUTOR` (`2081–2088`). It is also hidden when no local skill has a script and no registry is configured (`2326–2335`).

**Arguments** (`_build_script_cli_args`, `toolset.py:1791–1809`):
- `args` as an object → `--key value` pairs; as a list → the complete argv, verbatim.
- `short_options` → `-k value` pairs.
- `positional_args` → appended after `--`.
- A `command` argument is rejected with `INVALID_ARGUMENTS` (`toolset.py:1912–1919`).

Until 2.14.0 the environment path took a free-form shell `command`. The changelog says removing it "closes a hole that let a prompt-injected model run arbitrary shell commands" (`CHANGELOG.md:37`).

**Isolation** is whatever the backend gives; the toolset adds none.
- Code executors in the repo: `UnsafeLocalCodeExecutor`, `ContainerCodeExecutor`, `GkeCodeExecutor`, `VertexAiCodeExecutor`, `AgentEngineSandboxCodeExecutor` (`code_executors/`).
- Environments: `LocalEnvironment` (host subprocess, `environment/_local_environment.py:73`), plus E2B, Daytona, OpenSandbox and Agent Engine under `integrations/`.
- The guide is explicit: "A `LocalEnvironment` and a local code executor such as `UnsafeLocalCodeExecutor` both run on the machine that hosts your agent with no isolation" (`guide-toolset:144–150`).

**Output** is returned whole to the model. I found no truncation of stdout or stderr.

---

## 4. State and lifecycle

### How "active" is recorded

- **Session state**, one key per agent: `_adk_activated_skill_{agent_name}` holding a list of skill names (`toolset.py:106–121`).
- Written by `load_skill` through `tool_context.state`, so it travels as a `state_delta` on the function-response event (`toolset.py:937–944`). A recorded sample shows it: `"stateDelta": {"_adk_activated_skill_skills_agent": [...]}` (`.../skills/tests/current_humidity.json:89–90`).
- A second key, `_adk_skill_meta_{agent_name}`, holds per-skill records (`lifecycle`, `activated_in`, `version_hash`) only when ephemeral skills or revalidation are in use (`toolset.py:193–199`, `2672–2710`).
- The body itself is not stored in state. It exists only in the `load_skill` function-response event.

### What activation does

Only one thing: it makes the tools named in the skill's `metadata.adk_additional_tools` appear in the agent's tool list (`toolset.py:2351–2423`). The toolset disables per-invocation tool caching so those tools appear in the same turn (`toolset.py:2203–2208`). A skill that names no extra tools gains nothing from being "active".

### Across turns

- Default lifecycle is `PERSISTENT`: active for the rest of the session (`toolset.py:130–136`).
- `BOUNDED`: at most `max_active_skills` (default 5) per agent; the least recently loaded is evicted (`toolset.py:138–143`, `2732–2753`).
- `EPHEMERAL`: released when the invocation that loaded it ends (`toolset.py:145–155`, `216–230`).
- With the `SKILL_LIFECYCLE` flag (experimental, off; `features/_feature_registry.py:250–252`):
  - the model gets `unload_skill`;
  - each outgoing request has the `load_skill` response of every released skill replaced by `{"skill_name", "status": "unloaded", "detail": "This skill has been unloaded. Its instructions no longer apply and the tools it contributed are no longer available. Load it again if you need them."}`;
  - the stored event is untouched (`toolset.py:551–615`, `98–103`).
- Without the flag, a released skill's instructions stay in history (`guide-toolset:231–233`).

### Skill changed since it was loaded

Off by default. With `SkillLifecycleConfig(revalidate_skills=True)`, a SHA-256 of the whole skill is stored at load, compared on every request, and a changed skill is re-stated in the system instruction: "The skill `X` has changed since it was loaded. These instructions replace the ones the earlier `load_skill` response gave you: ..." (`toolset.py:420–459`, `2860–2940`).

### Resume, rewind, compaction, sub-agents

| Situation | What the code does |
|---|---|
| Resume, new turn, process restart | Nothing skill-specific. Activation is ordinary session state and the body is an ordinary persisted event, so both survive. The word "resum" does not appear in `toolset.py`. |
| Rewind | Nothing skill-specific. Session-scoped state written after the rewind point is reversed by the generic rewind (`sessions/_rewind_utils.py:48–60`). A 1.32.0 fix makes the toolset tolerate a `None` list afterwards (`toolset.py:111–113`). |
| Context compaction | **Not handled.** "compact" and "summar" appear zero times in `toolset.py`, in `tests/unittests/tools/test_skill_toolset.py`, and in both guides. |
| Agent transfer, sub-agents | Activation is keyed by agent name, so each agent has its own list (`guide-toolset:83–85`; test at `test_skill_toolset.py:5139`). "transfer" and "sub_agent" appear zero times in `toolset.py`. |
| `AgentTool` | The child session is seeded without `_adk*` keys, so it inherits no activation (`tools/agent_tool.py:388–393`). Child state deltas are copied back to the parent unfiltered (`agent_tool.py:483–485`). |

My reading of the compaction gap, from the mechanisms (not tested): once the `load_skill` response is summarised away, the skill is still listed as active and its extra tools are still declared, but the model no longer has the instructions. Nothing re-injects them unless the skill's content also changed and revalidation is on.

Documented limitations (`guide-toolset:267–277`, `toolset.py:987–991`):
- The list is rewritten wholesale, so two loads or unloads issued in parallel race and the last write wins.
- Renaming an agent loses its active skills.
- Under `run_live`, an ephemeral skill never expires.

---

## 5. Scoping and attachment

- **Attachment is a toolset.** `SkillToolset(skills=[...], ...)` goes in an agent's `tools` list (`toolset.py:2151–2169`). There is no agent-level `skills` field and no agent-config (YAML) support; a search of `agents/` for "skill" found nothing.
- **Sharing.** One toolset instance can be given to several agents; activation stays separate because the state key carries the agent name. The instance also holds two in-memory caches that are not session-scoped: fetched registry skills per invocation id, 16 invocations deep (`toolset.py:2262–2267`), and materialised-skill hashes keyed by skill name (`toolset.py:2223–2225`).
- **Merging sources.** The app builds one list of `Skill` objects from any loaders and passes it in. Two skills with the same name raise `ValueError("Duplicate skill name ...")` (`toolset.py:2229–2234`).
- **Local versus registry.** Local wins. `load_skill` checks the local dict first (`toolset.py:2433–2435`), and search results drop registry entries that share a local name, with a warning (`toolset.py:847–853`).
- **Enabling and disabling.**
  - `tool_filter` removes individual skill tools, and the instruction then tells the model not to call them (`guide-toolset:242–246`).
  - `tool_name_prefix` renames them; the guide recommends it "when two skill toolsets are on the same agent" (`guide-toolset:237–240`).
  - There is no per-skill enabled flag. To change the set, build a new toolset; `clone_with_updated_skills(skills)` copies the configuration (`toolset.py:2755–2776`).
- **Programmatic control.** `await toolset.load_skill(ctx, name)`, `toolset.unload_skill(ctx, name)`, `toolset.list_active_skills(ctx)` (`toolset.py:2480–2577`). The programmatic load registers the skill's tools but does not put its instructions in the conversation (`toolset.py:2499–2502`).
- **Two toolsets on one agent** share one activation key, because the key has the agent name but no toolset identity (`toolset.py:106–108`). I found no test for that case; the consequence is my inference.
- **Tool name collisions.** A skill's extra tool whose name matches a core skill tool is skipped with an error log (`toolset.py:2410–2421`). A name in `adk_additional_tools` that matches nothing is skipped silently (`guide-toolset:162–164`).

---

## 6. Permissions and security

**What exists:**

| Protection | Where |
|---|---|
| Relative-path validation: rejects empty, `.`, absolute, `..` segments, Windows drives | `_utils.py:87–116` |
| Zip limits: 2,000 entries, 32 MiB declared and decompressed, zip-slip check, duplicate normalised paths | `_utils.py:64–65`, `394–421`, `463–467` |
| GCS: `skill_id` segment validation, blob-path validation, duplicate detection | `_utils.py:732–734`, `784–788` |
| Registry: name must match `^[a-z0-9]+(?:[._-][a-z0-9]+)*$`, at most 256 characters, before it goes into a URL | `gcp_registry.py:51–56`, `245–251` |
| Script path: validated, and checked with `realpath` + `commonpath` against the skill directory | `toolset.py:462–492`, `2121–2123` |
| Materialisation inside the generated wrapper repeats the traversal checks | `toolset.py:1316–1348` |
| Script command built from validated argv with `shlex`, not a shell string | `toolset.py:2035–2044` |
| Generated artifacts: rejects absolute, `..`, and `user:` paths; size and count caps | `toolset.py:337–345`, `76–79` |
| Catalog text is HTML-escaped | `prompt.py:53–56` |
| `adk_additional_tools` can only name tools the developer passed in `additional_tools` | `toolset.py:2386–2421` |

Security fixes in the changelog: zip slip in GCS extraction (2.2.0, line 2365), GCS blob-name traversal (2.13.0, line 429), zip bounds (2.7.0, line 1522), the free-form `command` (2.14.0, line 37).

**What does not exist in the code:**

- No trust check on a skill, whether local or fetched from a registry on the model's request. The zip loader comment calls a registry archive "untrusted until it has been loaded" (`_utils.py:61–63`), but after loading there is no gate.
- No confirmation before activation or before running a script. "confirmation" appears zero times in `toolset.py`.
- No enforcement of `allowed-tools` (section 1).
- No requirement that a skill be loaded before its resources are read or its scripts run.
- No size limit on the body, on resources loaded from a directory or GCS, or on script output returned to the model. The 16 MB payload figure only logs a warning (`toolset.py:1733–1744`).
- No symlink check in the directory loader: `_load_dir` uses `is_file()` and `read_text()`, which follow symlinks (`_utils.py:133–144`). Inferred from the code; not tested.

---

## 7. Developer API

**Smallest setup** (from `guide-toolset:52–66`):

```python
import pathlib

from google.adk.agents import LlmAgent
from google.adk.skills import load_skills_from_dir
from google.adk.tools.skill_toolset import SkillToolset

skills = load_skills_from_dir(pathlib.Path(__file__).parent / "skills")

root_agent = LlmAgent(
    name="assistant",
    instruction="Use your skills when a request matches one of them.",
    tools=[SkillToolset(skills=skills)],
)
```

`SkillToolset` is not exported from `google.adk.tools`; it must be imported from its module (`guide-toolset:31–32`).

**A real sample** combining a code-defined skill, a directory skill, extra tools and script execution (`contributing/samples/environment_and_skills/skills_agent/agent.py:62–100`):

```python
greeting_skill = models.Skill(
    frontmatter=models.Frontmatter(
        name="greeting-skill",
        description=(
            "A friendly greeting skill that can say hello to a specific person."
        ),
        metadata={"adk_additional_tools": ["get_timezone"]},
    ),
    instructions=(
        "Step 1: Read the 'references/hello_world.txt' file to understand how"
        " to greet the user. Step 2: Return a greeting based on the reference."
    ),
    resources=models.Resources(
        references={
            "hello_world.txt": "Hello! So glad to have you here!",  # emoji in the original elided
            "example.md": "This is an example reference.",
        },
    ),
)

weather_skill = load_skill_from_dir(
    pathlib.Path(__file__).parent / "skills" / "weather-skill"
)

# WARNING: UnsafeLocalCodeExecutor has security concerns and should NOT
# be used in production environments.
my_skill_toolset = SkillToolset(
    skills=[greeting_skill, weather_skill],
    additional_tools=[GetTimezoneTool(), get_wind_speed],
    code_executor=UnsafeLocalCodeExecutor(),
)

root_agent = Agent(
    name="skill_user_agent",
    description="An agent that can use specialized skills.",
    tools=[
        my_skill_toolset,
    ],
)
```

Its `SKILL.md` (`.../skills_agent/skills/weather-skill/SKILL.md`):

```
---
name: weather-skill
description: A skill that provides weather information based on reference data.
metadata:
  adk_additional_tools:
    - get_wind_speed
---

Step 1: Check 'references/weather_info.md' for the current weather.
Step 2: If humidity is requested, use run 'scripts/get_humidity.py' with the `location` argument.
Step 3: If wind speed is requested, use the `get_wind_speed` tool.
Step 4: Provide the update to the user.
```

**Full constructor** (`toolset.py:2154–2169`): `skills`, `registry`, `code_executor`, `environment`, `skills_folder`, `script_timeout=300`, `save_output_artifacts=False`, `additional_tools`, `tool_name_prefix`, `tool_filter`, `discovery_mode=LAZY`, `lifecycle_config`.

**ADK-specific frontmatter extensions**, both under `metadata`:
- `adk_additional_tools: [names]` — tools that appear once the skill is active.
- `adk_inject_state: true` — render `{var}`, `{var?}` and `{artifact.name}` in the body from session state when `load_skill` runs (`toolset.py:946–951`; sample at `.../skills_inject_state/skills/code-review-skill/SKILL.md`).

**CLI and eval support:**
- No CLI command for skills. A search for "skill" under `src/google/adk/cli` returned nothing.
- No skill-specific evaluation metric. A search under `src/google/adk/evaluation` returned nothing.
- The prompt optimiser can rewrite skill bodies: `optimization/gepa_root_agent_optimizer.py` treats each skill's instructions as a component keyed `skill_instructions:{skill_name}` and applies candidates with `clone_with_updated_skills` (lines 53–54, 164–177).
- Telemetry spans exist for skill load, resource load and script execution, including whether the model's skill name or path was confirmed to exist (`toolset.py:911–935`, `1120–1123`, `1907–1910`).
- Recorded conversation transcripts ship with a sample (`contributing/samples/environment_and_skills/skills/tests/*.json`).

**An alternative pattern in the samples: no toolset at all.** `contributing/samples/environment_and_skills/local_environment_skill/agent.py:31–45` gives the agent file and shell tools and a prompt telling it to `find skills -name SKILL.md` and read the files itself.

---

## 8. Maturity and gaps

**Status markers disagree.**

| Source | Says |
|---|---|
| `src/google/adk/skills/README.md:3–5` | "This feature is **experimental** and under **active development**." |
| `features/_feature_registry.py:253–255` | `SKILL_TOOLSET`: `STABLE`, default on. The flag gates nothing; no code reads it. |
| `features/_feature_registry.py:250–252`, `283–285` | `SKILL_LIFECYCLE` and `SNAKE_CASE_SKILL_NAME`: `EXPERIMENTAL`, default off. |
| `https://adk.dev/skills/` | "Supported in ADK Python v1.25.0"; marks only TypeScript and Kotlin as experimental. |
| `models.py:48–49` | `allowed_tools` is "optional, experimental". |

**History** (`CHANGELOG.md`): `SkillToolset` added in 1.25.0 (line 3082); scripts in 1.27.0 (2905); registry in 1.34.0 (2471); environment execution in 2.7.0 (1480); lifecycle modes, `unload_skill`, discovery mode and revalidation in 2.10.0 (855–884).

**Churn that shows what was hard:**
- Catalog placement changed three times (section 2).
- Models looped on missing files until hard stop rules were added (lines 2381, 2131).
- Models returned empty replies right after `load_skill` until instruction step 7 was added (line 2108).
- Extra tools did not appear in the same turn the skill was loaded; it took two fixes, disabling tool caching (line 2741) and a later one (line 2489).
- Three path-traversal fixes and the `command` removal (section 6).

**TODOs and stated limitations in code:**
- Parallel load/unload race on the activation list (`toolset.py:987–991`).
- Environment working directory and initialisation are not session-aware (`toolset.py:2809–2810`, `2965–2966`).
- Re-materialising a changed skill cannot delete files the new version dropped (`toolset.py:2951–2952`).
- GET fallback for registry search pending a rollout (`gcp_registry.py:308`).
- Registry search has no score, no paging, and no way to list the whole catalog (`guide-registry:198–206`).

**Tests** show the intended behaviour in detail: 307 tests in `tests/unittests/tools/test_skill_toolset.py` (7,468 lines), plus `test_skill_path_traversal.py`, `tests/unittests/skills/` (models, loaders, prompt) and `tests/unittests/integrations/skill_registry/`. None covers compaction, agent transfer or `AgentTool`.

**One docs inconsistency.** `guide-skill:437–441` says that with nowhere to run scripts `run_skill_script` "returns a `NO_CODE_EXECUTOR` error". `guide-toolset:70–75` says the tool is left out. The code does both: it omits the tool, and returns the error if it is called anyway (section 3).

---

## 9. For StoneTread

Our draft: Agent Skills format; catalog in instructions; body read on demand through a built-in tool; bundled files readable; scripts not executed.

### Take

| What | Why |
|---|---|
| The three-part model: frontmatter, body, resources split into `references`, `assets`, `scripts` | It is the Agent Skills shape, and each part maps to one disclosure step. |
| The validation rules as written: NFKC + 64-character kebab-case name equal to the directory name; description 1–1024; compatibility ≤ 500; whole-line `---` delimiters; unknown keys tolerated | They are the spec's rules and are covered by tests. Tolerating unknown keys keeps other runtimes' skills loadable. |
| Body as a tool result, catalog in the instructions (ADK's `EAGER` mode) | The system prompt stays stable for prompt caching, and the model can load a skill without a discovery round trip. ADK's default costs an extra model turn and ADK flip-flopped on it. |
| `load_skill` returns a `resources` list alongside the body | The model sees exactly which files exist and does not guess paths. |
| Resource reads by required prefix plus lookup in an index built at load time | Traversal is impossible by construction; no model-supplied path reaches the filesystem. |
| Structured errors with codes, and the hard stop on a second not-found in one run | ADK needed this to end retry loops. |
| The "loading a skill does not complete your turn" instruction | ADK added it after models replied with nothing following a load. |
| The no-execution wording: "You cannot run them; use `load_skill_resource` to read one and follow it yourself" | This is exactly our situation, and ADK already ships tested text for it. |
| Parse and preserve `allowed-tools`, `license`, `compatibility`; say plainly they are not enforced | Matches ADK; avoids promising a permission model we do not have. |
| Local skill wins over a remote one with the same name; duplicates in one set are an error | Simple and predictable. |
| Replacing a released skill's body in the outgoing request while leaving the stored event intact | Keeps history truthful and the prompt small, if we ever add unloading. |
| If scripts come later: structured argv, a timeout on every path, sandboxed backends only | ADK shipped a free-form command and had to remove it as an injection hole. |

### Avoid

| What | Why |
|---|---|
| Ignoring compaction | ADK keeps the body only in a tool result and has no handling at all. We compact as a core feature, so we must decide what happens to a loaded body when its tool result is summarised: re-inject it, or record that the skill needs reloading. |
| Activation as one wholesale-rewritten list keyed by agent name | It races under parallel tool calls, breaks when an agent is renamed, and is shared by two toolsets on one agent. If we track activation, key it by a stable id and write per-skill records. |
| Making "active" mean anything when it does not need to | In ADK, activation only switches on extra tools. Without dynamic tools we may not need activation state at all; the tool result in history is the record. |
| Dynamic tool declarations from a skill (`adk_additional_tools`) | They change the tool list mid-conversation, which invalidates the prompt cache, and a misspelt name fails silently. |
| No size limits | ADK returns unbounded bodies, resources and script output to the model and holds every file in memory. Cap the body, each resource read, and the catalog. |
| Reading resources or running scripts of a skill that was never loaded, and no trust step for remote skills | A remote skill chosen by the model can have its script run with no gate. Require a load first and a trust decision per source. |
| A long always-on instruction block full of "MUST" and "report the error to the user and stop", repeated per toolset | It costs tokens on every request and over-constrains the model. Keep ours short. |
| Different result shapes for one tool depending on backend | Makes prompts and clients backend-specific. |
| State templating inside skill bodies (`adk_inject_state`) | A non-standard extension; it renders once at load and raises on a missing key. |
| Following symlinks when loading a skill directory | A skill folder could pull in files from outside itself. Resolve and check containment. |
| The lifecycle modes, eviction cap and per-request revalidation | Experimental, off by default, and they exist mostly to manage dynamic tools. |

---

## Not verified

- Nothing was run. The rendered instruction text in section 2 was assembled by reading the source.
- The compaction outcome in section 4, the two-toolsets consequence in section 5 and the symlink behaviour in section 6 are inferences from the code, not observed behaviour.
- `BuiltInCodeExecutor` and the remote environments (E2B, Daytona, OpenSandbox, Agent Engine) were not read; only their existence was checked.
- The TypeScript, Go and Kotlin ADKs have their own skill implementations per the public docs. Only Python was read.
- The public docs page was scanned for status and wording, not read in full. It is saved at `<analysis workspace>/scratch-adk/docs-skills/skills.txt`.
