#![allow(dead_code)]

//! Shared semantic mock LLM router and multi-scope Dreaming fixture.
//!
//! Purpose: test LLM calls are dispatched by what the request *means*
//! (exploration, a target `MemorySlot`, letter, skill reflection, Fix,
//! Compact, or chat), never by call index. The router records every request
//! so tests can assert on captured inputs and tool schemas.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use animus_node::core::{
    CharacterPolicy, ContextItem, ContextRole, EventEnvelope, EventPayload, ExperienceKind,
    GroupAccessRole, InputOrigin, MemorySlot, ModelOutputItem,
};
use animus_node::runtime::{BoxFuture, LlmProvider, ModelRequest};
use std::future::Future;
use std::pin::Pin;
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DreamCallKind {
    Explore,
    Layer(MemorySlot),
    Letter,
    SkillReflection,
    Fix,
    Compact,
    Chat,
}

#[derive(Debug, Clone)]
pub struct CapturedCall {
    pub kind: DreamCallKind,
    pub model: String,
    pub input: Vec<ContextItem>,
    pub tools: Vec<Value>,
    pub prompt_cache_key: Option<String>,
}

impl CapturedCall {
    /// All textual context in the request (messages, function calls and
    /// textual tool outputs), joined for assertions.
    pub fn text(&self) -> String {
        self.input
            .iter()
            .map(|item| match item {
                ContextItem::Message { content, .. } => content.clone(),
                ContextItem::FunctionCall { arguments, .. } => arguments.clone(),
                ContextItem::FunctionCallOutput { output, .. } => {
                    output.text_content().unwrap_or_default().to_string()
                }
                ContextItem::Reasoning { .. } => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn system_text(&self) -> String {
        self.input
            .iter()
            .filter_map(|item| match item {
                ContextItem::Message {
                    role: ContextRole::System,
                    content,
                } => Some(content.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub fn tool_name(tool: &Value) -> Option<&str> {
    tool.get("name")
        .and_then(Value::as_str)
        .or_else(|| {
            tool.get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
        })
}

fn is_readonly_experience_tool(name: &str) -> bool {
    matches!(
        name,
        "experience_list"
            | "experience_search"
            | "experience_open"
            | "experience_expand_compact"
            | "experience.list"
            | "experience.search"
            | "experience.open"
            | "experience.expand_compact"
    )
}

fn parse_slot_label(label: &str) -> Option<MemorySlot> {
    let label = label.trim();
    if label == "Soul" {
        return Some(MemorySlot::Soul);
    }
    let parse_user = |prefix: &str| {
        label
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(')'))
            .map(str::trim)
            .filter(|uid| !uid.is_empty())
            .map(str::to_string)
    };
    if let Some(user_id) = parse_user("PrivateRecent (") {
        return Some(MemorySlot::PrivateRecent { user_id });
    }
    if let Some(user_id) = parse_user("PrivateLongTerm (") {
        return Some(MemorySlot::PrivateLongTerm { user_id });
    }
    if let Some(user_id) = parse_user("Relationship (") {
        return Some(MemorySlot::Relationship { user_id });
    }
    None
}

fn parse_layer_slot(system: &str) -> Option<MemorySlot> {
    let marker = "The page open in front of you is ";
    let start = system.find(marker)? + marker.len();
    let rest = &system[start..];
    let label = rest.split(['.', '\n']).next()?;
    parse_slot_label(label)
}

fn classify_request(
    input: &[ContextItem],
    tools: &[Value],
    has_cache_key: bool,
) -> Option<DreamCallKind> {
    let system = input
        .iter()
        .filter_map(|item| match item {
            ContextItem::Message {
                role: ContextRole::System,
                content,
            } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");

    if system.contains("isolated conflict-resolution merger") {
        return Some(DreamCallKind::Fix);
    }
    if system.contains("You're an Animus, leaving a note for yourself in the middle of a conversation")
    {
        return Some(DreamCallKind::Compact);
    }
    if system.contains("autonomous Skill Reflection pass") {
        return Some(DreamCallKind::SkillReflection);
    }
    if tools
        .iter()
        .filter_map(tool_name)
        .any(is_readonly_experience_tool)
        || system.contains("For a little while, there's nobody waiting for an answer.")
    {
        return Some(DreamCallKind::Explore);
    }
    if system.contains("Morning will come soon") {
        return Some(DreamCallKind::Letter);
    }
    if let Some(slot) = parse_layer_slot(&system) {
        return Some(DreamCallKind::Layer(slot));
    }
    if has_cache_key || tools.iter().filter_map(tool_name).any(|name| name == "run_js") {
        return Some(DreamCallKind::Chat);
    }
    None
}

type SemanticHandler = Arc<
    dyn Fn(CapturedCall) -> Pin<Box<dyn Future<Output = Result<Vec<ModelOutputItem>, String>> + Send>>
        + Send
        + Sync,
>;

pub struct SemanticDreamLlm {
    calls: Mutex<Vec<CapturedCall>>,
    handler: SemanticHandler,
}

impl SemanticDreamLlm {
    pub fn new<F>(handler: F) -> Self
    where
        F: Fn(&CapturedCall) -> Result<Vec<ModelOutputItem>, String> + Send + Sync + 'static,
    {
        Self {
            calls: Mutex::new(Vec::new()),
            handler: Arc::new(move |captured| {
                let result = handler(&captured);
                Box::pin(async move { result })
            }),
        }
    }

    /// Async handler variant used when a test must block a model call (for
    /// cancellation/lease-loss tests).
    pub fn new_async<F>(handler: F) -> Self
    where
        F: Fn(CapturedCall) -> BoxFuture<'static, Result<Vec<ModelOutputItem>, String>>
            + Send
            + Sync
            + 'static,
    {
        Self {
            calls: Mutex::new(Vec::new()),
            handler: Arc::new(handler),
        }
    }

    pub fn calls(&self) -> Vec<CapturedCall> {
        self.calls.lock().expect("lock captured calls").clone()
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().expect("lock captured calls").len()
    }

    pub fn calls_of(&self, kind: &DreamCallKind) -> Vec<CapturedCall> {
        self.calls()
            .into_iter()
            .filter(|call| &call.kind == kind)
            .collect()
    }

    fn handle(
        &self,
        request: ModelRequest<'_>,
        tools: Vec<Value>,
    ) -> BoxFuture<'_, Result<Vec<ModelOutputItem>, String>> {
        let Some(kind) = classify_request(request.input, &tools, request.prompt_cache_key.is_some())
        else {
            panic!(
                "unexpected LLM request (no semantic classifier matched): {}",
                serde_json::to_string(request.input).unwrap_or_default()
            );
        };
        let captured = CapturedCall {
            kind,
            model: request.model.to_string(),
            input: request.input.to_vec(),
            tools,
            prompt_cache_key: request.prompt_cache_key.map(str::to_string),
        };
        self.calls.lock().expect("lock captured calls").push(captured.clone());
        (self.handler)(captured)
    }
}

impl LlmProvider for SemanticDreamLlm {
    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        self.handle(request, Vec::new())
    }

    fn complete_with_usage<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<animus_node::runtime::ModelCompletion, String>> {
        let fut = self.handle(request, Vec::new());
        Box::pin(async move {
            fut.await.map(|items| animus_node::runtime::ModelCompletion { items, usage: None })
        })
    }

    fn complete_with_tools<'a>(
        &'a self,
        request: ModelRequest<'a>,
        tools: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        self.handle(request, tools.to_vec())
    }
}

/// Wraps a semantic handler into both the concrete router (for inspecting
/// captured calls) and a `dyn LlmProvider` handle to pass to production code.
pub fn semantic_llm<F>(handler: F) -> (Arc<SemanticDreamLlm>, Arc<dyn LlmProvider>)
where
    F: Fn(&CapturedCall) -> Result<Vec<ModelOutputItem>, String> + Send + Sync + 'static,
{
    let concrete = Arc::new(SemanticDreamLlm::new(handler));
    let llm: Arc<dyn LlmProvider> = concrete.clone();
    (concrete, llm)
}

/// Runs Dreaming through the unified production entrypoint without peer/cloud
/// handles (used by unit-style integration tests).
pub async fn run_dream_result(
    store: &animus_node::storage::StoreHandle,
    llm: &Arc<dyn LlmProvider>,
    character_uuid: Uuid,
    device_id: &str,
    model: &str,
) -> Result<animus_node::runtime::DreamRunResult, String> {
    animus_node::runtime::DreamingEngine::run(
        animus_node::runtime::DreamRunConfig {
            character_uuid,
            character_id: "test-character",
            base_instructions: "",
            device_id,
            model,
            reasoning_effort: None,
            emit_stream: None,
            emit_state: None,
        },
        store,
        llm,
        None,
        None,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
    .await
}

pub async fn run_dream_outcome(
    store: &animus_node::storage::StoreHandle,
    llm: &Arc<dyn LlmProvider>,
    character_uuid: Uuid,
    device_id: &str,
    model: &str,
) -> Result<animus_node::runtime::DreamOutcome, String> {
    run_dream_result(store, llm, character_uuid, device_id, model)
        .await
        .map(|result| result.outcome)
}

/// Same as [`semantic_llm`] but with an async handler so tests can block an
/// in-flight model request and observe cancellation/lease loss.
pub fn semantic_llm_async<F>(handler: F) -> (Arc<SemanticDreamLlm>, Arc<dyn LlmProvider>)
where
    F: Fn(CapturedCall) -> BoxFuture<'static, Result<Vec<ModelOutputItem>, String>>
        + Send
        + Sync
        + 'static,
{
    let concrete = Arc::new(SemanticDreamLlm::new_async(handler));
    let llm: Arc<dyn LlmProvider> = concrete.clone();
    (concrete, llm)
}

/// Convenience constructor for a text-only `ModelOutputItem::Message`.
pub fn message(text: impl Into<String>) -> ModelOutputItem {
    ModelOutputItem::Message { text: text.into() }
}

pub fn layer_no_update() -> Vec<ModelOutputItem> {
    vec![message(r#"{"should_update": false, "content": null}"#)]
}

pub fn layer_update(content: &str) -> Vec<ModelOutputItem> {
    vec![message(
        serde_json::json!({ "should_update": true, "content": content }).to_string(),
    )]
}

pub fn skill_no_update() -> Vec<ModelOutputItem> {
    vec![message(
        r#"{"should_update": false, "reason": "", "operations": []}"#,
    )]
}

pub fn letter_text(text: &str) -> Vec<ModelOutputItem> {
    vec![message(text)]
}

fn fixture_event(
    character_uuid: Uuid,
    occurred_at: i64,
    device: &str,
    payload: EventPayload,
) -> EventEnvelope {
    EventEnvelope::new(Uuid::now_v7(), character_uuid, occurred_at, device, payload)
        .expect("valid fixture event")
}

/// Character A has owner Direct #1 (snow in a CompactCheckpoint plus newer
/// uncovered messages), owner Direct #2 (sync debugging), friend Direct
/// (private secret), and a Group experience (both speakers + one revoked
/// message). Character B is a separate character with its own owner Direct
/// experience.
pub struct DreamFixture {
    pub character_a: Uuid,
    pub character_b: Uuid,
    pub owner: String,
    pub friend: String,
    pub exp_owner_1: Uuid,
    pub exp_owner_2: Uuid,
    pub exp_friend: Uuid,
    pub exp_group: Uuid,
    pub exp_owner_b: Uuid,
    pub covered_snow_event_id: Uuid,
    pub checkpoint_event_id: Uuid,
    pub revoked_group_event_id: Uuid,
    pub events_a: Vec<EventEnvelope>,
    pub events_b: Vec<EventEnvelope>,
}

impl DreamFixture {
    pub const SNOW_QUOTE: &'static str = "长沙下了好大的雪";
    pub const FRIEND_ONLY_SECRET_TOKEN: &'static str = "FRIEND_ONLY_SECRET_TOKEN";
    pub const CHAR_B_SECRET_TOKEN: &'static str = "CHAR_B_SECRET_TOKEN";

    pub fn new() -> Self {
        let character_a = Uuid::from_u128(0xAAAA_AAAA_AAAA_4AAA_8AAA_AAAA_AAAA_AAAA);
        let character_b = Uuid::from_u128(0xBBBB_BBBB_BBBB_4BBB_8BBB_BBBB_BBBB_BBBB);
        let owner = "usr_owner".to_string();
        let friend = "usr_friend".to_string();

        let exp_owner_1 = Uuid::now_v7();
        let exp_owner_2 = Uuid::now_v7();
        let exp_friend = Uuid::now_v7();
        let exp_group = Uuid::now_v7();
        let exp_owner_b = Uuid::now_v7();

        let base = 1_733_600_000_000i64;
        let mut events_a = Vec::new();

        let policy = CharacterPolicy {
            owner_user_id: owner.clone(),
            direct_chat_users: BTreeSet::from([friend.clone()]),
            group_members: BTreeMap::from([(friend.clone(), GroupAccessRole::Chat)]),
            ..CharacterPolicy::default()
        };
        events_a.push(fixture_event(
            character_a,
            base,
            "mac",
            EventPayload::CharacterPolicyUpdated {
                policy,
                base_revision: 0,
                auth_claim: None,
            },
        ));

        // Owner Direct #1: the snow statement lives inside the compacted summary.
        events_a.push(fixture_event(
            character_a,
            base + 100,
            "mac",
            EventPayload::ExperienceCreated {
                category: animus_node::core::ExperienceCategory::Conversation,
                experience_id: exp_owner_1,
                title: Some("Snow chat".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: owner.clone(),
                },
                participants: BTreeSet::from([owner.clone()]),
                tags: BTreeSet::new(),
            },
        ));
        let snow_event = fixture_event(
            character_a,
            base + 110,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_owner_1,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(owner.clone()),
                content: Self::SNOW_QUOTE.to_string(),
            },
        );
        let covered_snow_event_id = snow_event.event_id;
        events_a.push(snow_event);
        let checkpoint_event = fixture_event(
            character_a,
            base + 120,
            "mac",
            EventPayload::CompactCheckpoint {
                experience_id: exp_owner_1,
                trigger: animus_node::core::CompactTrigger::ContextLimit,
                model: "gpt-5".into(),
                previous_checkpoint_id: None,
                covered_event_ids: vec![covered_snow_event_id],
                references: vec![],
                summary: format!("他跟我说，{}。", Self::SNOW_QUOTE),
            },
        );
        let checkpoint_event_id = checkpoint_event.event_id;
        events_a.push(checkpoint_event);
        events_a.push(fixture_event(
            character_a,
            base + 130,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_owner_1,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(owner.clone()),
                content: "E1_POST_COMPACT_SYNC_MSG".into(),
            },
        ));

        // Owner Direct #2: sync debugging discussion.
        events_a.push(fixture_event(
            character_a,
            base + 200,
            "pc",
            EventPayload::ExperienceCreated {
                category: animus_node::core::ExperienceCategory::Conversation,
                experience_id: exp_owner_2,
                title: Some("Sync debugging".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: owner.clone(),
                },
                participants: BTreeSet::from([owner.clone()]),
                tags: BTreeSet::new(),
            },
        ));
        events_a.push(fixture_event(
            character_a,
            base + 210,
            "pc",
            EventPayload::InputRecorded {
                experience_id: exp_owner_2,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(owner.clone()),
                content: "我们在排查同步的 cloud_seq 游标问题。".into(),
            },
        ));
        events_a.push(fixture_event(
            character_a,
            base + 220,
            "pc",
            EventPayload::InputRecorded {
                experience_id: exp_owner_2,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(owner.clone()),
                content: "E2_SYNC_DEBUG_MSG".into(),
            },
        ));

        // Friend Direct: distinctive private phrase.
        events_a.push(fixture_event(
            character_a,
            base + 300,
            "mac",
            EventPayload::ExperienceCreated {
                category: animus_node::core::ExperienceCategory::Conversation,
                experience_id: exp_friend,
                title: Some("Friend chat".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: friend.clone(),
                },
                participants: BTreeSet::from([friend.clone()]),
                tags: BTreeSet::new(),
            },
        ));
        events_a.push(fixture_event(
            character_a,
            base + 310,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_friend,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(friend.clone()),
                content: Self::FRIEND_ONLY_SECRET_TOKEN.to_string(),
            },
        ));

        // Group: messages from both speakers plus one revoked message.
        events_a.push(fixture_event(
            character_a,
            base + 400,
            "mac",
            EventPayload::ExperienceCreated {
                category: animus_node::core::ExperienceCategory::Conversation,
                experience_id: exp_group,
                title: Some("Group sync".into()),
                summary: None,
                kind: ExperienceKind::Group,
                participants: BTreeSet::from([owner.clone(), friend.clone()]),
                tags: BTreeSet::new(),
            },
        ));
        events_a.push(fixture_event(
            character_a,
            base + 410,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_group,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(owner.clone()),
                content: "GROUP_OWNER_MSG".into(),
            },
        ));
        events_a.push(fixture_event(
            character_a,
            base + 420,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_group,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(friend.clone()),
                content: "GROUP_FRIEND_MSG".into(),
            },
        ));
        let revoked = fixture_event(
            character_a,
            base + 430,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_group,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(friend.clone()),
                content: "GROUP_REVOKED_MSG".into(),
            },
        );
        let revoked_group_event_id = revoked.event_id;
        events_a.push(revoked);
        events_a.push(fixture_event(
            character_a,
            base + 440,
            "mac",
            EventPayload::EventRevoked {
                experience_id: exp_group,
                target_event_ids: vec![revoked_group_event_id],
                reason: Some("fixture revoke".into()),
            },
        ));

        // Character B: separate character, own owner Direct experience.
        let mut events_b = Vec::new();
        events_b.push(fixture_event(
            character_b,
            base,
            "vps",
            EventPayload::CharacterPolicyUpdated {
                policy: CharacterPolicy::new(owner.clone()),
                base_revision: 0,
                auth_claim: None,
            },
        ));
        events_b.push(fixture_event(
            character_b,
            base + 100,
            "vps",
            EventPayload::ExperienceCreated {
                category: animus_node::core::ExperienceCategory::Conversation,
                experience_id: exp_owner_b,
                title: Some("Character B private".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: owner.clone(),
                },
                participants: BTreeSet::from([owner.clone()]),
                tags: BTreeSet::new(),
            },
        ));
        events_b.push(fixture_event(
            character_b,
            base + 110,
            "vps",
            EventPayload::InputRecorded {
                experience_id: exp_owner_b,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(owner.clone()),
                content: Self::CHAR_B_SECRET_TOKEN.to_string(),
            },
        ));

        Self {
            character_a,
            character_b,
            owner,
            friend,
            exp_owner_1,
            exp_owner_2,
            exp_friend,
            exp_group,
            exp_owner_b,
            covered_snow_event_id,
            checkpoint_event_id,
            revoked_group_event_id,
            events_a,
            events_b,
        }
    }

    /// An event that arrives *after* the first Dreaming pass but carries an
    /// older timestamp, appended to Owner Direct #1.
    pub fn late_owner_1_event(&self, content: &str) -> EventEnvelope {
        fixture_event(
            self.character_a,
            1_733_600_000_105,
            "pc",
            EventPayload::InputRecorded {
                experience_id: self.exp_owner_1,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(self.owner.clone()),
                content: content.to_string(),
            },
        )
    }

    pub fn appended_event(
        &self,
        experience_id: Uuid,
        speaker_user_id: &str,
        content: &str,
        occurred_at: i64,
    ) -> EventEnvelope {
        fixture_event(
            self.character_a,
            occurred_at,
            "pc",
            EventPayload::InputRecorded {
                experience_id,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(speaker_user_id.to_string()),
                content: content.to_string(),
            },
        )
    }

    pub async fn seed_a(&self, store: &animus_node::storage::StoreHandle) {
        store
            .append_local_batch(self.events_a.clone())
            .await
            .expect("seed fixture character A");
    }

    pub async fn seed_b(&self, store: &animus_node::storage::StoreHandle) {
        store
            .append_local_batch(self.events_b.clone())
            .await
            .expect("seed fixture character B");
    }
}
