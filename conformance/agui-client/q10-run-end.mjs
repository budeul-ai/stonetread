// Q10. How a run ends: RUN_FINISHED.outcome shapes, pendingInterrupts, resume.
import { drive, ev, msg, report, header, ProbeAgent, client } from "./harness.mjs";

header("Q10", "How a run ends");

const outcomes = {
  "(absent)": undefined,
  '{type:"success"}': { type: "success" },
  '{type:"success", pendingToolCallIds:["tc9"]}': { type: "success", pendingToolCallIds: ["tc9"] },
  '{type:"interrupt", interrupts:[{id,reason}]}': { type: "interrupt", interrupts: [{ id: "int-1", reason: "approval" }] },
  '{type:"interrupt", interrupts:[]}': { type: "interrupt", interrupts: [] },
  '{type:"interrupt"} (no interrupts)': { type: "interrupt" },
  '{type:"interrupt", interrupts:[{id}]} (no reason)': { type: "interrupt", interrupts: [{ id: "int-1" }] },
  '{type:"cancelled"}': { type: "cancelled" },
  '{type:"cancelled", reason:"user"}': { type: "cancelled", reason: "user" },
  '{type:"error"}': { type: "error" },
  '{type:"paused"}': { type: "paused" },
  '{} (no type)': {},
  '"success" (string)': "success",
  "null": null,
};

console.log("\n### 10a. RUN_STARTED, RUN_FINISHED{outcome: X} through connectAgent");
for (const [label, outcome] of Object.entries(outcomes)) {
  const fin = ev.runFinished("run-1", outcome === undefined ? {} : { outcome });
  const r = await drive("connect", [ev.runStarted("run-1"), fin]);
  const finished = r.trace.find((t) => t[0] === "onRunFinishedEvent");
  console.log(`- outcome ${label}`);
  console.log(`    ${r.thrown ? "REJECTED: " + r.thrown.name + ": " + r.thrown.message.replace(/\s+/g, " ") : "accepted"}`);
  if (!r.thrown) console.log(`    onRunFinishedEvent params: ${JSON.stringify(finished?.[2])}`);
  if (!r.thrown) console.log(`    agent.pendingInterrupts: ${JSON.stringify(r.pendingInterrupts)}`);
  if (r.console.length) console.log(`    console: ${r.console.map((c) => c.replace(/\s+/g, " ")).join(" | ")}`);
}

console.log("\n### 10b. RUN_FINISHED.result");
{
  const r = await drive("run", [ev.runStarted("run-1"), ev.runFinished("run-1", { result: { answer: 42 } })]);
  console.log(`  runAgent() resolved with result = ${JSON.stringify(r.result)}`);
  const r2 = await drive("run", [ev.runStarted("run-1"), ev.runFinished("run-1", { result: { answer: 42 }, outcome: { type: "interrupt", interrupts: [{ id: "i", reason: "r" }] } })]);
  console.log(`  with interrupt outcome, result = ${JSON.stringify(r2.result)}`);
}

// 10c. pendingInterrupts lifecycle on one agent across calls.
console.log("\n### 10c. pendingInterrupts across calls on one agent");
{
  const agent = new ProbeAgent({ initialMessages: [msg.user("u1", "delete everything")] });
  const interrupts = [
    { id: "int-1", reason: "approval", message: "Delete 3 files?", toolCallId: "tc1", responseSchema: { type: "object" }, metadata: { k: 1 } },
    { id: "int-2", reason: "input", message: "Which folder?" },
  ];
  const log = (label, r) => {
    console.log(`- ${label}`);
    console.log(`    ${r.thrown ? "THROWN: " + r.thrown.message : "ok"}; streams opened so far=${agent.streamsOpened}; pendingInterrupts=${JSON.stringify(agent.pendingInterrupts.map((i) => i.id))}`);
    console.log(`    callbacks: ${JSON.stringify(r.counts)}`);
  };

  let r = await drive("run", [ev.runStarted("run-1"), ev.runFinished("run-1", { outcome: { type: "interrupt", interrupts } })], { agent });
  log("run-1 ends with interrupt outcome (2 interrupts)", r);
  console.log(`    full pendingInterrupts: ${JSON.stringify(agent.pendingInterrupts)}`);

  r = await drive("run", [ev.runStarted("run-2"), ev.runFinished("run-2")], { agent });
  log("runAgent() with NO resume", r);
  agent.queue.run.length = 0; // the stream was never opened

  r = await drive("run", [ev.runStarted("run-2"), ev.runFinished("run-2")], { agent, params: { resume: [{ interruptId: "int-1", status: "resolved", payload: { approved: true } }] } });
  log("runAgent({resume:[int-1 only]})", r);
  agent.queue.run.length = 0;

  r = await drive("connect", [ev.runStarted("c-1"), ev.runFinished("c-1", { outcome: { type: "interrupt", interrupts } })], { agent });
  log("connectAgent() with pending interrupts and no resume (stream re-states the same interrupt outcome)", r);

  r = await drive("run", [ev.runStarted("run-2"), ev.runFinished("run-2")], {
    agent,
    params: {
      resume: [
        { interruptId: "int-1", status: "resolved", payload: { approved: true } },
        { interruptId: "int-2", status: "cancelled" },
        { interruptId: "int-unknown", status: "resolved" },
      ],
    },
  });
  log("runAgent({resume:[int-1 resolved, int-2 cancelled, int-unknown]}) -> run ends in success", r);
  console.log(`    RunAgentInput.resume the agent's run() received: ${JSON.stringify(agent.inputs.at(-1).input.resume)}`);
}

// 10d. What clears pendingInterrupts.
console.log("\n### 10d. what clears pendingInterrupts (each: fresh agent, interrupt run via connectAgent, then a second connectAgent stream)");
const interruptRun = [ev.runStarted("run-1"), ev.runFinished("run-1", { outcome: { type: "interrupt", interrupts: [{ id: "int-1", reason: "approval" }] } })];
for (const [label, second] of Object.entries({
  "RUN_STARTED, RUN_FINISHED (success)": [ev.runStarted("run-2"), ev.runFinished("run-2")],
  "RUN_STARTED, RUN_FINISHED{cancelled}": [ev.runStarted("run-2"), ev.runFinished("run-2", { outcome: { type: "cancelled" } })],
  "RUN_STARTED, RUN_ERROR": [ev.runStarted("run-2"), ev.runError("x")],
  "RUN_STARTED only (stream ends)": [ev.runStarted("run-2")],
  "empty stream": [],
  "RUN_STARTED, RUN_FINISHED{interrupt int-2}": [ev.runStarted("run-2"), ev.runFinished("run-2", { outcome: { type: "interrupt", interrupts: [{ id: "int-2", reason: "x" }] } })],
})) {
  const agent = new ProbeAgent();
  await drive("connect", interruptRun, { agent });
  const before = agent.pendingInterrupts.map((i) => i.id);
  const r = await drive("connect", second, { agent });
  console.log(`- ${label}: before=${JSON.stringify(before)} after=${JSON.stringify(agent.pendingInterrupts.map((i) => i.id))}${r.thrown ? " THROWN " + r.thrown.message : ""}`);
}

// 10e. Interrupt outcome in the middle of a multi-run stream.
{
  const events = [...interruptRun, ev.runStarted("run-2"), ev.runFinished("run-2")];
  const r = await drive("connect", events);
  report("10e. one stream: run-1 ends interrupt, run-2 ends success", r, { sequence: events, show: ["thrown", "pendingInterrupts", "counts"] });
}

// 10f. Expired interrupt.
console.log("\n### 10f. expired interrupt (expiresAt in the past)");
{
  const agent = new ProbeAgent();
  await drive("connect", [ev.runStarted("run-1"), ev.runFinished("run-1", { outcome: { type: "interrupt", interrupts: [{ id: "int-1", reason: "approval", expiresAt: "2020-01-01T00:00:00Z" }] } })], { agent });
  let r = await drive("run", [ev.runStarted("run-2"), ev.runFinished("run-2")], { agent, params: { resume: [{ interruptId: "int-1", status: "resolved", payload: 1 }] } });
  console.log(`- resume resolved  -> ${r.thrown ? "THROWN: " + r.thrown.message : "ok"}`);
  agent.queue.run.length = 0;
  r = await drive("run", [ev.runStarted("run-2"), ev.runFinished("run-2")], { agent, params: { resume: [{ interruptId: "int-1", status: "cancelled" }] } });
  console.log(`- resume cancelled -> ${r.thrown ? "THROWN: " + r.thrown.message : "ok"}; pendingInterrupts=${JSON.stringify(agent.pendingInterrupts)}`);
}

// 10g. buildResumeArray helper.
console.log("\n### 10g. buildResumeArray helper exported by the client");
{
  const ints = [{ id: "int-1", reason: "approval" }, { id: "int-2", reason: "input" }];
  console.log("  " + JSON.stringify(client.buildResumeArray(ints, { "int-1": { status: "resolved", payload: { approved: true } }, "int-2": { status: "cancelled" } })));
  try {
    client.buildResumeArray(ints, { "int-1": { status: "resolved" } });
  } catch (e) {
    console.log("  missing one -> " + e.message);
  }
}

// 10h. RUN_FINISHED while things are still open.
console.log("\n### 10h. RUN_FINISHED while something is still open");
for (const [label, events] of Object.entries({
  "text message open": [ev.runStarted(), ev.textStart("m1"), ev.runFinished()],
  "tool call open": [ev.runStarted(), ev.toolStart("tc1", "t"), ev.runFinished()],
  "step open": [ev.runStarted(), { type: "STEP_STARTED", stepName: "plan" }, ev.runFinished()],
  "text message open, cancelled outcome": [ev.runStarted(), ev.textStart("m1"), ev.runFinished("run-1", { outcome: { type: "cancelled" } })],
  "text message open, then RUN_ERROR": [ev.runStarted(), ev.textStart("m1"), ev.runError("stopped")],
})) {
  const r = await drive("connect", events);
  console.log(`- ${label}: ${r.thrown ? "REJECTED: " + r.thrown.message : "accepted"}`);
}

// 10i. What the outgoing validator (used by HttpAgent.run before sending) accepts for resume.
console.log("\n### 10i. client.enforceOutgoingInput on RunAgentInput.resume shapes (what HttpAgent validates before sending)");
for (const [label, resume] of Object.entries({
  '[{interruptId, status:"resolved", payload:{approved:true}}]': [{ interruptId: "i1", status: "resolved", payload: { approved: true } }],
  '[{interruptId, status:"cancelled"}]': [{ interruptId: "i1", status: "cancelled" }],
  '[{interruptId, status:"resolved"}] (no payload)': [{ interruptId: "i1", status: "resolved" }],
  '[{interruptId, status:"approved"}]': [{ interruptId: "i1", status: "approved" }],
  '[{interruptId}] (no status)': [{ interruptId: "i1" }],
  '[{status:"resolved"}] (no interruptId)': [{ status: "resolved" }],
  '[{interruptId, status:"resolved", payload:null}]': [{ interruptId: "i1", status: "resolved", payload: null }],
  '[{interruptId, status:"resolved", payload:"text", metadata:{by:"user:1"}, extra:1}]': [{ interruptId: "i1", status: "resolved", payload: "text", metadata: { by: "user:1" }, extra: 1 }],
})) {
  const { captureConsole } = await import("./harness.mjs");
  const cap = captureConsole();
  let out;
  try {
    out = "sent as " + JSON.stringify(client.enforceOutgoingInput({ threadId: "t", runId: "r", messages: [], resume }).resume);
  } catch (e) {
    out = "REJECTED before sending: " + e.message.replace(/\s+/g, " ");
  }
  cap.restore();
  console.log(`- resume = ${label}\n    ${out}${cap.captured.length ? "\n    console: " + cap.captured.join(" | ").replace(/\s+/g, " ") : ""}`);
}
