// Q12. isRunning on a long-lived connectAgent() stream, and a subclass that
// drives isRunning from events.
import { ev, header, ProbeAgent, recorder, captureConsole, rxjs, sleep } from "./harness.mjs";

header("Q12", "isRunning on a long-lived connectAgent() stream");

async function liveConnect(agent, label) {
  const rec = recorder(agent);
  agent.subscribe(rec.sub);
  const cap = captureConsole();
  const subject = new rxjs.Subject();
  agent.enqueue("connect", subject);
  const samples = [];
  const sample = (when) => samples.push([when, agent.isRunning]);
  sample("before connectAgent()");
  let settled = "pending";
  const p = agent.connectAgent().then(
    () => (settled = "resolved"),
    (e) => (settled = "rejected: " + e.message),
  );
  sample("synchronously after connectAgent() returned its promise");
  await sleep();
  sample("stream open, no event yet");
  subject.next(ev.runStarted("run-1"));
  await sleep();
  sample("after RUN_STARTED(run-1)");
  subject.next(ev.textStart("m1"));
  subject.next(ev.textContent("m1", "hi"));
  subject.next(ev.textEnd("m1"));
  subject.next(ev.runFinished("run-1"));
  await sleep();
  sample("after RUN_FINISHED(run-1), stream still open (between runs)");
  await sleep(50);
  sample("50 ms later, still idle, stream still open");
  subject.next(ev.runStarted("run-2"));
  await sleep();
  sample("after RUN_STARTED(run-2)");
  subject.next(ev.runError("failed"));
  await sleep();
  sample("after RUN_ERROR, stream still open");
  subject.next(ev.runStarted("run-3"));
  await sleep();
  sample("after RUN_STARTED(run-3)");
  subject.next(ev.runFinished("run-3"));
  await sleep();
  sample("after RUN_FINISHED(run-3), stream still open");
  samples.push(["connectAgent() promise", settled]);
  subject.complete();
  await p;
  await sleep();
  sample("after the stream completed");
  samples.push(["connectAgent() promise", settled]);
  cap.restore();
  console.log(`\n### ${label}`);
  for (const s of samples) console.log("  " + JSON.stringify(s));
  console.log(`callbacks: ${JSON.stringify(rec.counts)}`);
  console.log("isRunning as seen INSIDE each lifecycle callback:");
  for (const t of rec.trace.filter((t) => /^onRun/.test(t[0]))) console.log("  " + JSON.stringify(t));
  if (cap.captured.length) console.log("console: " + cap.captured.join(" | "));
  console.log(`messages: ${JSON.stringify(agent.messages)}`);
}

await liveConnect(new ProbeAgent(), "12a. stock AbstractAgent");

// A subclass that drives the public field from events. Its subscriber is
// registered in the constructor so it runs before any later subscriber.
class EventDrivenAgent extends ProbeAgent {
  constructor(config) {
    super(config);
    this.subscribe({
      onRunInitialized: () => {
        this.isRunning = false; // undo the unconditional `true` connectAgent/runAgent set
      },
      onRunStartedEvent: () => {
        this.isRunning = true;
      },
      onRunFinishedEvent: () => {
        this.isRunning = false;
      },
      onRunErrorEvent: () => {
        this.isRunning = false;
      },
    });
  }
}
await liveConnect(new EventDrivenAgent(), "12b. subclass sets isRunning from RUN_STARTED / RUN_FINISHED / RUN_ERROR (and false in onRunInitialized)");

// 12c. Does the client ever READ isRunning? Flip it arbitrarily mid-stream.
{
  const agent = new ProbeAgent();
  const subject = new rxjs.Subject();
  agent.enqueue("connect", subject);
  const p = agent.connectAgent();
  await sleep();
  subject.next(ev.runStarted("run-1"));
  subject.next(ev.textStart("m1"));
  await sleep();
  agent.isRunning = false; // lie
  subject.next(ev.textContent("m1", "still "));
  await sleep();
  agent.isRunning = true;
  subject.next(ev.textContent("m1", "applied"));
  subject.next(ev.textEnd("m1"));
  subject.next(ev.runFinished("run-1"));
  await sleep();
  agent.isRunning = false;
  // a new run while isRunning is false
  subject.next(ev.runStarted("run-2"));
  subject.next(ev.textStart("m2"));
  subject.next(ev.textContent("m2", "second"));
  subject.next(ev.textEnd("m2"));
  subject.next(ev.runFinished("run-2"));
  await sleep();
  console.log("\n### 12c. isRunning flipped by hand mid-stream; events keep applying");
  console.log(`  messages: ${JSON.stringify(agent.messages)}`);
  console.log(`  isRunning (as left by the test): ${agent.isRunning}`);
  // runAgent on an agent whose isRunning is true: refused?
  agent.isRunning = true;
  await agent.detachActiveRun();
  console.log(`  after detachActiveRun(): isRunning=${agent.isRunning}`);
  await p;
  agent.isRunning = true;
  agent.enqueue("run", [ev.runStarted("run-3"), ev.runFinished("run-3")]);
  let err = null;
  await agent.runAgent().catch((e) => (err = e.message));
  console.log(`  runAgent() called while isRunning was (manually) true -> ${err ? "THROWN " + err : "ran normally"}; isRunning after=${agent.isRunning}`);
}

// 12d. clone() copies isRunning.
{
  const agent = new ProbeAgent();
  agent.isRunning = true;
  console.log(`\n### 12d. clone() copies the flag: clone.isRunning=${agent.clone().isRunning}`);
}

// 12e. isRunning as seen inside onRunFailed / onRunFinalized when the stream is rejected.
{
  const { drive } = await import("./harness.mjs");
  const r = await drive("connect", [ev.runStarted("run-1"), ev.runStarted("run-2")]);
  console.log("\n### 12e. stream rejected by the verifier: isRunning inside the failure callbacks");
  for (const t of r.trace) console.log("  " + JSON.stringify(t));
  console.log(`  connectAgent() rejected with: ${r.thrown?.message}`);
}

// 12f. Which callbacks fire at RUN_FINISHED (what a UI can hook a re-render on), and one lever:
// the subclass's own onRunFinishedEvent returning a messages mutation makes onMessagesChanged fire.
for (const nudge of [false, true]) {
  const agent = new ProbeAgent();
  agent.subscribe({
    onRunStartedEvent: () => {
      agent.isRunning = true;
    },
    onRunFinishedEvent: ({ messages }) => {
      agent.isRunning = false;
      return nudge ? { messages: [...messages] } : undefined;
    },
  });
  const rec = recorder(agent, { includeOnEvent: true });
  agent.subscribe(rec.sub);
  const subject = new rxjs.Subject();
  agent.enqueue("connect", subject);
  const p = agent.connectAgent();
  await sleep();
  subject.next(ev.runStarted("run-1"));
  subject.next(ev.textStart("m1"));
  subject.next(ev.textContent("m1", "hi"));
  subject.next(ev.textEnd("m1"));
  await sleep();
  const mark = rec.trace.length;
  subject.next(ev.runFinished("run-1"));
  await sleep();
  console.log(`\n### 12f. callbacks fired by RUN_FINISHED alone (stream stays open)${nudge ? ", when the subclass's onRunFinishedEvent returns {messages:[...messages]}" : ""}`);
  for (const t of rec.trace.slice(mark)) console.log("  " + JSON.stringify(t));
  subject.complete();
  await p;
}
