use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::core::{
    CompactReference, CompactTrigger, CoreState, EventEnvelope, EventPayload, ExperienceKind,
    GroupAccessRole, InputOrigin, LocalContext, ModelOutputItem, ToolCallResult,
    ExecutionReceipt,
};
use crate::storage::StoreHandle;

use super::character::CharacterConfig;
use super::compact::{CompactEngine, CompactOutcome};
use super::llm::{
    LlmProvider, ModelRequest, RUN_JS_TOOL_NAME, RunJsArgs, StreamDelta, StreamDeltaField,
};
use super::plugin::PluginRegistry;
use super::sandbox::JsSandbox;
use super::tools::TaskCompletionNotice;
use super::tools::fs::read_local_image_data_url;
use crate::core::{ExperienceVisibilityScope, is_experience_visible};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub experience_id: Uuid,
    pub steps_executed: usize,
    pub final_message: Option<String>,
    pub final_event_id: Option<Uuid>,
}

/// Structured, field-tagged stream events emitted to frontends over SSE.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuntimeStreamEvent {
    InputAlreadyRecorded {
        experience_id: Uuid,
    },
    InputQueued {
        text: String,
    },
    InputInjected {
        experience_id: Uuid,
        event_id: Uuid,
        text: String,
    },
    TurnStarted {
        character_id: String,
        experience_id: Uuid,
    },
    Delta {
        step: usize,
        field: StreamDeltaField,
        #[serde(skip_serializing_if = "Option::is_none")]
        item_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        delta: String,
    },
    ToolStarted {
        step: usize,
        call_id: String,
        tool_name: String,
        arguments_json: String,
    },
    ToolFinished {
        step: usize,
        call_id: String,
        output: String,
        is_error: bool,
        /// Where the plugin operation was attempted and, when confirmed, executed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<ExecutionReceipt>,
        /// All receipts reported by this tool call (a script may call multiple tools).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        receipts: Vec<ExecutionReceipt>,
    },
    StepCommitted {
        step: usize,
        event_id: Uuid,
    },
    Compacted {
        experience_id: Uuid,
        checkpoint_event_id: Uuid,
        covered_count: usize,
        trigger: CompactTrigger,
    },
    TurnCompleted {
        experience_id: Uuid,
        steps_executed: usize,
        final_message: Option<String>,
    },
    TurnCancelled {
        experience_id: Uuid,
        steps_executed: usize,
    },
    Error {
        message: String,
    },
}

/// A user message submitted while a character turn is already running.
/// Drained and committed between steps so the active loop sees it immediately
/// without waiting for the entire multi-step turn to finish.
#[derive(Debug, Clone)]
pub struct PendingInput {
    pub experience_id: Option<Uuid>,
    pub speaker_user_id: String,
    pub text: String,
    pub request_id: Option<Uuid>,
}

#[derive(Default)]
struct TurnControlInner {
    active_experience_id: Option<Uuid>,
    cancel_tx: Option<watch::Sender<bool>>,
    pending_inputs: VecDeque<PendingInput>,
}

/// Per-character shared control handle enabling lock-free mid-turn input
/// queuing and cooperative cancellation while `CharacterRuntime` is locked.
#[derive(Clone, Default)]
pub struct TurnControl {
    inner: Arc<StdMutex<TurnControlInner>>,
}

struct TurnGuard {
    control: TurnControl,
    finished: bool,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        if !self.finished {
            let mut inner = self.control.inner.lock().unwrap();
            inner.active_experience_id = None;
            inner.cancel_tx = None;
        }
    }
}

impl TurnControl {
    pub fn is_active(&self) -> bool {
        self.inner.lock().unwrap().active_experience_id.is_some()
    }

    pub fn try_enqueue_if_active(&self, input: PendingInput) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some(active_exp) = inner.active_experience_id else {
            return false;
        };
        if input.experience_id.is_none() || input.experience_id == Some(active_exp) {
            inner.pending_inputs.push_back(input);
            true
        } else {
            false
        }
    }

    pub fn cancel(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        if let Some(tx) = &inner.cancel_tx {
            let _ = tx.send(true);
            true
        } else {
            false
        }
    }

    fn begin_turn(&self, exp_id: Uuid) -> (TurnGuard, watch::Receiver<bool>) {
        let (tx, rx) = watch::channel(false);
        let mut inner = self.inner.lock().unwrap();
        inner.active_experience_id = Some(exp_id);
        inner.cancel_tx = Some(tx);
        (
            TurnGuard {
                control: self.clone(),
                finished: false,
            },
            rx,
        )
    }

    fn drain_for_experience(&self, exp_id: Uuid) -> Vec<PendingInput> {
        let mut inner = self.inner.lock().unwrap();
        drain_matching(&mut inner.pending_inputs, exp_id)
    }

    fn try_finish_turn(&self, exp_id: Uuid, guard: &mut TurnGuard) -> Vec<PendingInput> {
        let mut inner = self.inner.lock().unwrap();
        let drained = drain_matching(&mut inner.pending_inputs, exp_id);
        if drained.is_empty() {
            inner.active_experience_id = None;
            inner.cancel_tx = None;
            guard.finished = true;
        }
        drained
    }
}

fn drain_matching(queue: &mut VecDeque<PendingInput>, exp_id: Uuid) -> Vec<PendingInput> {
    let mut matched = Vec::new();
    let mut remaining = VecDeque::new();
    while let Some(item) = queue.pop_front() {
        if item.experience_id.is_none() || item.experience_id == Some(exp_id) {
            matched.push(item);
        } else {
            remaining.push_back(item);
        }
    }
    *queue = remaining;
    matched
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

pub(crate) fn describe_tool_call(tool_name: &str, arguments_json: &str) -> String {
    if tool_name != RUN_JS_TOOL_NAME {
        return tool_name.to_string();
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(arguments_json) else {
        return tool_name.to_string();
    };
    let Some(code) = val.get("code").and_then(|v| v.as_str()) else {
        return tool_name.to_string();
    };
    let mut found: Vec<String> = Vec::new();
    let mut rest = code;
    while let Some(idx) = rest.find("callTool") {
        rest = &rest[idx + "callTool".len()..];
        let trimmed = rest.trim_start();
        let Some(after_paren) = trimmed.strip_prefix('(') else {
            continue;
        };
        let arg = after_paren.trim_start();
        let Some(quote) = arg.chars().next().filter(|c| *c == '"' || *c == '\'' || *c == '`') else {
            continue;
        };
        let inner = &arg[quote.len_utf8()..];
        if let Some(end) = inner.find(quote) {
            let name = inner[..end].trim();
            if !name.is_empty() && !found.iter().any(|s| s == name) {
                found.push(name.to_string());
            }
        }
    }
    if found.is_empty() {
        tool_name.to_string()
    } else {
        found.join(", ")
    }
}

fn is_silent_proactive_text(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.is_empty() || trimmed == "[NO_REPLY]"
}

/// Event-centric single-character runtime.
/// Every state transition is persisted atomically to SQLite first, then
/// folded into memory (`CoreState` and per-`(character_uuid, experience_id)`
/// append-only `LocalContext`s).
pub struct CharacterRuntime {
    activity_notifier: Option<Arc<dyn Fn(&CoreState, Uuid, Uuid, i64) + Send + Sync>>,
    config: CharacterConfig,
    device_id: String,
    store: StoreHandle,
    llm: Arc<dyn LlmProvider>,
    plugins: PluginRegistry,
    sandbox: JsSandbox,
    state: CoreState,
    contexts: BTreeMap<(Uuid, Uuid), LocalContext>,
    active_experience_id: Option<Uuid>,
    priority_notifier: Option<Arc<dyn Fn() + Send + Sync>>,
    turn_control: TurnControl,
}

impl CharacterRuntime {
    /// Restores a character strictly by replaying persisted events without
    /// re-executing historical side effects.
    /// Cognitive order: Character first (`character_uuid`), Device second (`device_id`).
    /// Only an active experience already on *this* device is preloaded into the
    /// initial `LocalContext` map; other experiences are built lazily per
    /// `(character_uuid, experience_id)` when interacted with.
    pub async fn load(
        config: CharacterConfig,
        device_id: impl Into<String>,
        store: StoreHandle,
        llm: Arc<dyn LlmProvider>,
        plugins: PluginRegistry,
        sandbox: JsSandbox,
    ) -> Result<Self, String> {
        let device_id = device_id.into();
        let character_uuid = config.resolved_uuid();
        let state = store
            .load_core_state(character_uuid)
            .await
            .map_err(|e| format!("failed to load ledger for fold: {e}"))?;

        let resume_exp = state.resolve_active_experience_for_device(&device_id);
        let mut runtime = Self {
            config,
            device_id,
            store,
            llm,
            plugins,
            sandbox,
            state,
            contexts: BTreeMap::new(),
            active_experience_id: resume_exp,
            priority_notifier: None,
            activity_notifier: None,
            turn_control: TurnControl::default(),
        };
        if let Some(exp_id) = resume_exp {
            runtime.build_and_cache_context(exp_id).await?;
        }
        Ok(runtime)
    }

    pub(crate) fn with_activity_notifier(
        mut self,
        notifier: impl Fn(&CoreState, Uuid, Uuid, i64) + Send + Sync + 'static,
    ) -> Self {
        self.activity_notifier = Some(Arc::new(notifier));
        self
    }

    pub(crate) fn peer_activity(&mut self, source: &str, exp_id: Uuid, tip: Uuid) {
        let Some(exp) = self.state.experiences.get(&exp_id) else {
            return;
        };
        if !self.state.policy.sync_device_ids.contains(source)
            || self.state.seen_event_ids.contains(&tip)
            || exp.stream_tip == Some(tip)
        {
            return;
        }
        for (&(_, active), ctx) in &mut self.contexts {
            if self.state.experiences.get(&active).is_some_and(|current| {
                is_experience_visible(
                    exp,
                    current,
                    &self.state.policy,
                    ExperienceVisibilityScope::Chat,
                )
            }) {
                ctx.append_peer_hint(exp_id, source);
            }
        }
    }

    pub fn with_priority_notifier(
        mut self,
        notifier: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        self.priority_notifier = Some(notifier);
        self
    }

    pub fn with_turn_control(mut self, control: TurnControl) -> Self {
        self.turn_control = control;
        self
    }

    pub fn turn_control(&self) -> TurnControl {
        self.turn_control.clone()
    }

    pub fn character_uuid(&self) -> Uuid {
        self.config.resolved_uuid()
    }

    /// Re-folds the character's persisted ledger after remote sync or background
    /// writes. If any Memory slot or `CharacterPolicy` changed, invalidates cached
    /// `LocalContext`s so long-lived runtimes never converse with stale memory or
    /// permissions. Otherwise evicts any experience whose participants changed and
    /// appends visibility-filtered directory hints for remote Experience updates
    /// while keeping the Prefix Cache intact (AGENTS.md §6.3).
    pub async fn refresh_from_ledger(&mut self) -> Result<bool, String> {
        let character_uuid = self.character_uuid();
        let new_state = self
            .store
            .load_core_state(character_uuid)
            .await
            .map_err(|e| format!("failed to reload ledger: {e}"))?;

        let memory_or_policy_changed = self.state.memories != new_state.memories
            || self.state.policy != new_state.policy
            || self.state.revoked_event_ids != new_state.revoked_event_ids;

        if memory_or_policy_changed {
            let cached_exp_ids: Vec<Uuid> =
                self.contexts.keys().map(|(_, exp_id)| *exp_id).collect();
            self.contexts.clear();
            self.state = new_state;
            for exp_id in cached_exp_ids {
                if self.state.experiences.contains_key(&exp_id) {
                    let _ = self.build_and_cache_context(exp_id).await?;
                }
            }
            return Ok(true);
        }

        // Invalidate any cached context whose experience kind or participants changed.
        let mut invalidated = Vec::new();
        for &(_, exp_id) in self.contexts.keys() {
            let changed = match (
                self.state.experiences.get(&exp_id),
                new_state.experiences.get(&exp_id),
            ) {
                (Some(old_exp), Some(new_exp)) => {
                    old_exp.kind != new_exp.kind || old_exp.participants != new_exp.participants
                }
                (Some(_), None) => true,
                _ => false,
            };
            if changed {
                invalidated.push(exp_id);
            }
        }
        for exp_id in &invalidated {
            self.contexts.remove(&(character_uuid, *exp_id));
        }

        // Preserve warm Prefix Cache: append lightweight directory hints for
        // remote Experience creations/updates observed after sync, strictly
        // filtered by each cached context's visibility rules (never appending
        // Direct hints into a Group context).
        let mut hints = Vec::new();
        for (exp_id, new_exp) in &new_state.experiences {
            if new_exp.last_active_device_id == self.device_id {
                continue;
            }
            let changed = match self.state.experiences.get(exp_id) {
                None => true,
                Some(old_exp) => {
                    new_exp.stream_tip != old_exp.stream_tip
                        || new_exp.last_active_at > old_exp.last_active_at
                        || new_exp.title != old_exp.title
                        || new_exp.status != old_exp.status
                }
            };
            if changed {
                hints.push(new_exp.clone());
            }
        }
        hints.sort_by_key(|e| (e.last_active_at, e.experience_id));

        let mut any_hint_appended = false;
        for (&(_, active_exp_id), ctx) in &mut self.contexts {
            let Some(active_exp) = new_state.experiences.get(&active_exp_id) else {
                continue;
            };
            for summary in &hints {
                if is_experience_visible(
                    summary,
                    active_exp,
                    &new_state.policy,
                    ExperienceVisibilityScope::Chat,
                ) {
                    ctx.append_directory_hint(summary);
                    any_hint_appended = true;
                }
            }
        }

        self.state = new_state;
        Ok(any_hint_appended || !invalidated.is_empty())
    }

    /// Runs lossless prefix-free compaction on this device's active experience
    /// and rebuilds its `LocalContext`.
    pub async fn compact_now(
        &mut self,
        trigger: CompactTrigger,
        extra_references: Vec<CompactReference>,
    ) -> Result<CompactOutcome, String> {
        let Some(exp_id) = self
            .active_experience_id
            .or_else(|| self.state.resolve_active_experience_for_device(&self.device_id))
        else {
            return Ok(CompactOutcome::SkippedNoUncoveredEvents);
        };
        self.compact_experience(exp_id, trigger, extra_references)
            .await
    }

    /// Runs lossless prefix-free compaction on `exp_id` and rebuilds its cached
    /// `(character_uuid, exp_id)` `LocalContext`.
    pub async fn compact_experience(
        &mut self,
        exp_id: Uuid,
        trigger: CompactTrigger,
        extra_references: Vec<CompactReference>,
    ) -> Result<CompactOutcome, String> {
        let character_uuid = self.character_uuid();
        let outcome = CompactEngine::run_compact(
            character_uuid,
            &self.device_id,
            exp_id,
            &self.config.model,
            trigger,
            extra_references,
            &self.store,
            &self.llm,
        )
        .await?;

        if matches!(outcome, CompactOutcome::Compacted { .. }) {
            self.state = self
                .store
                .load_core_state(character_uuid)
                .await
                .map_err(|e| format!("reload ledger after compact: {e}"))?;
            self.build_and_cache_context(exp_id).await?;
        }

        Ok(outcome)
    }

    pub fn state(&self) -> &CoreState {
        &self.state
    }

    pub fn context(&self) -> Option<&LocalContext> {
        let exp_id = self.active_experience_id?;
        self.contexts.get(&(self.character_uuid(), exp_id))
    }

    pub fn context_for_experience(&self, experience_id: Uuid) -> Option<&LocalContext> {
        self.contexts.get(&(self.character_uuid(), experience_id))
    }

    pub fn plugins(&self) -> &PluginRegistry {
        &self.plugins
    }

    /// Appends a runtime notice about hot-plugged tools to the ledger and
    /// tail of `LocalContext`, preserving the existing Prefix Cache.
    pub async fn notify_plugin_change(&mut self, notice: impl Into<String>) -> Result<(), String> {
        let exp_id = self.ensure_active_experience_id().await?;
        self.ensure_context_for_experience(exp_id).await?;
        let event = self.make_envelope(EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::RuntimeNotice,
            content: notice.into(),
            speaker_user_id: None,
        })?;
        self.commit_events(vec![event]).await
    }

    /// Injects a completed background task event into the ledger and tail of
    /// `LocalContext`, optionally waking the character's step loop to react.
    pub async fn handle_task_completion(
        &mut self,
        notice: &TaskCompletionNotice,
        wake_agent: bool,
    ) -> Result<Option<TurnOutcome>, String> {
        self.handle_task_completion_inner(notice, wake_agent, None)
            .await
    }

    /// Streaming variant of `handle_task_completion` used by the background
    /// task wake-up worker to push live replies to connected clients.
    pub async fn handle_task_completion_stream(
        &mut self,
        notice: &TaskCompletionNotice,
        wake_agent: bool,
        event_tx: mpsc::Sender<RuntimeStreamEvent>,
    ) -> Result<Option<TurnOutcome>, String> {
        self.handle_external_trigger_inner(notice.format_for_event(), wake_agent, Some(event_tx))
            .await
    }

    /// Injects an `ExternalTrigger` (e.g. from a wake timer, webhook, or bash
    /// condition) and runs a streaming turn pushed to connected clients.
    pub async fn handle_external_trigger_stream(
        &mut self,
        content: String,
        event_tx: mpsc::Sender<RuntimeStreamEvent>,
    ) -> Result<Option<TurnOutcome>, String> {
        self.handle_external_trigger_inner(content, true, Some(event_tx))
            .await
    }

    /// Executes a single scheduled job step inside its dedicated `Experience`.
    ///
    /// Both tool-enabled and analysis-only (`allow_tools = false`) steps run
    /// through the unified runtime loop with the character's full Memory,
    /// Experience directory, and prior job Experience history.
    pub async fn handle_job_step_stream(
        &mut self,
        experience_id: Uuid,
        experience_title: String,
        prompt: String,
        allow_tools: bool,
        proactive: bool,
        event_tx: mpsc::Sender<RuntimeStreamEvent>,
    ) -> Result<TurnOutcome, String> {
        // A different device may have completed the preceding step.
        self.refresh_from_ledger().await?;
        self.contexts
            .remove(&(self.character_uuid(), experience_id));
        let mut batch = Vec::new();
        if !self.state.experiences.contains_key(&experience_id) {
            let owner_uid = self.resolved_owner_user_id();
            batch.push(self.make_envelope(EventPayload::ExperienceCreated {
                experience_id,
                title: Some(experience_title),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: owner_uid.clone(),
                },
                participants: BTreeSet::from([owner_uid]),
                tags: BTreeSet::new(),
                category: crate::core::ExperienceCategory::Conversation,
            })?);
        }
        batch.push(self.make_envelope(EventPayload::InputRecorded {
            experience_id,
            origin: InputOrigin::ExternalTrigger,
            content: prompt,
            speaker_user_id: None,
        })?);
        self.commit_events(batch).await?;
        self.ensure_context_for_experience(experience_id).await?;

        let _ = event_tx
            .send(RuntimeStreamEvent::TurnStarted {
                character_id: self.config.scope_key(),
                experience_id,
            })
            .await;
        let outcome = self
            .run_step_loop_inner(experience_id, allow_tools, proactive, Some(event_tx.clone()))
            .await?;
        let _ = event_tx
            .send(RuntimeStreamEvent::TurnCompleted {
                experience_id: outcome.experience_id,
                steps_executed: outcome.steps_executed,
                final_message: outcome.final_message.clone(),
            })
            .await;
        Ok(outcome)
    }

    async fn handle_task_completion_inner(
        &mut self,
        notice: &TaskCompletionNotice,
        wake_agent: bool,
        event_tx: Option<mpsc::Sender<RuntimeStreamEvent>>,
    ) -> Result<Option<TurnOutcome>, String> {
        self.handle_external_trigger_inner(notice.format_for_event(), wake_agent, event_tx)
            .await
    }

    async fn handle_external_trigger_inner(
        &mut self,
        content: String,
        wake_agent: bool,
        event_tx: Option<mpsc::Sender<RuntimeStreamEvent>>,
    ) -> Result<Option<TurnOutcome>, String> {
        let exp_id = self.ensure_active_experience_id().await?;
        self.handle_trigger_in_inner(exp_id, content, wake_agent, event_tx)
            .await
    }

    async fn handle_trigger_in_inner(
        &mut self,
        exp_id: Uuid,
        content: String,
        wake_agent: bool,
        event_tx: Option<mpsc::Sender<RuntimeStreamEvent>>,
    ) -> Result<Option<TurnOutcome>, String> {
        self.ensure_context_for_experience(exp_id).await?;
        let event = self.make_envelope(EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::ExternalTrigger,
            content,
            speaker_user_id: None,
        })?;
        self.commit_events(vec![event]).await?;

        if wake_agent {
            if let Some(tx) = &event_tx {
                let _ = tx
                    .send(RuntimeStreamEvent::TurnStarted {
                        character_id: self.config.scope_key(),
                        experience_id: exp_id,
                    })
                    .await;
            }
            let outcome = self
                .run_step_loop_inner(exp_id, true, true, event_tx.clone())
                .await?;
            if let Some(tx) = &event_tx {
                let _ = tx
                    .send(RuntimeStreamEvent::TurnCompleted {
                        experience_id: outcome.experience_id,
                        steps_executed: outcome.steps_executed,
                        final_message: outcome.final_message.clone(),
                    })
                    .await;
            }
            Ok(Some(outcome))
        } else {
            Ok(None)
        }
    }

    /// Finds or creates the active owner-facing conversation Experience for
    /// this device, excluding dedicated background Job experiences.
    pub async fn ensure_owner_direct_experience_id(&mut self) -> Result<Uuid, String> {
        self.ensure_active_experience_id().await
    }

    /// Runs a phone push as a proactive turn in the owner-facing conversation
    /// Experience. The push content is already assembled by `PhoneRouter`.
    pub async fn handle_phone_push_stream(
        &mut self,
        content: String,
        event_tx: mpsc::Sender<RuntimeStreamEvent>,
    ) -> Result<Option<TurnOutcome>, String> {
        let exp_id = self.ensure_owner_direct_experience_id().await?;
        self.handle_trigger_in_inner(exp_id, content, true, Some(event_tx))
            .await
    }

    /// Processes a user message directed at a specific `experience_id` with an
    /// authenticated `speaker_user_id` (Direct or Group).
    pub async fn handle_experience_input(
        &mut self,
        experience_id: Uuid,
        speaker_user_id: impl Into<String>,
        text: impl Into<String>,
    ) -> Result<TurnOutcome, String> {
        self.handle_experience_input_inner(
            experience_id,
            speaker_user_id.into(),
            text.into(),
            None,
            None,
        )
        .await
    }

    /// Streaming variant of `handle_experience_input`.
    pub async fn handle_experience_input_stream(
        &mut self,
        experience_id: Uuid,
        speaker_user_id: impl Into<String>,
        text: impl Into<String>,
        event_tx: mpsc::Sender<RuntimeStreamEvent>,
        request_id: Option<Uuid>,
    ) -> Result<TurnOutcome, String> {
        self.handle_experience_input_inner(
            experience_id,
            speaker_user_id.into(),
            text.into(),
            Some(event_tx),
            request_id,
        )
        .await
    }

    /// Processes an owner user message through the event-centric step loop.
    pub async fn handle_user_input(
        &mut self,
        text: impl Into<String>,
    ) -> Result<TurnOutcome, String> {
        self.handle_user_input_inner(text.into(), None, None).await
    }

    /// Processes an owner user message while streaming field-tagged events to `event_tx`.
    pub async fn handle_user_input_stream(
        &mut self,
        text: impl Into<String>,
        event_tx: mpsc::Sender<RuntimeStreamEvent>,
    ) -> Result<TurnOutcome, String> {
        self.handle_user_input_inner(text.into(), Some(event_tx), None)
            .await
    }

    pub async fn handle_mobile_input(
        &mut self,
        text: String,
        tx: mpsc::Sender<RuntimeStreamEvent>,
        request_id: Uuid,
    ) -> Result<(), String> {
        self.handle_user_input_inner(text, Some(tx), Some(request_id))
            .await
            .map(|_| ())
    }

    async fn handle_experience_input_inner(
        &mut self,
        experience_id: Uuid,
        speaker_user_id: String,
        text: String,
        event_tx: Option<mpsc::Sender<RuntimeStreamEvent>>,
        request_id: Option<Uuid>,
    ) -> Result<TurnOutcome, String> {
        if !self.state.experiences.contains_key(&experience_id) {
            self.refresh_from_ledger().await?;
        }
        let exp = self
            .state
            .experiences
            .get(&experience_id)
            .ok_or_else(|| format!("unknown experience `{experience_id}`"))?;

        let authorized = if !self.state.policy.owner_user_id.is_empty() {
            match &exp.kind {
                ExperienceKind::Direct { peer_user_id } => {
                    self.state.policy.is_owner(&speaker_user_id)
                        || (speaker_user_id == *peer_user_id
                            && self
                                .state
                                .policy
                                .direct_chat_users
                                .contains(&speaker_user_id))
                }
                ExperienceKind::Group => {
                    self.state.policy.is_owner(&speaker_user_id)
                        || (exp.participants.contains(&speaker_user_id)
                            && self.state.policy.group_members.get(&speaker_user_id)
                                == Some(&GroupAccessRole::Chat))
                }
            }
        } else {
            match &exp.kind {
                ExperienceKind::Direct { peer_user_id } => speaker_user_id == *peer_user_id,
                ExperienceKind::Group => exp.participants.contains(&speaker_user_id),
            }
        };
        if !authorized {
            return Err(format!(
                "forbidden: speaker `{speaker_user_id}` is not authorized to speak in experience `{experience_id}`"
            ));
        }

        self.active_experience_id = Some(experience_id);
        self.ensure_context_for_experience(experience_id).await?;

        let mut input = self.make_envelope(EventPayload::InputRecorded {
            experience_id,
            origin: InputOrigin::UserClient,
            content: text,
            speaker_user_id: Some(speaker_user_id),
        })?;
        if let Some(id) = request_id {
            input.event_id = id;
        }
        let batch = vec![input];
        if request_id.is_some() {
            let existing = self
                .store
                .accept_chat_input(batch.clone())
                .await
                .map_err(|e| e.to_string())?;
            if let Some(existing_exp_id) = existing {
                if let Some(tx) = &event_tx {
                    let _ = tx
                        .send(RuntimeStreamEvent::InputAlreadyRecorded {
                            experience_id: existing_exp_id,
                        })
                        .await;
                }
                return Ok(TurnOutcome {
                    experience_id: existing_exp_id,
                    steps_executed: 0,
                    final_message: None,
                    final_event_id: None,
                });
            }
            self.apply_committed(&batch);
        } else {
            self.commit_events(batch).await?;
        }

        if let Some(tx) = &event_tx {
            let _ = tx
                .send(RuntimeStreamEvent::TurnStarted {
                    character_id: self.config.scope_key(),
                    experience_id,
                })
                .await;
        }

        let outcome = self.run_step_loop(experience_id, event_tx.clone()).await?;
        if let Some(tx) = &event_tx {
            let _ = tx
                .send(RuntimeStreamEvent::TurnCompleted {
                    experience_id: outcome.experience_id,
                    steps_executed: outcome.steps_executed,
                    final_message: outcome.final_message.clone(),
                })
                .await;
        }
        Ok(outcome)
    }

    async fn handle_user_input_inner(
        &mut self,
        text: String,
        event_tx: Option<mpsc::Sender<RuntimeStreamEvent>>,
        request_id: Option<Uuid>,
    ) -> Result<TurnOutcome, String> {
        let owner_uid = self.resolved_owner_user_id();
        let mut initial_batch = Vec::new();
        let exp_id = match self
            .state
            .resolve_active_experience_for_device(&self.device_id)
        {
            Some(existing) => existing,
            None => {
                let new_id = Uuid::now_v7();
                initial_batch.push(self.make_envelope(EventPayload::ExperienceCreated {
                    category: crate::core::ExperienceCategory::Conversation,
                    experience_id: new_id,
                    title: None,
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: owner_uid.clone(),
                    },
                    participants: BTreeSet::from([owner_uid.clone()]),
                    tags: BTreeSet::new(),
                })?);
                new_id
            }
        };

        let mut input = self.make_envelope(EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: text,
            speaker_user_id: Some(owner_uid),
        })?;
        if let Some(id) = request_id {
            input.event_id = id;
        }
        initial_batch.push(input);
        if request_id.is_some() {
            let existing = self
                .store
                .accept_chat_input(initial_batch.clone())
                .await
                .map_err(|e| e.to_string())?;
            if let Some(experience_id) = existing {
                if let Some(tx) = &event_tx {
                    let _ = tx
                        .send(RuntimeStreamEvent::InputAlreadyRecorded { experience_id })
                        .await;
                }
                return Ok(TurnOutcome {
                    experience_id,
                    steps_executed: 0,
                    final_message: None,
                    final_event_id: None,
                });
            }
            self.apply_committed(&initial_batch);
        } else {
            self.commit_events(initial_batch).await?;
        }

        self.active_experience_id = Some(exp_id);
        self.ensure_context_for_experience(exp_id).await?;

        if let Some(tx) = &event_tx {
            let _ = tx
                .send(RuntimeStreamEvent::TurnStarted {
                    character_id: self.config.scope_key(),
                    experience_id: exp_id,
                })
                .await;
        }

        let outcome = self.run_step_loop(exp_id, event_tx.clone()).await?;
        if let Some(tx) = &event_tx {
            let _ = tx
                .send(RuntimeStreamEvent::TurnCompleted {
                    experience_id: outcome.experience_id,
                    steps_executed: outcome.steps_executed,
                    final_message: outcome.final_message.clone(),
                })
                .await;
        }
        Ok(outcome)
    }

    async fn maybe_auto_compact(
        &mut self,
        exp_id: Uuid,
        observed_tokens: u64,
        event_tx: Option<&mpsc::Sender<RuntimeStreamEvent>>,
    ) -> Result<bool, String> {
        let threshold = self.config.auto_compact_threshold_tokens;
        if threshold == 0 || observed_tokens < threshold {
            return Ok(false);
        }
        match self
            .compact_experience(exp_id, CompactTrigger::ContextLimit, vec![])
            .await?
        {
            CompactOutcome::Compacted {
                checkpoint_event_id,
                experience_id,
                covered_count,
                ..
            } => {
                if let Some(tx) = event_tx {
                    let _ = tx
                        .send(RuntimeStreamEvent::Compacted {
                            experience_id,
                            checkpoint_event_id,
                            covered_count,
                            trigger: CompactTrigger::ContextLimit,
                        })
                        .await;
                }
                Ok(true)
            }
            CompactOutcome::SkippedNoUncoveredEvents => Ok(false),
        }
    }

    async fn run_step_loop(
        &mut self,
        exp_id: Uuid,
        event_tx: Option<mpsc::Sender<RuntimeStreamEvent>>,
    ) -> Result<TurnOutcome, String> {
        self.run_step_loop_inner(exp_id, true, false, event_tx).await
    }

    async fn commit_pending_inputs(
        &mut self,
        exp_id: Uuid,
        pending: Vec<PendingInput>,
        event_tx: Option<&mpsc::Sender<RuntimeStreamEvent>>,
    ) -> Result<usize, String> {
        let mut injected = 0usize;
        for item in pending {
            let mut input = self.make_envelope(EventPayload::InputRecorded {
                experience_id: exp_id,
                origin: InputOrigin::UserClient,
                content: item.text.clone(),
                speaker_user_id: Some(item.speaker_user_id),
            })?;
            if let Some(id) = item.request_id {
                input.event_id = id;
            }
            let event_id = input.event_id;
            let batch = vec![input];
            if item.request_id.is_some() {
                let existing = self
                    .store
                    .accept_chat_input(batch.clone())
                    .await
                    .map_err(|e| e.to_string())?;
                if existing.is_some() {
                    continue;
                }
                self.apply_committed(&batch);
            } else {
                self.commit_events(batch).await?;
            }
            injected += 1;
            if let Some(tx) = event_tx {
                let _ = tx
                    .send(RuntimeStreamEvent::InputInjected {
                        experience_id: exp_id,
                        event_id,
                        text: item.text,
                    })
                    .await;
            }
        }
        Ok(injected)
    }

    async fn run_step_loop_inner(
        &mut self,
        exp_id: Uuid,
        allow_tools: bool,
        proactive: bool,
        event_tx: Option<mpsc::Sender<RuntimeStreamEvent>>,
    ) -> Result<TurnOutcome, String> {
        let character_uuid = self.character_uuid();
        let cache_key = format!("{}:{}:{}", self.device_id, character_uuid, exp_id);
        struct EndTurn(Arc<dyn LlmProvider>, String);
        impl Drop for EndTurn {
            fn drop(&mut self) { self.0.end_turn(&self.1); }
        }
        let _end_turn = EndTurn(self.llm.clone(), cache_key.clone());
        // Background jobs must never consume queued foreground chat messages.
        let control = if self.state.is_job_experience(exp_id) {
            TurnControl::default()
        } else {
            self.turn_control.clone()
        };
        let (mut turn_guard, mut cancel_rx) = control.begin_turn(exp_id);
        let mut steps_executed = 0;
        let mut final_message = None;
        let mut final_event_id = None;
        let mut compacted_prev_step = false;
        let mut step_idx = 0usize;

        loop {
            if *cancel_rx.borrow() {
                if let Some(tx) = &event_tx {
                    let _ = tx
                        .send(RuntimeStreamEvent::TurnCancelled {
                            experience_id: exp_id,
                            steps_executed,
                        })
                        .await;
                }
                break;
            }

            self.ensure_context_for_experience(exp_id).await?;
            if !compacted_prev_step {
                let pre_est = self
                    .contexts
                    .get(&(character_uuid, exp_id))
                    .map(LocalContext::estimate_tokens)
                    .unwrap_or(0);
                let _ = self
                    .maybe_auto_compact(exp_id, pre_est, event_tx.as_ref())
                    .await?;
            }

            let items_snapshot = self
                .contexts
                .get(&(character_uuid, exp_id))
                .ok_or_else(|| format!("missing context for experience `{exp_id}`"))?
                .items()
                .to_vec();

            let completion_opt = if !allow_tools {
                tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel_rx) => None,
                    res = self.llm.complete_with_tools(
                        ModelRequest {
                            model: &self.config.model,
                            input: &items_snapshot,
                            prompt_cache_key: Some(&cache_key),
                            reasoning_effort: self.config.reasoning_effort.as_deref(),
                        },
                        &[],
                    ) => Some(crate::runtime::llm::ModelCompletion { items: res?, usage: None }),
                }
            } else if let Some(tx) = &event_tx {
                let (delta_tx, mut delta_rx) = mpsc::channel::<StreamDelta>(64);
                let fwd_tx = tx.clone();
                let forwarder = tokio::spawn(async move {
                    while let Some(d) = delta_rx.recv().await {
                        let _ = fwd_tx
                            .send(RuntimeStreamEvent::Delta {
                                step: step_idx,
                                field: d.field,
                                item_id: d.item_id,
                                call_id: d.call_id,
                                delta: d.delta,
                            })
                            .await;
                    }
                });
                let result_opt = tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel_rx) => None,
                    res = self.llm.complete_stream_with_usage(
                        ModelRequest {
                            model: &self.config.model,
                            input: &items_snapshot,
                            prompt_cache_key: Some(&cache_key),
                            reasoning_effort: self.config.reasoning_effort.as_deref(),
                        },
                        delta_tx,
                    ) => Some(res),
                };
                if result_opt.is_none() {
                    forwarder.abort();
                } else {
                    let _ = forwarder.await;
                }
                match result_opt {
                    Some(res) => Some(res?),
                    None => None,
                }
            } else {
                tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel_rx) => None,
                    res = self.llm.complete_with_usage(ModelRequest {
                        model: &self.config.model,
                        input: &items_snapshot,
                        prompt_cache_key: Some(&cache_key),
                        reasoning_effort: self.config.reasoning_effort.as_deref(),
                    }) => Some(res?),
                }
            };

            let Some(completion) = completion_opt else {
                if let Some(tx) = &event_tx {
                    let _ = tx
                        .send(RuntimeStreamEvent::TurnCancelled {
                            experience_id: exp_id,
                            steps_executed,
                        })
                        .await;
                }
                break;
            };
            let outputs = completion.items;
            let reported_usage = completion.usage;

            let mut tool_results = Vec::new();
            let mut cancelled_in_tool = false;
            for item in &outputs {
                if let ModelOutputItem::ToolCall {
                    call_id,
                    tool_name,
                    arguments_json,
                } = item
                {
                    if *cancel_rx.borrow() {
                        cancelled_in_tool = true;
                        break;
                    }
                    if !allow_tools {
                        tool_results.push(ToolCallResult {
                            call_id: call_id.clone(),
                            output: "Tools are disabled for this job step".to_string(),
                            is_error: true,
                            attachments: Vec::new(),
                        
                            receipts: Vec::new(),
                        });
                        continue;
                    }
                    if let Some(tx) = &event_tx {
                        let _ = tx
                            .send(RuntimeStreamEvent::ToolStarted {
                                step: step_idx,
                                call_id: call_id.clone(),
                                tool_name: describe_tool_call(tool_name, arguments_json),
                                arguments_json: arguments_json.clone(),
                            })
                            .await;
                    }
                    let result_opt = tokio::select! {
                        biased;
                        _ = wait_cancelled(&mut cancel_rx) => None,
                        res = self.execute_tool_call(exp_id, call_id, tool_name, arguments_json) => Some(res),
                    };
                    let Some((result, receipt)) = result_opt else {
                        cancelled_in_tool = true;
                        break;
                    };
                    if let Some(tx) = &event_tx {
                        let _ = tx
                            .send(RuntimeStreamEvent::ToolFinished {
                                step: step_idx,
                                call_id: result.call_id.clone(),
                                output: result.output.clone(),
                                is_error: result.is_error,
                                receipt,
                                receipts: result.receipts.clone(),
                            })
                            .await;
                    }
                    tool_results.push(result);
                }
            }

            if cancelled_in_tool {
                if let Some(tx) = &event_tx {
                    let _ = tx
                        .send(RuntimeStreamEvent::TurnCancelled {
                            experience_id: exp_id,
                            steps_executed,
                        })
                        .await;
                }
                break;
            }

            if !tool_results.is_empty() {
                self.sync_tool_mutations(exp_id).await;
            }

            let tool_results_est_tokens: u64 = tool_results
                .iter()
                .map(|r| (r.output.len() as u64) / 3 + (r.attachments.len() as u64) * 1_000)
                .sum();

            let step_payload = EventPayload::agent_step_completed(
                exp_id,
                self.config.model.clone(),
                outputs.clone(),
                tool_results,
            )
            .map_err(|e| format!("invalid agent step: {e}"))?;

            let step_event = self.make_envelope(step_payload)?;
            let step_event_id = step_event.event_id;
            let committed_at = step_event.occurred_at;
            let has_tool_calls = outputs
                .iter()
                .any(|item| matches!(item, ModelOutputItem::ToolCall { .. }));
            let has_visible_text = outputs.iter().any(|item| {
                matches!(item, ModelOutputItem::Message { text } if !is_silent_proactive_text(text))
            });
            if proactive && !has_tool_calls && has_visible_text {
                let receipt = self.make_envelope(EventPayload::InboxReceipt {
                    message_id: step_event_id,
                    read: false,
                })?;
                self.commit_events(vec![step_event, receipt]).await?;
            } else {
                self.commit_events(vec![step_event]).await?;
            }
            steps_executed += 1;

            if let Some(tx) = &event_tx {
                let _ = tx
                    .send(RuntimeStreamEvent::StepCommitted {
                        step: step_idx,
                        event_id: step_event_id,
                    })
                    .await;
            }

            let observed_tokens = match reported_usage {
                Some(u) => u
                    .input_tokens
                    .saturating_add(u.output_tokens)
                    .saturating_add(tool_results_est_tokens),
                None => self
                    .contexts
                    .get(&(character_uuid, exp_id))
                    .map(LocalContext::estimate_tokens)
                    .unwrap_or(0),
            };
            compacted_prev_step = self
                .maybe_auto_compact(exp_id, observed_tokens, event_tx.as_ref())
                .await?;

            step_idx += 1;

            if has_tool_calls {
                let queued = control.drain_for_experience(exp_id);
                if !queued.is_empty() {
                    self
                        .commit_pending_inputs(exp_id, queued, event_tx.as_ref())
                        .await?;
                }
            } else {
                let queued = control.try_finish_turn(exp_id, &mut turn_guard);
                if !queued.is_empty() {
                    let injected = self
                        .commit_pending_inputs(exp_id, queued, event_tx.as_ref())
                        .await?;
                    if injected > 0 {
                        continue;
                    }
                }
                if let Some(notify) = &self.activity_notifier {
                    notify(&self.state, exp_id, step_event_id, committed_at);
                }
                final_event_id = Some(step_event_id);
                final_message = outputs.into_iter().rev().find_map(|item| match item {
                    ModelOutputItem::Message { text } => Some(text),
                    _ => None,
                });
                break;
            }
        }

        Ok(TurnOutcome {
            experience_id: exp_id,
            steps_executed,
            final_message,
            final_event_id,
        })
    }

    async fn execute_tool_call(
        &self,
        exp_id: Uuid,
        call_id: &str,
        tool_name: &str,
        arguments_json: &str,
    ) -> (ToolCallResult, Option<ExecutionReceipt>) {
        if tool_name != RUN_JS_TOOL_NAME {
            return (
                ToolCallResult {
                    call_id: call_id.to_string(),
                    output: format!(
                        "unsupported direct tool `{tool_name}`; invoke host tools inside `{RUN_JS_TOOL_NAME}` via `await callTool(name, args)`"
                    ),
                    is_error: true,
                    attachments: Vec::new(),
                
                    receipts: Vec::new(),
                },
                None,
            );
        }

        let args: RunJsArgs = match serde_json::from_str(arguments_json) {
            Ok(a) => a,
            Err(e) => {
                return (
                    ToolCallResult {
                        call_id: call_id.to_string(),
                        output: format!("invalid `run_js` arguments JSON: {e}"),
                        is_error: true,
                        attachments: Vec::new(),
                    
                        receipts: Vec::new(),
                    },
                    None,
                );
            }
        };

        let timeout_override = args.timeout_ms.map(Duration::from_millis);
        let mut plugins = self.plugins.clone();
        let receipt_log = plugins.start_receipts();
        plugins.actor_uuid = Some(self.config.resolved_uuid());
        if self.state.experiences.get(&exp_id).is_some_and(|exp| {
            matches!(&exp.kind, ExperienceKind::Direct { peer_user_id }
                if peer_user_id == &self.resolved_owner_user_id())
        }) {
            plugins = plugins.with_desktop_actor(self.config.resolved_uuid());
            plugins.qq_turn = Some(Arc::new(super::qq::QqTurn {
                character: self.config.resolved_uuid(),
                device: self.device_id.clone(),
                store: self.store.clone(),
                llm: self.llm.clone(),
                model: self.config.model.clone(),
            }));
        }
        let executed = self
            .sandbox
            .execute_in_experience(
                &args.code,
                plugins,
                timeout_override,
                Some(self.config.scope_key()),
                Some(exp_id),
            )
            .await;
        let receipts = receipt_log
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        let receipt = receipts.last().cloned();
        match executed {
            Ok(mut out) => {
                let text = if out.logs.is_empty() {
                    out.value_json
                } else if out.value_json == "null"
                    || out.logs.iter().any(|line| line == &out.value_json)
                    || serde_json::from_str::<String>(&out.value_json)
                        .is_ok_and(|value| out.logs.contains(&value))
                {
                    out.logs.join("\n")
                } else {
                    format!("logs:\n{}\nresult:\n{}", out.logs.join("\n"), out.value_json)
                };
                for att in &mut out.attachments {
                    let is_self = att.source_device_id.as_deref().is_none_or(|d| {
                        d.eq_ignore_ascii_case(&self.device_id) || self.plugins.is_local_device(d)
                    });
                    if is_self {
                        att.source_device_id = Some(self.device_id.clone());
                    }
                }
                (
                    ToolCallResult {
                        call_id: call_id.to_string(),
                        output: append_execution_receipts(text, &receipts),
                        is_error: false,
                        attachments: out.attachments,
                    
                        receipts: Vec::new(),
                    },
                    receipt,
                )
            }
            Err(err) => (
                ToolCallResult {
                    call_id: call_id.to_string(),
                    output: append_execution_receipts(err, &receipts),
                    is_error: true,
                    attachments: Vec::new(),
                
                    receipts: Vec::new(),
                },
                receipt,
            ),
        }
    }

    async fn ensure_context_for_experience(
        &mut self,
        exp_id: Uuid,
    ) -> Result<&mut LocalContext, String> {
        let key = (self.character_uuid(), exp_id);
        if !self.contexts.contains_key(&key) {
            self.build_and_cache_context(exp_id).await?;
        }
        self.contexts
            .get_mut(&key)
            .ok_or_else(|| format!("failed to cache context for `{exp_id}`"))
    }

    async fn build_and_cache_context(&mut self, exp_id: Uuid) -> Result<(), String> {
        let character_uuid = self.character_uuid();
        let scope_key = self.config.scope_key();
        let mut stream = self
            .store
            .load_experience_stream(&character_uuid.to_string(), exp_id)
            .await
            .map_err(|e| format!("failed to load experience stream `{exp_id}`: {e}"))?;
        hydrate_local_attachments(
            &mut stream,
            &self.state,
            exp_id,
            &self.device_id,
            self.store.media_root.as_deref(),
        );
        let include_self_skills = self.state.experiences.get(&exp_id).is_some_and(|exp| {
            matches!(
                &exp.kind,
                ExperienceKind::Direct { peer_user_id }
                    if self.state.policy.owner_user_id.is_empty()
                        || peer_user_id == &self.state.policy.owner_user_id
            )
        });
        let tools = format!(
            "{}\n\n{}",
            self.plugins.describe_for_context(Some(&scope_key)),
            super::tools::describe_skills_for_context(
                &self.state,
                &self.plugins,
                &scope_key,
                include_self_skills,
            ),
        );
        let ctx = LocalContext::build_with_tools(
            &self.state,
            &self.config.base_instructions,
            &tools,
            exp_id,
            &self.state.policy,
            self.config.max_recent_experiences,
            &stream,
        );
        self.contexts.insert((character_uuid, exp_id), ctx);
        Ok(())
    }

    fn resolved_owner_user_id(&self) -> String {
        if self.state.policy.owner_user_id.is_empty() {
            "owner".to_string()
        } else {
            self.state.policy.owner_user_id.clone()
        }
    }

    async fn ensure_active_experience_id(&mut self) -> Result<Uuid, String> {
        let owner_uid = self.resolved_owner_user_id();
        if let Some(exp_id) = self
            .state
            .resolve_active_experience_for_device(&self.device_id)
        {
            self.active_experience_id = Some(exp_id);
            return Ok(exp_id);
        }
        let new_id = Uuid::now_v7();
        let created = self.make_envelope(EventPayload::ExperienceCreated {
            category: crate::core::ExperienceCategory::Conversation,
            experience_id: new_id,
            title: None,
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: owner_uid.clone(),
            },
            participants: BTreeSet::from([owner_uid]),
            tags: BTreeSet::new(),
        })?;
        self.active_experience_id = Some(new_id);
        self.commit_events(vec![created]).await?;
        Ok(new_id)
    }

    async fn sync_tool_mutations(&mut self, active_exp_id: Uuid) {
        let character_uuid = self.character_uuid();
        let Ok(new_state) = self.store.load_core_state(character_uuid).await else {
            return;
        };
        let memories_or_policy_mutated =
            new_state.memories != self.state.memories || new_state.policy != self.state.policy;
        let experiences_mutated = new_state.experiences != self.state.experiences;
        if memories_or_policy_mutated || experiences_mutated {
            if memories_or_policy_mutated {
                // Keep the active turn's context append-only for Prefix Cache,
                // but evict all other cached experiences so they rebuild with
                // fresh memory/policy on their next turn.
                self.contexts
                    .retain(|&(_, exp_id), _| exp_id == active_exp_id);
            } else {
                // Evict non-active cached contexts whose kind/participants changed.
                self.contexts.retain(|&(_, exp_id), _| {
                    if exp_id == active_exp_id {
                        return true;
                    }
                    match (
                        self.state.experiences.get(&exp_id),
                        new_state.experiences.get(&exp_id),
                    ) {
                        (Some(old_exp), Some(new_exp)) => {
                            old_exp.kind == new_exp.kind
                                && old_exp.participants == new_exp.participants
                        }
                        _ => false,
                    }
                });
            }
            self.state = new_state;
            if let Some(notifier) = &self.priority_notifier {
                notifier();
            }
        }
    }

    /// Single atomic gateway: persists to SQLite first, then advances in-memory
    /// `CoreState` and cached `(character_uuid, experience_id)` `LocalContext`s
    /// only after commit succeeds.
    async fn commit_events(&mut self, events: Vec<EventEnvelope>) -> Result<(), String> {
        self.store
            .append_local_batch(events.clone())
            .await
            .map_err(|e| format!("failed to persist event batch: {e}"))?;

        self.apply_committed(&events);
        Ok(())
    }

    fn apply_committed(&mut self, events: &[EventEnvelope]) {
        let character_uuid = self.character_uuid();
        let has_priority = events
            .iter()
            .any(|e| e.payload.sync_channel() == crate::core::SyncChannel::Priority);
        for event in events {
            self.state.apply_in_place(event);
            if let Some(exp_id) = event.payload.experience_id()
                && let Some(ctx) = self.contexts.get_mut(&(character_uuid, exp_id))
            {
                ctx.append_event(event);
            }
        }
        if has_priority
            && let Some(notifier) = &self.priority_notifier
        {
            notifier();
        }
    }

    fn make_envelope(&self, payload: EventPayload) -> Result<EventEnvelope, String> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        EventEnvelope::new(
            Uuid::now_v7(),
            self.character_uuid(),
            now_ms,
            self.device_id.clone(),
            payload,
        )
        .map_err(|e| format!("invalid event envelope: {e}"))
    }
}

/// Imperative-shell replay hydration: fills transient `inline_data_url` for
/// image attachments that belong to this device, are not covered by a
/// `CompactCheckpoint` or revoked tombstone, and are still readable on disk.
/// Remote or missing files stay `None` so pure `LocalContext` emits a graceful
/// `[image_unavailable: ...]` fallback note.
fn hydrate_local_attachments(
    events: &mut [EventEnvelope],
    state: &CoreState,
    experience_id: Uuid,
    local_device_id: &str,
    media_root: Option<&Path>,
) {
    let covered_ids = state
        .latest_checkpoint(experience_id)
        .map(|cp| state.cumulative_covered_event_ids(cp.checkpoint_event_id))
        .unwrap_or_default();

    for env in events {
        if covered_ids.contains(&env.event_id) || state.revoked_event_ids.contains(&env.event_id) {
            continue;
        }
        if let EventPayload::AgentStepCompleted { tool_results, .. } = &mut env.payload {
            for (i, res) in tool_results.iter_mut().enumerate() {
                for (j, att) in res.attachments.iter_mut().enumerate() {
                    if att.inline_data_url.is_some() {
                        continue;
                    }
                    let owner = att
                        .source_device_id
                        .as_deref()
                        .unwrap_or(&env.source_device_id);
                    if owner.eq_ignore_ascii_case(local_device_id) {
                        let restored =
                            media_root.map(|root| root.join(format!("{}-{i}-{j}", env.event_id)));
                        let source = restored
                            .as_deref()
                            .filter(|p| p.is_file())
                            .unwrap_or_else(|| Path::new(&att.source_path));
                        att.inline_data_url =
                            read_local_image_data_url(source, Some(&att.mime_type));
                    }
                }
            }
        }
    }
}


fn append_execution_receipts(mut text: String, receipts: &[ExecutionReceipt]) -> String {
    for receipt in receipts {
        text.push_str(&format!(
            "\n[execution] attempted={} executed={} account={} reason={}",
            receipt.attempted_device,
            receipt.executed_device.as_deref().unwrap_or("unknown"),
            receipt.account_label.as_deref().unwrap_or("-"),
            receipt.reason.as_deref().unwrap_or("-"),
        ));
    }
    text
}
