"""Local stdio adapters. Destination and credentials are never supplied by the model."""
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
    with urllib.request.build_opener(NoRedirect).open(req, timeout=12) as response:
        body = response.read(LIMIT + 1)
        if len(body) > LIMIT:
            raise ValueError("Response too large")
        return body


def api(url, payload=None, token=None):
    headers = {"Content-Type": "application/json", "User-Agent": "Animus/0.1"}
    if token:
        headers["Authorization"] = token
    raw = http(url, "GET" if payload is None else "POST",
               None if payload is None else json.dumps(payload).encode(), headers)
    result = json.loads(raw)
    if isinstance(result, dict) and (result.get("ok") is False or result.get("code", 0) != 0):
        raise ValueError("Provider rejected request")
    return result


def messages(profile, text=None):
    kind, target = profile["kind"], profile["target"]
    if kind == "telegram":
        base = "https://api.telegram.org/bot" + profile["token"] + "/"
        if text is not None:
            api(base + "sendMessage", {"chat_id": target, "text": text})
            return True
        updates = api(base + "getUpdates?limit=100&timeout=0")["result"]
        return [str(m["text"])[:4000] for u in updates for m in [u.get("message", {})]
                if str(m.get("chat", {}).get("id")) == target and m.get("text")
                and not m.get("from", {}).get("is_bot")][-20:]
    if kind == "discord":
        if not target.isdecimal():
            raise ValueError("Invalid Discord channel")
        url = "https://discord.com/api/v10/channels/" + target + "/messages"
        auth = "Bot " + profile["token"]
        if text is not None:
            if len(text) > 2000:
                raise ValueError("Discord message too long")
            api(url, {"content": text, "allowed_mentions": {"parse": []}}, auth)
            return True
        recent = api(url + "?limit=20", token=auth)
        return [m["content"][:4000] for m in reversed(recent) if m.get("content")
                and not m.get("author", {}).get("bot")]
    if kind == "feishu":
        base = "https://open.feishu.cn/open-apis/"
        token = api(base + "auth/v3/tenant_access_token/internal",
                    {"app_id": profile["app_id"], "app_secret": profile["app_secret"]})
        auth = "Bearer " + token["tenant_access_token"]
        url = base + "im/v1/messages"
        if text is not None:
            api(url + "?receive_id_type=chat_id", {
                "receive_id": target, "msg_type": "text", "content": json.dumps({"text": text})
            }, auth)
            return True
        query = urllib.parse.urlencode({"container_id_type": "chat", "container_id": target,
                                        "sort_type": "ByCreateTimeDesc", "page_size": 20})
        rows = api(url + "?" + query, token=auth)["data"].get("items", [])
        return [json.loads(m["body"]["content"]).get("text", "")[:4000] for m in reversed(rows)
                if m.get("msg_type") == "text" and not m.get("deleted")]
    raise ValueError("Unsupported channel")


def mail(profile, text=None, subject=""):
    target = profile["target"]
    if not re.fullmatch(r"[^<>,\s;@]+@[^<>,\s;@]+", target):
        raise ValueError("A single mailbox is required")
    tls = ssl.create_default_context()
    user = profile["user"]
    if text is not None:
        msg = EmailMessage()
        msg["From"], msg["To"], msg["Subject"] = user, target, subject
        msg.set_content(text)
        with smtplib.SMTP_SSL(profile["smtp"], 465, context=tls, timeout=12) as smtp:
            smtp.login(user, profile["password"])
            smtp.send_message(msg, from_addr=user, to_addrs=[target])
        return True
    result = []
    with imaplib.IMAP4_SSL(profile["imap"], 993, ssl_context=tls, timeout=12) as inbox:
        inbox.login(user, profile["password"])
        inbox.select("INBOX", readonly=True)
        status, hits = inbox.search(None, "FROM", target)
        if status != "OK":
            raise ValueError("IMAP search failed")
        for number in hits[0].split()[-10:]:
            status, rows = inbox.fetch(number, "(BODY.PEEK[]<0.131072>)")
            if status != "OK" or not rows or not isinstance(rows[0], tuple):
                continue
            msg = email.message_from_bytes(rows[0][1], policy=email.policy.default)
            if email.utils.parseaddr(str(msg.get("From", "")))[1].lower() != target.lower():
                continue
            part = msg.get_body(preferencelist=("plain",))
            if part is not None:
                result.append((str(msg.get("Subject", "")) + "\n" + part.get_content())[:4000])
    return result


def stamp(value):
    return value.astimezone(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def calendar(profile, text=None, start=None, end=None):
    url = profile["target"].rstrip("/") + "/"
    secret = base64.b64encode((profile["user"] + ":" + profile["password"]).encode()).decode()
    headers = {"Authorization": "Basic " + secret}
    now = dt.datetime.now(dt.timezone.utc)
    if text is not None:
        begin, finish = [dt.datetime.fromisoformat(x.replace("Z", "+00:00")) for x in [start, end]]
        if not begin.tzinfo or not finish.tzinfo or finish <= begin:
            raise ValueError("Expected increasing times with time zones")
        uid = str(uuid.uuid4())
        summary = text.replace("\\", "\\\\").replace(",", "\\,").replace(";", "\\;")
        summary = summary.replace("\r", "").replace("\n", "\\n")
        lines = ["BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//Animus//Calendar//EN", "BEGIN:VEVENT",
                 "UID:" + uid, "DTSTAMP:" + stamp(now), "DTSTART:" + stamp(begin),
                 "DTEND:" + stamp(finish), "SUMMARY:" + summary, "END:VEVENT", "END:VCALENDAR", ""]
        headers.update({"Content-Type": "text/calendar; charset=utf-8", "If-None-Match": "*"})
        http(url + uid + ".ics", "PUT", "\r\n".join(lines).encode(), headers)
        return True
    headers.update({"Content-Type": "application/xml", "Depth": "1"})
    query = f"""<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
      <d:prop><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR">
      <c:comp-filter name="VEVENT"><c:time-range start="{stamp(now)}" end="{stamp(now + dt.timedelta(days=7))}"/>
      </c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"""
    data = http(url, "REPORT", query.encode(), headers)
    if b"<!DOCTYPE" in data.upper():
        raise ValueError("Unexpected XML")
    items = ET.fromstring(data).iter("{urn:ietf:params:xml:ns:caldav}calendar-data")
    return ["\n".join(line for line in (row.text or "").splitlines()
                      if line.startswith(("SUMMARY:", "DTSTART", "DTEND")))[:4000]
            for row in list(items)[:20]]


def handle(profiles, method, args):
    if method == "profiles":
        return [{"name": name, "kind": p["kind"], "target": p["target"]} for name, p in profiles.items()]
    if method not in ("read", "send"):
        raise ValueError("Unknown action")
    p = profiles[args["name"]]
    text = None
    if method == "send":
        text = args["text"].strip()
        if not text or len(text) > 4000 or args.get("target") != p["target"]:
            raise ValueError("Invalid message or changed destination")
    if p["kind"] == "mail":
        return mail(p, text, args.get("subject", ""))
    if p["kind"] == "calendar":
        return calendar(p, text, args.get("start"), args.get("end"))
    return messages(p, text)


def main():
    profiles = json.loads(os.environ.get("ANIMUS_CHANNELS") or "{}")
    for line in sys.stdin:
        req = json.loads(line)
        if "id" not in req:
            continue
        try:
            if req["method"] == "initialize":
                result = {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
                          "serverInfo": {"name": "channels", "version": "0.1.0"}}
            elif req["method"] == "tools/list":
                result = {"tools": [{"name": name, "description": "Desktop channels only",
                                     "inputSchema": {"type": "object"}}
                                    for name in ["profiles", "read", "send"]]}
            elif req["method"] == "tools/call":
                params = req["params"]
                data = handle(profiles, params["name"], params.get("arguments", {}))
                result = {"content": [{"type": "text", "text": json.dumps(data, ensure_ascii=False)}]}
            else:
                raise ValueError("Unsupported request")
        except Exception:
            result = {"isError": True, "content": [{"type": "text", "text":
                "Channel request failed. Verify account, destination and permissions before retrying."}]}
        print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": result}), flush=True)


if __name__ == "__main__":
    main()
