# StoneTread

Run agents in Rust or Python. A tool can pause for approval, resume on another
worker and stream its result to everyone in the conversation. Your app authenticates
users and decides who can join a room or approve an action.

[Documentation (한국어)](https://budeul-ai.github.io/stonetread/) · [Rust API](https://docs.rs/stonetread/) · [PyPI](https://pypi.org/project/stonetread/) · [Changelog](CHANGELOG.md)

## Five-minute quickstart

Choose a language. Both examples store one message in memory and print
`Hello from StoneTread!` using a scripted reply. No API key or database is required.

### Python

Run this in a terminal with [uv](https://docs.astral.sh/uv/) on Linux x86_64 or macOS arm64.

```sh
uv run --python 3.14 --with stonetread==0.1.0 - <<'PY'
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
PY
```

Use `uv add stonetread` to keep the dependency in a project.

### Rust

With Rust 1.100 or newer, run the following in a fresh directory. The `stonetread`
crate includes the SDK and tool macros. Tokio provides the async entry point.

```sh
cargo new hello-stonetread
cd hello-stonetread
cargo add stonetread@0.1 --no-default-features
cargo add tokio@1 --features macros,rt-multi-thread
cat > src/main.rs <<'RS'
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(ScriptedProvider::new().then_text("Hello from StoneTread!"))
        .agent(Agent::builder("helper").model("scripted").build()?)
        .build()
        .await?;
    let request = RunRequest::new("room", "helper").message(Message::user("Hello"));
    let run = runtime.run(request).await?;
    println!("{}", run.wait().await?.text());
    runtime.shutdown().await;
    Ok(())
}
RS
cargo run
```

For the default build with MySQL, use `cargo add stonetread@0.1`. Enable `mcp`
or `openai-responses` when your application needs those integrations.

## Build an app

- [Run a tool](docs/examples/quickstart.md) and [switch to a live model](docs/components/model-provider.mdx).
- [Ask before writing](docs/components/permissions.mdx) with `Approval`. Use tool or runtime gates for rules that depend on arguments or identity.
- [Stream one request or a shared conversation](docs/components/streaming.mdx) and [recover work on another server](docs/examples/operations.md).

Install the [coding skill](skills/stonetread/SKILL.md) in your app with `npx skills add budeul-ai/stonetread`.
Try “Use $stonetread to build a note tool and test both approval and rejection offline.”

[Contributing](CONTRIBUTING.md) · [Roadmap](ROADMAP.md) · [Security](SECURITY.md) · [Apache-2.0](LICENSE)
