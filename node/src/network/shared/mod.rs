//! Browser-facing, account-scoped chat service. Each account owns its entire
//! ApiState, including the ledger, tool registry, runtime cache and broadcast bus.
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware;
use axum::response::{Html, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

use super::{ApiState, constant_time_eq, routes_characters};
use crate::runtime::{CharacterConfig, NodeConfig};
use crate::storage::{DataPaths, SqliteStore, StoreHandle};

fn secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "expected private directory (0700): {}",
            path.display()
        )));
    }
    Ok(())
}

fn valid_account(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn enroll(root: &Path, name: &str) -> Result<String, Box<dyn std::error::Error>> {
    if !valid_account(name) {
        return Err("account names must be 1–48 lowercase ASCII letters, digits or hyphens".into());
    }
    let dir = root.join(name);
    if dir.try_exists()? {
        return Err("account already exists".into());
    }
    // Build privately before publishing the directory. Two concurrent attempts
    // cannot replace a published (nonempty) account directory on Unix.
    let staging = root.join(format!(".enroll-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&staging)?;
    let result = (|| {
        let cfg = NodeConfig::load_or_create(&staging.join("config.json"), dir)?;
        let mut character = CharacterConfig::new("assistant", "Assistant", "", cfg.llm.default_model);
        character.connection_id = Some("global".into());
        character.save_to_file(&CharacterConfig::default_config_path(&staging, "assistant"))?;
        let key = write_credential(&staging)?;
        fs::rename(&staging, root.join(name))?;
        Ok(key)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(staging);
    }
    result
}

fn write_credential(dir: &Path) -> io::Result<String> {
    let key = secret();
    let tmp = dir.join(format!(".key-{}", Uuid::new_v4()));
    let mut file = fs::File::create_new(&tmp)?;
    file.write_all(&Sha256::digest(key.as_bytes()))?;
    file.sync_all()?;
    fs::rename(tmp, dir.join("credential.sha256"))?;
    Ok(key)
}

struct Account {
    digest: [u8; 32],
    routes: Router,
}

#[derive(Clone)]
struct Accounts {
    users: Arc<HashMap<String, Account>>,
    sessions: Arc<Mutex<HashMap<String, (String, Instant)>>>,
}

impl Accounts {
    fn load(root: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let mut users = HashMap::new();
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type()?.is_dir() || !valid_account(&name) {
                continue;
            }
            let dir = entry.path();
            private_dir(&dir)?;
            let digest = match fs::read(dir.join("credential.sha256")) {
                Ok(s) => s,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let digest = digest
                .try_into()
                .map_err(|_| format!("invalid credential digest for {name}"))?;
            let paths = DataPaths::from_root(&dir);
            let mut cfg = NodeConfig::load_or_create(&dir.join("config.json"), dir.clone())?;
            // This service exposes local character data only. A global cloud token
            // must never implicitly join two accounts' histories.
            cfg.cloud = Default::default();
            let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths)?);
            let state = ApiState::shared_user(paths, store, cfg);
            users.insert(
                name,
                Account {
                    digest,
                    routes: routes_characters::shared_router().with_state(state),
                },
            );
        }
        Ok(Self {
            users: Arc::new(users),
            sessions: Default::default(),
        })
    }
}

#[derive(Deserialize)]
struct Login {
    account: String,
    key: String,
}

async fn login(
    State(accounts): State<Accounts>,
    Json(login): Json<Login>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let account = accounts
        .users
        .get(&login.account)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let digest = Sha256::digest(login.key.as_bytes());
    if !constant_time_eq(&digest, &account.digest) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let now = Instant::now();
    let mut sessions = accounts.sessions.lock().unwrap();
    sessions.retain(|_, (name, expires)| *expires > now && *name != login.account);
    let token = secret();
    sessions.insert(
        token.clone(),
        (login.account, now + Duration::from_secs(1800)),
    );
    Ok(Json(json!({"session":token})))
}

fn bearer(headers: &HeaderMap) -> Result<&str, StatusCode> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)
}

async fn logout(
    State(accounts): State<Accounts>,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    accounts.sessions.lock().unwrap().remove(bearer(&headers)?);
    Ok(StatusCode::NO_CONTENT)
}

async fn dispatch(State(accounts): State<Accounts>, req: Request) -> Result<Response, StatusCode> {
    let token = bearer(req.headers())?.to_owned();
    let routes = {
        let sessions = accounts.sessions.lock().unwrap();
        let (name, expires) = sessions.get(&token).ok_or(StatusCode::UNAUTHORIZED)?;
        if *expires <= Instant::now() {
            return Err(StatusCode::UNAUTHORIZED);
        }
        accounts.users[name].routes.clone()
    };
    let response = routes.oneshot(req).await.unwrap();
    let sessions = accounts.sessions.lock().unwrap();
    if sessions
        .get(&token)
        .is_some_and(|(_, exp)| *exp > Instant::now())
    {
        Ok(response)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

fn router(accounts: Accounts) -> Router {
    let script = (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("shared.js"),
    );
    Router::new()
        .route("/", get(|| async { Html(include_str!("index.html")) }))
        .route("/shared.js", get(move || async move { script }))
        .route("/session", post(login).delete(logout))
        .fallback(dispatch)
        .with_state(accounts)
        .layer(middleware::map_response(private_response))
}

async fn private_response(mut res: Response) -> Response {
    const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; img-src data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::CONTENT_SECURITY_POLICY, CSP.parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    res
}

pub async fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let root = DataPaths::resolve_default()?.root.join("shared-users");
    private_dir(&root)?;
    match args.as_slice() {
        [cmd, name] if cmd == "add-user" => {
            println!("{}", enroll(&root, name)?);
        }
        [cmd, name] if cmd == "rotate-key" && valid_account(name) => {
            let dir = root.join(name);
            if !dir.is_dir() {
                return Err("account does not exist".into());
            }
            private_dir(&dir)?;
            println!("{}", write_credential(&dir)?);
        }
        [] => {
            let app = router(Accounts::load(&root)?);
            if let Some(path) = std::env::var_os("ANIMUS_SHARED_SOCKET") {
                let path = Path::new(&path);
                let listener = tokio::net::UnixListener::bind(path)?;
                fs::set_permissions(path, fs::Permissions::from_mode(0o660))?;
                println!("shared chat listening on {}", path.display());
                let mut terminate =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
                let result = axum::serve(listener, app)
                    .with_graceful_shutdown(async move {
                        tokio::select! {
                            _ = tokio::signal::ctrl_c() => (),
                            _ = terminate.recv() => (),
                        }
                    })
                    .await;
                fs::remove_file(path)?;
                result?;
                return Ok(());
            }
            let addr: SocketAddr = std::env::var("ANIMUS_ADDR")
                .unwrap_or_else(|_| "127.0.0.1:8788".into())
                .parse()?;
            if !addr.ip().is_loopback() {
                return Err("use a loopback listener behind HTTPS".into());
            }
            let listener = tokio::net::TcpListener::bind(addr).await?;
            println!("shared chat listening on {}", listener.local_addr()?);
            axum::serve(listener, app).await?;
        }
        _ => return Err("usage: animus-node shared [add-user NAME | rotate-key NAME]".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use serde_json::Value;

    async fn call(
        app: &Router,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = app.clone().oneshot(request).await.unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 64 * 1024).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn same_character_different_users_and_revoked_sessions() {
        let root = std::env::temp_dir().join(format!("animus-shared-{}", Uuid::new_v4()));
        private_dir(&root).unwrap();
        let alice = enroll(&root, "alice").unwrap();
        let bob = enroll(&root, "bob").unwrap();
        assert!(enroll(&root, "alice").is_err());
        let accounts = Accounts::load(&root).unwrap();
        let app = router(accounts.clone());
        let path = "/api/v1/characters/assistant/memory";
        let signin = |name: &str, key: &str| {
            call(
                &app,
                "POST",
                "/session",
                "",
                json!({"account":name, "key":key}),
            )
        };
        assert_eq!(signin("alice", &bob).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            call(&app, "GET", path, &alice, Value::Null).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (_, a) = signin("alice", &alice).await;
        let (_, b) = signin("bob", &bob).await;
        let a = a["session"].as_str().unwrap();
        let b = b["session"].as_str().unwrap();
        for (token, text) in [(a, "alice only"), (b, "bob only")] {
            let (status, _) = call(
                &app,
                "PUT",
                &format!("{path}/user_recent"),
                token,
                json!({"content":text}),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        for (token, text) in [(a, "alice only"), (b, "bob only")] {
            let (status, data) = call(&app, "GET", path, token, Value::Null).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(data["user_recent"]["content"], text);
            assert_eq!(
                call(&app, "GET", "/api/v1/config", token, Value::Null)
                    .await
                    .0,
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(
            call(&app, "DELETE", "/session", a, Value::Null).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&app, "GET", path, a, Value::Null).await.0,
            StatusCode::UNAUTHORIZED
        );
        accounts.sessions.lock().unwrap().get_mut(b).unwrap().1 = Instant::now();
        assert_eq!(
            call(&app, "GET", path, b, Value::Null).await.0,
            StatusCode::UNAUTHORIZED
        );
        drop(app);
        drop(accounts);
        fs::remove_dir_all(root).unwrap();
    }
}
