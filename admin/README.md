# StoneTread Admin

Mount this optional console in an existing Axum or ASGI app. It serves one Korean-language
editor, catalog, revision comparison and test panel from bundled assets. Installing the
StoneTread SDK alone adds no routes. Use this source checkout while 0.2 is in development.

[Preview the editor](../docs/design/stonetread-admin.png) with sample data.

## Connect an application

Use the **same agent source** when building the runtime and the console. For example, obtain
`agents = store.agents()` from a memory or MySQL store and register it with the runtime.
Run the SDK migrations through 0010 before using MySQL. Each mount is a visibility boundary.
Limit the catalog and store to a single group with the same read rights.

In Rust, add `stonetread-admin = { path = "../stonetread/admin" }` to the host's dependencies
and use Axum 0.8. Supply a callback that verifies the application's session on every request.

```rust
use axum::{Router, http::HeaderMap};
use stonetread::{AgentStore, Runtime};
use stonetread_admin::{Access, Admin};
use std::future::Future;

fn mount<F, Fut>(runtime: Runtime, agents: impl AgentStore, authenticate: F) -> Router
where
    F: Fn(HeaderMap) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<Access>> + Send + 'static,
{
    let console = Admin::new(runtime, agents, authenticate)
        .scope_label("Support")
        .protect(["support".into()]);
    Router::new().nest("/admin", console.router())
}
```

Return `None` to deny access or `Some(Access::read(author))` for an authenticated reader.
Add `.edit()`, `.delete()` and `.test()` independently. For a directory use
`Admin::directory(runtime, directory, authenticate)`. To limit a custom read-only source,
use `Admin::read_only(runtime, source, keys, authenticate)`. Empty keys expose nothing.

For Python, install the SDK from `crates/stonetread-py` and the package from `admin/` in
the host's environment. Attach the console during app setup and keep the runtime open for
the lifetime of the app. Here `verify_session` is an async function supplied by the host.

```python
from stonetread_admin import Access, Admin

def mount(app, runtime, agents, verify_session):
    async def authorize(request):
        user = await verify_session(request)
        if not user or not user.can_read_definitions:
            return None
        return Access(user.author, edit=user.can_publish)

    app.mount("/admin", Admin(runtime, agents, authorize, scope_label="Support", protected=["support"]))
```

Open `/admin/index.html` while signed in. Python also accepts an `AgentDir`, or a custom
source with `read_only=True, keys=[...]`. For an application-owned database, implement
`stonetread_admin.WritableSource` with async `get`, `create`, `update`, `delete`, `list`
and `history` methods. Compare revisions and write the new record and audit entry in
one transaction. Raise `AgentAlreadyExistsError`, `AgentRevisionConflictError` or
`AgentNotFoundError` from the SDK on conflicts. Readers can inspect every visible definition,
its history when available, and the scoped catalog. A protected key cannot be deleted.

## Publishing and running

- Keep authentication, session expiry, origin checks, CSRF protection, audit visibility
  and tenant isolation in the host. Keep secrets in the application's connector code.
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
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
node --check python/stonetread_admin/assets/admin.js
uv sync --locked --python 3.14
uv run --locked pytest -q tests
uv run --locked mypy --strict python
```

The [design](../docs/design/stonetread-admin.md) describes the API and trust boundaries.
See the [Rust](tests/router.rs) and [Python](tests/test_asgi.py) tests for mounted examples.
