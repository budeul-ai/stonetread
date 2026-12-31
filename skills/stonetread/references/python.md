# Python apps

Install and import `stonetread`. The repository's `stonetread-py` crate builds the native extension. Use CPython 3.14 or newer for 0.4.5. Check which interpreter runs the application, especially for free-threaded builds.

Import `Agent`, `MemoryStore`, `Runtime`, `WorkerSettings` and `ExecutionLimits` from `stonetread`. Use `stonetread.definition` for versioned definitions, `stonetread.store` for `MysqlStore`, `stonetread.errors` for specific exceptions, `stonetread.task` for task graphs, and `stonetread.agui` for transport helpers. Catch the common `StoneTreadError` at the package root.

## Run the offline example

For a fresh project run `uv init --python 3.14 note-agent` and `cd note-agent`. Copy [approval.py](../assets/approval.py) to `approval.py`. Keep the existing package manager and lockfile when integrating into an app.

Run `uv add "stonetread>=0.4.5,<0.5"`. With a local checkout use `uv add /path/to/stonetread/crates/stonetread-py`. Building from source requires Rust 1.100+ and native build tools.

```sh
uv run python approval.py approve
uv run python approval.py reject
```

For a YAML role and a task, copy [selected.py](../assets/selected.py) to the project. Run `uv run python selected.py` and expect `tasks=2 replay=same tool=weekly`.

For an import or wheel problem, check the actual installation first.

```sh
uv run python -c "import sys, stonetread; from importlib.metadata import version; print(sys.version, version('stonetread'), stonetread.__file__)"
```

## Adapt it

- Use `@tool` with a docstring and typed arguments. The example registers `data={"notes": notes}` and injects `ctx: ToolContext`. Only `notebook` and `text` are model arguments. Synchronous tools can run concurrently on worker threads. Protect shared mutable state as appropriate.
- Register `Agent("writer", model="scripted", tools=[append_note])` with a matching provider. In live code choose the provider and model ID together. `openai()` and `openai_responses()` select different protocols.
- Use `async with Runtime(...) as runtime` for a bounded task, or own the runtime in a server's lifespan. Inside an existing event loop, await the coroutine directly.
- `await runtime.run(...)` returns a handle. Inspect `await handle.wait()` for `outcome` and `interrupts`. Waiting can be cancelled independently of the run. To stop execution explicitly, use `await handle.cancel()`.

[Python SDK](https://budeul-ai.github.io/stonetread/design/python-bindings/) · [Providers](https://budeul-ai.github.io/stonetread/components/model-provider/) · [Testing](https://budeul-ai.github.io/stonetread/components/testing/)
