// Shared harness for probing the real @ag-ui/client 1.0.2 from nodeul-web's
// node_modules (read-only). Nothing here reimplements client behaviour: the
// agent below only supplies the event stream; everything else is the client.
import fs from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

// Where the web app's dependencies are installed. Defaults to the web checkout that sits
// next to this repository; set WEB_NODE_MODULES to use another one.
export const WEB_NODE_MODULES =
  process.env.WEB_NODE_MODULES ??
  new URL("../../../nodeul-web/node_modules", import.meta.url).pathname;
export const CLIENT_DIR = fs.realpathSync(WEB_NODE_MODULES + "/@ag-ui/client");
const requireFromClient = createRequire(CLIENT_DIR + "/package.json");
export const client = await import(pathToFileURL(CLIENT_DIR + "/dist/index.mjs").href);
// Same rxjs instance the client itself resolves (node condition -> cjs build).
export const rxjs = requireFromClient("rxjs");
export const { AbstractAgent, EventType } = client;
export const clientVersion = JSON.parse(
  fs.readFileSync(CLIENT_DIR + "/package.json", "utf8"),
).version;

export const sleep = (ms = 15) => new Promise((r) => setTimeout(r, ms));

// ---- event builders ------------------------------------------------------
export const T = "thread-1";
export const ev = {
  runStarted: (runId = "run-1", extra = {}) => ({
    type: "RUN_STARTED",
    threadId: T,
    runId,
    ...extra,
  }),
  runFinished: (runId = "run-1", extra = {}) => ({
    type: "RUN_FINISHED",
    threadId: T,
    runId,
    ...extra,
  }),
  runError: (message = "boom", extra = {}) => ({ type: "RUN_ERROR", message, ...extra }),
  textStart: (messageId, extra = {}) => ({ type: "TEXT_MESSAGE_START", messageId, ...extra }),
  textContent: (messageId, delta, extra = {}) => ({
    type: "TEXT_MESSAGE_CONTENT",
    messageId,
    delta,
    ...extra,
  }),
  textEnd: (messageId, extra = {}) => ({ type: "TEXT_MESSAGE_END", messageId, ...extra }),
  toolStart: (toolCallId, toolCallName, extra = {}) => ({
    type: "TOOL_CALL_START",
    toolCallId,
    toolCallName,
    ...extra,
  }),
  toolArgs: (toolCallId, delta, extra = {}) => ({
    type: "TOOL_CALL_ARGS",
    toolCallId,
    delta,
    ...extra,
  }),
  toolEnd: (toolCallId, extra = {}) => ({ type: "TOOL_CALL_END", toolCallId, ...extra }),
  toolResult: (messageId, toolCallId, content, extra = {}) => ({
    type: "TOOL_CALL_RESULT",
    messageId,
    toolCallId,
    content,
    ...extra,
  }),
  messagesSnapshot: (messages, extra = {}) => ({ type: "MESSAGES_SNAPSHOT", messages, ...extra }),
  stateSnapshot: (snapshot, extra = {}) => ({ type: "STATE_SNAPSHOT", snapshot, ...extra }),
  stateDelta: (delta, extra = {}) => ({ type: "STATE_DELTA", delta, ...extra }),
  custom: (name, value, extra = {}) => ({ type: "CUSTOM", name, value, ...extra }),
  raw: (event, extra = {}) => ({ type: "RAW", event, ...extra }),
  activitySnapshot: (messageId, activityType, content, extra = {}) => ({
    type: "ACTIVITY_SNAPSHOT",
    messageId,
    activityType,
    content,
    ...extra,
  }),
  reasoningStart: (messageId) => ({ type: "REASONING_START", messageId }),
  reasoningMessageStart: (messageId) => ({
    type: "REASONING_MESSAGE_START",
    messageId,
    role: "reasoning",
  }),
  reasoningMessageContent: (messageId, delta) => ({
    type: "REASONING_MESSAGE_CONTENT",
    messageId,
    delta,
  }),
  reasoningMessageEnd: (messageId) => ({ type: "REASONING_MESSAGE_END", messageId }),
  reasoningEnd: (messageId) => ({ type: "REASONING_END", messageId }),
};

export const msg = {
  user: (id, content, extra = {}) => ({ id, role: "user", content, ...extra }),
  assistant: (id, content, extra = {}) => ({ id, role: "assistant", content, ...extra }),
  assistantToolCall: (id, toolCallId, name, args, extra = {}) => ({
    id,
    role: "assistant",
    toolCalls: [{ id: toolCallId, type: "function", function: { name, arguments: args } }],
    ...extra,
  }),
  tool: (id, toolCallId, content, extra = {}) => ({ id, role: "tool", toolCallId, content, ...extra }),
};

// ---- the probe agent -----------------------------------------------------
// run()/connect() hand back whatever the test queued:
//   - an array  -> each event emitted on its own macrotask, then complete
//   - a Subject -> the test drives it (live stream; stays open until completed)
//   - an Error  -> the observable errors immediately
export class ProbeAgent extends AbstractAgent {
  constructor(config = {}) {
    super({ threadId: T, ...config });
    this.queue = { run: [], connect: [] };
    this.inputs = [];
    this.streamsOpened = 0;
    this.streamsTornDown = 0;
  }
  enqueue(kind, source) {
    this.queue[kind].push(source);
    return this;
  }
  _stream(kind, input) {
    this.inputs.push({ kind, input: JSON.parse(JSON.stringify(input)) });
    const source = this.queue[kind].shift();
    if (source === undefined) throw new Error(`ProbeAgent: nothing queued for ${kind}()`);
    return new rxjs.Observable((subscriber) => {
      this.streamsOpened++;
      let cancelled = false;
      let inner;
      if (source instanceof Error) {
        subscriber.error(source);
      } else if (Array.isArray(source)) {
        (async () => {
          for (const event of source) {
            await new Promise((r) => setImmediate(r));
            if (cancelled) return;
            subscriber.next(structuredClone(event));
          }
          await new Promise((r) => setImmediate(r));
          if (!cancelled) subscriber.complete();
        })();
      } else {
        inner = source.subscribe({
          next: (e) => subscriber.next(structuredClone(e)),
          error: (e) => subscriber.error(e),
          complete: () => subscriber.complete(),
        });
      }
      return () => {
        cancelled = true;
        this.streamsTornDown++;
        inner?.unsubscribe();
      };
    });
  }
  run(input) {
    return this._stream("run", input);
  }
  connect(input) {
    return this._stream("connect", input);
  }
}

// ---- recorder subscriber --------------------------------------------------
const CALLBACKS = [
  "onRunInitialized",
  "onRunFailed",
  "onRunFinalized",
  "onRunStartedEvent",
  "onRunFinishedEvent",
  "onRunErrorEvent",
  "onStepStartedEvent",
  "onStepFinishedEvent",
  "onTextMessageStartEvent",
  "onTextMessageContentEvent",
  "onTextMessageEndEvent",
  "onToolCallStartEvent",
  "onToolCallArgsEvent",
  "onToolCallEndEvent",
  "onToolCallResultEvent",
  "onStateSnapshotEvent",
  "onStateDeltaEvent",
  "onMessagesSnapshotEvent",
  "onActivitySnapshotEvent",
  "onActivityDeltaEvent",
  "onRawEvent",
  "onCustomEvent",
  "onReasoningStartEvent",
  "onReasoningMessageStartEvent",
  "onReasoningMessageContentEvent",
  "onReasoningMessageEndEvent",
  "onReasoningEndEvent",
  "onMessagesChanged",
  "onStateChanged",
  "onNewMessage",
  "onNewToolCall",
];

export function recorder(agent, { includeOnEvent = false } = {}) {
  const counts = {};
  const trace = []; // [callback, isRunning, detail]
  const sub = {};
  for (const name of CALLBACKS) {
    sub[name] = (params) => {
      counts[name] = (counts[name] ?? 0) + 1;
      let detail;
      if (name === "onRunFinishedEvent") {
        detail = {
          outcome: params.outcome,
          ...(params.pendingToolCallIds !== undefined && {
            pendingToolCallIds: params.pendingToolCallIds,
          }),
          ...(params.interrupts !== undefined && { interrupts: params.interrupts }),
          ...(params.result !== undefined && { result: params.result }),
        };
      } else if (name === "onRunFailed") {
        detail = { error: params.error?.message };
      } else if (name === "onNewMessage") {
        detail = { id: params.message?.id, role: params.message?.role };
      } else if (name === "onNewToolCall") {
        detail = { id: params.toolCall?.id, name: params.toolCall?.function?.name };
      } else if (name === "onRunStartedEvent") {
        detail = { runId: params.event?.runId };
      }
      trace.push(
        detail === undefined
          ? [name, agent.isRunning]
          : [name, agent.isRunning, detail],
      );
    };
  }
  if (includeOnEvent) {
    sub.onEvent = ({ event }) => {
      counts.onEvent = (counts.onEvent ?? 0) + 1;
      trace.push(["onEvent:" + event.type, agent.isRunning]);
    };
  }
  return { sub, counts, trace };
}

// ---- console capture ------------------------------------------------------
export function captureConsole() {
  const captured = [];
  const orig = { warn: console.warn, error: console.error };
  const fmt = (args) =>
    args
      .map((a) => (a instanceof Error ? `${a.name}: ${a.message}` : typeof a === "string" ? a : JSON.stringify(a)))
      .join(" ");
  console.warn = (...args) => captured.push("warn: " + fmt(args));
  console.error = (...args) => captured.push("error: " + fmt(args));
  return {
    captured,
    restore() {
      console.warn = orig.warn;
      console.error = orig.error;
    },
  };
}

// ---- one-shot runner -------------------------------------------------------
// Runs `kind` ("run" | "connect") over a scripted event array and reports what
// the client did. Options: initialMessages, initialState, params (RunAgentParameters),
// agent (reuse an existing agent across calls), beforeCall(agent).
export async function drive(kind, events, opts = {}) {
  const agent = opts.agent ?? new ProbeAgent({
    initialMessages: opts.initialMessages,
    initialState: opts.initialState,
  });
  const rec = recorder(agent, { includeOnEvent: opts.includeOnEvent });
  const cap = captureConsole();
  const unsub = agent.subscribe(rec.sub);
  agent.enqueue(kind, events);
  if (opts.beforeCall) await opts.beforeCall(agent);
  let thrown = null;
  let result;
  try {
    result =
      kind === "run" ? await agent.runAgent(opts.params) : await agent.connectAgent(opts.params);
  } catch (e) {
    thrown = { name: e?.name, message: e?.message ?? String(e) };
  }
  await sleep(); // let onFinalize (fire-and-forget) settle
  unsub.unsubscribe();
  cap.restore();
  return {
    agent,
    thrown,
    result: result && { result: result.result, newMessageIds: result.newMessages.map((m) => m.id) },
    messages: structuredClone(agent.messages),
    state: structuredClone(agent.state),
    isRunningAfter: agent.isRunning,
    pendingInterrupts: structuredClone(agent.pendingInterrupts),
    counts: rec.counts,
    trace: rec.trace,
    console: cap.captured,
  };
}

// ---- reporting --------------------------------------------------------------
export function seq(events) {
  return events
    .map((e) => {
      if (e instanceof Error) return `<stream error: ${e.message}>`;
      const bits = [];
      for (const k of ["messageId", "toolCallId", "toolCallName", "parentMessageId", "role", "runId", "name"]) {
        if (e[k] !== undefined) bits.push(`${k}=${e[k]}`);
      }
      if (e.delta !== undefined && typeof e.delta === "string") bits.push(`delta=${JSON.stringify(e.delta)}`);
      if (e.messages) bits.push(`messages=[${e.messages.map((m) => m.id).join(",")}]`);
      if (e.outcome) bits.push(`outcome=${JSON.stringify(e.outcome)}`);
      if (e.input) bits.push(`input.messages=[${(e.input.messages ?? []).map((m) => m.id).join(",")}]`);
      if (e.metadata) bits.push(`metadata=${JSON.stringify(e.metadata)}`);
      return bits.length ? `${e.type}(${bits.join(", ")})` : e.type;
    })
    .join(" → ");
}

export function report(title, r, { sequence, show = ["thrown", "messages", "counts"] } = {}) {
  console.log(`\n### ${title}`);
  if (sequence) console.log(`sequence: ${Array.isArray(sequence) ? seq(sequence) : sequence}`);
  for (const key of show) {
    if (key === "counts") {
      console.log(`callbacks: ${JSON.stringify(r.counts)}`);
    } else if (key === "trace") {
      console.log("trace [callback, isRunning, detail]:");
      for (const t of r.trace) console.log("  " + JSON.stringify(t));
    } else if (key === "console") {
      if (r.console.length) {
        console.log("console:");
        for (const c of r.console) console.log("  " + c);
      } else console.log("console: (nothing)");
    } else {
      console.log(`${key}: ${JSON.stringify(r[key])}`);
    }
  }
}

export function header(q, text) {
  console.log(`\n${"=".repeat(78)}\n${q}. ${text}\n${"=".repeat(78)}`);
  console.log(`(@ag-ui/client ${clientVersion}, node ${process.version})`);
}
