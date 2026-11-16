# AG-UI client probes

These scripts feed event sequences to the real JavaScript AG-UI client and record what it does
with them. StoneTread's output layer is designed around the results, so the scripts are kept to
be re-run when the client is upgraded.

- `REPORT.md` holds the results as of 2026-11-15: `@ag-ui/client` 1.0.2 and `@copilotkit/core`
  1.88.0, on Node 26.7.
- `harness.mjs` is a scripted `AbstractAgent` subclass with a recording subscriber. It supplies
  the event stream and nothing else; everything observed is the client's own behavior.
- `qNN-*.mjs` answer one question each. `x-http-sanity.mjs` repeats some sequences over real
  SSE on 127.0.0.1.

## Run

The scripts use the packages installed in the web app's checkout. By default that is the
`nodeul-web` directory next to this repository; set `WEB_NODE_MODULES` to point elsewhere.

```sh
sh run-all.sh            # writes the raw output of every probe to out/
node q01-join.mjs        # or one at a time
```

### Against StoneTread's real output

- `sh run-replay.sh` runs `stonetread-agui`'s tests with `STONETREAD_EXPORT_STREAMS=out/rust-streams`
  (the tests of groups A, B and F write every stream they check there), then feeds each case to the
  real client (`rust-replay.mjs`) and compares what it holds with what the Rust client held: the
  messages, the state, the pending interrupts. Output: `out/rust-replay.txt`; non-zero exit on a
  difference.
- `sh run-real.sh` builds and starts `crates/stonetread-agui/examples/probe_server.rs` (two engines, the
  scripted model, the output part), runs every `real/rNN-*.mjs` against it with the standard
  TypeScript client (`thread-agent.mjs` is the web's agent class of output.md "웹이 할 일", reduced to
  what the probes need, closings included), writes `out/real-rNN.txt`, and stops the server. A probe exits non-zero on a
  failed check. One probe alone: start the server (`cargo run -p stonetread-agui --example
  probe_server`), then `STONETREAD_PROBE_URL=http://127.0.0.1:<port> node real/r01-join-mid-run.mjs`.

Both need a Rust toolchain; `CARGO_TARGET_DIR` is honoured.

Nothing in the web checkout is modified.

## What the design relies on

The design pages cite these results; `docs/src/content/docs/design/output.md` lists each client
behavior next to what the output layer does about it.
