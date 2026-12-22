//! Volatile, bounded diagnostics. Never retain request content, credentials,
//! completion text, command output or raw errors in a diagnostic record.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{BoxFuture, LlmProvider, ModelCompletion, ModelRequest, StreamDelta, ToolTurnSession};
use crate::core::ModelOutputItem;

#[derive(Default)]
struct State {
    active: BTreeMap<Uuid, Instant>,
    recent: VecDeque<Instant>,
    repeats: BTreeMap<String, ([u8; 32], u32, Instant)>,
    model_errors: BTreeMap<String, Instant>,
    failures: BTreeSet<&'static str>,
    history: VecDeque<Value>,
    calls: u64,
    errors: u64,
}

#[derive(Default, Clone)]
pub struct Monitor(Arc<Mutex<State>>);

struct Observed {
    inner: Arc<dyn LlmProvider>,
    monitor: Monitor,
}

struct Running {
    monitor: Monitor,
    id: Uuid,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.monitor.0.lock().unwrap().active.remove(&self.id);
    }
}

impl State {
    fn log(&mut self, kind: &str) {
        self.history.push_front(json!({
            "kind": kind,
            "time": SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }));
        self.history.truncate(50);
    }

    fn expire(&mut self) {
        self.model_errors
            .retain(|_, t| t.elapsed().as_secs() < 3600);
        self.recent.retain(|t| t.elapsed().as_secs() < 60);
        self.repeats
            .retain(|_, (_, _, time)| time.elapsed().as_secs() < 300);
    }

    fn service(&mut self, name: &'static str, ok: bool) {
        if ok {
            self.failures.remove(name);
        } else if self.failures.insert(name) {
            self.log(name);
        }
    }
}

impl Monitor {
    pub fn track(&self, inner: Arc<dyn LlmProvider>) -> Arc<dyn LlmProvider> {
        Arc::new(Observed {
            inner,
            monitor: self.clone(),
        })
    }

    pub fn service(&self, name: &'static str, ok: bool) {
        self.0.lock().unwrap().service(name, ok);
    }

    fn begin(&self) -> Running {
        let id = Uuid::new_v4();
        let mut state = self.0.lock().unwrap();
        state.expire();
        state.calls += 1;
        state.active.insert(id, Instant::now());
        state.recent.push_back(Instant::now());
        if state.recent.len() == 20 {
            state.log("burst");
        }
        if state.recent.len() > 1000 {
            state.recent.pop_front();
        }
        Running {
            monitor: self.clone(),
            id,
        }
    }

    fn finish_items(&self, scope: &str, result: Result<&[ModelOutputItem], ()>) {
        let mut state = self.0.lock().unwrap();
        if result.is_err() {
            state.model_errors.insert(scope.into(), Instant::now());
            state.log("model");
            state.errors += 1;
            state.repeats.remove(scope);
            return;
        }
        state.model_errors.remove(scope);
        let outputs = result.unwrap();
        let mut has_tool = false;
        let mut hash = Sha256::new();
        for item in outputs {
            if let ModelOutputItem::ToolCall {
                tool_name,
                arguments_json,
                ..
            } = item
            {
                has_tool = true;
                hash.update(tool_name.as_bytes());
                hash.update([0]);
                hash.update(arguments_json.as_bytes());
                hash.update([0]);
            }
        }
        if !has_tool {
            state.repeats.remove(scope);
            return;
        }
        let fingerprint: [u8; 32] = hash.finalize().into();
        let repeat = state
            .repeats
            .entry(scope.to_owned())
            .or_insert((fingerprint, 0, Instant::now()));
        if repeat.0 != fingerprint {
            repeat.0 = fingerprint;
            repeat.1 = 0;
        }
        repeat.1 += 1;
        repeat.2 = Instant::now();
        if repeat.1 == 3 {
            state.log("repeating_tool");
        }
    }

    pub fn report(&self, db: Value, policy: &Value, tasks: Vec<(String, u64, u64)>) -> Value {
        let mut state = self.0.lock().unwrap();
        state.expire();
        let mut alerts = state.failures.clone();
        if !state.model_errors.is_empty() {
            alerts.insert("model");
        }
        let longest = state
            .active
            .values()
            .map(|start| start.elapsed().as_secs())
            .max()
            .unwrap_or_default();
        if longest >= 120 {
            alerts.insert("slow_model");
        }
        if state.recent.len() >= 20 {
            alerts.insert("burst");
        }
        if state.repeats.values().any(|(_, count, _)| *count >= 3) {
            alerts.insert("repeating_tool");
        }
        if tasks.iter().any(|(_, _, quiet)| *quiet >= 600) {
            alerts.insert("quiet_task");
        }
        let usage = &db["usage"];
        for (limit, key, reason) in [
            ("monthly_tokens", "tokens", "tokens"),
            ("monthly_budget_nanos", "cost_nanos", "budget"),
        ] {
            let cap = policy[limit].as_u64().unwrap_or(0);
            let total = usage[key].as_u64().unwrap_or(0);
            if cap > 0 && u128::from(total) * 100 >= u128::from(cap) * 80 {
                alerts.insert(reason);
            }
        }
        if usage["unknown"].as_u64().unwrap_or(0) > 0 {
            alerts.insert("unknown_cost");
        }
        json!({
            "alerts": alerts,
            "history": state.history,
            "active": state.active.len(),
            "longest": longest,
            "calls": state.calls,
            "errors": state.errors,
            "per_minute": state.recent.len(),
            "tasks": tasks,
            "storage": db,
        })
    }
}

type Reply<'a> = BoxFuture<'a, Result<Vec<ModelOutputItem>, String>>;
type CompletionReply<'a> = BoxFuture<'a, Result<ModelCompletion, String>>;

impl Observed {
    fn watch<'a>(&'a self, request: &ModelRequest<'a>, call: Reply<'a>) -> Reply<'a> {
        let scope = format!(
            "{}:{}",
            request.model,
            request.prompt_cache_key.unwrap_or_default()
        );
        Box::pin(async move {
            let _watch = self.monitor.begin();
            let result = call.await;
            self.monitor
                .finish_items(&scope, result.as_deref().map_err(|_| ()));
            result
        })
    }

    fn watch_completion<'a>(
        &'a self,
        request: &ModelRequest<'a>,
        call: CompletionReply<'a>,
    ) -> CompletionReply<'a> {
        let scope = format!(
            "{}:{}",
            request.model,
            request.prompt_cache_key.unwrap_or_default()
        );
        Box::pin(async move {
            let _watch = self.monitor.begin();
            let result = call.await;
            self.monitor.finish_items(
                &scope,
                result.as_ref().map(|c| c.items.as_slice()).map_err(|_| ()),
            );
            result
        })
    }
}

struct ObservedToolSession<'a> {
    inner: Box<dyn ToolTurnSession + 'a>,
    monitor: Monitor,
}

impl<'a> ToolTurnSession for ObservedToolSession<'a> {
    fn step<'b>(
        &'b mut self,
        request: ModelRequest<'b>,
    ) -> BoxFuture<'b, Result<Vec<ModelOutputItem>, String>> {
        let scope = format!(
            "{}:{}",
            request.model,
            request.prompt_cache_key.unwrap_or_default()
        );
        let monitor = self.monitor.clone();
        let inner = &mut self.inner;
        Box::pin(async move {
            let _watch = monitor.begin();
            let result = inner.step(request).await;
            monitor.finish_items(
                &scope,
                result.as_ref().map(|items| items.as_slice()).map_err(|_| ()),
            );
            result
        })
    }
}

impl LlmProvider for Observed {
    fn end_turn(&self, key: &str) {
        self.inner.end_turn(key);
    }

    fn complete<'a>(&'a self, request: ModelRequest<'a>) -> Reply<'a> {
        self.watch(&request, self.inner.complete(request.clone()))
    }

    fn complete_with_usage<'a>(&'a self, request: ModelRequest<'a>) -> CompletionReply<'a> {
        self.watch_completion(&request, self.inner.complete_with_usage(request.clone()))
    }

    fn complete_with_tools<'a>(
        &'a self,
        request: ModelRequest<'a>,
        tools: &'a [Value],
    ) -> Reply<'a> {
        self.watch(
            &request,
            self.inner.complete_with_tools(request.clone(), tools),
        )
    }

    fn start_tool_session<'a>(
        &'a self,
        tools: &'a [Value],
    ) -> Box<dyn ToolTurnSession + 'a> {
        Box::new(ObservedToolSession {
            inner: self.inner.start_tool_session(tools),
            monitor: self.monitor.clone(),
        })
    }

    fn complete_stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        tx: mpsc::Sender<StreamDelta>,
    ) -> Reply<'a> {
        self.watch(&request, self.inner.complete_stream(request.clone(), tx))
    }

    fn complete_stream_with_usage<'a>(
        &'a self,
        request: ModelRequest<'a>,
        tx: mpsc::Sender<StreamDelta>,
    ) -> CompletionReply<'a> {
        self.watch_completion(
            &request,
            self.inner.complete_stream_with_usage(request.clone(), tx),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alarms_recover_and_do_not_disclose_arguments_or_errors() {
        let monitor = Monitor::default();
        let policy = json!({"monthly_budget_nanos": 1000});
        let db = json!({"usage": {"cost_nanos": 801}});
        let report = || monitor.report(db.clone(), &policy, vec![("task-id".into(), 700, 601)]);
        monitor.finish_items("model", Err(()));
        assert!(
            report()["alerts"]
                .as_array()
                .unwrap()
                .contains(&json!("model"))
        );
        for n in 0..3 {
            let items = vec![ModelOutputItem::ToolCall {
                call_id: n.to_string(),
                tool_name: "run_js".into(),
                arguments_json: "private command".into(),
            }];
            monitor.finish_items("model", Ok(&items));
        }
        let value = report();
        let alerts = value["alerts"].as_array().unwrap();
        for expected in ["budget", "quiet_task", "repeating_tool"] {
            assert!(alerts.contains(&json!(expected)));
        }
        assert!(!alerts.contains(&json!("model")));
        assert!(!value.to_string().contains("private"));
        monitor.finish_items("model", Ok(&[]));
        assert!(
            !report()["alerts"]
                .as_array()
                .unwrap()
                .contains(&json!("repeating_tool"))
        );
        let call = monitor.begin();
        assert_eq!(report()["active"], 1);
        drop(call);
        assert_eq!(report()["active"], 0);
    }
}
