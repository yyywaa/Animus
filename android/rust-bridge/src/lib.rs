use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use animus_crypto::{
    DEFAULT_AUTH_CLAIM_TTL_MS, DeviceDelegation, DeviceTrustTier, HybridSigningKey,
    HybridVerifyKey, PqAkeClient, ServerHello, SessionCipher, XWingPublicKey, XWingSecretKey,
    compute_user_id,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use iroh::dns::{BoxIter, DnsError, DnsResolver, NameserverConfig, Resolver, TxtRecordData};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey};
use jni::JNIEnv;
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::jstring;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::runtime::Runtime;
use tokio::sync::RwLock;
use uuid::Uuid;

pub const ANIMUS_RPC_ALPN: &[u8] = b"animus/rpc/2";
pub const ANIMUS_PAIR_ALPN: &[u8] = b"animus/pair/1";
const MAX_RPC_BYTES: usize = 16 * 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerHandshakeMessage {
    ServerHello(ServerHello),
    Error { code: String, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidBridgeIdentity {
    pub device_id: String,
    pub device_sig_pk: HybridVerifyKey,
    pub device_kem_pk: XWingPublicKey,
    pub has_root_key: bool,
    pub user_id: Option<String>,
    pub delegation_tier: Option<DeviceTrustTier>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeTrustedUser {
    pub user_id: String,
    pub label: String,
    pub public_key: HybridVerifyKey,
    pub added_at: i64,
    pub verified_at: Option<i64>,
}

#[derive(Clone)]
pub struct BridgeIdentityStore {
    root_dir: PathBuf,
    iroh_sk: SecretKey,
    device_id: String,
    device_sig_sk: HybridSigningKey,
    device_kem_sk: XWingSecretKey,
    user_sk: Option<HybridSigningKey>,
    delegation: Option<DeviceDelegation>,
    trusted_users: BTreeMap<String, BridgeTrustedUser>,
}

impl BridgeIdentityStore {
    pub fn load_or_create(root_dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(root_dir).map_err(|e| format!("create bridge dir: {e}"))?;
        let iroh_sk = load_or_create_iroh_key(&root_dir.join("device.key"))?;
        let device_id = iroh_sk.public().to_string();
        let device_sig_sk = load_or_create_sig_key(&root_dir.join("device_sig.key"))?;
        let device_kem_sk = load_or_create_kem_key(&root_dir.join("device_kem.key"))?;

        let user_sk = load_optional_sig_key(&root_dir.join("user.key"))?;
        let delegation = load_optional_json::<DeviceDelegation>(&root_dir.join("device_delegation.json"))?;
        let users_list =
            load_optional_json::<Vec<BridgeTrustedUser>>(&root_dir.join("users.json"))?
                .unwrap_or_default();
        let trusted_users = users_list
            .into_iter()
            .map(|u| (u.user_id.clone(), u))
            .collect();

        Ok(Self {
            root_dir: root_dir.to_path_buf(),
            iroh_sk,
            device_id,
            device_sig_sk,
            device_kem_sk,
            user_sk,
            delegation,
            trusted_users,
        })
    }

    pub fn iroh_secret_key(&self) -> &SecretKey {
        &self.iroh_sk
    }

    pub fn device_sig_key(&self) -> &HybridSigningKey {
        &self.device_sig_sk
    }

    pub fn device_kem_key(&self) -> &XWingSecretKey {
        &self.device_kem_sk
    }

    pub fn delegation(&self) -> Option<&DeviceDelegation> {
        self.delegation.as_ref()
    }

    pub fn device_identity(&self) -> AndroidBridgeIdentity {
        AndroidBridgeIdentity {
            device_id: self.device_id.clone(),
            device_sig_pk: self.device_sig_sk.verify_key().clone(),
            device_kem_pk: self.device_kem_sk.public_key(),
            has_root_key: self.user_sk.is_some(),
            user_id: self
                .delegation
                .as_ref()
                .map(|d| d.user_id.clone())
                .or_else(|| self.user_sk.as_ref().map(|sk| sk.user_id())),
            delegation_tier: self.delegation.as_ref().map(|d| d.tier),
        }
    }

    pub fn lookup_verified_user(&self, user_id: &str) -> Option<HybridVerifyKey> {
        if let Some(sk) = &self.user_sk
            && sk.user_id() == user_id
        {
            return Some(sk.verify_key().clone());
        }
        self.trusted_users
            .get(user_id)
            .filter(|u| u.verified_at.is_some())
            .map(|u| u.public_key.clone())
    }

    pub fn upsert_trusted_user(
        &mut self,
        label: impl Into<String>,
        public_key: HybridVerifyKey,
        verified: bool,
        now_ms: i64,
    ) -> Result<BridgeTrustedUser, String> {
        let user_id = compute_user_id(&public_key);
        let rec = BridgeTrustedUser {
            user_id: user_id.clone(),
            label: label.into(),
            public_key,
            added_at: now_ms,
            verified_at: verified.then_some(now_ms),
        };
        self.trusted_users.insert(user_id, rec.clone());
        self.save_users()?;
        Ok(rec)
    }

    pub fn import_device_delegation(
        &mut self,
        delegation: DeviceDelegation,
        now_ms: i64,
    ) -> Result<(), String> {
        if delegation.device_id != self.device_id {
            return Err(format!(
                "delegation device_id `{}` does not match local device `{}`",
                delegation.device_id, self.device_id
            ));
        }
        if delegation.device_sig_pk != *self.device_sig_sk.verify_key() {
            return Err("delegation device_sig_pk does not match local device_sig.key".to_string());
        }
        if delegation.device_kem_pk != self.device_kem_sk.public_key() {
            return Err("delegation device_kem_pk does not match local device_kem.key".to_string());
        }
        let owner_pk = self
            .lookup_verified_user(&delegation.user_id)
            .ok_or_else(|| {
                format!(
                    "owner user `{}` must be imported & verified in trusted users before importing delegation",
                    delegation.user_id
                )
            })?;
        delegation
            .verify_for_device(&owner_pk, &self.device_id, now_ms)
            .map_err(|e| format!("invalid device delegation signature: {e}"))?;

        let raw = serde_json::to_vec_pretty(&delegation)
            .map_err(|e| format!("serialize delegation: {e}"))?;
        write_file_0600(&self.root_dir.join("device_delegation.json"), &raw)?;
        self.delegation = Some(delegation);
        Ok(())
    }

    pub fn import_user_key_bytes(&mut self, key_bytes: &[u8], now_ms: i64) -> Result<String, String> {
        let sk = HybridSigningKey::from_slice(key_bytes)
            .map_err(|e| format!("invalid hybrid user.key bytes: {e}"))?;
        let user_id = sk.user_id();
        let owner_pk = sk.verify_key().clone();
        write_file_0600(&self.root_dir.join("user.key"), key_bytes)?;
        self.upsert_trusted_user("Self", owner_pk, true, now_ms)?;
        let del = DeviceDelegation::sign(
            &sk,
            &self.device_id,
            self.device_sig_sk.verify_key().clone(),
            self.device_kem_sk.public_key(),
            DeviceTrustTier::FullTerritory,
            now_ms,
            Some(now_ms.saturating_add(DEFAULT_AUTH_CLAIM_TTL_MS)),
        )
        .map_err(|e| format!("sign local FullTerritory delegation: {e}"))?;
        let del_raw = serde_json::to_vec_pretty(&del)
            .map_err(|e| format!("serialize delegation: {e}"))?;
        write_file_0600(&self.root_dir.join("device_delegation.json"), &del_raw)?;
        self.user_sk = Some(sk);
        self.delegation = Some(del);
        Ok(user_id)
    }

    fn save_users(&self) -> Result<(), String> {
        let list: Vec<&BridgeTrustedUser> = self.trusted_users.values().collect();
        let raw = serde_json::to_vec_pretty(&list).map_err(|e| format!("serialize users: {e}"))?;
        fs::write(self.root_dir.join("users.json"), raw)
            .map_err(|e| format!("write users.json: {e}"))
    }
}

/// One active phone entry point. Only cache after an authenticated capability
/// response. An older node handles exactly one stream per connection.
#[derive(Default)]
pub struct RpcSession {
    transport: RwLock<Option<Arc<iroh::endpoint::Connection>>>,
    updates: tokio::sync::Mutex<Option<UpdateReader>>,
    stop_updates: tokio::sync::Notify,
}

struct UpdateReader {
    conn: Arc<iroh::endpoint::Connection>,
    recv: iroh::endpoint::RecvStream,
    cipher: animus_crypto::SessionRecvCipher,
    remaining: usize,
}

impl RpcSession {
    async fn connection(
        &self,
        ep: &Endpoint,
        addr: EndpointAddr,
    ) -> Result<Arc<iroh::endpoint::Connection>, String> {
        if let Some(conn) = self.transport.read().await.as_ref()
            && conn.remote_id() == addr.id
            && conn.close_reason().is_none()
        {
            return Ok(conn.clone());
        }
        tokio::time::timeout(HANDSHAKE_TIMEOUT, ep.connect(addr, ANIMUS_RPC_ALPN))
            .await
            .map_err(|_| "connect timed out".to_string())?
            .map(Arc::new)
            .map_err(|e| format!("connect failed: {e:#}"))
    }

    async fn forget(&self, failed: &Arc<iroh::endpoint::Connection>) {
        let mut slot = self.transport.write().await;
        if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, failed)) {
            *slot = None;
        }
    }
}

struct BridgeState {
    session: RpcSession,
    rt: Runtime,
    endpoint: RwLock<Option<Endpoint>>,
    identity_store: RwLock<Option<BridgeIdentityStore>>,
    cached_relays: RwLock<HashMap<EndpointId, RelayUrl>>,
}

static BRIDGE: OnceLock<Arc<BridgeState>> = OnceLock::new();
#[cfg(target_os = "android")]
static ANDROID_APP_CTX: OnceLock<GlobalRef> = OnceLock::new();

#[cfg(target_os = "android")]
fn ensure_android_dns_context(env: &JNIEnv, app_context: &JObject) {
    if ANDROID_APP_CTX.get().is_some() {
        return;
    }
    if let (Ok(vm), Ok(global_ctx)) = (env.get_java_vm(), env.new_global_ref(app_context))
        && ANDROID_APP_CTX.set(global_ctx).is_ok()
        && let Some(stored) = ANDROID_APP_CTX.get()
    {
        unsafe {
            iroh::dns::install_android_jni_context(
                vm.get_java_vm_pointer() as *mut std::ffi::c_void,
                stored.as_raw() as *mut std::ffi::c_void,
            );
        }
    }
}

#[derive(Debug)]
struct AndroidSystemResolver {
    txt_fallback: DnsResolver,
}

impl AndroidSystemResolver {
    fn new() -> Self {
        let txt_fallback = DnsResolver::builder()
            .add_nameserver_config(NameserverConfig::https(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))))
            .add_nameserver_config(NameserverConfig::https(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))))
            .add_nameserver_config(NameserverConfig::udp(IpAddr::V4(Ipv4Addr::new(223, 5, 5, 5))))
            .add_nameserver_config(NameserverConfig::udp(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))))
            .add_nameserver_config(NameserverConfig::udp(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))))
            .build();
        Self { txt_fallback }
    }
}

impl Resolver for AndroidSystemResolver {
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
        Box::new(AndroidSystemResolver::new())
    }
}

fn bridge() -> Result<Arc<BridgeState>, String> {
    if let Some(existing) = BRIDGE.get() {
        return Ok(Arc::clone(existing));
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("animus-iroh")
        .build()
        .map_err(|e| format!("failed to build tokio runtime: {e}"))?;
    let state = Arc::new(BridgeState {
        rt,
        endpoint: RwLock::new(None),
        session: RpcSession::default(),
        identity_store: RwLock::new(None),
        cached_relays: RwLock::new(HashMap::new()),
    });
    let _ = BRIDGE.set(Arc::clone(&state));
    Ok(Arc::clone(BRIDGE.get().unwrap()))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn write_file_0600(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
    }
    fs::write(path, bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn load_or_create_iroh_key(path: &Path) -> Result<SecretKey, String> {
    if path.is_file() {
        let raw = fs::read(path).map_err(|e| format!("read device.key: {e}"))?;
        if raw.len() == 32 {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw);
            return Ok(SecretKey::from_bytes(&arr));
        }
    }
    let mut bytes = [0u8; 32];
    getrandom_fill(&mut bytes)?;
    let key = SecretKey::from_bytes(&bytes);
    write_file_0600(path, &key.to_bytes())?;
    Ok(key)
}

fn load_or_create_sig_key(path: &Path) -> Result<HybridSigningKey, String> {
    if path.is_file() {
        let raw = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        return HybridSigningKey::from_slice(&raw)
            .map_err(|e| format!("parse {}: {e}", path.display()));
    }
    let sk = HybridSigningKey::generate().map_err(|e| format!("generate sig key: {e}"))?;
    write_file_0600(path, sk.to_bytes().as_slice())?;
    Ok(sk)
}

fn load_optional_sig_key(path: &Path) -> Result<Option<HybridSigningKey>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    HybridSigningKey::from_slice(&raw)
        .map(Some)
        .map_err(|e| format!("parse {}: {e}", path.display()))
}

fn load_or_create_kem_key(path: &Path) -> Result<XWingSecretKey, String> {
    if path.is_file() {
        let raw = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        return XWingSecretKey::from_slice(&raw)
            .map_err(|e| format!("parse {}: {e}", path.display()));
    }
    let sk = XWingSecretKey::generate().map_err(|e| format!("generate kem key: {e}"))?;
    write_file_0600(path, sk.to_bytes().as_slice())?;
    Ok(sk)
}

fn load_optional_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|e| format!("parse {}: {e}", path.display()))
}

fn getrandom_fill(buf: &mut [u8]) -> Result<(), String> {
    use std::io::Read;
    let mut f = fs::File::open("/dev/urandom").map_err(|e| format!("open /dev/urandom: {e}"))?;
    f.read_exact(buf)
        .map_err(|e| format!("read /dev/urandom: {e}"))
}

pub async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, data: &[u8]) -> Result<(), String> {
    let len = u32::try_from(data.len()).map_err(|_| "frame too large".to_string())?;
    writer
        .write_all(&len.to_be_bytes())
        .await
        .map_err(|e| format!("write frame len: {e}"))?;
    writer
        .write_all(data)
        .await
        .map_err(|e| format!("write frame body: {e}"))?;
    Ok(())
}

pub async fn read_frame<R: AsyncReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut len_buf = [0u8; 4];
    reader
        .read_exact(&mut len_buf)
        .await
        .map_err(|e| format!("read frame len: {e}"))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_bytes {
        return Err(format!("frame size {len} exceeds max {max_bytes}"));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .await
        .map_err(|e| format!("read frame body: {e}"))?;
    Ok(buf)
}

async fn run_client_pq_ake(
    conn: &iroh::endpoint::Connection,
    store: &BridgeIdentityStore,
) -> Result<(iroh::endpoint::SendStream, iroh::endpoint::RecvStream, SessionCipher, bool), String> {
    let delegation = store
        .delegation()
        .ok_or_else(|| "no DeviceDelegation imported on this Android device".to_string())?
        .clone();
    let remote_id = conn.remote_id().to_string();
    let (mut send, mut recv) = tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.open_bi())
        .await
        .map_err(|_| "open_bi timed out".to_string())?
        .map_err(|e| format!("open_bi failed: {e}"))?;

    let (ake_client, client_hello) = PqAkeClient::initiate(delegation)
        .map_err(|e| format!("PQ-AKE initiate failed: {e}"))?;
    let ch_bytes = serde_json::to_vec(&client_hello)
        .map_err(|e| format!("serialize ClientHello: {e}"))?;
    write_frame(&mut send, &ch_bytes).await?;

    let sh_bytes = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut recv, MAX_RPC_BYTES))
        .await
        .map_err(|_| "ServerHello timed out".to_string())??;
    let sh_msg: ServerHandshakeMessage =
        serde_json::from_slice(&sh_bytes).map_err(|e| format!("decode ServerHello: {e}"))?;
    let server_hello = match sh_msg {
        ServerHandshakeMessage::ServerHello(sh) => sh,
        ServerHandshakeMessage::Error { code, message } => {
            return Err(format!("{code}: {message}"));
        }
    };

    let (client_finish, session_cipher, verified_host) = ake_client
        .finish(
            store.device_sig_key(),
            &remote_id,
            &server_hello,
            now_unix_ms(),
            |uid| store.lookup_verified_user(uid),
        )
        .map_err(|e| format!("PQ-AKE server verification failed: {e}"))?;

    let cf_bytes = serde_json::to_vec(&client_finish)
        .map_err(|e| format!("serialize ClientFinish: {e}"))?;
    write_frame(&mut send, &cf_bytes).await?;

    let own_territory = verified_host.tier == DeviceTrustTier::FullTerritory
        && store.delegation().is_some_and(|d| d.user_id == verified_host.user_id);
    Ok((send, recv, session_cipher, own_territory))
}

pub async fn client_call_v2_over_endpoint(
    session: &RpcSession,
    ep: &Endpoint,
    store: &BridgeIdentityStore,
    addr: EndpointAddr,
    action: &str,
    payload: Value,
) -> Result<Value, String> {
    let subscribing = action == "phone_wait_updates" && payload["subscribe"] == true;
    // A candidate probe can replace the cached transport while this subscription
    // is healthy. Continue that reader instead of looping over initial snapshots.
    let subscribed = if subscribing {
        session.updates.lock().await.as_ref()
            .filter(|r| r.conn.remote_id() == addr.id && r.conn.close_reason().is_none())
            .map(|r| r.conn.clone())
    } else {
        None
    };
    let conn = match subscribed {
        Some(conn) => conn,
        None => session.connection(ep, addr).await?,
    };
    let call = async {
        if subscribing {
            // Taking the reader before awaiting makes cancellation discard partial frames.
            let mut slot = session.updates.lock().await;
            let mut reader = match slot.take().filter(|r| Arc::ptr_eq(&r.conn, &conn)) {
                Some(reader) => reader,
                None => {
                    let (recv, cipher, _) = request_stream(&conn, store, action, payload).await?;
                    UpdateReader { conn: conn.clone(), recv, cipher, remaining: 32 }
                }
            };
            let frame = read_response(&mut reader.recv, &mut reader.cipher).await?;
            reader.remaining -= 1;
            if reader.remaining > 0 {
                *slot = Some(reader);
            }
            Ok(frame)
        } else {
            let (mut recv, mut cipher, own_territory) = request_stream(&conn, store, action, payload).await?;
            let mut reply = read_response(&mut recv, &mut cipher).await?;
            if action == "get_node_info" && let Some(obj) = reply.as_object_mut() {
                // Always overwrite wire claims with the authenticated delegation result.
                obj.insert("verified_own_territory".into(), json!(own_territory));
            }
            Ok(reply)
        }
    };
    let result = match action {
        "phone_wait_updates" => tokio::select! {
            _ = session.stop_updates.notified() => Err("subscription stopped".into()),
            response = tokio::time::timeout(Duration::from_secs(35), call) =>
                response.unwrap_or_else(|_| Err("subscription timed out".into())),
        },
        "get_node_info" | "list_characters" => {
            tokio::time::timeout(Duration::from_secs(35), call)
                .await
                .unwrap_or_else(|_| Err(format!("{action} timed out")))
        }
        _ => call.await,
    };
    if action == "get_node_info" {
        if result.as_ref().is_ok_and(|info| info["rpc_multiplex"] == true) {
            *session.transport.write().await = Some(conn);
        } else {
            session.forget(&conn).await;
        }
    }
    result
}

async fn request_stream(
    conn: &iroh::endpoint::Connection,
    store: &BridgeIdentityStore,
    action: &str,
    payload: Value,
) -> Result<(iroh::endpoint::RecvStream, animus_crypto::SessionRecvCipher, bool), String> {
    let (mut send, recv, cipher, own_territory) = run_client_pq_ake(conn, store).await?;
    let (mut send_c, recv_c) = cipher.split();

    let req = json!({
        "type": "client_call",
        "action": action,
        "payload_json": payload.to_string(),
    });
    let ct = send_c
        .encrypt_frame(&serde_json::to_vec(&req).map_err(|e| e.to_string())?)
        .map_err(|e| format!("encrypt request: {e}"))?;
    write_frame(&mut send, &ct).await?;
    let _ = send.finish();

    Ok((recv, recv_c, own_territory))
}

async fn read_response(
    recv: &mut iroh::endpoint::RecvStream,
    recv_c: &mut animus_crypto::SessionRecvCipher,
) -> Result<Value, String> {
    let resp_ct = read_frame(recv, MAX_RPC_BYTES).await?;
    let resp_pt = recv_c
        .decrypt_frame(&resp_ct)
        .map_err(|e| format!("decrypt response: {e}"))?;
    let resp: Value = serde_json::from_slice(&resp_pt).map_err(|e| format!("decode resp: {e}"))?;
    match resp.get("type").and_then(Value::as_str) {
        Some("client_json") => {
            let body = resp.get("body_json").and_then(Value::as_str).unwrap_or("{}");
            serde_json::from_str(body).map_err(|e| format!("decode client_json: {e}"))
        }
        Some("error") => {
            let code = resp.get("code").and_then(Value::as_str).unwrap_or("error");
            let msg = resp.get("message").and_then(Value::as_str).unwrap_or("rpc error");
            Err(format!("{code}: {msg}"))
        }
        _ => Ok(resp),
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn stream_chat_v2_over_endpoint<F>(
    session: &RpcSession,
    ep: &Endpoint,
    store: &BridgeIdentityStore,
    addr: EndpointAddr,
    character_uuid: Uuid,
    experience_id: Option<Uuid>,
    content: &str,
    request_id: Option<Uuid>,
    mut on_event: F,
) -> Result<(), String>
where
    F: FnMut(Value),
{
    let conn = session.connection(ep, addr).await?;
    let (mut send, mut recv, cipher, _) = run_client_pq_ake(&conn, store).await?;
    let (mut send_c, mut recv_c) = cipher.split();

    let req = json!({
        "type": "client_chat_stream",
        "request_id": request_id,
        "character_uuid": character_uuid,
        "experience_id": experience_id,
        "content": content,
    });
    let ct = send_c
        .encrypt_frame(&serde_json::to_vec(&req).map_err(|e| e.to_string())?)
        .map_err(|e| format!("encrypt chat request: {e}"))?;
    write_frame(&mut send, &ct).await?;
    let _ = send.finish();

    loop {
        let mut len_buf = [0u8; 4];
        match recv.read_exact(&mut len_buf).await {
            Ok(_) => {}
            Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => break,
            Err(e) => return Err(format!("stream read error: {e}")),
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        if len > MAX_RPC_BYTES {
            return Err("stream frame exceeds MAX_RPC_BYTES".to_string());
        }
        let mut ct_buf = vec![0u8; len];
        recv.read_exact(&mut ct_buf)
            .await
            .map_err(|e| format!("stream body read error: {e}"))?;
        let pt = recv_c
            .decrypt_frame(&ct_buf)
            .map_err(|e| format!("decrypt stream frame: {e}"))?;
        let val: Value =
            serde_json::from_slice(&pt).map_err(|e| format!("decode stream event: {e}"))?;
        if val.get("type").and_then(Value::as_str) == Some("error")
            && val.get("code").is_some()
        {
            let code = val.get("code").and_then(Value::as_str).unwrap_or("error");
            let msg = val.get("message").and_then(Value::as_str).unwrap_or("stream error");
            return Err(format!("{code}: {msg}"));
        }
        on_event(val);
    }

    Ok(())
}

// --- JNI Helpers & Exports ---

fn jstr_to_rust(env: &mut JNIEnv, s: JString) -> Result<String, String> {
    env.get_string(&s)
        .map(|js| js.into())
        .map_err(|e| format!("invalid JNI string: {e}"))
}

fn rust_to_jstr(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|js| js.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

fn ok_json(data: Value) -> String {
    json!({ "ok": true, "data": data }).to_string()
}

fn err_json(msg: impl Into<String>) -> String {
    json!({ "ok": false, "error": msg.into() }).to_string()
}

fn parse_endpoint_addr(raw: &str, direct_addr: &str) -> Result<EndpointAddr, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("peer endpoint ID is empty".to_string());
    }
    let mut addr = if trimmed.starts_with('{') {
        if let Ok(full) = serde_json::from_str::<EndpointAddr>(trimmed) {
            full
        } else if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            if let Some(ep_addr) = val.get("endpoint_addr")
                && let Ok(full) = serde_json::from_value::<EndpointAddr>(ep_addr.clone())
            {
                full
            } else if let Some(id_str) = val
                .get("endpoint_id")
                .or_else(|| val.get("peer_id"))
                .and_then(Value::as_str)
            {
                let id: EndpointId = id_str
                    .trim()
                    .parse()
                    .map_err(|e| format!("invalid endpoint_id in JSON: {e}"))?;
                EndpointAddr::from(id)
            } else {
                return Err("JSON missing endpoint_id / endpoint_addr".to_string());
            }
        } else {
            return Err("invalid JSON in peer endpoint field".to_string());
        }
    } else {
        let id: EndpointId = trimmed
            .parse()
            .map_err(|e| format!("invalid peer endpoint ID: {e}"))?;
        EndpointAddr::from(id)
    };

    for part in direct_addr.split([',', ';', ' ']) {
        let s = part.trim();
        if s.is_empty() {
            continue;
        }
        if let Ok(sock) = s.parse::<SocketAddr>() {
            addr = addr.with_ip_addr(sock);
        } else if let Ok(relay) = s.parse::<RelayUrl>() {
            addr = addr.with_relay_url(relay);
        }
    }
    Ok(addr)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_nativeStart(
    mut env: JNIEnv,
    _class: JClass,
    app_context: JObject,
    key_path: JString,
    relay_url: JString,
) -> jstring {
    #[cfg(target_os = "android")]
    ensure_android_dns_context(&env, &app_context);
    #[cfg(not(target_os = "android"))]
    let _ = app_context;

    let key_path = match jstr_to_rust(&mut env, key_path) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let relay_url = jstr_to_rust(&mut env, relay_url).unwrap_or_default();
    let root_dir = Path::new(&key_path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(&key_path));

    let res = (|| -> Result<Value, String> {
        let state = bridge()?;
        let state_async = Arc::clone(&state);
        state.rt.block_on(async move {
            let store = BridgeIdentityStore::load_or_create(&root_dir)?;
            let dev_id_info = store.device_identity();
            let secret = store.iroh_secret_key().clone();
            {
                let mut id_guard = state_async.identity_store.write().await;
                *id_guard = Some(store);
            }
            {
                let guard = state_async.endpoint.read().await;
                if let Some(ep) = guard.as_ref() {
                    let local_addr = serde_json::to_value(ep.addr()).unwrap_or(Value::Null);
                    return Ok(json!({
                        "endpoint_id": ep.id().to_string(),
                        "endpoint_addr": local_addr,
                        "identity": dev_id_info,
                    }));
                }
            }
            let builder = if !relay_url.trim().is_empty() {
                let parsed: RelayUrl = relay_url
                    .trim()
                    .parse()
                    .map_err(|e| format!("invalid relay_url: {e}"))?;
                Endpoint::builder(presets::N0).relay_mode(RelayMode::Custom(RelayMap::from(parsed)))
            } else {
                Endpoint::builder(presets::N0)
            };
            let ep = builder
                .dns_resolver(DnsResolver::custom(AndroidSystemResolver::new()))
                .secret_key(secret)
                .alpns(vec![ANIMUS_RPC_ALPN.to_vec()])
                .bind()
                .await
                .map_err(|e| format!("failed to bind Iroh endpoint: {e:#}"))?;
            let _ = tokio::time::timeout(Duration::from_secs(5), ep.online()).await;
            let id = ep.id().to_string();
            let local_addr = serde_json::to_value(ep.addr()).unwrap_or(Value::Null);
            let mut guard = state_async.endpoint.write().await;
            *guard = Some(ep);
            Ok(json!({
                "endpoint_id": id,
                "endpoint_addr": local_addr,
                "identity": dev_id_info,
            }))
        })
    })();

    let out = match res {
        Ok(data) => ok_json(data),
        Err(e) => err_json(e),
    };
    rust_to_jstr(&mut env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_nativeGetDeviceIdentityJson(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    let res = (|| -> Result<Value, String> {
        let state = bridge()?;
        let state_async = Arc::clone(&state);
        state.rt.block_on(async move {
            let guard = state_async.identity_store.read().await;
            let store = guard
                .as_ref()
                .ok_or_else(|| "bridge not started".to_string())?;
            Ok(json!(store.device_identity()))
        })
    })();
    let out = match res {
        Ok(data) => ok_json(data),
        Err(e) => err_json(e),
    };
    rust_to_jstr(&mut env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_nativeImportDeviceDelegationJson(
    mut env: JNIEnv,
    _class: JClass,
    delegation_json: JString,
) -> jstring {
    let raw = match jstr_to_rust(&mut env, delegation_json) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let res = (|| -> Result<Value, String> {
        let delegation: DeviceDelegation =
            serde_json::from_str(&raw).map_err(|e| format!("invalid delegation JSON: {e}"))?;
        let state = bridge()?;
        let state_async = Arc::clone(&state);
        state.rt.block_on(async move {
            let mut guard = state_async.identity_store.write().await;
            let store = guard
                .as_mut()
                .ok_or_else(|| "bridge not started".to_string())?;
            store.import_device_delegation(delegation, now_unix_ms())?;
            Ok(json!(store.device_identity()))
        })
    })();
    let out = match res {
        Ok(data) => ok_json(data),
        Err(e) => err_json(e),
    };
    rust_to_jstr(&mut env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_nativeImportUserKeyJson(
    mut env: JNIEnv,
    _class: JClass,
    user_key_b64: JString,
) -> jstring {
    let raw = match jstr_to_rust(&mut env, user_key_b64) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let res = (|| -> Result<Value, String> {
        let key_bytes = B64
            .decode(raw.trim())
            .map_err(|e| format!("invalid base64 user.key: {e}"))?;
        let state = bridge()?;
        let state_async = Arc::clone(&state);
        state.rt.block_on(async move {
            let mut guard = state_async.identity_store.write().await;
            let store = guard
                .as_mut()
                .ok_or_else(|| "bridge not started".to_string())?;
            let uid = store.import_user_key_bytes(&key_bytes, now_unix_ms())?;
            Ok(json!({ "user_id": uid, "identity": store.device_identity() }))
        })
    })();
    let out = match res {
        Ok(data) => ok_json(data),
        Err(e) => err_json(e),
    };
    rust_to_jstr(&mut env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_nativeUpsertTrustedUserJson(
    mut env: JNIEnv,
    _class: JClass,
    user_json: JString,
) -> jstring {
    let raw = match jstr_to_rust(&mut env, user_json) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let res = (|| -> Result<Value, String> {
        #[derive(Deserialize)]
        struct Input {
            label: String,
            public_key: HybridVerifyKey,
            #[serde(default = "default_true")]
            verified: bool,
        }
        fn default_true() -> bool {
            true
        }
        let input: Input =
            serde_json::from_str(&raw).map_err(|e| format!("invalid trusted user JSON: {e}"))?;
        let state = bridge()?;
        let state_async = Arc::clone(&state);
        state.rt.block_on(async move {
            let mut guard = state_async.identity_store.write().await;
            let store = guard
                .as_mut()
                .ok_or_else(|| "bridge not started".to_string())?;
            let rec =
                store.upsert_trusted_user(input.label, input.public_key, input.verified, now_unix_ms())?;
            Ok(json!(rec))
        })
    })();
    let out = match res {
        Ok(data) => ok_json(data),
        Err(e) => err_json(e),
    };
    rust_to_jstr(&mut env, &out)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum PairRequest {
    Claim {
        token: Uuid,
        label: String,
        device_sig_pk: HybridVerifyKey,
        device_kem_pk: XWingPublicKey,
    },
    Poll {
        token: Uuid,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum PairResponse {
    Pending,
    Confirmed {
        delegation: DeviceDelegation,
        owner_public_key: HybridVerifyKey,
        owner_user_id: String,
    },
    Rejected {
        reason: String,
    },
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_nativePairStep(
    mut env: JNIEnv,
    _class: JClass,
    peer_endpoint_id: JString,
    direct_addr: JString,
    mode: JString,
    token_str: JString,
    label: JString,
    expected_owner_user_id: JString,
) -> jstring {
    let peer_id = match jstr_to_rust(&mut env, peer_endpoint_id) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let direct = jstr_to_rust(&mut env, direct_addr).unwrap_or_default();
    let mode = match jstr_to_rust(&mut env, mode) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let token_raw = match jstr_to_rust(&mut env, token_str) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let label = jstr_to_rust(&mut env, label).unwrap_or_else(|_| "Android".to_string());
    let expected_owner = jstr_to_rust(&mut env, expected_owner_user_id).unwrap_or_default();

    let res = (|| -> Result<Value, String> {
        let token = Uuid::parse_str(token_raw.trim()).map_err(|e| format!("invalid token: {e}"))?;
        let addr = parse_endpoint_addr(&peer_id, &direct)?;
        let state = bridge()?;
        let state_async = Arc::clone(&state);
        state.rt.block_on(async move {
            let ep = state_async
                .endpoint
                .read()
                .await
                .clone()
                .ok_or_else(|| "Iroh endpoint not started".to_string())?;
            let req = if mode == "claim" {
                let guard = state_async.identity_store.read().await;
                let store = guard
                    .as_ref()
                    .ok_or_else(|| "bridge not started".to_string())?;
                let id = store.device_identity();
                PairRequest::Claim {
                    token,
                    label: if label.trim().is_empty() {
                        "Android".to_string()
                    } else {
                        label.trim().to_string()
                    },
                    device_sig_pk: id.device_sig_pk,
                    device_kem_pk: id.device_kem_pk,
                }
            } else {
                PairRequest::Poll { token }
            };

            let conn = tokio::time::timeout(HANDSHAKE_TIMEOUT, ep.connect(addr, ANIMUS_PAIR_ALPN))
                .await
                .map_err(|_| "pair connect timeout".to_string())?
                .map_err(|e| format!("pair connect failed: {e}"))?;
            let (mut send, mut recv) = tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.open_bi())
                .await
                .map_err(|_| "pair open_bi timeout".to_string())?
                .map_err(|e| format!("pair open_bi failed: {e}"))?;
            let req_bytes = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
            write_frame(&mut send, &req_bytes)
                .await
                .map_err(|e| format!("pair write failed: {e}"))?;
            let _ = send.finish();
            let resp_bytes =
                tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut recv, 64 * 1024))
                    .await
                    .map_err(|_| "pair read timeout".to_string())?
                    .map_err(|e| format!("pair read failed: {e}"))?;
            let resp: PairResponse = serde_json::from_slice(&resp_bytes)
                .map_err(|e| format!("invalid pair response: {e}"))?;
            conn.close(0u32.into(), b"done");

            match resp {
                PairResponse::Pending => Ok(json!({ "status": "pending" })),
                PairResponse::Rejected { reason } => Err(reason),
                PairResponse::Confirmed {
                    delegation,
                    owner_public_key,
                    owner_user_id,
                } => {
                    let computed = animus_crypto::compute_user_id(&owner_public_key);
                    if computed != owner_user_id
                        || (!expected_owner.is_empty() && computed != expected_owner)
                    {
                        return Err(
                            "owner_public_key fingerprint does not match QR owner_user_id"
                                .to_string(),
                        );
                    }
                    let now_ms = now_unix_ms();
                    delegation
                        .verify(&owner_public_key, now_ms)
                        .map_err(|e| format!("invalid delegation signature: {e}"))?;
                    let mut guard = state_async.identity_store.write().await;
                    let store = guard
                        .as_mut()
                        .ok_or_else(|| "bridge not started".to_string())?;
                    store.upsert_trusted_user("Host owner".to_string(), owner_public_key, true, now_ms)?;
                    store.import_device_delegation(delegation, now_ms)?;
                    Ok(json!({ "status": "confirmed", "owner_user_id": computed }))
                }
            }
        })
    })();
    let out = match res {
        Ok(data) => ok_json(data),
        Err(e) => err_json(e),
    };
    rust_to_jstr(&mut env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_stopPhoneUpdates(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(state) = BRIDGE.get() {
        state.session.stop_updates.notify_waiters();
        if let Ok(mut reader) = state.session.updates.try_lock() {
            *reader = None;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_nativeClientCall(
    mut env: JNIEnv,
    _class: JClass,
    peer_endpoint_id: JString,
    direct_addr: JString,
    action: JString,
    payload_json: JString,
) -> jstring {
    let peer = match jstr_to_rust(&mut env, peer_endpoint_id) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let direct = jstr_to_rust(&mut env, direct_addr).unwrap_or_default();
    let action = match jstr_to_rust(&mut env, action) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let payload_str = jstr_to_rust(&mut env, payload_json).unwrap_or_else(|_| "{}".to_string());

    let res = (|| -> Result<Value, String> {
        let addr = parse_endpoint_addr(&peer, &direct)?;
        let payload: Value = serde_json::from_str(&payload_str)
            .map_err(|e| format!("invalid payload_json: {e}"))?;
        let state = bridge()?;
        let state_async = Arc::clone(&state);
        state.rt.block_on(async move {
            let ep = state_async
                .endpoint
                .read()
                .await
                .clone()
                .ok_or_else(|| "endpoint not started".to_string())?;
            let store = state_async
                .identity_store
                .read()
                .await
                .clone()
                .ok_or_else(|| "identity store not started".to_string())?;
            let call = client_call_v2_over_endpoint(&state_async.session, &ep, &store, addr, &action, payload);
            // A blocking JNI call cannot be interrupted by a Kotlin coroutine timeout.
            if matches!(action.as_str(), "file_upload" | "phone_upload_attachment") {
                tokio::time::timeout(Duration::from_secs(45), call)
                    .await
                    .map_err(|_| "upload timed out".to_string())?
            } else {
                call.await
            }
        })
    })();

    let out = match res {
        Ok(data) => ok_json(data),
        Err(e) => err_json(e),
    };
    rust_to_jstr(&mut env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_nativeChatStream(
    mut env: JNIEnv,
    _class: JClass,
    peer_endpoint_id: JString,
    direct_addr: JString,
    character_uuid_str: JString,
    experience_id_str: JString,
    content: JString,
    request_id_str: JString,
    callback: JObject,
) -> jstring {
    let peer = match jstr_to_rust(&mut env, peer_endpoint_id) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let direct = jstr_to_rust(&mut env, direct_addr).unwrap_or_default();
    let char_str = match jstr_to_rust(&mut env, character_uuid_str) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let exp_str = jstr_to_rust(&mut env, experience_id_str).unwrap_or_default();
    let content = match jstr_to_rust(&mut env, content) {
        Ok(v) => v,
        Err(e) => return rust_to_jstr(&mut env, &err_json(e)),
    };
    let req_str = jstr_to_rust(&mut env, request_id_str).unwrap_or_default();

    let res = (|| -> Result<(), String> {
        let addr = parse_endpoint_addr(&peer, &direct)?;
        let character_uuid = Uuid::parse_str(char_str.trim())
            .map_err(|e| format!("invalid character_uuid `{char_str}`: {e}"))?;
        let experience_id = if exp_str.trim().is_empty() {
            None
        } else {
            Some(
                Uuid::parse_str(exp_str.trim())
                    .map_err(|e| format!("invalid experience_id `{exp_str}`: {e}"))?,
            )
        };
        let request_id = if req_str.trim().is_empty() {
            None
        } else {
            Some(
                Uuid::parse_str(req_str.trim())
                    .map_err(|e| format!("invalid request_id `{req_str}`: {e}"))?,
            )
        };

        let vm = env.get_java_vm().map_err(|e| format!("get_java_vm: {e}"))?;
        let cb_ref: GlobalRef = env
            .new_global_ref(callback)
            .map_err(|e| format!("new_global_ref: {e}"))?;

        let state = bridge()?;
        let state_async = Arc::clone(&state);
        state.rt.block_on(async move {
            let ep = state_async
                .endpoint
                .read()
                .await
                .clone()
                .ok_or_else(|| "endpoint not started".to_string())?;
            let store = state_async
                .identity_store
                .read()
                .await
                .clone()
                .ok_or_else(|| "identity store not started".to_string())?;
            stream_chat_v2_over_endpoint(
                &state_async.session,
                &ep,
                &store,
                addr,
                character_uuid,
                experience_id,
                &content,
                request_id,
                |ev| {
                    if let Ok(mut jenv) = vm.attach_current_thread()
                        && let Ok(jstr) = jenv.new_string(ev.to_string())
                    {
                        let _ = jenv.call_method(
                            &cb_ref,
                            "onEvent",
                            "(Ljava/lang/String;)V",
                            &[JValue::Object(&jstr)],
                        );
                    }
                },
            )
            .await
        })
    })();

    let out = match res {
        Ok(()) => ok_json(json!({ "done": true })),
        Err(e) => err_json(e),
    };
    rust_to_jstr(&mut env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_nativeShutdown(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(state) = BRIDGE.get() {
        let state_async = Arc::clone(state);
        state.rt.block_on(async move {
            let ep = state_async.endpoint.write().await.take();
            *state_async.session.transport.write().await = None;
            if let Some(ep) = ep {
                ep.close().await;
                *state_async.session.updates.lock().await = None;
            }
            state_async.cached_relays.write().await.clear();
        });
    }
}
