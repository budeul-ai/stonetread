// r04: A sends a message that starts no run; B sees it once; A's is not doubled.
import { ThreadAgent, scenario, snapshot, until, checker, same, digest } from "../thread-agent.mjs";

const c = checker("r04 message without a run");
const threadId = await scenario("quiet");
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
await until("B has joined", () => b.events.some((e) => e.type === "RUN_FINISHED"));
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "just a note" }] });
let thrown = null;
await a.runAgent().catch((e) => (thrown = e.message));
c.check("A's stream is accepted (a wrapping run with input)", thrown === null, thrown);
await until("B holds u1", () => b.messages.some((m) => m.id === "u1"));
// B was connected before: it got the wrapping run itself (A's stream began after it, at a join).
const started = b.events.find((e) => e.type === "RUN_STARTED" && e.runId.startsWith("news "));
c.check("B got a wrapping run whose input has empty tools and context", same(started?.input?.tools, []) && same(started?.input?.context, []), JSON.stringify(started?.input));
c.check("B's client accepted it", b.errors.length === 0, JSON.stringify(b.errors));
c.check("A holds u1 once", a.messages.filter((m) => m.id === "u1").length === 1, JSON.stringify(a.messages));
c.check("B holds u1 once", b.messages.filter((m) => m.id === "u1").length === 1);
c.check("B holds the server's conversation", same(digest(b.messages), digest((await snapshot(threadId)).messages)));
b.stop();
c.done();
