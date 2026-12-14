---
name: qwencloud-api
description: How to call the Qwen Cloud model API that StoneTread and Agent Navigator use as their model provider. Use when writing or debugging code that talks to Qwen Cloud (chat completions, streaming, tool calls, reasoning output, usage, errors), when choosing or listing models, when a model request fails or streams oddly, or when checking that QWEN_API_KEY works.
metadata:
  internal: "true"
---

# Qwen Cloud API

Use only `qwen4-max` for every Qwen Cloud model call, including examples and smoke tests (`scripts/smoke.py qwen4-max`).
Qwen Cloud serves an OpenAI-compatible API. StoneTread reaches it through its
OpenAI-compatible provider (`crates/stonetread-model-provider`), so most of what is here is what that
provider relies on. Everything below was observed on 2026-11-15 unless it says otherwise.
The service changes; when something disagrees with this file, trust the service and fix
the file.

## Connection

| | |
| --- | --- |
| Base URL | `$QWEN_BASE_URL`, which is `https://token-plan.maas.qwencloudapi.com/compatible-mode/v1` |
| Key | `$QWEN_API_KEY`, sent as `Authorization: Bearer $QWEN_API_KEY` |
| Where they are set | exported in `~/.zshrc`, under `# qwencloud` |

Never write the key into a file in a repository, a test fixture, a log line or a commit
message. Read it from the environment. A test that needs the live API should skip itself
when `QWEN_API_KEY` is not set.

A shell that was open before the variables were added does not have them. Check with
`scripts/smoke.py` below, which reports whether the key is set without printing it.

## Check that it works

```sh
python3 .claude/skills/qwencloud-api/scripts/smoke.py            # list models, one short chat
python3 .claude/skills/qwencloud-api/scripts/smoke.py qwen3.8-flash
```

## Models

Ask the service; do not trust a list in a file.

```sh
curl -sS "$QWEN_BASE_URL/models" -H "Authorization: Bearer $QWEN_API_KEY"
```

The response is `{"object":"list","data":[{"id","object","created","owned_by"}],"first_id","last_id","has_more"}`.
It gives no context window size and no price, so StoneTread's model registry holds those.

On 2026-11-15 the key listed 21 models. The ones that answer chat completions:

| Model | Thinking | First token, thinking off | Notes |
| --- | --- | --- | --- |
| `qwen3.7-plus` | on by default, can be turned off | 1.3 s | the default in StoneTread's examples |
| `qwen3.7-max` | can be turned off | 1.4 s | |
| `qwen3.8-flash` | on by default, can be turned off | 0.8 s | |
| `qwen3.8-max` | can be turned off | 0.9 s | |
| `qwen3.6-flash` | can be turned off | 0.6 s | |
| `qwen4-max-preview` | can be turned off | 1.7 s | preview |
| `auto` | can be turned off | 1.3 s | the service picks a model |
| `deepseek-v4.1-flash` | can be turned off | 0.6 s | also `deepseek-v4-pro` and dated variants |
| `glm-5.3` | always on | not measured | `enable_thinking: false` is refused with 400. Also `glm-5.2` |

The rest are not chat models: `wan2.7-image`, `wan2.7-image-pro`, `wan3.0-video`,
`qwen-image-3.0-pro`, `qwen-audio-3.0-tts-plus`, `qwen-audio-3.0-realtime-plus`,
`qwen-audio-3.0-asr-flash`.

## Chat completions

`POST $QWEN_BASE_URL/chat/completions` with the OpenAI request shape.

```json
{
  "model": "qwen3.7-plus",
  "messages": [
    {"role": "system", "content": "You are terse."},
    {"role": "user", "content": "한 문장으로 자기소개 해줘."}
  ],
  "stream": true,
  "stream_options": {"include_usage": true},
  "enable_thinking": false
}
```

Rules the service enforces:

- The last message must have the role `user` or `tool`. A request that ends on an
  `assistant` message is refused with 400.
- `temperature` must be at least 0 and below 2.
- An unknown model is 404 `model_not_found`.

### Streaming

With `"stream": true` the response is `text/event-stream`. Each event is one line,
`data: {json}`, and the stream ends with `data: [DONE]`. There are no `event:` or `id:`
lines.

A chunk is `{"id","object":"chat.completion.chunk","created","model","choices":[{"index":0,"delta":{...},"finish_reason":null}],"usage":null}`.
`delta` carries any of:

| Field | Meaning |
| --- | --- |
| `role` | `"assistant"`, on the first chunk only |
| `reasoning_content` | a piece of the model's thinking |
| `content` | a piece of the answer |
| `tool_calls` | pieces of tool calls, see below |

Empty strings are common (`"content": ""` next to a `reasoning_content` piece). Treat an
empty string as absent.

`finish_reason` arrives on the last chunk with a choice: `stop`, `tool_calls` or `length`.

With `stream_options.include_usage`, one more chunk follows with `"choices": []` and the
usage:

```json
{"prompt_tokens": 341, "completion_tokens": 181, "total_tokens": 522,
 "prompt_tokens_details": {"cached_tokens": 0, "text_tokens": 341},
 "completion_tokens_details": {"reasoning_tokens": 71, "text_tokens": 181}}
```

`completion_tokens` includes the reasoning tokens.

**The answer does not arrive evenly.** With thinking on, `qwen3.7-plus` sent 375 reasoning
pieces and then the whole answer in 2 pieces. With thinking off, the answer came in pieces
of 1 to 9 characters, three or four of them at the same instant and then a pause. This is
why StoneTread paces text on the way out (`StreamingConfig`); do not forward the pieces as
they come and expect it to read smoothly.

### Thinking

`"enable_thinking": false` at the top level of the request turns thinking off, and the
first token then comes in about a second. Leaving it out means the model's default, which
is on for the Qwen models. `glm-5.3` only accepts `true`. Thinking text comes back in
`reasoning_content` and is not sent back to the model on the next turn.

### Tool calls

`tools` takes the OpenAI shape: `[{"type":"function","function":{"name","description","parameters"}}]`,
where `parameters` is a JSON Schema.

In a stream, each call arrives in pieces under `delta.tool_calls`, and several calls can
be in flight at once. `index` says which call a piece belongs to:

```json
{"index": 0, "id": "call_b9e31efb953d4573b4f474df", "type": "function",
 "function": {"name": "get_weather", "arguments": ""}}
{"index": 0, "function": {"arguments": "{\"city\": \"Seoul\"}"}}
{"index": 1, "id": "call_e8300766a9d344f798a31240", "type": "function",
 "function": {"name": "get_weather", "arguments": ""}}
```

`id` and `function.name` come on a call's first piece; append `function.arguments` across
pieces. `qwen3.7-plus` made four calls in one turn when asked for two facts about two
cities. The turn ends with `finish_reason: "tool_calls"`.

Send results back as one message per call, after the assistant message that made the
calls, with that message's `tool_calls` included unchanged:

```json
{"role": "assistant", "content": "", "tool_calls": [{"id": "call_...", "type": "function",
  "function": {"name": "get_weather", "arguments": "{\"city\": \"서울\"}"}}]},
{"role": "tool", "tool_call_id": "call_...", "content": "{\"temp_c\": 7}"}
```

Arguments are a string and are not guaranteed to be valid JSON. Keep the string as the
model wrote it when sending it back.

## Errors

The body is JSON, and for a streaming request it can come prefixed with `data: `:

```json
{"error": {"code": "invalid_parameter_error", "param": null,
           "message": "Temperature should be in [0.0, 2.0)", "type": "invalid_request_error"},
 "id": "chatcmpl-..."}
```

| Status | `error.code` | Cause |
| --- | --- | --- |
| 400 | `invalid_parameter_error` | a bad parameter, or a message order the service refuses |
| 401 | `invalid_api_key` | the key is wrong. `GET /models` words it as `{"code":"InvalidApiKey"}` |
| 404 | `model_not_found` | no such model for this key |

Every response has an `x-request-id` header. Log it; it is what support asks for.

Not yet observed, so handle them by status rather than by a code you expect: rate limiting
(429) and server errors (5xx). StoneTread retries those with backoff, and only before the
first piece of a response has arrived.

## Not verified

Context window sizes, prices, rate limits, `max_tokens` behavior, `parallel_tool_calls`,
and image or audio input. Measure before relying on any of them, and record what you find
here.
