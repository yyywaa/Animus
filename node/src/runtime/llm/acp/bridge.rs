//! A session-scoped MCP endpoint. It cannot execute code: the caller must
//! round-trip through CharacterRuntime and its normal tool ledger first.
use axum::{Json, Router, extract::State, http::{HeaderMap, StatusCode}, response::{IntoResponse, Response}, routing::post};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

pub(super) struct Call {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub reply: oneshot::Sender<Value>,
}

#[derive(Clone)]
struct Endpoint {
    auth: String,
    tools: Vec<Value>,
    calls: mpsc::Sender<Call>,
}

pub(super) struct Bridge {
    pub calls: mpsc::Receiver<Call>,
    pub servers: Vec<Value>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(task) = &self.task { task.abort(); }
    }
}

impl Bridge {
    pub async fn start(schema: &[Value]) -> Result<Self, String> {
        let (tx, calls) = mpsc::channel(8);
        let mut bridge = Self { calls, servers: vec![], task: None };
        if schema.is_empty() { return Ok(bridge); }
        let tools = schema.iter().map(|s| json!({
            "name": s["name"],
            "description": s["description"],
            "inputSchema": s["parameters"],
            "_meta": {"antigravity/alwaysLoad": true}
        })).collect();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let auth = format!("Bearer {}", uuid::Uuid::new_v4());
        bridge.servers.push(json!({
            "type":"http","name":"animus","url":format!("http://{addr}/mcp"),
            "headers":[{"name":"Authorization","value":auth}]
        }));
        let router = Router::new().route("/mcp", post(handle))
            .with_state(Endpoint { auth, tools, calls: tx });
        bridge.task = Some(tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        }));
        Ok(bridge)
    }
}

async fn handle(State(ep): State<Endpoint>, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some(ep.auth.as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(id) = req.get("id") else { return StatusCode::ACCEPTED.into_response() };
    let params = &req["params"];
    let mut res = json!({"jsonrpc":"2.0","id":id});
    match req["method"].as_str().unwrap_or_default() {
        "initialize" => res["result"] = json!({
            "protocolVersion":params["protocolVersion"].as_str().unwrap_or("2025-03-26"),
            "capabilities":{"tools":{}},"serverInfo":{"name":"animus","version":env!("CARGO_PKG_VERSION")}
        }),
        "ping" => res["result"] = json!({}),
        "tools/list" => res["result"] = json!({"tools":ep.tools}),
        "tools/call" if ep.tools.iter().any(|t| t["name"] == params["name"]) => {
            let (reply, rx) = oneshot::channel();
            let call = Call {
                id: uuid::Uuid::new_v4().to_string(),
                name: params["name"].as_str().unwrap_or_default().into(),
                arguments: params.get("arguments").cloned().unwrap_or(json!({})).to_string(),
                reply,
            };
            if ep.calls.send(call).await.is_err() { return StatusCode::GONE.into_response(); }
            let Ok(result) = rx.await else { return StatusCode::GONE.into_response() };
            res["result"] = result;
        }
        _ => res["error"] = json!({"code":-32601,"message":"Unknown method or tool"}),
    }
    Json(res).into_response()
}

pub(super) fn result(output: &Value) -> Value {
    let mut parts = Vec::new();
    if let Some(text) = output.as_str() {
        parts.push(json!({"type":"text","text":text}));
    }
    for part in output.as_array().into_iter().flatten() {
        if let Some(text) = part["text"].as_str() {
            parts.push(json!({"type":"text","text":text}));
        } else if let Some((mime, data)) = part["image_url"].as_str()
            .and_then(|s| s.strip_prefix("data:")).and_then(|s| s.split_once(";base64,")) {
            parts.push(json!({"type":"image","mimeType":mime,"data":data}));
        }
    }
    let failed = parts.iter().any(|p| p["text"].as_str().is_some_and(|s| s.starts_with("[tool_error]")));
    json!({"content":parts,"isError":failed})
}
