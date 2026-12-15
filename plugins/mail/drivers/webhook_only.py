"""Inbound webhook-only mail driver backed by a local 0600 200-message ring buffer."""
import json
import os
from pathlib import Path
import uuid

MAX_CACHED_MESSAGES = 200
MAX_BODY_BYTES = 64 * 1024


class WebhookOnlyDriver:
    def __init__(self, account, data_dir):
        self.account = account
        self.account_id = account.get("account_id") or "webhook"
        self.data_dir = Path(data_dir)
        self.store_path = self.data_dir / f"webhook_inbox_{self.account_id}.json"

    def _load(self):
        if not self.store_path.exists():
            return []
        try:
            with self.store_path.open("r", encoding="utf-8") as fh:
                data = json.load(fh)
            return list(data.get("messages") or [])
        except Exception:
            return []

    def _save(self, messages):
        self.data_dir.mkdir(parents=True, exist_ok=True)
        tmp = self.data_dir / f".webhook_inbox_{self.account_id}.{uuid.uuid4().hex}.tmp"
        payload = {"account_id": self.account_id, "messages": messages[:MAX_CACHED_MESSAGES]}
        raw = json.dumps(payload, ensure_ascii=False, indent=2).encode("utf-8")
        with tmp.open("wb") as fh:
            fh.write(raw)
        try:
            os.chmod(tmp, 0o600)
        except OSError:
            pass
        os.replace(tmp, self.store_path)

    def record_inbound(self, msg):
        messages = self._load()
        mid = str(msg.get("id") or "")
        messages = [m for m in messages if str(m.get("id") or "") != mid]
        entry = dict(msg)
        body = str(entry.get("body") or "")
        if len(body.encode("utf-8")) > MAX_BODY_BYTES:
            entry["body"] = body.encode("utf-8")[:MAX_BODY_BYTES].decode("utf-8", errors="ignore")
        messages.insert(0, entry)
        self._save(messages[:MAX_CACHED_MESSAGES])

    def list_folders(self):
        return [{"name": "INBOX", "type": "webhook_cache"}]

    def list_messages(self, folder="INBOX", limit=20, unread_only=False):
        msgs = self._load()[: max(1, min(int(limit or 20), 100))]
        return [
            {
                "id": m.get("id", ""),
                "from": m.get("from", ""),
                "to": m.get("to", ""),
                "subject": m.get("subject", ""),
                "date": m.get("date", ""),
                "snippet": str(m.get("body") or "")[:240],
                "has_attachments": bool(m.get("attachments")),
            }
            for m in msgs
        ]

    def get_message(self, message_id, folder="INBOX"):
        for m in self._load():
            if str(m.get("id") or "") == str(message_id):
                return m
        raise ValueError(f"Message `{message_id}` not found in local webhook cache")

    def search_messages(self, query, folder="INBOX", limit=20):
        q = (query or "").strip().lower()
        out = []
        for m in self._load():
            hay = " ".join(
                str(m.get(k) or "") for k in ("from", "to", "subject", "body")
            ).lower()
            if not q or q in hay:
                out.append(
                    {
                        "id": m.get("id", ""),
                        "from": m.get("from", ""),
                        "subject": m.get("subject", ""),
                        "date": m.get("date", ""),
                        "snippet": str(m.get("body") or "")[:240],
                    }
                )
                if len(out) >= max(1, min(int(limit or 20), 100)):
                    break
        return out

    def _unsupported(self, op):
        raise ValueError(
            f"Operation `{op}` is not supported on inbound-only `webhook_only` account `{self.account_id}`. "
            "Configure an IMAP/SMTP, Gmail OAuth, or Outlook OAuth account for outbound/manage operations."
        )

    def create_draft(self, **kwargs):
        self._unsupported("create_draft")

    def update_draft(self, **kwargs):
        self._unsupported("update_draft")

    def send_email(self, **kwargs):
        self._unsupported("send_email")

    def reply_email(self, **kwargs):
        self._unsupported("reply_email")

    def forward_email(self, **kwargs):
        self._unsupported("forward_email")

    def mark_read(self, **kwargs):
        self._unsupported("mark_read")

    def mark_unread(self, **kwargs):
        self._unsupported("mark_unread")

    def flag_message(self, **kwargs):
        self._unsupported("flag_message")

    def move_message(self, **kwargs):
        self._unsupported("move_message")

    def archive_message(self, **kwargs):
        self._unsupported("archive_message")

    def delete_message(self, **kwargs):
        self._unsupported("delete_message")

    def download_attachment(self, **kwargs):
        self._unsupported("download_attachment")
