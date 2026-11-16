// r06 (q10, q16): x waits for an approval; another person's message (a wrapping run) keeps it on
// B; A answers through `resume` with `remember: "thread"`; the server stored the grant; the next
// RUN_FINISHED clears the interrupt.
import { ThreadAgent, scenario, snapshot, grants, until, checker, same, digest } from "../thread-agent.mjs";

const c = checker("r06 approval and resume");
const threadId = await scenario("approval");
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "mail kim" }] });
await a.runAgent();
const asked = a.pendingInterrupts.map((i) => i.id);
c.check("A holds x's approval", asked.length === 1, JSON.stringify(a.pendingInterrupts));
const interrupt = a.pendingInterrupts[0];
c.check("reason approval, with what is approved", interrupt?.reason === "approval" && interrupt?.metadata?.stonetread?.tool === "send_mail", JSON.stringify(interrupt));
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
await until("B holds the interrupt", () => b.pendingInterrupts.length === 1);
const before = b.events.length;
await b.post([{ id: "u2", role: "user", content: "by the way" }]);
await until("B's wrapping run ends", () => b.events.slice(before).some((e) => e.type === "RUN_FINISHED"));
c.check("the wrapping run keeps x's interrupt on B", same(b.pendingInterrupts.map((i) => i.id), asked), JSON.stringify(b.pendingInterrupts));
let thrown = null;
await a
  .runAgent({ resume: [{ interruptId: asked[0], status: "resolved", payload: { approved: true, remember: "thread" } }] })
  .catch((e) => (thrown = e.message));
c.check("the answer's stream is accepted", thrown === null, thrown);
const stored = await grants(threadId);
c.check("the server stored a grant for this thread", stored.length === 1 && stored[0].key === "mail.send" && stored[0].thread === threadId, JSON.stringify(stored));
c.check("A's pending interrupts are cleared", a.pendingInterrupts.length === 0, JSON.stringify(a.pendingInterrupts));
await until("B's interrupts are cleared", () => b.pendingInterrupts.length === 0);
c.check("x said it sent", a.messages.some((m) => m.role === "assistant" && m.content === "Sent."), JSON.stringify(a.messages.map((m) => m.content)));
// decisions.md 12: the result is the tool's own output; who let it through is in its metadata.
const result = a.messages.find((m) => m.role === "tool");
c.check("A's tool message is the tool's own output", result?.content === "sent to kim", JSON.stringify(result));
c.check("it says it ran by an approval, and who approved", result?.metadata?.stonetread?.allowedBy === "approval" && result?.metadata?.stonetread?.approvedBy?.id === a.user, JSON.stringify(result?.metadata));
const storedResult = (await snapshot(threadId)).messages.find((m) => m.role === "tool");
c.check("the snapshot's tool message says the same", storedResult?.metadata?.stonetread?.allowedBy === "approval" && storedResult?.metadata?.stonetread?.approvedBy?.id === a.user, JSON.stringify(storedResult?.metadata));
await until("B holds the answer", () => b.messages.some((m) => m.content === "Sent."));
const conversation = digest((await snapshot(threadId)).messages);
c.check("B holds the server's conversation", same(digest(b.messages), conversation), JSON.stringify(digest(b.messages)));
b.stop();
c.done();
