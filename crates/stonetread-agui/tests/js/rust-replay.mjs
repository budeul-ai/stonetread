// Replay the adapter tests' exported streams through the JS client and compare the resulting
// messages, state and pending interrupts with the expectations recorded in each JSON file.
import fs from "node:fs";
import path from "node:path";
import { setImmediate } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { client, clientVersion, rxjs } from "./client.mjs";

// Keep the client across reconnects. Each connect reads one response, with frames delivered
// on separate event-loop turns as they were in the HTTP stream.
class ReplayAgent extends client.AbstractAgent {
  connect() {
    return rxjs.from(this.frames());
  }

  async *frames() {
    for (const event of this.events) {
      await setImmediate();
      yield structuredClone(event);
    }
  }
}

function canonical(value) {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value && typeof value === "object") {
    return `{${Object.keys(value).sort().map((k) => `${JSON.stringify(k)}:${canonical(value[k])}`).join(",")}}`;
  }
  return JSON.stringify(value);
}

function digest(messages) {
  const out = {};
  for (const m of messages) {
    let shown;
    switch (m.role) {
      case "assistant":
        shown = `assistant:${m.content ?? ""}|${(m.toolCalls ?? []).map((c) => `${c.id}(${c.function.arguments})`).join(",")}`;
        break;
      case "user":
        shown = typeof m.content === "string" ? `user:${m.content}` : "user:parts";
        break;
      case "tool":
        shown = typeof m.content === "string" ? `tool:${m.content}` : "tool:parts";
        break;
      case "reasoning":
        shown = `reasoning:${m.content}`;
        break;
      case "activity":
        shown = `activity:${canonical(m.content)}`;
        break;
      default:
        shown = m.role;
    }
    out[m.id] = m.metadata?.stonetread?.hasAttachments === true ? `${shown}|attachments` : shown;
  }
  return out;
}

// A Rust test hands its client one list of events, sometimes the frames a screen got before it
// reconnected followed by those it got after (a4, b15: `after(n)` mid-run). On the wire those
// are two responses; a `RUN_STARTED` while a run is open marks where the second one begins (one
// response never has it: StreamCheck refuses it). Each response is one connect here.
function reconnects(steps) {
  const out = [];
  for (const events of steps) {
    let current = [];
    let open = false;
    for (const event of events) {
      if (event.type === "RUN_STARTED" && open) {
        out.push(current);
        current = [];
      }
      if (event.type === "RUN_STARTED") open = true;
      if (event.type === "RUN_FINISHED" || event.type === "RUN_ERROR") open = false;
      current.push(event);
    }
    out.push(current);
  }
  return out;
}

// output.md "웹이 할 일" 7, as the web's agent class does it (thread-agent.mjs): a `CUSTOM
// stonetread.message` adds its message unless the screen holds that id. The stock client does
// not; the Rust tests' client does.
function withMessageNews(messages, events) {
  const held = [...messages];
  for (const event of events) {
    if (event.type === "CUSTOM" && event.name === "stonetread.message" && !held.some((m) => m.id === event.value.id)) {
      held.push(event.value);
    }
  }
  return held;
}

const dir = process.argv[2] ?? fileURLToPath(new URL("out/rust-streams/", import.meta.url));
let failures = 0;
let cases = 0;
console.log(`@ag-ui/client ${clientVersion}, node ${process.version}`);
for (const file of fs.readdirSync(dir).filter((f) => f.endsWith(".json")).sort()) {
  const name = path.basename(file, ".json");
  const c = JSON.parse(fs.readFileSync(path.join(dir, file), "utf8"));
  const agent = new ReplayAgent({ threadId: "thread-1", initialMessages: c.initialMessages });
  const steps = [];
  for (const events of reconnects(c.steps)) {
    agent.events = events;
    let thrown = null;
    try {
      await agent.connectAgent();
    } catch (error) {
      thrown = error?.message ?? String(error);
    }
    steps.push({ thrown, interrupts: (agent.pendingInterrupts ?? []).map((i) => i.id) });
  }
  cases += 1;
  if (steps.some((s) => s.thrown)) failures += 1;
  const held = digest(withMessageNews(agent.messages, c.steps.flat()));
  let verdict = [];
  if (c.expected?.messages) {
    const want = c.expected.messages;
    const diffs = Object.keys({ ...want, ...held })
      .filter((id) => want[id] !== held[id])
      .map((id) => `${id}: want ${JSON.stringify(want[id])} held ${JSON.stringify(held[id])}`);
    if (diffs.length) failures += 1;
    verdict.push(diffs.length ? `messages DIFFER (${diffs.join("; ")})` : "messages equal");
  }
  if (c.expected?.state !== undefined && c.expected?.state !== null) {
    const same = canonical(agent.state ?? {}) === canonical(c.expected.state);
    if (!same) failures += 1;
    verdict.push(same ? "state equal" : `state DIFFERS (${canonical(agent.state)})`);
  }
  if (c.expected?.interrupts) {
    const got = steps.at(-1).interrupts;
    const same = canonical(got) === canonical(c.expected.interrupts);
    if (!same) failures += 1;
    verdict.push(same ? `interrupts as expected ${canonical(got)}` : `interrupts DIFFER: want ${canonical(c.expected.interrupts)} held ${canonical(got)}`);
  }
  console.log(`\n## ${name}${c.test ? ` (${c.test})` : ""}`);
  steps.forEach((s, i) => console.log(`  step ${i + 1}: thrown=${JSON.stringify(s.thrown)} pendingInterrupts=${canonical(s.interrupts)}`));
  console.log(`  ${verdict.join(", ") || "(no expectation)"}`);
}

console.log(`\n${cases} cases, ${failures} failed`);
process.exit(failures === 0 && cases > 0 ? 0 : 1);
