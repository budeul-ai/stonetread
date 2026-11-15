// Q6. Events outside a run: before any RUN_STARTED, and after RUN_FINISHED.
import { drive, ev, msg, header } from "./harness.mjs";

header("Q6", "Events outside a run");

const candidates = {
  MESSAGES_SNAPSHOT: () => ev.messagesSnapshot([msg.user("u1", "hi")]),
  STATE_SNAPSHOT: () => ev.stateSnapshot({ n: 1 }),
  STATE_DELTA: () => ev.stateDelta([{ op: "add", path: "/n", value: 2 }]),
  CUSTOM: () => ev.custom("presence", { who: "kim" }),
  RAW: () => ev.raw({ any: "thing" }),
  ACTIVITY_SNAPSHOT: () => ev.activitySnapshot("act1", "progress", { pct: 1 }),
  TEXT_MESSAGE_START: () => ev.textStart("m1"),
  TOOL_CALL_RESULT: () => ev.toolResult("r1", "tc1", "x"),
  STEP_STARTED: () => ({ type: "STEP_STARTED", stepName: "s" }),
  RUN_FINISHED: () => ev.runFinished("run-0"),
  RUN_ERROR: () => ev.runError("boom"),
};

const row = (label, r) =>
  console.log(
    `  ${label.padEnd(20)} ${r.thrown ? "REJECTED: " + r.thrown.message : "accepted"}` +
      (r.thrown ? "" : `  messages=${JSON.stringify(r.messages.map((m) => m.id))} state=${JSON.stringify(r.state)} callbacks=${JSON.stringify(r.counts)}`),
  );

for (const kind of ["connect", "run"]) {
  console.log(`\n### 6a (${kind}Agent). as the FIRST event of the stream (followed by nothing; stream completes)`);
  for (const [name, make] of Object.entries(candidates)) row(name, await drive(kind, [make()]));
}

for (const kind of ["connect", "run"]) {
  console.log(`\n### 6b (${kind}Agent). AFTER RUN_STARTED … RUN_FINISHED, with no new RUN_STARTED`);
  for (const [name, make] of Object.entries(candidates)) {
    row(name, await drive(kind, [ev.runStarted("run-1"), ev.runFinished("run-1"), make()]));
  }
}

console.log(`\n### 6c (connectAgent). AFTER RUN_STARTED … RUN_ERROR, with no new RUN_STARTED`);
for (const [name, make] of Object.entries(candidates)) {
  row(name, await drive("connect", [ev.runStarted("run-1"), ev.runError("x"), make()]));
}

console.log(`\n### 6d (connectAgent). empty stream (completes without any event)`);
row("(no events)", await drive("connect", []));
console.log(`### 6d (runAgent). empty stream (completes without any event)`);
row("(no events)", await drive("run", []));

console.log(`\n### 6e (connectAgent). what was applied before a post-RUN_FINISHED event rejected the stream`);
{
  const r = await drive("connect", [
    ev.runStarted("run-1"),
    ev.textStart("m1"),
    ev.textContent("m1", "kept?"),
    ev.textEnd("m1"),
    ev.runFinished("run-1"),
    ev.custom("presence", {}),
  ]);
  console.log(`  thrown: ${JSON.stringify(r.thrown)}`);
  console.log(`  messages: ${JSON.stringify(r.messages)}`);
  console.log(`  callbacks: ${JSON.stringify(r.counts)}`);
}

// 6f. One rejected event on a live stream: is the source torn down, and are later events lost?
{
  const { ProbeAgent, rxjs, sleep, captureConsole } = await import("./harness.mjs");
  const agent = new ProbeAgent();
  const subject = new rxjs.Subject();
  agent.enqueue("connect", subject);
  const cap = captureConsole();
  let state = "pending";
  const p = agent.connectAgent().then(() => (state = "resolved"), (e) => (state = "rejected: " + e.message));
  await sleep();
  subject.next(ev.runStarted("run-1"));
  subject.next(ev.runFinished("run-1"));
  await sleep();
  const before = `subscribed=${subject.observed} promise=${state} isRunning=${agent.isRunning}`;
  subject.next(ev.custom("presence", { who: "kim" })); // outside a run
  await sleep();
  const after = `subscribed=${subject.observed} promise=${state} isRunning=${agent.isRunning}`;
  subject.next(ev.runStarted("run-2"));
  subject.next(ev.textStart("m2"));
  subject.next(ev.textContent("m2", "lost"));
  await sleep();
  cap.restore();
  console.log(`\n### 6f (connectAgent, live stream). a CUSTOM event between runs on an open stream`);
  console.log(`  before the CUSTOM event: ${before}`);
  console.log(`  after  the CUSTOM event: ${after}`);
  console.log(`  a later, valid run-2 on the same source: messages=${JSON.stringify(agent.messages)}`);
  await p;
}

// 6g. An event type the protocol does not know, and a subscriber that throws.
{
  const { drive: d, ProbeAgent } = await import("./harness.mjs");
  const r = await d("connect", [ev.runStarted(), { type: "PRESENCE", who: "kim" }, { type: "THREAD_RENAMED", title: "x" }, ev.runFinished()], { includeOnEvent: true });
  console.log(`\n### 6g. unknown event types inside a run`);
  console.log(`  thrown: ${JSON.stringify(r.thrown)}; onEvent saw: ${JSON.stringify(r.trace.filter((t) => t[0].startsWith("onEvent")).map((t) => t[0]))}`);
  for (const c of r.console) console.log("  console " + c);
  const agent = new ProbeAgent();
  agent.subscribe({
    onTextMessageContentEvent: () => {
      throw new Error("subscriber bug");
    },
  });
  const r2 = await d("connect", [ev.runStarted(), ev.textStart("m1"), ev.textContent("m1", "ok"), ev.textEnd("m1"), ev.runFinished()], { agent });
  console.log(`\n### 6h. a subscriber callback that throws`);
  console.log(`  thrown: ${JSON.stringify(r2.thrown)}; messages: ${JSON.stringify(r2.messages)}`);
  for (const c of r2.console) console.log("  console " + c);
}

// 6i. Unknown event types OUTSIDE a run (they are dropped before the verifier sees them).
{
  const { drive: d } = await import("./harness.mjs");
  const events = [
    { type: "PRESENCE", who: "kim" },
    ev.runStarted("run-1"),
    ev.runFinished("run-1"),
    { type: "PRESENCE", who: "lee" },
    ev.runStarted("run-2"),
    ev.textStart("m2"),
    ev.textContent("m2", "still alive"),
    ev.textEnd("m2"),
    ev.runFinished("run-2"),
  ];
  const r = await d("connect", events, { includeOnEvent: true });
  console.log(`\n### 6i. unknown type before the first RUN_STARTED and between runs`);
  console.log(`  thrown: ${JSON.stringify(r.thrown)}; messages: ${JSON.stringify(r.messages)}`);
  console.log(`  onEvent saw: ${JSON.stringify(r.trace.filter((t) => t[0].startsWith("onEvent")).map((t) => t[0].slice(8)))}`);
  console.log(`  console: ${r.console.length} warning(s), e.g. ${r.console[0]}`);
}
