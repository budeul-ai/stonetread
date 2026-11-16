// r08 (q11): /control/takeover in the middle of the text: B shows the cut message (incomplete)
// and the new one.
import { ThreadAgent, scenario, control, snapshot, until, checker, same, digest } from "../thread-agent.mjs";

const c = checker("r08 takeover");
const threadId = await scenario("takeover");
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "talk" }] });
const running = a.runAgent();
await until("the first text", () => b.events.some((e) => e.type === "TEXT_MESSAGE_CONTENT"));
await control(`takeover/${threadId}`);
await until("B sees the new message", () => b.messages.some((m) => m.content === "done after the takeover"));
let thrown = null;
await running.catch((e) => (thrown = e.message));
c.check("A's stream is accepted", thrown === null, thrown);
const runs = b.events.filter((e) => e.type === "RUN_STARTED" && !e.runId.startsWith("news ") && !e.runId.startsWith("catch-up "));
c.check("one RUN_STARTED for the run", runs.length === 1, JSON.stringify(b.events.map((e) => e.type)));
const cut = b.messages.find((m) => m.role === "assistant" && m.content !== "done after the takeover");
c.check("B shows the cut message", cut?.content?.startsWith("hello"), JSON.stringify(cut));
c.check("the cut message is incomplete on B", cut?.metadata?.stonetread?.incomplete === true, JSON.stringify(cut?.metadata));
c.check("B's stream had no error", b.errors.length === 0, JSON.stringify(b.errors));
const stored = (await snapshot(threadId)).messages;
c.check("B holds the server's conversation", same(digest(b.messages), digest(stored)), `${JSON.stringify(digest(b.messages))} vs ${JSON.stringify(digest(stored))}`);
b.stop();
c.done();
