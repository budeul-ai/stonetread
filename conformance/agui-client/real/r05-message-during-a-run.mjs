// r05 (q15, q07): A posts to /messages during a run; B and A get it once; the run takes it.
import { ThreadAgent, scenario, release, snapshot, until, checker, same, digest } from "../thread-agent.mjs";

const c = checker("r05 message during a run");
const threadId = await scenario("busy");
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "start" }] });
const running = a.runAgent();
await until("A's first text", () => a.events.some((e) => e.type === "TEXT_MESSAGE_CONTENT"));
// Not addMessage(): the open stream brings u2 back to A too (item 7), once.
await a.post([{ id: "u2", role: "user", content: "and one more thing" }]);
await until("B gets u2", () => b.messages.some((m) => m.id === "u2"));
const news = b.events.filter((e) => e.type === "CUSTOM" && e.name === "stonetread.message");
c.check("u2 came as CUSTOM stonetread.message inside the run", news.length === 1 && news[0].value.id === "u2", JSON.stringify(news));
await release(threadId);
let thrown = null;
await running.catch((e) => (thrown = e.message));
c.check("A's stream is accepted", thrown === null, thrown);
await until("B sees both answers", () => b.messages.filter((m) => m.role === "assistant").length === 2);
c.check("A holds u2 once", a.messages.filter((m) => m.id === "u2").length === 1);
c.check("B holds u2 once", b.messages.filter((m) => m.id === "u2").length === 1);
const said = a.messages.filter((m) => m.role === "assistant").map((m) => m.content);
c.check("the agent answered u2 too", said.includes("Got your second message."), JSON.stringify(said));
const stored = digest((await snapshot(threadId)).messages);
c.check("A holds the server's conversation", same(digest(a.messages), stored), JSON.stringify(digest(a.messages)));
c.check("B holds the server's conversation", same(digest(b.messages), stored));
b.stop();
c.done();
