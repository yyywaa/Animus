//! Sign in with ChatGPT for open-source clients. The callback issues the client
//! ID, unlike a plugin's pre-registered PKCE flow. Tokens stay in OAuthManager.
use super::*;
use base64::Engine as _;
use axum::{Router, extract::Query, routing::get};
use serde_json::json;
use tokio::sync::oneshot;

pub const RESOURCE: &str = "https://api.openai.com/v1";
const REGISTER: &str = "dynamic_agent_client";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const JWKS: &str = "https://auth.openai.com/.well-known/jwks.json";

pub fn owner() -> OAuthOwner {
    OAuthOwner::Provider("chatgpt".into())
}

pub(super) struct Login {
    id: Uuid,
    status: String,
    cancel: Option<oneshot::Sender<()>>,
}

struct Attempt {
    client: Option<String>,
    redirect: String,
    nonce: String,
    verifier: String,
}

fn issued_client(saved: Option<&str>, returned: Option<&str>) -> Result<String, String> {
    match (saved, returned) {
        (Some(a), Some(b)) if a != b => Err("Unexpected ChatGPT account".into()),
        (Some(id), _) | (None, Some(id)) if !id.is_empty() && id != REGISTER => Ok(id.into()),
        _ => Err("Missing ChatGPT registration".into()),
    }
}

impl OAuthManager {
    pub fn chatgpt_status(&self) -> Value {
        let token = self.get_token(&owner());
        let login = self.chatgpt_login.read().unwrap();
        json!({
            "connected": token.is_some(),
            "status": login.as_ref().map(|l| l.status.as_str()),
        })
    }

    pub async fn disconnect_chatgpt(&self) -> Result<(), String> {
        let lock = self.refresh_lock_for(&owner());
        let _guard = lock.lock().await;
        if let Some(mut prev) = self.chatgpt_login.write().unwrap().take()
            && let Some(cancel) = prev.cancel.take()
        {
            let _ = cancel.send(());
        }
        self.disconnect(&owner())
    }

    pub async fn start_chatgpt(&self) -> Result<String, String> {
        let lock = self.refresh_lock_for(&owner());
        let _guard = lock.lock().await;
        let path = self.tokens_file.with_file_name("chatgpt-host-id");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let host = match fs::read_to_string(&path) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let id = format!("urn:uuid:{}", Uuid::new_v4());
                fs::write(path, &id).map_err(|e| e.to_string())?;
                id
            }
            Err(e) => return Err(e.to_string()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let state = random_urlsafe_token(32)?;
        let attempt = Attempt {
            client: self.get_token(&owner()).and_then(|t| t.metadata.get("client_id").cloned()),
            redirect: format!("http://{addr}/auth/callback"),
            nonce: random_urlsafe_token(32)?,
            verifier: random_urlsafe_token(32)?,
        };
        let mut url = reqwest::Url::parse("https://auth.openai.com/api/accounts/authorize").unwrap();
        url.query_pairs_mut()
            .append_pair("client_id", attempt.client.as_deref().unwrap_or(REGISTER))
            .append_pair("ext_agent_host_id", &host)
            .append_pair("redirect_uri", &attempt.redirect)
            .append_pair("response_type", "code")
            .append_pair("resource", RESOURCE)
            .append_pair("scope", "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct")
            .append_pair("state", &state)
            .append_pair("nonce", &attempt.nonce)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &pkce_s256_challenge(&attempt.verifier));
        if attempt.client.is_none() {
            url.query_pairs_mut().append_pair("agent_name_hint", "Animus");
        }

        let id = Uuid::new_v4();
        let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
        if let Some(mut prev) = self.chatgpt_login.write().unwrap().replace(Login {
            id,
            status: "pending".into(),
            cancel: Some(cancel_tx),
        }) && let Some(cancel) = prev.cancel.take()
        {
            let _ = cancel.send(());
        }
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(std::sync::Mutex::new(Some(tx)));
        let app = Router::new().route("/auth/callback", get(move |Query(params): Query<HashMap<String,String>>| {
            let valid = params.get("state") == Some(&state);
            let tx = tx.clone();
            async move {
                if valid && let Some(sender) = tx.lock().unwrap().take() {
                    let _ = sender.send(params);
                    return "Return to Animus to check sign-in.";
                }
                "Invalid or expired sign-in."
            }
        }));
        let manager = self.clone();
        tokio::spawn(async move {
            let (stop, shutdown) = oneshot::channel::<()>();
            tokio::spawn(async move {
                let _ = axum::serve(listener, app)
                    .with_graceful_shutdown(async { let _ = shutdown.await; }).await;
            });
            let result = tokio::select! {
                _ = cancel_rx => None,
                res = tokio::time::timeout(DEFAULT_FLOW_TTL, rx) => Some(res),
            };
            let _ = stop.send(());
            let Some(result) = result else {
                return;
            };
            let gate = manager.refresh_lock_for(&owner());
            let _guard = gate.lock().await;
            if !manager.chatgpt_login.read().unwrap().as_ref().is_some_and(|l| l.id == id) {
                return;
            }
            let outcome = match result {
                Ok(Ok(query)) => manager.finish_chatgpt(attempt, query).await,
                _ => Err("Sign-in expired".into()),
            };
            if let Some(login) = manager.chatgpt_login.write().unwrap().as_mut() {
                login.cancel = None;
                login.status = outcome.err().unwrap_or_else(|| "connected".into());
            }
        });
        Ok(url.to_string())
    }

    async fn exchange(&self, params: &[(&str, &str)], previous: Option<&OAuthTokenRecord>) -> Result<OAuthTokenRecord, String> {
        let mut form: Vec<_> = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        form.push(("resource".into(), RESOURCE.into()));
        let response = self.http.post(TOKEN)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(encode_form_body(&form))
            .send().await.and_then(|r| r.error_for_status())
            .map_err(|_| "ChatGPT authorization failed. Please sign in again.")?;
        let data: Value = response.json().await.map_err(|_| "Invalid ChatGPT token response")?;
        let token = parse_token_response(&data, previous).map_err(|_| "Missing ChatGPT access token")?;
        if !token.granted_scopes.iter().any(|s| s == "chatgpt.tokens.use.direct")
            || token.expires_at.is_none() || token.refresh_token.is_none() {
            return Err("ChatGPT plan usage or offline access was not granted".into());
        }
        Ok(token)
    }

    async fn finish_chatgpt(&self, attempt: Attempt, params: HashMap<String,String>) -> Result<(), String> {
        if params.contains_key("error") { return Err("ChatGPT sign-in declined".into()); }
        let code = params.get("code").ok_or("Missing authorization code")?;
        let client = issued_client(attempt.client.as_deref(), params.get("client_id").map(String::as_str))?;
        let mut token = self.exchange(&[
            ("grant_type", "authorization_code"), ("client_id", &client),
            ("code", code), ("redirect_uri", &attempt.redirect), ("code_verifier", &attempt.verifier),
        ], None).await?;
        let keys: Value = self.http.get(JWKS).send().await.map_err(|_| "Cannot load OpenAI signing keys")?
            .json().await.map_err(|_| "Invalid OpenAI signing keys")?;
        let subject = verify_identity(token.id_token.as_deref().unwrap_or_default(), &keys, &client, &attempt.nonce)
            .ok_or("Invalid ChatGPT identity")?;
        if let Some(old) = self.get_token(&owner())
            && old.metadata.get("subject") != Some(&subject) {
            return Err("ChatGPT identity changed".into());
        }
        token.metadata.insert("client_id".into(), client);
        token.metadata.insert("subject".into(), subject);
        self.store_token(&owner(), token)
    }

    pub async fn chatgpt_access(&self) -> Result<String, String> {
        let lock = self.refresh_lock_for(&owner());
        let _guard = lock.lock().await;
        let old = self.get_token(&owner()).ok_or("Sign in with ChatGPT first")?;
        if !old.is_expired_within(REFRESH_SKEW_SECS) { return Ok(old.access_token); }
        let mut fresh = self.exchange(&[
            ("grant_type", "refresh_token"),
            ("client_id", old.metadata.get("client_id").ok_or("Missing client ID")?),
            ("refresh_token", old.refresh_token.as_deref().ok_or("Sign in with ChatGPT again")?),
        ], Some(&old)).await?;
        fresh.metadata = old.metadata;
        self.store_token(&owner(), fresh.clone())?;
        Ok(fresh.access_token)
    }

    pub async fn chatgpt_models(&self) -> Result<Vec<Value>, String> {
        let data: Value = self.http.get(format!("{RESOURCE}/models"))
            .bearer_auth(self.chatgpt_access().await?).send().await.and_then(|r| r.error_for_status())
            .map_err(|_| "Could not list ChatGPT models")?.json().await.map_err(|_| "Invalid catalog")?;
        Ok(data["models"].as_array().ok_or("Missing model catalog")?.iter()
            .filter(|m| m["visibility"] == "list" && m["slug"].is_string())
            .map(|m| json!({"id": m["slug"], "label": m["display_name"]})).collect())
    }
}

fn verify_identity(jwt: &str, keys: &Value, client: &str, nonce: &str) -> Option<String> {
    use ring::signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA256};
    let (signed, signature) = jwt.rsplit_once('.')?;
    let (header, claims) = signed.split_once('.')?;
    let decode = |s: &str| URL_SAFE_NO_PAD.decode(s).ok();
    let header: Value = serde_json::from_slice(&decode(header)?).ok()?;
    if header["alg"] != "RS256" || !header["kid"].is_string() { return None; }
    let key = keys["keys"].as_array()?.iter().find(|k| k["kid"] == header["kid"] && k["kty"] == "RSA")?;
    RsaPublicKeyComponents {
        n: decode(key["n"].as_str()?)?,
        e: decode(key["e"].as_str()?)?,
    }.verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &decode(signature)?).ok()?;
    let claims: Value = serde_json::from_slice(&decode(claims)?).ok()?;
    let audience = &claims["aud"];
    if claims["iss"] != "https://auth.openai.com" || claims["nonce"] != nonce
        || claims["exp"].as_i64()? <= now_unix_secs()
        || !(audience == client || audience.as_array().is_some_and(|a| a.iter().any(|v| v == client)))
        || (claims["azp"].is_string() && claims["azp"] != client) { return None; }
    claims["sub"].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

#[test]
fn registration_cannot_switch_accounts() {
    assert!(issued_client(None, Some(REGISTER)).is_err());
    assert!(issued_client(Some("one"), Some("two")).is_err());
    assert_eq!(issued_client(Some("one"), None).unwrap(), "one");
}
