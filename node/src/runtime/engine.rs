use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::core::{
    CompactReference, CompactTrigger, CoreState, EventEnvelope, EventPayload, InputOrigin,
    LocalContext, ModelOutputItem, ToolCallResult,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub experience_id: Uuid,
    pub steps_executed: usize,
    pub final_message: Option<String>,
}

/// Structured, field-tagged stream events emitted to frontends over SSE.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuntimeStreamEvent {
    InputAlreadyRecorded {
        experience_id: Uuid,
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
    Error {
        message: String,
    },
}

/// Event-centric single-character runtime.
/// Every state transition is persisted atomically to SQLite first, then
/// folded into memory (`CoreState` and append-only `LocalContext`).
pub struct CharacterRuntime {
    config: CharacterConfig,
    device_id: String,
    store: StoreHandle,
    llm: Arc<dyn LlmProvider>,
    plugins: PluginRegistry,
    sandbox: JsSandbox,
    state: CoreState,
    context: LocalContext,
    priority_notifier: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl CharacterRuntime {
    /// Restores a character strictly by replaying persisted events without
    /// re-executing historical side effects.
    /// Cognitive order: Character first (`character_id`), Device second (`device_id`).
    /// Only an active experience already on *this* device is preloaded into the
    /// initial `LocalContext`; experiences active on other devices appear in the
    /// directory and are opened on demand via `experience.open`.
    pub async fn load(
        config: CharacterConfig,
        device_id: impl Into<String>,
        store: StoreHandle,
        llm: Arc<dyn LlmProvider>,
        plugins: PluginRegistry,
        sandbox: JsSandbox,
    ) -> Result<Self, String> {
        let device_id = device_id.into();
        let events = store
            .load_for_fold(&config.character_id)
            .await
            .map_err(|e| format!("failed to load ledger for fold: {e}"))?;
        let state = CoreState::fold(crate::legacy_character_uuid(&config.character_id), &events);

        let resume_exp = state.resolve_active_experience_for_device(&device_id);
        let mut stream = match resume_exp {
            Some(exp_id) => store
                .load_experience_stream(&config.character_id, exp_id)
                .await
                .map_err(|e| format!("failed to load experience stream: {e}"))?,
            None => Vec::new(),
        };
        if let Some(exp_id) = resume_exp {
            hydrate_local_attachments(&mut stream, &state, exp_id, &device_id);
        }

        let instructions = format!(
            "{}\n\n{}",
            config.base_instructions.trim(),
            plugins.describe_for_context(Some(&config.character_id))
        );
        let context = LocalContext::build_for_experience(
            &state,
            &instructions,
            resume_exp.unwrap_or_else(Uuid::nil),
            &state.policy,
            config.max_recent_experiences,
            &stream,
        );

        Ok(Self {
            config,
            device_id,
            store,
            llm,
            plugins,
            sandbox,
            state,
            context,
            priority_notifier: None,
        })
    }

    pub fn with_priority_notifier(
        mut self,
        notifier: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        self.priority_notifier = Some(notifier);
        self
    }

    /// Re-folds the character's persisted ledger after remote sync or background
    /// writes. If any Memory layer revision changed, rebuilds `LocalContext` so
    /// long-lived runtimes (e.g. VPS) never converse with stale memory. Otherwise
    /// appends lightweight directory hints for remote Experience updates while
    /// keeping the Prefix Cache intact (AGENTS.md §6.3).
    pub async fn refresh_from_ledger(&mut self) -> Result<bool, String> {
        let events = self
            .store
            .load_for_fold(&self.config.character_id)
            .await
            .map_err(|e| format!("failed to reload ledger: {e}"))?;
        let new_state = CoreState::fold(crate::legacy_character_uuid(&self.config.character_id), &events);

        let memory_changed = self.state.memories != new_state.memories;

        if memory_changed {
            let resume_exp = new_state.resolve_active_experience_for_device(&self.device_id);
            let mut stream = match resume_exp {
                Some(exp_id) => self
                    .store
                    .load_experience_stream(&self.config.character_id, exp_id)
                    .await
                    .map_err(|e| format!("failed to reload experience stream: {e}"))?,
                None => Vec::new(),
            };
            if let Some(exp_id) = resume_exp {
                hydrate_local_attachments(&mut stream, &new_state, exp_id, &self.device_id);
            }
            let instructions = format!(
                "{}\n\n{}",
                self.config.base_instructions.trim(),
                self.plugins.describe_for_context(Some(&self.config.character_id))
            );
            self.context = LocalContext::build_for_experience(
                &new_state,
                &instructions,
                resume_exp.unwrap_or_else(Uuid::nil),
                &new_state.policy,
                self.config.max_recent_experiences,
                &stream,
            );
            self.state = new_state;
            return Ok(true);
        }

        // Preserve warm Prefix Cache: append lightweight directory hints for
        // remote Experience creations/updates observed after sync.
        let mut hints = Vec::new();
        for (exp_id, new_exp) in &new_state.experiences {
            if new_exp.last_active_device_id == self.device_id {
                continue;
            }
            let changed = match self.state.experiences.get(exp_id) {
                None => true,
                Some(old_exp) => {
                    new_exp.last_active_at > old_exp.last_active_at
                        || new_exp.title != old_exp.title
                        || new_exp.status != old_exp.status
                }
            };
            if changed {
                hints.push(new_exp.clone());
            }
        }
        hints.sort_by_key(|e| (e.last_active_at, e.experience_id));
        for summary in &hints {
            self.context.append_directory_hint(summary);
        }
        self.state = new_state;
        Ok(!hints.is_empty())
    }

    /// Runs lossless compaction on this device's active experience and rebuilds
    /// a fresh `LocalContext` exposing the checkpoint index and prior references.
    pub async fn compact_now(
        &mut self,
        trigger: CompactTrigger,
        extra_references: Vec<CompactReference>,
    ) -> Result<CompactOutcome, String> {
        let Some(exp_id) = self.state.resolve_active_experience_for_device(&self.device_id) else {
            return Ok(CompactOutcome::SkippedNoUncoveredEvents);
        };

        let outcome = CompactEngine::run_once(
            &self.config.character_id,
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
            let events = self
                .store
                .load_for_fold(&self.config.character_id)
                .await
                .map_err(|e| format!("reload ledger after compact: {e}"))?;
            self.state = CoreState::fold(crate::legacy_character_uuid(&self.config.character_id), &events);
            let mut stream = self
                .store
                .load_experience_stream(&self.config.character_id, exp_id)
                .await
                .map_err(|e| format!("reload stream after compact: {e}"))?;
            hydrate_local_attachments(&mut stream, &self.state, exp_id, &self.device_id);
            let instructions = format!(
                "{}\n\n{}",
                self.config.base_instructions.trim(),
                self.plugins
                    .describe_for_context(Some(&self.config.character_id))
            );
            self.context = LocalContext::build_for_experience(
                &self.state,
                &instructions,
                exp_id,
                &self.state.policy,
                self.config.max_recent_experiences,
                &stream,
            );
        }

        Ok(outcome)
    }

    pub fn state(&self) -> &CoreState {
        &self.state
    }

    pub fn context(&self) -> &LocalContext {
        &self.context
    }

    pub fn plugins(&self) -> &PluginRegistry {
        &self.plugins
    }

    /// Appends a runtime notice about hot-plugged tools to the ledger and
    /// tail of `LocalContext`, preserving the existing Prefix Cache.
    pub async fn notify_plugin_change(&mut self, notice: impl Into<String>) -> Result<(), String> {
        let exp_id = self.ensure_active_experience_id().await?;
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
                        character_id: self.config.character_id.clone(),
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
            Ok(Some(outcome))
        } else {
            Ok(None)
        }
    }

    /// Processes a user message through the event-centric step loop.
    pub async fn handle_user_input(
        &mut self,
        text: impl Into<String>,
    ) -> Result<TurnOutcome, String> {
        self.handle_user_input_inner(text.into(), None, None).await
    }

    /// Processes a user message while streaming field-tagged events to `event_tx`.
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
            .await.map(|_| ())
    }

    async fn handle_user_input_inner(
        &mut self,
        text: String,
        event_tx: Option<mpsc::Sender<RuntimeStreamEvent>>,
        request_id: Option<Uuid>,
    ) -> Result<TurnOutcome, String> {
        let mut initial_batch = Vec::new();
        let exp_id = match self.state.resolve_active_experience_for_device(&self.device_id) {
            Some(existing) => existing,
            None => {
                let new_id = Uuid::now_v7();
                initial_batch.push(self.make_envelope(EventPayload::ExperienceCreated {
                    experience_id: new_id,
                    title: None,
                    kind: crate::core::ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: std::collections::BTreeSet::from(["owner".into()]),
                })?);
                new_id
            }
        };

        let mut input = self.make_envelope(EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: text,
            speaker_user_id: Some("owner".into()),
        })?;
        if let Some(id) = request_id {
            input.event_id = id;
        }
        initial_batch.push(input);
        if request_id.is_some() {
            let existing = self.store.accept_chat_input(initial_batch.clone())
                .await.map_err(|e| e.to_string())?;
            if let Some(experience_id) = existing {
                if let Some(tx) = &event_tx {
                    let _ = tx.send(RuntimeStreamEvent::InputAlreadyRecorded { experience_id }).await;
                }
                return Ok(TurnOutcome { experience_id, steps_executed: 0, final_message: None });
            }
            self.apply_committed(&initial_batch);
        } else {
            self.commit_events(initial_batch).await?;
        }

        if let Some(tx) = &event_tx {
            let _ = tx
                .send(RuntimeStreamEvent::TurnStarted {
                    character_id: self.config.character_id.clone(),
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
        observed_tokens: u64,
        event_tx: Option<&mpsc::Sender<RuntimeStreamEvent>>,
    ) -> Result<bool, String> {
        let threshold = self.config.auto_compact_threshold_tokens;
        if threshold == 0 || observed_tokens < threshold {
            return Ok(false);
        }
        match self.compact_now(CompactTrigger::ContextLimit, vec![]).await? {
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
        let cache_key = format!("{}:{}", self.device_id, self.config.character_id);
        let mut steps_executed = 0;
        let mut final_message = None;
        let mut compacted_prev_step = false;

        for step_idx in 0..self.config.max_steps {
            if !compacted_prev_step {
                let pre_est = self.context.estimate_tokens();
                let _ = self.maybe_auto_compact(pre_est, event_tx.as_ref()).await?;
            }

            let completion = if let Some(tx) = &event_tx {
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
                let result = self
                    .llm
                    .complete_stream_with_usage(
                        ModelRequest {
                            model: &self.config.model,
                            input: self.context.items(),
                            prompt_cache_key: Some(&cache_key),
                        },
                        delta_tx,
                    )
                    .await;
                let _ = forwarder.await;
                result?
            } else {
                self.llm
                    .complete_with_usage(ModelRequest {
                        model: &self.config.model,
                        input: self.context.items(),
                        prompt_cache_key: Some(&cache_key),
                    })
                    .await?
            };
            let outputs = completion.items;
            let reported_usage = completion.usage;

            let mut tool_results = Vec::new();
            for item in &outputs {
                if let ModelOutputItem::ToolCall {
                    call_id,
                    tool_name,
                    arguments_json,
                } = item
                {
                    if let Some(tx) = &event_tx {
                        let _ = tx
                            .send(RuntimeStreamEvent::ToolStarted {
                                step: step_idx,
                                call_id: call_id.clone(),
                                tool_name: tool_name.clone(),
                                arguments_json: arguments_json.clone(),
                            })
                            .await;
                    }
                    let result = self
                        .execute_tool_call(call_id, tool_name, arguments_json)
                        .await;
                    if let Some(tx) = &event_tx {
                        let _ = tx
                            .send(RuntimeStreamEvent::ToolFinished {
                                step: step_idx,
                                call_id: result.call_id.clone(),
                                output: result.output.clone(),
                                is_error: result.is_error,
                            })
                            .await;
                    }
                    tool_results.push(result);
                }
            }

            if !tool_results.is_empty() {
                self.sync_tool_mutations().await;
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
            self.commit_events(vec![step_event]).await?;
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
                None => self.context.estimate_tokens(),
            };
            compacted_prev_step = self
                .maybe_auto_compact(observed_tokens, event_tx.as_ref())
                .await?;

            let has_tool_calls = outputs
                .iter()
                .any(|item| matches!(item, ModelOutputItem::ToolCall { .. }));

            if !has_tool_calls {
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
        })
    }

    async fn execute_tool_call(
        &self,
        call_id: &str,
        tool_name: &str,
        arguments_json: &str,
    ) -> ToolCallResult {
        if tool_name != RUN_JS_TOOL_NAME {
            return ToolCallResult {
                call_id: call_id.to_string(),
                output: format!(
                    "unsupported direct tool `{tool_name}`; invoke host tools inside `{RUN_JS_TOOL_NAME}` via `await callTool(name, args)`"
                ),
                is_error: true,
                attachments: Vec::new(),
            };
        }

        let args: RunJsArgs = match serde_json::from_str(arguments_json) {
            Ok(a) => a,
            Err(e) => {
                return ToolCallResult {
                    call_id: call_id.to_string(),
                    output: format!("invalid `run_js` arguments JSON: {e}"),
                    is_error: true,
                    attachments: Vec::new(),
                };
            }
        };

        let timeout_override = args.timeout_ms.map(Duration::from_millis);
        match self
            .sandbox
            .execute_with_timeout(
                &args.code,
                self.plugins.clone(),
                timeout_override,
                Some(self.config.character_id.clone()),
            )
            .await
        {
            Ok(mut out) => {
                let text = if out.logs.is_empty() {
                    out.value_json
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
                ToolCallResult {
                    call_id: call_id.to_string(),
                    output: text,
                    is_error: false,
                    attachments: out.attachments,
                }
            }
            Err(err) => ToolCallResult {
                call_id: call_id.to_string(),
                output: err,
                is_error: true,
                attachments: Vec::new(),
            },
        }
    }

    async fn ensure_active_experience_id(&mut self) -> Result<Uuid, String> {
        if let Some(exp_id) = self.state.resolve_active_experience_for_device(&self.device_id) {
            self.context.set_active_experience_id(exp_id);
            return Ok(exp_id);
        }
        let new_id = Uuid::now_v7();
        let created = self.make_envelope(EventPayload::ExperienceCreated {
            experience_id: new_id,
            title: None,
            kind: crate::core::ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: std::collections::BTreeSet::from(["owner".into()]),
        })?;
        self.context.set_active_experience_id(new_id);
        self.commit_events(vec![created]).await?;
        Ok(new_id)
    }

    async fn sync_tool_mutations(&mut self) {
        let Ok(events) = self.store.load_for_fold(&self.config.character_id).await else {
            return;
        };
        let new_state = CoreState::fold(crate::legacy_character_uuid(&self.config.character_id), &events);
        let priority_mutated = new_state.experiences != self.state.experiences
            || new_state.memories != self.state.memories;
        if priority_mutated {
            self.state = new_state;
            if let Some(notifier) = &self.priority_notifier {
                notifier();
            }
        }
    }

    /// Single atomic gateway: persists to SQLite first, then advances in-memory
    /// `CoreState` and `LocalContext` only after commit succeeds.
    async fn commit_events(&mut self, events: Vec<EventEnvelope>) -> Result<(), String> {
        self.store
            .append_local_batch(events.clone())
            .await
            .map_err(|e| format!("failed to persist event batch: {e}"))?;

        self.apply_committed(&events);
        Ok(())
    }

    fn apply_committed(&mut self, events: &[EventEnvelope]) {
        let has_priority = events.iter().any(|e| e.payload.sync_channel() == crate::core::SyncChannel::Priority);
        for event in events {
            self.state.apply_in_place(event);
            self.context.append_event(event);
        }
        if has_priority && let Some(notifier) = &self.priority_notifier {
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
            crate::legacy_character_uuid(&self.config.character_id),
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
            for res in tool_results {
                for att in &mut res.attachments {
                    if att.inline_data_url.is_some() {
                        continue;
                    }
                    let owner = att
                        .source_device_id
                        .as_deref()
                        .unwrap_or(&env.source_device_id);
                    if owner.eq_ignore_ascii_case(local_device_id) {
                        att.inline_data_url = read_local_image_data_url(
                            Path::new(&att.source_path),
                            Some(&att.mime_type),
                        );
                    }
                }
            }
        }
    }
}
