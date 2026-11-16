// r03 (q04, q05): one message names two agents; one run request stream carries both runs.
import { ThreadAgent, scenario, snapshot, checker, same, digest } from "../thread-agent.mjs";

const c = checker("r03 two agents, one stream");
const threadId = await scenario("two-agents");
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "x and y, please" }] });
let thrown = null;
await a.runAgent().catch((e) => (thrown = e.message));
c.check("the stream is accepted", thrown === null, thrown);
const runs = a.events.filter((e) => e.type === "RUN_STARTED" && !e.runId.startsWith("news ")).map((e) => e.runId);
c.check("two runs in one stream", runs.length === 2, JSON.stringify(a.events.map((e) => e.type)));
const said = a.messages.filter((m) => m.role === "assistant").map((m) => m.content);
c.check("x then y answered", same(said, ["x here.", "y here."]), JSON.stringify(said));
c.check("A holds the server's conversation", same(digest(a.messages), digest((await snapshot(threadId)).messages)));
c.check("not running after the stream", a.running === false);
c.done();
