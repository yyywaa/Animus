use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use uuid::Uuid;

use super::{ApiState, ServerPushEvent};
use crate::core::jobs::{Job, Phase};
use crate::core::{EventEnvelope, EventPayload};
use crate::storage::{LeaseGuard, sqlite::JobHead};

#[derive(Deserialize)]
pub struct NewJob {
    pub title: String,
    pub steps: Vec<String>,
    pub depends_on: Option<Uuid>,
    #[serde(default)]
    pub allow_tools: bool,
}

#[derive(Deserialize)]
pub struct Command {
    pub revision: u64,
    pub action: String,
    pub destination: Option<String>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl ApiState {
    fn resolve_job_character_uuid(&self, character: &str) -> Result<Uuid, String> {
        if let Ok(cfg) = self.load_character(character) {
            return Ok(cfg.resolved_uuid());
        }
        Uuid::parse_str(character).map_err(|_| format!("Unknown character `{character}`"))
    }

    async fn ensure_job_dek(&self, char_uuid: Uuid) -> Result<(), String> {
        if let Ok(vault) = self.store.vault().await {
            vault
                .write()
                .unwrap()
                .ensure_character_dek(char_uuid)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    async fn append_job(
        &self,
        character: &str,
        char_uuid: Uuid,
        base_revision: u64,
        job: Job,
    ) -> Result<u64, String> {
        self.ensure_job_dek(char_uuid).await?;
        let event_id = Uuid::now_v7();
        let event = EventEnvelope::new(
            event_id,
            char_uuid,
            now(),
            self.config_snapshot().device_id,
            EventPayload::JobChanged {
                base_revision,
                job: Box::new(job),
            },
        )
        .map_err(|e| e.to_string())?;
        if !self.store.change_job(event).await.map_err(|e| e.to_string())? {
            return Err("Job changed. Refresh before retrying.".into());
        }
        self.coordinator.notify_priority_change();
        self.publish_event(ServerPushEvent::StateChanged {
            character_id: Some(character.to_owned()),
        });
        Ok(base_revision.saturating_add(1))
    }

    fn initial_job(&self, data: NewJob) -> Job {
        let owner = self.config_snapshot().device_id;
        let global = self.coordinator.cloud_client().is_some();
        Job {
            id: Uuid::now_v7(),
            experience_id: Uuid::now_v7(),
            title: data.title,
            steps: data.steps,
            depends_on: data.depends_on,
            completed_steps: 0,
            result_event_id: None,
            allow_tools: data.allow_tools,
            target: (data.allow_tools || !global).then(|| owner.clone()),
            global,
            owner,
            from_timer: false,
            phase: Phase::Ready,
            attempts: 0,
            not_before: 0,
            error: None,
            run: None,
        }
    }

    pub async fn list_jobs_for_character(&self, character: &str) -> Result<Vec<JobHead>, String> {
        let char_uuid = self.resolve_job_character_uuid(character)?;
        self.store
            .jobs(char_uuid)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn create_job(&self, character: &str, data: NewJob) -> Result<Uuid, String> {
        let cfg = self.load_character(character)?;
        let char_uuid = cfg.resolved_uuid();
        if let Some(dep) = data.depends_on
            && self.job_head(char_uuid, dep).await?.is_none()
        {
            return Err("Dependency does not belong to this character".into());
        }
        let job = self.initial_job(data);
        let id = job.id;
        self.append_job(character, char_uuid, 0, job).await?;
        Ok(id)
    }

    pub(super) async fn enqueue_timer(
        &self,
        character: &str,
        id: Uuid,
        title: &str,
        prompt: String,
        late: bool,
    ) -> Result<bool, String> {
        let char_uuid = self.resolve_job_character_uuid(character)?;
        if self.job_head(char_uuid, id).await?.is_some() {
            return Ok(false);
        }
        let mut job = self.initial_job(NewJob {
            title: title.chars().take(200).collect(),
            steps: vec![prompt],
            depends_on: None,
            allow_tools: true,
        });
        job.id = id;
        job.from_timer = true;
        if late {
            job.phase = Phase::Review;
            job.error = Some("Missed timer during downtime. Confirm before running.".into());
        }
        self.append_job(character, char_uuid, 0, job).await?;
        Ok(true)
    }

    async fn job_head(&self, char_uuid: Uuid, id: Uuid) -> Result<Option<JobHead>, String> {
        Ok(self
            .store
            .jobs(char_uuid)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|head| head.job.id == id))
    }

    pub async fn control_job(
        &self,
        character: &str,
        id: Uuid,
        command: Command,
    ) -> Result<(), String> {
        let char_uuid = self.resolve_job_character_uuid(character)?;
        let mut head = self.job_head(char_uuid, id).await?.ok_or("Unknown job")?;
        if command.revision != head.revision {
            return Err("Stale revision".into());
        }
        let here = self.config_snapshot().device_id;
        head.job.command(&command.action, &here, command.destination)?;
        self.append_job(character, char_uuid, head.revision, head.job)
            .await?;
        Ok(())
    }

    pub(super) fn start_due_jobs(&self) {
        let Ok(chars) = self.list_characters() else {
            return;
        };
        for ch in chars {
            let id = ch.character_id;
            if !self.active_jobs.lock().unwrap().insert(id.clone()) {
                continue;
            }
            let node = self.clone();
            tokio::spawn(async move {
                if let Err(e) = node.run_next_job(&id).await {
                    eprintln!("Job runner for {id}: {e}");
                }
                node.active_jobs.lock().unwrap().remove(&id);
            });
        }
    }

    // Only the claimant that actually acquired the lease and confirmed its
    // transition in D1 may start a shared step. No network means no shared run.
    pub async fn run_next_job(&self, character: &str) -> Result<bool, String> {
        let char_uuid = self.resolve_job_character_uuid(character)?;
        let here = self.config_snapshot().device_id;
        let current = now();
        let heads = self
            .store
            .jobs(char_uuid)
            .await
            .map_err(|e| e.to_string())?;
        for head in &heads {
            let job = &head.job;
            let runnable = matches!(job.phase, Phase::Ready | Phase::Running | Phase::Pausing);
            if !runnable
                || (job.phase == Phase::Ready && job.not_before > current)
                || job.target.as_deref().is_some_and(|target| target != here)
                || (job.phase == Phase::Ready && job.allow_tools && !head.local_grant)
                || (!job.global && job.owner != here)
            {
                continue;
            }
            let dependency = match job.depends_on {
                Some(dep_id) => match heads.iter().find(|h| h.job.id == dep_id) {
                    Some(h) if h.job.phase == Phase::Done && (!job.global || h.synced) => {
                        Some(h.job.clone())
                    }
                    _ => continue,
                },
                None => None,
            };
            let lease = if job.global {
                let Some(cloud) = self.coordinator.cloud_client() else {
                    continue;
                };
                if !head.synced {
                    self.coordinator.priority_report().await?;
                    continue;
                }
                let key = format!("job:{char_uuid}:{}:step:{}", job.id, job.completed_steps);
                let holder = format!("{here}:{}", Uuid::new_v4());
                let Some(lease) = cloud
                    .acquire_lease_with_watchdog(
                        char_uuid,
                        key,
                        holder,
                        Duration::from_secs(30),
                        Duration::from_secs(8),
                    )
                    .await?
                else {
                    continue;
                };
                Some(lease)
            } else {
                None
            };
            return self
                .run_claimed_job(character, char_uuid, head.clone(), lease, dependency)
                .await;
        }
        Ok(false)
    }

    async fn run_claimed_job(
        &self,
        character: &str,
        char_uuid: Uuid,
        head: JobHead,
        mut lease: Option<LeaseGuard>,
        dependency: Option<Job>,
    ) -> Result<bool, String> {
        let mut job = head.job;
        let id = job.id;
        if matches!(job.phase, Phase::Running | Phase::Pausing) {
            // No in-process runner owns this character. A crashed/missing node
            // may have already executed a tool before committing its result.
            let ambiguous = job.allow_tools;
            job.finish(Err("Previous worker interrupted".into()), now(), ambiguous);
            self.append_job(character, char_uuid, head.revision, job)
                .await?;
            return Ok(true);
        }
        let run = Uuid::new_v4();
        job.start(&self.config_snapshot().device_id, run);
        let revision = self
            .append_job(character, char_uuid, head.revision, job.clone())
            .await?;
        if job.global {
            self.coordinator.priority_report().await?;
            let Some(current) = self.job_head(char_uuid, id).await? else {
                return Ok(false);
            };
            if !current.synced
                || current.revision != revision
                || current.job.run != Some(run)
                || lease.as_ref().is_none_or(LeaseGuard::is_cancelled)
            {
                return Ok(false);
            }
        }

        let effects = Arc::new(AtomicBool::new(false));
        let operation = self.execute_step(character, &job, dependency.as_ref(), effects.clone());
        let result = if let Some(guard) = lease.as_mut() {
            tokio::select! {
                result = operation => result,
                _ = guard.cancelled() => return Err("Lease lost; leaving job for recovery".into()),
            }
        } else {
            operation.await
        };
        // Preserve a concurrent pause request and never resurrect a cancelled run.
        if job.global {
            let _ = self.coordinator.sync_priority_once().await;
        }
        if let Some(mut current) = self.job_head(char_uuid, id).await?
            && current.job.run == Some(run)
        {
            let result = result.map(|event_id| {
                current.job.result_event_id = Some(event_id);
            });
            current
                .job
                .finish(result, now(), effects.load(Ordering::Acquire));
            self.append_job(character, char_uuid, current.revision, current.job)
                .await?;
        }
        Ok(true)
    }

    // Only a committed result for the expected step can satisfy a handoff.
    // Older job records have no result pointer, so use their last final answer.
    async fn job_result(&self, cid: Uuid, job: &Job) -> Result<String, String> {
        let key = cid.to_string();
        let mut stream = self
            .store
            .load_experience_stream(&key, job.experience_id)
            .await
            .map_err(|e| e.to_string())?;
        if job.global
            && !stream
                .iter()
                .any(|e| Some(e.event_id) == job.result_event_id)
            && let Some(cloud) = self.coordinator.cloud_client()
        {
            cloud
                .pull_experience_stream(&self.store, &key, job.experience_id, 500)
                .await?;
            stream = self
                .store
                .load_experience_stream(&key, job.experience_id)
                .await
                .map_err(|e| e.to_string())?;
        }
        let core = self.store.load_core_state(cid).await.map_err(|e| e.to_string())?;
        core.retain_visible_stream(&mut stream);
        stream
            .iter()
            .rev()
            .find_map(|event| {
                if job.result_event_id.is_some_and(|id| id != event.event_id) {
                    return None;
                }
                let EventPayload::AgentStepCompleted { outputs, .. } = &event.payload else {
                    return None;
                };
                outputs.iter().rev().find_map(|item| match item {
                    crate::core::ModelOutputItem::Message { text } if !text.trim().is_empty() => {
                        Some(text.clone())
                    }
                    _ => None,
                })
            })
            .ok_or_else(|| {
                format!(
                    "Job '{}' result unavailable on this device. Sync its experience and retry.",
                    job.title
                )
            })
    }

    async fn execute_step(
        &self,
        character: &str,
        job: &Job,
        dependency: Option<&Job>,
        effects: Arc<AtomicBool>,
    ) -> Result<Uuid, String> {
        let cid = self.resolve_job_character_uuid(character)?;
        if job.completed_steps > 0 {
            self.job_result(cid, job).await?;
        }
        let step_idx = usize::from(job.completed_steps);
        let step = job
            .steps
            .get(step_idx)
            .ok_or_else(|| "Job step index out of range".to_string())?;
        let prompt = if job.from_timer {
            step.clone()
        } else {
            let mut text = format!(
                "[job:step {}/{}] title=\"{}\" job_id={}\n",
                step_idx + 1,
                job.steps.len(),
                job.title,
                job.id
            );
            if let Some(parent) = dependency {
                let result = self.job_result(cid, parent).await?;
                text.push_str(&format!(
                    "Prerequisite job {:?} (experience {}) returned:\n{}\n",
                    parent.title, parent.experience_id, result
                ));
            }
            if !job.allow_tools {
                text.push_str("Mode: analysis-only (tools disabled for this step).\n");
            }
            text.push_str("Instruction:\n");
            text.push_str(step);
            text
        };

        let proactive = job.from_timer || step_idx + 1 == job.steps.len();
        let outcome = self
            .run_job_step(
                character,
                job.experience_id,
                job.title.clone(),
                prompt,
                job.allow_tools,
                proactive,
                effects,
            )
            .await?;
        if outcome
            .final_message
            .as_deref()
            .is_some_and(|m| !m.trim().is_empty())
        {
            // Upload at the step boundary. Transport failure must not replay
            // a completed step or its side effects; pending events remain local.
            if job.global {
                match self
                    .coordinator
                    .upload_experiences(vec![job.experience_id], false)
                    .await
                {
                    Ok(crate::runtime::StreamUploadOutcome::AwaitingMeteredConfirmation {
                        prompt,
                    }) => self.publish_event(ServerPushEvent::MeteredPromptPending { prompt }),
                    Err(e) => eprintln!("Job result pending upload: {e}"),
                    _ => {}
                }
            }
            outcome
                .final_event_id
                .ok_or_else(|| "Missing job result event".into())
        } else {
            Err("No final answer".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use uuid::Uuid;

    use super::{Command, NewJob};
    use crate::core::jobs::Phase;
    use crate::core::{
        ContextItem, ContextRole, EventEnvelope, EventPayload, MemorySlot, MemoryUpdateSource,
        ModelOutputItem,
    };
    use crate::network::ApiState;
    use crate::runtime::{
        CharacterConfig, LlmProvider, ModelRequest, NodeConfig, PluginRegistry,
    };
    use crate::storage::{DataPaths, SqliteStore, StoreHandle};

    struct RecordingLlm {
        requests: Arc<Mutex<Vec<(Vec<ContextItem>, usize)>>>,
        reply: String,
    }

    impl LlmProvider for RecordingLlm {
        fn complete<'a>(
            &'a self,
            request: ModelRequest<'a>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Vec<ModelOutputItem>, String>> + Send + 'a>,
        > {
            let items = request.input.to_vec();
            self.requests.lock().unwrap().push((items, 1));
            let reply = self.reply.clone();
            Box::pin(async move { Ok(vec![ModelOutputItem::Message { text: reply }]) })
        }

        fn complete_with_tools<'a>(
            &'a self,
            request: ModelRequest<'a>,
            tools: &'a [serde_json::Value],
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Vec<ModelOutputItem>, String>> + Send + 'a>,
        > {
            let items = request.input.to_vec();
            let tool_count = tools.len();
            self.requests.lock().unwrap().push((items, tool_count));
            let reply = self.reply.clone();
            Box::pin(async move { Ok(vec![ModelOutputItem::Message { text: reply }]) })
        }
    }

    fn test_state(llm: Arc<dyn LlmProvider>) -> (ApiState, std::path::PathBuf, CharacterConfig) {
        let dir = std::env::temp_dir().join(format!("animus-jobs-test-{}", Uuid::new_v4()));
        let paths = DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let cfg = NodeConfig::load_or_create(&dir.join("config.json"), dir.clone()).unwrap();
        let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
        let mut state = ApiState::new(paths, store, PluginRegistry::new(), cfg);
        state.llm_override = Some(llm);
        let ch = CharacterConfig::new("cloudra", "Cloudra", "You are Cloudra.", "test-model");
        state.save_character(&ch).unwrap();
        (state, dir, ch)
    }

    #[tokio::test]
    async fn analysis_job_runs_inside_experience_with_full_character_memory_and_zero_tools() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let llm = Arc::new(RecordingLlm {
            requests: recorded.clone(),
            reply: "Analysis complete.".into(),
        });
        let (state, dir, ch) = test_state(llm);
        let char_uuid = ch.resolved_uuid();
        state
            .store
            .vault()
            .await
            .unwrap()
            .write()
            .unwrap()
            .ensure_character_dek(char_uuid)
            .unwrap();
        // Seed Soul memory so we can verify analysis-only jobs still load character context.
        let mem_ev = EventEnvelope::new(
            Uuid::now_v7(),
            char_uuid,
            1_700_000_000_000,
            "test-device",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::Soul,
                source: MemoryUpdateSource::Manual,
                content: "UNIQUE_SOUL_MARKER_42".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                locked: None,
                resolves_conflict_id: None,
            },
        )
        .unwrap();
        state.store.append_local(mem_ev).await.unwrap();

        let job_id = state
            .create_job(
                "cloudra",
                NewJob {
                    title: "Inspect logs".into(),
                    steps: vec!["Step one".into(), "Step two".into()],
                    depends_on: None,
                    allow_tools: false,
                },
            )
            .await
            .unwrap();

        assert!(state.run_next_job("cloudra").await.unwrap());
        let heads = state.list_jobs_for_character("cloudra").await.unwrap();
        let h1 = heads.iter().find(|h| h.job.id == job_id).unwrap();
        assert_eq!(h1.job.completed_steps, 1);
        assert_eq!(h1.job.phase, Phase::Ready);
        let exp_id = h1.job.experience_id;

        assert!(state.run_next_job("cloudra").await.unwrap());
        let heads = state.list_jobs_for_character("cloudra").await.unwrap();
        let h2 = heads.iter().find(|h| h.job.id == job_id).unwrap();
        assert_eq!(h2.job.completed_steps, 2);
        assert_eq!(h2.job.phase, Phase::Done);
        assert_eq!(h2.job.experience_id, exp_id);

        let mut unavailable = h2.job.clone();
        unavailable.result_event_id = Some(Uuid::now_v7());
        assert!(state.job_result(char_uuid, &unavailable).await.is_err());
        let ledger = state
            .store
            .load_for_fold(char_uuid.to_string())
            .await
            .unwrap();
        let core = crate::core::CoreState::fold(char_uuid, &ledger);
        assert_eq!(
            core.resolve_active_experience_for_device(&state.config_snapshot().device_id),
            None
        );

        // Verify both steps passed zero tools AND included the character's Soul memory.
        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        for (items, tool_count) in reqs.iter() {
            assert_eq!(*tool_count, 0);
            let has_soul = items.iter().any(|item| match item {
                ContextItem::Message {
                    role: ContextRole::System,
                    content,
                } => content.contains("UNIQUE_SOUL_MARKER_42"),
                _ => false,
            });
            assert!(has_soul, "analysis-only job must include character memory");
        }

        // Verify execution history lives inside the dedicated Experience stream.
        let stream = state
            .store
            .load_experience_stream(char_uuid.to_string(), exp_id)
            .await
            .unwrap();
        let inputs = stream
            .iter()
            .filter(|e| matches!(e.payload, EventPayload::InputRecorded { .. }))
            .count();
        let steps = stream
            .iter()
            .filter(|e| matches!(e.payload, EventPayload::AgentStepCompleted { .. }))
            .count();
        assert_eq!(inputs, 2);
        assert_eq!(steps, 2);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn dependency_job_waits_and_injects_prereq_experience_id_and_rejects_stale_revision() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let llm = Arc::new(RecordingLlm {
            requests: recorded.clone(),
            reply: "Done.".into(),
        });
        let (state, dir, _ch) = test_state(llm);

        let parent_id = state
            .create_job(
                "cloudra",
                NewJob {
                    title: "Parent task".into(),
                    steps: vec!["Gather facts".into()],
                    depends_on: None,
                    allow_tools: false,
                },
            )
            .await
            .unwrap();
        let child_id = state
            .create_job(
                "cloudra",
                NewJob {
                    title: "Child task".into(),
                    steps: vec!["Synthesize report".into()],
                    depends_on: Some(parent_id),
                    allow_tools: false,
                },
            )
            .await
            .unwrap();

        // Pause and resume child; stale revision must fail.
        let child_head = state
            .list_jobs_for_character("cloudra")
            .await
            .unwrap()
            .into_iter()
            .find(|h| h.job.id == child_id)
            .unwrap();
        state
            .control_job(
                "cloudra",
                child_id,
                Command {
                    revision: child_head.revision,
                    action: "pause".into(),
                    destination: None,
                },
            )
            .await
            .unwrap();
        assert!(
            state
                .control_job(
                    "cloudra",
                    child_id,
                    Command {
                        revision: child_head.revision,
                        action: "resume".into(),
                        destination: None,
                    },
                )
                .await
                .is_err()
        );
        state
            .control_job(
                "cloudra",
                child_id,
                Command {
                    revision: child_head.revision + 1,
                    action: "resume".into(),
                    destination: None,
                },
            )
            .await
            .unwrap();

        // Run parent then child.
        assert!(state.run_next_job("cloudra").await.unwrap());
        assert!(state.run_next_job("cloudra").await.unwrap());

        let heads = state.list_jobs_for_character("cloudra").await.unwrap();
        let parent = heads.iter().find(|h| h.job.id == parent_id).unwrap();
        let child = heads.iter().find(|h| h.job.id == child_id).unwrap();
        assert_eq!(parent.job.phase, Phase::Done);
        assert_eq!(child.job.phase, Phase::Done);

        // Verify child's injected trigger references parent's experience_id.
        let reqs = recorded.lock().unwrap();
        let parent_exp_str = parent.job.experience_id.to_string();
        let child_saw_parent_exp = reqs.last().unwrap().0.iter().any(|item| match item {
            ContextItem::Message { content, .. } => {
                content.contains(&parent_exp_str)
                    && content.contains("Done.")
                    && !content.contains("use experience.open")
            }
            _ => false,
        });
        assert!(child_saw_parent_exp);

        let _ = std::fs::remove_dir_all(dir);
    }
}
