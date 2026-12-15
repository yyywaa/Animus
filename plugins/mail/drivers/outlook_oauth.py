"""Pure-stdlib Microsoft Graph Mail API driver using OAuth2 Bearer tokens."""
import base64
import json
import urllib.parse
import urllib.request

from router import safe_attachment_path
from webhook_parsers import strip_html

GRAPH_BASE = "https://graph.microsoft.com/v1.0/me"
LIMIT = 10 * 1024 * 1024


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def _addr_list(val):
    if not val:
        return []
    items = val if isinstance(val, list) else str(val).split(",")
    return [{"emailAddress": {"address": x.strip()}} for x in items if x.strip()]


class OutlookOAuthDriver:
    def __init__(self, account, download_dir):
        self.account = account
        self.download_dir = download_dir
        self.token = (account.get("access_token") or "").strip()

    def _req(self, path, method="GET", body=None, extra_headers=None):
        if not self.token:
            raise ValueError("Outlook OAuth account is not signed in. Reconnect in Plugin Center.")
        url = f"{GRAPH_BASE}{path}"
        if urllib.parse.urlsplit(url).scheme != "https":
            raise ValueError("HTTPS required")
        headers = {
            "Authorization": f"Bearer {self.token}",
            "User-Agent": "Animus-Mail/0.1",
        }
        if extra_headers:
            headers.update(extra_headers)
        data = None
        if body is not None:
            headers["Content-Type"] = "application/json"
            data = json.dumps(body).encode("utf-8")
        req = urllib.request.Request(url, method=method, headers=headers, data=data)
        with urllib.request.build_opener(_NoRedirect).open(req, timeout=20) as resp:
            raw = resp.read(LIMIT + 1)
            if len(raw) > LIMIT:
                raise ValueError("Microsoft Graph response exceeded size limit")
            if not raw:
                return {}
            return json.loads(raw.decode("utf-8"))

    def list_folders(self):
        res = self._req("/mailFolders?$top=50")
        return [
            {
                "id": f.get("id", ""),
                "name": f.get("displayName", ""),
                "unread_count": f.get("unreadItemCount", 0),
                "total_count": f.get("totalItemCount", 0),
            }
            for f in res.get("value", [])
        ]

    def _format_summary(self, m):
        frm = ((m.get("from") or {}).get("emailAddress") or {}).get("address", "")
        to_list = [
            ((r.get("emailAddress") or {}).get("address", ""))
            for r in (m.get("toRecipients") or [])
        ]
        return {
            "id": m.get("id", ""),
            "from": frm,
            "to": ", ".join(x for x in to_list if x),
            "subject": m.get("subject", ""),
            "date": m.get("receivedDateTime", ""),
            "snippet": m.get("bodyPreview", ""),
            "unread": not bool(m.get("isRead", True)),
            "flagged": ((m.get("flag") or {}).get("flagStatus") == "flagged"),
            "has_attachments": bool(m.get("hasAttachments", False)),
        }

    def list_messages(self, folder="INBOX", limit=20, unread_only=False):
        cap = max(1, min(int(limit or 20), 50))
        folder_seg = "inbox" if (folder or "INBOX").upper() == "INBOX" else urllib.parse.quote(folder, safe="")
        params = [f"$top={cap}", "$orderby=receivedDateTime desc"]
        if unread_only:
            params.append("$filter=isRead eq false")
        res = self._req(f"/mailFolders/{folder_seg}/messages?" + "&".join(params))
        return [self._format_summary(m) for m in res.get("value", [])]

    def search_messages(self, query, folder="INBOX", limit=20):
        cap = max(1, min(int(limit or 20), 50))
        q = urllib.parse.quote(f'"{query or ""}"')
        res = self._req(f"/messages?$search={q}&$top={cap}", extra_headers={"ConsistencyLevel": "eventual"})
        return [self._format_summary(m) for m in res.get("value", [])]

    def get_message(self, message_id, folder="INBOX"):
        m = self._req(f"/messages/{message_id}?$expand=attachments")
        body_obj = m.get("body") or {}
        content = body_obj.get("content", "")
        if (body_obj.get("contentType") or "").lower() == "html":
            content = strip_html(content)
        atts = [
            {
                "id": a.get("id", ""),
                "filename": a.get("name", "attachment"),
                "content_type": a.get("contentType", "application/octet-stream"),
                "size": int(a.get("size", 0) or 0),
            }
            for a in (m.get("attachments") or [])
        ]
        summary = self._format_summary(m)
        summary["body"] = content
        summary["message_id"] = m.get("internetMessageId", "")
        summary["attachments"] = atts
        return summary

    def create_draft(self, to, subject="", body="", cc=None, folder="Drafts"):
        res = self._req(
            "/messages",
            method="POST",
            body={
                "subject": subject or "(no subject)",
                "body": {"contentType": "Text", "content": body or ""},
                "toRecipients": _addr_list(to),
                "ccRecipients": _addr_list(cc),
            },
        )
        return {"draft_id": res.get("id", ""), "draft_saved": True}

    def update_draft(self, draft_id, to, subject="", body="", cc=None, folder="Drafts"):
        res = self._req(
            f"/messages/{draft_id}",
            method="PATCH",
            body={
                "subject": subject or "(no subject)",
                "body": {"contentType": "Text", "content": body or ""},
                "toRecipients": _addr_list(to),
                "ccRecipients": _addr_list(cc),
            },
        )
        return {"draft_id": res.get("id", draft_id), "updated": True}

    def send_email(self, to, subject="", body="", cc=None, bcc=None):
        self._req(
            "/sendMail",
            method="POST",
            body={
                "message": {
                    "subject": subject or "(no subject)",
                    "body": {"contentType": "Text", "content": body or ""},
                    "toRecipients": _addr_list(to),
                    "ccRecipients": _addr_list(cc),
                    "bccRecipients": _addr_list(bcc),
                },
                "saveToSentItems": True,
            },
        )
        return {"sent": True, "to": to, "subject": subject}

    def reply_email(self, message_id, body, folder="INBOX", reply_all=False):
        ep = "replyAll" if reply_all else "reply"
        self._req(f"/messages/{message_id}/{ep}", method="POST", body={"comment": body or ""})
        return {"replied": True, "id": message_id}

    def forward_email(self, message_id, to, note="", folder="INBOX"):
        self._req(
            f"/messages/{message_id}/forward",
            method="POST",
            body={"comment": note or "", "toRecipients": _addr_list(to)},
        )
        return {"forwarded": True, "id": message_id, "to": to}

    def mark_read(self, message_id, folder="INBOX"):
        self._req(f"/messages/{message_id}", method="PATCH", body={"isRead": True})
        return {"ok": True, "id": message_id}

    def mark_unread(self, message_id, folder="INBOX"):
        self._req(f"/messages/{message_id}", method="PATCH", body={"isRead": False})
        return {"ok": True, "id": message_id}

    def flag_message(self, message_id, flagged=True, folder="INBOX"):
        status = "flagged" if flagged else "notFlagged"
        self._req(f"/messages/{message_id}", method="PATCH", body={"flag": {"flagStatus": status}})
        return {"ok": True, "id": message_id, "flagged": bool(flagged)}

    def move_message(self, message_id, destination_folder, folder="INBOX"):
        self._req(f"/messages/{message_id}/move", method="POST", body={"destinationId": destination_folder})
        return {"moved": True, "id": message_id, "destination": destination_folder}

    def archive_message(self, message_id, folder="INBOX", archive_folder="archive"):
        return self.move_message(message_id=message_id, destination_folder=archive_folder or "archive", folder=folder)

    def delete_message(self, message_id, folder="INBOX"):
        self._req(f"/messages/{message_id}", method="DELETE")
        return {"deleted": True, "id": message_id}

    def download_attachment(self, message_id, filename, folder="INBOX"):
        res = self._req(f"/messages/{message_id}/attachments")
        for att in res.get("value", []):
            if att.get("name") == filename and att.get("contentBytes"):
                raw = base64.b64decode(att["contentBytes"])
                dest = safe_attachment_path(self.download_dir, filename)
                dest.write_bytes(raw)
                return {"saved_path": str(dest), "size": len(raw), "filename": filename}
        raise ValueError(f"Attachment `{filename}` not found on Outlook message `{message_id}`")
