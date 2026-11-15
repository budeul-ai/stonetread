// Q11. Rewinding a half-written answer.
import { drive, ev, msg, report, header } from "./harness.mjs";

header("Q11", "Rewinding a half-written answer");
const held = [msg.user("u1", "question")];

for (const kind of ["connect", "run"]) {
  const events = [
    ev.runStarted(),
    ev.textStart("m2"),
    ev.textContent("m2", "A half-written ans"),
    ev.textEnd("m2"),
    ev.messagesSnapshot([msg.user("u1", "question")]),
    ev.textStart("m3"),
    ev.textContent("m3", "The real answer."),
    ev.textEnd("m3"),
    ev.runFinished(),
  ];
  report(`11a (${kind}Agent). START(m2) CONTENT END, SNAPSHOT omitting m2, START(m3) CONTENT END, RUN_FINISHED`, await drive(kind, events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages", "trace", "result", "console"],
  });
}

// 11b. Rewind without closing m2 first (snapshot while m2 is open), then m3; m2 never ended.
{
  const events = [
    ev.runStarted(),
    ev.textStart("m2"),
    ev.textContent("m2", "A half-written ans"),
    ev.messagesSnapshot([msg.user("u1", "question")]),
    ev.textStart("m3"),
    ev.textContent("m3", "The real answer."),
    ev.textEnd("m3"),
    ev.runFinished(),
  ];
  report("11b. same, but m2 is never ended", await drive("connect", events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages", "console"],
  });
}

// 11c. Rewind while m2 is open; END(m2) sent AFTER the snapshot.
{
  const events = [
    ev.runStarted(),
    ev.textStart("m2"),
    ev.textContent("m2", "A half-written ans"),
    ev.messagesSnapshot([msg.user("u1", "question")]),
    ev.textEnd("m2"),
    ev.textStart("m3"),
    ev.textContent("m3", "The real answer."),
    ev.textEnd("m3"),
    ev.runFinished(),
  ];
  report("11c. snapshot while m2 is open, END(m2) after the snapshot, then m3", await drive("connect", events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages", "counts", "console"],
  });
}

// 11d. Rewind and REUSE the same id: m2 removed by snapshot, then START(m2) again with new text.
{
  const events = [
    ev.runStarted(),
    ev.textStart("m2"),
    ev.textContent("m2", "A half-written ans"),
    ev.textEnd("m2"),
    ev.messagesSnapshot([msg.user("u1", "question")]),
    ev.textStart("m2"),
    ev.textContent("m2", "The real answer."),
    ev.textEnd("m2"),
    ev.runFinished(),
  ];
  report("11d. rewind then reuse the id m2 for the rewritten answer", await drive("connect", events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}

// 11e. Rewind by restating m2 as empty in a snapshot instead of omitting it.
{
  const events = [
    ev.runStarted(),
    ev.textStart("m2"),
    ev.textContent("m2", "A half-written ans"),
    ev.messagesSnapshot([msg.user("u1", "question"), msg.assistant("m2", "")]),
    ev.textContent("m2", "The real answer."),
    ev.textEnd("m2"),
    ev.runFinished(),
  ];
  report("11e. m2 stays open; snapshot restates m2 with content ''; CONTENT continues on m2", await drive("connect", events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}

// 11f. Rewind a tool call + its result.
{
  const events = [
    ev.runStarted(),
    ev.toolStart("tc1", "search", { parentMessageId: "a1" }),
    ev.toolArgs("tc1", "{}"),
    ev.toolEnd("tc1"),
    ev.toolResult("r1", "tc1", "stale"),
    ev.messagesSnapshot([msg.user("u1", "question")]),
    ev.textStart("m3"),
    ev.textContent("m3", "answer without the tool"),
    ev.textEnd("m3"),
    ev.runFinished(),
  ];
  const r = await drive("connect", events, { initialMessages: held });
  report("11f. rewind a completed tool call and its result with a snapshot", r, { sequence: events, show: ["thrown", "messages", "trace"] });
}

// 11g. Rewind of a reasoning message (snapshot without reasoning does not remove it).
{
  const events = [
    ev.runStarted(),
    ev.reasoningStart("rs1"),
    ev.reasoningMessageStart("rs1"),
    ev.reasoningMessageContent("rs1", "let me think"),
    ev.reasoningMessageEnd("rs1"),
    ev.reasoningEnd("rs1"),
    ev.activitySnapshot("act1", "progress", { pct: 50 }),
    ev.textStart("m2"),
    ev.textContent("m2", "half"),
    ev.textEnd("m2"),
    ev.messagesSnapshot([msg.user("u1", "question")]),
    ev.runFinished(),
  ];
  report("11g. snapshot [u1] after reasoning rs1, activity act1 and text m2 were streamed", await drive("connect", events, { initialMessages: held }), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}
