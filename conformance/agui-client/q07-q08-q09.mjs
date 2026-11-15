// Q7. Delivering a message that no run of this client produced.
// Q8. RUN_STARTED input echo. Q9. Event metadata.
import { drive, ev, msg, report, header } from "./harness.mjs";

header("Q7", "Delivering a message nobody's run produced");
const held = [msg.user("u1", "hi"), msg.assistant("a1", "hello")];

// 7a. Option a: tiny run with a role:"user" text message.
for (const kind of ["connect", "run"]) {
  const events = [
    ev.runStarted("deliver-1"),
    ev.textStart("u2", { role: "user", name: "Kim" }),
    ev.textContent("u2", "message from another person"),
    ev.textEnd("u2"),
    ev.runFinished("deliver-1"),
  ];
  report(`7a (${kind}Agent). tiny run: TEXT_MESSAGE_START{role:"user", name:"Kim"}`, await drive(kind, events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages", "trace", "isRunningAfter", "result", "console"],
  });
}

// 7a'. other roles through TEXT_MESSAGE_START
for (const role of ["system", "developer", "assistant", "tool", "reasoning", "activity", "narrator"]) {
  const events = [ev.runStarted(), ev.textStart("x1", { role }), ev.textContent("x1", "t"), ev.textEnd("x1"), ev.runFinished()];
  const r = await drive("connect", events);
  console.log(`\n### 7a'. TEXT_MESSAGE_START role=${JSON.stringify(role)} -> ${r.thrown ? "REJECTED: " + r.thrown.message.slice(0, 400) : "accepted " + JSON.stringify(r.messages)}`);
}

// 7b. Option b: RUN_STARTED, MESSAGES_SNAPSHOT, RUN_FINISHED.
for (const kind of ["connect", "run"]) {
  const events = [
    ev.runStarted("deliver-2"),
    ev.messagesSnapshot([...held, msg.user("u2", "message from another person", { name: "Kim" })]),
    ev.runFinished("deliver-2"),
  ];
  report(`7b (${kind}Agent). RUN_STARTED, MESSAGES_SNAPSHOT([u1,a1,u2]), RUN_FINISHED`, await drive(kind, events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages", "trace", "isRunningAfter", "result", "console"],
  });
}

// 7c. Option c: RUN_STARTED carrying the message in input.messages.
{
  const events = [
    ev.runStarted("deliver-3", { input: { threadId: "thread-1", runId: "deliver-3", messages: [msg.user("u2", "message from another person")] } }),
    ev.runFinished("deliver-3"),
  ];
  report("7c (connectAgent). RUN_STARTED{input.messages:[u2]}, RUN_FINISHED", await drive("connect", events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages", "trace", "result", "console"],
  });
}

// 7d. Multimodal user content cannot be streamed as text; snapshot can carry it.
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([...held, { id: "u3", role: "user", content: [{ type: "text", text: "look" }] }]),
    ev.runFinished(),
  ];
  report("7d. snapshot carrying a user message with array content", await drive("connect", events, { initialMessages: held }), {
    show: ["thrown", "messages", "console"],
  });
}

header("Q8", "RUN_STARTED input echo");
const echoInput = (messages, extra = {}) => ({ threadId: "thread-1", runId: "run-1", messages, ...extra });

for (const kind of ["connect", "run"]) {
  const events = [
    ev.runStarted("run-1", { input: echoInput([msg.user("u1", "hi (echo copy, different text)"), msg.user("u-new", "not held by client")]) }),
    ev.runFinished("run-1"),
  ];
  report(`8a (${kind}Agent). client holds [u1,a1]; RUN_STARTED.input.messages = [u1 (different content), u-new]`, await drive(kind, events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages", "counts", "result", "console"],
  });
}

// 8b. input without messages / with empty messages / with state.
{
  const r = await drive("connect", [ev.runStarted("run-1", { input: echoInput([], { state: { fromEcho: true } }) }), ev.runFinished("run-1")], {
    initialMessages: held,
    initialState: { local: 1 },
  });
  report("8b. RUN_STARTED.input = {messages: [], state: {fromEcho:true}} — is state taken from the echo?", r, {
    show: ["thrown", "messages", "state", "counts"],
  });
}
{
  const r = await drive("connect", [ev.runStarted("run-1", { input: { threadId: "thread-1", runId: "run-1" } }), ev.runFinished("run-1")], { initialMessages: held });
  report("8c. RUN_STARTED.input without the required 'messages' field", r, { show: ["thrown", "messages", "console"] });
}
// 8d. Echo in the second run of a stream.
{
  const events = [
    ev.runStarted("run-1"),
    ev.runFinished("run-1"),
    ev.runStarted("run-2", { input: { threadId: "thread-1", runId: "run-2", messages: [msg.user("u-late", "arrived with run-2")] } }),
    ev.textStart("m2"),
    ev.textContent("m2", "reply"),
    ev.textEnd("m2"),
    ev.runFinished("run-2"),
  ];
  report("8d. second run of the stream echoes a new user message in RUN_STARTED.input", await drive("connect", events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages", "counts"],
  });
}
// 8e. Echo includes an activity message and unknown fields.
{
  const events = [
    ev.runStarted("run-1", {
      input: {
        threadId: "thread-1",
        runId: "run-1",
        messages: [{ id: "u9", role: "user", content: "x", author: "user:7", metadata: { author: "user:7" } }],
        unknownTopLevel: 1,
      },
    }),
    ev.runFinished("run-1"),
  ];
  report("8e. echo message with unknown field 'author' and metadata; input with unknown top-level key", await drive("connect", events), {
    show: ["thrown", "messages", "console"],
  });
}

header("Q9", "Event metadata");
{
  const events = [
    ev.runStarted("run-1", { metadata: { onRun: true } }),
    ev.textStart("m1", { metadata: { author: "instance:1" } }),
    ev.textContent("m1", "Hel", { metadata: { chunk: 1 } }),
    ev.textContent("m1", "lo", { metadata: { chunk: 2 } }),
    ev.textEnd("m1", { metadata: { finishReason: "stop", author: "instance:2" } }),
    ev.toolStart("tc1", "search", { parentMessageId: "m1", metadata: { author: "instance:1", startedAt: 1 } }),
    ev.toolArgs("tc1", "{}", { metadata: { argsMeta: true } }),
    ev.toolEnd("tc1", { metadata: { endedAt: 2 } }),
    ev.toolResult("r1", "tc1", "done", { metadata: { author: "tool-runner:9", ms: 12 } }),
    ev.runFinished("run-1", { metadata: { onRunFinished: true } }),
  ];
  report("9a. metadata on TEXT_MESSAGE_START/CONTENT/END, TOOL_CALL_START/ARGS/END, TOOL_CALL_RESULT, RUN_*", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "console"],
  });
}
{
  const events = [
    ev.runStarted(),
    ev.toolStart("tc1", "search", { metadata: { author: "instance:1" } }),
    ev.toolEnd("tc1"),
    ev.runFinished(),
  ];
  report("9b. TOOL_CALL_START without parentMessageId, with metadata — on the tool call or on the minted assistant message?", await drive("connect", events), {
    show: ["thrown", "messages"],
  });
}
{
  const events = [
    ev.runStarted(),
    ev.textStart("m1", { author: "instance:1", metadata: null }),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("9c. unknown top-level field 'author' on TEXT_MESSAGE_START, and metadata: null", await drive("connect", events), {
    show: ["thrown", "messages", "console"],
  });
}
{
  const events = [
    ev.runStarted(),
    ev.textStart("m1", { author: "instance:1" }),
    ev.textContent("m1", "x"),
    ev.textEnd("m1"),
    ev.activitySnapshot("act1", "progress", { pct: 5 }, { metadata: { author: "instance:1" } }),
    ev.runFinished(),
  ];
  report("9d. unknown top-level field 'author' alone on TEXT_MESSAGE_START; metadata on ACTIVITY_SNAPSHOT", await drive("connect", events), {
    show: ["thrown", "messages", "console"],
  });
}
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([msg.assistant("m1", "old", { metadata: { author: "instance:1", keep: 1 } })]),
    ev.textStart("m1", { metadata: { author: "instance:2" } }),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("9e. message from snapshot has metadata {author:instance:1, keep:1}; START(m1) carries {author:instance:2}", await drive("connect", events), {
    show: ["thrown", "messages"],
  });
}

header("Q7/Q8/Q9 extras", "side effects and round trips");
// 7e. A delivery run while the client holds pending interrupts.
{
  const { ProbeAgent } = await import("./harness.mjs");
  const interrupts = [{ id: "int-1", reason: "approval", toolCallId: "tc1" }];
  for (const [label, finish] of Object.entries({
    "tiny run ends RUN_FINISHED (success)": ev.runFinished("deliver-1"),
    "tiny run ends RUN_FINISHED{interrupt} restating the same interrupts": ev.runFinished("deliver-1", { outcome: { type: "interrupt", interrupts } }),
  })) {
    const agent = new ProbeAgent({ initialMessages: held });
    agent.pendingInterrupts = structuredClone(interrupts);
    const r = await drive("connect", [ev.runStarted("deliver-1"), ev.textStart("u2", { role: "user" }), ev.textContent("u2", "other person"), ev.textEnd("u2"), finish], { agent });
    console.log(`\n### 7e. client holds pendingInterrupts [int-1]; ${label}`);
    console.log(`  pendingInterrupts after: ${JSON.stringify(agent.pendingInterrupts)}; messages: ${JSON.stringify(r.messages.map((m) => m.id))}`);
  }
}
// 8f. Subscriber returning stopPropagation from onRunStartedEvent suppresses the echo merge.
{
  const { ProbeAgent } = await import("./harness.mjs");
  const agent = new ProbeAgent({ initialMessages: held });
  agent.subscribe({ onRunStartedEvent: () => ({ stopPropagation: true }) });
  const r = await drive("connect", [ev.runStarted("run-1", { input: { threadId: "thread-1", runId: "run-1", messages: [msg.user("u-new", "x")] } }), ev.runFinished("run-1")], { agent });
  console.log(`\n### 8f. a subscriber's onRunStartedEvent returns {stopPropagation:true}`);
  console.log(`  messages: ${JSON.stringify(r.messages.map((m) => m.id))}`);
}
// 9f. Metadata the client built from events goes back to the server in the next RunAgentInput.
{
  const { ProbeAgent } = await import("./harness.mjs");
  const agent = new ProbeAgent();
  await drive("connect", [
    ev.runStarted("run-1"),
    ev.textStart("m1", { metadata: { author: "instance:1" } }),
    ev.textContent("m1", "hi"),
    ev.textEnd("m1"),
    ev.activitySnapshot("act1", "progress", { pct: 5 }, { metadata: { author: "instance:1" } }),
    ev.runFinished("run-1"),
  ], { agent });
  agent.addMessage({ id: "u2", role: "user", content: "next", metadata: { author: "user:42" } });
  await drive("run", [ev.runStarted("run-2"), ev.runFinished("run-2")], { agent });
  console.log(`\n### 9f. the next RunAgentInput.messages the agent's run() receives`);
  console.log(`  ${JSON.stringify(agent.inputs.at(-1).input.messages)}`);
  console.log(`  (agent.messages still holds: ${JSON.stringify(agent.messages.map((m) => m.id + ":" + m.role))})`);
}
