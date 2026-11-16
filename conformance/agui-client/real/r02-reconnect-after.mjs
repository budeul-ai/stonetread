// r02 (q01, q02): B disconnects after a TEXT_MESSAGE_CONTENT and reconnects with its last id: the
// text is exact.
import { ThreadAgent, scenario, release, snapshot, until, sleep, checker } from "../thread-agent.mjs";

const c = checker("r02 reconnect after");
const threadId = await scenario("chat");
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "hi" }] });
const running = a.runAgent();
await until("A's first text", () => a.events.some((e) => e.type === "TEXT_MESSAGE_CONTENT"));
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
await until("B's text", () => b.events.some((e) => e.type === "TEXT_MESSAGE_CONTENT"));
b.stop();
const cut = b.lastSeq;
await sleep(50);
await release(threadId);
await running;
c.note(`B left at id ${cut}`);
b.follow();
await until("B's run end", () => b.events.some((e) => e.type === "RUN_FINISHED"));
b.stop();
const stored = (await snapshot(threadId)).messages.find((m) => m.role === "assistant").content;
const held = b.messages.find((m) => m.role === "assistant")?.content;
c.check("B's text is exact", held === stored, `${JSON.stringify(held)} vs ${JSON.stringify(stored)}`);
// The reconnect's catch-up ends with an `id:` of B's position (a11), then the stored events
// from position + 1 on, each once.
const after = b.ids.slice(b.ids.indexOf(cut) + 1);
c.check("the reconnect's catch-up names B's position", after[0] === cut, JSON.stringify(b.ids));
c.check("then every event after it, once, in order", after.slice(1).every((id, i) => id === cut + 1 + i), JSON.stringify(b.ids));
c.done();
