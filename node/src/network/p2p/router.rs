use std::sync::Arc;

use iroh::{EndpointAddr, EndpointId};
use serde_json::{Value, json};

use crate::runtime::{
    BoxFuture, CapabilitySpec, HostCapability, PluginRegistry, QqStep, RemoteToolRouter,
};
use crate::runtime::plugin_loader::access::Candidate;
use uuid::Uuid;

use super::node::P2pNode;
use super::protocol::{RpcRequest, RpcResponse};

pub const CORE_P2P_PLUGIN_ID: &str = "core.p2p";

/// Bridges `PluginRegistry`'s optional `device` parameter to paired peers over Iroh QUIC,
/// attaching the character's owner-signed `CharacterAuthClaim` to every `InvokeTool`.
pub struct IrohRemoteRouter {
    node: P2pNode,
    local_device_id: String,
    local_endpoint_id: String,
}

impl IrohRemoteRouter {
    pub fn new(node: P2pNode) -> Self {
        let local_device_id = node.device_id().to_string();
        let local_endpoint_id = node.endpoint_id();
        Self {
            node,
            local_device_id,
            local_endpoint_id,
        }
    }
}

impl RemoteToolRouter for IrohRemoteRouter {
    fn local_device_id(&self) -> &str {
        &self.local_device_id
    }

    fn local_endpoint_id(&self) -> &str {
        &self.local_endpoint_id
    }

    fn route_candidates<'a>(
        &'a self,
        actor: Uuid,
        tool_name: &'a str,
    ) -> BoxFuture<'a, Vec<Candidate>> {
        let node = self.node.clone();
        let tool_name = tool_name.to_string();
        Box::pin(async move {
            let owner = node.identity().delegation.user_id.clone();
            let mut rows = Vec::new();
            for device in node.territory().list_devices() {
                if device
                    .owner_user_id
                    .as_deref()
                    .is_some_and(|other| other != owner)
                {
                    continue;
                }
                let Ok(target) = resolve_target_addr(&node, &device.device_id) else {
                    continue;
                };
                let response = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    node.call_peer(
                        target,
                        RpcRequest::ClientCall {
                            action: "plugin_route".into(),
                            payload_json: json!({
                                "character_uuid": actor,
                                "tool_name": tool_name,
                            })
                            .to_string(),
                        },
                    ),
                )
                .await;
                if let Ok(Ok(RpcResponse::ClientJson { body_json })) = response
                    && let Ok(mut reported) = serde_json::from_str::<Vec<Candidate>>(&body_json)
                {
                    for row in &mut reported {
                        row.label = device.label.clone();
                        row.local = false;
                    }
                    rows.extend(reported);
                }
            }
            rows
        })
    }

    fn invoke_qq_step<'a>(
        &'a self,
        device_ref: &'a str,
        actor: Uuid,
        step: QqStep,
        tool_name: &'a str,
        args: Value,
    ) -> BoxFuture<'a, Result<Value, String>> {
        let node = self.node.clone();
        let device_ref = device_ref.to_string();
        let tool_name = tool_name.to_string();
        Box::pin(async move {
            let target = resolve_target_addr(&node, &device_ref)?;
            let response = tokio::time::timeout(
                std::time::Duration::from_secs(60),
                node.call_peer(
                    target,
                    RpcRequest::ClientCall {
                        action: "plugin_qq_step".into(),
                        payload_json: json!({
                            "character_uuid": actor,
                            "step": step,
                            "tool_name": tool_name,
                            "args": args,
                        })
                        .to_string(),
                    },
                ),
            )
            .await
            .map_err(|_| "QQ step timed out; delivery may have happened, do not resend".to_string())?
            .map_err(|e| format!("QQ step failed: {e}"))?;
            match response {
                RpcResponse::ClientJson { body_json } => serde_json::from_str(&body_json)
                    .map_err(|e| format!("invalid QQ step response: {e}")),
                RpcResponse::Error { code, message } => {
                    Err(format!("remote `{device_ref}` QQ error ({code}): {message}"))
                }
                other => Err(format!("unexpected QQ step response: {other:?}")),
            }
        })
    }

    fn invoke_remote<'a>(
        &'a self,
        device_ref: &'a str,
        tool_name: &'a str,
        args: Value,
        cid_from_runtime: Option<String>,
    ) -> BoxFuture<'a, Result<Value, String>> {
        let node = self.node.clone();
        let device_ref = device_ref.to_string();
        let tool_name = tool_name.to_string();

        Box::pin(async move {
            let cid_str = cid_from_runtime.ok_or_else(|| {
                "forbidden: remote tool invocation requires character_uuid and CharacterAuthClaim"
                    .to_string()
            })?;
            let character_uuid = node.resolve_character_uuid(&cid_str)?;
            let auth_claim = node.resolve_or_renew_auth_claim(character_uuid).await?;

            let target = resolve_target_addr(&node, &device_ref)?;
            let arguments_json = serde_json::to_string(&args)
                .map_err(|e| format!("failed to serialize remote tool args: {e}"))?;

            let resp = node
                .call_peer(
                    target,
                    RpcRequest::InvokeTool {
                        tool_name: tool_name.clone(),
                        arguments_json,
                        character_uuid,
                        auth_claim: Some(auth_claim),
                    },
                )
                .await?;

            match resp {
                RpcResponse::ToolOutput { output_json } => serde_json::from_str(&output_json)
                    .map_err(|e| format!("invalid JSON output from remote `{tool_name}`: {e}")),
                RpcResponse::Error { code, message } => {
                    Err(format!("remote `{device_ref}` error ({code}): {message}"))
                }
                other => Err(format!(
                    "unexpected RPC response from `{device_ref}` for `{tool_name}`: {other:?}"
                )),
            }
        })
    }
}

fn resolve_target_addr(node: &P2pNode, device_ref: &str) -> Result<EndpointAddr, String> {
    if let Some(device) = node.territory().resolve_device(device_ref) {
        if let Some(addr) = device.endpoint_addr {
            return Ok(addr);
        }
        let id: EndpointId = device
            .device_id
            .parse()
            .map_err(|e| format!("invalid EndpointId for device `{device_ref}`: {e}"))?;
        return Ok(EndpointAddr::from(id));
    }

    if let Ok(id) = device_ref.parse::<EndpointId>() {
        return Ok(EndpointAddr::from(id));
    }

    Err(format!(
        "unknown device `{device_ref}`; call `devices.list` to see available territory devices"
    ))
}

struct DevicesListTool {
    node: P2pNode,
}

impl HostCapability for DevicesListTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "devices.list".into(),
            signature: "{} -> { current: { device_id, endpoint_id }, devices: [{ device_id, label, owner_user_id }] }".into(),
            description: "List the current device and all known peer devices reachable via the `device` parameter.".into(),
        }
    }

    fn invoke(&self, _args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let node = self.node.clone();
        Box::pin(async move {
            let devices: Vec<Value> = node
                .territory()
                .list_devices()
                .into_iter()
                .map(|d| {
                    json!({
                        "device_id": d.device_id,
                        "label": d.label,
                        "owner_user_id": d.owner_user_id,
                    })
                })
                .collect();
            Ok(json!({
                "current": {
                    "device_id": node.device_id(),
                    "endpoint_id": node.endpoint_id(),
                },
                "devices": devices,
            }))
        })
    }
}

struct PluginsDiscoverTool {
    device_id: String,
    registry: PluginRegistry,
    node: Option<P2pNode>,
}

impl HostCapability for PluginsDiscoverTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "plugins.discover".into(),
            signature: "{ device?: string, query?: string } -> { nodes: [{ device_id, label, online, plugins: [{ plugin_id, visibility, capabilities }] }] }".into(),
            description: "Discover node-scoped and installed plugins across cluster devices on demand (use `device` to inspect one node or `query` to search by keyword).".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let local_device_id = self.device_id.clone();
        let registry = self.registry.clone();
        let p2p_node = self.node.clone();

        Box::pin(async move {
            let filter_device = args
                .get("device")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase());
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase());

            let matches_query = |plugin_id: &str, cap_name: &str, cap_desc: &str| -> bool {
                let Some(q) = &query else {
                    return true;
                };
                plugin_id.to_ascii_lowercase().contains(q)
                    || cap_name.to_ascii_lowercase().contains(q)
                    || cap_desc.to_ascii_lowercase().contains(q)
            };

            let mut nodes_out: Vec<Value> = Vec::new();

            let include_local = filter_device.as_deref().is_none_or(|d| {
                d == local_device_id.to_ascii_lowercase()
                    || p2p_node
                        .as_ref()
                        .is_some_and(|n| d == n.endpoint_id().to_ascii_lowercase())
            });
            if include_local {
                let local_plugins: Vec<Value> = registry
                    .list_registered_plugins()
                    .into_iter()
                    .filter_map(|p| {
                        let caps: Vec<Value> = p
                            .capabilities
                            .into_iter()
                            .filter(|c| matches_query(&p.plugin_id, &c.name, &c.description))
                            .map(|c| {
                                json!({
                                    "name": c.name,
                                    "description": c.description,
                                })
                            })
                            .collect();
                        if caps.is_empty() {
                            None
                        } else {
                            Some(json!({
                                "plugin_id": p.plugin_id,
                                "visibility": p.visibility,
                                "capabilities": caps,
                            }))
                        }
                    })
                    .collect();
                nodes_out.push(json!({
                    "device_id": local_device_id,
                    "label": local_device_id,
                    "online": true,
                    "plugins": local_plugins,
                }));
            }

            if let Some(node) = p2p_node {
                for dev in node.territory().list_devices() {
                    let matches_dev = filter_device.as_deref().is_none_or(|d| {
                        d == dev.label.to_ascii_lowercase()
                            || d == dev.device_id.to_ascii_lowercase()
                    });
                    if !matches_dev {
                        continue;
                    }
                    let target = match resolve_target_addr(&node, &dev.device_id) {
                        Ok(addr) => addr,
                        Err(_) => continue,
                    };
                    let resp = tokio::time::timeout(
                        std::time::Duration::from_secs(3),
                        node.call_peer(target, RpcRequest::GetCapabilities),
                    )
                    .await;
                    match resp {
                        Ok(Ok(RpcResponse::Capabilities {
                            device_id,
                            plugins,
                            ..
                        })) => {
                            let filtered: Vec<Value> = plugins
                                .into_iter()
                                .filter_map(|p| {
                                    let caps: Vec<Value> = p
                                        .capabilities
                                        .into_iter()
                                        .filter(|c| {
                                            matches_query(&p.plugin_id, &c.name, &c.description)
                                        })
                                        .map(|c| {
                                            json!({
                                                "name": c.name,
                                                "description": c.description,
                                            })
                                        })
                                        .collect();
                                    if caps.is_empty() {
                                        None
                                    } else {
                                        Some(json!({
                                            "plugin_id": p.plugin_id,
                                            "visibility": p.visibility,
                                            "capabilities": caps,
                                        }))
                                    }
                                })
                                .collect();
                            nodes_out.push(json!({
                                "device_id": device_id,
                                "label": dev.label,
                                "peer_id": dev.device_id,
                                "online": true,
                                "plugins": filtered,
                            }));
                        }
                        _ => {
                            nodes_out.push(json!({
                                "device_id": dev.label,
                                "label": dev.label,
                                "peer_id": dev.device_id,
                                "online": false,
                                "plugins": [],
                            }));
                        }
                    }
                }
            }

            Ok(json!({ "nodes": nodes_out }))
        })
    }
}

/// Registers `plugins.discover` for single-node setups (before P2P is attached).
pub fn register_plugin_discover_tool(
    registry: &PluginRegistry,
    device_id: impl Into<String>,
) -> Result<(), String> {
    registry.register_plugin(
        "core.discover",
        None,
        vec![Arc::new(PluginsDiscoverTool {
            device_id: device_id.into(),
            registry: registry.clone(),
            node: None,
        })],
    )?;
    Ok(())
}

/// Attaches transparent `device` parameter routing and registers `devices.list`
/// and cluster-wide `plugins.discover` on `PluginRegistry`.
pub fn attach_p2p_routing(registry: &PluginRegistry, node: P2pNode) -> Result<(), String> {
    registry.set_remote_router(Arc::new(IrohRemoteRouter::new(node.clone())));
    let _ = registry.unregister_plugin_all_scopes("core.discover");
    registry.register_plugin(
        CORE_P2P_PLUGIN_ID,
        None,
        vec![
            Arc::new(DevicesListTool { node: node.clone() }),
            Arc::new(PluginsDiscoverTool {
                device_id: node.device_id().to_string(),
                registry: registry.clone(),
                node: Some(node),
            }),
        ],
    )?;
    Ok(())
}
