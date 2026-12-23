// The Rust SDK binds a loopback server and verifies the execution count.
import assert from "node:assert/strict";
import { client } from "./client.mjs";
import { CopilotKitCore } from "./ck.mjs";

const url = process.argv[2];
const timeout = setTimeout(() => { throw new Error("approval stream did not terminate"); }, 30000);
const agent = new client.HttpAgent({
  url, threadId: "mail", agentId: "assistant",
  initialMessages: [{ id: "m1", role: "user", content: "Send the message" }],
});
const kit = new CopilotKitCore({ agents__unsafe_dev_only: { assistant: agent } });
const errors = [];
kit.subscribe({ onError: ({ error }) => errors.push(error.message) });
await kit.runAgent({ agent });
assert.equal(agent.pendingInterrupts.length, 1);
const [card] = agent.pendingInterrupts;
assert.ok(card.subagentRunId);
assert.equal(card.metadata.stonetread.tool, "send_mail");
assert.deepEqual(card.metadata.stonetread.origin.path, ["assistant", "mailer"]);
await agent.runAgent({
  runId: "approve", resume: [{ interruptId: card.id, status: "resolved", payload: { approved: true } }],
});
assert.deepEqual(errors, []);
assert.equal(agent.pendingInterrupts.length, 0);
assert.ok(agent.messages.some((m) => m.role === "assistant" && m.content === "Sent once."));
clearTimeout(timeout);
