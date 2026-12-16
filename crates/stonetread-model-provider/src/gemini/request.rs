//! Translate StoneTread's model input into native Content and Part objects.
use serde_json::{Map, Value, json};
use stonetread_core::model::{
    ChatMessage, ModelError, ModelParams, ModelRequest, ModelToolContext, ToolCallRequest,
};

use super::{config, history, protocol};

fn content(role: &str, text: &str) -> Value {
    json!({"role":role, "parts":[{"text":text}]})
}

fn results(messages: &[ChatMessage], calls: &[ToolCallRequest], ids: &[Option<String>]) -> Value {
    let mut parts = Vec::with_capacity(calls.len());
    for ((call, id), response) in calls.iter().zip(ids).zip(messages) {
        let content = response.text();
        let output = serde_json::from_str::<Value>(content)
            .ok()
            .filter(|v| v.is_object() || v.is_array())
            .unwrap_or_else(|| json!(content));
        let mut result = json!({"name":call.name, "response":{"output":output}});
        if let Some(id) = id {
            result["id"] = json!(id);
        }
        parts.push(json!({"functionResponse":result}));
    }
    json!({"role":"user", "parts":parts})
}

fn contents(request: &ModelRequest, context: &ModelToolContext) -> Result<Vec<Value>, ModelError> {
    let mut output = Vec::new();
    let mut messages = request.messages();
    while let Some((message, rest)) = messages.split_first() {
        messages = rest;
        match message {
            ChatMessage::System { .. } => {
                return Err(config(
                    "Gemini system instructions must precede the conversation",
                ));
            }
            ChatMessage::User { content: text, .. } => output.push(content("user", text)),
            ChatMessage::Assistant {
                content: text,
                tool_calls,
            } => {
                let Some(first) = tool_calls.first() else {
                    output.push(content("model", text));
                    continue;
                };
                let (replies, tail) = messages
                    .split_at_checked(tool_calls.len())
                    .ok_or_else(|| protocol("missing Gemini function responses"))?;
                // Check inactive turns too. A missing tool result must never
                // consume the next user message in its place.
                if !tool_calls.iter().zip(replies).all(|(call,response)| {
                    matches!(response, ChatMessage::Tool {tool_call_id,..} if *tool_call_id == call.id)
                }) {
                    return Err(protocol("Gemini function response does not match its call"));
                }
                messages = tail;
                let replay = context
                    .history
                    .get(&first.id)
                    .ok_or_else(|| protocol("missing Gemini replay data for the current tool turn"))
                    .and_then(|turn| history::restore(turn, text, tool_calls));
                match replay {
                    Ok((parts, ids)) => {
                        output.push(json!({"role":"model","parts":parts}));
                        output.push(results(replies, tool_calls, &ids));
                    }
                    Err(_) if tail.iter().any(|m| matches!(m, ChatMessage::User { .. })) => {
                        // Prior turns can be incomplete after a tool is removed or the
                        // requester changes. Never reuse their signatures or results.
                        if !text.is_empty() {
                            output.push(content("model", text));
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
            ChatMessage::Tool { .. } => return Err(protocol("orphan Gemini function response")),
        }
    }
    Ok(output)
}

fn tool_config(choice: &Value, request: &ModelRequest) -> Result<Value, ModelError> {
    let forced = choice.pointer("/function/name").and_then(Value::as_str);
    let mode = match choice.as_str() {
        Some("none") => "NONE",
        Some("auto") => "AUTO",
        Some("required") if !request.tools.is_empty() => "ANY",
        _ if choice["type"] == "function"
            && forced.is_some_and(|name| request.tools.iter().any(|t| t.name == name)) =>
        {
            "ANY"
        }
        _ => return Err(config("invalid or unavailable Gemini tool_choice")),
    };
    let mut out = json!({"functionCallingConfig":{"mode":mode}});
    if let Some(name) = forced {
        out["functionCallingConfig"]["allowedFunctionNames"] = json!([name]);
    }
    Ok(out)
}

fn generation(model: &str, params: ModelParams) -> Result<Map<String, Value>, ModelError> {
    let mut settings = params.extra;
    if let Some(t) = params.temperature {
        settings.insert("temperature".into(), json!(t));
    }
    if let Some(t) = params.top_p {
        settings.insert("topP".into(), json!(t));
    }
    if let Some(n) = params.max_tokens {
        settings.insert("maxOutputTokens".into(), json!(n));
    }
    if let Some(thinking) = params.thinking {
        if settings.contains_key("thinkingConfig") {
            return Err(config("use either thinking or Gemini thinkingConfig"));
        }
        if model
            .trim_start_matches("models/")
            .starts_with("gemini-2.5")
        {
            settings.insert(
                "thinkingConfig".into(),
                json!({"thinkingBudget": if thinking {-1} else {0}}),
            );
        } else if !thinking {
            return Err(config(
                "use Gemini thinkingConfig.thinkingLevel for models that require thinking",
            ));
        }
    }
    if settings.get("candidateCount").is_some_and(|c| c != 1) {
        return Err(config("Gemini expects one candidate"));
    }
    if [
        "contents",
        "systemInstruction",
        "tools",
        "toolConfig",
        "model",
        "generationConfig",
    ]
    .iter()
    .any(|key| settings.contains_key(*key))
    {
        return Err(config(
            "Gemini extra settings must be generationConfig fields",
        ));
    }
    Ok(settings)
}

pub(super) fn encode(
    request: &ModelRequest,
    mut params: ModelParams,
    context: &ModelToolContext,
) -> Result<(Value, bool), ModelError> {
    let mut body = json!({"contents":contents(request,context)?});
    let instructions = request.instructions();
    if !instructions.is_empty() {
        body["systemInstruction"] = json!({"parts":[{"text": instructions}]});
    }
    if !request.tools.is_empty() {
        let declarations = request.tools.iter().map(|t| {
            json!({"name": t.name,"description": t.description,"parametersJsonSchema": t.parameters})
        }).collect::<Vec<_>>();
        body["tools"] = json!([{"functionDeclarations":declarations}]);
    }
    if let Some(choice) = params.extra.remove("tool_choice") {
        body["toolConfig"] = tool_config(&choice, request)?;
    }
    let parallel = match params.extra.remove("parallel_tool_calls") {
        None => true,
        Some(Value::Bool(yes)) => yes,
        _ => return Err(config("parallel_tool_calls must be boolean")),
    };
    let settings = generation(&request.model, params)?;
    if !settings.is_empty() {
        body["generationConfig"] = Value::Object(settings);
    }
    Ok((body, parallel))
}
