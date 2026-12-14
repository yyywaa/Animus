use std::net::SocketAddr;

use std::sync::Arc;

use std::time::{SystemTime, UNIX_EPOCH};

use animus_node::network::{
    ApiState, P2pNode, TerritoryPolicyStore, TrustedUserStore, attach_p2p_routing,
    bootstrap_owner_trust, build_api_router, load_or_create_node_identity,
    register_plugin_discover_tool,
};
use animus_node::runtime::{
    BashCommandGuard, GuardDecision, LlmBashGuard, LlmProvider, NodeConfig, PluginRegistry,
    ResponsesClient, RiskMatch, SecurityGuardrails, register_coding_tools_with_guardrails,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("join") => {
            if let Err(e) = animus_node::network::p2p::run_join_cli(
                std::env::args().skip(2).collect(),
            )
            .await
            {
                eprintln!("join: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some("adopt-delegation") => {
            if let Err(e) = animus_node::network::p2p::run_adopt_delegation_cli(
                std::env::args().skip(2).collect(),
            ) {
                eprintln!("adopt-delegation: {e}");
                std::process::exit(1);
            }
            return;
        }
        _ => {}
    }
    #[cfg(unix)]
    if std::env::args().nth(1).as_deref() == Some("shared") {
        if let Err(e) = animus_node::network::shared::run(std::env::args().skip(2).collect()).await {
            eprintln!("shared node: {e}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(not(unix))]
    if std::env::args().nth(1).as_deref() == Some("shared") {
        eprintln!("Shared hosting requires a Unix service account.");
        std::process::exit(1);
    }
    let addr: SocketAddr = std::env::var("ANIMUS_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8787".to_string())
        .parse()
        .expect("ANIMUS_ADDR must be a valid socket address, e.g. 127.0.0.1:8787");

    let paths = DataPaths::resolve_default().expect("resolve Animus data directory");
    paths.ensure_dirs().expect("create Animus data directories");

    let default_ws = std::env::current_dir().unwrap_or_else(|_| paths.root().to_path_buf());
    let config_path = paths.root().join("config.json");
    let config =
        NodeConfig::load_or_create(&config_path, default_ws).expect("load or create config.json");

    let store = StoreHandle::spawn(
        SqliteStore::open_in_data_dir(&paths).expect("open local SQLite ledger"),
    );

    let listener = TcpListener::bind(addr)
        .await
        .expect("failed to bind local HTTP listener");
    let bound_addr = listener.local_addr().expect("resolve local listener addr");

    let plugins = PluginRegistry::new();
    plugins
        .register_tool_docs_capability()
        .expect("register get-tool-docs");
    register_plugin_discover_tool(&plugins, &config.device_id)
        .expect("register plugins.discover");
    let (completion_tx, completion_rx) = tokio::sync::mpsc::channel(64);
    let guardrails = SecurityGuardrails::default_for_data_dir(
        Some(paths.root()),
        &config.bash.extra_denied_paths,
        Some(bound_addr.port()),
        config.bash.sandbox_enabled,
    );
    let bash_manager = register_coding_tools_with_guardrails(
        &plugins,
        config.workspace_root.clone(),
        paths.blobs_dir.clone(),
        guardrails,
        Some(completion_tx),
    )
    .expect("register built-in coding tools");

    let users = TrustedUserStore::load_or_empty(paths.root().join("users.json"))
        .expect("load or initialize users.json");
    let territory =
        TerritoryPolicyStore::load_or_empty(paths.root().join("territory_policy.json"))
            .expect("load or initialize territory_policy.json");

    // Start embedded Iroh P2P node; failure never blocks local startup (AGENTS.md §4).
    let mut state = ApiState::new(paths.clone(), store.clone(), plugins.clone(), config.clone());
    if let Err(err) = state.recover_character_creations().await {
        eprintln!("Failed to recover pending character creation: {err}");
    }
    bash_manager.attach_journal(store.clone());
    state.shell_observer = bash_manager.observe();
    state.task_manager = Some(bash_manager.clone());
    // Attach dynamic clean-context LLM guard for high-risk bash commands.
    {
        let state_for_guard = state.clone();
        let store_for_guard = store.clone();
        struct ConfigAwareBashGuard {
            state: ApiState,
            inner: LlmBashGuard,
        }
        impl BashCommandGuard for ConfigAwareBashGuard {
            fn review<'a>(
                &'a self,
                command: &'a str,
                cwd: &'a std::path::Path,
                risks: &'a [RiskMatch],
                character_id: Option<&'a str>,
            ) -> animus_node::runtime::BoxFuture<'a, GuardDecision> {
                if !self.state.config_snapshot().bash.guard_enabled {
                    return Box::pin(async {
                        GuardDecision::Approved {
                            reason: "bash guard disabled by config".to_string(),
                        }
                    });
                }
                self.inner.review(command, cwd, risks, character_id)
            }
        }
        let state_for_resolver = state_for_guard.clone();
        let resolver = Arc::new(move || -> Option<(Arc<dyn LlmProvider>, String)> {
            let cfg = state_for_resolver.config_snapshot();
            if cfg.llm.api_key.trim().is_empty() {
                return None;
            }
            let model = cfg
                .bash
                .guard_model
                .clone()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| cfg.llm.default_model.clone());
            // Guard decisions must not be rerouted to another model.
            let mut policy = cfg.llm.policy;
            policy.fallback.clear();
            policy.background.clear();
            let client: Arc<dyn LlmProvider> = Arc::new(
                ResponsesClient::new(cfg.llm.base_url, cfg.llm.api_key).metered(
                    policy,
                    state_for_resolver.store.clone(),
                    state_for_resolver.budget_gate.clone(),
                ),
            );
            Some((client, model))
        });
        bash_manager.set_guard(Some(Arc::new(ConfigAwareBashGuard {
            state: state_for_guard,
            inner: LlmBashGuard::new(resolver, Some(store_for_guard)),
        })));
    }
    if std::env::var("ANIMUS_DISABLE_API_AUTH").as_deref() != Ok("1") {
        let token = std::env::var("ANIMUS_API_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                format!(
                    "{}{}",
                    uuid::Uuid::new_v4().simple(),
                    uuid::Uuid::new_v4().simple()
                )
            });
        let token_path = paths.root().join("api.token");
        write_secret_file(&token_path, &token);
        state = state.with_api_token(token);
    }
    let vault_arc = store.vault().await.expect("access node local vault");
    let p2p_identity_res = {
        let vault_guard = vault_arc.read().expect("lock local vault");
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if let Some(owner_sk) = vault_guard.user_signing_key() {
            let _ = bootstrap_owner_trust(&users, &territory, owner_sk.verify_key().clone(), now_ms);
        }
        load_or_create_node_identity(
            &paths.device_key,
            &paths.root().join("device_delegation.json"),
            &vault_guard,
        )
    };
    match p2p_identity_res {
        Ok((_, node_identity)) => {
            state
                .coordinator
                .set_pqc_auth(Arc::clone(&vault_arc), node_identity.delegation.clone());
            match P2pNode::start_with_settings(
                &config.device_id,
                &paths.device_key,
                node_identity,
                users,
                territory,
                Some(store),
                Some(vault_arc),
                plugins.clone(),
                None,
                &config.p2p,
            )
            .await
            {
                Ok(p2p) => {
                    println!("iroh p2p ready: endpoint_id={}", p2p.endpoint_id());
                    attach_p2p_routing(&plugins, p2p.clone()).expect("attach P2P tool routing");
                    state = state.with_p2p(p2p);
                }
                Err(err) => {
                    eprintln!("warning: iroh p2p failed to start (continuing offline): {err}");
                }
            }
        }
        Err(err) => {
            eprintln!("warning: iroh p2p identity unavailable (continuing offline): {err}");
        }
    }

    // Load external disk-backed plugins (`js`, `command`, `mcp`) on startup.
    let plugin_summary = state.plugin_manager.reload_all().await;
    if !plugin_summary.loaded.is_empty() || !plugin_summary.errors.is_empty() {
        println!(
            "plugins loaded: {:?}, errors: {:?}",
            plugin_summary.loaded, plugin_summary.errors
        );
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    state.spawn_background_services(shutdown_rx);
    let _task_worker = state.spawn_task_completion_worker(completion_rx);

    println!(
        "animus-node listening on http://{} (data: {})",
        bound_addr,
        paths.root().display()
    );

    axum::serve(listener, build_api_router(state))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        })
        .await
        .expect("HTTP server exited with error");
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

fn write_secret_file(path: &std::path::Path, secret: &str) {
    if let Err(err) = std::fs::write(path, format!("{secret}\n")) {
        eprintln!("warning: failed to write {}: {err}", path.display());
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}
