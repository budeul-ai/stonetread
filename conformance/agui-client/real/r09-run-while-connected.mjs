// r09 (q12, q13): CopilotKit drops the open connect stream when it runs; the class reconnects
// with its id after the run: nothing is lost or doubled.
import { ThreadAgent, scenario, snapshot, until, checker, same, digest, sleep } from "../thread-agent.mjs";
import { CopilotKitCore } from "../ck.mjs";

const c = checker("r09 run while connected");
const threadId = await scenario("short");
const other = new ThreadAgent({ threadId, user: "user:2", initialMessages: [{ id: "u0", role: "user", content: "earlier" }] });
await other.post([{ id: "u0", role: "user", content: "earlier" }]);
const agent = new ThreadAgent({ threadId, agentId: "probe" });
const copilotkit = new CopilotKitCore({ agents__unsafe_dev_only: { probe: agent } });
const errors = [];
copilotkit.subscribe({ onError: ({ error, code }) => errors.push(`${code}: ${error.message}`) });
const connected = copilotkit.connectAgent({ agent }).catch((e) => errors.push(e.message));
await until("the join", () => agent.events.some((e) => e.type === "RUN_FINISHED"));
agent.addMessage({ id: "u1", role: "user", content: "hi" });
await copilotkit.runAgent({ agent });
await connected;
c.check("the run's answer arrived", agent.messages.some((m) => m.content === "Short answer."), JSON.stringify(agent.messages.map((m) => m.content)));
// Item 2: after the run, connect again from the last id.
const at = agent.lastSeq;
agent.follow();
await sleep(300);
agent.stop();
c.check("no client error", errors.length === 0 && agent.errors.length === 0, JSON.stringify([errors, agent.errors]));
c.check("the reconnect asked from the last id", agent.ids.filter((id) => id <= at).length === new Set(agent.ids.filter((id) => id <= at)).size, JSON.stringify(agent.ids));
c.check("no id twice", new Set(agent.ids).size === agent.ids.length, JSON.stringify(agent.ids));
const stored = (await snapshot(threadId)).messages;
c.check("nothing lost or doubled", same(digest(agent.messages), digest(stored)), JSON.stringify(digest(agent.messages)));
c.done();
