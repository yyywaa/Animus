"""Pure-stdlib IMAP4_SSL and SMTP_SSL/STARTTLS mail driver."""
import email
import email.policy
import email.utils
import imaplib
import smtplib
import ssl
import time
from email.message import EmailMessage

from router import resolve_imap_settings, safe_attachment_path
from webhook_parsers import parse_rfc822_bytes


class ImapSmtpDriver:
    def __init__(self, account, download_dir):
        self.account = account
        self.download_dir = download_dir
        secrets = account.get("secrets") or {}
        self.cfg = resolve_imap_settings(secrets)
        self.email_addr = (self.cfg.get("email") or "").strip()
        self.password = self.cfg.get("password") or ""
        self.imap_host = (self.cfg.get("imap_host") or "").strip()
        self.imap_port = int(self.cfg.get("imap_port") or 993)
        self.smtp_host = (self.cfg.get("smtp_host") or "").strip()
        self.smtp_port = int(self.cfg.get("smtp_port") or 465)
        self.smtp_security = (self.cfg.get("smtp_security") or "ssl").strip().lower()

    def _connect_imap(self):
        if not self.imap_host or not self.email_addr or not self.password:
            raise ValueError("Incomplete IMAP credentials for this account")
        ctx = ssl.create_default_context()
        imap = imaplib.IMAP4_SSL(self.imap_host, self.imap_port, ssl_context=ctx, timeout=20)
        imap.login(self.email_addr, self.password)
        return imap

    def _send_mime(self, msg, recipients):
        if not self.smtp_host or not self.email_addr or not self.password:
            raise ValueError("Incomplete SMTP credentials for this account")
        ctx = ssl.create_default_context()
        if self.smtp_security == "starttls":
            with smtplib.SMTP(self.smtp_host, self.smtp_port, timeout=20) as smtp:
                smtp.ehlo()
                smtp.starttls(context=ctx)
                smtp.ehlo()
                smtp.login(self.email_addr, self.password)
                smtp.send_message(msg, from_addr=self.email_addr, to_addrs=recipients)
        else:
            with smtplib.SMTP_SSL(self.smtp_host, self.smtp_port, context=ctx, timeout=20) as smtp:
                smtp.login(self.email_addr, self.password)
                smtp.send_message(msg, from_addr=self.email_addr, to_addrs=recipients)

    def _build_email(self, to, subject, body, cc=None, bcc=None, in_reply_to=None, references=None):
        msg = EmailMessage()
        msg["From"] = self.email_addr
        to_list = [x.strip() for x in (to if isinstance(to, list) else str(to).split(",")) if x.strip()]
        if not to_list:
            raise ValueError("Recipient `to` is required")
        msg["To"] = ", ".join(to_list)
        all_rcpts = list(to_list)
        if cc:
            cc_list = [x.strip() for x in (cc if isinstance(cc, list) else str(cc).split(",")) if x.strip()]
            if cc_list:
                msg["Cc"] = ", ".join(cc_list)
                all_rcpts.extend(cc_list)
        if bcc:
            bcc_list = [x.strip() for x in (bcc if isinstance(bcc, list) else str(bcc).split(",")) if x.strip()]
            all_rcpts.extend(bcc_list)
        msg["Subject"] = subject or "(no subject)"
        msg["Date"] = email.utils.formatdate(localtime=True)
        msg["Message-ID"] = email.utils.make_msgid()
        if in_reply_to:
            msg["In-Reply-To"] = in_reply_to
        if references:
            msg["References"] = references
        msg.set_content(body or "")
        return msg, all_rcpts

    def list_folders(self):
        with self._connect_imap() as imap:
            status, lines = imap.list()
            if status != "OK":
                raise ValueError("IMAP LIST failed")
            out = []
            for raw in lines or []:
                text = raw.decode("utf-8", errors="replace") if isinstance(raw, bytes) else str(raw)
                parts = text.rsplit('"', 2)
                name = parts[-2] if len(parts) >= 2 else text.split()[-1]
                out.append({"name": name, "raw": text})
            return out

    def list_messages(self, folder="INBOX", limit=20, unread_only=False):
        cap = max(1, min(int(limit or 20), 100))
        with self._connect_imap() as imap:
            status, _ = imap.select(folder or "INBOX", readonly=True)
            if status != "OK":
                raise ValueError(f"Failed to select folder `{folder}`")
            criteria = "UNSEEN" if unread_only else "ALL"
            status, data = imap.uid("search", None, criteria)
            if status != "OK":
                return []
            uids = (data[0] or b"").split()[-cap:]
            uids.reverse()
            return self._fetch_summaries(imap, uids)

    def _fetch_summaries(self, imap, uids):
        out = []
        for uid_b in uids:
            uid = uid_b.decode("ascii", errors="ignore")
            status, fetched = imap.uid("fetch", uid, "(FLAGS BODY.PEEK[HEADER.FIELDS (FROM TO SUBJECT DATE MESSAGE-ID)])")
            if status != "OK" or not fetched or not isinstance(fetched[0], tuple):
                continue
            raw_hdr = fetched[0][1]
            meta_line = fetched[0][0].decode("utf-8", errors="ignore")
            msg = email.message_from_bytes(raw_hdr, policy=email.policy.default)
            out.append(
                {
                    "id": uid,
                    "from": str(msg.get("From") or ""),
                    "to": str(msg.get("To") or ""),
                    "subject": str(msg.get("Subject") or ""),
                    "date": str(msg.get("Date") or ""),
                    "message_id": str(msg.get("Message-ID") or ""),
                    "unread": "\\Seen" not in meta_line,
                    "flagged": "\\Flagged" in meta_line,
                }
            )
        return out

    def get_message(self, message_id, folder="INBOX"):
        with self._connect_imap() as imap:
            status, _ = imap.select(folder or "INBOX", readonly=True)
            if status != "OK":
                raise ValueError(f"Failed to select folder `{folder}`")
            status, fetched = imap.uid("fetch", str(message_id), "(RFC822)")
            if status != "OK" or not fetched or not isinstance(fetched[0], tuple):
                raise ValueError(f"Message UID `{message_id}` not found in `{folder}`")
            parsed = parse_rfc822_bytes(fetched[0][1])
            parsed["id"] = str(message_id)
            parsed["folder"] = folder or "INBOX"
            return parsed

    def search_messages(self, query, folder="INBOX", limit=20):
        cap = max(1, min(int(limit or 20), 100))
        q = (query or "").strip().replace('"', "")
        with self._connect_imap() as imap:
            status, _ = imap.select(folder or "INBOX", readonly=True)
            if status != "OK":
                raise ValueError(f"Failed to select folder `{folder}`")
            criteria = f'(OR SUBJECT "{q}" FROM "{q}")' if q else "ALL"
            status, data = imap.uid("search", None, criteria)
            if status != "OK":
                return []
            uids = (data[0] or b"").split()[-cap:]
            uids.reverse()
            return self._fetch_summaries(imap, uids)

    def create_draft(self, to, subject="", body="", cc=None, folder="Drafts"):
        msg, _ = self._build_email(to=to, subject=subject, body=body, cc=cc)
        with self._connect_imap() as imap:
            status, _ = imap.append(
                folder or "Drafts",
                "\\Draft",
                imaplib.Time2Internaldate(time.time()),
                msg.as_bytes(),
            )
            if status != "OK":
                raise ValueError(f"Failed to save draft to `{folder}`")
        return {"draft_saved": True, "folder": folder or "Drafts", "message_id": msg["Message-ID"]}

    def update_draft(self, draft_id, to, subject="", body="", cc=None, folder="Drafts"):
        res = self.create_draft(to=to, subject=subject, body=body, cc=cc, folder=folder)
        if draft_id:
            try:
                self.delete_message(message_id=draft_id, folder=folder)
            except Exception:
                pass
        res["replaced_draft_id"] = str(draft_id)
        return res

    def send_email(self, to, subject="", body="", cc=None, bcc=None):
        msg, rcpts = self._build_email(to=to, subject=subject, body=body, cc=cc, bcc=bcc)
        self._send_mime(msg, rcpts)
        return {"sent": True, "to": msg["To"], "subject": msg["Subject"], "message_id": msg["Message-ID"]}

    def reply_email(self, message_id, body, folder="INBOX", reply_all=False):
        orig = self.get_message(message_id=message_id, folder=folder)
        to_addr = orig.get("from") or ""
        cc_addr = orig.get("cc") if reply_all else None
        subj = orig.get("subject") or ""
        if not subj.lower().startswith("re:"):
            subj = f"Re: {subj}"
        orig_mid = orig.get("message_id") or None
        msg, rcpts = self._build_email(
            to=to_addr,
            subject=subj,
            body=body,
            cc=cc_addr,
            in_reply_to=orig_mid,
            references=orig_mid,
        )
        self._send_mime(msg, rcpts)
        return {"replied": True, "to": msg["To"], "subject": subj, "message_id": msg["Message-ID"]}

    def forward_email(self, message_id, to, note="", folder="INBOX"):
        orig = self.get_message(message_id=message_id, folder=folder)
        subj = orig.get("subject") or ""
        if not subj.lower().startswith("fwd:"):
            subj = f"Fwd: {subj}"
        fwd_body = (
            f"{note}\n\n---------- Forwarded message ----------\n"
            f"From: {orig.get('from','')}\nDate: {orig.get('date','')}\n"
            f"Subject: {orig.get('subject','')}\n\n{orig.get('body','')}"
        ).strip()
        return self.send_email(to=to, subject=subj, body=fwd_body)

    def _store_flag(self, message_id, folder, op, flag):
        with self._connect_imap() as imap:
            status, _ = imap.select(folder or "INBOX", readonly=False)
            if status != "OK":
                raise ValueError(f"Failed to select folder `{folder}`")
            status, _ = imap.uid("store", str(message_id), op, flag)
            if status != "OK":
                raise ValueError(f"Failed to update flag `{flag}` on `{message_id}`")
        return {"ok": True, "id": str(message_id), "folder": folder or "INBOX"}

    def mark_read(self, message_id, folder="INBOX"):
        return self._store_flag(message_id, folder, "+FLAGS", "(\\Seen)")

    def mark_unread(self, message_id, folder="INBOX"):
        return self._store_flag(message_id, folder, "-FLAGS", "(\\Seen)")

    def flag_message(self, message_id, flagged=True, folder="INBOX"):
        return self._store_flag(message_id, folder, "+FLAGS" if flagged else "-FLAGS", "(\\Flagged)")

    def move_message(self, message_id, destination_folder, folder="INBOX"):
        with self._connect_imap() as imap:
            status, _ = imap.select(folder or "INBOX", readonly=False)
            if status != "OK":
                raise ValueError(f"Failed to select folder `{folder}`")
            status, _ = imap.uid("copy", str(message_id), destination_folder)
            if status != "OK":
                raise ValueError(f"Failed to copy message `{message_id}` to `{destination_folder}`")
            imap.uid("store", str(message_id), "+FLAGS", "(\\Deleted)")
            imap.expunge()
        return {"moved": True, "id": str(message_id), "destination": destination_folder}

    def archive_message(self, message_id, folder="INBOX", archive_folder="Archive"):
        return self.move_message(message_id=message_id, destination_folder=archive_folder or "Archive", folder=folder)

    def delete_message(self, message_id, folder="INBOX"):
        with self._connect_imap() as imap:
            status, _ = imap.select(folder or "INBOX", readonly=False)
            if status != "OK":
                raise ValueError(f"Failed to select folder `{folder}`")
            imap.uid("store", str(message_id), "+FLAGS", "(\\Deleted)")
            imap.expunge()
        return {"deleted": True, "id": str(message_id), "folder": folder or "INBOX"}

    def download_attachment(self, message_id, filename, folder="INBOX"):
        with self._connect_imap() as imap:
            status, _ = imap.select(folder or "INBOX", readonly=True)
            if status != "OK":
                raise ValueError(f"Failed to select folder `{folder}`")
            status, fetched = imap.uid("fetch", str(message_id), "(RFC822)")
            if status != "OK" or not fetched or not isinstance(fetched[0], tuple):
                raise ValueError(f"Message UID `{message_id}` not found")
            msg = email.message_from_bytes(fetched[0][1], policy=email.policy.default)
            for part in msg.walk():
                if part.is_multipart():
                    continue
                part_name = part.get_filename()
                if part_name and part_name == filename:
                    dest = safe_attachment_path(self.download_dir, part_name)
                    payload = part.get_payload(decode=True) or b""
                    dest.write_bytes(payload)
                    return {"saved_path": str(dest), "size": len(payload), "filename": part_name}
        raise ValueError(f"Attachment `{filename}` not found on message `{message_id}`")
