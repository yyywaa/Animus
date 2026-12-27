"""Permission-gated MCP channels adapter for Animus.

Exposes `read`, `send`, `create_event`, and `handle_webhook`. Animus's
PluginManager registers only the tools whose permissions (`read`, `write`,
`webhook`) are enabled by the user in the Plugin Center.
"""
import base64
import datetime as dt
import email
import email.policy
import email.utils
import imaplib
import json
import os
import re
import smtplib
import ssl
import sys
import urllib.parse
import urllib.request
import uuid
import xml.etree.ElementTree as ET
from email.message import EmailMessage

LIMIT = 4 * 1024 * 1024


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def http(url, method="GET", data=None, headers=None):
    if urllib.parse.urlsplit(url).scheme != "https":
        raise ValueError("HTTPS required")
    req = urllib.request.Request(url, method=method, headers=headers or {}, data=data)
    with urllib.request.build_opener(NoRedirect).open(req, timeout=15) as response:
        body = response.read(LIMIT + 1)
        if len(body) > LIMIT:
            raise ValueError("Response too large")
        return body


def api(url, payload=None, token=None):
    headers = {"Content-Type": "application/json", "User-Agent": "Animus/0.2"}
    if token:
        headers["Authorization"] = token
    raw = http(
        url,
        "GET" if payload is None else "POST",
        None if payload is None else json.dumps(payload).encode(),
        headers,
    )
    result = json.loads(raw)
    if isinstance(result, dict) and (result.get("ok") is False or result.get("code", 0) != 0):
        raise ValueError("Provider rejected request")
    return result


def config_from_env():
    return {
        "provider": (os.environ.get("ANIMUS_CHANNEL_PROVIDER") or "google_gmail").strip(),
        "target": (os.environ.get("ANIMUS_CHANNEL_TARGET") or "").strip(),
        "token": (os.environ.get("ANIMUS_CHANNEL_BOT_TOKEN") or "").strip(),
        "app_id": (os.environ.get("ANIMUS_CHANNEL_APP_ID") or "").strip(),
        "app_secret": (os.environ.get("ANIMUS_CHANNEL_APP_SECRET") or "").strip(),
        "imap": (os.environ.get("ANIMUS_CHANNEL_MAIL_IMAP") or "").strip(),
        "smtp": (os.environ.get("ANIMUS_CHANNEL_MAIL_SMTP") or "").strip(),
        "user": (os.environ.get("ANIMUS_CHANNEL_USERNAME") or "").strip(),
        "password": (os.environ.get("ANIMUS_CHANNEL_PASSWORD") or "").strip(),
        "oauth_access_token": (os.environ.get("ANIMUS_OAUTH_ACCESS_TOKEN") or "").strip(),
    }


def _require_oauth_token(cfg):
    tok = cfg.get("oauth_access_token") or ""
    if not tok:
        raise ValueError("Not signed in with OAuth. Sign in from Plugin Center first.")
    return "Bearer " + tok


def google_gmail(cfg, text=None, target=None, subject="", limit=10):
    auth = _require_oauth_token(cfg)
    if text is not None:
        recipient = (target or cfg.get("target") or "").strip()
        if not recipient:
            raise ValueError("Recipient email `target` is required")
        msg = EmailMessage()
        msg["To"] = recipient
        msg["Subject"] = subject or "(no subject)"
        msg.set_content(text)
        raw = base64.urlsafe_b64encode(msg.as_bytes()).decode().rstrip("=")
        api("https://gmail.googleapis.com/gmail/v1/users/me/messages/send", {"raw": raw}, auth)
        return {"sent": True, "to": recipient}

    query_params = {"maxResults": str(max(1, min(int(limit or 10), 25)))}
    if target:
        query_params["q"] = f"from:{target}"
    url = "https://gmail.googleapis.com/gmail/v1/users/me/messages?" + urllib.parse.urlencode(query_params)
    listing = api(url, token=auth)
    out = []
    for item in listing.get("messages", [])[: int(query_params["maxResults"])]:
        mid = item.get("id")
        if not mid:
            continue
        detail = api(
            f"https://gmail.googleapis.com/gmail/v1/users/me/messages/{mid}?format=metadata"
            "&metadataHeaders=From&metadataHeaders=Subject&metadataHeaders=Date",
            token=auth,
        )
        hdrs = {
            h["name"].lower(): h["value"]
            for h in detail.get("payload", {}).get("headers", [])
            if "name" in h and "value" in h
        }
        out.append(
            {
                "id": mid,
                "from": hdrs.get("from", ""),
                "subject": hdrs.get("subject", ""),
                "date": hdrs.get("date", ""),
                "snippet": str(detail.get("snippet", ""))[:1000],
            }
        )
    return out


def google_calendar(cfg, summary=None, target=None, start=None, end=None):
    auth = _require_oauth_token(cfg)
    cal_id = urllib.parse.quote((target or cfg.get("target") or "primary").strip(), safe="")
    base = f"https://www.googleapis.com/calendar/v3/calendars/{cal_id}/events"
    if summary is not None:
        if not start or not end:
            raise ValueError("`start` and `end` ISO-8601 timestamps are required")
        created = api(
            base,
            {"summary": summary, "start": {"dateTime": start}, "end": {"dateTime": end}},
            auth,
        )
        return {"created": True, "id": created.get("id"), "summary": summary}

    now = dt.datetime.now(dt.timezone.utc)
    params = urllib.parse.urlencode(
        {
            "timeMin": now.isoformat().replace("+00:00", "Z"),
            "timeMax": (now + dt.timedelta(days=7)).isoformat().replace("+00:00", "Z"),
            "singleEvents": "true",
            "orderBy": "startTime",
            "maxResults": "20",
        }
    )
    rows = api(f"{base}?{params}", token=auth).get("items", [])
    return [
        {
            "id": r.get("id", ""),
            "summary": r.get("summary", ""),
            "start": r.get("start", {}),
            "end": r.get("end", {}),
        }
        for r in rows
    ]


def messages(cfg, text=None, target=None):
    kind = cfg["provider"]
    dest = (target or cfg.get("target") or "").strip()
    if not dest:
        raise ValueError("`target` is required")
    if kind == "telegram":
        base = "https://api.telegram.org/bot" + cfg["token"] + "/"
        if text is not None:
            api(base + "sendMessage", {"chat_id": dest, "text": text})
            return {"sent": True, "chat_id": dest}
        updates = api(base + "getUpdates?limit=100&timeout=0")["result"]
        return [
            {
                "message_id": str(m["message_id"]),
                "sender_id": str(m.get("sender_chat", {}).get("id") or m.get("from", {}).get("id", "")),
                "sender_name": m.get("sender_chat", {}).get("title") or m.get("from", {}).get("username") or m.get("from", {}).get("first_name"),
                "sent_at": dt.datetime.fromtimestamp(m["date"], dt.timezone.utc).isoformat(),
                "text": str(m["text"])[:4000],
            }
            for u in updates
            for m in [u.get("message", {})]
            if str(m.get("chat", {}).get("id")) == dest
            and m.get("text")
            and (m.get("sender_chat") or not m.get("from", {}).get("is_bot"))
        ][-20:]
    if kind == "discord":
        if not dest.isdecimal():
            raise ValueError("Invalid Discord channel ID")
        url = "https://discord.com/api/v10/channels/" + dest + "/messages"
        auth = "Bot " + cfg["token"]
        if text is not None:
            if len(text) > 2000:
                raise ValueError("Discord message too long")
            api(url, {"content": text, "allowed_mentions": {"parse": []}}, auth)
            return {"sent": True, "channel_id": dest}
        recent = api(url + "?limit=20", token=auth)
        return [
            {
                "message_id": m["id"],
                "sender_id": m["author"]["id"],
                "sender_name": m["author"].get("global_name") or m["author"].get("username"),
                "sent_at": m["timestamp"],
                "text": m["content"][:4000],
            }
            for m in reversed(recent)
            if m.get("content") and not m.get("author", {}).get("bot")
        ]
    if kind == "feishu":
        base = "https://open.feishu.cn/open-apis/"
        token = api(
            base + "auth/v3/tenant_access_token/internal",
            {"app_id": cfg["app_id"], "app_secret": cfg["app_secret"]},
        )
        auth = "Bearer " + token["tenant_access_token"]
        url = base + "im/v1/messages"
        if text is not None:
            api(
                url + "?receive_id_type=chat_id",
                {"receive_id": dest, "msg_type": "text", "content": json.dumps({"text": text})},
                auth,
            )
            return {"sent": True, "chat_id": dest}
        query = urllib.parse.urlencode(
            {
                "container_id_type": "chat",
                "container_id": dest,
                "sort_type": "ByCreateTimeDesc",
                "page_size": 20,
            }
        )
        rows = api(url + "?" + query, token=auth)["data"].get("items", [])
        return [
            {
                "message_id": m["message_id"],
                "sender_id": m["sender"]["id"],
                "sent_at": dt.datetime.fromtimestamp(int(m["create_time"]) / 1000, dt.timezone.utc).isoformat(),
                "text": json.loads(m["body"]["content"]).get("text", "")[:4000],
            }
            for m in reversed(rows)
            if m.get("msg_type") == "text" and not m.get("deleted")
        ]
    raise ValueError(f"Unsupported provider: {kind}")


def mail(cfg, text=None, target=None, subject=""):
    dest = (target or cfg.get("target") or "").strip()
    if not re.fullmatch(r"[^<>,\s;@]+@[^<>,\s;@]+", dest):
        raise ValueError("A single valid mailbox address is required")
    tls = ssl.create_default_context()
    user = cfg["user"]
    if text is not None:
        msg = EmailMessage()
        msg["From"], msg["To"], msg["Subject"] = user, dest, subject
        msg.set_content(text)
        with smtplib.SMTP_SSL(cfg["smtp"], 465, context=tls, timeout=12) as smtp:
            smtp.login(user, cfg["password"])
            smtp.send_message(msg, from_addr=user, to_addrs=[dest])
        return {"sent": True, "to": dest}
    result = []
    with imaplib.IMAP4_SSL(cfg["imap"], 993, ssl_context=tls, timeout=12) as inbox:
        inbox.login(user, cfg["password"])
        inbox.select("INBOX", readonly=True)
        status, hits = inbox.search(None, "FROM", dest)
        if status != "OK":
            raise ValueError("IMAP search failed")
        for number in hits[0].split()[-10:]:
            status, rows = inbox.fetch(number, "(BODY.PEEK[]<0.131072>)")
            if status != "OK" or not rows or not isinstance(rows[0], tuple):
                continue
            msg = email.message_from_bytes(rows[0][1], policy=email.policy.default)
            if email.utils.parseaddr(str(msg.get("From", "")))[1].lower() != dest.lower():
                continue
            part = msg.get_body(preferencelist=("plain",))
            if part is not None:
                result.append({
                    "id": str(msg.get("Message-ID", "")),
                    "from": str(msg.get("From", "")),
                    "date": str(msg.get("Date", "")),
                    "subject": str(msg.get("Subject", "")),
                    "text": part.get_content()[:4000],
                })
    return result


def stamp(value):
    return value.astimezone(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def caldav(cfg, text=None, target=None, start=None, end=None):
    url = (target or cfg.get("target") or "").rstrip("/") + "/"
    secret = base64.b64encode((cfg["user"] + ":" + cfg["password"]).encode()).decode()
    headers = {"Authorization": "Basic " + secret}
    now = dt.datetime.now(dt.timezone.utc)
    if text is not None:
        begin, finish = [
            dt.datetime.fromisoformat(x.replace("Z", "+00:00")) for x in [start, end]
        ]
        if not begin.tzinfo or not finish.tzinfo or finish <= begin:
            raise ValueError("Expected increasing times with time zones")
        uid = str(uuid.uuid4())
        summary = text.replace("\\", "\\\\").replace(",", "\\,").replace(";", "\\;")
        summary = summary.replace("\r", "").replace("\n", "\\n")
        lines = [
            "BEGIN:VCALENDAR",
            "VERSION:2.0",
            "PRODID:-//Animus//Calendar//EN",
            "BEGIN:VEVENT",
            "UID:" + uid,
            "DTSTAMP:" + stamp(now),
            "DTSTART:" + stamp(begin),
            "DTEND:" + stamp(finish),
            "SUMMARY:" + summary,
            "END:VEVENT",
            "END:VCALENDAR",
            "",
        ]
        headers.update({"Content-Type": "text/calendar; charset=utf-8", "If-None-Match": "*"})
        http(url + uid + ".ics", "PUT", "\r\n".join(lines).encode(), headers)
        return {"created": True, "uid": uid}
    headers.update({"Content-Type": "application/xml", "Depth": "1"})
    query = (
        f'<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">'
        f"<d:prop><c:calendar-data/></d:prop><c:filter><c:comp-filter name=\"VCALENDAR\">"
        f'<c:comp-filter name="VEVENT"><c:time-range start="{stamp(now)}" '
        f'end="{stamp(now + dt.timedelta(days=7))}"/>'
        f"</c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"
    )
    data = http(url, "REPORT", query.encode(), headers)
    if b"<!DOCTYPE" in data.upper():
        raise ValueError("Unexpected XML")
    items = ET.fromstring(data).iter("{urn:ietf:params:xml:ns:caldav}calendar-data")
    return [
        "\n".join(
            line
            for line in (row.text or "").splitlines()
            if line.startswith(("SUMMARY:", "DTSTART", "DTEND"))
        )[:4000]
        for row in list(items)[:20]
    ]


def handle(cfg, method, args):
    args = args or {}
    provider = cfg["provider"]
    target = args.get("target") or cfg.get("target")

    if method == "handle_webhook":
        return {
            "accepted": True,
            "provider": provider,
            "event_type": args.get("type") or args.get("event") or "webhook",
            "payload": args,
        }

    if method == "read":
        if provider == "google_gmail":
            return google_gmail(cfg, target=args.get("target"), limit=args.get("limit", 10))
        if provider == "google_calendar":
            return google_calendar(cfg, target=target)
        if provider == "mail":
            return mail(cfg, target=target)
        if provider == "caldav":
            return caldav(cfg, target=target)
        return messages(cfg, target=target)

    if method == "send":
        text = str(args.get("text") or "").strip()
        if not text or len(text) > 4000:
            raise ValueError("`text` must be 1..4000 characters")
        if provider == "google_gmail":
            return google_gmail(cfg, text=text, target=target, subject=args.get("subject", ""))
        if provider == "mail":
            return mail(cfg, text=text, target=target, subject=args.get("subject", ""))
        return messages(cfg, text=text, target=target)

    if method == "create_event":
        summary = str(args.get("summary") or args.get("text") or "").strip()
        if not summary:
            raise ValueError("`summary` is required")
        if provider == "google_calendar":
            return google_calendar(
                cfg, summary=summary, target=target, start=args.get("start"), end=args.get("end")
            )
        if provider == "caldav":
            return caldav(
                cfg, text=summary, target=target, start=args.get("start"), end=args.get("end")
            )
        raise ValueError(f"Provider `{provider}` does not support calendar events")

    raise ValueError(f"Unknown method: {method}")


TOOLS = [
    {
        "name": "read",
        "description": "Read recent messages, emails, or upcoming 7-day calendar events from the configured channel provider.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "target": {"type": "string", "description": "Optional target override (chat ID, sender email, or calendar ID)."},
                "limit": {"type": "integer", "description": "Maximum number of items to return."},
            },
        },
    },
    {
        "name": "send",
        "description": "Send a message or email through the configured channel provider.",
        "inputSchema": {
            "type": "object",
            "required": ["text"],
            "properties": {
                "target": {"type": "string", "description": "Recipient email or chat/channel ID (defaults to configured target)."},
                "subject": {"type": "string", "description": "Email subject (for Gmail or SMTP mail)."},
                "text": {"type": "string", "description": "Plain-text message body."},
            },
        },
    },
    {
        "name": "create_event",
        "description": "Create a calendar event on Google Calendar or CalDAV.",
        "inputSchema": {
            "type": "object",
            "required": ["summary", "start", "end"],
            "properties": {
                "target": {"type": "string", "description": "Calendar ID or CalDAV URL (defaults to configured target)."},
                "summary": {"type": "string", "description": "Event title/summary."},
                "start": {"type": "string", "description": "ISO-8601 start timestamp with timezone."},
                "end": {"type": "string", "description": "ISO-8601 end timestamp with timezone."},
            },
        },
    },
    {
        "name": "handle_webhook",
        "description": "Process an inbound webhook payload delivered to POST /api/v1/plugins/channels/webhook.",
        "inputSchema": {"type": "object"},
    },
]


def main():
    cfg = config_from_env()
    for line in sys.stdin:
        req = json.loads(line)
        if "id" not in req:
            continue
        try:
            if req["method"] == "initialize":
                result = {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "channels", "version": "0.2.0"},
                }
            elif req["method"] == "tools/list":
                result = {"tools": TOOLS}
            elif req["method"] == "tools/call":
                params = req["params"]
                data = handle(cfg, params["name"], params.get("arguments", {}))
                result = {"content": [{"type": "text", "text": json.dumps(data, ensure_ascii=False)}]}
            else:
                raise ValueError("Unsupported request")
        except Exception as exc:
            result = {"isError": True, "content": [{"type": "text", "text": str(exc)}]}
        print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": result}), flush=True)


if __name__ == "__main__":
    main()
