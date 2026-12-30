use std::fs;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use animus_crypto::{
    CharacterAuthClaim, ClientFinish, ClientHello, DeviceTrustTier, PeerScope, PqAkeClient,
    PqAkeServer, SessionRecvCipher, SessionSendCipher, VerifiedPeer,
};
use iroh::dns::{BoxIter, DnsError, DnsResolver, NameserverConfig, Resolver, TxtRecordData};
use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::core::{CoreState, EventEnvelope, EventPayload};
use crate::runtime::{
    BoxFuture, CharacterConfig, P2pRelayMode, P2pSettings, PluginRegistry, RuntimeStreamEvent,
};
use crate::storage::{LocalVault, StoreHandle};

use super::identity::{P2pNodeIdentity, current_unix_ms, load_or_create_secret_key};
use super::protocol::{
    ANIMUS_PAIR_ALPN, ANIMUS_RPC_ALPN, MAX_RPC_BYTES, PairRequest, PairResponse, RpcRequest,
    RpcResponse, ServerHandshakeMessage, read_frame, read_frame_opt, write_frame,
};
use super::territory::{AuthResult, TerritoryPolicyStore};
use super::users::TrustedUserStore;

mod upload;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const CLAIM_RENEW_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

/// Verified identity of the remote peer established via 3-message PQ-AKE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerIdentity {
    pub user_id: String,
    pub device_id: String,
    pub tier: DeviceTrustTier,
}

impl From<&VerifiedPeer> for CallerIdentity {
    fn from(peer: &VerifiedPeer) -> Self {
        Self {
            user_id: peer.user_id.clone(),
            device_id: peer.device_id.clone(),
            tier: peer.tier,
        }
    }
}

/// Callback handler mounted by `ApiState` so authenticated lightweight/peer clients
/// can manage characters, inspect memory, and stream chat turns over Iroh QUIC.
pub trait ClientRpcHandler: Send + Sync {
    fn phone_subscription(&self, _owner: String) -> Option<mpsc::Receiver<String>> {
        None
    }

    fn resolve_character_uuid(&self, character_id: &str) -> Option<Uuid> {
        Uuid::parse_str(character_id).ok()
    }

    fn handle_call<'a>(
        &'a self,
        caller: &'a CallerIdentity,
        action: &'a str,
        payload_json: &'a str,
    ) -> BoxFuture<'a, Result<String, String>>;

    fn stream_attachment<'a>(
        &'a self, _caller: &'a CallerIdentity, _metadata: &'a serde_json::Value,
        _staged: Option<(&'a str, Uuid)>,
    ) -> BoxFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async { Err("Attachment handler unavailable".into()) })
    }

    fn handle_chat_stream<'a>(
        &'a self,
        caller: &'a CallerIdentity,
        character_uuid: Uuid,
        experience_id: Option<Uuid>,
        content: &'a str,
        request_id: Option<Uuid>,
        event_tx: mpsc::Sender<RuntimeStreamEvent>,
    ) -> BoxFuture<'a, Result<(), String>>;
}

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
    pub from_user_id: String,
    pub from_device_id: String,
    pub character_uuid: Uuid,
    pub experience_id: Option<Uuid>,
    pub message: String,
}

/// Embedded Iroh P2P node speaking `animus/rpc/2` with 3-message PQ-AKE,
/// `SessionCipher` frame encryption, and bilateral trust enforcement.
#[derive(Clone)]
pub struct P2pNode {
    endpoint: Endpoint,
    device_id: String,
    identity: P2pNodeIdentity,
    users: TrustedUserStore,
    territory: TerritoryPolicyStore,
    store: Option<StoreHandle>,
    vault: Option<Arc<RwLock<LocalVault>>>,
    characters_dir: Option<PathBuf>,
    client_handler: Arc<RwLock<Option<Arc<dyn ClientRpcHandler>>>>,
}

impl P2pNode {
    /// Starts an embedded Iroh endpoint using the persistent key at `key_path`.
    /// When `use_relays` is false (e.g., offline LAN or local tests), skips public relays.
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        device_id: impl Into<String>,
        key_path: &Path,
        identity: P2pNodeIdentity,
        users: TrustedUserStore,
        territory: TerritoryPolicyStore,
        store: Option<StoreHandle>,
        vault: Option<Arc<RwLock<LocalVault>>>,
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
            device_id, key_path, identity, users, territory, store, vault, plugins, notify_tx,
            &settings,
        )
        .await
    }

    /// Starts an embedded Iroh endpoint honoring full `P2pSettings` (custom
    /// self-hosted VPS relay URL and/or fixed UDP port).
    #[allow(clippy::too_many_arguments)]
    pub async fn start_with_settings(
        device_id: impl Into<String>,
        key_path: &Path,
        identity: P2pNodeIdentity,
        users: TrustedUserStore,
        territory: TerritoryPolicyStore,
        store: Option<StoreHandle>,
        vault: Option<Arc<RwLock<LocalVault>>>,
        plugins: PluginRegistry,
        notify_tx: Option<mpsc::Sender<IncomingNotification>>,
        settings: &P2pSettings,
    ) -> Result<Self, String> {
        let device_id = device_id.into();
        let secret_key = load_or_create_secret_key(key_path)?;
        let expected_ep_id = secret_key.public().to_string();
        if identity.delegation.device_id != expected_ep_id {
            return Err(format!(
                "DeviceDelegation.device_id `{}` does not match local EndpointId `{expected_ep_id}`",
                identity.delegation.device_id
            ));
        }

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
            .alpns(vec![ANIMUS_RPC_ALPN.to_vec(), ANIMUS_PAIR_ALPN.to_vec()])
            .bind()
            .await
            .map_err(|e| format!("failed to bind Iroh endpoint: {e}"))?;

        let characters_dir = key_path.parent().map(|p| p.join("characters"));
        let client_handler: Arc<RwLock<Option<Arc<dyn ClientRpcHandler>>>> =
            Arc::new(RwLock::new(None));

        let accept_ctx = ServerAcceptContext {
            uploads: upload::Active::default(),
            endpoint: endpoint.clone(),
            device_id: device_id.clone(),
            local_endpoint_id: endpoint.id().to_string(),
            identity: identity.clone(),
            users: users.clone(),
            territory: territory.clone(),
            store: store.clone(),
            characters_dir: characters_dir.clone(),
            plugins,
            notify_tx,
            client_handler: Arc::clone(&client_handler),
        };
        tokio::spawn(run_accept_loop(accept_ctx));

        Ok(Self {
            endpoint,
            device_id,
            identity,
            users,
            territory,
            store,
            vault,
            characters_dir,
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

    pub fn identity(&self) -> &P2pNodeIdentity {
        &self.identity
    }

    pub fn users(&self) -> &TrustedUserStore {
        &self.users
    }

    pub fn territory(&self) -> &TerritoryPolicyStore {
        &self.territory
    }

    /// Resolves a character reference (`character_uuid` or `character_id` slug)
    /// against UUID syntax, mounted `ClientRpcHandler`, or `<data_dir>/characters/*.json`
    /// without fabricating a `legacy_character_uuid` hash on slug mismatch.
    pub fn resolve_character_uuid(&self, raw: &str) -> Result<Uuid, String> {
        let handler = self.client_handler.read().ok().and_then(|g| g.clone());
        resolve_character_uuid_from_sources(raw, handler.as_deref(), self.characters_dir.as_deref())
    }

    /// Resolves the latest owner-signed [`CharacterAuthClaim`] for `character_uuid`,
    /// automatically renewing near-expiry claims if this node holds the owner's root signing key.
    pub async fn resolve_or_renew_auth_claim(
        &self,
        character_uuid: Uuid,
    ) -> Result<CharacterAuthClaim, String> {
        let Some(store) = &self.store else {
            return Err(
                "forbidden: cannot invoke remote tool without local ledger CharacterAuthClaim"
                    .to_string(),
            );
        };
        let core = store
            .load_core_state(character_uuid)
            .await
            .map_err(|e| format!("load character ledger for auth claim: {e}"))?;
        let Some(claim) = core.latest_auth_claim else {
            return Err(format!(
                "forbidden: character `{character_uuid}` has no owner-signed CharacterAuthClaim"
            ));
        };

        let now_ms = current_unix_ms();
        let needs_renew = claim
            .expires_at
            .is_some_and(|exp| now_ms >= exp.saturating_sub(CLAIM_RENEW_WINDOW_MS));
        let is_expired = claim.expires_at.is_some_and(|exp| now_ms >= exp);
        if !needs_renew {
            return Ok(claim);
        }

        if let Some(vault_arc) = &self.vault {
            let user_sk = {
                let guard = vault_arc
                    .read()
                    .map_err(|_| "vault lock poisoned".to_string())?;
                guard.user_signing_key().cloned()
            };
            if let Some(sk) = user_sk
                && sk.user_id() == core.policy.owner_user_id
                && core.policy.validate().is_ok()
            {
                let next_rev = core.policy_revision.saturating_add(1);
                let renewed = CharacterAuthClaim::sign_with_default_expiry(
                    &sk,
                    character_uuid,
                    next_rev,
                    core.policy.active_dek_version,
                    core.policy.sync_device_ids.clone(),
                    core.policy.territory_grants.clone(),
                    now_ms,
                )
                .map_err(|e| format!("renew CharacterAuthClaim: {e}"))?;
                let env = EventEnvelope::new(
                    Uuid::now_v7(),
                    character_uuid,
                    now_ms,
                    self.endpoint_id(),
                    EventPayload::CharacterPolicyUpdated {
                        policy: core.policy,
                        base_revision: core.policy_revision,
                        auth_claim: Some(renewed.clone()),
                    },
                )
                .map_err(|e| format!("build renewed CharacterPolicyUpdated: {e}"))?;
                store
                    .append_local(env)
                    .await
                    .map_err(|e| format!("persist renewed CharacterAuthClaim: {e}"))?;
                return Ok(renewed);
            }
        }

        if is_expired {
            return Err(format!(
                "forbidden: CharacterAuthClaim for `{character_uuid}` is expired and no root signing key is available for renewal"
            ));
        }
        Ok(claim)
    }

    /// Sends a single `animus/pair/1` ceremony request (`Claim` or `Poll`) to a host.
    pub async fn pair_with_peer(
        &self,
        target: EndpointAddr,
        request: PairRequest,
    ) -> Result<PairResponse, String> {
        let conn = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            self.endpoint.connect(target, ANIMUS_PAIR_ALPN),
        )
        .await
        .map_err(|_| "pair connect timeout".to_string())?
        .map_err(|e| format!("pair connect failed: {e}"))?;
        let (mut send, mut recv) = tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.open_bi())
            .await
            .map_err(|_| "pair open_bi timeout".to_string())?
            .map_err(|e| format!("pair open_bi failed: {e}"))?;
        let bytes = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
        write_frame(&mut send, &bytes)
            .await
            .map_err(|e| format!("pair write failed: {e}"))?;
        let _ = send.finish();
        let resp_bytes = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut recv, 64 * 1024))
            .await
            .map_err(|_| "pair read timeout".to_string())?
            .map_err(|e| format!("pair read failed: {e}"))?;
        let resp: PairResponse = serde_json::from_slice(&resp_bytes)
            .map_err(|e| format!("invalid pair response: {e}"))?;
        conn.close(0u32.into(), b"done");
        Ok(resp)
    }

    async fn open_authenticated_stream(
        &self,
        target: EndpointAddr,
    ) -> Result<
        (
            Connection,
            SendStream,
            RecvStream,
            SessionSendCipher,
            SessionRecvCipher,
            VerifiedPeer,
        ),
        String,
    > {
        let target_endpoint_id = target.id.to_string();
        let conn = self
            .endpoint
            .connect(target, ANIMUS_RPC_ALPN)
            .await
            .map_err(|e| format!("failed to connect to peer: {e}"))?;

        let (mut send, mut recv) = conn
            .open_bi()
            .await
            .map_err(|e| format!("failed to open bidirectional QUIC stream: {e}"))?;

        let (ake_client, client_hello) =
            PqAkeClient::initiate(self.identity.delegation.clone())
                .map_err(|e| format!("PQ-AKE initiate failed: {e}"))?;
        let ch_bytes = serde_json::to_vec(&client_hello)
            .map_err(|e| format!("serialize ClientHello: {e}"))?;
        write_frame(&mut send, &ch_bytes).await?;

        let sh_bytes = read_frame(&mut recv, MAX_RPC_BYTES).await?;
        let server_msg: ServerHandshakeMessage = serde_json::from_slice(&sh_bytes)
            .map_err(|e| format!("parse ServerHandshakeMessage: {e}"))?;
        let server_hello = match server_msg {
            ServerHandshakeMessage::ServerHello(sh) => sh,
            ServerHandshakeMessage::Error { code, message } => {
                conn.close(0u32.into(), b"handshake rejected");
                return Err(format!("{code}: {message}"));
            }
        };

        let (client_finish, cipher, verified_server) = ake_client
            .finish(
                &self.identity.device_sig_key,
                &target_endpoint_id,
                &server_hello,
                current_unix_ms(),
                |uid| self.users.lookup_verified_key(uid),
            )
            .map_err(|e| {
                conn.close(0u32.into(), b"server verification failed");
                format!("unauthorized: server PQ-AKE verification failed: {e}")
            })?;

        let cf_bytes = serde_json::to_vec(&client_finish)
            .map_err(|e| format!("serialize ClientFinish: {e}"))?;
        write_frame(&mut send, &cf_bytes).await?;

        let (send_cipher, recv_cipher) = cipher.split();
        Ok((conn, send, recv, send_cipher, recv_cipher, verified_server))
    }

    /// Dials a peer by `EndpointAddr` over Iroh QUIC (`animus/rpc/2`), executes the
    /// 3-message PQ-AKE handshake, and sends a single encrypted RPC frame.
    pub async fn call_peer(
        &self,
        target: EndpointAddr,
        request: RpcRequest,
    ) -> Result<RpcResponse, String> {
        self.call_verified(target, |_| Ok(request)).await
    }

    pub(crate) async fn call_verified(
        &self,
        target: EndpointAddr,
        build: impl FnOnce(&VerifiedPeer) -> Result<RpcRequest, String>,
    ) -> Result<RpcResponse, String> {
        tokio::time::timeout(Duration::from_secs(30), async {
            let (conn, mut send, mut recv, mut send_cipher, mut recv_cipher, peer) =
                self.open_authenticated_stream(target).await?;
            let request = build(&peer)?;

            let req_bytes = serde_json::to_vec(&request)
                .map_err(|e| format!("serialize RPC request: {e}"))?;
            let enc_req = send_cipher
                .encrypt_frame(&req_bytes)
                .map_err(|e| format!("encrypt RPC request frame: {e}"))?;
            write_frame(&mut send, &enc_req).await?;
            send.finish()
                .map_err(|e| format!("finish RPC request stream: {e}"))?;

            let enc_resp = read_frame(&mut recv, MAX_RPC_BYTES).await?;
            let resp_bytes = recv_cipher
                .decrypt_frame(&enc_resp)
                .map_err(|e| format!("decrypt RPC response frame: {e}"))?;
            let resp: RpcResponse = serde_json::from_slice(&resp_bytes)
                .map_err(|e| format!("parse RPC response: {e}"))?;

            conn.close(0u32.into(), b"done");
            Ok(resp)
        })
        .await
        .map_err(|_| "P2P RPC timed out after 30s".to_string())?
    }

    /// Opens an encrypted streaming chat turn (`RpcRequest::ClientChatStream`) over
    /// `animus/rpc/2` and yields decrypted [`RuntimeStreamEvent`]s.
    pub async fn call_chat_stream(
        &self,
        target: EndpointAddr,
        request: RpcRequest,
    ) -> Result<mpsc::Receiver<RuntimeStreamEvent>, String> {
        if !matches!(request, RpcRequest::ClientChatStream { .. }) {
            return Err("call_chat_stream requires RpcRequest::ClientChatStream".to_string());
        }

        let (conn, mut send, mut recv, mut send_cipher, mut recv_cipher, _) =
            tokio::time::timeout(Duration::from_secs(30), self.open_authenticated_stream(target))
                .await
                .map_err(|_| "P2P chat handshake timed out after 30s".to_string())??;

        let req_bytes = serde_json::to_vec(&request)
            .map_err(|e| format!("serialize ClientChatStream: {e}"))?;
        let enc_req = send_cipher
            .encrypt_frame(&req_bytes)
            .map_err(|e| format!("encrypt ClientChatStream frame: {e}"))?;
        write_frame(&mut send, &enc_req).await?;
        send.finish()
            .map_err(|e| format!("finish ClientChatStream request: {e}"))?;

        let (tx, rx) = mpsc::channel::<RuntimeStreamEvent>(64);
        tokio::spawn(async move {
            loop {
                match read_frame_opt(&mut recv, MAX_RPC_BYTES).await {
                    Ok(Some(enc_frame)) => match recv_cipher.decrypt_frame(&enc_frame) {
                        Ok(pt) => match serde_json::from_slice::<RuntimeStreamEvent>(&pt) {
                            Ok(ev) => {
                                if tx.send(ev).await.is_err() {
                                    break;
                                }
                            }
                            Err(e) => {
                                let _ = tx
                                    .send(RuntimeStreamEvent::Error {
                                        message: format!("invalid stream event JSON: {e}"),
                                    })
                                    .await;
                                break;
                            }
                        },
                        Err(e) => {
                            let _ = tx
                                .send(RuntimeStreamEvent::Error {
                                    message: format!("decrypt stream frame failed: {e}"),
                                })
                                .await;
                            break;
                        }
                    },
                    Ok(None) => break,
                    Err(e) => {
                        let _ = tx
                            .send(RuntimeStreamEvent::Error {
                                message: format!("read stream frame failed: {e}"),
                            })
                            .await;
                        break;
                    }
                }
            }
            conn.close(0u32.into(), b"done");
        });

        Ok(rx)
    }

    /// Send only the updated stream pointer, never the conversation.
    pub(crate) fn announce_activity(&self, state: &CoreState, experience_id: Uuid, tip: Uuid) {
        let character_uuid = state.character_uuid;
        for device in self.territory.list_devices() {
            if !state.policy.sync_device_ids.contains(&device.device_id)
                || device.device_id == self.endpoint_id()
            {
                continue;
            }
            let Ok(id) = device.device_id.parse::<iroh::EndpointId>() else {
                continue;
            };
            let addr = device
                .endpoint_addr
                .unwrap_or_else(|| EndpointAddr::from(id));
            if addr.id != id {
                continue;
            }
            let node = self.clone();
            let owner = state.policy.owner_user_id.clone();
            tokio::spawn(async move {
                let _ = node
                    .call_verified(addr, |peer| {
                        if peer.user_id != owner || peer.tier != DeviceTrustTier::FullTerritory {
                            return Err("activity is only shared with owned sync nodes".into());
                        }
                        Ok(RpcRequest::Notify {
                            character_uuid,
                            experience_id: Some(experience_id),
                            message: format!("activity:{tip}"),
                        })
                    })
                    .await;
            });
        }
    }

    pub async fn pull_paired_tail(
        &self,
        source: &str,
        character_uuid: Uuid,
        experience: Uuid,
        after_event_id: Option<Uuid>,
    ) -> Result<Vec<EventEnvelope>, String> {
        let device = self
            .territory
            .resolve_device(source)
            .ok_or_else(|| format!("unknown device: {source}"))?;
        let id: iroh::EndpointId = device
            .device_id
            .parse()
            .map_err(|_| "invalid paired endpoint ID")?;
        let addr = device.endpoint_addr.unwrap_or_else(|| EndpointAddr::from(id));
        if addr.id != id {
            return Err("paired address does not match endpoint ID".into());
        }
        let request = RpcRequest::PullExperienceTail {
            character_uuid,
            experience_id: experience,
            after_event_id,
        };
        let response = tokio::time::timeout(
            Duration::from_secs(10),
            self.call_peer(addr, request),
        )
        .await
        .map_err(|_| format!("source device {source} did not respond"))??;
        match response {
            RpcResponse::ExperienceTail {
                character_uuid: resp_cid,
                experience_id,
                events,
                provisional: true,
            } if resp_cid == character_uuid
                && experience_id == experience
                && events.iter().all(|event| {
                    event.character_uuid == character_uuid
                        && event.payload.experience_id() == Some(experience)
                }) =>
            {
                Ok(events)
            }
            RpcResponse::Error { code, message } => Err(format!("{source}: {code}: {message}")),
            _ => Err("unexpected experience tail from source".into()),
        }
    }

    pub async fn shutdown(self) {
        self.endpoint.close().await;
    }
}

#[derive(Clone)]
struct ServerAcceptContext {
    uploads: upload::Active,
    endpoint: Endpoint,
    device_id: String,
    local_endpoint_id: String,
    identity: P2pNodeIdentity,
    users: TrustedUserStore,
    territory: TerritoryPolicyStore,
    store: Option<StoreHandle>,
    characters_dir: Option<PathBuf>,
    plugins: PluginRegistry,
    notify_tx: Option<mpsc::Sender<IncomingNotification>>,
    client_handler: Arc<RwLock<Option<Arc<dyn ClientRpcHandler>>>>,
}

async fn run_accept_loop(ctx: ServerAcceptContext) {
    while let Some(incoming) = ctx.endpoint.accept().await {
        let conn_ctx = ctx.clone();
        tokio::spawn(async move {
            handle_incoming_connection(conn_ctx, incoming).await;
        });
    }
}

async fn handle_pair_connection(
    ctx: &ServerAcceptContext,
    conn: iroh::endpoint::Connection,
    remote_endpoint_id: &str,
) {
    let Ok(Ok((mut send, mut recv))) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.accept_bi()).await
    else {
        return;
    };
    let Ok(Ok(req_bytes)) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut recv, 64 * 1024)).await
    else {
        return;
    };
    let resp = match serde_json::from_slice::<PairRequest>(&req_bytes) {
        Ok(PairRequest::Claim {
            token,
            label,
            device_sig_pk,
            device_kem_pk,
        }) => {
            let candidate = super::territory::PairingCandidate {
                device_id: remote_endpoint_id.to_string(),
                label,
                device_sig_pk,
                device_kem_pk,
            };
            if ctx.territory.claim_invite(token, candidate) {
                PairResponse::Pending
            } else {
                PairResponse::Rejected {
                    reason: "Invalid, used, or expired invitation".into(),
                }
            }
        }
        Ok(PairRequest::Poll { token }) => ctx.territory.poll_invite(token, remote_endpoint_id),
        Err(_) => PairResponse::Rejected {
            reason: "Malformed pairing request".into(),
        },
    };
    if let Ok(bytes) = serde_json::to_vec(&resp) {
        let _ = write_frame(&mut send, &bytes).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    }
}

async fn handle_incoming_connection(ctx: ServerAcceptContext, incoming: iroh::endpoint::Incoming) {
    let Ok(Ok(conn)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, incoming).await else {
        return;
    };
    let remote_endpoint_id = conn.remote_id().to_string();
    if conn.alpn() == ANIMUS_PAIR_ALPN {
        handle_pair_connection(&ctx, conn, &remote_endpoint_id).await;
        return;
    }
    // Keep the connection alive independently of any one stream. Bound the
    // number of concurrent handshakes and requests admitted per connection.
    let slots = Arc::new(tokio::sync::Semaphore::new(8));
    loop {
        let Ok(slot) = slots.clone().acquire_owned().await else { break };
        let Ok((send, recv)) = conn.accept_bi().await else { break };
        let ctx = ctx.clone();
        let remote = remote_endpoint_id.clone();
        tokio::spawn(async move {
            let _slot = slot;
            handle_rpc_stream(ctx, remote, send, recv).await;
        });
    }
}

async fn handle_rpc_stream(
    ctx: ServerAcceptContext,
    remote_endpoint_id: String,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    // 1. Read ClientHello and respond with ServerHello (or unauthenticated handshake error).
    let ch_bytes = match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut recv, MAX_RPC_BYTES)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(e)) => {
            send_handshake_error(&mut send, "bad_request", format!("read ClientHello failed: {e}")).await;
            return;
        }
        Err(_) => {
            send_handshake_error(&mut send, "timeout", "ClientHello timed out".into()).await;
            return;
        }
    };
    let client_hello: ClientHello = match serde_json::from_slice(&ch_bytes) {
        Ok(ch) => ch,
        Err(e) => {
            send_handshake_error(&mut send, "bad_request", format!("invalid ClientHello: {e}")).await;
            return;
        }
    };

    let (ake_server, server_hello) = match PqAkeServer::respond(
        ctx.identity.delegation.clone(),
        &ctx.identity.device_sig_key,
        &remote_endpoint_id,
        &client_hello,
        current_unix_ms(),
        |uid| ctx.users.lookup_verified_key(uid),
    ) {
        Ok(pair) => pair,
        Err(e) => {
            send_handshake_error(
                &mut send,
                "unauthorized",
                format!("unauthorized: PQ-AKE rejected peer `{remote_endpoint_id}`: {e}"),
            )
            .await;
            return;
        }
    };

    // Optional transport hint only. Older readers ignore this field. Each
    // stream still needs its own verified delegation and fresh cipher pair.
    let Ok(mut hello) = serde_json::to_value(ServerHandshakeMessage::ServerHello(server_hello)) else {
        return;
    };
    hello["multiplex"] = serde_json::Value::Bool(true);
    let Ok(sh_bytes) = serde_json::to_vec(&hello) else {
        return;
    };
    if write_frame(&mut send, &sh_bytes).await.is_err() {
        return;
    }

    // 2. Read ClientFinish, verify key-confirmation MAC + client transcript signature.
    let Ok(Ok(cf_bytes)) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut recv, MAX_RPC_BYTES)).await
    else {
        return;
    };
    let Ok(client_finish) = serde_json::from_slice::<ClientFinish>(&cf_bytes) else {
        return;
    };
    let Ok((server_cipher, verified_peer)) = ake_server.complete(&client_finish) else {
        return;
    };
    let (mut send_cipher, mut recv_cipher) = server_cipher.split();
    let caller = CallerIdentity::from(&verified_peer);

    // 3. Read & decrypt application RPC request frame.
    let Ok(Ok(enc_req)) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut recv, MAX_RPC_BYTES)).await
    else {
        return;
    };
    let Ok(req_bytes) = recv_cipher.decrypt_frame(&enc_req) else {
        return;
    };

    let parsed_req = serde_json::from_slice::<RpcRequest>(&req_bytes).map_err(|e| RpcResponse::Error {
        code: "bad_request".to_string(),
        message: format!("invalid RPC JSON: {e}"),
    });

    if let Ok(RpcRequest::FileUploadStream { metadata }) = parsed_req {
        upload::receive(&ctx, &caller, metadata, &mut recv, &mut send, recv_cipher, send_cipher).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(30), send.stopped()).await;
        return;
    }

    if let Ok(RpcRequest::ClientChatStream {
        request_id,
        character_uuid,
        experience_id,
        content,
    }) = parsed_req
    {
        handle_chat_stream_request(
            &ctx,
            &caller,
            character_uuid,
            experience_id,
            content,
            request_id,
            &mut send,
            &mut send_cipher,
        )
        .await;
        return;
    }

    if let Ok(RpcRequest::ClientCall { action, payload_json }) = &parsed_req
        && action == "phone_wait_updates"
        && serde_json::from_str::<serde_json::Value>(payload_json)
            .is_ok_and(|p| p["subscribe"] == true)
    {
        let allowed = || phone_action_scope_allowed(
            &ctx.territory, &caller.user_id, &caller.device_id, action, PeerScope::ClientChat,
        );
        let mounted = ctx.client_handler.read().ok().and_then(|g| g.clone());
        if allowed() && let Some(mut updates) = mounted
            .and_then(|h| h.phone_subscription(caller.user_id.clone()))
        {
            while let Some(body_json) = updates.recv().await {
                if !allowed() { break }
                let response = RpcResponse::ClientJson { body_json };
                let Ok(bytes) = serde_json::to_vec(&response) else { break };
                let Ok(frame) = send_cipher.encrypt_frame(&bytes) else { break };
                if !matches!(tokio::time::timeout(
                    HANDSHAKE_TIMEOUT, write_frame(&mut send, &frame)
                ).await, Ok(Ok(_))) { break }
            }
            let _ = send.finish();
            return;
        }
    }

    let response = match parsed_req {
        Ok(req) => {
            let mounted = ctx.client_handler.read().ok().and_then(|g| g.clone());
            dispatch_request(&ctx, &caller, req, mounted.as_deref()).await
        }
        Err(err_resp) => err_resp,
    };

    if let Ok(bytes) = serde_json::to_vec(&response)
        && let Ok(enc) = send_cipher.encrypt_frame(&bytes)
    {
        let _ = write_frame(&mut send, &enc).await;
    }
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(30), send.stopped()).await;
}

async fn send_handshake_error(
    send: &mut SendStream,
    code: &str,
    message: String,
) {
    if let Ok(bytes) = serde_json::to_vec(&ServerHandshakeMessage::Error {
        code: code.to_string(),
        message,
    }) {
        let _ = write_frame(send, &bytes).await;
    }
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
}

#[allow(clippy::too_many_arguments)]
async fn handle_chat_stream_request(
    ctx: &ServerAcceptContext,
    caller: &CallerIdentity,
    character_uuid: Uuid,
    experience_id: Option<Uuid>,
    content: String,
    request_id: Option<Uuid>,
    send: &mut SendStream,
    send_cipher: &mut SessionSendCipher,
) {
    let owner_uid = resolve_character_owner(ctx.store.as_ref(), character_uuid).await;
    if ctx.territory.check_character_scope(
        &caller.user_id,
        &caller.device_id,
        character_uuid,
        owner_uid.as_deref(),
        PeerScope::ClientChat,
    ) != AuthResult::Allowed
    {
        send_encrypted_stream_error(
            send,
            send_cipher,
            format!(
                "forbidden: territory policy denies `client_chat` for user `{}` / device `{}` on character `{character_uuid}`",
                caller.user_id, caller.device_id
            ),
        )
        .await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
        return;
    }

    let mounted = ctx.client_handler.read().ok().and_then(|g| g.clone());
    let Some(handler) = mounted else {
        send_encrypted_stream_error(
            send,
            send_cipher,
            "client chat handler not mounted on this node".to_string(),
        )
        .await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
        return;
    };

    let (ev_tx, mut ev_rx) = mpsc::channel::<RuntimeStreamEvent>(64);
    let caller_owned = caller.clone();
    let run_task = tokio::spawn(async move {
        if let Err(err) = handler
            .handle_chat_stream(
                &caller_owned,
                character_uuid,
                experience_id,
                &content,
                request_id,
                ev_tx.clone(),
            )
            .await
        {
            let _ = ev_tx
                .send(RuntimeStreamEvent::Error { message: err })
                .await;
        }
    });

    while let Some(ev) = ev_rx.recv().await {
        let Ok(pt) = serde_json::to_vec(&ev) else {
            continue;
        };
        let Ok(enc) = send_cipher.encrypt_frame(&pt) else {
            break;
        };
        if write_frame(send, &enc).await.is_err() {
            break;
        }
    }
    drop(ev_rx);
    let _ = run_task.await;
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(30), send.stopped()).await;
}

async fn send_encrypted_stream_error(
    send: &mut SendStream,
    send_cipher: &mut SessionSendCipher,
    message: String,
) {
    let ev = RuntimeStreamEvent::Error { message };
    if let Ok(pt) = serde_json::to_vec(&ev)
        && let Ok(enc) = send_cipher.encrypt_frame(&pt)
    {
        let _ = write_frame(send, &enc).await;
    }
}

async fn dispatch_request(
    ctx: &ServerAcceptContext,
    caller: &CallerIdentity,
    request: RpcRequest,
    client_handler: Option<&dyn ClientRpcHandler>,
) -> RpcResponse {
    match request {
        RpcRequest::SendFile { name, data } => {
            if ctx.territory.check_user_device_scope(
                &caller.user_id,
                &caller.device_id,
                PeerScope::FileReceive,
            ) != AuthResult::Allowed
            {
                return forbidden_scope_resp(caller, PeerScope::FileReceive);
            }
            let Some(content) = crate::network::routes_files::decode_file(&name, &data) else {
                return RpcResponse::Error {
                    code: "invalid_file".into(),
                    message: "Invalid name or file larger than 1 MiB".into(),
                };
            };
            let Some(store) = ctx.store.as_ref() else {
                return RpcResponse::Error {
                    code: "storage".into(),
                    message: "Local store unavailable".into(),
                };
            };
            match store
                .receive_file(caller.device_id.clone(), name, content)
                .await
            {
                Ok(true) => RpcResponse::Ack { ok: true },
                Ok(false) => RpcResponse::Error {
                    code: "full".into(),
                    message: "File inbox full".into(),
                },
                Err(_) => RpcResponse::Error {
                    code: "storage".into(),
                    message: "Unable to store file".into(),
                },
            }
        }

        // Only the authenticated caller's own grants, even without device discovery.
        RpcRequest::GetMyGrants => RpcResponse::MyGrants {
            scopes: ctx.territory.device_grants(&caller.user_id, &caller.device_id),
        },
        RpcRequest::GetCapabilities => {
            if ctx.territory.check_user_device_scope(
                &caller.user_id,
                &caller.device_id,
                PeerScope::Capabilities,
            ) != AuthResult::Allowed
            {
                return forbidden_scope_resp(caller, PeerScope::Capabilities);
            }
            let tools = ctx.plugins.list_specs(None).into_iter().map(|s| s.name).collect();
            let plugin_infos = ctx.plugins.list_registered_plugins();
            RpcResponse::Capabilities {
                device_id: ctx.device_id.clone(),
                endpoint_id: ctx.local_endpoint_id.clone(),
                tools,
                plugins: plugin_infos,
            }
        }

        RpcRequest::PullExperienceTail {
            character_uuid,
            experience_id,
            after_event_id,
        } => {
            let Some(store) = &ctx.store else {
                return RpcResponse::Error {
                    code: "unavailable".to_string(),
                    message: "no ledger mounted on this node".to_string(),
                };
            };

            let core = match store.load_core_state(character_uuid).await {
                Ok(evs) => evs,
                Err(e) => {
                    return RpcResponse::Error {
                        code: "internal".to_string(),
                        message: format!("failed to load character ledger: {e}"),
                    };
                }
            };
            let owner_uid = (!core.policy.owner_user_id.is_empty())
                .then_some(core.policy.owner_user_id.as_str());
            if ctx.territory.check_character_scope(
                &caller.user_id,
                &caller.device_id,
                character_uuid,
                owner_uid,
                PeerScope::ExperiencePull,
            ) != AuthResult::Allowed
            {
                return forbidden_scope_resp(caller, PeerScope::ExperiencePull);
            }
            let visible = core
                .experiences
                .get(&experience_id)
                .is_some_and(|exp| exp.is_visible_to(&caller.user_id, &core.policy));
            if !visible {
                return RpcResponse::Error {
                    code: "forbidden".to_string(),
                    message: format!(
                        "forbidden: experience `{experience_id}` of character `{character_uuid}` is not visible to `{}`",
                        caller.user_id
                    ),
                };
            }

            match store
                .load_experience_stream(&character_uuid.to_string(), experience_id)
                .await
            {
                Ok(all) => {
                    let mut visible_events = all;
                    core.retain_visible_stream(&mut visible_events);
                    let tail = match after_event_id {
                        None => visible_events,
                        Some(anchor) => {
                            if let Some(pos) =
                                visible_events.iter().position(|e| e.event_id == anchor)
                            {
                                visible_events.into_iter().skip(pos + 1).collect()
                            } else {
                                visible_events
                            }
                        }
                    };
                    RpcResponse::ExperienceTail {
                        character_uuid,
                        experience_id,
                        provisional: true,
                        events: tail,
                    }
                }
                Err(e) => RpcResponse::Error {
                    code: "internal".to_string(),
                    message: format!("failed to load experience stream: {e}"),
                },
            }
        }

        RpcRequest::Notify {
            character_uuid,
            experience_id,
            message,
        } => {
            let mut owner_uid: Option<String> = None;
            let mut visible_to_caller = true;
            if let Some(store) = &ctx.store
                && let Ok(core) = store.load_core_state(character_uuid).await
            {
                if !core.policy.owner_user_id.is_empty() {
                    owner_uid = Some(core.policy.owner_user_id.clone());
                    visible_to_caller = core.policy.is_visible_user(&caller.user_id);
                }
            }

            if ctx.territory.check_character_scope(
                &caller.user_id,
                &caller.device_id,
                character_uuid,
                owner_uid.as_deref(),
                PeerScope::Notify,
            ) != AuthResult::Allowed
            {
                return forbidden_scope_resp(caller, PeerScope::Notify);
            }

            if !visible_to_caller {
                return RpcResponse::Error {
                    code: "forbidden".to_string(),
                    message: format!(
                        "forbidden: user `{}` cannot notify character `{character_uuid}`",
                        caller.user_id
                    ),
                };
            }

            if let Some(tx) = &ctx.notify_tx {
                let _ = tx
                    .send(IncomingNotification {
                        from_user_id: caller.user_id.clone(),
                        from_device_id: caller.device_id.clone(),
                        character_uuid,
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
            character_uuid,
            auth_claim,
        } => {
            if tool_name == "artifact.publish" {
                return RpcResponse::Error {
                    code: "forbidden".into(),
                    message: "Local publication only".into(),
                };
            }
            dispatch_invoke_tool(
                ctx,
                caller,
                &tool_name,
                &arguments_json,
                character_uuid,
                auth_claim,
            )
            .await
        }

        RpcRequest::ClientCall {
            action,
            payload_json,
        } => dispatch_client_call(ctx, caller, &action, &payload_json, client_handler).await,

        RpcRequest::FileUploadStream { .. } | RpcRequest::ClientChatStream { .. } => RpcResponse::Error {
            code: "bad_request".to_string(),
            message: "Stream request must be handled on the streaming path".to_string(),
        },
    }
}

async fn dispatch_invoke_tool(
    ctx: &ServerAcceptContext,
    caller: &CallerIdentity,
    tool_name: &str,
    arguments_json: &str,
    character_uuid: Uuid,
    auth_claim: Option<CharacterAuthClaim>,
) -> RpcResponse {
    if tool_name.starts_with("memory.")
        || tool_name.starts_with("experience.")
        || tool_name.starts_with("wake.")
        || matches!(
            tool_name,
            "plugins.reload" | "devices.list" | "plugins.discover"
        )
    {
        return RpcResponse::Error {
            code: "forbidden".to_string(),
            message: format!("forbidden: tool `{tool_name}` cannot be invoked remotely over P2P"),
        };
    }

    let Some(claim) = auth_claim else {
        return RpcResponse::Error {
            code: "forbidden".to_string(),
            message: "forbidden: missing CharacterAuthClaim for InvokeTool".to_string(),
        };
    };

    if claim.character_uuid != character_uuid {
        return RpcResponse::Error {
            code: "forbidden".to_string(),
            message: format!(
                "forbidden: CharacterAuthClaim character_uuid `{}` does not match `{character_uuid}`",
                claim.character_uuid
            ),
        };
    }
    if claim.owner_user_id != caller.user_id {
        return RpcResponse::Error {
            code: "forbidden".to_string(),
            message: format!(
                "forbidden: caller user_id `{}` does not match CharacterAuthClaim owner `{}`",
                caller.user_id, claim.owner_user_id
            ),
        };
    }

    let now_ms = current_unix_ms();
    if let Err(reason) = ctx.territory.check_bilateral_tool_auth(
        &ctx.local_endpoint_id,
        &claim,
        &caller.device_id,
        PeerScope::RpcTool,
        &ctx.users,
        now_ms,
    ) {
        return RpcResponse::Error {
            code: "forbidden".to_string(),
            message: reason,
        };
    }

    if matches!(tool_name, "bash" | "write" | "edit" | "task.kill")
        && let Err(reason) = ctx.territory.check_bilateral_tool_auth(
            &ctx.local_endpoint_id,
            &claim,
            &caller.device_id,
            PeerScope::RpcShell,
            &ctx.users,
            now_ms,
        )
    {
        return RpcResponse::Error {
            code: "forbidden".to_string(),
            message: reason,
        };
    }

    match serde_json::from_str::<serde_json::Value>(arguments_json) {
        Ok(args) => {
            if tool_name.starts_with("skill.") {
                return RpcResponse::Error {
                    code: "forbidden".to_string(),
                    message: "forbidden: skills are character-local and cannot be accessed over generic P2P RPC".to_string(),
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
                    message: "forbidden: multi-hop P2P tool forwarding is not allowed".to_string(),
                };
            }

            let mut plugins = ctx.plugins.clone();
            if crate::runtime::tools::desktop::is_desktop_tool(tool_name) {
                // A different trusted user may also sign a claim for this UUID.
                // Only the locally hosted character's owner can use its grant.
                let owner_matches = match &ctx.store {
                    Some(store) => store.load_core_state(character_uuid).await.is_ok_and(|core| {
                        core.policy.owner_user_id == caller.user_id
                    }),
                    None => false,
                };
                if !owner_matches {
                    return RpcResponse::Error {
                        code: "forbidden".into(),
                        message: "desktop sharing requires the hosted character owner".into(),
                    };
                }
                plugins = plugins.with_desktop_actor(character_uuid);
            }
            match plugins.invoke(tool_name, args, Some(character_uuid.to_string()))
                .await
            {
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

async fn dispatch_client_call(
    ctx: &ServerAcceptContext,
    caller: &CallerIdentity,
    action: &str,
    payload_json: &str,
    client_handler: Option<&dyn ClientRpcHandler>,
) -> RpcResponse {
    let required = RpcRequest::ClientCall {
        action: action.to_string(),
        payload_json: String::new(),
    }
    .required_scope();

    let is_known_read_action = matches!(
        action,
        "get_node_info"
            | "list_characters"
            | "get_active_stream"
            | "get_experience_stream"
            | "list_experiences"
            | "accept_mobile_chat"
            | "get_memory"
            | "list_inbox"
            | "read_inbox"
            | "wait_inbox"
            | "file_upload"
            | "file_offers"
            | "file_download"
            | "phone_list_chats"
            | "phone_create_group"
            | "phone_get_chat"
            | "phone_send_message"
            | "phone_upload_attachment"
            | "phone_mark_read"
            | "phone_set_policy"
            | "phone_manage_group"
            | "phone_list_approvals"
            | "phone_resolve_approval"
            | "phone_wait_updates"
    );
    let is_admin_mutation = matches!(
        action,
        "put_memory"
            | "create_character"
            | "patch_character"
            | "delete_character"
            | "trigger_compact"
            | "trigger_dream"
            | "update_character_policy"
            | "update_policy"
            | "update_group_members"
            | "update_participants"
            | "rotate_dek"
            | "phone_deliver_invite"
    );
    let is_phone_action = matches!(
        action,
        "phone_list_chats"
            | "phone_create_group"
            | "phone_get_chat"
            | "phone_send_message"
            | "phone_upload_attachment"
            | "phone_mark_read"
            | "phone_set_policy"
            | "phone_manage_group"
            | "phone_list_approvals"
            | "phone_resolve_approval"
            | "phone_wait_updates"
            | "phone_deliver_invite"
    );

    if caller.tier != DeviceTrustTier::FullTerritory && (is_admin_mutation || !is_known_read_action)
    {
        return RpcResponse::Error {
            code: "forbidden".to_string(),
            message: format!(
                "forbidden: StandardDevice delegation cannot invoke admin or policy action `{action}`"
            ),
        };
    }

    if matches!(action, "plugin_center" | "plugin_route" | "plugin_qq_step")
        && (caller.user_id != ctx.identity.delegation.user_id
            || ctx.identity.delegation.tier != DeviceTrustTier::FullTerritory)
    {
        return forbidden_scope_resp(caller, required);
    }

    if is_phone_action {
        if !phone_action_scope_allowed(
            &ctx.territory,
            &caller.user_id,
            &caller.device_id,
            action,
            required,
        ) {
            if action == "phone_upload_attachment" {
                return RpcResponse::Error {
                    code: "forbidden".into(),
                    message: "Chat attachments require client_chat and file_receive".into(),
                };
            }
            return forbidden_scope_resp(caller, required);
        }
    } else if matches!(
        action,
        "get_node_info"
            | "list_characters"
            | "create_character"
            | "plugin_center"
            | "plugin_route"
            | "plugin_qq_step"
    ) {
        if ctx.territory.check_user_device_scope(&caller.user_id, &caller.device_id, required)
            != AuthResult::Allowed
        {
            return forbidden_scope_resp(caller, required);
        }
    } else {
        let char_uuid = match extract_character_uuid_from_payload(
            payload_json,
            client_handler,
            ctx.characters_dir.as_deref(),
        ) {
            Ok(id) => id,
            Err(PayloadUuidError::BadRequest(msg)) => {
                return RpcResponse::Error {
                    code: "bad_request".to_string(),
                    message: msg,
                };
            }
            Err(PayloadUuidError::UnknownCharacter(msg)) => {
                return RpcResponse::Error {
                    code: "forbidden".to_string(),
                    message: msg,
                };
            }
        };
        // Initial install has no local ledger. The handler verifies the signed
        // owner claim before persisting anything.
        let owner_uid = if action == "install_character" {
            Some(caller.user_id.clone())
        } else {
            resolve_character_owner(ctx.store.as_ref(), char_uuid).await
        };
        if ctx.territory.check_character_scope(
            &caller.user_id,
            &caller.device_id,
            char_uuid,
            owner_uid.as_deref(),
            required,
        ) != AuthResult::Allowed
        {
            return forbidden_scope_resp(caller, required);
        }
    }

    if matches!(action, "file_upload" | "file_offers" | "file_download") {
        if ctx.territory.check_user_device_scope(
            &caller.user_id,
            &caller.device_id,
            required,
        ) != AuthResult::Allowed
        {
            return forbidden_scope_resp(caller, required);
        }
        let Some(store) = ctx.store.as_ref() else {
            return RpcResponse::Error {
                code: "storage".into(),
                message: "Local store unavailable".into(),
            };
        };
        return match crate::network::routes_files::remote(
            store,
            &caller.device_id,
            action,
            payload_json,
        )
        .await
        {
            Ok(data) => RpcResponse::ClientJson {
                body_json: data.to_string(),
            },
            Err(message) => RpcResponse::Error {
                code: "transfer".into(),
                message,
            },
        };
    }

    let Some(handler) = client_handler else {
        return RpcResponse::Error {
            code: "unavailable".to_string(),
            message: "client RPC handler not mounted on this node".to_string(),
        };
    };

    match handler.handle_call(caller, action, payload_json).await {
        Ok(body_json) => RpcResponse::ClientJson { body_json },
        Err(message) => {
            let code = if message.starts_with("forbidden") {
                "forbidden"
            } else if message.starts_with("unauthorized") {
                "unauthorized"
            } else {
                "client_error"
            };
            RpcResponse::Error {
                code: code.to_string(),
                message,
            }
        }
    }
}

enum PayloadUuidError {
    BadRequest(String),
    UnknownCharacter(String),
}

fn extract_character_uuid_from_payload(
    payload_json: &str,
    handler: Option<&dyn ClientRpcHandler>,
    characters_dir: Option<&Path>,
) -> Result<Uuid, PayloadUuidError> {
    let val: serde_json::Value = if payload_json.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(payload_json)
            .map_err(|e| PayloadUuidError::BadRequest(format!("invalid payload_json: {e}")))?
    };
    if let Some(raw) = val.get("character_uuid").and_then(serde_json::Value::as_str) {
        return Uuid::parse_str(raw).map_err(|e| {
            PayloadUuidError::BadRequest(format!("invalid character_uuid `{raw}`: {e}"))
        });
    }
    if let Some(raw) = val.get("character_id").and_then(serde_json::Value::as_str)
        && !raw.trim().is_empty()
    {
        return resolve_character_uuid_from_sources(raw, handler, characters_dir)
            .map_err(PayloadUuidError::UnknownCharacter);
    }
    Err(PayloadUuidError::BadRequest(
        "missing character_uuid in payload".to_string(),
    ))
}

fn resolve_character_uuid_from_sources(
    raw: &str,
    handler: Option<&dyn ClientRpcHandler>,
    characters_dir: Option<&Path>,
) -> Result<Uuid, String> {
    if let Ok(uuid) = Uuid::parse_str(raw) {
        return Ok(uuid);
    }
    if let Some(h) = handler
        && let Some(uuid) = h.resolve_character_uuid(raw)
    {
        return Ok(uuid);
    }
    if let Some(dir) = characters_dir
        && dir.is_dir()
        && let Ok(entries) = fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("json")
                && let Ok(cfg) = CharacterConfig::load_from_file(&path)
                && (cfg.character_id == raw || cfg.resolved_uuid().to_string() == raw)
            {
                return Ok(cfg.resolved_uuid());
            }
        }
    }
    Err(format!("forbidden: unknown character `{raw}`"))
}

async fn resolve_character_owner(
    store: Option<&StoreHandle>,
    character_uuid: Uuid,
) -> Option<String> {
    let store = store?;
    let core = store.load_core_state(character_uuid).await.ok()?;
    (!core.policy.owner_user_id.is_empty()).then_some(core.policy.owner_user_id)
}

/// Phone client actions are owner/device scoped rather than character scoped.
/// `phone_wait_updates` is additionally allowed for a device that only carries
/// the existing `ClientInbox` grant.
pub fn phone_action_scope_allowed(
    territory: &TerritoryPolicyStore,
    user_id: &str,
    device_id: &str,
    action: &str,
    required: PeerScope,
) -> bool {
    if action == "phone_upload_attachment"
        && territory.check_user_device_scope(user_id, device_id, PeerScope::FileReceive)
            != AuthResult::Allowed
    {
        return false;
    }
    if territory.check_user_device_scope(user_id, device_id, required) == AuthResult::Allowed {
        return true;
    }
    action == "phone_wait_updates"
        && territory.check_user_device_scope(user_id, device_id, PeerScope::ClientInbox)
            == AuthResult::Allowed
}

fn forbidden_scope_resp(caller: &CallerIdentity, required: PeerScope) -> RpcResponse {
    RpcResponse::Error {
        code: "forbidden".to_string(),
        message: format!(
            "forbidden: user `{}` / device `{}` lacks scope `{}`",
            caller.user_id,
            caller.device_id,
            required.canonical_str()
        ),
    }
}
