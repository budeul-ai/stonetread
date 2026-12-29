# StoneTread Admin

Mount this optional console in an existing Axum or ASGI app. It serves one Korean-language
editor, catalog, revision comparison and test panel from bundled assets. Installing the
StoneTread SDK alone adds no routes. Use this source checkout while 0.2 is in development.

[Preview the editor](../docs/design/stonetread-admin.png) with sample data.

## Try the server locally

From the repository root, start the [offline demo](examples/demo.py).

```sh
uv run --locked --project admin admin/examples/demo.py
```

Open [the local console](http://127.0.0.1:8788/admin/). Select a model, tools and skills in
the settings form. The YAML / JSON tab edits the same draft. Save a change, then run a
test to see the actual tools and instructions sent to the scripted provider.
The demo grants access to local users and keeps all data in memory. Use only synthetic
inputs. Its loopback check is for this demo and must be replaced with real authentication
in a deployed host.

## Connect an application

Register `store.agents()` as the runtime's agent source and pass the runtime to the
console. The console uses that same source and reads the runtime catalog on demand.
Run the SDK migrations through 0010 before using MySQL. Each mount is a visibility boundary.
Limit the catalog and store to a single group with the same read rights.

In Rust, add `stonetread-admin = { path = "../stonetread/admin" }` to the host's dependencies
and use Axum 0.8. Supply a callback that verifies the application's session on every request.

```rust
use axum::{Router, http::HeaderMap};
use stonetread::Runtime;
use stonetread_admin::{Access, Admin};
use std::future::Future;

fn mount<F, Fut>(runtime: Runtime, authenticate: F) -> stonetread::Result<Router>
where
    F: Fn(HeaderMap) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<Access>> + Send + 'static,
{
    let console = Admin::from_runtime(runtime, authenticate)?
        .scope_label("Support")
        .protect(["support".into()]);
    Ok(Router::new().nest("/admin", console.router()))
}
```

Return `None` to deny access or `Some(Access::read(author))` for an authenticated reader.
Add `.edit()`, `.delete()` and `.test()` independently. Built-in memory and MySQL
registries implement `AgentSource::writable_store()`. A custom source can opt in or use
`Admin::new(runtime, store, authenticate)` explicitly. A directory exposes its current
preloaded keys and is read-only. To limit a custom read-only source, use
`Admin::read_only(runtime, source, keys, authenticate)`. The same key list applies to
delegation targets on validation. An empty list exposes no definitions.

For Python, install the SDK from `crates/stonetread-py` and the package from `admin/` in
the host's environment. Attach the console during app setup and keep the runtime open for
the lifetime of the app. Here `verify_session` is an async function supplied by the host.

```python
from stonetread_admin import Access, Admin

def mount(app, runtime, verify_session):
    async def authorize(request):
        user = await verify_session(request)
        if not user or not user.can_read_definitions:
            return None
        return Access(user.author, edit=user.can_publish)

    app.mount("/admin", Admin(runtime, authorize=authorize, scope_label="Support", protected=["support"]))
```

Open `/admin/index.html` while signed in. Python also accepts an `AgentDir`, or a custom
source with `read_only=True, keys=[...]`. For an application-owned database, implement
`stonetread_admin.WritableSource` with async `get`, `create`, `update`, `delete`, `list`
and `history` methods. Compare revisions and write the new record and audit entry in
one transaction. Raise `AgentAlreadyExistsError`, `AgentRevisionConflictError` or
`AgentNotFoundError` from the SDK on conflicts. Readers can inspect every visible definition,
its history when available, and the scoped catalog. A protected key cannot be deleted.

## API contracts

- `GET /api/context` returns the runtime's registered model aliases, tool groups, skills
  and toolset names, including those supplied at run time. Register entries in
  `AgentCatalog` to make them selectable. The `connector` field remains `true` for
  a toolset registered through a provider.
  Tools attached only to unrelated static agents remain private.
- `POST /api/parse` decodes YAML or JSON using the SDK. `POST /api/check` also resolves
  references and runs host policy. Neither endpoint writes the definition, calls the
  model or opens an external connection. Publication checks again.
- Send `X-StoneTread-Admin: 1` on each API request. Read the quoted `ETag` returned
  by a successful create, read or update. Send it unchanged in `If-Match` for an update,
  delete or test. Missing and malformed conditions return 428. Stale revisions return 409.
  Custom stores should provide a nonempty revision of up to 256 visible ASCII characters
  with no spaces or double quotes.

The demo supports the same API as a mounted app. To exercise an update from a Python
client while the example is running, retrieve the definition and return its tag unchanged.

```python
import httpx

with httpx.Client(
    base_url="http://127.0.0.1:8788/admin/api/",
    headers={"X-StoneTread-Admin": "1"},
) as client:
    current = client.get("agent?key=devops").raise_for_status()
    spec = current.json()["spec"]
    spec["max_steps"] = 4
    updated = client.put(
        "agent?key=devops", json=spec, headers={"If-Match": current.headers["ETag"]}
    ).raise_for_status()
    result = client.post(
        "test?key=devops", content="Check service status",
        headers={"If-Match": updated.headers["ETag"]},
    ).raise_for_status()
    print(result.json()["text"])
```

## Live conversation API

Mount `RunApi` separately when a product needs to run published agents. The editor's
`Access` flags and its isolated `test_with` callback grant no conversation access.
The runtime handles admission, execution, questions and recovery. The host owns user
authentication, thread membership, per-agent access and who may answer a particular run.

```rust
use stonetread_admin::RunApi;

// authorize_run receives (HeaderMap, RunAction) and returns Option<Author> asynchronously.
let runs = RunApi::new(runtime.clone(), authorize_run)?;
let app = axum::Router::new().nest("/api", runs.router());
```

```python
from stonetread_admin import RunApi

# authorize_run(request, action) returns the authenticated actor ID or None.
app.mount("/api", RunApi(runtime, authorize=authorize_run))
```

Return an identity only after authorizing the requested operation. On creation, the
application receives the server-generated thread ID and selected agent. Track membership
in durable application storage. A read grant covers the conversation's visible messages
and questions. The runtime separately applies `agent_policy`, tool permissions and
`may_answer`. With cookies, retain the host's session and CSRF checks.

| Method and route under the mount | JSON input and result |
| --- | --- |
| `POST /threads` | `{"agent":"ops"}` validates a saved definition, creates an empty conversation and returns `threadId` with 201. |
| `POST /threads/{thread}/runs` | `{"agent":"ops","requestId":"msg-1","message":"Check status"}` returns 202 with the admitted `runId`, `messageSeq` and `replayed`. |
| `GET /threads/{thread}` | Visible messages, current questions and any shared state. |
| `GET /threads/{thread}/runs/{run}` | Immediate run status, `definitionRevision`, last complete public assistant text, open questions, continuation and merge links. |
| `POST /threads/{thread}/runs/{run}/resume` | `{"answers":[{"questionId":"…","kind":"approve"}]}` returns 202 with the continuation ID. Use `reject` with an optional `reason`, or `reply` with a JSON `value` for input questions. |

Every request body uses JSON with a 256 KiB limit. Each new message explicitly selects its
agent because a thread can host more than one. The selected definition is resolved when
the worker prepares the run. Keep the same request ID, agent, actor and text on delivery
retries. The store reserves a run and persists the message atomically. A conflicting
delivery is refused. Use a fresh request ID for the next turn.

On interruption, retain the thread ID and original run ID. Submit only questions for
that run. After a lost response, read the original run's `continuedBy` and follow it.
The new run's `continues` points back. Read the original run's `toolCalls` to check the
actual outcome of calls. A completed response can describe a denied tool. Its worker checks the latest definition and
revalidates the original requester’s tool access before making any call. Follow `mergedInto` for merged submissions.
A closed or unrelated question returns 409. Use the runtime's AG-UI subscriptions when
the application also needs streamed events.

### Run the offline HTTP example

From the repository root, run the [Axum example](examples/conversations.rs). It uses
one demo caller and one editor on loopback with public, synthetic identities. Use
only disposable data. The example exposes no external model or remote tool.

```sh
cargo run --locked --manifest-path admin/Cargo.toml --example conversations
```

From a second shell, use the two identities separately.

```sh
base=http://127.0.0.1:8790
curl -fsS "$base/admin/api/agents" -H 'Authorization: Bearer demo-editor' \
  -H 'X-StoneTread-Admin: 1' --json '{"key":"ops","model":"local","instructions":"Check status","tools":["service_status"]}'
caller='Authorization: Bearer demo-user'
thread=$(curl -fsS "$base/api/threads" -H "$caller" --json '{"agent":"ops"}' | jq -r .threadId)
runs="$base/api/threads/$thread/runs"
run=$(curl -fsS "$runs" -H "$caller" --json '{"agent":"ops","requestId":"msg-1","message":"Check status"}' | jq -r .runId)
curl -fsS "$runs/$run" -H "$caller" | jq
```

Read the run again until it is interrupted. Inspect the question before approving it.
The example's tool only returns a simulated service status.

```sh
question=$(curl -fsS "$runs/$run" -H "$caller" | jq -er '.pendingQuestions[0].id')
answer=$(jq -n --arg id "$question" '{answers:[{kind:"approve",questionId:$id}]}')
next=$(curl -fsS "$runs/$run/resume" -H "$caller" --json "$answer" | jq -er .runId)
curl -fsS "$runs/$next" -H "$caller" | jq
```

For restart recovery set `STONETREAD_RUN_DEMO_MYSQL_URL` to a dedicated, empty database
on `127.0.0.1` and add `--features mysql` to the server command before startup.
Stop the process while interrupted, restart it with the same database and resume using
the saved IDs. The [live regression](tests/mysql_restart.py) verifies this path with eight
concurrent answers and a second restart. It also resumes a Rust approval on Python
and verifies that changing the input schema refuses the original call. Match schemas
exactly across workers, including `required` and `additionalProperties` for no-argument tools.
Match approval and checked-argument semantics too. For example, a Python `@tool` with
argument binding can have a different authorization fingerprint from a Rust function
with the same public JSON schema. The original approval will then be refused. Monitor
`toolCalls` on the original run when moving work between implementations.

Memory-only data disappears on process exit.

## Publishing and running

- Keep authentication, session expiry, origin checks, CSRF protection, audit visibility
  and tenant isolation in the host. Supply credentials through a host-side callback.
- Use `.policy(...)` in Rust or `policy=...` in Python to restrict the resolved catalog
  entries. Check runtime access independently for the actual requester using `agent_policy`.
- The editor checks YAML and JSON with the SDK. Web drafts cannot read server files. A save
  writes normalized data and a new revision. Comments and formatting are discarded.
  Existing runs retain their snapshot. A conflict preserves the draft for manual comparison.
- Test execution requires both a grant and a host callback (`.test_with(...)` or
  `test_with=...`). Execute the exact `StoredAgent` argument with isolated storage and
  allowlisted test tools. Looking the key up again could execute a newer version.
- Delete retires the key. History can still contain old instructions. Plan retention
  and read permissions accordingly.

## Local checks

From this directory with Rust 1.100+, uv and Node installed, run the following.

```sh
cargo fmt --all --check
cargo test --locked --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
node --check python/stonetread_admin/assets/admin.js
node --test tests/*.test.mjs
uv sync --locked --python 3.14
uv run --locked pytest -q tests
uv run --locked mypy --strict python examples/demo.py
```

The [design](../docs/design/stonetread-admin.md) describes the API and trust boundaries.
See the [Rust](tests/router.rs) and [Python](tests/test_asgi.py) tests for mounted examples.
