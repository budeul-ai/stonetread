// Q14. Tool calls: message shapes, and tools the client executes itself.
import { drive, ev, msg, report, header, ProbeAgent, rxjs, sleep, captureConsole } from "./harness.mjs";
import { CopilotKitCore, ckVersion } from "./ck.mjs";

header("Q14", "Tool calls");

const full = (tc, name, args, extra) => [ev.toolStart(tc, name, extra), ev.toolArgs(tc, args), ev.toolEnd(tc)];

// 14a. Without parentMessageId.
{
  const events = [ev.runStarted(), ...full("tc1", "search", '{"q":"cats"}'), ev.toolResult("r1", "tc1", "3 results"), ev.runFinished()];
  report("14a. TOOL_CALL_START without parentMessageId, ARGS, END, RESULT", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "trace"],
  });
}

// 14b. parentMessageId naming a message that does not exist yet.
{
  const events = [ev.runStarted(), ...full("tc1", "search", '{"q":"cats"}', { parentMessageId: "a1" }), ev.toolResult("r1", "tc1", "3 results"), ev.runFinished()];
  report("14b. parentMessageId='a1' (no such message yet)", await drive("connect", events), { sequence: events, show: ["thrown", "messages"] });
}

// 14c. parentMessageId naming the assistant text message that was just streamed.
{
  const events = [
    ev.runStarted(),
    ev.textStart("a1"),
    ev.textContent("a1", "Let me look."),
    ev.textEnd("a1"),
    ...full("tc1", "search", '{"q":"cats"}', { parentMessageId: "a1" }),
    ...full("tc2", "search", '{"q":"dogs"}', { parentMessageId: "a1" }),
    ev.toolResult("r2", "tc2", "dogs: 5"),
    ev.toolResult("r1", "tc1", "cats: 3"),
    ev.textStart("a2"),
    ev.textContent("a2", "Done."),
    ev.textEnd("a2"),
    ev.runFinished(),
  ];
  report("14c. text a1, then two tool calls with parentMessageId=a1, results out of order, then text a2", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}

// 14d. Two tool calls without parentMessageId -> one assistant message each.
{
  const events = [ev.runStarted(), ...full("tc1", "a", "{}"), ...full("tc2", "b", "{}"), ev.runFinished()];
  report("14d. two tool calls, neither with parentMessageId", await drive("connect", events), { sequence: events, show: ["thrown", "messages"] });
}

// 14e. parentMessageId naming a user message.
{
  const events = [ev.runStarted(), ...full("tc1", "a", "{}", { parentMessageId: "u1" }), ev.runFinished()];
  report("14e. parentMessageId names a USER message", await drive("connect", events, { initialMessages: [msg.user("u1", "hi")] }), {
    sequence: events,
    show: ["thrown", "messages", "console"],
  });
}

// 14f. Result arrives after a trailing text message; result for an unknown call; result before END.
{
  const events = [
    ev.runStarted(),
    ...full("tc1", "search", "{}", { parentMessageId: "a1" }),
    ev.textStart("a2"),
    ev.textContent("a2", "meanwhile"),
    ev.textEnd("a2"),
    ev.toolResult("r1", "tc1", "late result"),
    ev.toolResult("r9", "tc-unknown", "orphan result"),
    ev.runFinished(),
  ];
  report("14f. result after a trailing text message; and a result for a tool call nobody holds", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}
{
  const events = [ev.runStarted(), ev.toolStart("tc1", "search"), ev.toolResult("r1", "tc1", "early"), ev.toolArgs("tc1", "{}"), ev.toolEnd("tc1"), ev.runFinished()];
  report("14g. TOOL_CALL_RESULT before TOOL_CALL_END", await drive("connect", events), { sequence: events, show: ["thrown", "messages"] });
}

// 14h. Result content shapes and the tool message 'error' field.
{
  const events = [
    ev.runStarted(),
    ...full("tc1", "search", "{}"),
    ev.toolResult("r1", "tc1", [{ type: "text", text: "part" }], { role: "tool", error: "boom" }),
    ev.runFinished(),
  ];
  report("14h. TOOL_CALL_RESULT with array content, role:'tool' and an 'error' field", await drive("connect", events), {
    show: ["thrown", "messages", "console"],
  });
}
{
  const events = [ev.runStarted(), ...full("tc1", "search", "{}"), ev.toolResult("r1", "tc1", { ok: true }), ev.runFinished()];
  report("14i. TOOL_CALL_RESULT with object content (not string / parts)", await drive("connect", events), { show: ["thrown", "messages"] });
}

// 14j. Invalid JSON args; onToolCallEndEvent still fires.
{
  const events = [ev.runStarted(), ev.toolStart("tc1", "search"), ev.toolArgs("tc1", '{"q": "ca'), ev.toolEnd("tc1"), ev.runFinished()];
  report("14j. arguments that never become valid JSON", await drive("connect", events), { show: ["thrown", "messages", "counts"] });
}

// 14k. What the plain client reports for a call left unanswered.
console.log("\n### 14k. plain client: onRunFinishedEvent.pendingToolCallIds");
for (const [label, events] of Object.entries({
  "call answered in-stream": [ev.runStarted(), ...full("tc1", "t", "{}"), ev.toolResult("r1", "tc1", "x"), ev.runFinished()],
  "call left unanswered": [ev.runStarted(), ...full("tc1", "t", "{}"), ...full("tc2", "t", "{}"), ev.toolResult("r2", "tc2", "x"), ev.runFinished()],
  "outcome names pendingToolCallIds": [ev.runStarted(), ...full("tc1", "t", "{}"), ev.runFinished("run-1", { outcome: { type: "success", pendingToolCallIds: ["tcX"] } })],
  "unanswered + interrupt outcome": [ev.runStarted(), ...full("tc1", "t", "{}"), ev.runFinished("run-1", { outcome: { type: "interrupt", interrupts: [{ id: "i1", reason: "tool_call", toolCallId: "tc1" }] } })],
  "call from an earlier run in the same stream": [ev.runStarted("r1"), ...full("tc1", "t", "{}"), ev.runFinished("r1"), ev.runStarted("r2"), ev.runFinished("r2")],
})) {
  const r = await drive("run", events);
  const fins = r.trace.filter((t) => t[0] === "onRunFinishedEvent").map((t) => t[2]);
  console.log(`- ${label}: ${r.thrown ? "THROWN " + r.thrown.message : JSON.stringify(fins)}; runAgent().newMessages=${JSON.stringify(r.result?.newMessageIds)}`);
}

// 14l. Real CopilotKit core: a frontend tool the client must execute.
async function ckToolRun(label, firstRun, { handler, followUp, keepStreamOpen = false, viaConnect = false } = {}) {
  const agent = new ProbeAgent({ agentId: "probe", initialMessages: viaConnect ? [] : [msg.user("u1", "what is the weather in Seoul?")] });
  const copilotkit = new CopilotKitCore({ agents__unsafe_dev_only: { probe: agent } });
  const errors = [];
  copilotkit.subscribe({ onError: ({ error, code }) => errors.push(`${code}: ${error.message}`) });
  const calls = [];
  const cap = captureConsole();
  copilotkit.addTool({
    name: "getWeather",
    description: "weather",
    agentId: "probe",
    ...(followUp !== undefined ? { followUp } : {}),
    handler:
      handler ??
      (async (args, ctx) => {
        calls.push({ args, toolCallId: ctx?.toolCall?.id });
        return { tempC: 21 };
      }),
  });
  let stream;
  if (keepStreamOpen) {
    stream = new rxjs.Subject();
    agent.enqueue(viaConnect ? "connect" : "run", stream);
  } else {
    agent.enqueue(viaConnect ? "connect" : "run", firstRun);
  }
  // the follow-up run the client starts after executing the tool
  agent.enqueue("run", [ev.runStarted("run-2"), ev.textStart("a2"), ev.textContent("a2", "It is 21C."), ev.textEnd("a2"), ev.runFinished("run-2")]);
  let state = "pending";
  const p = (viaConnect ? copilotkit.connectAgent({ agent }) : copilotkit.runAgent({ agent })).then(() => (state = "resolved"));
  if (keepStreamOpen) {
    await sleep(30);
    for (const e of firstRun) stream.next(e);
    await sleep(60);
    console.log(`\n### ${label}`);
    console.log(`  stream still open after RUN_FINISHED: promise=${state}; tool handler calls so far=${calls.length}; run() invocations=${agent.inputs.filter((i) => i.kind === "run").length}`);
    stream.complete();
    await p;
    await sleep(60);
    console.log(`  after the stream completed: promise=${state}; tool handler calls=${JSON.stringify(calls)}; run() invocations=${agent.inputs.filter((i) => i.kind === "run").length}`);
  } else {
    await p;
    await sleep(60);
    console.log(`\n### ${label}`);
    console.log(`  tool handler calls: ${JSON.stringify(calls)}`);
  }
  cap.restore();
  const runs = agent.inputs.filter((i) => i.kind === "run");
  console.log(`  agent.run() invocations: ${runs.length}`);
  runs.forEach((r, i) => {
    console.log(`  run #${i + 1} RunAgentInput: runId=${runs.findIndex((x) => x.input.runId === r.input.runId) === i ? "uuid#" + (i + 1) : "same as run #" + (runs.findIndex((x) => x.input.runId === r.input.runId) + 1)} resume=${JSON.stringify(r.input.resume)} tools=${JSON.stringify(r.input.tools.map((t) => t.name))}`);
    console.log(`     messages=${JSON.stringify(r.input.messages)}`);
  });
  console.log(`  final agent.messages: ${JSON.stringify(agent.messages)}`);
  console.log(`  pendingInterrupts after: ${JSON.stringify(agent.pendingInterrupts.map((i) => i.id))}`);
  console.log(`  copilotkit onError: ${JSON.stringify(errors)}; console: ${JSON.stringify(cap.captured.filter((c) => !c.includes("no parameters schema")))}`);
  return agent;
}

const toolRun = [ev.runStarted("run-1"), ...full("tc1", "getWeather", '{"city":"Seoul"}', { parentMessageId: "a1" }), ev.runFinished("run-1")];
await ckToolRun(`14l. real @copilotkit/core ${ckVersion}: run ends RUN_FINISHED (success) with tc1 unanswered, stream completes`, toolRun);
await ckToolRun("14m. same, but the run's stream stays OPEN after RUN_FINISHED", toolRun, { keepStreamOpen: true });
await ckToolRun("14n. same events, RUN_FINISHED outcome {type:'success', pendingToolCallIds:['tc1']}", [
  ...toolRun.slice(0, -1),
  ev.runFinished("run-1", { outcome: { type: "success", pendingToolCallIds: ["tc1"] } }),
]);
await ckToolRun("14o. tool registered with followUp:false", toolRun, { followUp: false });
await ckToolRun("14p. server already answered the call in-stream (TOOL_CALL_RESULT present)", [
  ...toolRun.slice(0, -1),
  ev.toolResult("r1", "tc1", '{"tempC":5}'),
  ev.runFinished("run-1"),
]);
await ckToolRun("14q. run ends with RUN_ERROR after the tool call", [...toolRun.slice(0, -1), ev.runError("model failed")]);
await ckToolRun("14r. run ends RUN_FINISHED{cancelled} after the tool call", [...toolRun.slice(0, -1), ev.runFinished("run-1", { outcome: { type: "cancelled" } })]);
await ckToolRun("14s. the tool call arrives over copilotkit.connectAgent() (stream completes) instead of runAgent()", [
  ev.runStarted("run-1"),
  ev.messagesSnapshot([msg.user("u1", "what is the weather in Seoul?")]),
  ...full("tc1", "getWeather", '{"city":"Seoul"}', { parentMessageId: "a1" }),
  ev.runFinished("run-1"),
], { viaConnect: true });
await ckToolRun("14t. run ends RUN_FINISHED{interrupt:[{id:'i1', reason:'tool_call', toolCallId:'tc1'}]} with tc1 unanswered", [
  ...toolRun.slice(0, -1),
  ev.runFinished("run-1", { outcome: { type: "interrupt", interrupts: [{ id: "i1", reason: "tool_call", toolCallId: "tc1" }] } }),
]);
await ckToolRun("14u. run ends RUN_FINISHED{interrupt:[{id:'i1', reason:'approval'}]} (not a tool_call interrupt) with tc1 unanswered", [
  ...toolRun.slice(0, -1),
  ev.runFinished("run-1", { outcome: { type: "interrupt", interrupts: [{ id: "i1", reason: "approval", message: "ok?" }] } }),
]);
