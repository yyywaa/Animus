mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use animus_node::core::{ContextItem, ModelOutputItem};
use animus_node::runtime::{
    BoxFuture, CharacterConfig, CharacterRuntime, JsSandbox, LlmProvider, ModelRequest,
    PluginRegistry, SandboxConfig, TaskCompletionNotice,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use serde_json::Value;
use tokio::sync::mpsc;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("animus-{prefix}-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[tokio::test]
async fn pi_file_tools_work_via_quickjs_with_pagination_and_unique_edit() {
    let dir = TempDir::new("pi-fs");
    let workspace = dir.path.join("ws");
    let blobs = dir.path.join("blobs");
    fs::create_dir_all(&workspace).unwrap();

    let plugins = PluginRegistry::new();
    common::register_coding_tools_for_test(&plugins, workspace.clone(), blobs, None).unwrap();
    let sandbox = JsSandbox::new(SandboxConfig::default());

    let out = sandbox
        .execute(
            r#"
            await callTool("write", {
                path: "notes/demo.txt",
                content: "line1\nline2\nline3\nline4\nline5"
            });

            const page1 = await callTool("read", {
                path: "notes/demo.txt",
                offset: 1,
                limit: 2
            });

            await callTool("edit", {
                path: "notes/demo.txt",
                oldText: "line3",
                newText: "LINE_THREE"
            });

            const page2 = await callTool("read", {
                path: "notes/demo.txt",
                offset: 3,
                limit: 2
            });

            return { page1, page2 };
            "#,
            plugins.clone(),
            None,
        )
        .await
        .expect("file workflow in sandbox");

    let parsed: Value = serde_json::from_str(&out.value_json).unwrap();
    assert_eq!(parsed["page1"]["content"], "line1\nline2");
    assert_eq!(parsed["page1"]["truncated"], true);
    assert!(
        parsed["page1"]["notice"]
            .as_str()
            .unwrap()
            .contains("Use offset=3 to continue")
    );
    assert_eq!(parsed["page2"]["content"], "LINE_THREE\nline4");

    // Non-unique `oldText` must fail safely instead of corrupting the file.
    let dup_err = sandbox
        .execute(
            r#"
            await callTool("write", { path: "dup.txt", content: "foo\nfoo\n" });
            return await callTool("edit", { path: "dup.txt", oldText: "foo", newText: "bar" });
            "#,
            plugins,
            None,
        )
        .await
        .expect_err("duplicate oldText must be rejected");
    assert!(dup_err.contains("matched 2 times"), "got: {dup_err}");
}

struct EchoBackgroundLlm;

impl LlmProvider for EchoBackgroundLlm {
    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let saw_bg = request.input.iter().any(|item| {
            matches!(
                item,
                ContextItem::Message { content, .. }
                    if content.contains("[background_task_finished]")
                        && content.contains("bg_done_payload")
            )
        });
        Box::pin(async move {
            assert!(
                saw_bg,
                "woken agent must observe injected background_task_finished event"
            );
            Ok(vec![
                ModelOutputItem::Reasoning {
                    item_id: Some("rs_bg".into()),
                    summary: vec!["Background job succeeded".into()],
                    encrypted_content: None,
                },
                ModelOutputItem::Message {
                    text: "Saw background task finish with bg_done_payload.".into(),
                },
            ])
        })
    }
}

#[tokio::test]
async fn slow_bash_transitions_to_background_and_injects_completion_event() {
    let dir = TempDir::new("pi-bash-bg");
    let paths = DataPaths::from_root(&dir.path);
    let workspace = dir.path.join("ws");
    fs::create_dir_all(&workspace).unwrap();

    let (tx, mut rx) = mpsc::channel::<TaskCompletionNotice>(16);
    let plugins = PluginRegistry::new();
    let manager =
        common::register_coding_tools_for_test(&plugins, workspace, paths.blobs_dir.clone(), Some(tx))
            .unwrap();
    let journal = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    manager.attach_journal(journal);
    let sandbox = JsSandbox::new(SandboxConfig::default());

    // Fast sync command returns immediately without emitting a duplicate background event.
    let fast_out = sandbox
        .execute(
            r#"return await callTool("bash", { command: "echo fast_ok", wait_ms: 3000 });"#,
            plugins.clone(),
            None,
        )
        .await
        .expect("fast bash");
    let fast_val: Value = serde_json::from_str(&fast_out.value_json).unwrap();
    assert_eq!(fast_val["status"], "exited");
    assert_eq!(fast_val["exit_code"], 0);
    assert_eq!(fast_val["output"], "fast_ok");

    // Slow command exceeds short wait_ms -> cleanly transitions to background (not killed).
    let slow_out = sandbox
        .execute(
            r#"return await callTool("bash", { command: "sleep 0.25 && echo bg_done_payload", wait_ms: 50 });"#,
            plugins.clone(),
            None,
        )
        .await
        .expect("slow bash");
    let slow_val: Value = serde_json::from_str(&slow_out.value_json).unwrap();
    assert_eq!(slow_val["status"], "running");
    let task_id = slow_val["task_id"].as_str().unwrap().to_string();

    // Wait for the background task to finish and emit its completion event.
    let notice = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .expect("completion event timeout")
        .expect("completion channel open");
    assert_eq!(notice.task_id, task_id);
    assert_eq!(notice.exit_code, Some(0));
    assert!(!notice.killed);
    assert!(notice.tail_output.contains("bg_done_payload"));
    let event = notice.format_for_event();
    assert!(!event.contains("sleep 0.25"));
    assert!(!event.contains(&notice.log_path.display().to_string()));
    std::fs::remove_file(&notice.log_path).unwrap();
    let missing = manager.status(&task_id).unwrap();
    assert!(missing["output_error"].is_string());
    assert!(missing.get("output_tail").is_none());

    // Inject the completion event into CharacterRuntime, waking the agent without mutating prefix.
    let char_cfg = CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "gpt-5");
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_cfg.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    store
        .append_local(
            animus_node::core::EventEnvelope::new(
                Uuid::now_v7(),
                char_cfg.character_uuid,
                1_700_000_000_000,
                "mac",
                animus_node::core::EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: Uuid::now_v7(),
                    title: Some("Background task".into()),
                    summary: None,
                    kind: animus_node::core::ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: std::collections::BTreeSet::from(["owner".to_string()]),
                    tags: std::collections::BTreeSet::new(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let mut runtime = CharacterRuntime::load(
        char_cfg,
        "mac",
        store,
        Arc::new(EchoBackgroundLlm),
        plugins.clone(),
        sandbox.clone(),
    )
    .await
    .unwrap();

    let prefix_before = runtime.context().expect("active context").items().to_vec();
    let outcome = runtime
        .handle_task_completion(&notice, true)
        .await
        .expect("handle background completion")
        .expect("woken turn outcome");
    assert_eq!(
        outcome.final_message.as_deref(),
        Some("Saw background task finish with bg_done_payload.")
    );
    assert_eq!(
        runtime.context().expect("active context").items()[..prefix_before.len()],
        prefix_before[..]
    );

    // Also verify `task.kill` can terminate a long-running background task cleanly.
    let long_out = sandbox
        .execute(
            r#"
            const started = await callTool("bash", { command: "sleep 30", background: true });
            const st = await callTool("task.status", { task_id: started.task_id });
            const killed = await callTool("task.kill", { task_id: started.task_id });
            return { started, st, killed };
            "#,
            plugins,
            None,
        )
        .await
        .expect("background kill flow");
    let long_val: Value = serde_json::from_str(&long_out.value_json).unwrap();
    assert_eq!(long_val["st"]["status"], "running");
    assert_eq!(long_val["killed"]["killing"], true);

    let kill_notice = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .expect("kill notice timeout")
        .expect("channel open");
    assert!(kill_notice.killed);

    // A new connection sees the final states even without the process manager.
    let reopened = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let rows = reopened.task_list().await.unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].id, kill_notice.task_id);
    assert_eq!(rows[0].status, "killed");
    assert_eq!(rows[1].id, notice.task_id);
    assert_eq!(rows[1].status, "completed");
    assert_eq!(rows[2].code, Some(0));
    assert!(rows.iter().all(|row| row.finished.is_some()));
}

#[tokio::test]
async fn read_tool_detects_png_jpeg_gif_webp_by_magic_and_ignores_misleading_extensions() {
    use animus_node::runtime::tools::fs::ReadTool;
    use animus_node::runtime::HostCapability;

    let tmp = TempDir::new("read-images");
    let tool = ReadTool::new(tmp.path.clone());

    // Valid magic-byte fixtures (including misleading .txt extension for PNG).
    let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01];
    let jpg = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
    let gif = *b"GIF89a\x01\x00\x01\x00";
    let webp = *b"RIFF\x12\x00\x00\x00WEBPVP8 ";

    std::fs::write(tmp.path.join("sample.txt"), png).unwrap();
    std::fs::write(tmp.path.join("a.jpg"), jpg).unwrap();
    std::fs::write(tmp.path.join("b.gif"), gif).unwrap();
    std::fs::write(tmp.path.join("c.webp"), webp).unwrap();
    std::fs::write(tmp.path.join("fake.png"), "actually plain text\n").unwrap();
    std::fs::write(tmp.path.join("empty.bin"), b"").unwrap();
    std::fs::write(tmp.path.join("tiny.txt"), b"hi!").unwrap();
    std::fs::write(tmp.path.join("blob.bin"), [0x00, 0xff, 0xfe, 0x01]).unwrap();

    for (file, expected_mime) in [
        ("sample.txt", "image/png"),
        ("a.jpg", "image/jpeg"),
        ("b.gif", "image/gif"),
        ("c.webp", "image/webp"),
    ] {
        let val = tool
            .invoke(serde_json::json!({ "path": file }))
            .await
            .unwrap_or_else(|e| panic!("expected image read to succeed for {file}: {e}"));
        assert_eq!(val["kind"], "image");
        assert_eq!(val["mime_type"], expected_mime);
        assert_eq!(val["attached"], true);
        let data_url = val["__animus_media"]["data_url"]
            .as_str()
            .expect("data_url present");
        assert!(
            data_url.starts_with(&format!("data:{expected_mime};base64,")),
            "unexpected data_url: {data_url}"
        );
    }

    for text_file in ["fake.png", "empty.bin", "tiny.txt"] {
        let val = tool
            .invoke(serde_json::json!({ "path": text_file }))
            .await
            .unwrap_or_else(|e| panic!("expected text read to succeed for {text_file}: {e}"));
        assert!(val.get("content").is_some());
        assert!(val.get("__animus_media").is_none());
    }

    let err = tool
        .invoke(serde_json::json!({ "path": "blob.bin" }))
        .await
        .expect_err("non-image invalid UTF-8 binary must error");
    assert!(err.contains("failed to read"));
}

#[tokio::test]
async fn read_tool_rejects_oversized_image() {
    use animus_node::runtime::tools::fs::ReadTool;
    use animus_node::runtime::HostCapability;

    let tmp = TempDir::new("read-oversized-img");
    let tool = ReadTool::new(tmp.path.clone());

    let mut oversized = vec![0u8; 10 * 1024 * 1024 + 1];
    oversized[..8].copy_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    std::fs::write(tmp.path.join("huge.png"), oversized).unwrap();

    let err = tool
        .invoke(serde_json::json!({ "path": "huge.png" }))
        .await
        .expect_err("oversized image must be rejected");
    assert!(
        err.contains("exceeds max image size"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn sandbox_strips_media_sideband_from_js_and_collects_attachments() {
    use animus_node::runtime::tools::fs::ReadTool;

    let tmp = TempDir::new("sandbox-media-strip");
    let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x01, 0x02];
    std::fs::write(tmp.path.join("pic.png"), png).unwrap();

    let plugins = PluginRegistry::new();
    plugins
        .register_plugin("fs", None, vec![Arc::new(ReadTool::new(tmp.path.clone()))])
        .unwrap();

    let sandbox = JsSandbox::new(SandboxConfig::default());
    let out = sandbox
        .execute(
            r#"const r = await callTool("read", { path: "pic.png" }); return r;"#,
            plugins,
            None,
        )
        .await
        .expect("sandbox read image");

    assert!(!out.value_json.contains("__animus_media"));
    assert!(!out.value_json.contains("data:image/png;base64,"));
    let val: Value = serde_json::from_str(&out.value_json).unwrap();
    assert_eq!(val["attached"], true);
    assert_eq!(val["mime_type"], "image/png");
    assert_eq!(out.attachments.len(), 1);
    assert_eq!(out.attachments[0].mime_type, "image/png");
    assert!(
        out.attachments[0]
            .inline_data_url
            .as_deref()
            .is_some_and(|u| u.starts_with("data:image/png;base64,"))
    );
}

#[tokio::test]
async fn sandbox_enforces_max_attachments_per_exec() {
    use animus_node::runtime::tools::fs::ReadTool;

    let tmp = TempDir::new("sandbox-media-limit");
    let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x01, 0x02];
    std::fs::write(tmp.path.join("pic.png"), png).unwrap();

    let plugins = PluginRegistry::new();
    plugins
        .register_plugin("fs", None, vec![Arc::new(ReadTool::new(tmp.path.clone()))])
        .unwrap();

    let sandbox = JsSandbox::new(SandboxConfig::default());
    let err = sandbox
        .execute(
            r#"
            for (let i = 0; i < 9; i++) {
                await callTool("read", { path: "pic.png" });
            }
            return "ok";
            "#,
            plugins,
            None,
        )
        .await
        .expect_err("9th attachment must fail limit check");
    assert!(
        err.contains("attachment limit"),
        "unexpected error: {err}"
    );
}
