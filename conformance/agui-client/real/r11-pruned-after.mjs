// r11 (q01): /control/prune; a screen that comes back with an id older than what is kept gets a
// join; its messages are right.
import { ThreadAgent, scenario, control, snapshot, until, checker, same, digest, sleep } from "../thread-agent.mjs";

const c = checker("r11 pruned after");
const threadId = await scenario("short");
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "hi" }] });
await a.runAgent();
await until("B's run end", () => b.messages.some((m) => m.content === "Short answer."));
b.stop();
const old = b.lastSeq;
await control("prune");
// B comes back with an older id than it holds: a screen that missed the run.
b.lastSeq = 1;
const before = b.events.length;
b.follow();
await until("B's join", () => b.events.slice(before).some((e) => e.type === "MESSAGES_SNAPSHOT"));
await sleep(50);
b.stop();
c.note(`B had id ${old}; came back with 1 after the prune`);
const again = b.events.slice(before).map((e) => e.type);
c.check("the old id became a join", again[0] === "RUN_STARTED" && again[1] === "MESSAGES_SNAPSHOT", JSON.stringify(again));
const stored = (await snapshot(threadId)).messages;
c.check("B's messages are right", same(digest(b.messages), digest(stored)), JSON.stringify(digest(b.messages)));
c.check("no client error", b.errors.length === 0, JSON.stringify(b.errors));
c.done();
