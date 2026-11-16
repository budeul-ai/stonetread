// r14 (D3): the serving engine shuts down gracefully. Inside a run, the stock client sees `CUSTOM
// stonetread.closing` and the stream end without RUN_FINISHED, with no error and the text kept;
// the class reconnects from `lastEventSeq` (another engine serves and takes the run over) and ends
// with the store's conversation. Between runs, the closing run keeps the pending interrupts.
import { ThreadAgent, scenario, control, snapshot, until, checker, same, digest } from "../thread-agent.mjs";

const c = checker("r14 closing on shutdown");

// Inside a run.
{
  const threadId = await scenario("takeover");
  const b = new ThreadAgent({ threadId, user: "user:2" });
  b.follow();
  const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "talk" }] });
  const running = a.runAgent().catch((e) => `thrown: ${e.message}`);
  await until("the first text", () => b.events.some((e) => e.type === "TEXT_MESSAGE_CONTENT"));
  const before = b.events.length;
  await control("shutdown");
  await until("B's closing", () => b.closings.length === 1);
  const at = b.events.findIndex((e, i) => i >= before && e.type === "CUSTOM" && e.name === "stonetread.closing");
  const closing = b.events[at];
  c.check("inside the run: the CUSTOM, reason shutdown, with B's position", closing?.value?.reason === "shutdown" && closing?.value?.lastEventSeq === b.ids.filter((id) => id <= closing.value.lastEventSeq).at(-1), JSON.stringify(closing));
  c.check("no RUN_FINISHED before it", !b.events.slice(before, at).some((e) => e.type === "RUN_FINISHED"), JSON.stringify(b.events.slice(before, at + 1).map((e) => e.type)));
  c.check("the text so far is kept", b.messages.some((m) => m.role === "assistant" && m.content.startsWith("hello")), JSON.stringify(b.messages));
  await until("B holds the taker's answer", () => b.messages.some((m) => m.content === "done after the takeover"));
  const result = await running;
  c.check("A's run request stream ended without an error", result === undefined || !String(result).startsWith("thrown"), String(result));
  c.check("no client error on B", b.errors.length === 0, JSON.stringify(b.errors));
  const stored = (await snapshot(threadId)).messages;
  c.check("B ends with the store's conversation", same(digest(b.messages), digest(stored)), `${JSON.stringify(digest(b.messages))} vs ${JSON.stringify(digest(stored))}`);
  b.stop();
}

// Between runs.
{
  const threadId = await scenario("approval");
  const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "mail kim" }] });
  await a.runAgent();
  const asked = a.pendingInterrupts.map((i) => i.id);
  const b = new ThreadAgent({ threadId, user: "user:2" });
  b.follow();
  await until("B holds the interrupt", () => b.pendingInterrupts.length === 1);
  const before = b.events.length;
  await control("shutdown");
  await until("B's closing", () => b.closings.length === 1);
  const shown = b.events.slice(before).map((e) => e.type);
  c.check("between runs: a closing run", JSON.stringify(shown.slice(0, 3)) === JSON.stringify(["RUN_STARTED", "CUSTOM", "RUN_FINISHED"]), JSON.stringify(shown));
  c.check("the closing run keeps the pending interrupts", same(b.pendingInterrupts.map((i) => i.id), asked), JSON.stringify(b.pendingInterrupts));
  c.check("no client error on B", b.errors.length === 0, JSON.stringify(b.errors));
  b.stop();
}
c.done();
