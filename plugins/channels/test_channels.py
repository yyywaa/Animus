import unittest
from unittest.mock import patch

import server


class ChannelReadTest(unittest.TestCase):
    def test_group_messages_keep_sender_time_and_message_id(self):
        cases = {
            "telegram": [{"result": [{"message": {
                "chat": {"id": 10}, "message_id": 7, "from": {"id": 2},
                "text": "hi", "date": 1700000000,
            }}]}],
            "discord": [[{
                "id": "7", "author": {"id": "2"}, "content": "hi",
                "timestamp": "2023-11-14T22:13:20+00:00",
            }]],
            "feishu": [{"tenant_access_token": "test"}, {"data": {"items": [{
                "message_id": "7", "sender": {"id": "2"}, "msg_type": "text",
                "body": {"content": '{"text":"hi"}'}, "create_time": "1700000000000",
            }]}}],
        }
        for provider, replies in cases.items():
            cfg = dict(provider=provider, target="10", token="test", app_id="a", app_secret="b")
            with self.subTest(provider=provider), patch.object(server, "api", side_effect=replies):
                message, = server.handle(cfg, "read", {})
                self.assertEqual(message["message_id"], "7")
                self.assertEqual(message["sender_id"], "2")
                self.assertEqual(message["sent_at"], "2023-11-14T22:13:20+00:00")
                self.assertEqual(message["text"], "hi")
