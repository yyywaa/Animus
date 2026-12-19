//! OpenAI-compatible Chat Completions transport. Keep the event log and
//! Responses request intact so retries can still use the original content.
use super::*;
use std::collections::BTreeMap;

#[derive(Default, Clone)]
pub(super) struct Chat {
    // Gemini needs its opaque signature back for subsequent calls in a turn.
    signatures: std::sync::Arc<Mutex<BTreeMap<String, String>>>,
}

impl Chat {
    pub(super) fn request(&self, source: &Value) -> Value {
        let mut messages: Vec<Value> = Vec::new();
        let mut images = Vec::new();
        let mut pending = 0usize;
        let signatures = self.signatures.lock().unwrap();
        for item in source["input"].as_array().into_iter().flatten() {
            match item["type"].as_str() {
                Some("message") => messages.push(json!({"role": item["role"], "content": item["content"]})),
                Some("function_call") => {
                    let id = item["call_id"].as_str().unwrap_or_default();
                    let mut call = json!({"id":id, "type":"function", "function":{
                        "name":item["name"], "arguments":item["arguments"]
                    }});
                    if let Some(signature) = signatures.get(id) {
                        call["extra_content"] = json!({"google":{"thought_signature":signature}});
                    }
                    if let Some(calls) = messages.last_mut().and_then(|m| m.get_mut("tool_calls")).and_then(Value::as_array_mut) {
                        calls.push(call);
                    } else {
                        messages.push(json!({"role":"assistant","tool_calls":[call]}));
                    }
                    pending += 1;
                }
                Some("function_call_output") => {
                    let mut text = item["output"].as_str().unwrap_or_default().to_owned();
                    for part in item["output"].as_array().into_iter().flatten() {
                        if let Some(url) = part["image_url"].as_str() {
                            images.push(json!({"type":"image_url","image_url":{"url":url}}));
                        } else if let Some(t) = part["text"].as_str() {
                            text.push_str(t);
                        }
                    }
                    messages.push(json!({"role":"tool","tool_call_id":item["call_id"],"content":text}));
                    pending = pending.saturating_sub(1);
                    if pending == 0 && !images.is_empty() {
                        messages.push(json!({"role":"user","content":images}));
                        images.clear();
                    }
                }
                _ => {}
            }
        }
        let mut body = json!({"model":source["model"],"messages":messages,"stream":true,
            "stream_options":{"include_usage":true}});
        if let Some(tools) = source["tools"].as_array().filter(|a| !a.is_empty()) {
            body["tools"] = Value::Array(tools.iter().map(|t| json!({
                "type":"function","function":{"name":t["name"],"description":t["description"],"parameters":t["parameters"]}
            })).collect());
        }
        if let Some(effort) = source["reasoning"]["effort"].as_str() {
            body["reasoning_effort"] = json!(effort);
        }
        body
    }

    pub(super) async fn read(&self, response: reqwest::Response, tx: &mpsc::Sender<StreamDelta>) -> Result<ModelCompletion, String> {
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        let mut turn = Turn::default();
        while let Some(chunk) = stream.next().await {
            buffer.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
            while let Some((pos, len)) = find_sse_delimiter(&buffer) {
                let frame: Vec<_> = buffer.drain(..pos + len).collect();
                turn.frame(&String::from_utf8_lossy(&frame), tx).await?;
            }
        }
        turn.frame(&String::from_utf8_lossy(&buffer), tx).await?;
        turn.finish(self)
    }
}

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
    signature: Option<String>,
}

#[derive(Default)]
struct Turn {
    text: String,
    calls: BTreeMap<u64, Call>,
    usage: Option<TokenUsage>,
    finished: bool,
}

impl Turn {
    async fn frame(&mut self, frame: &str, tx: &mpsc::Sender<StreamDelta>) -> Result<(), String> {
        for data in frame.lines().filter_map(|l| l.strip_prefix("data:")).map(str::trim) {
            if data.is_empty() || data == "[DONE]" { continue; }
            let event: Value = serde_json::from_str(data).map_err(|e| format!("Invalid chat stream: {e}"))?;
            if !event["error"].is_null() { return Err(event["error"].to_string()); }
            if let (Some(input_tokens), Some(output_tokens)) = (event["usage"]["prompt_tokens"].as_u64(), event["usage"]["completion_tokens"].as_u64()) {
                self.usage = Some(TokenUsage { input_tokens, output_tokens });
            }
            let choice = &event["choices"][0];
            if let Some(reason) = choice["finish_reason"].as_str() {
                if !matches!(reason, "stop" | "tool_calls") {
                    return Err(format!("Chat stopped: {reason}"));
                }
                self.finished = true;
            }
            let delta = &choice["delta"];
            if let Some(text) = delta["content"].as_str() {
                self.text.push_str(text);
                let _ = tx.send(StreamDelta { field: StreamDeltaField::Message, item_id: None,
                    call_id: None, delta: text.to_owned() }).await;
            }
            for part in delta["tool_calls"].as_array().into_iter().flatten() {
                let call = self.calls.entry(part["index"].as_u64().unwrap_or(0)).or_default();
                if let Some(id) = part["id"].as_str().filter(|s| !s.is_empty()) { call.id = id.into(); }
                if let Some(signature) = part["extra_content"]["google"]["thought_signature"].as_str() {
                    call.signature = Some(signature.to_owned());
                }
                call.name.push_str(part["function"]["name"].as_str().unwrap_or_default());
                if let Some(args) = part["function"]["arguments"].as_str() {
                    call.arguments.push_str(args);
                    let _ = tx.send(StreamDelta { field: StreamDeltaField::ToolArguments,
                        item_id: None, call_id: Some(call.id.clone()), delta: args.to_owned() }).await;
                }
            }
        }
        Ok(())
    }

    fn finish(self, chat: &Chat) -> Result<ModelCompletion, String> {
        if !self.finished { return Err("Incomplete chat stream".into()); }
        let mut items = Vec::new();
        if !self.text.is_empty() { items.push(ModelOutputItem::Message { text: self.text }); }
        let mut signatures = chat.signatures.lock().unwrap();
        if self.calls.is_empty() { signatures.clear(); }
        for call in self.calls.into_values() {
            if call.id.is_empty() || call.name.is_empty() || serde_json::from_str::<Value>(&call.arguments).is_err() {
                return Err("Incomplete tool call".into());
            }
            if let Some(sig) = call.signature { signatures.insert(call.id.clone(), sig); }
            items.push(ModelOutputItem::ToolCall {
                call_id: call.id, tool_name: call.name, arguments_json: call.arguments,
            });
        }
        if items.is_empty() { return Err("Empty chat response".into()); }
        Ok(ModelCompletion { items, usage: self.usage })
    }
}

#[tokio::test]
async fn fragmented_arguments_and_usage_after_finish() {
    let (tx, _) = mpsc::channel(1);
    let chat = Chat::default();
    let mut turn = Turn::default();
    for event in [
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","function":{"name":"run_js","arguments":"{"}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"}"}}]},"finish_reason":"tool_calls"}]}),
        json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":4}}),
    ] {
        turn.frame(&format!("data: {event}"), &tx).await.unwrap();
    }
    let result = turn.finish(&chat).unwrap();
    assert_eq!(result.usage.unwrap().input_tokens, 12);
    assert!(matches!(&result.items[0], ModelOutputItem::ToolCall {arguments_json, ..} if arguments_json == "{}"));
    assert!(Turn::default().finish(&chat).is_err());
}

#[test]
fn convert_parallel_calls_before_their_outputs_and_keep_images() {
    let request = Chat::default().request(&json!({
        "model":"model",
        "input":[
            {"type":"message","role":"system","content":"identity"},
            {"type":"function_call","call_id":"a","name":"run_js","arguments":"{}"},
            {"type":"function_call","call_id":"b","name":"run_js","arguments":"{}"},
            {"type":"function_call_output","call_id":"a","output":[{"type":"input_image","image_url":"data:image/png;base64,AA=="}]},
            {"type":"function_call_output","call_id":"b","output":"ok"}
        ],
        "tools":[run_js_tool_definition()]
    }));
    let messages = &request["messages"];
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[1]["tool_calls"][1]["id"], "b");
    assert_eq!(messages[2]["tool_call_id"], "a");
    assert_eq!(messages[3]["tool_call_id"], "b");
    assert_eq!(messages[4]["content"][0]["type"], "image_url");
    assert_eq!(request["tools"][0]["function"]["name"], "run_js");
}
