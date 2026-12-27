use std::collections::HashMap;
use std::fs::{self, File};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability};

use super::bash_guard::{BashCommandGuard, GuardDecision, match_high_risk_command};
use super::guardrails::{
    SecurityGuardrails, build_guarded_shell_command, resolve_guarded_path,
};
use super::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TailSlice, read_tail_from_file};

fn add_output(result: &mut Value, key: &str, path: &std::path::Path, lines: usize, bytes: usize) {
    match read_tail_from_file(path, lines, bytes) {
        Ok(tail) => {
            result[key] = Value::String(tail.content);
            if tail.truncated {
                result["truncated"] = json!(true);
                result["log_path"] = json!(path);
            }
        }
        Err(error) => result["output_error"] = json!(error),
    }
}

fn completion_output(path: &std::path::Path) -> TailSlice {
    read_tail_from_file(path, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES).unwrap_or_else(|error| {
        TailSlice {
            content: format!("[Output unavailable: {error}]"),
            total_lines: 0,
            shown_lines: 0,
            truncated: false,
        }
    })
}

pub const DEFAULT_BASH_WAIT_MS: u64 = 15_000;

/// Event payload injected back into a character runtime when a background
/// shell task finishes (or is killed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCompletionNotice {
    pub task_id: String,
    pub character_id: Option<String>,
    pub command: String,
    pub exit_code: Option<i32>,
    pub killed: bool,
    pub log_path: PathBuf,
    pub tail_output: String,
    pub truncated: bool,
}

impl TaskCompletionNotice {
    pub fn format_for_event(&self) -> String {
        let status = if self.killed {
            "killed".to_string()
        } else {
            format!("exited({})", self.exit_code.unwrap_or(-1))
        };
        let trunc_note = if self.truncated {
            format!(
                "\n[Output truncated to tail. Full output: {}]",
                self.log_path.display()
            )
        } else {
            String::new()
        };
        format!(
            "[background_task_finished] task_id={} status={}\n{}{}",
            self.task_id,
            status,
            self.tail_output,
            trunc_note
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskState {
    Running,
    Paused,
    Exited { exit_code: Option<i32> },
    Killed,
}

struct TaskRecord {
    log_path: PathBuf,
    started_at: Instant,
    state: TaskState,
    kill_tx: Option<oneshot::Sender<()>>,
    pause_tx: mpsc::Sender<(bool, oneshot::Sender<Result<(), String>>)>,
    /// When true, the caller already moved this task to background, so
    /// completion should emit a `TaskCompletionNotice`.
    notify_on_complete: bool,
}

/// Manages shell processes: commands exceeding `wait_ms` transition cleanly
/// to background rather than being killed, and inject a completion event when done.
#[derive(Clone)]
pub struct BackgroundTaskManager {
    blobs_dir: PathBuf,
    default_cwd: PathBuf,
    guardrails: SecurityGuardrails,
    guard: Arc<RwLock<Option<Arc<dyn BashCommandGuard>>>>,
    journal: Arc<std::sync::OnceLock<crate::storage::StoreHandle>>,
    tasks: Arc<Mutex<HashMap<String, TaskRecord>>>,
    completion_tx: Option<mpsc::Sender<TaskCompletionNotice>>,
}

impl BackgroundTaskManager {
    pub fn new(
        blobs_dir: PathBuf,
        default_cwd: PathBuf,
        completion_tx: Option<mpsc::Sender<TaskCompletionNotice>>,
    ) -> Self {
        let guardrails = SecurityGuardrails::default_for_data_dir(
            blobs_dir.parent(),
            &[],
            None,
            true,
        );
        Self::with_guardrails(blobs_dir, default_cwd, guardrails, completion_tx)
    }

    pub fn with_guardrails(
        blobs_dir: PathBuf,
        default_cwd: PathBuf,
        guardrails: SecurityGuardrails,
        completion_tx: Option<mpsc::Sender<TaskCompletionNotice>>,
    ) -> Self {
        let _ = fs::create_dir_all(&blobs_dir);
        Self {
            blobs_dir,
            default_cwd,
            guardrails,
            guard: Arc::new(RwLock::new(None)),
            journal: Arc::default(),
            tasks: Arc::new(Mutex::new(HashMap::new())),
            completion_tx,
        }
    }

    pub fn attach_journal(&self, store: crate::storage::StoreHandle) {
        let _ = self.journal.set(store);
    }

    pub fn live_status(&self, id: &str) -> Option<&'static str> {
        match self.tasks.lock().unwrap().get(id)?.state {
            TaskState::Running => Some("running"),
            TaskState::Paused => Some("paused"),
            _ => None,
        }
    }

    pub async fn set_paused(&self, id: &str, pause: bool) -> Result<(), String> {
        let sender = self.tasks.lock().unwrap().get(id)
            .map(|r| r.pause_tx.clone()).ok_or("Unknown task")?;
        let (tx, rx) = oneshot::channel();
        sender.send((pause, tx)).await.map_err(|_| "Task finished")?;
        rx.await.map_err(|_| "Task finished")?
    }

    pub fn set_guard(&self, guard: Option<Arc<dyn BashCommandGuard>>) {
        if let Ok(mut slot) = self.guard.write() {
            *slot = guard;
        }
    }

    pub async fn run_bash(
        &self,
        command: String,
        cwd: Option<String>,
        wait_ms: u64,
        background: bool,
        character_id: Option<String>,
    ) -> Result<Value, String> {
        let workdir = match cwd {
            Some(c) if !c.trim().is_empty() => {
                resolve_guarded_path(&self.default_cwd, &c, &self.guardrails)?
            }
            _ => self.default_cwd.clone(),
        };

        // High-risk command review via isolated clean-context LLM (fail-closed).
        let risks = match_high_risk_command(&command);
        if !risks.is_empty() {
            let active_guard = self.guard.read().ok().and_then(|g| g.clone());
            if let Some(guard) = active_guard {
                match guard
                    .review(&command, &workdir, &risks, character_id.as_deref())
                    .await
                {
                    GuardDecision::Approved { .. } => {}
                    GuardDecision::Denied { reason } => {
                        let tags = risks
                            .iter()
                            .map(|r| r.category)
                            .collect::<Vec<_>>()
                            .join(", ");
                        return Err(format!(
                            "bash command blocked by safety guard [{tags}]: {reason}"
                        ));
                    }
                }
            }
        }

        fs::create_dir_all(&self.blobs_dir)
            .map_err(|e| format!("failed to ensure blobs dir: {e}"))?;

        let task_id = format!("task-{}", Uuid::now_v7());
        let log_path = self.blobs_dir.join(format!("bash-{task_id}.log"));
        let stdout_file =
            File::create(&log_path).map_err(|e| format!("failed to create log file: {e}"))?;
        let stderr_file = stdout_file
            .try_clone()
            .map_err(|e| format!("failed to clone log handle: {e}"))?;

        let mut cmd = build_guarded_shell_command(&command, &self.guardrails);
        #[cfg(unix)]
        cmd.process_group(0);
        cmd.kill_on_drop(true).current_dir(&workdir)
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file))
            .stdin(Stdio::null());

        let journal = self.journal.get().cloned();
        if let Some(db) = &journal {
            db.task_start(task_id.clone(), character_id.clone(), command.chars().take(240).collect())
                .await.map_err(|e| format!("cannot record task: {e}"))?;
        }
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                if let Some(db) = journal {
                    let _ = db.task_finish(task_id, "failed", None).await;
                }
                return Err(format!("failed to spawn command `{command}`: {err}"));
            }
        };

        let (pause_tx, mut pause_rx) = mpsc::channel::<(bool, oneshot::Sender<Result<(), String>>)>(4);
        let (kill_tx, mut kill_rx) = oneshot::channel::<()>();
        let (done_tx, done_rx) = oneshot::channel::<(Option<i32>, bool)>();

        {
            let mut guard = self.tasks.lock().unwrap();
            guard.insert(
                task_id.clone(),
                TaskRecord {
                    log_path: log_path.clone(),
                    started_at: Instant::now(),
                    state: TaskState::Running,
                    kill_tx: Some(kill_tx),
                    pause_tx,
                    notify_on_complete: background,
                },
            );
        }

        let tasks_ref = Arc::clone(&self.tasks);
        let completion_tx = self.completion_tx.clone();
        let task_id_bg = task_id.clone();
        let character_id_bg = character_id.clone();
        let command_bg = command.clone();
        let log_path_bg = log_path.clone();

        tokio::spawn(async move {
            let (exit_code, killed) = loop {
                tokio::select! {
                    status = child.wait() => break (status.ok().and_then(|s| s.code()), false),
                    _ = &mut kill_rx => {
                        #[cfg(unix)]
                        let _ = signal_group(&child, "-KILL");
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        break (None, true);
                    }
                    Some((pause, reply)) = pause_rx.recv() => {
                        #[cfg(unix)]
                        let result = signal_group(&child, if pause { "-STOP" } else { "-CONT" });
                        #[cfg(not(unix))]
                        let result: Result<(), String> = Err("Pause requires a Unix host".into());
                        if result.is_ok()
                            && let Some(rec) = tasks_ref.lock().unwrap().get_mut(&task_id_bg)
                        {
                            rec.state = if pause { TaskState::Paused } else { TaskState::Running };
                        }
                        let _ = reply.send(result);
                    }
                }
            };

            let should_notify = {
                let mut guard = tasks_ref.lock().unwrap();
                if let Some(rec) = guard.get_mut(&task_id_bg) {
                    rec.kill_tx = None;
                    rec.state = if killed {
                        TaskState::Killed
                    } else {
                        TaskState::Exited { exit_code }
                    };
                    rec.notify_on_complete
                } else {
                    false
                }
            };

            let status = match (killed, exit_code) {
                (true, _) => "killed",
                (_, Some(0)) => "completed",
                _ => "failed",
            };
            if let Some(db) = journal
                && let Err(e) = db.task_finish(task_id_bg.clone(), status, exit_code).await
            {
                eprintln!("failed to record task completion: {e}");
            }

            let _ = done_tx.send((exit_code, killed));

            if should_notify && let Some(tx) = completion_tx {
                let tail = completion_output(&log_path_bg);
                let _ = tx
                    .send(TaskCompletionNotice {
                        task_id: task_id_bg,
                        character_id: character_id_bg,
                        command: command_bg,
                        exit_code,
                        killed,
                        log_path: log_path_bg,
                        tail_output: tail.content,
                        truncated: tail.truncated,
                    })
                    .await;
            }
        });

        if background {
            return Ok(json!({
                "status": "running",
                "task_id": task_id,
            }));
        }

        match tokio::time::timeout(Duration::from_millis(wait_ms), done_rx).await {
            Ok(Ok((exit_code, killed))) => {
                let mut result = json!({
                    "status": if killed { "killed" } else { "exited" },
                    "task_id": task_id,
                    "exit_code": exit_code,
                });
                add_output(
                    &mut result,
                    "output",
                    &log_path,
                    DEFAULT_MAX_LINES,
                    DEFAULT_MAX_BYTES,
                );
                Ok(result)
            }
            _ => {
                // Transition to background cleanly without killing the process.
                let mut should_emit_now = None;
                {
                    let mut guard = self.tasks.lock().unwrap();
                    if let Some(rec) = guard.get_mut(&task_id) {
                        rec.notify_on_complete = true;
                        if !matches!(rec.state, TaskState::Running | TaskState::Paused) {
                            should_emit_now = Some(rec.state.clone());
                        }
                    }
                }
                if let Some(final_state) = should_emit_now
                    && let Some(tx) = &self.completion_tx
                {
                    let (exit_code, killed) = match final_state {
                        TaskState::Exited { exit_code } => (exit_code, false),
                        TaskState::Killed => (None, true),
                        TaskState::Running | TaskState::Paused => (None, false),
                    };
                    let tail = completion_output(&log_path);
                    let _ = tx
                        .send(TaskCompletionNotice {
                            task_id: task_id.clone(),
                            character_id,
                            command,
                            exit_code,
                            killed,
                            log_path: log_path.clone(),
                            tail_output: tail.content,
                            truncated: tail.truncated,
                        })
                        .await;
                }
                let mut result = json!({"status": "running", "task_id": task_id});
                add_output(&mut result, "partial_output", &log_path, 80, 16 * 1024);
                Ok(result)
            }
        }
    }

    pub fn observe(&self) -> ShellObserver {
        ShellObserver(Arc::downgrade(&self.tasks))
    }

    pub fn status(&self, task_id: &str) -> Result<Value, String> {
        let guard = self.tasks.lock().unwrap();
        let rec = guard
            .get(task_id)
            .ok_or_else(|| format!("unknown task `{task_id}`"))?;
        let (status, exit_code) = match rec.state {
            TaskState::Running => ("running", None),
            TaskState::Paused => ("paused", None),
            TaskState::Exited { exit_code } => ("exited", exit_code),
            TaskState::Killed => ("killed", None),
        };
        let mut result = json!({
            "task_id": task_id,
            "status": status,
            "elapsed_ms": rec.started_at.elapsed().as_millis() as u64,
        });
        if let Some(code) = exit_code {
            result["exit_code"] = json!(code);
        }
        add_output(&mut result, "output_tail", &rec.log_path, 200, 32 * 1024);
        Ok(result)
    }

    pub fn kill(&self, task_id: &str) -> Result<Value, String> {
        let mut guard = self.tasks.lock().unwrap();
        let rec = guard
            .get_mut(task_id)
            .ok_or_else(|| format!("unknown task `{task_id}`"))?;
        if let Some(tx) = rec.kill_tx.take() {
            let _ = tx.send(());
            Ok(json!({ "task_id": task_id, "killing": true }))
        } else {
            Ok(json!({ "task_id": task_id, "killing": false, "notice": "task already finished" }))
        }
    }
}

#[cfg(unix)]
fn signal_group(child: &tokio::process::Child, signal: &str) -> Result<(), String> {
    let id = child.id().filter(|&id| id > 1 && id <= i32::MAX as u32).ok_or("Task finished")?;
    // Only the worker owning this unreaped child can signal its group.
    // Neither the signal nor the process identifier comes from the request.
    let result = std::process::Command::new("/bin/kill")
        .args([signal, &format!("-{id}")])
        .output().map_err(|e| e.to_string())?;
    if result.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&result.stderr).into_owned())
    }
}

pub struct BashTool {
    manager: BackgroundTaskManager,
}

impl BashTool {
    pub fn new(manager: BackgroundTaskManager) -> Self {
        Self { manager }
    }
}

impl HostCapability for BashTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "bash".into(),
            signature: "{ command: string, cwd?: string, wait_ms?: number, background?: boolean, device?: string } -> { status, task_id, exit_code?, output?, partial_output?, output_error?, truncated?, log_path? }".into(),
            description: "Run a shell command with Pi-style tail truncation (optional `device` runs on a paired peer; slow commands move to background and background completion is reported automatically).".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_scope(args, None)
    }

    fn invoke_with_scope(
        &self,
        args: Value,
        character_id: Option<&str>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let manager = self.manager.clone();
        let character_id = character_id.map(str::to_string);
        Box::pin(async move {
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `command`".to_string())?
                .to_string();
            let cwd = args.get("cwd").and_then(Value::as_str).map(str::to_string);
            let wait_ms = args
                .get("wait_ms")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_BASH_WAIT_MS);
            let background = args
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            manager
                .run_bash(command, cwd, wait_ms, background, character_id)
                .await
        })
    }
}

/// The observer never retains commands, output or the live process handle.
#[derive(Clone, Default)]
pub struct ShellObserver(std::sync::Weak<Mutex<HashMap<String, TaskRecord>>>);

impl ShellObserver {
    pub fn running(&self) -> Vec<(String, u64, u64)> {
        let Some(tasks) = self.0.upgrade() else {
            return vec![];
        };
        let live: Vec<_> = tasks
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, rec)| rec.state == TaskState::Running)
            .map(|(id, rec)| {
                (
                    id.clone(),
                    rec.started_at.elapsed().as_secs(),
                    rec.log_path.clone(),
                )
            })
            .collect();
        live.into_iter()
            .map(|(id, elapsed, path)| {
                let quiet = fs::metadata(path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(elapsed);
                (id, elapsed, quiet.min(elapsed))
            })
            .collect()
    }
}

pub struct TaskStatusTool {
    manager: BackgroundTaskManager,
}

impl TaskStatusTool {
    pub fn new(manager: BackgroundTaskManager) -> Self {
        Self { manager }
    }
}

impl HostCapability for TaskStatusTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "task.status".into(),
            signature: "{ task_id: string } -> { task_id, status, exit_code?, elapsed_ms, log_path?, truncated?, output_tail?, output_error? }".into(),
            description: "Inspect status and tail output of a background shell task.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let manager = self.manager.clone();
        Box::pin(async move {
            let task_id = args
                .get("task_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `task_id`".to_string())?;
            manager.status(task_id)
        })
    }
}

pub struct TaskKillTool {
    manager: BackgroundTaskManager,
}

impl TaskKillTool {
    pub fn new(manager: BackgroundTaskManager) -> Self {
        Self { manager }
    }
}

impl HostCapability for TaskKillTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "task.kill".into(),
            signature: "{ task_id: string } -> { task_id, killing }".into(),
            description: "Terminate a running background shell task.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let manager = self.manager.clone();
        Box::pin(async move {
            let task_id = args
                .get("task_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `task_id`".to_string())?;
            manager.kill(task_id)
        })
    }
}
