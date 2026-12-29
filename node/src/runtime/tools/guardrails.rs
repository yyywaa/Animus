use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use tokio::process::Command;

/// Safe environment variable allowlist forwarded to `bash` child processes.
/// Everything else (including `*_API_KEY`, `*_TOKEN`, `*_SECRET`, `ANIMUS_*`)
/// is stripped via `env_clear()` so prompt injection cannot exfiltrate host secrets.
const SAFE_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TMPDIR",
    "TZ",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "VIRTUAL_ENV",
    "CONDA_PREFIX",
    "SSL_CERT_FILE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
];

/// Personal-agent "crown-jewel denylist" guardrails:
/// User space and outbound internet remain open for autonomous work and
/// self-iteration without approval prompts, while sensitive roots (Animus data
/// directory, SSH/GPG/cloud credentials, keychains, browser cookies, and the
/// local Animus HTTP API port) are blocked by both file tools and OS-level
/// process sandboxing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityGuardrails {
    pub bash_sandbox_enabled: bool,
    pub denied_paths: Vec<PathBuf>,
    pub blocked_local_port: Option<u16>,
}

impl Default for SecurityGuardrails {
    fn default() -> Self {
        Self::default_for_data_dir(None, &[], None, true)
    }
}

impl SecurityGuardrails {
    pub fn default_for_data_dir(
        animus_data_dir: Option<&Path>,
        extra_denied_paths: &[String],
        blocked_local_port: Option<u16>,
        bash_sandbox_enabled: bool,
    ) -> Self {
        let mut raw_denied: Vec<PathBuf> = Vec::new();

        if let Some(dir) = animus_data_dir {
            // Protect every Animus trust-root file & directory while leaving
            // `blobs/` readable so the agent can inspect truncated bash logs.
            for rel in [
                "device.key",
                "api.token",
                "plugins.json",
                "config.json",
                "peers.json",
                "ledger.db",
                "ledger.db-wal",
                "ledger.db-shm",
                "vault.enc",
                "vault",
                "backups",
                "backup.key",
                "media",
                "restores",
                "characters",
            ] {
                raw_denied.push(dir.join(rel));
            }
        }

        if let Some(home) = home_dir() {
            for rel in default_home_crown_jewels() {
                raw_denied.push(home.join(rel));
            }
        }

        for extra in extra_denied_paths {
            let trimmed = extra.trim();
            if !trimmed.is_empty() {
                raw_denied.push(expand_tilde(trimmed));
            }
        }

        let denied_paths = canonicalize_and_dedup_paths(raw_denied);

        Self {
            bash_sandbox_enabled,
            denied_paths,
            blocked_local_port,
        }
    }

    pub fn is_denied(&self, resolved_path: &Path) -> bool {
        self.denied_paths
            .iter()
            .any(|denied| resolved_path == denied || resolved_path.starts_with(denied))
    }
}

fn default_home_crown_jewels() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &[
            ".gnupg",
            ".aws",
            ".config/gh",
            "Library/Keychains",
            "Library/Cookies",
            "Library/Application Support/Google/Chrome",
            "Library/Application Support/Microsoft Edge",
            "Library/Safari",
        ]
    }
    #[cfg(target_os = "linux")]
    {
        &[
            ".gnupg",
            ".aws",
            ".config/gh",
            ".config/google-chrome",
            ".config/chromium",
            ".mozilla/firefox",
            ".local/share/animus-qq",
            ".config/systemd/user/animus-qq.service",
            ".config/systemd/user/animus-qq.service.d",
        ]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        &[".gnupg", ".aws", ".config/gh"]
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~"
        && let Some(home) = home_dir()
    {
        return home;
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(c) => out.push(c),
        }
    }
    out
}

fn canonicalize_deepest(path: &Path) -> PathBuf {
    let mut probe = path.to_path_buf();
    let mut tail_parts: Vec<std::ffi::OsString> = Vec::new();
    while !probe.exists() {
        let Some(name) = probe.file_name() else {
            break;
        };
        tail_parts.push(name.to_os_string());
        if !probe.pop() {
            break;
        }
    }
    let mut resolved = fs::canonicalize(&probe).unwrap_or(probe);
    for part in tail_parts.into_iter().rev() {
        resolved.push(part);
    }
    normalize_lexical(&resolved)
}

fn canonicalize_and_dedup_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut set = BTreeSet::new();
    for p in paths {
        let lex = normalize_lexical(&p);
        if lex.as_os_str().is_empty() {
            continue;
        }
        let canon = canonicalize_deepest(&lex);
        set.insert(lex);
        set.insert(canon);
    }
    set.into_iter().collect()
}

/// Resolves `raw` relative to `default_cwd` (or as an absolute / `~/` path),
/// canonicalizes symlinks via the deepest existing ancestor, and blocks any
/// target inside `guardrails.denied_paths`.
pub(crate) fn resolve_guarded_path(
    default_cwd: &Path,
    raw: &str,
    guardrails: &SecurityGuardrails,
) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("path must not be empty".to_string());
    }

    let expanded = expand_tilde(trimmed);
    let candidate = if expanded.is_absolute() {
        normalize_lexical(&expanded)
    } else {
        let base = fs::canonicalize(default_cwd).unwrap_or_else(|_| normalize_lexical(default_cwd));
        normalize_lexical(&base.join(&expanded))
    };

    let resolved = canonicalize_deepest(&candidate);
    if guardrails.is_denied(&resolved) || guardrails.is_denied(&candidate) {
        return Err(format!(
            "access denied: path `{}` is inside a protected sensitive directory",
            resolved.display()
        ));
    }

    Ok(resolved)
}

/// Builds a `tokio::process::Command` for `bash` with cleaned environment
/// variables and OS-level crown-jewel denylist sandboxing when available.
pub(crate) fn build_guarded_shell_command(
    command: &str,
    guardrails: &SecurityGuardrails,
) -> Command {
    let mut cmd = build_platform_command(command, guardrails);
    apply_clean_env(&mut cmd);
    cmd
}

fn apply_clean_env(cmd: &mut Command) {
    cmd.env_clear();
    for &key in SAFE_ENV_VARS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
}

#[cfg(target_os = "macos")]
fn build_platform_command(command: &str, guardrails: &SecurityGuardrails) -> Command {
    const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
    if guardrails.bash_sandbox_enabled && Path::new(SANDBOX_EXEC).is_file() {
        let profile = build_macos_sbpl(guardrails);
        let mut cmd = Command::new(SANDBOX_EXEC);
        cmd.arg("-p").arg(profile).arg("/bin/sh").arg("-c").arg(command);
        return cmd;
    }
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command);
    cmd
}

#[cfg(target_os = "macos")]
fn build_macos_sbpl(guardrails: &SecurityGuardrails) -> String {
    let mut profile = String::from("(version 1)\n(allow default)\n");
    if !guardrails.denied_paths.is_empty() {
        profile.push_str("(deny file-read* file-write*");
        for path in &guardrails.denied_paths {
            let escaped = escape_sbpl_string(&path.to_string_lossy());
            profile.push_str(&format!("\n  (subpath \"{escaped}\")"));
        }
        profile.push_str(")\n");
    }
    if let Some(port) = guardrails.blocked_local_port {
        profile.push_str(&format!(
            "(deny network-outbound (remote ip \"localhost:{port}\"))\n"
        ));
    }
    profile
}

#[cfg(target_os = "macos")]
fn escape_sbpl_string(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(target_os = "linux")]
fn build_platform_command(command: &str, guardrails: &SecurityGuardrails) -> Command {
    if guardrails.bash_sandbox_enabled && has_executable_on_path("bwrap") {
        let mut cmd = Command::new("bwrap");
        cmd.arg("--dev-bind").arg("/").arg("/").arg("--share-net");
        for path in &guardrails.denied_paths {
            if path.is_dir() {
                cmd.arg("--tmpfs").arg(path);
            } else if path.is_file() {
                cmd.arg("--ro-bind").arg("/dev/null").arg(path);
            }
        }
        cmd.arg("--").arg("/bin/sh").arg("-c").arg(command);
        return cmd;
    }
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command);
    cmd
}

#[cfg(target_os = "linux")]
fn has_executable_on_path(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
}

#[cfg(target_os = "windows")]
fn build_platform_command(command: &str, _guardrails: &SecurityGuardrails) -> Command {
    let mut cmd = Command::new("cmd");
    cmd.arg("/C").arg(command);
    cmd
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn build_platform_command(command: &str, _guardrails: &SecurityGuardrails) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(command);
    cmd
}
