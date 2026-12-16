import { ThreadAgent, scenario, until, checker } from "../thread-agent.mjs";

const c = checker("r17 an unknown event preserves the stream and cursor");
const threadId = await scenario("future");
const watcher = new ThreadAgent({ threadId, user: "user:2" });
watcher.follow();
await until("watcher joined", () => watcher.events.some((e) => e.type === "RUN_FINISHED"));
const sender = new ThreadAgent({ threadId, initialMessages: [{id: "input", role: "user", content: "hello"}] });
await sender.runAgent();
await until("the reply after the unknown event", () => watcher.messages.some((m) => m.content === "Short answer."));
const future = watcher.events.findIndex((e) => e.type === "FUTURE_EVENT");
c.check("unknown payload delivered", future >= 0 && watcher.events[future].version === 42);
c.check("the next message arrived", watcher.events.slice(future + 1).some((e) => e.type === "TEXT_MESSAGE_CONTENT"));
c.check("the client accepted the stream", watcher.errors.length === 0, JSON.stringify(watcher.errors));
watcher.stop();
c.done();
