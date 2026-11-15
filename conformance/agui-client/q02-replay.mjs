// Q2. Replaying events for messages the agent already holds.
import { drive, ev, msg, report, header } from "./harness.mjs";

header("Q2", "Replay onto existing messages");

const held = [msg.user("u1", "hi"), msg.assistant("m1", "Hello world")];

for (const kind of ["connect", "run"]) {
  const events = [
    ev.runStarted(),
    ev.textStart("m1"),
    ev.textContent("m1", "Hello world"),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report(`2a (${kind}Agent). agent holds complete m1='Hello world'; stream replays START(m1), CONTENT('Hello world'), END`, await drive(kind, events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages", "counts", "result", "console"],
  });
}

// 2b. Replay with START+END only (no content) is harmless?
{
  const events = [ev.runStarted(), ev.textStart("m1"), ev.textEnd("m1"), ev.runFinished()];
  report("2b. agent holds m1; stream replays START(m1), END(m1) with no content", await drive("connect", events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages", "counts"],
  });
}

// 2c. Replay preceded by a MESSAGES_SNAPSHOT that resets m1 to "" (does that make replay exact?).
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([msg.user("u1", "hi"), msg.assistant("m1", "")]),
    ev.textStart("m1"),
    ev.textContent("m1", "Hello world"),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("2c. agent holds m1; snapshot restates m1 with content '' and then the stream replays it in full", await drive("connect", events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}

// 2d. Tool call + result already held; replay both.
const heldTool = [
  msg.user("u1", "search cats"),
  msg.assistantToolCall("a1", "tc1", "search", '{"q":"cats"}'),
  msg.tool("r1", "tc1", "3 results"),
  msg.assistant("a2", "Found 3."),
];
for (const kind of ["connect", "run"]) {
  const events = [
    ev.runStarted(),
    ev.toolStart("tc1", "search", { parentMessageId: "a1" }),
    ev.toolArgs("tc1", '{"q":"cats"}'),
    ev.toolEnd("tc1"),
    ev.toolResult("r1", "tc1", "3 results"),
    ev.runFinished(),
  ];
  report(`2d (${kind}Agent). agent holds assistant a1{toolCalls:[tc1]} and tool message r1; stream replays START/ARGS/END/RESULT`, await drive(kind, events, { initialMessages: heldTool }), {
    sequence: events,
    show: ["thrown", "messages", "counts", "result", "console"],
  });
}

// 2e. Replay of only the tool START/END (no args) and no result.
{
  const events = [
    ev.runStarted(),
    ev.toolStart("tc1", "search", { parentMessageId: "a1" }),
    ev.toolEnd("tc1"),
    ev.runFinished(),
  ];
  report("2e. agent holds tc1; replay TOOL_CALL_START, TOOL_CALL_END only", await drive("connect", events, { initialMessages: heldTool }), {
    sequence: events,
    show: ["thrown", "messages", "counts"],
  });
}

// 2f. Replay of only the result.
{
  const events = [ev.runStarted(), ev.toolResult("r1", "tc1", "3 results"), ev.runFinished()];
  report("2f. agent holds tool message r1; replay TOOL_CALL_RESULT(r1) only", await drive("connect", events, { initialMessages: heldTool }), {
    sequence: events,
    show: ["thrown", "messages", "counts"],
  });
}

// 2g. Same replay but with a different toolCallName on the held id.
{
  const events = [
    ev.runStarted(),
    ev.toolStart("tc1", "lookup", { parentMessageId: "a1" }),
    ev.toolEnd("tc1"),
    ev.runFinished(),
  ];
  report("2g. replay TOOL_CALL_START(tc1) under a different name", await drive("connect", events, { initialMessages: heldTool }), {
    sequence: events,
    show: ["thrown", "messages", "console"],
  });
}
