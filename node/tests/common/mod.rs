pub mod dream_fixture;

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use animus_node::runtime::{
    BackgroundTaskManager, PluginRegistry, SecurityGuardrails, TaskCompletionNotice,
    register_coding_tools_with_guardrails,
};

/// Whether Animus's own OS-level bash sandbox can be applied inside this process.
///
/// A host that already runs this process inside a sandbox (for example, a
/// parent application's Seatbelt profile) forbids a nested `sandbox-exec`,
/// which otherwise makes every bash tool call fail with exit code 71. Tests
/// that are only exercising bash should let the outer sandbox remain in charge
/// instead of asserting on an inner sandbox that cannot exist.
pub fn bash_sandbox_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        #[cfg(target_os = "macos")]
        {
            Command::new("/usr/bin/sandbox-exec")
                .args(["-p", "(version 1)\n(allow default)", "/usr/bin/true"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        }
        #[cfg(target_os = "linux")]
        {
            let Some(bwrap) = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .map(|dir| dir.join("bwrap"))
                .find(|path| path.is_file())
            else {
                // The product also falls back to a plain shell without bwrap.
                return true;
            };
            Command::new(bwrap)
                .args(["--dev-bind", "/", "/", "/bin/true"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            true
        }
    })
}

/// Registers the coding toolset for a test that is exercising bash or a
/// command driver rather than the OS sandbox itself.
pub fn register_coding_tools_for_test(
    registry: &PluginRegistry,
    workspace_root: PathBuf,
    blobs_dir: PathBuf,
    completion_tx: Option<tokio::sync::mpsc::Sender<TaskCompletionNotice>>,
) -> Result<BackgroundTaskManager, String> {
    let guardrails = SecurityGuardrails::default_for_data_dir(
        blobs_dir.parent(),
        &[],
        None,
        bash_sandbox_available(),
    );
    register_coding_tools_with_guardrails(
        registry,
        workspace_root,
        blobs_dir,
        guardrails,
        completion_tx,
    )
}
