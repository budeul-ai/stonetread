// The web's agent class of output.md "웹이 할 일", items 1, 2, 3, 7 and 8, as small as it can be.
// Test code of this directory, not the web's.
//
// 1. run() and connect() read the SSE themselves with fetch, keep the last `id:`, and ask with
//    `?after=` from it.
// 2. After a run, the code that uses the class connects again (`follow()`).
// 3. `isRunning` follows RUN_STARTED / RUN_FINISHED / RUN_ERROR.
// 7. `CUSTOM stonetread.message` adds its message unless the id is held (through a subscriber,
//    see the constructor); `CUSTOM stonetread.interrupts` sets the pending interrupts.
// 8. While a run runs, a person's message goes to POST /threads/{id}/messages (`post()`).
// And the closing ruling (brief 2.7): `CUSTOM stonetread.closing` with reason `shutdown`
// reconnects from its `lastEventSeq`; reason `thread_deleted` stops following; a cut stream (any
// end of a watching stream) reconnects from the last `id:`.
import { client, rxjs } from "./harness.mjs";

const { HttpAgent } = client;

export const BASE = process.env.STONETREAD_PROBE_URL ?? "http://127.0.0.1:8787";

export class ThreadAgent extends HttpAgent {
  constructor({ base = BASE, threadId, user = "user:1", initialMessages = [], agentId }) {
    super({ url: `${base}/threads/${threadId}/runs`, threadId, initialMessages, ...(agentId ? { agentId } : {}) });
    this.base = base;
    this.user = user;
    this.lastSeq = 0;
    this.ids = []; // every `id:` read, in order
    this.events = []; // every event read, in order
    this.following = null;
    this.errors = [];
    this.closings = []; // every `stonetread.closing` value read, in order
    // Item 7 through the client's own pipeline: a subscriber's returned messages are what the
    // client keeps. A message added with addMessage() while a stream is open is lost: the client
    // applies each event to its own copy of the list and writes that back (r05, r12).
    this.subscribe({
      onCustomEvent: ({ event, messages }) => {
        if (event.name === "stonetread.message" && !messages.some((m) => m.id === event.value.id)) {
          return { messages: [...messages, event.value] };
        }
        if (event.name === "stonetread.interrupts") this.pendingInterrupts = event.value.interrupts;
        if (event.name === "stonetread.closing") {
          this.closings.push(event.value);
          if (event.value.reason === "thread_deleted") this.following = null;
          else this.lastSeq = event.value.lastEventSeq;
        }
        return undefined;
      },
    });
  }

  at() {
    return this.lastSeq ? `?after=${this.lastSeq}` : "";
  }

  run(input) {
    return this.readSse(`${this.base}/threads/${input.threadId}/runs${this.at()}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(input),
    });
  }

  connect(input) {
    return this.readSse(`${this.base}/threads/${input.threadId}/events${this.at()}`, { method: "GET" });
  }

  /// A person's message (or an answer) while a run runs: no stream; the open one brings the rest.
  async post(messages) {
    const input = {
      threadId: this.threadId, runId: crypto.randomUUID(), state: {}, messages,
      tools: [], context: [], forwardedProps: {},
    };
    const response = await fetch(`${this.base}/threads/${this.threadId}/messages`, {
      method: "POST",
      headers: { "content-type": "application/json", "x-user": this.user },
      body: JSON.stringify(input),
    });
    if (!response.ok) throw new Error(`POST /messages: HTTP ${response.status} ${await response.text()}`);
  }

  /// Item 2: stay connected; after every stream that ends (a cut, or a closing for `shutdown`),
  /// connect again from the last id, until `stop()` or a closing for `thread_deleted`.
  follow() {
    if (this.following) return;
    this.following = true;
    this.followed = (async () => {
      while (this.following) {
        await this.connectAgent().catch((error) => this.errors.push(error.message));
        await new Promise((r) => setTimeout(r, 20));
      }
    })();
  }

  stop() {
    this.following = null;
    this.abortController?.abort?.();
    this.reading?.abort();
  }

  readSse(url, init) {
    return new rxjs.Observable((subscriber) => {
      const abort = new AbortController();
      this.reading = abort;
      (async () => {
        const response = await fetch(url, {
          ...init,
          headers: { ...(init.headers ?? {}), accept: "text/event-stream", "x-user": this.user },
          signal: abort.signal,
        });
        if (!response.ok) throw new Error(`HTTP ${response.status}: ${await response.text()}`);
        const decoder = new TextDecoder();
        let buffer = "";
        for await (const chunk of response.body) {
          buffer += decoder.decode(chunk, { stream: true });
          let end;
          while ((end = buffer.indexOf("\n\n")) >= 0) {
            const block = buffer.slice(0, end);
            buffer = buffer.slice(end + 2);
            let data = "";
            let id = null;
            for (const line of block.split("\n")) {
              if (line.startsWith("id: ")) id = Number(line.slice(4));
              else if (line.startsWith("data: ")) data += line.slice(6);
            }
            if (!data) continue; // a comment (keep-alive)
            if (id !== null) {
              this.lastSeq = id;
              this.ids.push(id);
            }
            const event = JSON.parse(data);
            this.events.push(event);
            this.observe(event);
            subscriber.next(event);
          }
        }
        subscriber.complete();
      })().catch((error) => {
        if (abort.signal.aborted) subscriber.complete();
        else subscriber.error(error);
      });
      return () => abort.abort();
    });
  }

  /// Item 3, before the client applies the event.
  observe(event) {
    if (event.type === "RUN_STARTED") this.running = true;
    if (event.type === "RUN_FINISHED" || event.type === "RUN_ERROR") this.running = false;
  }
}

// ---- for the probes ---------------------------------------------------------

export async function grants(threadId) {
  return (await fetch(`${BASE}/control/grants/${threadId}`)).json();
}

export async function scenario(name) {
  const response = await fetch(`${BASE}/scenarios/${name}`, { method: "POST" });
  if (!response.ok) throw new Error(`scenario ${name}: HTTP ${response.status}`);
  return (await response.json()).threadId;
}

export async function release(threadId) {
  const response = await fetch(`${BASE}/threads/${threadId}/release`, { method: "POST" });
  if (response.status !== 204) throw new Error(`release: HTTP ${response.status}`);
}

export async function control(path) {
  const response = await fetch(`${BASE}/control/${path}`, { method: "POST" });
  if (response.status !== 204) throw new Error(`control ${path}: HTTP ${response.status}`);
}

export async function snapshot(threadId) {
  return (await fetch(`${BASE}/threads/${threadId}`)).json();
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/// Waits until `cond()` holds, 5 s at most.
export async function until(what, cond) {
  const deadline = Date.now() + 5000;
  while (!(await cond())) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await sleep(10);
  }
}

/// What a message shows, by id (the Rust tests' digest).
export function digest(messages) {
  const out = {};
  for (const m of messages) {
    let shown;
    switch (m.role) {
      case "assistant":
        shown = `assistant:${m.content ?? ""}|${(m.toolCalls ?? []).map((c) => `${c.id}(${c.function.arguments})`).join(",")}`;
        break;
      case "user":
      case "tool":
        shown = `${m.role}:${typeof m.content === "string" ? m.content : JSON.stringify(m.content)}`;
        break;
      case "reasoning":
        shown = `reasoning:${m.content}`;
        break;
      case "activity":
        shown = `activity:${JSON.stringify(sorted(m.content))}`;
        break;
      default:
        shown = m.role;
    }
    out[m.id] = shown;
  }
  return out;
}

function sorted(value) {
  if (Array.isArray(value)) return value.map(sorted);
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.keys(value).sort().map((k) => [k, sorted(value[k])]));
  }
  return value;
}

/// A probe's checks: each prints, and a failed one makes the probe exit non-zero.
export function checker(name) {
  let failed = 0;
  console.log(`# ${name} (via ${BASE})`);
  return {
    check(label, ok, detail = "") {
      console.log(`${ok ? "ok  " : "FAIL"} ${label}${detail ? `: ${detail}` : ""}`);
      if (!ok) failed += 1;
    },
    note(text) {
      console.log(`     ${text}`);
    },
    done() {
      console.log(failed ? `${failed} failed` : "all passed");
      process.exit(failed ? 1 : 0);
    },
  };
}

export function same(a, b) {
  return JSON.stringify(sorted(a)) === JSON.stringify(sorted(b));
}

/// The text of every message, joined, from the client's list.
export function texts(messages) {
  return messages.map((m) => `${m.role}:${typeof m.content === "string" ? m.content : ""}`);
}
