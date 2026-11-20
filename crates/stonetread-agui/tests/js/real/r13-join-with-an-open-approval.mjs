// r13 (review J9): x waits for an approval while y runs; B joins and holds x's interrupt at once.
import { ThreadAgent, scenario, release, until, checker } from "../thread-agent.mjs";

const c = checker("r13 join with an open approval");
const threadId = await scenario("open-approval");
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "mail kim" }] });
await a.runAgent();
const asked = a.pendingInterrupts.map((i) => i.id);
c.check("x waits for an approval", asked.length === 1, JSON.stringify(a.pendingInterrupts));
const other = new ThreadAgent({ threadId, user: "user:2", initialMessages: [{ id: "u2", role: "user", content: "y, please" }] });
const running = other.runAgent();
await until("y streams", () => other.events.some((e) => e.type === "TEXT_MESSAGE_CONTENT"));
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
await until("B's prelude", () => b.events.some((e) => e.type === "TEXT_MESSAGE_CONTENT"));
c.check("B holds x's interrupt at once", JSON.stringify(b.pendingInterrupts.map((i) => i.id)) === JSON.stringify(asked), JSON.stringify(b.pendingInterrupts));
const requester = b.pendingInterrupts[0]?.metadata?.stonetread?.requestedBy;
c.check("the interrupt names who asked, with the display name", requester?.id === "user:1" && requester?.name === "Minsu", JSON.stringify(requester));
c.check("B's stream began with the catch-up run", b.events[0]?.runId?.startsWith("catch-up "), JSON.stringify(b.events.slice(0, 3)));
await release(threadId);
await running;
await until("y's run end on B", () => b.events.filter((e) => e.type === "RUN_FINISHED").length >= 2);
c.check("after y's run, B still holds x's interrupt", JSON.stringify(b.pendingInterrupts.map((i) => i.id)) === JSON.stringify(asked), JSON.stringify(b.pendingInterrupts));
c.check("no client error", b.errors.length === 0 && other.errors.length === 0, JSON.stringify([b.errors, other.errors]));
b.stop();
c.done();
