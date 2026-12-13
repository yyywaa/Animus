import importlib.util
import json
from pathlib import Path
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("channels", Path(__file__).resolve().parents[2] / "plugins/channels/server.py")
channels = importlib.util.module_from_spec(spec)
spec.loader.exec_module(channels)


class Channels(unittest.TestCase):
    def setUp(self):
        self.profile = dict(kind="telegram", target="123", token="sample-token")
        self.body = dict(name="demo", target="123", text="sample")
        self.profiles = {"demo": self.profile}

    @patch.object(channels, "http")
    def test_bot_isolation_and_recipient_binding(self, web):
        with self.assertRaises(ValueError):
            channels.handle(self.profiles, "send", dict(self.body, target="other"))
        web.assert_not_called()
        web.return_value = json.dumps({"ok": True, "result": [
            {"message": {"chat": {"id": 123}, "text": "selected"}},
            {"message": {"chat": {"id": 999}, "text": "other"}},
        ]}).encode()
        self.assertEqual(channels.handle(self.profiles, "read", self.body), ["selected"])
        channels.handle(self.profiles, "send", self.body)
        self.assertEqual(json.loads(web.call_args.args[2])["chat_id"], "123")

    @patch.object(channels, "http")
    def test_discord_mentions_and_feishu_envelope(self, web):
        self.profile.update(kind="discord")
        web.return_value = b"{}"
        channels.handle(self.profiles, "send", self.body)
        self.assertEqual(json.loads(web.call_args.args[2])["allowed_mentions"], {"parse": []})
        self.profile.update(kind="feishu", app_id="demo", app_secret="test")
        web.side_effect = [b'{"tenant_access_token":"internal"}',
                           b'{"code":0,"data":{"items":[{"msg_type":"text","body":{"content":"{\\"text\\":\\"reply\\"}"}}]}}']
        self.assertEqual(channels.handle(self.profiles, "read", self.body), ["reply"])
        self.assertEqual(web.call_args.args[3]["Authorization"], "Bearer internal")

    @patch.object(channels, "http")
    def test_calendar_window_and_no_event_injection(self, web):
        self.profile.update(kind="calendar", user="test", password="x", target="https://example.invalid/calendar/")
        web.return_value = b'<root xmlns:c="urn:ietf:params:xml:ns:caldav"><c:calendar-data>SUMMARY:demo\nDESCRIPTION:private</c:calendar-data></root>'
        self.assertEqual(channels.handle(self.profiles, "read", self.body), ["SUMMARY:demo"])
        args = dict(self.body, target=self.profile["target"], text="demo\nATTENDEE:bad",
                    start="2026-01-01T10:00:00Z", end="2026-01-01T11:00:00Z")
        channels.handle(self.profiles, "send", args)
        self.assertNotIn(b"\r\nATTENDEE:", web.call_args.args[2])
        self.assertEqual(web.call_args.args[3]["If-None-Match"], "*")
        with self.assertRaises(ValueError):
            channels.handle(self.profiles, "send", dict(args, end=args["start"]))

    @patch.object(channels.imaplib, "IMAP4_SSL")
    @patch.object(channels.smtplib, "SMTP_SSL")
    def test_mail_plain_text_and_exact_recipient(self, smtp, imap):
        self.profile.update(kind="mail", user="me@example.invalid", password="x",
                            imap="imap.example.invalid", smtp="smtp.example.invalid", target="a@example.invalid")
        inbox = imap.return_value.__enter__.return_value
        inbox.search.return_value = ("OK", [b"1"])
        inbox.fetch.return_value = ("OK", [(None, b"From: a@example.invalid\r\nSubject: Hello\r\n\r\nContent")])
        self.assertEqual(channels.handle(self.profiles, "read", self.body), ["Hello\nContent"])
        channels.handle(self.profiles, "send", dict(self.body, target=self.profile["target"]))
        sender = smtp.return_value.__enter__.return_value
        self.assertEqual(sender.send_message.call_args.kwargs["to_addrs"], ["a@example.invalid"])


if __name__ == "__main__":
    unittest.main()
