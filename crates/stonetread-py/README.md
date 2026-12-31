# StoneTread for Python

Run agents with persistent conversations, tool approvals and resumable work.
The Python SDK uses asyncio and the same Rust engine as [the Rust SDK](https://crates.io/crates/stonetread).

**[0.4.5 breaks the previous API](https://github.com/budeul-ai/stonetread/blob/v0.4.5/docs/development/upgrade-0.4.5.md).** Pin `stonetread==0.4.4` until you migrate.

## Install

```sh
uv add stonetread
```

Requires CPython 3.14+. Wheels cover 3.14 and 3.15, including free-threaded builds,
on Linux x86_64 (glibc 2.28+) and macOS 11+ arm64. A source build requires Rust 1.100+
and a native build toolchain.

## Connect to native Gemini

Set `GEMINI_API_KEY` in the server environment. Live requests send the selected conversation and tools to Google and may incur charges.

```python
from stonetread import Agent, MemoryStore, Runtime, gemini

runtime = Runtime(
    store=MemoryStore(),
    model_providers=[gemini()],
    agents=[Agent("desk", model="gemini:gemini-3.5-flash")],
)
```

The [approval example](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/python/gemini-approval.py) reopens the runtime and verifies the signed tool turn before recording a synthetic reservation.

## Run offline

Save as `hello.py` and run `uv run python hello.py`. The scripted model prints
`Hello from StoneTread!` without an API key.

```python
import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime
from stonetread.testing import ScriptedProvider, Text


async def main():
    model = ScriptedProvider([Text("Hello from StoneTread!")])
    async with Runtime(
        store=MemoryStore(),
        agents=[Agent("helper", model="scripted")],
        model_providers=[model],
    ) as runtime:
        run = await runtime.run("room", "helper", messages=[Message.user("Hello")])
        print((await run.wait()).text)


asyncio.run(main())
```

Use `runtime.respond_run` for one HTTP request or `runtime.respond_thread` for
a shared conversation. Cancelling a wait leaves the run active. To stop it, call
`await run.cancel()`.

[Examples](https://budeul-ai.github.io/stonetread/examples/quickstart/) ·
[Tool approvals](https://budeul-ai.github.io/stonetread/components/permissions/) ·
[Python API](https://budeul-ai.github.io/stonetread/design/python-api.html) ·
[Apache-2.0](https://github.com/budeul-ai/stonetread/blob/main/LICENSE)
