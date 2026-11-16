// Q16. Does `remember` survive the trip from the screen to the server? A local HTTP server
// returns a run that ends with an approval interrupt; the stock HttpAgent then answers it with
// runAgent({resume: [{interruptId, status: "resolved", payload: {approved: true, remember:
// "thread"}}]}), and once more with a resume built by buildResumeArray (the helper CopilotKit
// imports from @ag-ui/client). Records what the server received.
import http from "node:http";
import { client, ev, sleep, header } from "./harness.mjs";

header("16", "resume carries remember to the server");
const { HttpAgent, buildResumeArray } = client;

const interrupt = {
  id: "call-1",
  reason: "approval",
  message: "Send this mail?",
  toolCallId: "call-1",
  metadata: { stonetread: { agent: "x", tool: "mail__send", remember: { key: "mail.send", anyRequester: false } } },
};
const bodies = [];
const server = http.createServer(async (req, res) => {
  let body = "";
  for await (const chunk of req) body += chunk;
  const input = JSON.parse(body);
  bodies.push(input);
  res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
  const answered = Array.isArray(input.resume) && input.resume.length > 0;
  const events = answered
    ? [ev.runStarted(input.runId), ev.runFinished(input.runId)]
    : [ev.runStarted(input.runId), ev.runFinished(input.runId, { outcome: { type: "interrupt", interrupts: [interrupt] } })];
  for (const [n, event] of events.entries()) res.write(`id: ${n + 1}\ndata: ${JSON.stringify(event)}\n\n`);
  res.end();
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const url = `http://127.0.0.1:${server.address().port}/run`;

let failed = false;
async function ask(agent) {
  await agent.runAgent();
  await sleep();
  return agent.pendingInterrupts.map((i) => i.id);
}

// (a) resume written by hand.
{
  const agent = new HttpAgent({ url, threadId: "thread-1" });
  const pending = await ask(agent);
  console.log(`\n### 16a. after the first run: pendingInterrupts=${JSON.stringify(pending)}`);
  const resume = [{ interruptId: "call-1", status: "resolved", payload: { approved: true, remember: "thread" } }];
  let thrown = null;
  await agent.runAgent({ resume }).catch((e) => (thrown = e.message));
  await sleep();
  const sent = bodies.at(-1).resume;
  const ok = sent?.[0]?.payload?.remember === "thread";
  failed ||= !ok;
  console.log(`### 16b. runAgent({resume}) by hand: thrown=${JSON.stringify(thrown)}`);
  console.log(`  the server received resume=${JSON.stringify(sent)}`);
  console.log(`  resume[0].payload.remember === "thread": ${ok}`);
  console.log(`  pendingInterrupts after the answer's run: ${JSON.stringify(agent.pendingInterrupts.map((i) => i.id))}`);
}

// (b) resume built by buildResumeArray from the agent's pending interrupts.
{
  const agent = new HttpAgent({ url, threadId: "thread-2" });
  await ask(agent);
  const resume = buildResumeArray(agent.pendingInterrupts, {
    "call-1": { status: "resolved", payload: { approved: true, remember: "thread" } },
  });
  console.log(`\n### 16c. buildResumeArray(pendingInterrupts, {call-1: {resolved, {approved, remember}}}) = ${JSON.stringify(resume)}`);
  let thrown = null;
  await agent.runAgent({ resume }).catch((e) => (thrown = e.message));
  await sleep();
  const sent = bodies.at(-1).resume;
  const ok = sent?.[0]?.payload?.remember === "thread";
  failed ||= !ok;
  console.log(`### 16d. runAgent({resume: buildResumeArray(..)}): thrown=${JSON.stringify(thrown)}`);
  console.log(`  the server received resume=${JSON.stringify(sent)}`);
  console.log(`  resume[0].payload.remember === "thread": ${ok}`);
}

server.close();
console.log(`\nverdict: ${failed ? "remember LOST on the way" : "remember reaches the server both ways"}`);
process.exit(failed ? 1 : 0);
