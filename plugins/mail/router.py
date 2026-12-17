"""Multi-account mail router with mtime-cached 0600 accounts snapshot loading."""
import json
import os
from pathlib import Path

IMAP_PRESETS = {
    "qq": {
        "imap_host": "imap.qq.com",
        "imap_port": 993,
        "smtp_host": "smtp.qq.com",
        "smtp_port": 465,
        "smtp_security": "ssl",
    },
    "163": {
        "imap_host": "imap.163.com",
        "imap_port": 993,
        "smtp_host": "smtp.163.com",
        "smtp_port": 465,
        "smtp_security": "ssl",
    },
    "126": {
        "imap_host": "imap.126.com",
        "imap_port": 993,
        "smtp_host": "smtp.126.com",
        "smtp_port": 465,
        "smtp_security": "ssl",
    },
    "gmail_app": {
        "imap_host": "imap.gmail.com",
        "imap_port": 993,
        "smtp_host": "smtp.gmail.com",
        "smtp_port": 465,
        "smtp_security": "ssl",
    },
    "outlook_app": {
        "imap_host": "outlook.office365.com",
        "imap_port": 993,
        "smtp_host": "smtp.office365.com",
        "smtp_port": 587,
        "smtp_security": "starttls",
    },
    "icloud": {
        "imap_host": "imap.mail.me.com",
        "imap_port": 993,
        "smtp_host": "smtp.mail.me.com",
        "smtp_port": 587,
        "smtp_security": "starttls",
    },
    "fastmail": {
        "imap_host": "imap.fastmail.com",
        "imap_port": 993,
        "smtp_host": "smtp.fastmail.com",
        "smtp_port": 465,
        "smtp_security": "ssl",
    },
}


def resolve_imap_settings(fields):
    """Applies provider presets to user fields without mutating the original dict."""
    out = dict(fields or {})
    preset_key = (out.get("preset") or "").strip().lower()
    preset = IMAP_PRESETS.get(preset_key, {})
    for key in ("imap_host", "imap_port", "smtp_host", "smtp_port", "smtp_security"):
        if not str(out.get(key) or "").strip() and key in preset:
            out[key] = str(preset[key])
    out["imap_port"] = int(str(out.get("imap_port") or "993").strip() or "993")
    out["smtp_port"] = int(str(out.get("smtp_port") or "465").strip() or "465")
    out["smtp_security"] = (out.get("smtp_security") or "ssl").strip().lower()
    return out


def safe_attachment_path(download_dir, filename):
    """Validates and resolves a safe destination path strictly inside `download_dir`."""
    raw = str(filename or "").strip()
    if not raw or "\x00" in raw:
        raise ValueError("Invalid attachment filename")
    if os.path.isabs(raw) or "/" in raw or "\\" in raw or ".." in raw:
        raise ValueError("Attachment filename must not contain path separators or traversal")
    base = Path(download_dir).expanduser().resolve()
    base.mkdir(parents=True, exist_ok=True)
    target = (base / raw).resolve()
    try:
        target.relative_to(base)
    except ValueError as exc:
        raise ValueError("Attachment path escapes download_dir") from exc
    return target


class MailRouter:
    """Loads multi-account snapshot JSON (reloading on mtime/inode change) and routes calls."""

    def __init__(self, accounts_file=None, data_dir=None, download_dir=None):
        self.accounts_file = (
            Path(accounts_file).expanduser()
            if accounts_file
            else Path(os.environ.get("ANIMUS_MAIL_ACCOUNTS_FILE", "")).expanduser()
            if os.environ.get("ANIMUS_MAIL_ACCOUNTS_FILE")
            else None
        )
        default_data = (
            self.accounts_file.parent / "mail_cache"
            if self.accounts_file
            else Path.home() / ".animus-mail-cache"
        )
        self.data_dir = Path(data_dir).expanduser() if data_dir else default_data
        self.download_dir = Path(
            download_dir
            or os.environ.get("ANIMUS_MAIL_DOWNLOAD_DIR")
            or "~/Downloads/animus-mail"
        ).expanduser()
        self._cached_stat = None
        self._accounts = []

    def _reload_if_needed(self):
        if not self.accounts_file or not self.accounts_file.exists():
            self._accounts = []
            self._cached_stat = None
            return
        st = self.accounts_file.stat()
        sig = (st.st_mtime_ns, st.st_ino, st.st_size)
        if sig == self._cached_stat:
            return
        with self.accounts_file.open("r", encoding="utf-8") as fh:
            data = json.load(fh)
        self._accounts = list(data.get("accounts") or [])
        self._cached_stat = sig

    def raw_accounts(self):
        self._reload_if_needed()
        return list(self._accounts)

    def list_accounts(self):
        """Returns sanitized account summaries (never exposing passwords/tokens)."""
        self._reload_if_needed()
        out = []
        for acc in self._accounts:
            meta = acc.get("metadata") or {}
            secrets = acc.get("secrets") or {}
            email_addr = meta.get("email") or secrets.get("email") or ""
            out.append(
                {
                    "account_id": acc.get("account_id", ""),
                    "profile_id": acc.get("profile_id") or "imap_smtp",
                    "email": email_addr,
                    "account_hint": acc.get("account_hint") or email_addr or acc.get("account_id", ""),
                    "is_default": bool(acc.get("is_default", False)),
                }
            )
        return out

    def resolve_account(self, account=None):
        """Resolves an account record by alias (`account_id`), email address, or default."""
        self._reload_if_needed()
        if not self._accounts:
            raise ValueError(
                "No mail accounts configured. Add an account in Animus Plugin Center first."
            )
        wanted = (account or "").strip().lower()
        if not wanted:
            for acc in self._accounts:
                if acc.get("is_default"):
                    return acc
            return self._accounts[0]

        for acc in self._accounts:
            if (acc.get("account_id") or "").strip().lower() == wanted:
                return acc
        for acc in self._accounts:
            meta = acc.get("metadata") or {}
            secrets = acc.get("secrets") or {}
            email_addr = (meta.get("email") or secrets.get("email") or "").strip().lower()
            if email_addr and email_addr == wanted:
                return acc

        available = ", ".join(acc.get("account_id", "") for acc in self._accounts)
        raise ValueError(f"Unknown mail account `{account}`. Available accounts: [{available}]")

    def get_driver(self, account=None):
        from drivers.gmail_oauth import GmailOAuthDriver
        from drivers.imap_smtp import ImapSmtpDriver
        from drivers.outlook_oauth import OutlookOAuthDriver
        from drivers.webhook_only import WebhookOnlyDriver

        acc = self.resolve_account(account)
        profile = (acc.get("profile_id") or "imap_smtp").strip().lower()
        if profile == "imap_smtp":
            return acc, ImapSmtpDriver(acc, download_dir=self.download_dir)
        if profile == "qq_oauth":
            from drivers.qq_mcp import QQMailDriver
            return acc, QQMailDriver(acc, self.download_dir)
        if profile == "fastmail_oauth":
            from drivers.fastmail import FastmailDriver
            return acc, FastmailDriver(acc)
        if profile == "gmail_oauth":
            return acc, GmailOAuthDriver(acc, download_dir=self.download_dir)
        if profile == "outlook_oauth":
            return acc, OutlookOAuthDriver(acc, download_dir=self.download_dir)
        if profile == "webhook_only":
            return acc, WebhookOnlyDriver(acc, data_dir=self.data_dir)
        raise ValueError(f"Unsupported mail profile `{profile}`")
