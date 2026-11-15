// Q13. runAgent() while a connectAgent() stream is open on the same agent.
import { ev, msg, header, ProbeAgent, recorder, captureConsole, rxjs, sleep } from "./harness.mjs";
import { CopilotKitCore, ckVersion } from "./ck.mjs";

header("Q13", "runAgent() while a connectAgent() stream is open on the same agent");

const ids = (agent) => JSON.stringify(agent.messages.map((m) => `${m.id}:${typeof m.content === "string" ? m.content : ""}`));

// 13a. Plain client, no detach.
{
  const agent = new ProbeAgent({ initialMessages: [msg.user("u1", "hi")] });
  const rec = recorder(agent);
  agent.subscribe(rec.sub);
  const cap = captureConsole();
  const connectStream = new rxjs.Subject();
  const runStream = new rxjs.Subject();
  agent.enqueue("connect", connectStream).enqueue("run", runStream);
  const log = [];
  const note = (what) => log.push(`${what} | isRunning=${agent.isRunning} messages=${ids(agent)}`);

  let connectState = "pending";
  let runState = "pending";
  const pc = agent.connectAgent().then(() => (connectState = "resolved"), (e) => (connectState = "rejected: " + e.message));
  await sleep();
  connectStream.next(ev.runStarted("c-run"));
  connectStream.next(ev.textStart("fromConnect"));
  connectStream.next(ev.textContent("fromConnect", "A"));
  await sleep();
  note("connect stream: RUN_STARTED, START(fromConnect), CONTENT('A')");

  agent.addMessage(msg.user("u2", "second question"));
  const pr = agent.runAgent().then(() => (runState = "resolved"), (e) => (runState = "rejected: " + e.message));
  await sleep();
  note(`runAgent() called WITHOUT detaching; connect promise=${connectState}; connect stream still subscribed=${connectStream.observed}`);

  runStream.next(ev.runStarted("r-run"));
  runStream.next(ev.textStart("fromRun"));
  runStream.next(ev.textContent("fromRun", "R"));
  await sleep();
  note("run stream: RUN_STARTED, START(fromRun), CONTENT('R')");

  connectStream.next(ev.textContent("fromConnect", "B"));
  await sleep();
  note("connect stream: CONTENT(fromConnect,'B')");

  runStream.next(ev.textContent("fromRun", "S"));
  await sleep();
  note("run stream: CONTENT(fromRun,'S')");

  runStream.next(ev.textEnd("fromRun"));
  runStream.next(ev.runFinished("r-run"));
  runStream.complete();
  await pr;
  await sleep();
  note(`run stream finished and completed; run promise=${runState}; connect promise=${connectState}; connect stream still subscribed=${connectStream.observed}`);

  connectStream.next(ev.textContent("fromConnect", "C"));
  await sleep();
  note("connect stream: CONTENT(fromConnect,'C') after the run ended");

  await agent.detachActiveRun();
  await sleep();
  note(`detachActiveRun() after the run ended; connect promise=${connectState}; connect stream still subscribed=${connectStream.observed}`);
  cap.restore();
  console.log("\n### 13a. plain @ag-ui/client: runAgent() with the connect stream still attached (no detach)");
  for (const l of log) console.log("  " + l);
  console.log(`callbacks: ${JSON.stringify(rec.counts)}`);
  if (cap.captured.length) console.log("console: " + cap.captured.join(" | "));
  connectStream.complete();
  await pc;
}

// 13b. Plain client, detach first.
{
  const agent = new ProbeAgent({ initialMessages: [msg.user("u1", "hi")] });
  const rec = recorder(agent);
  agent.subscribe(rec.sub);
  const connectStream = new rxjs.Subject();
  agent.enqueue("connect", connectStream);
  const log = [];
  const note = (what) => log.push(`${what} | isRunning=${agent.isRunning} messages=${ids(agent)}`);
  let connectState = "pending";
  const pc = agent.connectAgent().then((r) => (connectState = "resolved " + JSON.stringify(r.newMessages.map((m) => m.id))), (e) => (connectState = "rejected: " + e.message));
  await sleep();
  connectStream.next(ev.runStarted("c-run"));
  connectStream.next(ev.textStart("m1"));
  connectStream.next(ev.textContent("m1", "Hel"));
  await sleep();
  note("connect stream: RUN_STARTED, START(m1), CONTENT('Hel')  (run and message still open)");
  // events pushed in the same tick as the detach
  connectStream.next(ev.textContent("m1", "lo"));
  const detached = agent.detachActiveRun();
  connectStream.next(ev.textContent("m1", " (pushed after detach was requested)"));
  await detached;
  note(`await detachActiveRun() returned; connect promise=${connectState}; source still subscribed=${connectStream.observed}; teardowns=${agent.streamsTornDown}`);
  await sleep();
  note(`one tick later; connect promise=${connectState}`);
  connectStream.next(ev.textContent("m1", " LATE"));
  connectStream.next(ev.textEnd("m1"));
  connectStream.next(ev.runFinished("c-run"));
  await sleep();
  note("connect source emitted CONTENT(' LATE'), END, RUN_FINISHED after the detach");
  console.log("\n### 13b. plain @ag-ui/client: detachActiveRun() on an open connect stream, then late events");
  for (const l of log) console.log("  " + l);
  console.log(`callbacks: ${JSON.stringify(rec.counts)}`);
  console.log(`trace tail: ${JSON.stringify(rec.trace.slice(-3))}`);
  await pc;

  // then a run on the same agent: its stream re-opens m1
  agent.enqueue("run", [
    ev.runStarted("r-run"),
    ev.textStart("m1"),
    ev.textContent("m1", "lo world"),
    ev.textEnd("m1"),
    ev.runFinished("r-run"),
  ]);
  await agent.runAgent();
  console.log(`  then runAgent() whose stream continues m1 with START(m1), CONTENT('lo world'), END: messages=${ids(agent)}`);
}

// 13c. The real CopilotKit core.
{
  const agent = new ProbeAgent({ agentId: "probe", initialMessages: [msg.user("u1", "hi")] });
  const order = [];
  const origDetach = agent.detachActiveRun.bind(agent);
  agent.detachActiveRun = async () => {
    order.push(`detachActiveRun() called (connect source subscribed=${connectStream.observed})`);
    await origDetach();
    order.push(`detachActiveRun() resolved (connect source subscribed=${connectStream.observed})`);
  };
  const origRun = agent.run.bind(agent);
  agent.run = (input) => {
    order.push(`agent.run() called (connect source subscribed=${connectStream.observed}); input.messages=${JSON.stringify(input.messages.map((m) => m.id))}`);
    return origRun(input);
  };
  agent.subscribe({
    onRunInitialized: () => order.push("onRunInitialized"),
    onRunFinalized: () => order.push("onRunFinalized"),
  });
  const copilotkit = new CopilotKitCore({ agents__unsafe_dev_only: { probe: agent } });
  const errors = [];
  copilotkit.subscribe({ onError: ({ error, code }) => errors.push(`${code}: ${error.message}`) });

  const connectStream = new rxjs.Subject();
  agent.enqueue("connect", connectStream);
  let connectState = "pending";
  const pc = copilotkit.connectAgent({ agent }).then(() => (connectState = "resolved"), (e) => (connectState = "rejected " + e.message));
  await sleep(30);
  connectStream.next(ev.runStarted("c-run"));
  connectStream.next(ev.runFinished("c-run"));
  await sleep();
  order.push(`-- connect stream open and idle; isRunning=${agent.isRunning}; copilotkit.connectAgent promise=${connectState}`);

  agent.enqueue("run", [ev.runStarted("r-run"), ev.textStart("m1"), ev.textContent("m1", "answer"), ev.textEnd("m1"), ev.runFinished("r-run")]);
  agent.addMessage(msg.user("u2", "question"));
  order.push("-- copilotkit.runAgent({agent}) called");
  await copilotkit.runAgent({ agent });
  await sleep();
  order.push(`-- copilotkit.runAgent resolved; isRunning=${agent.isRunning}; connect promise=${connectState}; connect source subscribed=${connectStream.observed}`);
  connectStream.next(ev.runStarted("c-run-2"));
  connectStream.next(ev.textStart("late"));
  connectStream.next(ev.textContent("late", "from the old connect stream"));
  await sleep();
  order.push(`-- old connect source emitted RUN_STARTED, START(late), CONTENT; messages=${ids(agent)}`);
  console.log(`\n### 13c. real @copilotkit/core ${ckVersion}: copilotkit.runAgent({agent}) while copilotkit.connectAgent({agent}) stream is open`);
  for (const o of order) console.log("  " + o);
  console.log(`  copilotkit onError: ${JSON.stringify(errors)}`);
  await pc;
}

// 13d. What copilotkit.connectAgent() does to the agent before opening the stream.
{
  const agent = new ProbeAgent({
    agentId: "probe",
    initialMessages: [msg.user("u1", "held before connect")],
    initialState: { held: true },
  });
  agent.pendingInterrupts = [{ id: "int-held", reason: "approval" }];
  const copilotkit = new CopilotKitCore({ agents__unsafe_dev_only: { probe: agent } });
  const errors = [];
  copilotkit.subscribe({ onError: ({ error, code }) => errors.push(`${code}: ${error.message}`) });
  const seen = [];
  const origConnect = agent.connect.bind(agent);
  agent.connect = (input) => {
    seen.push(`first connect(): input.messages=${JSON.stringify(input.messages.map((m) => m.id))} input.state=${JSON.stringify(input.state)} agent.pendingInterrupts=${JSON.stringify(agent.pendingInterrupts.map((i) => i.id))}`);
    agent.connect = (input2) => {
      seen.push(`second connect(): input.messages=${JSON.stringify(input2.messages.map((m) => m.id))} input.state=${JSON.stringify(input2.state)}`);
      return origConnect(input2);
    };
    return origConnect(input);
  };
  agent.enqueue("connect", [ev.runStarted("c1"), ev.messagesSnapshot([msg.user("s1", "from server")]), ev.stateSnapshot({ fromServer: 1 }), ev.runFinished("c1")]);
  await copilotkit.connectAgent({ agent });
  await sleep();
  seen.push(`after first connect: messages=${ids(agent)} state=${JSON.stringify(agent.state)}`);
  agent.enqueue("connect", [ev.runStarted("c2"), ev.runFinished("c2")]);
  await copilotkit.connectAgent({ agent });
  await sleep();
  seen.push(`after second connect (same thread): messages=${ids(agent)} state=${JSON.stringify(agent.state)}`);
  console.log(`\n### 13d. real @copilotkit/core ${ckVersion}: copilotkit.connectAgent() on an agent that already holds messages, state and a pending interrupt`);
  for (const s of seen) console.log("  " + s);
  console.log(`  copilotkit onError: ${JSON.stringify(errors)}`);
}

// 13e. A connect stream the base verifier rejects, through copilotkit.connectAgent().
{
  const agent = new ProbeAgent({ agentId: "probe" });
  const copilotkit = new CopilotKitCore({ agents__unsafe_dev_only: { probe: agent } });
  const errors = [];
  copilotkit.subscribe({ onError: ({ error, code }) => errors.push(`${code}: ${error.message}`) });
  const cap = captureConsole();
  agent.enqueue("connect", [ev.messagesSnapshot([msg.user("s1", "from server")])]);
  let outcome;
  await copilotkit.connectAgent({ agent }).then((r) => (outcome = "resolved " + JSON.stringify(r)), (e) => (outcome = "rejected " + e.message));
  await sleep();
  cap.restore();
  console.log(`\n### 13e. real @copilotkit/core ${ckVersion}: connect stream whose first event is MESSAGES_SNAPSHOT (plain AbstractAgent subclass)`);
  console.log(`  copilotkit.connectAgent -> ${outcome}`);
  console.log(`  messages=${ids(agent)}; copilotkit onError: ${JSON.stringify(errors)}`);
}
