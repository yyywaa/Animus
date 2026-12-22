use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::core::{ContextItem, ModelOutputItem};

use super::plugin::BoxFuture;
use super::{config::ModelBackend, oauth::{OAuthManager, chatgpt}};

pub(crate) mod acp;
mod chat;
#[cfg(test)]
mod model_routing;

/// Tools and ledger access remain available before a model is configured.
pub(crate) struct Unconfigured;

impl LlmProvider for Unconfigured {
    fn complete<'a>(&'a self, _: ModelRequest<'a>) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async { Err("Select a model connection on this node".into()) })
    }
}

pub const RUN_JS_TOOL_NAME: &str = "run_js";

/// Retries for a request that failed in transport before any response started.
/// Timeouts after the connection was established are excluded because they are
/// ambiguous: the request may already have been processed by the provider.
const MAX_SEND_RETRIES: u32 = 2;
const SEND_RETRY_BASE_DELAY_MS: u64 = 300;

// Clients are recreated between turns. Keep capability decisions process-local.
static TEXT_ONLY: LazyLock<Mutex<HashSet<(String, String)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn rejects_image_input(status: u16, error: &str) -> bool {
    if !matches!(status, 400 | 422) {
        return false;
    }
    let error = error.to_ascii_lowercase();
    let image = [
        "image",
        " vision",
        "multimodal",
        "multi-modal",
        "图片",
        "图像",
        "多模态",
    ]
    .iter()
    .any(|s| error.contains(s));
    let unsupported = [
        "not support",
        "unsupported",
        "doesn't support",
        "not allowed",
        "only supports text",
        "不支持",
    ]
    .iter()
    .any(|s| error.contains(s));
    let string_output = (error.contains("function_call_output") || error.contains(".output"))
        && [
            "must be a string",
            "expected a string",
            "valid string",
            "expected string",
        ]
        .iter()
        .any(|s| error.contains(s));
    string_output
        || (image
            && unsupported
            && ![
                "format",
                "mime",
                "image type",
                "image size",
                "resolution",
                "格式",
                "尺寸",
                "大小",
                "unsupported parameter",
            ]
            .iter()
            .any(|s| error.contains(s)))
}

fn has_tool_images(body: &Value) -> bool {
    body["input"].as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item["type"] == "function_call_output"
                && item["output"]
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(|part| part["type"] == "input_image"))
        })
    })
}

// Only project the wire request. A fallback model may still accept the original images.
fn text_only_body(body: &Value) -> Value {
    let mut copy = body.clone();
    for item in copy["input"].as_array_mut().unwrap() {
        if item["type"] != "function_call_output" {
            continue;
        }
        let Some(parts) = item["output"].as_array() else {
            continue;
        };
        let mut lines = Vec::new();
        for part in parts {
            match part["type"].as_str() {
                Some("input_text") => lines.push(part["text"].as_str().unwrap_or_default()),
                Some("input_image") => lines.push("[image_unavailable: This model or endpoint does not support image input in tool results. Do not retry reading this image with the same model.]"),
                _ => continue,
            }
        }
        item["output"] = Value::String(lines.join("\n"));
    }
    copy
}

/// Identifies which semantic field a streamed text delta belongs to so
/// frontends can route reasoning, assistant text, and JS code cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamDeltaField {
    ReasoningSummary,
    Message,
    ToolArguments,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamDelta {
    pub field: StreamDeltaField,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    pub delta: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCompletion {
    pub items: Vec<ModelOutputItem>,
    pub usage: Option<TokenUsage>,
}

#[derive(Debug, Clone)]
pub struct ModelRequest<'a> {
    pub model: &'a str,
    pub input: &'a [ContextItem],
    pub prompt_cache_key: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
}

/// Minimal short-lived multi-step session abstraction for callers that need a
/// tool conversation (e.g. Dreaming exploration) without borrowing the chat
/// provider's warm prefix cache. The default implementation is stateless.
pub trait ToolTurnSession: Send {
    fn step<'a>(
        &'a mut self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>>;
}

struct StatelessToolSession<'a, P: LlmProvider + ?Sized> {
    provider: &'a P,
    tools: Vec<Value>,
}

impl<'a, P: LlmProvider + ?Sized> ToolTurnSession for StatelessToolSession<'a, P> {
    fn step<'b>(
        &'b mut self,
        request: ModelRequest<'b>,
    ) -> BoxFuture<'b, Result<Vec<ModelOutputItem>, String>> {
        self.provider.complete_with_tools(request, &self.tools)
    }
}

/// Provider abstraction for stateless Responses-style model turns.
pub trait LlmProvider: Send + Sync {
    /// Release a suspended local-agent tool request when a turn ends early.
    fn end_turn(&self, _key: &str) {}

    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>>;

    /// Variant returning both parsed output items and optional provider-reported token usage.
    fn complete_with_usage<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<ModelCompletion, String>> {
        Box::pin(async move {
            let items = self.complete(request).await?;
            Ok(ModelCompletion { items, usage: None })
        })
    }

    /// Variant allowing callers (such as isolated safety guards) to supply an
    /// explicit tool schema list instead of the default `run_js` tool.
    fn complete_with_tools<'a>(
        &'a self,
        request: ModelRequest<'a>,
        _tools: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        self.complete(request)
    }

    /// Starts a short-lived tool-turn session with an explicit tool schema.
    /// Providers that support reusable state (ACP) override this; everyone
    /// else gets stateless replay through `complete_with_tools`.
    fn start_tool_session<'a>(
        &'a self,
        tools: &'a [Value],
    ) -> Box<dyn ToolTurnSession + 'a> {
        Box::new(StatelessToolSession {
            provider: self,
            tools: tools.to_vec(),
        })
    }

    /// Streaming variant that pushes field-tagged `StreamDelta` chunks as they
    /// arrive and returns the finalized `Vec<ModelOutputItem>`.
    fn complete_stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        delta_tx: mpsc::Sender<StreamDelta>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async move {
            let outputs = self.complete(request).await?;
            for item in &outputs {
                match item {
                    ModelOutputItem::Reasoning {
                        item_id, summary, ..
                    } => {
                        for part in summary {
                            let _ = delta_tx
                                .send(StreamDelta {
                                    field: StreamDeltaField::ReasoningSummary,
                                    item_id: item_id.clone(),
                                    call_id: None,
                                    delta: part.clone(),
                                })
                                .await;
                        }
                    }
                    ModelOutputItem::ToolCall {
                        call_id,
                        arguments_json,
                        ..
                    } => {
                        let _ = delta_tx
                            .send(StreamDelta {
                                field: StreamDeltaField::ToolArguments,
                                item_id: None,
                                call_id: Some(call_id.clone()),
                                delta: arguments_json.clone(),
                            })
                            .await;
                    }
                    ModelOutputItem::Message { text } => {
                        let _ = delta_tx
                            .send(StreamDelta {
                                field: StreamDeltaField::Message,
                                item_id: None,
                                call_id: None,
                                delta: text.clone(),
                            })
                            .await;
                    }
                }
            }
            Ok(outputs)
        })
    }

    /// Streaming variant returning both finalized output items and optional provider-reported usage.
    fn complete_stream_with_usage<'a>(
        &'a self,
        request: ModelRequest<'a>,
        delta_tx: mpsc::Sender<StreamDelta>,
    ) -> BoxFuture<'a, Result<ModelCompletion, String>> {
        Box::pin(async move {
            let items = self.complete_stream(request, delta_tx).await?;
            Ok(ModelCompletion { items, usage: None })
        })
    }
}

#[derive(Clone)]
pub struct ResponsesClient {
    #[cfg(test)]
    test_upstream: Option<axum::Router>,
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    chat: Option<chat::Chat>,
    oauth: Option<OAuthManager>,
    meter: Option<super::usage::Meter>,
}

impl std::fmt::Debug for ResponsesClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponsesClient")
            .field("base_url", &self.base_url)
            .field("api_key", &if self.api_key.is_empty() { "<empty>" } else { "<redacted>" })
            .finish()
    }
}

impl ResponsesClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .read_timeout(std::time::Duration::from_secs(120));
        if let Ok(ca_path) = std::env::var("SSL_CERT_FILE")
            && let Ok(pem) = std::fs::read(&ca_path)
            && let Ok(cert) = reqwest::Certificate::from_pem(&pem)
        {
            builder = builder.add_root_certificate(cert);
        }
        let http = builder.build().unwrap_or_else(|_| reqwest::Client::new());
        Self::with_http_client(http, base_url, api_key)
    }

    pub fn with_http_client(
        http: reqwest::Client,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            #[cfg(test)]
            test_upstream: None,
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            chat: None,
            oauth: None,
            meter: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_upstream(mut self, router: Option<axum::Router>) -> Self {
        self.test_upstream = router;
        self
    }

    pub fn with_backend(mut self, backend: ModelBackend, oauth: OAuthManager) -> Self {
        self.chat = (backend == ModelBackend::ChatCompletions).then(chat::Chat::default);
        self.oauth = (backend == ModelBackend::Chatgpt).then_some(oauth);
        self
    }

    pub fn metered(
        mut self,
        policy: super::usage::ModelPolicy,
        store: crate::storage::StoreHandle,
        gate: std::sync::Arc<tokio::sync::Mutex<()>>,
    ) -> Self {
        self.meter = Some(super::usage::Meter {
            policy,
            store,
            gate,
        });
        self
    }

    async fn enter(&self) -> Result<Option<tokio::sync::OwnedMutexGuard<()>>, String> {
        match &self.meter {
            Some(meter) => meter.enter().await,
            None => Ok(None),
        }
    }

    // Only retry before a response starts. Never retry an interrupted stream,
    // a rejected credential or an ambiguous timeout after connecting.
    async fn post(&self, mut body: Value) -> Result<(reqwest::Response, String, String), String> {
        let requested = body["model"].as_str().unwrap_or_default().to_owned();
        let policy = self.meter.as_ref().map(|m| &m.policy);
        let mut model = policy
            .map(|p| p.background.trim())
            .filter(|s| !s.is_empty() && body.get("prompt_cache_key").is_none())
            .unwrap_or(&requested)
            .to_owned();
        let mut fallback = policy
            .map(|p| p.fallback.trim())
            .filter(|s| !s.is_empty() && *s != model);
        if self.base_url == "https://api.deepseek.com" {
            body.as_object_mut().unwrap().remove("include");
            body.as_object_mut().unwrap().remove("prompt_cache_key");
        }
        let images = has_tool_images(&body);
        let mut send_retries = 0u32;
        let mut retry_as_text = false;
        let mut text_body = None;
        loop {
            if let Some(policy) = policy
                && policy.monthly_budget_nanos > 0
                && !policy.rates.contains_key(&model)
            {
                return Err(format!("Missing rates for model {model}"));
            }
            let key = (self.base_url.clone(), model.clone());
            let as_text = images && (retry_as_text || TEXT_ONLY.lock().unwrap().contains(&key));
            let payload = if as_text {
                text_body.get_or_insert_with(|| text_only_body(&body))
            } else {
                &mut body
            };
            payload["model"] = json!(model);
            let started = std::time::Instant::now();
            let request = if let Some(manager) = &self.oauth {
                // Never forward a subscription credential to a configured proxy.
                self.http.post(format!("{}/responses", chatgpt::RESOURCE))
                    .bearer_auth(manager.chatgpt_access().await?).json(&*payload)
            } else if let Some(chat) = &self.chat {
                self.http.post(format!("{}/chat/completions", self.base_url))
                    .bearer_auth(&self.api_key).json(&chat.request(payload))
            } else {
                self.http.post(format!("{}/responses", self.base_url))
                    .bearer_auth(&self.api_key).json(&*payload)
            };
            #[cfg(not(test))]
            let result = request.send().await;
            #[cfg(test)]
            let result = match &self.test_upstream {
                Some(router) => Ok(model_routing::dispatch(router, request.build().unwrap()).await),
                None => request.send().await,
            };
            let elapsed = started.elapsed();
            if let Err(err) = result.as_ref()
                && is_retryable_send_error(err)
                && send_retries < MAX_SEND_RETRIES
            {
                send_retries += 1;
                let delay_ms = SEND_RETRY_BASE_DELAY_MS.saturating_mul(1 << (send_retries - 1));
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                continue;
            }
            let retryable = match &result {
                Ok(resp) => resp.status().is_server_error() || resp.status().as_u16() == 429,
                Err(err) => is_retryable_send_error(err),
            };
            if retryable && let Some(next) = fallback.take() {
                model = next.to_owned();
                retry_as_text = false;
                send_retries = 0;
                continue;
            }
            let response = result.map_err(|e| {
                format!(
                    "model API transport error after {:.1}s (attempt {}): {}",
                    elapsed.as_secs_f64(),
                    send_retries + 1,
                    format_transport_error(&e),
                )
            })?;
            let status = response.status();
            if !status.is_success() {
                let raw = response.text().await.unwrap_or_default();
                if images && !as_text && rejects_image_input(status.as_u16(), &raw) {
                    retry_as_text = true;
                    continue;
                }
                return Err(format!("model API returned {status}: {raw}"));
            }
            if retry_as_text {
                TEXT_ONLY.lock().unwrap().insert(key);
            }
            return Ok((response, requested, model));
        }
    }

    pub fn build_request_body(request: &ModelRequest<'_>, stream: bool) -> Value {
        let default_tools = [run_js_tool_definition()];
        Self::build_request_body_with_tools(request, stream, &default_tools)
    }

    pub fn build_request_body_with_tools(
        request: &ModelRequest<'_>,
        stream: bool,
        tools: &[Value],
    ) -> Value {
        let mut body = json!({
            "model": request.model,
            "store": false,
            "stream": stream,
            "input": request.input,
            "include": ["reasoning.encrypted_content"],
            "tools": tools,
        });

        if let Some(key) = request.prompt_cache_key
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("prompt_cache_key".to_string(), Value::String(key.to_string()));
        }
        if let Some(effort) = request.reasoning_effort.map(str::trim).filter(|s| !s.is_empty())
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("reasoning".to_string(), json!({ "effort": effort }));
        }
        body
    }

    fn send_non_streaming(&self, body: Value) -> BoxFuture<'_, Result<ModelCompletion, String>> {
        if self.oauth.is_some() || self.chat.is_some() {
            // ChatGPT plan inference requires SSE even for background and guard calls.
            let (tx, rx) = mpsc::channel(1);
            drop(rx);
            return self.send_stream(body, tx);
        }
        Box::pin(async move {
            let _guard = self.enter().await?;
            let (resp, requested, model) = self.post(body).await?;
            let raw_text = resp
                .text()
                .await
                .map_err(|e| format!("failed to read responses API body: {e}"))?;

            let parsed: WireResponsesOutput = serde_json::from_str(&raw_text)
                .map_err(|e| format!("failed to parse responses API JSON: {e}"))?;

            if let Some(meter) = &self.meter {
                let meter_usage = parsed.usage.as_ref().map(|u| super::usage::TokenCounts {
                    input_tokens: u.input_tokens,
                    output_tokens: u.output_tokens,
                    input_tokens_details: u.input_tokens_details.clone(),
                });
                meter.record(&requested, &model, meter_usage).await?;
            }
            let usage = parsed.usage.map(|u| TokenUsage {
                input_tokens: u.input_tokens,
                output_tokens: u.output_tokens,
            });
            let mut items = parse_wire_output(parsed.output);
            let has_message = items.iter().any(|item| {
                matches!(item, ModelOutputItem::Message { text } if !text.trim().is_empty())
            });
            if !has_message
                && let Some(text) = parsed.output_text.filter(|s| !s.trim().is_empty())
            {
                items.push(ModelOutputItem::Message { text });
            }
            Ok(ModelCompletion { items, usage })
        })
    }
}

/// A failure while establishing the connection or sending the request, before
/// any response headers were received. Connect timeouts are safe to retry;
/// timeouts after connecting are excluded because the provider may already
/// have processed the request.
fn is_retryable_send_error(err: &reqwest::Error) -> bool {
    err.is_connect() || (err.is_request() && !err.is_timeout())
}

/// reqwest's Display only says "error sending request for url (...)"; include the
/// underlying cause chain and classification for diagnosis.
fn format_transport_error(err: &reqwest::Error) -> String {
    let mut parts = vec![err.to_string()];
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        let text = cause.to_string();
        if parts.last().map_or(true, |last| last != &text) {
            parts.push(text);
        }
        source = cause.source();
    }
    let mut detail = parts.join(": ");
    let mut flags = Vec::new();
    if err.is_timeout() {
        flags.push("timeout");
    }
    if err.is_connect() {
        flags.push("connect");
    }
    if flags.is_empty() && err.is_request() {
        flags.push("request");
    }
    if !flags.is_empty() {
        detail.push_str(&format!(" [{}]", flags.join(",")));
    }
    detail
}

impl LlmProvider for ResponsesClient {
    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let default_tools = vec![run_js_tool_definition()];
        let body = Self::build_request_body_with_tools(&request, false, &default_tools);
        Box::pin(async move { Ok(self.send_non_streaming(body).await?.items) })
    }

    fn complete_with_usage<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<ModelCompletion, String>> {
        let default_tools = vec![run_js_tool_definition()];
        let body = Self::build_request_body_with_tools(&request, false, &default_tools);
        self.send_non_streaming(body)
    }

    fn complete_with_tools<'a>(
        &'a self,
        request: ModelRequest<'a>,
        tools: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let body = Self::build_request_body_with_tools(&request, false, tools);
        Box::pin(async move { Ok(self.send_non_streaming(body).await?.items) })
    }

    fn complete_stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        delta_tx: mpsc::Sender<StreamDelta>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async move {
            Ok(self
                .complete_stream_with_usage(request, delta_tx)
                .await?
                .items)
        })
    }

    fn complete_stream_with_usage<'a>(
        &'a self,
        request: ModelRequest<'a>,
        delta_tx: mpsc::Sender<StreamDelta>,
    ) -> BoxFuture<'a, Result<ModelCompletion, String>> {
        self.send_stream(Self::build_request_body(&request, true), delta_tx)
    }
}

impl ResponsesClient {
    fn send_stream(&self, mut body: Value, delta_tx: mpsc::Sender<StreamDelta>) -> BoxFuture<'_, Result<ModelCompletion, String>> {
        body["stream"] = json!(true);
        Box::pin(async move {
            let _guard = self.enter().await?;
            let (resp, requested, model) = self.post(body).await?;

            if let Some(chat) = &self.chat {
                let (result, cached_tokens) = chat.read(resp, &delta_tx).await?;
                if let Some(meter) = &self.meter {
                    meter.record(&requested, &model, result.usage.map(|u| super::usage::TokenCounts {
                        input_tokens: u.input_tokens,
                        output_tokens: u.output_tokens,
                        input_tokens_details: cached_tokens.map(|c| super::usage::Cached {
                            cached_tokens: Some(c),
                        }),
                    })).await?;
                }
                return Ok(result);
            }
            let mut byte_stream = resp.bytes_stream();
            let mut raw_buffer: Vec<u8> = Vec::new();
            let mut final_output: Option<Vec<ModelOutputItem>> = None;
            let mut final_usage: Option<TokenUsage> = None;
            let mut meter_usage: Option<super::usage::TokenCounts> = None;
            let mut fallback_text = String::new();

            while let Some(chunk) = byte_stream.next().await {
                let chunk = chunk.map_err(|e| format!("SSE stream read error: {e}"))?;
                raw_buffer.extend_from_slice(&chunk);

                while let Some((sep_idx, sep_len)) = find_sse_delimiter(&raw_buffer) {
                    let frame_bytes: Vec<u8> = raw_buffer.drain(..sep_idx).collect();
                    raw_buffer.drain(..sep_len);
                    let frame = String::from_utf8_lossy(&frame_bytes);
                    process_sse_frame(
                        &frame,
                        &delta_tx,
                        &mut final_output,
                        &mut final_usage,
                        &mut meter_usage,
                        &mut fallback_text,
                    )
                    .await?;
                }
            }

            if !raw_buffer.is_empty() {
                let frame = String::from_utf8_lossy(&raw_buffer);
                if !frame.trim().is_empty() {
                    process_sse_frame(
                        &frame,
                        &delta_tx,
                        &mut final_output,
                        &mut final_usage,
                        &mut meter_usage,
                        &mut fallback_text,
                    )
                    .await?;
                }
            }

            if let Some(meter) = &self.meter {
                meter.record(&requested, &model, meter_usage).await?;
            }

            if let Some(items) = final_output {
                Ok(ModelCompletion {
                    items,
                    usage: final_usage,
                })
            } else if self.oauth.is_none() && !fallback_text.is_empty() {
                Ok(ModelCompletion {
                    items: vec![ModelOutputItem::Message {
                        text: fallback_text,
                    }],
                    usage: final_usage,
                })
            } else {
                Err("SSE stream ended without response.completed event".to_string())
            }
        })
    }
}

fn find_sse_delimiter(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if i + 3 < buf.len()
            && buf[i] == b'\r'
            && buf[i + 1] == b'\n'
            && buf[i + 2] == b'\r'
            && buf[i + 3] == b'\n'
        {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}

async fn process_sse_frame(
    frame: &str,
    delta_tx: &mpsc::Sender<StreamDelta>,
    final_output: &mut Option<Vec<ModelOutputItem>>,
    final_usage: &mut Option<TokenUsage>,
    meter_usage: &mut Option<super::usage::TokenCounts>,
    fallback_text: &mut String,
) -> Result<(), String> {
    let mut data_lines = Vec::new();
    for line in frame.lines() {
        let trimmed = line.trim_end_matches('\r');
        if let Some(rest) = trimmed.strip_prefix("data:") {
            data_lines.push(rest.trim_start());
        }
    }
    if data_lines.is_empty() {
        return Ok(());
    }
    let payload_str = data_lines.join("\n");
    if payload_str == "[DONE]" {
        return Ok(());
    }

    let Ok(ev) = serde_json::from_str::<Value>(&payload_str) else {
        return Ok(());
    };
    let Some(kind) = ev.get("type").and_then(Value::as_str) else {
        return Ok(());
    };

    match kind {
        "response.reasoning_summary_text.delta" => {
            if let Some(delta) = ev.get("delta").and_then(Value::as_str) {
                let _ = delta_tx
                    .send(StreamDelta {
                        field: StreamDeltaField::ReasoningSummary,
                        item_id: ev.get("item_id").and_then(Value::as_str).map(str::to_string),
                        call_id: None,
                        delta: delta.to_string(),
                    })
                    .await;
            }
        }
        "response.output_text.delta" => {
            if let Some(delta) = ev.get("delta").and_then(Value::as_str) {
                fallback_text.push_str(delta);
                let _ = delta_tx
                    .send(StreamDelta {
                        field: StreamDeltaField::Message,
                        item_id: ev.get("item_id").and_then(Value::as_str).map(str::to_string),
                        call_id: None,
                        delta: delta.to_string(),
                    })
                    .await;
            }
        }
        "response.function_call_arguments.delta" => {
            if let Some(delta) = ev.get("delta").and_then(Value::as_str) {
                let _ = delta_tx
                    .send(StreamDelta {
                        field: StreamDeltaField::ToolArguments,
                        item_id: ev.get("item_id").and_then(Value::as_str).map(str::to_string),
                        call_id: ev.get("call_id").and_then(Value::as_str).map(str::to_string),
                        delta: delta.to_string(),
                    })
                    .await;
            }
        }
        "response.completed" => {
            if let Some(resp_obj) = ev.get("response") {
                if let Some(output_arr) = resp_obj.get("output").and_then(Value::as_array) {
                    *final_output = Some(parse_wire_output(output_arr.clone()));
                }
                if let Some(usage) = resp_obj.get("usage")
                    && let Ok(parsed) = serde_json::from_value::<WireUsage>(usage.clone())
                {
                    *final_usage = Some(TokenUsage {
                        input_tokens: parsed.input_tokens,
                        output_tokens: parsed.output_tokens,
                    });
                    *meter_usage = Some(super::usage::TokenCounts {
                        input_tokens: parsed.input_tokens,
                        output_tokens: parsed.output_tokens,
                        input_tokens_details: parsed.input_tokens_details,
                    });
                }
            }
        }
        "error" | "response.failed" => {
            return Err(format!("responses API stream error: {payload_str}"));
        }
        _ => {}
    }

    Ok(())
}

/// Stable, cache-friendly single tool definition for Code Mode.
/// Adding or removing hot-pluggable tools never changes this schema.
pub fn run_js_tool_definition() -> Value {
    json!({
        "type": "function",
        "name": RUN_JS_TOOL_NAME,
        "description": "Execute a restricted async JavaScript snippet in QuickJS. Use `await callTool(name, args)` to invoke registered host tools (pass optional `device` in `args` to run on a paired remote machine, or omit it for the current machine) and `return` the result.",
        "parameters": {
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "Async JavaScript body to run inside the QuickJS sandbox."
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Optional timeout override in milliseconds for longer scripts."
                }
            },
            "required": ["code"],
            "additionalProperties": false
        }
    })
}

#[derive(Debug, Deserialize)]
struct WireUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    input_tokens_details: Option<super::usage::Cached>,
}

#[derive(Debug, Deserialize)]
struct WireResponsesOutput {
    #[serde(default)]
    output: Vec<Value>,
    #[serde(default)]
    output_text: Option<String>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

fn parse_wire_output(items: Vec<Value>) -> Vec<ModelOutputItem> {
    let mut out = Vec::new();
    for item in items {
        let Some(kind) = item.get("type").and_then(Value::as_str) else {
            continue;
        };
        match kind {
            "reasoning" => {
                let item_id = item.get("id").and_then(Value::as_str).map(str::to_string);
                let encrypted_content = item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let summary = item
                    .get("summary")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|part| {
                                part.get("text")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(ModelOutputItem::Reasoning {
                    item_id,
                    summary,
                    encrypted_content,
                });
            }
            "function_call" => {
                let call_id = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let tool_name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let arguments_json = item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}")
                    .to_string();
                out.push(ModelOutputItem::ToolCall {
                    call_id,
                    tool_name,
                    arguments_json,
                });
            }
            "message" => {
                let text = extract_message_text(&item);
                if !text.is_empty() {
                    out.push(ModelOutputItem::Message { text });
                }
            }
            _ => {}
        }
    }
    out
}

fn extract_message_text(item: &Value) -> String {
    if let Some(s) = item.get("content").and_then(Value::as_str) {
        return s.to_string();
    }
    item.get("content")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RunJsArgs {
    pub code: String,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_image_incompatibility_allows_text_retry() {
        assert!(rejects_image_input(
            400,
            "This model does not support image inputs"
        ));
        assert!(rejects_image_input(
            422,
            "function_call_output.output must be a string"
        ));
        assert!(!rejects_image_input(400, "Unsupported image format"));
        assert!(!rejects_image_input(
            400,
            "Unsupported parameter: reasoning for image-model"
        ));
        assert!(rejects_image_input(400, "该模型不支持图片输入"));
        assert!(!rejects_image_input(400, "不支持该图片格式"));
        assert!(!rejects_image_input(403, "Image inputs not supported"));
    }

    #[test]
    fn text_projection_preserves_history_and_tool_pairing() {
        let body = json!({"input": [
            {"type":"message","content":"input_image"},
            {"type":"function_call_output","call_id":"a","output":[
                {"type":"input_text","text":"diagram.png"},
                {"type":"input_image","image_url":"data:image/png;base64,AQ=="}
            ]},
            {"type":"function_call_output","call_id":"b","output":"unchanged"}
        ]});
        let projected = text_only_body(&body);
        assert!(has_tool_images(&body));
        assert!(!has_tool_images(&projected));
        assert_eq!(projected["input"][0], body["input"][0]);
        assert_eq!(projected["input"][2], body["input"][2]);
        assert_eq!(projected["input"][1]["call_id"], "a");
        let output = projected["input"][1]["output"].as_str().unwrap();
        assert!(output.starts_with("diagram.png\n[image_unavailable"));
        assert!(!output.contains("base64"));
    }

    #[test]
    fn request_body_includes_reasoning_effort_only_when_configured() {
        let base_req = ModelRequest {
            model: "deepseek-v4-pro",
            input: &[],
            prompt_cache_key: None,
            reasoning_effort: None,
        };
        let without = ResponsesClient::build_request_body(&base_req, true);
        assert!(without.get("reasoning").is_none());

        let with_req = ModelRequest {
            reasoning_effort: Some("xhigh"),
            ..base_req
        };
        let with = ResponsesClient::build_request_body(&with_req, true);
        assert_eq!(with["reasoning"], json!({ "effort": "xhigh" }));
    }
}
