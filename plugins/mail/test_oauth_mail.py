import io
import json
import tempfile
import unittest
from email.message import Message
from pathlib import Path
from unittest.mock import patch

from drivers.fastmail import FastmailDriver
from drivers.qq_mcp import QQMailDriver
from router import MailRouter
from server import dispatch_tool


class OAuthMailTests(unittest.TestCase):
    def test_qq_uses_selected_token_session_and_discovered_schema(self):
        def respond(req, timeout):
            rpc = json.loads(req.data)
            self.assertEqual(req.get_header("Authorization"), "Bearer qq-test")
            if rpc["method"] != "initialize":
                self.assertEqual(req.get_header("Mcp-session-id"), "session")
            if rpc["method"] == "initialize":
                result = {"protocolVersion": "2025-06-18"}
            elif rpc["method"] == "notifications/initialized":
                result = {}
            elif rpc["method"] == "tools/list":
                result = {"tools": [{"name": "SearchMessages", "inputSchema": {
                    "properties": {"keyword": {}, "pageSize": {}, "folder": {"enum": ["INBOX"]}}
                }}]}
            else:
                self.assertEqual(rpc["params"], {"name": "SearchMessages", "arguments": {
                    "keyword": "updates", "folder": "INBOX", "pageSize": 3}})
                result = {"structuredContent": [{"id": "mail-1"}]}
            data = json.dumps({"jsonrpc": "2.0", "id": rpc.get("id"), "result": result})
            sse = rpc["method"] == "tools/call"
            response = io.BytesIO((f"data: {data}\n\n" if sse else data).encode())
            response.headers = Message()
            response.headers["Content-Type"] = "text/event-stream" if sse else "application/json"
            response.headers["Mcp-Session-Id"] = "session"
            return response

        with tempfile.TemporaryDirectory() as root, patch("urllib.request.build_opener") as opener:
            opener.return_value.open.side_effect = respond
            snap = Path(root) / "accounts.json"
            snap.write_text(json.dumps({"accounts": [
                {"account_id": "personal", "profile_id": "gmail_oauth", "access_token": "gmail-test"},
                {"account_id": "qq", "profile_id": "qq_oauth", "access_token": "qq-test"}
            ]}))
            router = MailRouter(accounts_file=snap)
            output = dispatch_tool(router, "search_messages", {"account": "qq", "query": "updates", "limit": 3})
            self.assertEqual(output, {"account": "qq", "messages": [{"id": "mail-1"}]})
            with self.assertRaisesRegex(ValueError, "unavailable"):
                dispatch_tool(router, "delete_message", {"account": "qq", "message_id": "mail-1"})
            self.assertEqual(opener.return_value.open.call_count, 4)

    def test_qq_does_not_drop_recipients_or_force_confirmation(self):
        driver = QQMailDriver({"access_token": "fake"}, ".")
        driver.tools = {"SendMessage": {"properties": {"to": {}, "subject": {}, "body": {}},
                                        "required": ["confirm"]}}
        with patch.object(driver, "_rpc") as rpc:
            with self.assertRaisesRegex(ValueError, "bcc"):
                driver.send_email("a@example.com", "subject", "text", bcc="b@example.com")
            with self.assertRaisesRegex(ValueError, "confirm"):
                driver.send_email("a@example.com", "subject", "text")
            rpc.assert_not_called()

    def test_fastmail_uses_primary_account_and_filters_unread(self):
        driver = FastmailDriver({"access_token": "fastmail-test"})
        with patch.object(driver, "_request", side_effect=[
            {"primaryAccounts": {"urn:ietf:params:jmap:mail": "me"}, "apiUrl": "https://api.fastmail.com/jmap/api/"},
            {"methodResponses": [["Mailbox/get", {"list": [{"id": "box", "role": "inbox"}]}, "a"]]},
            {"methodResponses": [["Email/query", {"ids": []}, "a"]]},
        ]) as request:
            self.assertEqual(driver.list_messages(unread_only=True), [])
            query = request.call_args.args[1]["methodCalls"][0][1]
            self.assertEqual(query["accountId"], "me")
            self.assertEqual(query["filter"], {"inMailbox": "box", "notKeyword": "$seen"})
