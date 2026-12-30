// Only ship runtime files. Never include local accounts, caches or tests.
use std::{fs, io, path::Path};

pub(super) struct Service {
    pub id: &'static str,
    files: &'static [(&'static str, &'static [u8])],
}

macro_rules! service {
    ($id:literal, $($file:literal),+ $(,)?) => {
        Service {
            id: $id,
            files: &[
                ("manifest.json", include_bytes!(concat!("../../../../plugins/", $id, "/manifest.json"))),
                $(($file, include_bytes!(concat!("../../../../plugins/", $id, "/", $file)))),+
            ],
        }
    };
}

pub(super) const SERVICES: &[Service] = &[
    service!(
        "mail",
        "server.py",
        "auth_helper.py",
        "router.py",
        "webhook_parsers.py",
        "drivers/__init__.py",
        "drivers/qq_mcp.py",
        "drivers/fastmail.py",
        "drivers/gmail_oauth.py",
        "drivers/imap_smtp.py",
        "drivers/outlook_oauth.py",
        "drivers/webhook_only.py"
    ),
    service!("search", "server.py"),
    service!(
        "xuexitong",
        "server.py",
        "aes_cbc.py",
        "auth_helper.py",
        "chaoxing.py"
    ),
    service!("channels", "server.py"),
    service!("qq", "server.py", "connection.py", "login.py", "milky_runtime.py", "skills/qq-setup/SKILL.md"),
];

impl Service {
    // MCP and credential helpers both need a real working directory.
    pub fn unpack(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        if dir.parent().unwrap().is_symlink() {
            return Err(io::Error::other("unexpected service cache symlink"));
        }
        super::ensure_no_symlinks(dir).map_err(io::Error::other)?;
        for &(name, bytes) in self.files {
            let path = dir.join(name);
            if fs::read(&path).as_deref().ok() != Some(bytes) {
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(path, bytes)?;
            }
        }
        Ok(())
    }
}
