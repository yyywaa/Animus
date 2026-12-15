"""Pure-stdlib Gmail REST API v1 driver using OAuth2 Bearer tokens."""
import base64
import json
import urllib.parse
import urllib.request
from email.message import EmailMessage

from router import safe_attachment_path
from webhook_parsers import strip_html

API_BASE = "https://gmail.googleapis.com/gmail/v1/users/me"
LIMIT = 10 * 1024 * 1024


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class GmailOAuthDriver:
    def __init__(self, account, download_dir):
        self.account = account
        self.download_dir = download_dir
        self.token = (account.get("access_token") or "").strip()

    def _req(self, path, method="GET", body=None):
        if not self.token:
            raise ValueError("Gmail OAuth account is not signed in. Reconnect in Plugin Center.")
        url = f"{API_BASE}{path}"
        if urllib.parse.urlsplit(url).scheme != "https":
            raise ValueError("HTTPS required")
        headers = {
            "Authorization": f"Bearer {self.token}",
            "User-Agent": "Animus-Mail/0.1",
        }
        data = None
        if body is not None:
            headers["Content-Type"] = "application/json"
            data = json.dumps(body).encode("utf-8")
        req = urllib.request.Request(url, method=method, headers=headers, data=data)
        with urllib.request.build_opener(_NoRedirect).open(req, timeout=20) as resp:
            raw = resp.read(LIMIT + 1)
            if len(raw) > LIMIT:
                raise ValueError("Gmail API response exceeded size limit")
            if not raw:
                return {}
            return json.loads(raw.decode("utf-8"))

    def _build_raw_mime(self, to, subject="", body="", cc=None, bcc=None, in_reply_to=None, references=None):
        msg = EmailMessage()
        msg["To"] = ", ".join(to) if isinstance(to, list) else str(to)
        if cc:
            msg["Cc"] = ", ".join(cc) if isinstance(cc, list) else str(cc)
        if bcc:
            msg["Bcc"] = ", ".join(bcc) if isinstance(bcc, list) else str(bcc)
        msg["Subject"] = subject or "(no subject)"
        if in_reply_to:
            msg["In-Reply-To"] = in_reply_to
        if references:
            msg["References"] = references
        msg.set_content(body or "")
        return base64.urlsafe_b64encode(msg.as_bytes()).decode("ascii").rstrip("=")

    def list_folders(self):
        res = self._req("/labels")
        return [{"id": l.get("id"), "name": l.get("name"), "type": l.get("type")} for l in res.get("labels", [])]

    def list_messages(self, folder="INBOX", limit=20, unread_only=False):
        q_parts = []
        if folder and folder.upper() != "ALL":
            q_parts.append(f"in:{folder}")
        if unread_only:
            q_parts.append("is:unread")
        return self.search_messages(" ".join(q_parts), folder=folder, limit=limit)

    def search_messages(self, query, folder="INBOX", limit=20):
        cap = max(1, min(int(limit or 20), 50))
        params = {"maxResults": str(cap)}
        if query:
            params["q"] = query
        listing = self._req("/messages?" + urllib.parse.urlencode(params))
        out = []
        for item in listing.get("messages", [])[:cap]:
            mid = item.get("id")
            if not mid:
                continue
            detail = self._req(
                f"/messages/{mid}?format=metadata&metadataHeaders=From&metadataHeaders=To&metadataHeaders=Subject&metadataHeaders=Date&metadataHeaders=Message-ID"
            )
            hdrs = {
                h["name"].lower(): h["value"]
                for h in detail.get("payload", {}).get("headers", [])
                if "name" in h and "value" in h
            }
            labels = detail.get("labelIds") or []
            out.append(
                {
                    "id": mid,
                    "thread_id": detail.get("threadId", ""),
                    "from": hdrs.get("from", ""),
                    "to": hdrs.get("to", ""),
                    "subject": hdrs.get("subject", ""),
                    "date": hdrs.get("date", ""),
                    "snippet": detail.get("snippet", ""),
                    "unread": "UNREAD" in labels,
                    "flagged": "STARRED" in labels,
                }
            )
        return out

    def get_message(self, message_id, folder="INBOX"):
        detail = self._req(f"/messages/{message_id}?format=full")
        payload = detail.get("payload") or {}
        hdrs = {
            h["name"].lower(): h["value"]
            for h in payload.get("headers", [])
            if "name" in h and "value" in h
        }
        text_parts = []
        html_parts = []
        attachments = []

        def walk(part):
            mime = (part.get("mimeType") or "").lower()
            fname = part.get("filename") or ""
            body_obj = part.get("body") or {}
            if fname and body_obj.get("attachmentId"):
                attachments.append(
                    {
                        "filename": fname,
                        "content_type": mime,
                        "size": int(body_obj.get("size", 0) or 0),
                        "attachment_id": body_obj["attachmentId"],
                    }
                )
            elif body_obj.get("data"):
                raw = base64.urlsafe_b64decode(body_obj["data"] + "===").decode("utf-8", errors="replace")
                if mime == "text/plain":
                    text_parts.append(raw)
                elif mime == "text/html":
                    html_parts.append(raw)
            for sub in part.get("parts") or []:
                walk(sub)

        walk(payload)
        body_text = "\n".join(text_parts).strip() or strip_html("\n".join(html_parts))
        return {
            "id": detail.get("id", message_id),
            "thread_id": detail.get("threadId", ""),
            "from": hdrs.get("from", ""),
            "to": hdrs.get("to", ""),
            "cc": hdrs.get("cc", ""),
            "subject": hdrs.get("subject", ""),
            "date": hdrs.get("date", ""),
            "message_id": hdrs.get("message-id", ""),
            "body": body_text,
            "attachments": attachments,
        }

    def create_draft(self, to, subject="", body="", cc=None, folder="Drafts"):
        raw = self._build_raw_mime(to=to, subject=subject, body=body, cc=cc)
        res = self._req("/drafts", method="POST", body={"message": {"raw": raw}})
        return {"draft_id": res.get("id", ""), "draft_saved": True}

    def update_draft(self, draft_id, to, subject="", body="", cc=None, folder="Drafts"):
        raw = self._build_raw_mime(to=to, subject=subject, body=body, cc=cc)
        res = self._req(f"/drafts/{draft_id}", method="PUT", body={"id": draft_id, "message": {"raw": raw}})
        return {"draft_id": res.get("id", draft_id), "updated": True}

    def send_email(self, to, subject="", body="", cc=None, bcc=None):
        raw = self._build_raw_mime(to=to, subject=subject, body=body, cc=cc, bcc=bcc)
        res = self._req("/messages/send", method="POST", body={"raw": raw})
        return {"sent": True, "id": res.get("id", ""), "to": to, "subject": subject}

    def reply_email(self, message_id, body, folder="INBOX", reply_all=False):
        orig = self.get_message(message_id=message_id)
        subj = orig.get("subject") or ""
        if not subj.lower().startswith("re:"):
            subj = f"Re: {subj}"
        raw = self._build_raw_mime(
            to=orig.get("from", ""),
            subject=subj,
            body=body,
            cc=orig.get("cc") if reply_all else None,
            in_reply_to=orig.get("message_id") or None,
            references=orig.get("message_id") or None,
        )
        payload = {"raw": raw}
        if orig.get("thread_id"):
            payload["threadId"] = orig["thread_id"]
        res = self._req("/messages/send", method="POST", body=payload)
        return {"replied": True, "id": res.get("id", ""), "subject": subj}

    def forward_email(self, message_id, to, note="", folder="INBOX"):
        orig = self.get_message(message_id=message_id)
        subj = orig.get("subject") or ""
        if not subj.lower().startswith("fwd:"):
            subj = f"Fwd: {subj}"
        fwd_body = (
            f"{note}\n\n---------- Forwarded message ----------\n"
            f"From: {orig.get('from','')}\nSubject: {orig.get('subject','')}\n\n{orig.get('body','')}"
        ).strip()
        return self.send_email(to=to, subject=subj, body=fwd_body)

    def mark_read(self, message_id, folder="INBOX"):
        self._req(f"/messages/{message_id}/modify", method="POST", body={"removeLabelIds": ["UNREAD"]})
        return {"ok": True, "id": message_id}

    def mark_unread(self, message_id, folder="INBOX"):
        self._req(f"/messages/{message_id}/modify", method="POST", body={"addLabelIds": ["UNREAD"]})
        return {"ok": True, "id": message_id}

    def flag_message(self, message_id, flagged=True, folder="INBOX"):
        body = {"addLabelIds": ["STARRED"]} if flagged else {"removeLabelIds": ["STARRED"]}
        self._req(f"/messages/{message_id}/modify", method="POST", body=body)
        return {"ok": True, "id": message_id, "flagged": bool(flagged)}

    def move_message(self, message_id, destination_folder, folder="INBOX"):
        self._req(
            f"/messages/{message_id}/modify",
            method="POST",
            body={"addLabelIds": [destination_folder], "removeLabelIds": ["INBOX"]},
        )
        return {"moved": True, "id": message_id, "destination": destination_folder}

    def archive_message(self, message_id, folder="INBOX", archive_folder="Archive"):
        self._req(f"/messages/{message_id}/modify", method="POST", body={"removeLabelIds": ["INBOX"]})
        return {"archived": True, "id": message_id}

    def delete_message(self, message_id, folder="INBOX"):
        self._req(f"/messages/{message_id}/trash", method="POST", body={})
        return {"deleted": True, "id": message_id}

    def download_attachment(self, message_id, filename, folder="INBOX"):
        msg = self.get_message(message_id=message_id)
        for att in msg.get("attachments") or []:
            if att.get("filename") == filename and att.get("attachment_id"):
                att_res = self._req(f"/messages/{message_id}/attachments/{att['attachment_id']}")
                raw = base64.urlsafe_b64decode((att_res.get("data") or "") + "===")
                dest = safe_attachment_path(self.download_dir, filename)
                dest.write_bytes(raw)
                return {"saved_path": str(dest), "size": len(raw), "filename": filename}
        raise ValueError(f"Attachment `{filename}` not found on Gmail message `{message_id}`")
