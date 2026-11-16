// r12 (q15): ask_user(wait=false): the card appears; answering it on A replaces it on B.
import { ThreadAgent, scenario, snapshot, until, checker, same, digest } from "../thread-agent.mjs";

const c = checker("r12 question card");
const threadId = await scenario("card");
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "plan it" }] });
await a.runAgent();
const card = () => b.messages.find((m) => m.role === "activity" && m.activityType === "stonetread.question");
await until("B holds the card", () => card());
c.check("the card is pending, with its question", card().content.status === "pending" && card().content.message === "Which day?", JSON.stringify(card()));
c.check("the card names who asked, with the display name", card().content.requestedBy?.id === "user:1" && card().content.requestedBy?.name === "Minsu", JSON.stringify(card().content.requestedBy));
c.check("the card rides on no RUN_FINISHED", a.pendingInterrupts.length === 0 && b.pendingInterrupts.length === 0);
const id = card().id;
await a.post([{ id: "a1", role: "user", content: "Tue", metadata: { stonetread: { questionId: card().content.questionId } } }]);
await until("B's card answered", () => card()?.content.status === "answered");
c.check("the card was replaced, not added", b.messages.filter((m) => m.role === "activity").length === 1 && card().id === id);
c.check("answeredBy names who answered", card().content.answeredBy?.id === "user:1", JSON.stringify(card().content));
await until("the agent read the answer", () => b.messages.some((m) => m.content === "Tuesday it is."));
const stored = (await snapshot(threadId)).messages;
const held = digest(b.messages);
const want = digest(stored);
const diff = Object.keys({ ...held, ...want }).filter((id) => held[id] !== want[id]).map((id) => `${id}: B ${held[id]} | server ${want[id]}`);
c.check("B holds the server's conversation", diff.length === 0, diff.join(" ; "));
b.stop();
c.done();
