"""Fastmail OAuth uses JMAP rather than application passwords."""
import json
import urllib.request

from drivers.gmail_oauth import _NoRedirect
from webhook_parsers import strip_html

CORE = "urn:ietf:params:jmap:core"
MAIL = "urn:ietf:params:jmap:mail"


class FastmailDriver:
    def __init__(self, account):
        self.token = account.get("access_token")
        self.session = None

    def _request(self, url, payload=None):
        if not self.token or not url.startswith("https://api.fastmail.com/"):
            raise ValueError("Invalid Fastmail endpoint or missing access token")
        req = urllib.request.Request(url, json.dumps(payload).encode() if payload else None,
                                     {"Authorization": "Bearer " + self.token, "Content-Type": "application/json"})
        with urllib.request.build_opener(_NoRedirect).open(req, timeout=12) as resp:
            return json.loads(resp.read(10 * 1024 * 1024))

    def _call(self, method, **args):
        if self.session is None:
            self.session = self._request("https://api.fastmail.com/jmap/session")
        args["accountId"] = self.session["primaryAccounts"][MAIL]
        res = self._request(self.session["apiUrl"], {"using": [CORE, MAIL], "methodCalls": [[method, args, "a"]]})
        kind, data, _ = res["methodResponses"][0]
        if kind != method or data.get("notUpdated"):
            raise ValueError(f"Fastmail {method} failed: {data.get('type', 'message not updated')}")
        return data

    def list_folders(self):
        return self._call("Mailbox/get", properties=["id", "name", "role"])["list"]

    def _folder(self, name):
        folders = self.list_folders()
        for key in ("id", "role", "name"):
            for item in folders:
                if item.get(key) == name or (key != "id" and (item.get(key) or "").lower() == name.lower()):
                    return item["id"]
        raise ValueError(f"Fastmail folder not found: {name}")

    def _query(self, folder, limit, **filters):
        if folder.upper() != "ALL":
            filters["inMailbox"] = self._folder(folder)
        ids = self._call("Email/query", filter=filters, limit=max(1, min(int(limit), 50)),
                         sort=[{"property": "receivedAt", "isAscending": False}])["ids"]
        if not ids:
            return []
        return self._call("Email/get", ids=ids, properties=[
            "id", "from", "to", "subject", "receivedAt", "keywords", "preview"])["list"]

    def list_messages(self, folder="INBOX", limit=20, unread_only=False):
        return self._query(folder, limit, **({"notKeyword": "$seen"} if unread_only else {}))

    def search_messages(self, query, folder="INBOX", limit=20):
        return self._query(folder, limit, text=query)

    def get_message(self, message_id, folder="INBOX"):
        items = self._call("Email/get", ids=[message_id], fetchTextBodyValues=True,
                           fetchHTMLBodyValues=True, maxBodyValueBytes=262144,
                           properties=["id", "from", "to", "subject", "receivedAt", "attachments",
                                       "textBody", "htmlBody", "bodyValues"])["list"]
        if not items:
            raise ValueError("Fastmail message not found")
        msg = items[0]
        parts = msg.pop("textBody", []) or msg.get("htmlBody", [])
        values = msg.pop("bodyValues", {})
        msg["body"] = "\n".join(strip_html(values[p["partId"]]["value"]) if p["type"] == "text/html"
                                else values[p["partId"]]["value"] for p in parts)
        return msg

    def _update(self, message_id, patch):
        self._call("Email/set", update={message_id: patch})
        return {"updated": True, "id": message_id}

    def mark_read(self, message_id, folder="INBOX"):
        return self._update(message_id, {"keywords/$seen": True})

    def mark_unread(self, message_id, folder="INBOX"):
        return self._update(message_id, {"keywords/$seen": None})

    def flag_message(self, message_id, flagged=True, folder="INBOX"):
        return self._update(message_id, {"keywords/$flagged": True if flagged else None})
