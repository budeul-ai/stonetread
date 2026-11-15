// Q3. MESSAGES_SNAPSHOT: replace or merge, where it is accepted, what it drops.
import { drive, ev, msg, report, header } from "./harness.mjs";

header("Q3", "MESSAGES_SNAPSHOT");

const activity = (id, type = "progress") => ({
  id,
  role: "activity",
  activityType: type,
  content: { pct: 10 },
});
const reasoning = (id) => ({ id, role: "reasoning", content: "thinking..." });

// 3a. Replace or merge: client holds [u1, a1, u2-local]; snapshot is [u1, a1'(edited), a3].
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([
      msg.user("u1", "hi"),
      msg.assistant("a1", "EDITED by snapshot"),
      msg.assistant("a3", "new in snapshot"),
    ]),
    ev.runFinished(),
  ];
  const r = await drive("connect", events, {
    initialMessages: [
      msg.user("u1", "hi"),
      msg.assistant("a1", "original"),
      msg.user("u2-local", "typed locally, server has not seen it"),
    ],
  });
  report("3a. held [u1, a1, u2-local]; snapshot [u1, a1(edited), a3]", r, {
    sequence: events,
    show: ["thrown", "messages", "counts", "result"],
  });
}

// 3b. Order: held [a, b, c]; snapshot [c, x, a].
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([msg.user("c", "C2"), msg.user("x", "X"), msg.user("a", "A2")]),
    ev.runFinished(),
  ];
  const r = await drive("connect", events, {
    initialMessages: [msg.user("a", "A"), msg.user("b", "B"), msg.user("c", "C")],
  });
  report("3b. ordering: held [a,b,c]; snapshot [c,x,a]", r, { sequence: events, show: ["thrown", "messages"] });
}

// 3c. Accepted between messages mid-run.
{
  const events = [
    ev.runStarted(),
    ev.textStart("m1"),
    ev.textContent("m1", "one"),
    ev.textEnd("m1"),
    ev.messagesSnapshot([msg.user("u1", "hi"), msg.assistant("m1", "one (from snapshot)")]),
    ev.textStart("m2"),
    ev.textContent("m2", "two"),
    ev.textEnd("m2"),
    ev.runFinished(),
  ];
  report("3c. snapshot between two messages mid-run", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages"],
  });
}

// 3d. While a text message is open, snapshot omits it.
{
  const events = [
    ev.runStarted(),
    ev.textStart("m1"),
    ev.textContent("m1", "par"),
    ev.messagesSnapshot([msg.user("u1", "hi")]),
    ev.textContent("m1", "tial"),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("3d. snapshot while m1 is open, snapshot OMITS m1; then more CONTENT(m1), END", await drive("connect", events, { initialMessages: [msg.user("u1", "hi")] }), {
    sequence: events,
    show: ["thrown", "messages", "counts", "console"],
  });
}

// 3e. While a text message is open, snapshot includes it (with the text so far).
{
  const events = [
    ev.runStarted(),
    ev.textStart("m1"),
    ev.textContent("m1", "par"),
    ev.messagesSnapshot([msg.user("u1", "hi"), msg.assistant("m1", "par")]),
    ev.textContent("m1", "tial"),
    ev.textEnd("m1"),
    ev.runFinished(),
  ];
  report("3e. snapshot while m1 is open, snapshot INCLUDES m1='par'; then CONTENT('tial'), END", await drive("connect", events, { initialMessages: [msg.user("u1", "hi")] }), {
    sequence: events,
    show: ["thrown", "messages", "counts", "console"],
  });
}

// 3f. Omitted: a locally added user message.
{
  const events = [ev.runStarted(), ev.messagesSnapshot([msg.user("u1", "hi")]), ev.runFinished()];
  const r = await drive("connect", events, {
    initialMessages: [msg.user("u1", "hi")],
    beforeCall: (agent) => agent.addMessage(msg.user("local-1", "added with addMessage()")),
  });
  report("3f. agent.addMessage(local user message) then snapshot [u1]", r, { sequence: events, show: ["thrown", "messages"] });
}

// 3g. Omitted: partial assistant message left by an earlier broken stream.
{
  const events = [ev.runStarted(), ev.messagesSnapshot([msg.user("u1", "hi")]), ev.runFinished()];
  const r = await drive("connect", events, {
    initialMessages: [msg.user("u1", "hi"), msg.assistant("partial", "half an ans")],
  });
  report("3g. held partial assistant message; snapshot [u1]", r, { sequence: events, show: ["thrown", "messages"] });
}

// 3h. Omitted: activity and reasoning messages, snapshot carries neither kind.
{
  const events = [ev.runStarted(), ev.messagesSnapshot([msg.user("u1", "hi"), msg.assistant("a1", "ans")]), ev.runFinished()];
  const r = await drive("connect", events, {
    initialMessages: [msg.user("u1", "hi"), reasoning("rs1"), activity("act1"), msg.assistant("a1", "ans")],
  });
  report("3h. held [u1, reasoning rs1, activity act1, a1]; snapshot [u1, a1] (no activity, no reasoning)", r, {
    sequence: events,
    show: ["thrown", "messages"],
  });
}

// 3i. Snapshot carries one activity -> other activities dropped; reasoning untouched.
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([msg.user("u1", "hi"), activity("act2"), msg.assistant("a1", "ans")]),
    ev.runFinished(),
  ];
  const r = await drive("connect", events, {
    initialMessages: [msg.user("u1", "hi"), reasoning("rs1"), activity("act1"), msg.assistant("a1", "ans")],
  });
  report("3i. same holdings; snapshot [u1, activity act2, a1] (carries an activity)", r, { sequence: events, show: ["thrown", "messages"] });
}

// 3j. Snapshot carries one reasoning -> other reasoning dropped; activity untouched.
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([msg.user("u1", "hi"), reasoning("rs2"), msg.assistant("a1", "ans")]),
    ev.runFinished(),
  ];
  const r = await drive("connect", events, {
    initialMessages: [msg.user("u1", "hi"), reasoning("rs1"), activity("act1"), msg.assistant("a1", "ans")],
  });
  report("3j. same holdings; snapshot [u1, reasoning rs2, a1] (carries a reasoning message)", r, { sequence: events, show: ["thrown", "messages"] });
}

// 3k. Declared authority via metadata["@ag-ui/client"].authoritativeActivityTypes.
for (const [label, types] of [["null (all types)", null], ['["progress"]', ["progress"]], ["[] (none)", []]]) {
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([msg.user("u1", "hi")], { metadata: { "@ag-ui/client": { authoritativeActivityTypes: types } } }),
    ev.runFinished(),
  ];
  const r = await drive("connect", events, {
    initialMessages: [msg.user("u1", "hi"), activity("act-progress", "progress"), activity("act-other", "other")],
  });
  report(`3k. held activities [progress, other]; snapshot [u1] with metadata authoritativeActivityTypes = ${label}`, r, {
    show: ["thrown", "messages", "console"],
  });
}

// 3l. Empty snapshot.
{
  const events = [ev.runStarted(), ev.messagesSnapshot([]), ev.runFinished()];
  const r = await drive("connect", events, {
    initialMessages: [msg.user("u1", "hi"), reasoning("rs1"), activity("act1"), msg.assistant("a1", "ans")],
  });
  report("3l. empty snapshot []", r, { sequence: events, show: ["thrown", "messages"] });
}

// 3m. Snapshot while a tool call is open, omitting the assistant message that holds it.
{
  const events = [
    ev.runStarted(),
    ev.toolStart("tc1", "search", { parentMessageId: "a1" }),
    ev.toolArgs("tc1", '{"q":'),
    ev.messagesSnapshot([msg.user("u1", "hi")]),
    ev.toolArgs("tc1", '"x"}'),
    ev.toolEnd("tc1"),
    ev.runFinished(),
  ];
  report("3m. snapshot while tool call tc1 is open, omitting its assistant message", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "counts", "console"],
  });
}

// 3n. Snapshot with a malformed message (unknown role) -> ?
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([msg.user("u1", "hi"), { id: "z1", role: "narrator", content: "?" }]),
    ev.runFinished(),
  ];
  report("3n. snapshot containing a message with an unknown role", await drive("connect", events), {
    sequence: events,
    show: ["thrown", "messages", "console"],
  });
}

// 3o. Snapshot with extra unknown fields on a message (e.g. author, createdAt).
{
  const events = [
    ev.runStarted(),
    ev.messagesSnapshot([
      { id: "u1", role: "user", content: "hi", author: "user:42", createdAt: 123, metadata: { author: "user:42" }, name: "Kim" },
    ]),
    ev.runFinished(),
  ];
  report("3o. snapshot message with unknown top-level fields (author, createdAt) plus metadata and name", await drive("connect", events), {
    show: ["thrown", "messages", "console"],
  });
}

// 3p. Is a matching id replaced wholesale, or field-merged?
{
  const events = [ev.runStarted(), ev.messagesSnapshot([msg.assistant("a1", "new text")]), ev.runFinished()];
  const r = await drive("connect", events, {
    initialMessages: [
      { id: "a1", role: "assistant", content: "old text", name: "bot", metadata: { author: "instance:1" }, toolCalls: [{ id: "tc1", type: "function", function: { name: "t", arguments: "{}" } }] },
    ],
  });
  report("3p. held a1 has name, metadata and toolCalls; snapshot's a1 has only content", r, { sequence: events, show: ["thrown", "messages"] });
}
// 3q. Two snapshots in one run; snapshot repeated identically (idempotent?).
{
  const snap = ev.messagesSnapshot([msg.user("u1", "hi"), msg.assistant("a1", "x")]);
  const events = [ev.runStarted(), snap, snap, ev.runFinished()];
  const r = await drive("connect", events);
  report("3q. the same snapshot applied twice", r, { sequence: events, show: ["thrown", "messages", "counts"] });
}
