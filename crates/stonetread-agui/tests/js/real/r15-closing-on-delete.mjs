// r15 (S14): the thread is deleted during a run: the stream says `stonetread.closing` with reason
// `thread_deleted`, the class stops following, and a reconnect is 410.
import { ThreadAgent, BASE, scenario, control, until, checker, sleep } from "../thread-agent.mjs";

const c = checker("r15 closing on delete");
const threadId = await scenario("chat");
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "hi" }] });
const running = a.runAgent().catch((e) => `thrown: ${e.message}`);
await until("the first text", () => b.events.some((e) => e.type === "TEXT_MESSAGE_CONTENT"));
await control(`delete/${threadId}`);
await until("B's closing", () => b.closings.length === 1);
c.check("reason thread_deleted", b.closings[0].reason === "thread_deleted", JSON.stringify(b.closings));
await sleep(200);
c.check("the class stopped following", b.following === null);
const connects = b.closings.length;
await sleep(200);
c.check("and did not connect again", b.closings.length === connects && b.errors.length === 0, JSON.stringify(b.errors));
const again = await fetch(`${BASE}/threads/${threadId}/events?after=${b.lastSeq}`);
c.check("a reconnect is 410", again.status === 410, `${again.status} ${await again.text()}`);
await running;
c.done();
