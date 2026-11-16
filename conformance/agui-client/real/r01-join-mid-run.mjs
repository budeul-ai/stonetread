// r01 (q01, q03): B connects with no position while A's run streams; after the run, B holds the
// server's conversation, and no text is doubled.
import { ThreadAgent, scenario, release, snapshot, until, digest, checker, same } from "../thread-agent.mjs";

const c = checker("r01 join mid-run");
const threadId = await scenario("chat");
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "hi" }] });
const running = a.runAgent();
await until("A's first text", () => a.events.some((e) => e.type === "TEXT_MESSAGE_CONTENT"));
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
await until("B's catch-up", () => b.events.some((e) => e.type === "MESSAGES_SNAPSHOT"));
c.check("B's first event is RUN_STARTED", b.events[0]?.type === "RUN_STARTED", b.events[0]?.type);
await release(threadId);
await running;
await until("B's run end", () => b.events.some((e) => e.type === "RUN_FINISHED"));
const stored = (await snapshot(threadId)).messages;
c.check("B holds the server's conversation", same(digest(b.messages), digest(stored)), JSON.stringify(digest(b.messages)));
c.check("A holds the server's conversation", same(digest(a.messages), digest(stored)), JSON.stringify(digest(a.messages)));
const answer = stored.find((m) => m.role === "assistant").content;
c.check("no doubled text on B", b.messages.find((m) => m.role === "assistant")?.content === answer, answer);
b.stop();
c.done();
