"""Comprehensive unit and MCP stdio integration tests for plugins/mail."""
import base64
import hashlib
import hmac
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from email.message import EmailMessage
from pathlib import Path
from unittest import mock

PLUGIN_DIR = Path(__file__).resolve().parent
if str(PLUGIN_DIR) not in sys.path:
    sys.path.insert(0, str(PLUGIN_DIR))

from drivers.gmail_oauth import GmailOAuthDriver
from drivers.imap_smtp import ImapSmtpDriver
from drivers.outlook_oauth import OutlookOAuthDriver
from drivers.webhook_only import WebhookOnlyDriver
from router import MailRouter, resolve_imap_settings, safe_attachment_path
from webhook_parsers import parse_and_verify_webhook


class TestWebhookParsers(unittest.TestCase):
    def setUp(self):
        self.accounts = [
            {
                "account_id": "lab",
                "profile_id": "webhook_only",
                "is_default": True,
                "metadata": {"email": "lab@cloudrayyy.dev"},
                "secrets": {
                    "email": "lab@cloudrayyy.dev",
                    "provider": "auto",
                    "signing_secret": "acct-secret-123",
                },
            },
            {
                "account_id": "qq",
                "profile_id": "imap_smtp",
                "is_default": False,
                "metadata": {"email": "me@qq.com"},
                "secrets": {"email": "me@qq.com", "password": "pw"},
            },
        ]

    def test_fail_closed_when_no_secret_configured(self):
        res = parse_and_verify_webhook(
            {
                "channel": "qq",
                "is_test": False,
                "headers": {},
                "json_body": {"from": "a@b.com", "subject": "hi"},
            },
            self.accounts,
            global_secret="",
        )
        self.assertFalse(res["accepted"])
        self.assertEqual(res["http_status"], 401)

    def test_channel_falls_back_to_global_secret(self):
        res = parse_and_verify_webhook(
            {
                "channel": "qq",
                "is_test": False,
                "headers": {"x-animus-webhook-secret": "global-sec"},
                "json_body": {
                    "from": "boss@lab.edu",
                    "to": "me@qq.com",
                    "subject": "Meeting",
                    "text": "See you at 3pm",
                    "message_id": "<m1@lab.edu>",
                },
            },
            self.accounts,
            global_secret="global-sec",
        )
        self.assertTrue(res["accepted"])
        self.assertEqual(res["events"][0]["source"], "qq")
        self.assertEqual(res["events"][0]["dedup_key"], "<m1@lab.edu>")

    def test_svix_resend_verification_and_replay_window(self):
        raw_obj = {
            "type": "email.received",
            "data": {
                "from": "alice@lab.edu",
                "to": ["lab@cloudrayyy.dev"],
                "subject": "DFT results",
                "text": "Barrier is 14.2 kcal/mol",
                "email_id": "re_001",
            },
        }
        raw_bytes = json.dumps(raw_obj).encode("utf-8")
        now = 1765800000
        svix_id = "msg_123"
        svix_ts = str(now)
        key = b"my-svix-key"
        secret = "whsec_" + base64.b64encode(key).decode("ascii")
        sig = base64.b64encode(
            hmac.new(key, f"{svix_id}.{svix_ts}.".encode("utf-8") + raw_bytes, hashlib.sha256).digest()
        ).decode("ascii")

        accounts = [
            {
                "account_id": "lab",
                "profile_id": "webhook_only",
                "secrets": {"email": "lab@cloudrayyy.dev", "signing_secret": secret},
            }
        ]
        ok_res = parse_and_verify_webhook(
            {
                "channel": "lab",
                "is_test": False,
                "headers": {
                    "svix-id": svix_id,
                    "svix-timestamp": svix_ts,
                    "svix-signature": f"v1,{sig}",
                },
                "raw_body_base64": base64.b64encode(raw_bytes).decode("ascii"),
                "json_body": raw_obj,
            },
            accounts,
            now_ts=now,
        )
        self.assertTrue(ok_res["accepted"])
        self.assertEqual(ok_res["events"][0]["event_type"], "mail.received")
        self.assertEqual(ok_res["events"][0]["dedup_key"], "re_001")

        # Expired timestamp (> 5 min) must fail
        expired = parse_and_verify_webhook(
            {
                "channel": "lab",
                "is_test": False,
                "headers": {
                    "svix-id": svix_id,
                    "svix-timestamp": svix_ts,
                    "svix-signature": f"v1,{sig}",
                },
                "raw_body_base64": base64.b64encode(raw_bytes).decode("ascii"),
                "json_body": raw_obj,
            },
            accounts,
            now_ts=now + 600,
        )
        self.assertFalse(expired["accepted"])

    def test_mailgun_signature_verification(self):
        ts = "1765800000"
        tok = "randtoken"
        sig = hmac.new(b"acct-secret-123", f"{ts}{tok}".encode("utf-8"), hashlib.sha256).hexdigest()
        body = {
            "signature": {"timestamp": ts, "token": tok, "signature": sig},
            "event-data": {
                "sender": "reviewer@acs.org",
                "recipient": "lab@cloudrayyy.dev",
                "message": {"headers": {"subject": "JCIM Decision", "message-id": "<mg1@acs.org>"}},
                "body-plain": "Accepted!",
            },
        }
        res = parse_and_verify_webhook(
            {"channel": "lab", "is_test": False, "headers": {}, "json_body": body},
            self.accounts,
        )
        self.assertTrue(res["accepted"])
        self.assertEqual(res["events"][0]["data"]["subject"], "JCIM Decision")

    def test_non_utf8_gbk_rfc822_mime_with_attachment(self):
        msg = EmailMessage()
        msg["From"] = "advisor@school.edu.cn"
        msg["To"] = "lab@cloudrayyy.dev"
        msg["Subject"] = "计算结果通知"
        msg["Message-ID"] = "<gbk-1@school.edu.cn>"
        msg.set_content("请查收最新计算数据。", charset="gb18030")
        msg.add_attachment(b"col1,col2\n1,2\n", maintype="text", subtype="csv", filename="data.csv")
        raw_bytes = msg.as_bytes()
        hub_sig = "sha256=" + hmac.new(b"acct-secret-123", raw_bytes, hashlib.sha256).hexdigest()

        res = parse_and_verify_webhook(
            {
                "channel": "lab",
                "is_test": False,
                "headers": {
                    "content-type": "message/rfc822",
                    "x-hub-signature-256": hub_sig,
                },
                "raw_body_base64": base64.b64encode(raw_bytes).decode("ascii"),
            },
            self.accounts,
        )
        self.assertTrue(res["accepted"])
        ev = res["events"][0]
        self.assertEqual(ev["dedup_key"], "<gbk-1@school.edu.cn>")
        self.assertIn("计算数据", ev["data"]["snippet"])
        self.assertTrue(ev["data"]["has_attachments"])
        self.assertEqual(ev["data"]["attachments"][0]["filename"], "data.csv")

    def test_is_test_skips_auth_only_without_signature_headers(self):
        ok_test = parse_and_verify_webhook(
            {
                "channel": "lab",
                "is_test": True,
                "headers": {},
                "json_body": {"from": "test@example.com", "subject": "Dry run"},
            },
            self.accounts,
        )
        self.assertTrue(ok_test["accepted"])

        bad_sig_test = parse_and_verify_webhook(
            {
                "channel": "lab",
                "is_test": True,
                "headers": {"x-animus-webhook-secret": "wrong"},
                "json_body": {"from": "test@example.com", "subject": "Bad sig"},
            },
            self.accounts,
        )
        self.assertFalse(bad_sig_test["accepted"])


class TestRouterAndDrivers(unittest.TestCase):
    def test_safe_attachment_path_blocks_traversal(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = safe_attachment_path(tmp, "report.pdf")
            self.assertEqual(p.name, "report.pdf")
            with self.assertRaises(ValueError):
                safe_attachment_path(tmp, "../../etc/passwd")
            with self.assertRaises(ValueError):
                safe_attachment_path(tmp, "/etc/passwd")

    def test_imap_presets_resolution(self):
        cfg = resolve_imap_settings({"preset": "qq", "email": "a@qq.com", "password": "x"})
        self.assertEqual(cfg["imap_host"], "imap.qq.com")
        self.assertEqual(cfg["smtp_port"], 465)

    def test_router_mtime_reload_and_webhook_only_ring_buffer(self):
        with tempfile.TemporaryDirectory() as tmp:
            snap = Path(tmp) / "mail_accounts.json"
            snap.write_text(
                json.dumps(
                    {
                        "plugin_id": "mail",
                        "accounts": [
                            {
                                "account_id": "lab",
                                "profile_id": "webhook_only",
                                "is_default": True,
                                "metadata": {"email": "lab@example.com"},
                                "secrets": {"email": "lab@example.com"},
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )
            router = MailRouter(accounts_file=snap, data_dir=Path(tmp) / "cache", download_dir=Path(tmp) / "dl")
            self.assertEqual(len(router.list_accounts()), 1)

            acc, drv = router.get_driver("lab")
            self.assertIsInstance(drv, WebhookOnlyDriver)
            drv.record_inbound({"id": "m1", "from": "a@b.com", "subject": "Hello", "body": "World"})
            self.assertEqual(len(drv.list_messages()), 1)
            self.assertEqual(drv.get_message("m1")["body"], "World")
            self.assertEqual(len(drv.search_messages("world")), 1)
            with self.assertRaises(ValueError):
                drv.send_email(to="x@y.com", subject="s", body="b")

            # Atomically update accounts file -> router must reload
            tmp2 = Path(tmp) / "mail_accounts.json.tmp"
            tmp2.write_text(
                json.dumps(
                    {
                        "plugin_id": "mail",
                        "accounts": [
                            {"account_id": "lab", "profile_id": "webhook_only", "is_default": False, "secrets": {}},
                            {"account_id": "qq", "profile_id": "imap_smtp", "is_default": True, "secrets": {}},
                        ],
                    }
                ),
                encoding="utf-8",
            )
            os.replace(tmp2, snap)
            self.assertEqual(len(router.list_accounts()), 2)
            self.assertEqual(router.resolve_account(None)["account_id"], "qq")

    def test_mcp_stdio_end_to_end(self):
        with tempfile.TemporaryDirectory() as tmp:
            snap = Path(tmp) / "mail_accounts.json"
            snap.write_text(
                json.dumps(
                    {
                        "plugin_id": "mail",
                        "accounts": [
                            {
                                "account_id": "lab",
                                "profile_id": "webhook_only",
                                "is_default": True,
                                "metadata": {"email": "lab@example.com"},
                                "secrets": {"email": "lab@example.com", "signing_secret": "s123"},
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )
            env = dict(os.environ)
            env["ANIMUS_MAIL_ACCOUNTS_FILE"] = str(snap)
            env["ANIMUS_MAIL_DOWNLOAD_DIR"] = str(Path(tmp) / "dl")
            proc = subprocess.Popen(
                [sys.executable, str(PLUGIN_DIR / "server.py")],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                env=env,
            )
            try:
                def call(req):
                    proc.stdin.write(json.dumps(req) + "\n")
                    proc.stdin.flush()
                    return json.loads(proc.stdout.readline())

                init_resp = call({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
                self.assertIn("protocolVersion", init_resp["result"])
                list_resp = call({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
                self.assertEqual(len(list_resp["result"]["tools"]), 18)

                wh_resp = call(
                    {
                        "jsonrpc": "2.0",
                        "id": 3,
                        "method": "tools/call",
                        "params": {
                            "name": "handle_webhook",
                            "arguments": {
                                "channel": "lab",
                                "is_test": False,
                                "headers": {"x-animus-webhook-secret": "s123"},
                                "json_body": {
                                    "from": "prof@uni.edu",
                                    "to": "lab@example.com",
                                    "subject": "Paper revision",
                                    "text": "Full body content here",
                                    "message_id": "<rev-1@uni.edu>",
                                },
                            },
                        },
                    }
                )
                wh_data = json.loads(wh_resp["result"]["content"][0]["text"])
                self.assertTrue(wh_data["accepted"])

                get_resp = call(
                    {
                        "jsonrpc": "2.0",
                        "id": 4,
                        "method": "tools/call",
                        "params": {
                            "name": "get_message",
                            "arguments": {"account": "lab", "message_id": "<rev-1@uni.edu>"},
                        },
                    }
                )
                msg_data = json.loads(get_resp["result"]["content"][0]["text"])
                self.assertEqual(msg_data["message"]["body"], "Full body content here")
            finally:
                proc.terminate()
                proc.wait(timeout=5)


if __name__ == "__main__":
    unittest.main()
