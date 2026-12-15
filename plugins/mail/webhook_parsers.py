"""Multi-provider inbound email webhook verifier and RFC822 MIME / JSON parser."""
import base64
import email
import email.policy
import hashlib
import hmac
import html
import json
import re
import time


_TAG_RE = re.compile(r"<[^>]+>")


def strip_html(raw_html):
    text = re.sub(r"(?is)<(script|style).*?>.*?</\1>", " ", raw_html or "")
    text = _TAG_RE.sub(" ", text)
    return re.sub(r"\s+", " ", html.unescape(text)).strip()


def _const_eq(a, b):
    return hmac.compare_digest(str(a or "").encode("utf-8"), str(b or "").encode("utf-8"))


def _decode_raw_bytes(payload):
    b64 = payload.get("raw_body_base64")
    if isinstance(b64, str) and b64:
        try:
            return base64.b64decode(b64)
        except Exception:
            pass
    utf8 = payload.get("raw_body_utf8")
    if isinstance(utf8, str):
        return utf8.encode("utf-8")
    jb = payload.get("json_body")
    if jb is not None:
        return json.dumps(jb).encode("utf-8")
    return b""


def parse_rfc822_bytes(raw_bytes):
    """Parses raw RFC822 MIME bytes (including GBK/ISO-8859-1 charsets) cleanly."""
    msg = email.message_from_bytes(raw_bytes, policy=email.policy.default)
    text_parts = []
    html_parts = []
    attachments = []

    if msg.is_multipart():
        for part in msg.walk():
            if part.is_multipart():
                continue
            disp = (part.get_content_disposition() or "").lower()
            ctype = (part.get_content_type() or "").lower()
            filename = part.get_filename()
            payload_bytes = part.get_payload(decode=True) or b""
            if disp == "attachment" or filename:
                attachments.append(
                    {
                        "filename": filename or "attachment",
                        "content_type": ctype or "application/octet-stream",
                        "size": len(payload_bytes),
                    }
                )
                continue
            charset = part.get_content_charset() or "utf-8"
            try:
                decoded = payload_bytes.decode(charset, errors="replace")
            except LookupError:
                decoded = payload_bytes.decode("utf-8", errors="replace")
            if ctype == "text/plain":
                text_parts.append(decoded)
            elif ctype == "text/html":
                html_parts.append(decoded)
    else:
        ctype = (msg.get_content_type() or "text/plain").lower()
        payload_bytes = msg.get_payload(decode=True) or b""
        charset = msg.get_content_charset() or "utf-8"
        try:
            decoded = payload_bytes.decode(charset, errors="replace")
        except LookupError:
            decoded = payload_bytes.decode("utf-8", errors="replace")
        if ctype == "text/html":
            html_parts.append(decoded)
        else:
            text_parts.append(decoded)

    body_text = "\n".join(p.strip() for p in text_parts if p.strip())
    if not body_text and html_parts:
        body_text = strip_html("\n".join(html_parts))

    return {
        "from": str(msg.get("From") or ""),
        "to": str(msg.get("To") or ""),
        "cc": str(msg.get("Cc") or ""),
        "subject": str(msg.get("Subject") or ""),
        "date": str(msg.get("Date") or ""),
        "message_id": str(msg.get("Message-ID") or "").strip(),
        "body": body_text,
        "attachments": attachments,
    }


def _verify_svix(headers, raw_bytes, secret, now_ts=None):
    svix_id = headers.get("svix-id", "")
    svix_ts = headers.get("svix-timestamp", "")
    svix_sig = headers.get("svix-signature", "")
    if not (svix_id and svix_ts and svix_sig):
        return False, "Missing Svix signature headers"
    try:
        ts_int = int(svix_ts)
    except ValueError:
        return False, "Invalid svix-timestamp"
    cur = int(now_ts if now_ts is not None else time.time())
    if abs(cur - ts_int) > 300:
        return False, "Svix webhook timestamp outside 5-minute tolerance window"

    raw_secret = secret
    if raw_secret.startswith("whsec_"):
        try:
            key_bytes = base64.b64decode(raw_secret[len("whsec_"):])
        except Exception:
            key_bytes = raw_secret.encode("utf-8")
    else:
        key_bytes = raw_secret.encode("utf-8")

    signed_content = f"{svix_id}.{svix_ts}.".encode("utf-8") + raw_bytes
    expected = base64.b64encode(
        hmac.new(key_bytes, signed_content, hashlib.sha256).digest()
    ).decode("ascii")

    for candidate in svix_sig.split():
        parts = candidate.split(",", 1)
        if len(parts) == 2 and parts[0] == "v1" and _const_eq(parts[1], expected):
            return True, None
    return False, "Invalid Svix HMAC-SHA256 signature"


def _verify_mailgun(json_body, secret):
    sig_obj = (json_body or {}).get("signature") if isinstance(json_body, dict) else None
    if not isinstance(sig_obj, dict):
        return False, "Missing Mailgun signature object"
    ts = str(sig_obj.get("timestamp") or "")
    token = str(sig_obj.get("token") or "")
    sig = str(sig_obj.get("signature") or "")
    if not (ts and token and sig):
        return False, "Incomplete Mailgun signature fields"
    expected = hmac.new(
        secret.encode("utf-8"),
        f"{ts}{token}".encode("utf-8"),
        hashlib.sha256,
    ).hexdigest()
    if _const_eq(sig.lower(), expected.lower()):
        return True, None
    return False, "Invalid Mailgun HMAC-SHA256 signature"


def _verify_shared_or_hub_hmac(headers, raw_bytes, secret):
    provided = headers.get("x-animus-webhook-secret", "")
    if provided and _const_eq(provided, secret):
        return True, None
    hub_sig = headers.get("x-hub-signature-256", "")
    if hub_sig.startswith("sha256="):
        expected = hmac.new(secret.encode("utf-8"), raw_bytes, hashlib.sha256).hexdigest()
        if _const_eq(hub_sig[len("sha256="):].lower(), expected.lower()):
            return True, None
    auth_hdr = headers.get("authorization", "")
    if auth_hdr.startswith("Bearer ") and _const_eq(auth_hdr[7:].strip(), secret):
        return True, None
    return False, "Invalid or missing webhook secret / HMAC signature"


def _has_any_auth_header(headers, json_body):
    if any(
        headers.get(k)
        for k in (
            "x-animus-webhook-secret",
            "x-hub-signature-256",
            "svix-signature",
            "authorization",
        )
    ):
        return True
    if isinstance(json_body, dict) and isinstance(json_body.get("signature"), dict):
        return True
    return False


def _detect_provider(headers, json_body, raw_bytes, hint="auto"):
    if hint and hint != "auto":
        return hint
    if headers.get("svix-signature"):
        return "resend"
    if isinstance(json_body, dict):
        if isinstance(json_body.get("signature"), dict) and "event-data" in json_body:
            return "mailgun"
        if "FromFull" in json_body or "MessageID" in json_body and "TextBody" in json_body:
            return "postmark"
        if json_body.get("type") == "email.received" and isinstance(json_body.get("data"), dict):
            return "resend"
        if "raw_mime" in json_body or "raw" in json_body:
            return "cloudflare"
    ctype = (headers.get("content-type") or "").lower()
    if "message/rfc822" in ctype or (not json_body and b"\nFrom:" in raw_bytes[:1024]):
        return "cloudflare"
    return "generic"


def _resolve_account_and_secret(channel, accounts, global_secret):
    matched = None
    if channel:
        ch_low = channel.strip().lower()
        for acc in accounts:
            if (acc.get("account_id") or "").strip().lower() == ch_low:
                matched = acc
                break
    secret = ""
    provider_hint = "auto"
    if matched:
        sec = matched.get("secrets") or {}
        secret = (sec.get("signing_secret") or "").strip()
        provider_hint = (sec.get("provider") or "auto").strip().lower() or "auto"
    if not secret:
        secret = (global_secret or "").strip()
    return matched, secret, provider_hint


def _match_account_by_recipient(to_str, accounts):
    to_low = (to_str or "").lower()
    if not to_low:
        return None
    for acc in accounts:
        meta = acc.get("metadata") or {}
        sec = acc.get("secrets") or {}
        addr = (meta.get("email") or sec.get("email") or "").strip().lower()
        if addr and addr in to_low:
            return acc
    return None


def parse_and_verify_webhook(payload, accounts, global_secret="", now_ts=None):
    """Verifies signature (fail-closed) and parses inbound mail webhook into standard event."""
    headers = {str(k).lower(): str(v) for k, v in (payload.get("headers") or {}).items()}
    channel = (payload.get("channel") or "").strip() or None
    is_test = bool(payload.get("is_test", False))
    json_body = payload.get("json_body")
    raw_bytes = _decode_raw_bytes(payload)

    matched_acc, secret, provider_hint = _resolve_account_and_secret(
        channel, accounts or [], global_secret
    )
    provider = _detect_provider(headers, json_body, raw_bytes, provider_hint)

    # Fail-closed verification on public requests; on local `is_test`, skip only if no auth header provided.
    must_verify = (not is_test) or _has_any_auth_header(headers, json_body)
    if must_verify:
        if not secret:
            return {
                "accepted": False,
                "reject_reason": "No webhook secret configured (fail-closed).",
                "http_status": 401,
                "events": [],
            }
        if provider == "resend" and headers.get("svix-signature"):
            ok, reason = _verify_svix(headers, raw_bytes, secret, now_ts=now_ts)
        elif provider == "mailgun" and isinstance(json_body, dict) and isinstance(json_body.get("signature"), dict):
            ok, reason = _verify_mailgun(json_body, secret)
        else:
            ok, reason = _verify_shared_or_hub_hmac(headers, raw_bytes, secret)
        if not ok:
            return {
                "accepted": False,
                "reject_reason": reason,
                "http_status": 401,
                "events": [],
            }

    parsed = None
    if provider == "resend" and isinstance(json_body, dict):
        d = json_body.get("data") if isinstance(json_body.get("data"), dict) else json_body
        to_val = d.get("to")
        if isinstance(to_val, list):
            to_val = ", ".join(str(x) for x in to_val)
        parsed = {
            "from": str(d.get("from") or ""),
            "to": str(to_val or ""),
            "cc": ", ".join(d.get("cc") or []) if isinstance(d.get("cc"), list) else str(d.get("cc") or ""),
            "subject": str(d.get("subject") or ""),
            "date": str(d.get("created_at") or json_body.get("created_at") or ""),
            "message_id": str(d.get("message_id") or d.get("email_id") or ""),
            "body": str(d.get("text") or strip_html(d.get("html") or "")),
            "attachments": [
                {
                    "filename": a.get("filename", "attachment"),
                    "content_type": a.get("content_type", "application/octet-stream"),
                    "size": int(a.get("size", 0) or 0),
                }
                for a in (d.get("attachments") or [])
                if isinstance(a, dict)
            ],
        }
    elif provider == "mailgun" and isinstance(json_body, dict):
        ed = json_body.get("event-data") if isinstance(json_body.get("event-data"), dict) else json_body
        msg_hdrs = ((ed.get("message") or {}).get("headers") or {}) if isinstance(ed.get("message"), dict) else {}
        parsed = {
            "from": str(msg_hdrs.get("from") or ed.get("sender") or ""),
            "to": str(msg_hdrs.get("to") or ed.get("recipient") or ""),
            "cc": str(msg_hdrs.get("cc") or ""),
            "subject": str(msg_hdrs.get("subject") or ed.get("subject") or ""),
            "date": str(ed.get("timestamp") or ""),
            "message_id": str(msg_hdrs.get("message-id") or ed.get("id") or ""),
            "body": str(ed.get("body-plain") or ed.get("stripped-text") or ""),
            "attachments": [],
        }
    elif provider == "postmark" and isinstance(json_body, dict):
        parsed = {
            "from": str(json_body.get("From") or (json_body.get("FromFull") or {}).get("Email") or ""),
            "to": str(json_body.get("To") or ""),
            "cc": str(json_body.get("Cc") or ""),
            "subject": str(json_body.get("Subject") or ""),
            "date": str(json_body.get("Date") or ""),
            "message_id": str(json_body.get("MessageID") or ""),
            "body": str(json_body.get("TextBody") or strip_html(json_body.get("HtmlBody") or "")),
            "attachments": [
                {
                    "filename": a.get("Name", "attachment"),
                    "content_type": a.get("ContentType", "application/octet-stream"),
                    "size": int(a.get("ContentLength", 0) or 0),
                }
                for a in (json_body.get("Attachments") or [])
                if isinstance(a, dict)
            ],
        }
    elif isinstance(json_body, dict) and (json_body.get("raw_mime") or json_body.get("raw")):
        raw_field = json_body.get("raw_mime") or json_body.get("raw")
        mime_bytes = raw_field.encode("utf-8") if isinstance(raw_field, str) else b""
        parsed = parse_rfc822_bytes(mime_bytes)
        for k in ("from", "to", "subject", "date"):
            if not parsed.get(k) and json_body.get(k):
                parsed[k] = str(json_body.get(k))
    elif "message/rfc822" in (headers.get("content-type") or "").lower() or (
        json_body is None and raw_bytes
    ):
        parsed = parse_rfc822_bytes(raw_bytes)
    elif isinstance(json_body, dict):
        parsed = {
            "from": str(json_body.get("from") or ""),
            "to": str(json_body.get("to") or ""),
            "cc": str(json_body.get("cc") or ""),
            "subject": str(json_body.get("subject") or ""),
            "date": str(json_body.get("date") or ""),
            "message_id": str(json_body.get("message_id") or json_body.get("id") or ""),
            "body": str(
                json_body.get("text")
                or json_body.get("body")
                or strip_html(json_body.get("html") or "")
            ),
            "attachments": json_body.get("attachments") or [],
        }
    else:
        return {
            "accepted": False,
            "reject_reason": "Unsupported or empty email webhook payload",
            "http_status": 400,
            "events": [],
        }

    if matched_acc is None:
        matched_acc = _match_account_by_recipient(parsed.get("to", ""), accounts or [])

    source = (
        (matched_acc.get("account_id") if matched_acc else None)
        or channel
        or parsed.get("to")
        or "default"
    )
    msg_id = (parsed.get("message_id") or "").strip()
    if not msg_id:
        digest = hashlib.sha256(
            f"{parsed.get('from','')}|{parsed.get('to','')}|{parsed.get('subject','')}|{parsed.get('date','')}".encode(
                "utf-8"
            )
            + raw_bytes[:256]
        ).hexdigest()[:24]
        msg_id = f"sha256:{digest}"

    body_text = parsed.get("body") or ""
    snippet = body_text[:1000]
    summary = f"New email from {parsed.get('from') or '(unknown)'}: {parsed.get('subject') or '(no subject)'}"

    event = {
        "event_type": "mail.received",
        "source": source,
        "dedup_key": msg_id,
        "summary": summary,
        "occurred_at_ms": int((now_ts if now_ts is not None else time.time()) * 1000),
        "data": {
            "account": source,
            "provider": provider,
            "from": parsed.get("from", ""),
            "to": parsed.get("to", ""),
            "cc": parsed.get("cc", ""),
            "subject": parsed.get("subject", ""),
            "date": parsed.get("date", ""),
            "message_id": msg_id,
            "snippet": snippet,
            "attachments": parsed.get("attachments") or [],
            "has_attachments": bool(parsed.get("attachments")),
        },
    }
    return {
        "accepted": True,
        "http_status": 202,
        "http_body": {"ok": True, "source": source, "message_id": msg_id},
        "events": [event],
        "_full_message": {
            "id": msg_id,
            "account": source,
            "from": parsed.get("from", ""),
            "to": parsed.get("to", ""),
            "cc": parsed.get("cc", ""),
            "subject": parsed.get("subject", ""),
            "date": parsed.get("date", ""),
            "body": body_text[:65536],
            "attachments": parsed.get("attachments") or [],
            "received_at_ms": event["occurred_at_ms"],
        },
    }
