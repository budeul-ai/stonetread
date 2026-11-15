// Q15: what a screen can send while a run is in progress.
//  (a) Does `metadata` on a user message the client holds reach the server in the request body?
//  (b) What happens when runAgent() is called on an agent whose run is still streaming?
// Both go through the stock HttpAgent against a real SSE response on 127.0.0.1.
import http from "node:http";
import { client, ev, msg, recorder, captureConsole, sleep, header } from "./harness.mjs";

header("Q15", "sending while a run is in progress");
const { HttpAgent } = client;

const queue = []; // one script per request, in order
const requests = [];
const server = http.createServer(async (req, res) => {
  let body = "";
  for await (const chunk of req) body += chunk;
  const n = requests.push({ at: Date.now(), body: JSON.parse(body) });
  const script = queue.shift() ?? [];
  let closed = false;
  res.on("close", () => {
    if (!res.writableEnded) closed = true;
  });
  res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
  for (const step of script) {
    if (closed) break;
    if (typeof step === "number") await sleep(step);
    else res.write(`data: ${JSON.stringify(step)}\n\n`);
  }
  requests[n - 1].clientClosedEarly = closed;
  res.end();
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const url = `http://127.0.0.1:${server.address().port}/run`;

// (a) metadata and name on an outgoing user message.
{
  queue.push([ev.runStarted("run-a"), ev.runFinished("run-a")]);
  const agent = new HttpAgent({ url, threadId: "thread-1" });
  agent.addMessage(msg.user("u1", "Staging first.", { name: "kim", metadata: { answerTo: "q-1", n: 1 }, extra: "dropped?" }));
  let thrown = null;
  await agent.runAgent({ forwardedProps: { stonetread: { answers: [{ questionId: "q-1", messageId: "u1" }] } } }).catch((e) => (thrown = e.message));
  const sent = requests.at(-1).body;
  console.log("\n### Q15a. a user message with name, metadata and an unknown field, sent by runAgent()");
  console.log(`  thrown: ${thrown}`);
  console.log(`  messages in the request body: ${JSON.stringify(sent.messages)}`);
  console.log(`  forwardedProps in the request body: ${JSON.stringify(sent.forwardedProps)}`);
}

// (b) runAgent() again while the first run's response is still open.
{
  queue.push([ev.runStarted("run-1"), ev.textStart("m1"), ev.textContent("m1", "working "), 300, ev.textContent("m1", "done"), ev.textEnd("m1"), ev.runFinished("run-1")]);
  queue.push([ev.runStarted("run-2"), ev.textStart("m2"), ev.textContent("m2", "second"), ev.textEnd("m2"), ev.runFinished("run-2")]);
  const agent = new HttpAgent({ url, threadId: "thread-1" });
  const rec = recorder(agent);
  agent.subscribe(rec.sub);
  const cap = captureConsole();
  const before = requests.length;
  agent.addMessage(msg.user("u1", "do the work"));
  const out = { first: "pending", second: "pending" };
  const p1 = agent.runAgent({ runId: "run-1" }).then(
    () => (out.first = "resolved"),
    (e) => (out.first = `rejected: ${e.name}: ${e.message}`),
  );
  await sleep(80);
  const runningAtSecondCall = agent.isRunning;
  agent.addMessage(msg.user("u2", "one more thing"));
  const p2 = agent.runAgent({ runId: "run-2" }).then(
    () => (out.second = "resolved"),
    (e) => (out.second = `rejected: ${e.name}: ${e.message}`),
  );
  await sleep(40);
  const afterSecondCall = { ...out, isRunning: agent.isRunning, requests: requests.length - before };
  await Promise.allSettled([p1, p2]);
  await sleep(350);
  cap.restore();
  const mine = requests.slice(before);
  console.log("\n### Q15b. runAgent() called 80 ms into a run whose response stays open for 300 ms");
  console.log(`  isRunning when the second call was made: ${runningAtSecondCall}`);
  console.log(`  40 ms after the second call: ${JSON.stringify(afterSecondCall)}`);
  console.log(`  in the end: ${JSON.stringify(out)}; isRunning=${agent.isRunning}`);
  console.log(`  HTTP requests: ${mine.length}; runIds sent: ${JSON.stringify(mine.map((r) => r.body.runId))}; message ids sent: ${JSON.stringify(mine.map((r) => r.body.messages.map((m) => m.id)))}`);
  console.log(`  server saw the client close the first response early: ${mine[0]?.clientClosedEarly}`);
  console.log(`  messages: ${JSON.stringify(agent.messages)}`);
  console.log(`  callbacks: ${JSON.stringify(rec.counts)}`);
  console.log(`  console: ${JSON.stringify(cap.captured)}`);
}
server.close();
