// r07 (q14): a CopilotKit tool: the run request's stream ends when the thread waits for the
// screen, the handler runs, and the follow-up request carries the run on.
import { ThreadAgent, scenario, snapshot, checker, same, digest, sleep } from "../thread-agent.mjs";
import { CopilotKitCore } from "../ck.mjs";

const c = checker("r07 client tool");
const threadId = await scenario("client-tool");
const agent = new ThreadAgent({ threadId, agentId: "probe", initialMessages: [{ id: "u1", role: "user", content: "open p1" }] });
const copilotkit = new CopilotKitCore({ agents__unsafe_dev_only: { probe: agent } });
const errors = [];
copilotkit.subscribe({ onError: ({ error, code }) => errors.push(`${code}: ${error.message}`) });
const calls = [];
copilotkit.addTool({
  name: "open_page",
  description: "Opens a page of the app.",
  agentId: "probe",
  handler: async (args) => {
    calls.push(args);
    return "p1 is open";
  },
});
await copilotkit.runAgent({ agent });
await sleep(300);
c.check("no client error", errors.length === 0, JSON.stringify(errors));
c.check("the handler ran once with the arguments", calls.length === 1 && calls[0]?.path === "/projects/p1", JSON.stringify(calls));
const tool = agent.messages.find((m) => m.role === "tool");
c.check("the screen holds the tool message", tool?.content === "p1 is open", JSON.stringify(tool));
c.check("the run went on after the result", agent.messages.some((m) => m.role === "assistant" && m.content === "Opened."), JSON.stringify(agent.messages.map((m) => `${m.role}:${m.content}`)));
const stored = (await snapshot(threadId)).messages;
const storedTool = stored.find((m) => m.role === "tool");
c.check("the stored tool message keeps the screen's id", storedTool?.id === tool?.id, `${storedTool?.id} vs ${tool?.id}`);
c.check("the screen holds the server's conversation", same(digest(agent.messages), digest(stored)), JSON.stringify(digest(agent.messages)));
c.done();
