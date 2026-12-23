# JavaScript client integration tests

Run either command from the StoneTread repository root:

```sh
sh crates/stonetread-agui/tests/js/run-real.sh
sh crates/stonetread-agui/tests/js/run-replay.sh
```

- **HTTP/SSE** starts the Rust `probe_server` on an available loopback port, runs all 17 scenarios in `real/`, and stops the server. These cover reconnects, approvals, client tools, worker takeover, shutdown and thread deletion.
- **Stream replay** runs the adapter's Rust tests, reads their freshly exported event streams through the installed JavaScript client, and compares messages, shared state and pending interrupts with each case's expectations. A mismatch, a client error or an empty export fails the command.

For a delegated approval over HTTP, run
`STONETREAD_TEST_AGUI_JS=1 cargo test --locked -p stonetread --test sdk_response delegated::`.
The SDK starts an isolated server. The Rust client replays both requests. The JavaScript client
uses CopilotKit Core to start a run and the AG-UI client to answer the child's card.
The server checks that the tool ran once. The same test rejects a Task approval sent by conversation resume.

Install the pinned test clients with `npm ci --prefix crates/stonetread-agui/tests/js`. Both runners use Node.js and Cargo. Replay also uses `cargo nextest`. Without the local test installation the fallback is `../agent-navigator-web/node_modules` relative to the StoneTread repository root. To use another installation of the web app's dependencies, set `WEB_NODE_MODULES` to its absolute `node_modules` path. Replay uses `@ag-ui/client` and its RxJS dependency. The HTTP suite also uses the CopilotKit Core installation resolved through `@copilotkit/react-core`.

Results are written to `out/` beside these scripts. For HTTP failures, see `out/real-rNN.txt` and `out/probe-server.log`. For replay, see `out/rust-replay.txt` and the corresponding JSON in `out/rust-streams/`. To include the MySQL variants in replay, set `STONETREAD_TEST_MYSQL_URL` to the test server URL and `STONETREAD_REQUIRE_MYSQL=1`.

To debug a single HTTP scenario, start a fresh server from the repository root:

```sh
cargo run --locked -p stonetread-agui --example probe_server -- 8787
```

In another terminal at the repository root:

```sh
STONETREAD_PROBE_URL=http://127.0.0.1:8787 node crates/stonetread-agui/tests/js/real/r06-approval-and-resume.mjs
```

[Client behavior and scenarios](../../../../docs/reference/agui-client-probes.md)
