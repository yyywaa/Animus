use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use iroh::dns::{BoxIter, DnsError, DnsResolver, NameserverConfig, Resolver, TxtRecordData};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl};
use tokio::sync::mpsc;

use crate::runtime::{BoxFuture, P2pRelayMode, P2pSettings, PluginRegistry, RuntimeStreamEvent};
use crate::storage::StoreHandle;

/// Callback handler mounted by `ApiState` so lightweight mobile/peer clients can
/// manage characters, inspect memory, and stream chat turns over Iroh QUIC.
pub trait ClientRpcHandler: Send + Sync {
    fn handle_call<'a>(
        &'a self,
        action: &'a str,
        payload_json: &'a str,
    ) -> BoxFuture<'a, Result<String, String>>;

    fn handle_chat_stream<'a>(
        &'a self,
        character_id: &'a str,
        content: &'a str,
        request_id: Option<uuid::Uuid>,
        event_tx: mpsc::Sender<RuntimeStreamEvent>,
    ) -> BoxFuture<'a, Result<(), String>>;
}

use super::identity::load_or_create_secret_key;
use super::peers::{AuthResult, PeerScope, PeerStore};
use super::protocol::{ANIMUS_RPC_ALPN, RpcRequest, RpcResponse};

const MAX_RPC_BYTES: usize = 16 * 1024 * 1024; // 16 MiB (fits base64-encoded 10 MiB images)

/// DNS resolver that delegates A/AAAA lookups to the OS resolver (`getaddrinfo`
/// via `tokio::net::lookup_host`) so VPN/TUN Fake-IP DNS and Private DNS work
/// reliably on macOS, Linux, Windows, and Android, falling back to DoH/public
/// nameservers for TXT records and error recovery.
#[derive(Debug)]
struct SystemDnsResolver {
    txt_fallback: DnsResolver,
}

impl SystemDnsResolver {
    fn new() -> Self {
        let txt_fallback = DnsResolver::builder()
            .add_nameserver_config(NameserverConfig::https(IpAddr::V4(Ipv4Addr::new(
                1, 1, 1, 1,
            ))))
            .add_nameserver_config(NameserverConfig::https(IpAddr::V4(Ipv4Addr::new(
                8, 8, 8, 8,
            ))))
            .add_nameserver_config(NameserverConfig::udp(IpAddr::V4(Ipv4Addr::new(
                223, 5, 5, 5,
            ))))
            .add_nameserver_config(NameserverConfig::udp(IpAddr::V4(Ipv4Addr::new(
                1, 1, 1, 1,
            ))))
            .add_nameserver_config(NameserverConfig::udp(IpAddr::V4(Ipv4Addr::new(
                8, 8, 8, 8,
            ))))
            .build();
        Self { txt_fallback }
    }
}

impl Resolver for SystemDnsResolver {
    fn lookup_ipv4(
        &self,
        host: String,
    ) -> Pin<Box<dyn Future<Output = Result<BoxIter<Ipv4Addr>, DnsError>> + Send + 'static>> {
        let fallback = self.txt_fallback.clone();
        Box::pin(async move {
            let clean = host.trim_end_matches('.').to_string();
            if let Ok(addrs) = tokio::net::lookup_host((clean.as_str(), 0u16)).await {
                let v4s: Vec<Ipv4Addr> = addrs
                    .filter_map(|sa| match sa {
                        SocketAddr::V4(v4) => Some(*v4.ip()),
                        SocketAddr::V6(_) => None,
                    })
                    .collect();
                if !v4s.is_empty() {
                    return Ok(Box::new(v4s.into_iter()) as BoxIter<Ipv4Addr>);
                }
            }
            let iter = fallback.lookup_ipv4(host, Duration::from_secs(5)).await?;
            let v4s: Vec<Ipv4Addr> = iter
                .filter_map(|ip| match ip {
                    IpAddr::V4(v4) => Some(v4),
                    IpAddr::V6(_) => None,
                })
                .collect();
            Ok(Box::new(v4s.into_iter()) as BoxIter<Ipv4Addr>)
        })
    }

    fn lookup_ipv6(
        &self,
        host: String,
    ) -> Pin<Box<dyn Future<Output = Result<BoxIter<Ipv6Addr>, DnsError>> + Send + 'static>> {
        let fallback = self.txt_fallback.clone();
        Box::pin(async move {
            let clean = host.trim_end_matches('.').to_string();
            if let Ok(addrs) = tokio::net::lookup_host((clean.as_str(), 0u16)).await {
                let v6s: Vec<Ipv6Addr> = addrs
                    .filter_map(|sa| match sa {
                        SocketAddr::V6(v6) => Some(*v6.ip()),
                        SocketAddr::V4(_) => None,
                    })
                    .collect();
                return Ok(Box::new(v6s.into_iter()) as BoxIter<Ipv6Addr>);
            }
            let iter = fallback.lookup_ipv6(host, Duration::from_secs(5)).await?;
            let v6s: Vec<Ipv6Addr> = iter
                .filter_map(|ip| match ip {
                    IpAddr::V6(v6) => Some(v6),
                    IpAddr::V4(_) => None,
                })
                .collect();
            Ok(Box::new(v6s.into_iter()) as BoxIter<Ipv6Addr>)
        })
    }

    fn lookup_txt(
        &self,
        host: String,
    ) -> Pin<Box<dyn Future<Output = Result<BoxIter<TxtRecordData>, DnsError>> + Send + 'static>> {
        let fallback = self.txt_fallback.clone();
        Box::pin(async move {
            let iter = fallback.lookup_txt(host, Duration::from_secs(5)).await?;
            let rows: Vec<TxtRecordData> = iter.collect();
            Ok(Box::new(rows.into_iter()) as BoxIter<TxtRecordData>)
        })
    }

    fn clear_cache(&self) {
        self.txt_fallback.clear_cache();
    }

    fn reset(&self) -> Box<dyn Resolver> {
        Box::new(SystemDnsResolver::new())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingNotification {
    pub from_peer_id: String,
    pub character_id: String,
    pub experience_id: Option<uuid::Uuid>,
    pub message: String,
}

/// Embedded Iroh P2P node handling authenticated QUIC RPCs between paired devices.
#[derive(Clone)]
pub struct P2pNode {
    endpoint: Endpoint,
    device_id: String,
    peers: PeerStore,
    client_handler: Arc<RwLock<Option<Arc<dyn ClientRpcHandler>>>>,
}

impl P2pNode {
    /// Starts an embedded Iroh endpoint using the persistent key at `key_path`.
    /// When `use_relays` is false (e.g., offline LAN or local tests), skips public relays.
    pub async fn start(
        device_id: impl Into<String>,
        key_path: &Path,
        peers: PeerStore,
        store: StoreHandle,
        plugins: PluginRegistry,
        notify_tx: Option<mpsc::Sender<IncomingNotification>>,
        use_relays: bool,
    ) -> Result<Self, String> {
        let settings = P2pSettings {
            relay_mode: if use_relays {
                P2pRelayMode::Default
            } else {
                P2pRelayMode::Disabled
            },
            relay_url: None,
            udp_port: None,
        };
        Self::start_with_settings(
            device_id, key_path, peers, store, plugins, notify_tx, &settings,
        )
        .await
    }

    /// Starts an embedded Iroh endpoint honoring full `P2pSettings` (custom
    /// self-hosted VPS relay URL and/or fixed UDP port).
    pub async fn start_with_settings(
        device_id: impl Into<String>,
        key_path: &Path,
        peers: PeerStore,
        store: StoreHandle,
        plugins: PluginRegistry,
        notify_tx: Option<mpsc::Sender<IncomingNotification>>,
        settings: &P2pSettings,
    ) -> Result<Self, String> {
        let device_id = device_id.into();
        let secret_key = load_or_create_secret_key(key_path)?;

        let mut builder = match settings.relay_mode {
            P2pRelayMode::Default => Endpoint::builder(presets::N0),
            P2pRelayMode::Disabled => {
                Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
            }
            P2pRelayMode::Custom => {
                let raw_url = settings
                    .relay_url
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        "p2p.relay_mode is `custom` but p2p.relay_url is empty".to_string()
                    })?;
                let parsed: RelayUrl = raw_url
                    .parse()
                    .map_err(|e| format!("invalid p2p.relay_url `{raw_url}`: {e}"))?;
                let relay_map = RelayMap::from(parsed);
                Endpoint::builder(presets::N0).relay_mode(RelayMode::Custom(relay_map))
            }
        };

        if let Some(port) = settings.udp_port {
            builder = builder
                .bind_addr(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))
                .map_err(|e| format!("failed to configure p2p.udp_port {port}: {e}"))?;
        }

        let endpoint = builder
            .dns_resolver(DnsResolver::custom(SystemDnsResolver::new()))
            .secret_key(secret_key)
            .alpns(vec![ANIMUS_RPC_ALPN.to_vec()])
            .bind()
            .await
            .map_err(|e| format!("failed to bind Iroh endpoint: {e}"))?;

        let accept_endpoint = endpoint.clone();
        let accept_device_id = device_id.clone();
        let accept_peers = peers.clone();
        let client_handler: Arc<RwLock<Option<Arc<dyn ClientRpcHandler>>>> =
            Arc::new(RwLock::new(None));
        let accept_client_handler = Arc::clone(&client_handler);

        tokio::spawn(async move {
            while let Some(incoming) = accept_endpoint.accept().await {
                let peers_c = accept_peers.clone();
                let store_c = store.clone();
                let plugins_c = plugins.clone();
                let device_c = accept_device_id.clone();
                let local_ep_id = accept_endpoint.id().to_string();
                let notify_c = notify_tx.clone();
                let handler_c = Arc::clone(&accept_client_handler);

                tokio::spawn(async move {
                    let Ok(Ok(conn)) =
                        tokio::time::timeout(Duration::from_secs(15), incoming).await
                    else {
                        return;
                    };
                    let remote_peer_id = conn.remote_id().to_string();
                    let Ok(Ok((mut send, mut recv))) =
                        tokio::time::timeout(Duration::from_secs(15), conn.accept_bi()).await
                    else {
                        return;
                    };

                    let parsed_req = match tokio::time::timeout(
                        Duration::from_secs(15),
                        recv.read_to_end(MAX_RPC_BYTES),
                    )
                    .await
                    {
                        Ok(Ok(raw)) => serde_json::from_slice::<RpcRequest>(&raw).map_err(|e| {
                            RpcResponse::Error {
                                code: "bad_request".to_string(),
                                message: format!("invalid RPC JSON: {e}"),
                            }
                        }),
                        Ok(Err(e)) => Err(RpcResponse::Error {
                            code: "bad_request".to_string(),
                            message: format!("failed to read RPC request: {e}"),
                        }),
                        Err(_) => Err(RpcResponse::Error {
                            code: "timeout".to_string(),
                            message: "RPC request read timed out".to_string(),
                        }),
                    };

                    if let Ok(RpcRequest::ClientChatStream {
                        character_id,
                        content,
                        request_id,
                    }) = &parsed_req
                    {
                        match peers_c.check_auth(&remote_peer_id, PeerScope::ClientChat) {
                            AuthResult::Allowed => {
                                let mounted = handler_c.read().ok().and_then(|g| g.clone());
                                if let Some(handler) = mounted {
                                    let (ev_tx, mut ev_rx) =
                                        mpsc::channel::<RuntimeStreamEvent>(64);
                                    let cid = character_id.clone();
                                    let msg = content.clone();
                                    let id = *request_id;
                                    let run_task = tokio::spawn(async move {
                                        if let Err(err) =
                                            handler.handle_chat_stream(&cid, &msg, id, ev_tx.clone()).await
                                        {
                                            let _ = ev_tx
                                                .send(RuntimeStreamEvent::Error { message: err })
                                                .await;
                                        }
                                    });
                                    while let Some(ev) = ev_rx.recv().await {
                                        if let Ok(mut line) = serde_json::to_string(&ev) {
                                            line.push('\n');
                                            if send.write_all(line.as_bytes()).await.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                    drop(ev_rx);
                                    let _ = run_task.await;
                                    let _ = send.finish();
                                    let _ = tokio::time::timeout(
                                        Duration::from_secs(30),
                                        conn.closed(),
                                    )
                                    .await;
                                    return;
                                } else {
                                    let err = RuntimeStreamEvent::Error {
                                        message: "client chat handler not mounted on this node"
                                            .to_string(),
                                    };
                                    if let Ok(mut line) = serde_json::to_string(&err) {
                                        line.push('\n');
                                        let _ = send.write_all(line.as_bytes()).await;
                                    }
                                    let _ = send.finish();
                                    let _ = tokio::time::timeout(
                                        Duration::from_secs(5),
                                        conn.closed(),
                                    )
                                    .await;
                                    return;
                                }
                            }
                            AuthResult::UnauthorizedPeer => {
                                let err = RuntimeStreamEvent::Error {
                                    message: format!(
                                        "unauthorized peer `{remote_peer_id}`: pair this device on the host node first"
                                    ),
                                };
                                if let Ok(mut line) = serde_json::to_string(&err) {
                                    line.push('\n');
                                    let _ = send.write_all(line.as_bytes()).await;
                                }
                                let _ = send.finish();
                                let _ = tokio::time::timeout(
                                    Duration::from_secs(5),
                                    conn.closed(),
                                )
                                .await;
                                return;
                            }
                            AuthResult::ForbiddenScope => {
                                let err = RuntimeStreamEvent::Error {
                                    message: format!(
                                        "forbidden: peer `{remote_peer_id}` lacks scope `ClientChat`"
                                    ),
                                };
                                if let Ok(mut line) = serde_json::to_string(&err) {
                                    line.push('\n');
                                    let _ = send.write_all(line.as_bytes()).await;
                                }
                                let _ = send.finish();
                                let _ = tokio::time::timeout(
                                    Duration::from_secs(5),
                                    conn.closed(),
                                )
                                .await;
                                return;
                            }
                        }
                    }

                    let response = match parsed_req {
                        Ok(req) => {
                            let mounted = handler_c.read().ok().and_then(|g| g.clone());
                            dispatch_request(
                                &remote_peer_id,
                                req,
                                &device_c,
                                &local_ep_id,
                                &peers_c,
                                &store_c,
                                &plugins_c,
                                notify_c.as_ref(),
                                mounted.as_deref(),
                            )
                            .await
                        }
                        Err(err_resp) => err_resp,
                    };

                    if let Ok(bytes) = serde_json::to_vec(&response) {
                        let _ = send.write_all(&bytes).await;
                    }
                    let _ = send.finish();
                    // Match client `call_peer` timeout (30s) so large remote image
                    // payloads (~13.3 MiB base64) finish draining over relays.
                    let _ = tokio::time::timeout(Duration::from_secs(30), conn.closed()).await;
                });
            }
        });

        Ok(Self {
            endpoint,
            device_id,
            peers,
            client_handler,
        })
    }

    pub fn set_client_handler(&self, handler: Arc<dyn ClientRpcHandler>) {
        if let Ok(mut guard) = self.client_handler.write() {
            *guard = Some(handler);
        }
    }

    pub fn endpoint_id(&self) -> String {
        self.endpoint.id().to_string()
    }

    pub fn endpoint_addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn peers(&self) -> &PeerStore {
        &self.peers
    }

    /// Dials a peer by `EndpointAddr` over Iroh QUIC and sends a single RPC.
    pub async fn call_peer(
        &self,
        target: EndpointAddr,
        request: RpcRequest,
    ) -> Result<RpcResponse, String> {
        tokio::time::timeout(Duration::from_secs(30), async {
            let conn = self
                .endpoint
                .connect(target, ANIMUS_RPC_ALPN)
                .await
                .map_err(|e| format!("failed to connect to peer: {e}"))?;

            let (mut send, mut recv) = conn
                .open_bi()
                .await
                .map_err(|e| format!("failed to open bidirectional QUIC stream: {e}"))?;

            let req_bytes =
                serde_json::to_vec(&request).map_err(|e| format!("serialize RPC request: {e}"))?;
            send.write_all(&req_bytes)
                .await
                .map_err(|e| format!("write RPC request: {e}"))?;
            send.finish()
                .map_err(|e| format!("finish RPC request stream: {e}"))?;

            let resp_bytes = recv
                .read_to_end(MAX_RPC_BYTES)
                .await
                .map_err(|e| format!("read RPC response: {e}"))?;

            let resp: RpcResponse = serde_json::from_slice(&resp_bytes)
                .map_err(|e| format!("parse RPC response: {e}"))?;

            conn.close(0u32.into(), b"done");
            Ok(resp)
        })
        .await
        .map_err(|_| "P2P RPC timed out after 30s".to_string())?
    }

    /// Read an unconfirmed tail from a paired device without committing it locally.
    pub async fn pull_paired_tail(
        &self,
        source: &str,
        character: &str,
        experience: uuid::Uuid,
        after_event_id: Option<uuid::Uuid>,
    ) -> Result<Vec<crate::core::EventEnvelope>, String> {
        let peer = self.peers.resolve(source).ok_or_else(|| format!("unknown paired device: {source}"))?;
        let id: iroh::EndpointId = peer.peer_id.parse().map_err(|_| "invalid paired endpoint ID")?;
        let addr = peer.endpoint_addr.unwrap_or_else(|| EndpointAddr::from(id));
        if addr.id != id {
            return Err("paired address does not match endpoint ID".into());
        }
        let request = RpcRequest::PullExperienceTail {
            character_id: character.to_owned(),
            experience_id: experience,
            after_event_id,
        };
        let response = tokio::time::timeout(std::time::Duration::from_secs(10), self.call_peer(addr, request))
            .await.map_err(|_| format!("source device {source} did not respond"))??;
        match response {
            RpcResponse::ExperienceTail { character_id, experience_id, events, provisional: true }
                if character_id == character && experience_id == experience
                    && events.iter().all(|event| event.character_id == character
                        && event.payload.experience_id() == Some(experience)) => Ok(events),
            RpcResponse::Error { code, message } => Err(format!("{source}: {code}: {message}")),
            _ => Err("unexpected experience tail from source".into()),
        }
    }

    pub async fn shutdown(self) {
        self.endpoint.close().await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_request(
    remote_peer_id: &str,
    request: RpcRequest,
    local_device_id: &str,
    local_endpoint_id: &str,
    peers: &PeerStore,
    store: &StoreHandle,
    plugins: &PluginRegistry,
    notify_tx: Option<&mpsc::Sender<IncomingNotification>>,
    client_handler: Option<&dyn ClientRpcHandler>,
) -> RpcResponse {
    match peers.check_auth(remote_peer_id, request.required_scope()) {
        AuthResult::Allowed => {}
        AuthResult::UnauthorizedPeer => {
            return RpcResponse::Error {
                code: "unauthorized".to_string(),
                message: format!("peer `{remote_peer_id}` is not paired"),
            };
        }
        AuthResult::ForbiddenScope => {
            return RpcResponse::Error {
                code: "forbidden".to_string(),
                message: format!(
                    "peer `{remote_peer_id}` lacks scope `{:?}`",
                    request.required_scope()
                ),
            };
        }
    }

    match request {
        RpcRequest::GetCapabilities => {
            let tools = plugins.list_specs(None).into_iter().map(|s| s.name).collect();
            let plugin_infos = plugins.list_registered_plugins();
            RpcResponse::Capabilities {
                device_id: local_device_id.to_string(),
                endpoint_id: local_endpoint_id.to_string(),
                tools,
                plugins: plugin_infos,
            }
        }
        RpcRequest::PullExperienceTail {
            character_id,
            experience_id,
            after_event_id,
        } => match store
            .load_experience_stream(&character_id, experience_id)
            .await
        {
            Ok(all) => {
                let events = match after_event_id {
                    None => all,
                    Some(anchor) => {
                        if let Some(pos) = all.iter().position(|e| e.event_id == anchor) {
                            all.into_iter().skip(pos + 1).collect()
                        } else {
                            all
                        }
                    }
                };
                RpcResponse::ExperienceTail {
                    character_id,
                    experience_id,
                    provisional: true,
                    events,
                }
            }
            Err(e) => RpcResponse::Error {
                code: "internal".to_string(),
                message: format!("failed to load experience stream: {e}"),
            },
        },
        RpcRequest::Notify {
            character_id,
            experience_id,
            message,
        } => {
            if let Some(tx) = notify_tx {
                let _ = tx
                    .send(IncomingNotification {
                        from_peer_id: remote_peer_id.to_string(),
                        character_id,
                        experience_id,
                        message,
                    })
                    .await;
            }
            RpcResponse::Ack { ok: true }
        }
        RpcRequest::InvokeTool {
            tool_name,
            arguments_json,
            character_id,
        } => {
            if matches!(
                tool_name.as_str(),
                "memory.update_recent" | "experience.create" | "experience.update"
            ) {
                return RpcResponse::Error {
                    code: "forbidden".to_string(),
                    message: format!("tool `{tool_name}` cannot be invoked remotely over P2P"),
                };
            }

            if matches!(tool_name.as_str(), "bash" | "write" | "edit" | "task_kill")
                && peers.check_auth(remote_peer_id, PeerScope::RpcShell) != AuthResult::Allowed
            {
                return RpcResponse::Error {
                    code: "forbidden".to_string(),
                    message: format!(
                        "peer `{remote_peer_id}` lacks elevated scope `RpcShell` for `{tool_name}`"
                    ),
                };
            }

            match serde_json::from_str::<serde_json::Value>(&arguments_json) {
                Ok(args) => {
                    if tool_name.starts_with("skill.") {
                        return RpcResponse::Error {
                            code: "forbidden".into(),
                            message: "Skills are character-local".into(),
                        };
                    }
                    let has_device_pivot = args
                        .as_object()
                        .and_then(|obj| obj.get("device"))
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.trim().is_empty());
                    if has_device_pivot {
                        return RpcResponse::Error {
                            code: "forbidden".to_string(),
                            message: "multi-hop P2P tool forwarding is not allowed".to_string(),
                        };
                    }

                    match plugins.invoke(&tool_name, args, character_id).await {
                        Ok(val) => RpcResponse::ToolOutput {
                            output_json: val.to_string(),
                        },
                        Err(err) => RpcResponse::Error {
                            code: "tool_error".to_string(),
                            message: err,
                        },
                    }
                }
                Err(e) => RpcResponse::Error {
                    code: "bad_request".to_string(),
                    message: format!("invalid arguments_json: {e}"),
                },
            }
        }
        RpcRequest::ClientCall {
            action,
            payload_json,
        } => {
            let Some(handler) = client_handler else {
                return RpcResponse::Error {
                    code: "unavailable".to_string(),
                    message: "client RPC handler not mounted on this node".to_string(),
                };
            };
            match handler.handle_call(&action, &payload_json).await {
                Ok(body_json) => RpcResponse::ClientJson { body_json },
                Err(message) => RpcResponse::Error {
                    code: "client_error".to_string(),
                    message,
                },
            }
        }
        RpcRequest::ClientChatStream { .. } => RpcResponse::Error {
            code: "bad_request".to_string(),
            message: "ClientChatStream must be handled on the streaming path".to_string(),
        },
    }
}
