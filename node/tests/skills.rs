use std::sync::Arc;
use animus_node::{
    core::{EventEnvelope, EventPayload, InputOrigin, ModelOutputItem},
    network::{ApiState, build_api_router},
    runtime::{BoxFuture, CharacterConfig, LlmProvider, ModelRequest, NodeConfig, PluginRegistry},
    storage::{DataPaths, SqliteStore, StoreHandle},
};
use axum::{Router, body::{Body, to_bytes}, http::Request};
use serde_json::{Value,json};
use tower::ServiceExt;
use uuid::Uuid;

struct Extract;
impl LlmProvider for Extract {
    fn complete<'a>(&'a self, request: ModelRequest<'a>) -> BoxFuture<'a,Result<Vec<ModelOutputItem>,String>> {
        Box::pin(async move {
            let text = serde_json::to_string(request.input).unwrap();
            assert!(text.contains("visible method"));
            assert!(!text.contains("private"));
            assert!(!text.contains("revoked"));
            Ok(vec![ModelOutputItem::Message { text:json!({"title":"Draft","guide":"Verify output"}).to_string() }])
        })
    }
}

async fn request(app:&Router, method:&str, path:&str, payload:Value) -> (u16,Value) {
    let resp = app.clone().oneshot(Request::builder().method(method).uri(path)
        .header("Content-Type","application/json").body(Body::from(payload.to_string())).unwrap()).await.unwrap();
    (resp.status().as_u16(),serde_json::from_slice(&to_bytes(resp.into_body(),65536).await.unwrap()).unwrap_or_default())
}

#[tokio::test]
async fn skill_requires_review_and_cannot_cross_character_or_revocation_boundaries() {
    let root=std::env::temp_dir().join(format!("skills-{}",Uuid::new_v4()));
    let paths=DataPaths::from_root(&root);
    let store=StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let plugins=PluginRegistry::new();
    let state=ApiState::new(paths.clone(),store.clone(),plugins.clone(),NodeConfig::default_for_root(root.clone()))
        .with_llm_override(Arc::new(Extract));
    for id in ["a","b"] {
        state.save_character(&CharacterConfig::new(id,id,"private","demo")).unwrap();
        state.get_or_load_runtime(id).await.unwrap();
    }
    let app=build_api_router(state);
    let exp=Uuid::now_v7();
    let revoked=Uuid::now_v7();
    let payloads=[
        (revoked, EventPayload::InputRecorded {experience_id:exp,origin:InputOrigin::UserClient,content:"revoked".into()}),
        (Uuid::now_v7(), EventPayload::InputRecorded {experience_id:exp,origin:InputOrigin::SystemPrompt,content:"private system".into()}),
        (Uuid::now_v7(), EventPayload::AgentStepCompleted {experience_id:exp,model:"demo".into(),outputs:vec![
            ModelOutputItem::Reasoning{item_id:None,summary:vec!["private reasoning".into()],encrypted_content:None},
            ModelOutputItem::Message{text:"visible method".into()},
        ],tool_results:vec![]}),
        (Uuid::now_v7(), EventPayload::EventRevoked{experience_id:exp,target_event_ids:vec![revoked],reason:None}),
    ];
    for (id,payload) in payloads {
        store.append_local(EventEnvelope::new(id,"a",12,"mac",payload).unwrap()).await.unwrap();
    }
    let base="/api/v1/characters/a/skills";
    let (status,draft)=request(&app,"POST",&format!("{base}/learn"),json!({"source":exp})).await;
    assert_eq!(status,200);
    assert_eq!(draft["title"],"Draft");
    assert_eq!(request(&app,"GET",base,json!({})).await.1,json!([]));
    let reviewed=json!({"source":exp,"title":"Reviewed","guide":"Check logs"});
    assert_eq!(request(&app,"POST","/api/v1/characters/b/skills",reviewed.clone()).await.0,404);
    let (status,saved)=request(&app,"POST",base,reviewed).await;
    assert_eq!(status,200);
    let id=saved["id"].as_str().unwrap();
    let args=json!({"id":format!("skill://{id}")});
    assert_eq!(plugins.invoke("skill.read",args.clone(),Some("a".into())).await.unwrap()["guide"],"Check logs");
    assert!(plugins.invoke("skill.read",args.clone(),Some("b".into())).await.is_err());
    assert_eq!(request(&app,"DELETE",&format!("{base}/{id}"),json!({})).await.0,200);
    assert!(plugins.invoke("skill.read",args,Some("a".into())).await.is_err());
    assert_eq!(request(&app,"GET",base,json!({})).await.1,json!([]));
    let _=std::fs::remove_dir_all(root);
}
