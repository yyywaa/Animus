use animus_node::{
    core::{ContextItem, EventPayload, ModelOutputItem, boards::{self, LEDGER}},
    network::{ApiState, build_api_router},
    runtime::{BoxFuture, CharacterConfig, LlmProvider, ModelRequest, NodeConfig, PluginRegistry},
    storage::{DataPaths, SqliteStore, StoreHandle},
};
use axum::{Router, body::{Body, to_bytes}, http::Request};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
use tower::ServiceExt;
use uuid::Uuid;

struct Speakers(AtomicUsize);

impl LlmProvider for Speakers {
    fn complete<'a>(&'a self, _: ModelRequest<'a>) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        panic!("No general-purpose tools in board turns")
    }

    fn complete_with_tools<'a>(&'a self, request: ModelRequest<'a>, tools: &'a [Value])
        -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>>
    {
        Box::pin(async move {
            let index = self.0.fetch_add(1, Ordering::SeqCst);
            let raw = serde_json::to_string(request.input).unwrap();
            assert!(tools.iter().all(|tool| tool["name"].as_str().unwrap().starts_with("board_")));
            assert!(!raw.contains("private-user-message"));
            if request.model == "b" { assert!(!raw.contains("private-a")); }
            let (name, args) = if index % 2 == 0 {
                assert!(!raw.contains("public-question"));
                ("board_read", json!({}))
            } else {
                assert!(raw.contains("public-question"));
                assert!(matches!(request.input.last(), Some(ContextItem::FunctionCallOutput { .. })));
                if request.model == "a" {
                    ("board_post", json!({"text":"public-answer @b"}))
                } else {
                    assert!(raw.contains("public-answer"));
                    ("board_pass", json!({}))
                }
            };
            Ok(vec![
                ModelOutputItem::Reasoning { item_id:None, summary:vec!["hidden-thought".into()],encrypted_content:None },
                ModelOutputItem::ToolCall { call_id:format!("call_{index}"),tool_name:name.into(),arguments_json:args.to_string() },
            ])
        })
    }
}

async fn post(router: &Router, path: &str, payload: Value) -> Value {
    let response = router.clone().oneshot(Request::post(path)
        .header("Content-Type", "application/json")
        .body(Body::from(payload.to_string())).unwrap()).await.unwrap();
    assert!(response.status().is_success());
    serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap()
}

#[tokio::test]
async fn only_invited_characters_may_read_and_post_once_without_leaking_private_context() {
    let root = std::env::temp_dir().join(format!("animus-board-{}", Uuid::new_v4()));
    let paths = DataPaths::from_root(&root);
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let model = Arc::new(Speakers(AtomicUsize::new(0)));
    let state = ApiState::new(paths, store.clone(), PluginRegistry::new(), NodeConfig::default_for_root(root.clone()))
        .with_llm_override(model.clone());
    for id in ["a","b","c"] {
        state.save_character(&CharacterConfig::new(id,id,format!("private-{id}"),id)).unwrap();
    }
    store.append_local(animus_node::core::EventEnvelope::new(
        Uuid::new_v4(), "a", 10, "mac", EventPayload::InputRecorded {
            origin: animus_node::core::InputOrigin::UserClient, experience_id: Uuid::now_v7(),
            content: "private-user-message".into(),
        },
    ).unwrap()).await.unwrap();
    let app = build_api_router(state);
    let board = post(&app, "/api/v1/boards", json!({"name":"Group", "members":["a","b","c"]})).await;
    let id = Uuid::parse_str(board["id"].as_str().unwrap()).unwrap();
    let path = format!("/api/v1/boards/{id}");
    let message = json!({"id":Uuid::now_v7(), "text":"public-question @a @b @c", "muted":["c"]});
    assert_eq!(post(&app, &path, message.clone()).await["accepted"], true);
    assert_eq!(post(&app, &path, message).await["accepted"], false);
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        loop {
            let events = store.load_for_fold(LEDGER).await.unwrap();
            assert!(!serde_json::to_string(&events).unwrap().contains("hidden-thought"));
            let all = boards::fold(&events);
            let turn = &all[&id].turns[0];
            if turn.replies.len() == 2 {
                assert!(matches!(turn.replies["a"], boards::Response::Posted { .. }));
                assert!(matches!(turn.replies["b"], boards::Response::Passed));
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let events = store.load_for_fold(LEDGER).await.unwrap();
    let snapshot = boards::fold(&events);
    assert!(snapshot[&id].targets("email@a.invalid", &[], false).is_empty());
    assert_eq!(snapshot[&id].targets("hello", &["b".into()], true), ["a","c"]);
    assert_eq!(model.0.load(Ordering::SeqCst), 4);
    assert_eq!(store.load_for_fold("a").await.unwrap().len(), 1);
    assert!(store.load_for_fold("b").await.unwrap().is_empty());
    let _ = std::fs::remove_dir_all(root);
}
