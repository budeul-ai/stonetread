// Q4. Several runs in one stream, one after another. Q5. Overlapping runs.
import { drive, ev, msg, report, header, ProbeAgent, recorder, captureConsole, rxjs, sleep } from "./harness.mjs";

header("Q4", "Several runs in one stream, one after another");

const twoRuns = [
  ev.runStarted("run-1"),
  ev.textStart("m1"),
  ev.textContent("m1", "first"),
  ev.textEnd("m1"),
  ev.runFinished("run-1"),
  ev.runStarted("run-2"),
  ev.textStart("m2"),
  ev.textContent("m2", "second"),
  ev.textEnd("m2"),
  ev.runFinished("run-2"),
];

for (const kind of ["connect", "run"]) {
  const r = await drive(kind, twoRuns);
  report(`4a (${kind}Agent). two complete runs back to back, then the stream completes`, r, {
    sequence: twoRuns,
    show: ["thrown", "messages", "counts", "trace", "isRunningAfter", "result"],
  });
}

// 4b. Three runs, the middle one ends in RUN_ERROR.
for (const kind of ["connect", "run"]) {
  const events = [
    ev.runStarted("run-1"),
    ev.runFinished("run-1"),
    ev.runStarted("run-2"),
    ev.textStart("m2"),
    ev.textContent("m2", "half"),
    ev.runError("model exploded", { code: "X" }),
    ev.runStarted("run-3"),
    ev.textStart("m3"),
    ev.textContent("m3", "third"),
    ev.textEnd("m3"),
    ev.runFinished("run-3"),
  ];
  const r = await drive(kind, events);
  report(`4b (${kind}Agent). run-1 ok, run-2 RUN_ERROR mid-message, run-3 ok`, r, {
    sequence: events,
    show: ["thrown", "messages", "counts", "isRunningAfter", "console"],
  });
}

// 4c. RUN_ERROR as the last event: does runAgent/connectAgent reject?
for (const kind of ["connect", "run"]) {
  const events = [ev.runStarted("run-1"), ev.runError("model exploded")];
  const r = await drive(kind, events);
  report(`4c (${kind}Agent). RUN_STARTED, RUN_ERROR, stream completes`, r, {
    sequence: events,
    show: ["thrown", "counts", "isRunningAfter", "console"],
  });
}

// 4d. Live stream: isRunning sampled between runs while the stream stays open.
for (const kind of ["connect", "run"]) {
  const agent = new ProbeAgent();
  const rec = recorder(agent);
  agent.subscribe(rec.sub);
  const subject = new rxjs.Subject();
  agent.enqueue(kind, subject);
  const samples = [];
  const sample = (label) => samples.push([label, agent.isRunning]);
  sample("before call");
  let settled = "pending";
  const p = (kind === "run" ? agent.runAgent() : agent.connectAgent()).then(
    () => (settled = "resolved"),
    (e) => (settled = "rejected: " + e.message),
  );
  await sleep();
  sample("after call, stream open, no event yet");
  subject.next(ev.runStarted("run-1"));
  await sleep();
  sample("after RUN_STARTED(run-1)");
  subject.next(ev.runFinished("run-1"));
  await sleep();
  sample("after RUN_FINISHED(run-1), stream still open");
  samples.push(["promise state", settled]);
  subject.next(ev.runStarted("run-2"));
  await sleep();
  sample("after RUN_STARTED(run-2)");
  subject.next(ev.runFinished("run-2"));
  await sleep();
  sample("after RUN_FINISHED(run-2), stream still open");
  subject.complete();
  await p;
  await sleep();
  sample("after stream completed");
  samples.push(["promise state", settled]);
  console.log(`\n### 4d (${kind}Agent). live stream, isRunning sampled`);
  for (const s of samples) console.log("  " + JSON.stringify(s));
  console.log(`callbacks: ${JSON.stringify(rec.counts)}`);
}

header("Q5", "Overlapping runs: second RUN_STARTED before the first finished");
for (const kind of ["connect", "run"]) {
  const events = [
    ev.runStarted("run-1"),
    ev.textStart("m1"),
    ev.textContent("m1", "first"),
    ev.textEnd("m1"),
    ev.runStarted("run-2"),
    ev.runFinished("run-2"),
    ev.runFinished("run-1"),
  ];
  const r = await drive(kind, events);
  report(`5a (${kind}Agent). RUN_STARTED(run-1) … RUN_STARTED(run-2) before RUN_FINISHED(run-1)`, r, {
    sequence: events,
    show: ["thrown", "messages", "counts", "isRunningAfter", "console"],
  });
}

// 5b. Same runId repeated.
{
  const events = [ev.runStarted("run-1"), ev.runStarted("run-1"), ev.runFinished("run-1")];
  const r = await drive("connect", events);
  report("5b. RUN_STARTED(run-1) twice in a row (same runId)", r, { sequence: events, show: ["thrown", "counts"] });
}

// 5c. RUN_FINISHED for a different runId than the open run.
{
  const events = [ev.runStarted("run-1"), ev.runFinished("run-OTHER")];
  const r = await drive("connect", events);
  report("5c. RUN_FINISHED carrying a different runId than the open run", r, { sequence: events, show: ["thrown", "counts"] });
}

// 5d. RUN_STARTED with a threadId that is not the agent's.
{
  const events = [{ type: "RUN_STARTED", threadId: "some-other-thread", runId: "run-1" }, { type: "RUN_FINISHED", threadId: "some-other-thread", runId: "run-1" }];
  const r = await drive("connect", events);
  report("5d. RUN_STARTED/RUN_FINISHED with a threadId different from agent.threadId", r, { show: ["thrown", "counts"] });
  console.log(`agent.threadId after: ${r.agent.threadId}`);
}
