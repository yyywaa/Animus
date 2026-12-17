"""Tencent QQ Mail over Streamable HTTP. Expose only mapped Animus operations."""
import base64
import json
import urllib.request

from router import safe_attachment_path

URL = "https://api.mail.qq.com/mcp"
LIMIT = 16 * 1024 * 1024


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def _result(message):
    if message.get("error"):
        raise ValueError("QQ Mail MCP: " + str(message["error"].get("message", "RPC error")))
    return message["result"]


def _response(response, request_id):
    if response.headers.get_content_type() != "text/event-stream":
        raw = response.read(LIMIT + 1)
        if len(raw) > LIMIT:
            raise ValueError("QQ Mail response too large")
        message = json.loads(raw)
        if message.get("id") == request_id:
            return _result(message)
    else:
        data, remaining = [], LIMIT
        while remaining > 0:
            line = response.readline(remaining)
            if not line:
                break
            remaining -= len(line)
            if line.startswith(b"data:"):
                data.append(line[5:].strip())
            elif not line.strip() and data:
                message = json.loads(b"\n".join(data))
                data.clear()
                if message.get("id") == request_id:
                    return _result(message)
    raise ValueError("QQ Mail MCP response missing matching request ID")


class QQMailDriver:
    def __init__(self, account, download_dir):
        token = account.get("access_token")
        if not token:
            raise ValueError("Reconnect QQ Mail in Services & accounts.")
        self.headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json",
                        "Accept": "application/json, text/event-stream"}
        self.download_dir = download_dir
        self.tools = None
        self.seq = 0

    def _rpc(self, method, params):
        self.seq += 1
        msg = {"jsonrpc": "2.0", "method": method, "params": params}
        if method != "notifications/initialized":
            msg["id"] = self.seq
        req = urllib.request.Request(URL, json.dumps(msg).encode(), self.headers)
        with urllib.request.build_opener(_NoRedirect).open(req, timeout=12) as resp:
            if method == "initialize" and resp.headers.get("Mcp-Session-Id"):
                self.headers["Mcp-Session-Id"] = resp.headers["Mcp-Session-Id"]
            if "id" in msg:
                return _response(resp, self.seq)

    def _call(self, name, **values):
        if self.tools is None:
            init = self._rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                            "clientInfo": {"name": "Animus", "version": "0.1.0"}})
            self.headers["MCP-Protocol-Version"] = init["protocolVersion"]
            self._rpc("notifications/initialized", {})
            self.tools = {t["name"]: t["inputSchema"] for t in self._rpc("tools/list", {})["tools"]}
        if name not in self.tools:
            raise ValueError(f"QQ Mail does not expose {name} for this account")
        schema = self.tools[name]
        props = schema.get("properties", {})
        keys = {key.replace("_", "").lower(): key for key in props}
        aliases = {"message_id": ["mailid", "id"], "query": ["keyword", "keywords", "text", "q"],
                   "limit": ["pagesize", "count", "maxresults"], "folder": ["foldername", "mailbox"],
                   "body": ["content", "text"], "attachment_id": ["attachid"]}
        args = {}
        for key, value in values.items():
            if value is None:
                continue
            candidates = [key.replace("_", "")] + aliases.get(key, [])
            actual = next((keys[k] for k in candidates if k in keys), None)
            if not actual:
                if key == "limit" or (key == "folder" and value == "inbox"):
                    continue
                raise ValueError(f"QQ Mail {name} cannot represent {key}")
            prop = props[actual]
            if key in ("to", "cc", "bcc") and prop.get("type") == "array" and isinstance(value, str):
                value = [addr.strip() for addr in value.split(",") if addr.strip()]
            if key == "folder":
                value = next((f for f in prop.get("enum", []) if str(f).lower() == value), value)
            args[actual] = value
        missing = set(schema.get("required", [])) - args.keys()
        if missing:
            raise ValueError(f"QQ Mail {name} requires {sorted(missing)}")
        result = self._rpc("tools/call", {"name": name, "arguments": args})
        text = "\n".join(item.get("text", "") for item in result.get("content", []))
        if result.get("isError"):
            raise ValueError("QQ Mail: " + text[:500])
        if "structuredContent" in result:
            return result["structuredContent"]
        try:
            return json.loads(text)
        except ValueError:
            return {"text": text}

    def list_folders(self):
        return [{"id": f, "name": f} for f in ("inbox", "sent", "trash", "spam")]

    def list_messages(self, folder="INBOX", limit=20, unread_only=False):
        return self._call("ListMessages", folder=folder.lower(), limit=limit, unread_only=unread_only or None)

    def get_message(self, message_id, folder="INBOX"):
        return self._call("GetMessage", message_id=message_id)

    def search_messages(self, query, folder="INBOX", limit=20):
        return self._call("SearchMessages", query=query, folder=folder.lower(), limit=limit)

    def send_email(self, to, subject, body, cc=None, bcc=None):
        return {"result": self._call("SendMessage", to=to, subject=subject, body=body, cc=cc, bcc=bcc)}

    def reply_email(self, message_id, body, folder="INBOX", reply_all=False):
        return {"result": self._call("ReplyMessage", message_id=message_id, body=body, reply_all=reply_all or None)}

    def download_attachment(self, message_id, filename, folder="INBOX"):
        path = safe_attachment_path(self.download_dir, filename)
        result = self._call("ListAttachments", message_id=message_id)
        items = result if isinstance(result, list) else result.get("attachments", [])
        matches = [a for a in items if (a.get("filename") or a.get("fileName") or a.get("name")) == filename]
        if len(matches) != 1:
            raise ValueError("QQ Mail attachment missing or ambiguous")
        item = matches[0]
        aid = item.get("attachmentId") or item.get("attachment_id") or item.get("id")
        if not aid:
            raise ValueError("Missing QQ Mail attachment ID")
        data = self._call("DownloadAttachment", message_id=message_id, attachment_id=aid)
        raw = data.get("base64") or data.get("contentBase64") or data.get("data")
        if not isinstance(raw, str):
            raise ValueError("Missing QQ Mail attachment data")
        content = base64.b64decode(raw, validate=True)
        with path.open("xb") as output:
            output.write(content)
        return {"path": str(path), "size": len(content)}
