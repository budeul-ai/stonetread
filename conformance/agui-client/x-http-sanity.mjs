// End-to-end sanity check: the same sequences over a real HTTP SSE response on
// 127.0.0.1, through the stock HttpAgent.run() and a connect() built from the
// client's own exported transport pieces. Confirms the scripted-Observable
// probes match what arrives off the wire.
import http from "node:http";
import { client, ev, msg, recorder, captureConsole, sleep, header } from "./harness.mjs";

header("X", "HTTP/SSE sanity check (127.0.0.1)");
const { HttpAgent, runHttpRequest, transformHttpEventStream } = client;

const scripts = new Map();
const requests = [];
const server = http.createServer(async (req, res) => {
  let body = "";
  for await (const chunk of req) body += chunk;
  requests.push({ method: req.method, url: req.url, accept: req.headers.accept, body: body ? JSON.parse(body) : null });
  const script = scripts.get(req.url);
  res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
  let n = 0;
  for (const step of script) {
    if (typeof step === "number") await sleep(step);
    else if (typeof step === "string") res.write(step); // raw bytes (comments, other SSE fields)
    else res.write(`id: ${++n}\nevent: ${step.type}\ndata: ${JSON.stringify(step)}\n\n`);
  }
  res.end();
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${server.address().port}`;

class WireAgent extends HttpAgent {
  connect(input) {
    return transformHttpEventStream(
      runHttpRequest(() => this.fetch(this.url.replace("/run", "/connect"), this.requestInit(input))),
    );
  }
}

async function go(kind, path, script, initialMessages) {
  scripts.set(path, script);
  const agent = new WireAgent({ url: base + "/run", threadId: "thread-1", initialMessages });
  if (kind === "run") agent.url = base + path;
  else agent.url = base + path.replace("/connect", "/run");
  const rec = recorder(agent);
  agent.subscribe(rec.sub);
  const cap = captureConsole();
  let thrown = null;
  const t0 = Date.now();
  await (kind === "run" ? agent.runAgent() : agent.connectAgent()).catch((e) => (thrown = e.message));
  await sleep();
  cap.restore();
  return { agent, rec, thrown, ms: Date.now() - t0, console: cap.captured };
}

// (1) join prelude with SSE comments / keepalives and id:/event: fields, stream held open 150 ms after RUN_FINISHED.
{
  const r = await go("connect", "/connect-1", [
    ": connected\n\n",
    ev.runStarted("run-1"),
    ev.messagesSnapshot([msg.user("u1", "hi")]),
    ev.textStart("m1", { metadata: { author: "instance:1" } }),
    ev.textContent("m1", "Hel"),
    ": keepalive\n\n",
    ev.textContent("m1", "lo"),
    ev.textEnd("m1"),
    ev.runFinished("run-1"),
    150,
    ": keepalive\n\n",
    ev.runStarted("run-2"),
    ev.runFinished("run-2", { outcome: { type: "cancelled" } }),
  ]);
  console.log("\n### X1. connect over SSE: comments, id:/event: fields, two runs, 150 ms idle gap after the first RUN_FINISHED");
  console.log(`  thrown: ${r.thrown}; took ${r.ms >= 150 ? ">=150" : "<150"} ms (resolved only when the response ended)`);
  console.log(`  messages: ${JSON.stringify(r.agent.messages)}`);
  console.log(`  callbacks: ${JSON.stringify(r.rec.counts)}`);
  console.log(`  console: ${JSON.stringify(r.console)}`);
}
// (2) first event not RUN_STARTED, over the wire, via run().
{
  const r = await go("run", "/run-2", [ev.messagesSnapshot([msg.user("u1", "hi")])]);
  console.log("\n### X2. run over SSE whose first event is MESSAGES_SNAPSHOT");
  console.log(`  thrown: ${r.thrown}`);
}
// (3) replay doubling over the wire.
{
  const r = await go("run", "/run-3", [ev.runStarted(), ev.textStart("m1"), ev.textContent("m1", "Hello"), ev.textEnd("m1"), ev.runFinished()], [msg.assistant("m1", "Hello")]);
  console.log("\n### X3. run over SSE replaying a held message");
  console.log(`  thrown: ${r.thrown}; messages: ${JSON.stringify(r.agent.messages)}`);
}
// (4) what the stock HttpAgent sends, and stock HttpAgent.connectAgent().
{
  const last = requests.at(-1);
  console.log("\n### X4. the request the stock HttpAgent.run() sent");
  console.log(`  ${last.method} ${last.url} accept=${last.accept}`);
  console.log(`  body keys: ${JSON.stringify(Object.keys(last.body))}`);
  console.log(`  body: ${JSON.stringify(last.body)}`);
  const plain = new HttpAgent({ url: base + "/run-3", threadId: "thread-1" });
  const rec = recorder(plain);
  plain.subscribe(rec.sub);
  const before = requests.length;
  let thrown = null;
  const result = await plain.connectAgent().catch((e) => (thrown = e.message));
  await sleep();
  console.log("\n### X5. stock HttpAgent.connectAgent() (HttpAgent has no connect())");
  console.log(`  thrown: ${thrown}; result: ${JSON.stringify(result)}; HTTP requests made: ${requests.length - before}; callbacks: ${JSON.stringify(rec.counts)}`);
}
// (5) non-200 and a dropped connection mid-run.
{
  const srv2 = http.createServer((req, res) => {
    if (req.url === "/409") {
      res.writeHead(409, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: "run already active" }));
    } else {
      res.writeHead(200, { "content-type": "text/event-stream" });
      res.write(`data: ${JSON.stringify(ev.runStarted())}\n\ndata: ${JSON.stringify(ev.textStart("m1"))}\n\ndata: ${JSON.stringify(ev.textContent("m1", "par"))}\n\n`);
      setTimeout(() => res.destroy(), 30);
    }
  });
  await new Promise((r) => srv2.listen(0, "127.0.0.1", r));
  const b2 = `http://127.0.0.1:${srv2.address().port}`;
  for (const path of ["/409", "/drop"]) {
    const agent = new HttpAgent({ url: b2 + path, threadId: "thread-1" });
    const rec = recorder(agent);
    agent.subscribe(rec.sub);
    const cap = captureConsole();
    let thrown = null;
    await agent.runAgent().catch((e) => (thrown = `${e.name}: ${e.message}`));
    await sleep();
    cap.restore();
    console.log(`\n### X6. stock HttpAgent.runAgent() against ${path === "/409" ? "an HTTP 409 JSON response" : "a response that is cut off mid-message"}`);
    console.log(`  thrown: ${thrown}`);
    console.log(`  messages: ${JSON.stringify(agent.messages)}; isRunning=${agent.isRunning}; callbacks: ${JSON.stringify(rec.counts)}`);
  }
  srv2.close();
}
server.close();
