// r10 (q09): after a snapshot, the client's messages carry metadata.stonetread.author and
// messageSeq, and the display name in `name`.
import { ThreadAgent, scenario, checker } from "../thread-agent.mjs";

const c = checker("r10 metadata");
const threadId = await scenario("short");
const a = new ThreadAgent({ threadId, initialMessages: [{ id: "u1", role: "user", content: "hi" }] });
await a.runAgent();
const b = new ThreadAgent({ threadId, user: "user:2" });
b.follow();
const deadline = Date.now() + 5000;
while (!b.events.some((e) => e.type === "MESSAGES_SNAPSHOT") && Date.now() < deadline) await new Promise((r) => setTimeout(r, 10));
b.stop();
for (const m of b.messages) {
  const st = m.metadata?.stonetread;
  c.check(`${m.role} ${m.id} has author and messageSeq`, typeof st?.author === "string" && Number.isInteger(st?.messageSeq), JSON.stringify(m.metadata));
}
const user = b.messages.find((m) => m.role === "user");
c.check("the person's message has the display name", user?.name === "Minsu" && user?.metadata?.stonetread?.author === "user:1", JSON.stringify(user));
const assistant = b.messages.find((m) => m.role === "assistant");
c.check("the agent's message has its name", assistant?.name === "X" && assistant?.metadata?.stonetread?.author === "x", JSON.stringify(assistant));
const seqs = b.messages.map((m) => m.metadata?.stonetread?.messageSeq);
c.check("messageSeq rises", seqs.every((s, i) => i === 0 || s > seqs[i - 1]), JSON.stringify(seqs));
c.done();
