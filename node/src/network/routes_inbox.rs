use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use uuid::Uuid;

use super::ApiState;
use crate::storage::sqlite::InboxItem;

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/inbox", get(list))
        .route("/api/v1/inbox/{id}/read", put(mark_read))
}

async fn list(State(state): State<ApiState>) -> Result<Json<Vec<InboxItem>>, StatusCode> {
    state
        .list_inbox()
        .await
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn mark_read(
    State(state): State<ApiState>,
    Path(id): Path<Uuid>,
) -> Result<Json<bool>, StatusCode> {
    match state.mark_read(id).await {
        Ok(true) => Ok(Json(true)),
        Ok(false) => Err(StatusCode::NOT_FOUND),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use uuid::Uuid;

    use crate::core::{EventEnvelope, EventPayload, ModelOutputItem};
    use crate::network::{ApiState, CallerIdentity};
    use crate::runtime::{CharacterConfig, LlmProvider, ModelRequest, NodeConfig, PluginRegistry};
    use crate::storage::{DataPaths, SqliteStore, StoreHandle};

    struct FixedLlm(String);
    impl LlmProvider for FixedLlm {
        fn complete<'a>(
            &'a self,
            _request: ModelRequest<'a>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Vec<ModelOutputItem>, String>> + Send + 'a>,
        > {
            let reply = self.0.clone();
            Box::pin(async move { Ok(vec![ModelOutputItem::Message { text: reply }]) })
        }
    }

    #[tokio::test]
    async fn proactive_inbox_monotonic_read_revocation_and_caller_isolation() {
        let dir = std::env::temp_dir().join(format!("animus-inbox-test-{}", Uuid::new_v4()));
        let paths = DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let cfg = NodeConfig::load_or_create(&dir.join("config.json"), dir.clone()).unwrap();
        let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
        let mut state = ApiState::new(paths, store, PluginRegistry::new(), cfg);
        state.llm_override = Some(Arc::new(FixedLlm("Proactive alert body".into())));
        let ch = CharacterConfig::new("cloudra", "Cloudra", "You are Cloudra.", "test-model");
        let char_uuid = ch.resolved_uuid();
        state.save_character(&ch).unwrap();
        state
            .store
            .vault()
            .await
            .unwrap()
            .write()
            .unwrap()
            .ensure_character_dek(char_uuid)
            .unwrap();

        // Trigger proactive wake -> lands in inbox unread.
        state
            .run_external_wake_sync("cloudra", "Check status".into())
            .await
            .unwrap();
        let items = state.list_inbox().await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].character, "cloudra");
        assert_eq!(items[0].text, "Proactive alert body");
        assert!(!items[0].read);
        let msg_id = Uuid::parse_str(&items[0].id).unwrap();

        // Non-owner / ungranted P2P caller must not see owner's inbox items.
        let stranger = CallerIdentity {
            user_id: "usr_stranger".into(),
            device_id: "dev_stranger".into(),
            tier: animus_crypto::DeviceTrustTier::StandardDevice,
        };
        assert!(
            state
                .list_inbox_for_caller(&stranger)
                .await
                .unwrap()
                .is_empty()
        );

        // Mark read -> stays read even if an out-of-order unread receipt arrives later.
        assert!(state.mark_read(msg_id).await.unwrap());
        let late_unread = EventEnvelope::new(
            Uuid::now_v7(),
            char_uuid,
            1_700_000_000_000,
            "other-device",
            EventPayload::InboxReceipt {
                message_id: msg_id,
                read: false,
            },
        )
        .unwrap();
        state.store.append_local(late_unread).await.unwrap();
        let after = state.list_inbox().await.unwrap();
        assert_eq!(after.len(), 1);
        assert!(after[0].read);

        // Revoking the underlying message hides it from inbox.
        let events = state.store.load_events(char_uuid).await.unwrap();
        let exp_id = events
            .iter()
            .find_map(|e| {
                if e.event_id == msg_id {
                    e.payload.experience_id()
                } else {
                    None
                }
            })
            .unwrap();
        let revoke = EventEnvelope::new(
            Uuid::now_v7(),
            char_uuid,
            1_700_000_000_100,
            "test-device",
            EventPayload::EventRevoked {
                experience_id: exp_id,
                target_event_ids: vec![msg_id],
                reason: Some("retracted".into()),
            },
        )
        .unwrap();
        state.store.append_local(revoke).await.unwrap();
        assert!(state.list_inbox().await.unwrap().is_empty());

        let _ = std::fs::remove_dir_all(dir);
    }
}
