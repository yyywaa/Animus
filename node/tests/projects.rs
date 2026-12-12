use animus_node::{
    core::{EventEnvelope, EventPayload, InputOrigin},
    network::{ApiState, build_api_router},
    runtime::{CharacterConfig, NodeConfig, PluginRegistry},
    storage::{DataPaths, SqliteStore, StoreHandle},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

async fn call(app: &Router, method: &str, path: &str, data: Value) -> (u16, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("Content-Type", "application/json")
                .body(Body::from(data.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    (
        resp.status().as_u16(),
        serde_json::from_slice(&to_bytes(resp.into_body(), 65536).await.unwrap())
            .unwrap_or_default(),
    )
}

#[tokio::test]
async fn projects_keep_authority_local_and_resolve_only_linked_files() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("project-{}", Uuid::new_v4()));
    let workspace = root.join("work");
    let folder = workspace.join("site");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("note.txt"), "contents").unwrap();
    fs::write(workspace.join("outside"), "private").unwrap();
    let state_for = |device: &str| {
        let paths = DataPaths::from_root(root.join(device));
        let db = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
        let state = ApiState::new(
            paths,
            db,
            PluginRegistry::new(),
            NodeConfig::default_for_root(workspace.clone()),
        );
        for id in ["a", "b"] {
            state
                .save_character(&CharacterConfig::new(id, id, "hi", "mock"))
                .unwrap();
        }
        state
    };
    let mac = state_for("one");
    let other = state_for("two");
    let app = build_api_router(mac.clone());
    let path = "/api/v1/characters/a/projects";
    let project = call(
        &app,
        "POST",
        path,
        json!({"action":"create","name":"Project","brief":"website"}),
    )
    .await
    .1["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bind = format!("{path}/{project}/root");
    assert_eq!(call(&app, "PUT", &bind, json!({"path":root})).await.0, 400);
    assert_eq!(
        call(&app, "PUT", &bind, json!({"path":folder})).await.0,
        200
    );
    let link = |relative: &str| json!({"action":"link","project":project,"item":{"kind":"file","relative":relative}});
    assert_eq!(call(&app, "POST", path, link("../outside")).await.0, 400);
    let file = call(&app, "POST", path, link("note.txt")).await.1;
    assert!(file["id"].is_string());
    let exp = Uuid::now_v7();
    mac.store
        .append_local(
            EventEnvelope::new(
                Uuid::now_v7(),
                "b",
                10,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp,
                    origin: InputOrigin::UserClient,
                    content: "other".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let foreign = json!({"action":"link","project":project,"item":{"kind":"experience","id":exp}});
    assert_eq!(call(&app, "POST", path, foreign).await.0, 404);
    let todo = call(
        &app,
        "POST",
        path,
        json!({"action":"link","project":project,"item":{"kind":"todo","text":"deploy"}}),
    )
    .await
    .1;
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            json!({"action":"finish","project":project,"link":todo["id"]})
        )
        .await
        .0,
        200
    );
    let list = call(&app, "GET", path, json!({})).await.1;
    assert_eq!(list["projects"][0]["finished"][0], todo["id"]);
    let events = mac.store.load_for_fold("a").await.unwrap();
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains(&workspace.to_string_lossy().to_string())
    );
    other.store.append_local_batch(events).await.unwrap();
    for state in [&mac, &other] {
        state.get_or_load_runtime("a").await.unwrap();
        state.get_or_load_runtime("b").await.unwrap();
    }
    let args = json!({"id":project,"link":file["id"]});
    let read = |peer: &ApiState, cid: &str| {
        let registry = peer.plugins.clone();
        let cid = cid.to_string();
        let args = args.clone();
        async move { registry.invoke("project.read", args, Some(cid)).await }
    };
    assert_eq!(read(&mac, "a").await.unwrap()["content"], "contents");
    assert!(read(&mac, "b").await.is_err());
    assert!(read(&other, "a").await.is_err());
    #[cfg(unix)]
    {
        fs::remove_file(folder.join("note.txt")).unwrap();
        std::os::unix::fs::symlink(workspace.join("outside"), folder.join("note.txt")).unwrap();
        assert!(read(&mac, "a").await.is_err());
    }
    assert_eq!(call(&app, "PUT", &bind, json!({"path":null})).await.0, 200);
    assert!(read(&mac, "a").await.is_err());
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            json!({"action":"archive","project":project})
        )
        .await
        .0,
        200
    );
    assert_eq!(
        call(&app, "GET", path, json!({})).await.1["projects"],
        json!([])
    );
    let _ = fs::remove_dir_all(root);
}
