// Q1. Joining a run in progress through connectAgent().
import { drive, ev, msg, report, header, seq } from "./harness.mjs";

header("Q1", "Joining a run in progress (connectAgent)");

const history = [msg.user("u1", "hi"), msg.assistant("a0", "earlier answer")];

// 1a. First event is mid-run.
{
  const events = [ev.textContent("m1", "lo wor"), ev.textEnd("m1"), ev.runFinished()];
  report("1a. stream starts with TEXT_MESSAGE_CONTENT", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "counts", "isRunningAfter", "console"],
  });
}

// 1b. RUN_STARTED, then content with no START.
{
  const events = [ev.runStarted(), ev.textContent("m1", "lo wor"), ev.textEnd("m1"), ev.runFinished()];
  report("1b. RUN_STARTED then TEXT_MESSAGE_CONTENT without a START", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "counts", "console"],
  });
}

// 1c. The full prelude from the task.
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot(history),
    ev.textStart("m1", { role: "assistant" }),
    ev.textContent("m1", "Hel"), // text so far, in one delta
    ev.textContent("m1", "lo wor"),
    ev.textContent("m1", "ld"),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("1c. RUN_STARTED, MESSAGES_SNAPSHOT, START(m1), CONTENT(so far), deltas, END, RUN_FINISHED", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "counts", "result", "console"],
  });
}

// 1d. Smaller: no snapshot at all, agent starts empty.
{
  const events = [
    ev.runStarted(),
    ev.textStart("m1"),
    ev.textContent("m1", "Hel"),
    ev.textContent("m1", "lo"),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("1d. RUN_STARTED, START(m1), CONTENT(so far), delta, END, RUN_FINISHED (no snapshot; history is lost)", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "counts"],
  });
}

// 1e. Snapshot that already contains the partial message, then START for the same id.
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([...history, msg.assistant("m1", "Hel")]),
    ev.textStart("m1"),
    ev.textContent("m1", "lo"),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("1e. snapshot already carries partial m1 ('Hel'), then START(m1), CONTENT('lo'), END", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "counts"],
  });
}

// 1f. Snapshot carries partial m1, and the client then gets content with no START.
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([...history, msg.assistant("m1", "Hel")]),
    ev.textContent("m1", "lo"),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("1f. snapshot carries partial m1, then CONTENT(m1) without START", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "counts"],
  });
}

// 1g. Joining mid tool call: snapshot + re-open the tool call with args so far.
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot(history),
    ev.toolStart("tc1", "search", { parentMessageId: "m1" }),
    ev.toolArgs("tc1", '{"q":"ca'), // args so far
    ev.toolArgs("tc1", 'ts"}'),
    ev.toolEnd("tc1"),
    ev.toolResult("r1", "tc1", "3 results"),
    ev.runFinished(),
  ];
  report("1g. joining mid tool call: RUN_STARTED, SNAPSHOT, TOOL_CALL_START, ARGS(so far), ARGS, END, RESULT, RUN_FINISHED", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "counts"],
  });
}

// 1h. Client already holds history (initialMessages) and joins with RUN_STARTED + START only.
{
  const events = [
    ev.runStarted(),
    ev.textStart("m1"),
    ev.textContent("m1", "Hello"),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("1h. client already holds [u1,a0]; RUN_STARTED, START(m1), CONTENT, END, RUN_FINISHED", await drive("connect", events, { initialMessages: history }), {
    sequence: events,
    show: ["thrown", "messages", "result"],
  });
}

// 1i. Stream ends (completes) while the run is still open: no RUN_FINISHED.
{
  const events = [ev.runStarted(), ev.textStart("m1"), ev.textContent("m1", "Hel")];
  report("1i. stream completes mid-message (no END, no RUN_FINISHED)", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "counts", "isRunningAfter", "console"],
  });
}

// ---- re-joining: the client already holds a partial m1 from an earlier, detached stream ----
const heldPartial = [...history, msg.assistant("m1", "Hel")];

// 1j. No snapshot; server re-sends START(m1) + the whole text so far.
{
  const events = [ev.runStarted(), ev.textStart("m1"), ev.textContent("m1", "Hello wor"), ev.textContent("m1", "ld"), ev.textEnd("m1"), ev.runFinished()];
  report("1j. client holds partial m1='Hel'; RUN_STARTED, START(m1), CONTENT(whole text so far 'Hello wor'), 'ld', END — NO snapshot", await drive("connect", events, { initialMessages: heldPartial }), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}
// 1k. Snapshot that omits the open message, then START + whole text so far.
{
  const events = [ev.runStarted(), ev.messagesSnapshot(history), ev.textStart("m1"), ev.textContent("m1", "Hello wor"), ev.textContent("m1", "ld"), ev.textEnd("m1"), ev.runFinished()];
  report("1k. same holdings; snapshot [u1,a0] (omits open m1), START(m1), CONTENT('Hello wor'), 'ld', END", await drive("connect", events, { initialMessages: heldPartial }), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}
// 1l. Snapshot that restates the open message with the text so far, then START + only new deltas.
{
  const events = [ev.runStarted(), ev.messagesSnapshot([...history, msg.assistant("m1", "Hello wor")]), ev.textStart("m1"), ev.textContent("m1", "ld"), ev.textEnd("m1"), ev.runFinished()];
  report("1l. same holdings; snapshot [u1,a0,m1='Hello wor'], START(m1), CONTENT('ld'), END", await drive("connect", events, { initialMessages: heldPartial }), {
    sequence: events,
    show: ["thrown", "messages", "counts"],
  });
}
// 1m. Fresh client: snapshot holds LATER messages the client lacks and the client holds earlier ones -> order.
{
  const events = [ev.runStarted(), ev.messagesSnapshot([msg.user("u0", "older, client never had it"), ...history]), ev.runFinished()];
  report("1m. client holds [u1,a0]; snapshot [u0,u1,a0] (an OLDER message the client lacks)", await drive("connect", events, { initialMessages: history }), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}

// ---- other things that can be open at the moment of joining ----
// 1n. History delivered by the RUN_STARTED input echo instead of a snapshot (3 events before live deltas).
{
  const events = [
    ev.runStarted("run-1", { input: { threadId: "thread-1", runId: "run-1", messages: history } }),
    ev.textStart("m1"),
    ev.textContent("m1", "Hel"),
    ev.textContent("m1", "lo"),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("1n. fresh client; RUN_STARTED{input.messages:[u1,a0]}, START(m1), CONTENT(so far), delta, END, RUN_FINISHED", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}
// 1o. Tool call already closed before the join, result still to come.
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([...history, msg.assistantToolCall("a1", "tc1", "search", '{"q":"cats"}')]),
    ev.toolResult("r1", "tc1", "3 results"),
    ev.textStart("a2"),
    ev.textContent("a2", "Found 3."),
    ev.textEnd("a2"),
    ev.runFinished(),
  ];
  report("1o. snapshot carries a1{toolCalls:[tc1]} (call complete, no result yet); then TOOL_CALL_RESULT, text, RUN_FINISHED", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "trace"],
  });
}
// 1p. Tool call still streaming args at the join: snapshot carries the args so far, START re-opens it.
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([...history, msg.assistantToolCall("a1", "tc1", "search", '{"q":"ca')]),
    ev.toolStart("tc1", "search", { parentMessageId: "a1" }),
    ev.toolArgs("tc1", 'ts"}'),
    ev.toolEnd("tc1"),
    ev.runFinished(),
  ];
  report("1p. snapshot carries tc1 with args so far; TOOL_CALL_START(tc1) again, remaining ARGS, END", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}
// 1q. TOOL_CALL_ARGS / STEP_FINISHED / REASONING content for things opened before the join, without re-opening.
for (const [label, tail] of Object.entries({
  "TOOL_CALL_ARGS for a call opened before the join": [ev.toolArgs("tc1", "x")],
  "TOOL_CALL_END for a call opened before the join": [ev.toolEnd("tc1")],
  "STEP_FINISHED for a step opened before the join": [{ type: "STEP_FINISHED", stepName: "plan" }],
  "REASONING_MESSAGE_CONTENT for reasoning opened before the join": [ev.reasoningMessageContent("rs1", "x")],
  "REASONING_END for a span opened before the join": [ev.reasoningEnd("rs1")],
  "ACTIVITY_DELTA for an activity the client does not hold": [{ type: "ACTIVITY_DELTA", messageId: "act1", activityType: "progress", patch: [{ op: "replace", path: "/pct", value: 9 }] }],
  "STATE_DELTA against state the client does not hold": [ev.stateDelta([{ op: "replace", path: "/n", value: 9 }])],
})) {
  const r = await drive("connect", [ev.runStarted(), ev.messagesSnapshot([...history, msg.assistantToolCall("a1", "tc1", "search", "")]), ...tail, ev.runFinished()]);
  console.log(`\n### 1q. after RUN_STARTED + SNAPSHOT: ${label}\n  ${r.thrown ? "REJECTED: " + r.thrown.message : "accepted"}${r.console.length ? "\n  console: " + r.console.join(" | ").replace(/\s+/g, " ").slice(0, 300) : ""}`);
}
