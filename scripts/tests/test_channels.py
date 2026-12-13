import importlib.util
import json
from pathlib import Path
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "channels", Path(__file__).resolve().parents[2] / "plugins/channels/server.py"
)
channels = importlib.util.module_from_spec(spec)
spec.loader.exec_module(channels)


class ChannelsTests(unittest.TestCase):
    @patch.object(channels, "http")
    def test_google_gmail_oauth_read_and_send(self, web):
        cfg = {
            "provider": "google_gmail",
            "target": "friend@example.com",
            "oauth_access_token": "ya29.test_token",
        }
        web.side_effect = [
            json.dumps({"messages": [{"id": "m1"}]}).encode(),
            json.dumps(
                {
                    "id": "m1",
                    "snippet": "Hello from Gmail",
                    "payload": {
                        "headers": [
                            {"name": "From", "value": "friend@example.com"},
                            {"name": "Subject", "value": "Hi"},
                        ]
                    },
                }
            ).encode(),
            json.dumps({"id": "m2"}).encode(),
        ]
        rows = channels.handle(cfg, "read", {})
        self.assertEqual(rows[0]["subject"], "Hi")
        self.assertEqual(rows[0]["snippet"], "Hello from Gmail")
        self.assertEqual(web.call_args_list[0].args[3]["Authorization"], "Bearer ya29.test_token")

        res = channels.handle(cfg, "send", {"subject": "Re: Hi", "text": "Got it!"})
        self.assertTrue(res["sent"])
        self.assertEqual(res["to"], "friend@example.com")

    @patch.object(channels, "http")
    def test_google_calendar_oauth_read_and_create(self, web):
        cfg = {
            "provider": "google_calendar",
            "target": "primary",
            "oauth_access_token": "ya29.cal_token",
        }
        web.side_effect = [
            json.dumps({"items": [{"id": "e1", "summary": "Standup"}]}).encode(),
            json.dumps({"id": "e2"}).encode(),
        ]
        events = channels.handle(cfg, "read", {})
        self.assertEqual(events[0]["summary"], "Standup")

        created = channels.handle(
            cfg,
            "create_event",
            {
                "summary": "Review",
                "start": "2026-12-15T10:00:00Z",
                "end": "2026-12-15T11:00:00Z",
            },
        )
        self.assertTrue(created["created"])
        self.assertEqual(created["id"], "e2")

    @patch.object(channels, "http")
    def test_telegram_discord_and_feishu(self, web):
        tg_cfg = {"provider": "telegram", "target": "123", "token": "bot-tok"}
        web.return_value = json.dumps(
            {
                "ok": True,
                "result": [
                    {"message": {"chat": {"id": 123}, "text": "selected"}},
                    {"message": {"chat": {"id": 999}, "text": "other"}},
                ],
            }
        ).encode()
        self.assertEqual(channels.handle(tg_cfg, "read", {}), ["selected"])
        channels.handle(tg_cfg, "send", {"text": "hello"})
        self.assertEqual(json.loads(web.call_args.args[2])["chat_id"], "123")

        dc_cfg = {"provider": "discord", "target": "12345", "token": "dc-tok"}
        web.return_value = b"{}"
        channels.handle(dc_cfg, "send", {"text": "ping"})
        self.assertEqual(json.loads(web.call_args.args[2])["allowed_mentions"], {"parse": []})

        fs_cfg = {"provider": "feishu", "target": "oc_1", "app_id": "a", "app_secret": "s"}
        web.side_effect = [
            b'{"tenant_access_token":"internal"}',
            b'{"code":0,"data":{"items":[{"msg_type":"text","body":{"content":"{\\"text\\":\\"reply\\"}"}}]}}',
        ]
        self.assertEqual(channels.handle(fs_cfg, "read", {}), ["reply"])

    @patch.object(channels, "http")
    def test_caldav_and_webhook(self, web):
        cfg = {
            "provider": "caldav",
            "user": "test",
            "password": "x",
            "target": "https://example.invalid/calendar/",
        }
        web.return_value = (
            b'<root xmlns:c="urn:ietf:params:xml:ns:caldav">'
            b"<c:calendar-data>SUMMARY:demo\nDESCRIPTION:private</c:calendar-data></root>"
        )
        self.assertEqual(channels.handle(cfg, "read", {}), ["SUMMARY:demo"])
        channels.handle(
            cfg,
            "create_event",
            {
                "summary": "demo\nATTENDEE:bad",
                "start": "2026-01-01T10:00:00Z",
                "end": "2026-01-01T11:00:00Z",
            },
        )
        self.assertNotIn(b"\r\nATTENDEE:", web.call_args.args[2])

        hook = channels.handle(cfg, "handle_webhook", {"event": "push", "data": 1})
        self.assertTrue(hook["accepted"])
        self.assertEqual(hook["event_type"], "push")

    @patch.object(channels.imaplib, "IMAP4_SSL")
    @patch.object(channels.smtplib, "SMTP_SSL")
    def test_mail_plain_text(self, smtp, imap):
        cfg = {
            "provider": "mail",
            "user": "me@example.invalid",
            "password": "x",
            "imap": "imap.example.invalid",
            "smtp": "smtp.example.invalid",
            "target": "a@example.invalid",
        }
        inbox = imap.return_value.__enter__.return_value
        inbox.search.return_value = ("OK", [b"1"])
        inbox.fetch.return_value = (
            "OK",
            [(None, b"From: a@example.invalid\r\nSubject: Hello\r\n\r\nContent")],
        )
        self.assertEqual(channels.handle(cfg, "read", {}), ["Hello\nContent"])
        channels.handle(cfg, "send", {"text": "Hi back", "subject": "Re: Hello"})
        sender = smtp.return_value.__enter__.return_value
        self.assertEqual(sender.send_message.call_args.kwargs["to_addrs"], ["a@example.invalid"])


if __name__ == "__main__":
    unittest.main()
