import base64
import contextlib
import hashlib
import hmac
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import patch

ROOT = Path(__file__).parent
sys.path.insert(0, str(ROOT))
spec = importlib.util.spec_from_file_location("qq_plugin", ROOT / "server.py")
qq = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qq)
rt_spec = importlib.util.spec_from_file_location("qq_runtime", ROOT / "milky_runtime.py")
rt = importlib.util.module_from_spec(rt_spec)
rt_spec.loader.exec_module(rt)


class Gateway(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls.append((self.path, body))
        if self.headers.get("Authorization") != "Bearer test-token":
            self.send_error(401)
            return
        data = getattr(self.server, "responses", {}).get(self.path, self.server.data)
        result = {"status": "ok", "retcode": 0, "data": data}
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(result).encode())


class TestQQ(unittest.TestCase):
    def setUp(self):
        self.api = HTTPServer(("127.0.0.1", 0), Gateway)
        self.api.calls = []
        self.api.data = {}
        threading.Thread(target=self.api.serve_forever, daemon=True).start()
        self.addCleanup(self.api.server_close)
        self.addCleanup(self.api.shutdown)
        self.config = dict(endpoint=f"http://127.0.0.1:{self.api.server_port}",
                           token="test-token", managed=False)

    def run_tool(self, name, ok=True, runtime=None, **args):
        req = dict(tool="qq." + name, args=args, settings=self.config)
        if runtime is not None:
            req["runtime"] = runtime
        p = subprocess.run([sys.executable, ROOT / "server.py"], input=json.dumps(req) + "\nY",
                           text=True, capture_output=True, timeout=5)
        output = p.stdout + p.stderr
        self.assertNotIn("test-token", output)
        if runtime and isinstance(runtime.get("token"), str):
            self.assertNotIn(runtime["token"], output)
        self.assertEqual(p.returncode == 0, ok, p.stderr)
        return json.loads(p.stdout.removeprefix("?")) if ok else p.stderr

    def start_inject_server(self):
        class InjectHandler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                raw = self.rfile.read(int(self.headers.get("Content-Length", 0)))
                self.server.calls.append((
                    self.path,
                    self.headers.get("Authorization"),
                    json.loads(raw),
                ))
                status = self.server.status
                payload = json.dumps(
                    {"accepted": status == 200, "injected": 1, "deduped": 0}
                ).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        server = HTTPServer(("127.0.0.1", 0), InjectHandler)
        server.calls = []
        server.status = 200
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return f"http://127.0.0.1:{server.server_port}/api/v1/plugins/qq/inject", server

    def webhook_args(self, event, mode="napcat", is_test=False):
        raw = json.dumps(event, ensure_ascii=False, separators=(",", ":"))
        headers = {"x-self-id": str(event.get("self_id", ""))}
        if mode == "napcat":
            headers["x-signature"] = "sha1=" + hashlib.sha1(
                ("test-token" + raw).encode()
            ).hexdigest()
        elif mode == "hmac":
            headers["x-signature"] = "sha1=" + hmac.new(
                b"test-token", raw.encode(), hashlib.sha1
            ).hexdigest()
        elif mode == "bearer":
            headers["authorization"] = "Bearer test-token"
        elif mode == "bad":
            headers["x-signature"] = "sha1=" + ("0" * 40)
        return {
            "method": "POST",
            "headers": headers,
            "raw_body_utf8": raw,
            "raw_body_base64": base64.b64encode(raw.encode()).decode(),
            "json_body": event,
            "is_test": is_test,
        }

    def onebot_group_event(self, message_id=55, message=None, **extra):
        event = {
            "post_type": "message",
            "message_type": "group",
            "self_id": 10001,
            "group_id": 42,
            "group_name": "Test Group",
            "user_id": 7,
            "message_id": message_id,
            "time": 100,
            "sender": {"user_id": 7, "nickname": "Ada", "card": "Ada"},
            "message": message if message is not None else [
                {"type": "at", "data": {"qq": "10001"}},
                {"type": "text", "data": {"text": " hello"}},
                {"type": "image", "data": {"summary": "pic", "url": "sensitive"}},
            ],
        }
        event.update(extra)
        return event

    def test_onebot_actions(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        self.api.responses = {
            "/get_login_info": {"user_id": 10001},
            "/get_friend_list": [{"user_id": 7, "nickname": "Ada"}],
            "/get_group_list": [], "/get_group_member_list": [],
            "/send_private_msg": {"message_id": -5}, "/send_group_msg": {"message_id": 6},
        }
        self.assertEqual(self.run_tool("contacts", scene="friend")["items"][0]["user_id"], 7)
        self.run_tool("contacts", scene="group")
        self.run_tool("members", group=8)
        literal = "[CQ:at,qq=all]"
        self.assertEqual(self.run_tool("send_text", scene="friend", peer=7, text=literal)["sent"], -5)
        self.assertEqual(self.api.calls[-1][1]["message"], [{"type":"text","data":{"text":literal}}])
        self.run_tool("send_text", scene="group", peer=8, text="hello")
        self.assertEqual([path for path, _ in self.api.calls if path != "/get_login_info"],
            ["/get_friend_list", "/get_group_list", "/get_group_member_list", "/send_private_msg", "/send_group_msg"])
        self.api.responses["/get_login_info"] = {"user_id": 10002}
        self.run_tool("send_text", ok=False, scene="friend", peer=7, text="wrong")
        self.assertEqual(self.api.calls[-1][0], "/get_login_info")

    def onebot_group_message(self, message_id, **extra):
        message = {
            "self_id": 10001,
            "user_id": 7,
            "message_id": message_id,
            "message_seq": message_id,
            "message_type": "group",
            "group_id": 42,
            "time": 100 + message_id,
            "sender": {"user_id": 7, "nickname": "Ada"},
            "message": [
                {"type": "text", "data": {"text": "m" + str(message_id)}},
                {"type": "image", "data": {"url": "sensitive", "summary": "pic"}},
            ],
        }
        message.update(extra)
        return message

    def test_onebot_history_pages_older_without_media_urls(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        self.api.responses = {
            "/get_login_info": {"user_id": 10001},
            "/get_group_msg_history": {"messages": [
                self.onebot_group_message(1), self.onebot_group_message(2)]},
        }
        first = self.run_tool("history", scene="group", peer=42, limit=1)
        self.assertEqual([row["seq"] for row in first["messages"]], [2])
        self.assertEqual(first["messages"][0]["sender"], 7)
        self.assertEqual(first["messages"][0]["content"], "m2[image pic]")
        self.assertEqual(first["next_message_seq"], 2)
        self.assertNotIn("sensitive", str(first))
        self.assertEqual(self.api.calls[-1], (
            "/get_group_msg_history", {"group_id": 42, "count": 2}))

        self.api.responses["/get_group_msg_history"] = {"messages": [
            self.onebot_group_message(0),
            self.onebot_group_message(1),
            self.onebot_group_message(2),
        ]}
        second = self.run_tool("history", scene="group", peer=42, limit=1, cursor=2)
        self.assertEqual([row["seq"] for row in second["messages"]], [1])
        self.assertEqual(second["next_message_seq"], 1)
        self.assertEqual(self.api.calls[-1], ("/get_group_msg_history", {
            "group_id": 42, "count": 3, "message_seq": 2, "reverse_order": True}))

        self.api.responses["/get_friend_msg_history"] = {"messages": [{
            "self_id": 10001, "user_id": 10001, "message_id": 9,
            "message_seq": 9, "message_type": "private", "time": 10,
            "sender": {"user_id": 10001},
            "message": [{"type": "text", "data": {"text": "self"}}],
        }]}
        friend = self.run_tool("history", scene="friend", peer=7, limit=1)
        self.assertEqual(friend["messages"][0]["seq"], 9)
        self.assertEqual(self.api.calls[-1], (
            "/get_friend_msg_history", {"user_id": 7, "count": 2}))

    def test_onebot_message_and_quote_reply(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        self.api.responses = {
            "/get_login_info": {"user_id": 10001},
            "/get_msg": self.onebot_group_message(55, message=[
                {"type": "reply", "data": {"id": "50"}},
                {"type": "at", "data": {"qq": "8"}},
                {"type": "text", "data": {"text": "hi"}},
            ]),
            "/send_group_msg": {"message_id": 60},
            "/send_private_msg": {"message_id": 61},
        }
        out = self.run_tool("message", scene="group", peer=42, seq=55)
        self.assertEqual(out, {"seq": 55, "sender": 7, "time": 155,
                               "content": "[reply 50][mention 8]hi"})
        self.assertEqual(self.api.calls[-1], ("/get_msg", {"message_id": 55}))

        read = self.run_tool("reply", scene="group", peer=42, seq=55)
        self.assertEqual(read, {"seq": 55, "sender": 7, "time": 155,
                                "content": "[reply 50][mention 8]hi"})

        sent = self.run_tool("reply", scene="group", peer=42, seq=55,
                             mention=8, _generated="yo")
        self.assertEqual(sent, {"sent": 60, "text": "yo"})
        self.assertEqual(self.api.calls[-1], ("/send_group_msg", {
            "group_id": 42,
            "message": [
                {"type": "reply", "data": {"id": "55"}},
                {"type": "at", "data": {"qq": "8"}},
                {"type": "text", "data": {"text": "yo"}},
            ],
        }))

        self.run_tool("send_text", scene="friend", peer=7, seq=55,
                      text="[CQ:at,qq=all]")
        self.assertEqual(self.api.calls[-1], ("/send_private_msg", {
            "user_id": 7,
            "message": [
                {"type": "reply", "data": {"id": "55"}},
                {"type": "text", "data": {"text": "[CQ:at,qq=all]"}},
            ],
        }))

    def test_onebot_notice_reaction_read_and_recall(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        self.api.responses = {
            "/get_login_info": {"user_id": 10001},
            "/_get_group_notice": [{
                "notice_id": "n1", "sender_id": 3, "publish_time": 99,
                "message": {"text": "notice", "image": []},
            }],
            "/get_msg": self.onebot_group_message(55, message=[
                {"type": "text", "data": {"text": "hi"}}]),
            "/set_msg_emoji_like": {"result": True},
            "/delete_msg": {},
            "/mark_group_msg_as_read": {},
            "/mark_private_msg_as_read": {},
        }
        self.assertEqual(self.run_tool("announcements", group=42), [
            {"author": 3, "time": 99, "content": "notice"}])
        self.assertEqual(self.api.calls[-1][0], "/_get_group_notice")

        self.assertEqual(self.run_tool("react", group=42, seq=55, face=14),
                         {"reacted": 55})
        self.assertEqual(self.api.calls[-2], ("/get_msg", {"message_id": 55}))
        self.assertEqual(self.api.calls[-1], ("/set_msg_emoji_like", {
            "message_id": 55, "emoji_id": "14", "set": True}))

        self.assertEqual(self.run_tool("mark_read", scene="group", peer=42, seq=55),
                         {"read": 55})
        self.assertEqual(self.api.calls[-1], (
            "/mark_group_msg_as_read", {"group_id": 42}))
        self.assertEqual(self.run_tool("mark_read", scene="friend", peer=7, seq=55),
                         {"read": 55})
        self.assertEqual(self.api.calls[-1], (
            "/mark_private_msg_as_read", {"user_id": 7}))

        self.assertEqual(self.run_tool("recall", scene="group", peer=42, seq=55),
                         {"recalled": 55})
        self.assertEqual(self.api.calls[-2], ("/get_msg", {"message_id": 55}))
        self.assertEqual(self.api.calls[-1], ("/delete_msg", {"message_id": 55}))

        self.api.responses["/get_msg"] = self.onebot_group_message(55, group_id=43)
        self.run_tool("recall", ok=False, scene="group", peer=42, seq=55)
        self.assertEqual(self.api.calls[-1][0], "/get_msg")

    def test_onebot_space_uses_onebot_login_and_cookies(self):
        import asyncio
        import types

        captured = []

        class Provider:
            def __init__(self, cookie, uin):
                captured.append((cookie, uin))

        class Client:
            def __init__(self, auth_provider, timeout):
                self.auth_provider = auth_provider
                self._http = types.SimpleNamespace(_opener=None)

            async def get_feed_list(self, page=1, count=10):
                return [{
                    "key": "k", "uin": 7, "nickname": "Ada", "abstime": "now",
                    "appid_name": "app", "content": "hello", "images": [],
                }]

        fake = types.ModuleType("qzone_sdk")
        fake.ManualCookieProvider = Provider
        fake.QZoneClient = Client
        with patch.dict(sys.modules, {"qzone_sdk": fake}), \
                patch.object(qq, "settings", {"protocol": "onebot11", "token": "t"}), \
                patch.object(qq, "authorize"), \
                patch.object(qq, "milky") as milky, \
                patch.object(qq, "request", side_effect=[
                    {"user_id": 7}, {"cookies": "p_skey=test"}]) as request:
            out = asyncio.run(qq.space("feed", {"page": 1}, None))
        self.assertEqual(captured, [("p_skey=test", "7")])
        self.assertEqual(out[0]["content"], "hello")
        self.assertEqual([call.args[0] for call in request.call_args_list],
                         ["get_login_info", "get_cookies"])
        self.assertEqual(request.call_args_list[1].kwargs, {"domain": "qzone.qq.com"})
        milky.assert_not_called()

    def test_onebot_dispatch_routes_space_before_onebot_dispatch(self):
        async def fake_space(name, a, text):
            return {"space": name}

        with patch.object(qq, "settings", {
                "protocol": "onebot11", "bound_uin": "7",
                "endpoint": "http://127.0.0.1:9", "token": "t"}), \
                patch.object(qq.connection, "login_uin", return_value="7"), \
                patch.object(qq, "space", fake_space), \
                patch.object(qq, "onebot_dispatch",
                             side_effect=AssertionError("onebot path")), \
                patch.object(qq, "authorize") as authorize:
            out = qq.dispatch("feed", {"page": 1}, None)
        self.assertEqual(out, {"space": "feed"})
        authorize.assert_not_called()

    def test_onebot_webhook_rejects_bad_signature(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        url, server = self.start_inject_server()
        runtime = {"inject_url": url, "token": "runtime-token"}
        result = self.run_tool(
            "handle_webhook", runtime=runtime,
            **self.webhook_args(self.onebot_group_event(), mode="bad"),
        )
        self.assertFalse(result["accepted"])
        self.assertEqual(result.get("http_status"), 401)
        self.assertEqual(server.calls, [])

    def test_onebot_webhook_accepts_signature_and_bearer_variants(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        url, server = self.start_inject_server()
        runtime = {"inject_url": url, "token": "runtime-token"}
        for mode in ("napcat", "hmac", "bearer"):
            before = len(server.calls)
            result = self.run_tool(
                "handle_webhook", runtime=runtime,
                **self.webhook_args(self.onebot_group_event(), mode=mode),
            )
            self.assertTrue(result["accepted"])
            self.assertEqual(len(server.calls), before + 1)

    def test_onebot_webhook_injects_group_at_all_and_private(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        url, server = self.start_inject_server()
        runtime = {"inject_url": url, "token": "runtime-token"}

        result = self.run_tool(
            "handle_webhook", runtime=runtime,
            **self.webhook_args(self.onebot_group_event()),
        )
        self.assertEqual(result, {"accepted": True, "events": []})
        _, auth, payload = server.calls[-1]
        self.assertEqual(auth, "Bearer runtime-token")
        self.assertEqual(payload["account"], "10001")
        self.assertEqual(payload["event_type"], "qq.message.at")
        self.assertEqual(payload["dedup_key"], "10001:55")
        self.assertIn("[QQ消息提醒]", payload["text"])
        self.assertIn("群聊「Test Group」", payload["text"])
        self.assertIn("Ada", payload["text"])
        self.assertIn("hello", payload["text"])
        self.assertIn("qq.reply", payload["text"])
        self.assertIn("[NO_REPLY]", payload["text"])
        self.assertNotIn("sensitive", payload["text"])

        result = self.run_tool(
            "handle_webhook", runtime=runtime,
            **self.webhook_args(self.onebot_group_event(
                message_id=56,
                message=[
                    {"type": "at", "data": {"qq": "all"}},
                    {"type": "text", "data": {"text": " everyone"}},
                ],
            )),
        )
        self.assertEqual(result, {"accepted": True, "events": []})
        _, _, payload = server.calls[-1]
        self.assertEqual(payload["event_type"], "qq.message.at_all")
        self.assertEqual(payload["dedup_key"], "10001:56")
        self.assertIn("@ 了全体成员", payload["text"])

        private = {
            "post_type": "message",
            "message_type": "private",
            "self_id": 10001,
            "user_id": 7,
            "message_id": 57,
            "time": 100,
            "sender": {"user_id": 7, "nickname": "Ada"},
            "message": [{"type": "text", "data": {"text": "private hello"}}],
        }
        result = self.run_tool(
            "handle_webhook", runtime=runtime,
            **self.webhook_args(private),
        )
        self.assertEqual(result, {"accepted": True, "events": []})
        _, _, payload = server.calls[-1]
        self.assertEqual(payload["event_type"], "qq.message.private")
        self.assertEqual(payload["dedup_key"], "10001:57")
        self.assertIn("私聊", payload["text"])
        self.assertIn("private hello", payload["text"])

    def test_onebot_webhook_ignores_self_non_at_and_wrong_account(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        url, server = self.start_inject_server()
        runtime = {"inject_url": url, "token": "runtime-token"}
        events = [
            self.onebot_group_event(
                user_id=10001,
                sender={"user_id": 10001, "nickname": "Bot"},
            ),
            self.onebot_group_event(message=[{"type": "text", "data": {"text": "no at"}}]),
            self.onebot_group_event(self_id=99999),
            {"post_type": "notice", "self_id": 10001},
        ]
        for event in events:
            result = self.run_tool(
                "handle_webhook", runtime=runtime,
                **self.webhook_args(event),
            )
            self.assertTrue(result["accepted"])
            self.assertEqual(result["events"], [])
        self.assertEqual(server.calls, [])

    def test_onebot_webhook_is_test_does_not_inject(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        url, server = self.start_inject_server()
        runtime = {"inject_url": url, "token": "runtime-token"}
        result = self.run_tool(
            "handle_webhook", runtime=runtime,
            **self.webhook_args(self.onebot_group_event(), is_test=True),
        )
        self.assertTrue(result["accepted"])
        self.assertEqual(result["events"][0]["event_type"], "qq.message.at")
        self.assertEqual(server.calls, [])

    def test_onebot_webhook_injection_failure_is_reported(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        url, server = self.start_inject_server()
        server.status = 500
        runtime = {"inject_url": url, "token": "runtime-token"}
        result = self.run_tool(
            "handle_webhook", runtime=runtime,
            **self.webhook_args(self.onebot_group_event()),
        )
        self.assertFalse(result["accepted"])
        self.assertEqual(result.get("http_status"), 502)
        self.assertEqual(len(server.calls), 1)

    def test_onebot_webhook_does_not_echo_runtime_token(self):
        self.config.update(protocol="onebot11", bound_uin="10001")
        url, server = self.start_inject_server()
        runtime = {"inject_url": url, "token": "runtime-token-secret"}
        result = self.run_tool(
            "handle_webhook", runtime=runtime,
            **self.webhook_args(self.onebot_group_event()),
        )
        self.assertTrue(result["accepted"])
        self.assertEqual(len(server.calls), 1)

    def test_one_page_and_no_media_download(self):
        msg = dict(message_scene="group", peer_id=42, message_seq=8, sender_id=7,
                   time=100, segments=[{"type": "text", "data": {"text": "你好"}},
                                       {"type": "image", "data": {"url": "sensitive"}}])
        self.api.data = dict(messages=[msg], next_message_seq=6)
        out = self.run_tool("history", scene="group", peer=42, limit=1, cursor=9)
        self.assertEqual(out["next_message_seq"], 6)
        self.assertNotIn("sensitive", str(out))
        self.assertEqual(self.api.calls, [("/api/get_history_messages", {
            "message_scene": "group", "peer_id": 42, "start_message_seq": 9, "limit": 1})])
        self.run_tool("history", False, scene="friend", peer=42)
        self.run_tool("history", False, scene="group", peer=42, limit=31)
        self.assertEqual(len(self.api.calls), 2)

    def test_text_and_scene_gates(self):
        self.api.data = {"message_seq": 12}
        self.run_tool("reply", False, scene="group", peer=7, seq=5, text="no")
        self.run_tool("reply", False, scene="friend", peer=7, seq=5, mention=8)
        self.assertFalse(self.api.calls)
        self.config["private_memory"] = False
        self.run_tool("send_text", scene="friend", peer=7, text="hello")
        self.run_tool("send_text", scene="group", peer=7, text="hi", seq=4, mention=8)
        (first, private), (second, group) = self.api.calls
        self.assertEqual((first, private["user_id"]), ("/api/send_private_message", 7))
        self.assertEqual((second, group["group_id"]), ("/api/send_group_message", 7))
        self.assertEqual([s["type"] for s in group["message"]], ["reply", "mention", "text"])

    def test_host_disconnect_denies_send(self):
        req = dict(tool="qq.send_text", settings=self.config,
                   args=dict(scene="friend", peer=7, text="never delivered"))
        p = subprocess.run([sys.executable, ROOT / "server.py"], input=json.dumps(req) + "\n",
                           text=True, capture_output=True, timeout=5)
        self.assertEqual(p.stdout, "?")
        self.assertIn("Nothing sent", p.stderr)
        self.assertFalse(self.api.calls)

    def test_stop_failure_preserves_receipt(self):
        with tempfile.TemporaryDirectory() as temp, patch.dict(qq.settings, self.config), \
                patch.dict(os.environ, {"ANIMUS_PLUGIN_DATA_DIR": temp}), \
                patch.object(qq.milky_runtime, "runtime_lock", return_value=contextlib.nullcontext()), \
                patch.object(qq.milky_runtime, "launch_yogurt", return_value=object()), \
                patch.object(qq.milky_runtime, "stop_process", side_effect=subprocess.TimeoutExpired("stop", 4)), \
                patch.object(qq, "milky", return_value={}), \
                patch.object(qq, "dispatch", return_value={"sent": 13}) as send:
            result = qq.managed_call("reply", {}, "hello")
            send.assert_called_once()
            self.assertEqual(result["sent"], 13)
            self.assertIn("Do not resend", result["warning"])

    def test_managed_shutdown_on_failure(self):
        with tempfile.TemporaryDirectory() as temp, patch.dict(qq.settings, self.config), \
                patch.dict(os.environ, {"ANIMUS_PLUGIN_DATA_DIR": temp}), \
                patch.object(qq.milky_runtime, "runtime_lock", return_value=contextlib.nullcontext()), \
                patch.object(qq.milky_runtime, "launch_yogurt", return_value=object()), \
                patch.object(qq.milky_runtime, "stop_process") as stop, \
                patch.object(qq, "milky", return_value={}), \
                patch.object(qq, "dispatch", side_effect=qq.Failure("delivery unknown")):
            with self.assertRaisesRegex(qq.Failure, "delivery unknown"):
                qq.managed_call("reply", {}, "hello")
            stop.assert_called_once()

    def test_builtin_mode_requires_auth(self):
        req = {
            "tool": "qq.contacts",
            "args": {"scene": "friend"},
            "settings": {"managed": True, "sign_api_url": "https://sign.lagrangecore.org/"},
        }
        p = subprocess.run(
            [sys.executable, ROOT / "server.py"],
            input=json.dumps(req),
            text=True,
            capture_output=True,
            timeout=5,
        )
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("not connected", p.stderr)
        self.assertNotIn("test-token", p.stdout + p.stderr)

    def test_builtin_mode_reads_auth_and_uses_runtime(self):
        with tempfile.TemporaryDirectory() as temp, \
                patch.dict(os.environ, {"ANIMUS_PLUGIN_DATA_DIR": temp}), \
                patch.object(qq, "settings", {}), \
                patch.object(qq.milky_runtime, "runtime_lock", return_value=contextlib.nullcontext()), \
                patch.object(qq.milky_runtime, "launch_yogurt", return_value=object()) as launch, \
                patch.object(qq.milky_runtime, "stop_process") as stop, \
                patch.object(qq, "authorize"), \
                patch.object(qq, "milky", side_effect=[{"uin": 7}, {"friends": [{"user_id": 7, "nickname": "Alice"}]}]) as milky:
            qq.configure({
                "tool": "qq.contacts",
                "args": {"scene": "friend"},
                "settings": {"managed": True, "sign_api_url": "https://sign.lagrangecore.org/"},
                "auth": {
                    "access_token": "milky-token",
                    "metadata": {"endpoint": "http://127.0.0.1:3000"},
                },
            })
            out = qq.invoke("contacts", {"scene": "friend"})
            self.assertEqual(out["items"], [{"user_id": 7, "nickname": "Alice"}])
            self.assertEqual(qq.settings["endpoint"], "http://127.0.0.1:3000")
            self.assertEqual(qq.settings["token"], "milky-token")
            self.assertEqual(milky.call_args_list[0].args[0], "get_login_info")
            launch.assert_called_once()
            stop.assert_called_once()

    @unittest.skipUnless(importlib.util.find_spec("qzone_sdk"), "optional Qzone SDK")
    def test_space_uses_only_selected_author(self):
        import asyncio
        from qzone_sdk import QZoneClient
        from unittest.mock import AsyncMock
        with patch.object(qq, "authorize"), patch.object(qq, "milky", return_value={"uin": 7, "cookies": "p_skey=test"}), \
                patch.object(QZoneClient, "comment", new_callable=AsyncMock) as comment:
            comment.return_value = {"success": True}
            result = asyncio.run(qq.space("comment", {"author": 42, "tid": "abc"}, "hello"))
            self.assertEqual(result["commented"], "abc")
            comment.assert_awaited_once_with("42", "42_abc__1", "hello")


class TestRuntime(unittest.TestCase):
    def test_runtime_platform_mapping_and_unsupported(self):
        self.assertEqual(rt.detect_platform("Linux", "x86_64"), "linux-x64")
        self.assertEqual(rt.detect_platform("Linux", "aarch64"), "linux-arm64")
        self.assertEqual(rt.detect_platform("Darwin", "arm64"), "darwin-arm64")
        self.assertEqual(rt.detect_platform("Windows", "AMD64"), "win32-x64")
        with self.assertRaises(RuntimeError):
            rt.detect_platform("Darwin", "x86_64")

    def test_probe_binding_custom_signer(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            rt.ensure_config(root, {"uin": "10001", "sign_token": "old"}, {})
            fields = {"uin": "10001", "sign_mode": "custom_no_token",
                      "sign_api_url": "https://example.test/sign", "protocol_version": "54321"}
            c = rt.ensure_config(root, fields, {})
            self.assertEqual(c["protocol"]["pcLagrangeSignToken"], "")
            self.assertEqual(c["protocol"]["signApiUrl"], fields["sign_api_url"])
            self.assertEqual(c["protocol"]["version"], "54321")
            self.assertTrue(c["milky"]["http"]["accessToken"])
            fields["sign_mode"] = "custom_token"
            with self.assertRaises(RuntimeError):
                rt.ensure_config(root, fields, {})
            fields["sign_token"] = "new"
            self.assertEqual(rt.ensure_config(root, fields, {})["protocol"]["pcLagrangeSignToken"], "new")
            fields["sign_api_url"] = "http://insecure.example/"
            with self.assertRaises(RuntimeError):
                rt.ensure_config(root, fields, {})

    def test_runtime_config_defaults_merge_and_mode(self):
        with tempfile.TemporaryDirectory() as d:
            conf = rt.ensure_config(Path(d), {"uin": "10001", "sign_token": "sign"}, {})
            self.assertEqual(conf["milky"]["http"]["host"], "127.0.0.1")
            self.assertEqual(conf["protocol"]["os"], "Linux")
            self.assertEqual(conf["protocol"]["version"], "46494")
            self.assertEqual(conf["protocol"]["signApiUrl"], "https://sign.lagrangecore.org/")
            self.assertEqual(conf["protocol"]["uin"], 10001)
            self.assertEqual(conf["protocol"]["pcLagrangeSignToken"], "sign")
            self.assertTrue(conf["protocol"]["autoRenewSession"])
            self.assertTrue(conf["milky"]["http"]["accessToken"])
            self.assertTrue(conf["milky"]["http"]["port"])
            self.assertTrue((Path(d) / "config.json").exists())
            self.assertEqual((Path(d) / "config.json").stat().st_mode & 0o777, 0o600)
            with self.assertRaises(RuntimeError):
                rt.ensure_config(Path(d), {"uin": "abc", "sign_token": "sign"}, {})

    def test_runtime_downloads_and_verifies_package(self):
        payload = b"#!/bin/sh\necho fake\n"
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz") as archive:
            info = tarfile.TarInfo("package/yogurt.kexe")
            info.size = len(payload)
            info.mode = 0o755
            archive.addfile(info, io.BytesIO(payload))
        tarball = buf.getvalue()

        class Registry(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                if self.path.endswith(".tgz"):
                    body = self.server.tarball
                    content_type = "application/gzip"
                else:
                    body = json.dumps({
                        "dist": {
                            "tarball": f"http://127.0.0.1:{self.server.server_port}/pkg.tgz",
                            "integrity": self.server.integrity,
                        }
                    }).encode()
                    content_type = "application/json"
                self.send_response(200)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        server = HTTPServer(("127.0.0.1", 0), Registry)
        server.tarball = tarball
        server.integrity = "sha512-" + base64.b64encode(hashlib.sha512(tarball).digest()).decode()
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        base = f"http://127.0.0.1:{server.server_port}"
        with tempfile.TemporaryDirectory() as d:
            path = rt.ensure_yogurt(Path(d), registry=base)
            self.assertEqual(path, rt.binary_path(Path(d)))
            self.assertTrue(os.access(path, os.X_OK))
            self.assertEqual(path.read_bytes(), payload)
        server.integrity = "sha512-" + base64.b64encode(hashlib.sha512(b"bad").digest()).decode()
        with tempfile.TemporaryDirectory() as d:
            with self.assertRaises(RuntimeError):
                rt.ensure_yogurt(Path(d), registry=base)
            self.assertFalse(rt.binary_path(Path(d)).exists())

    def test_runtime_lock_rejects_second_holder(self):
        with tempfile.TemporaryDirectory() as d:
            result = []

            def hold():
                try:
                    with rt.runtime_lock(Path(d)):
                        result.append("acquired")
                except RuntimeError:
                    result.append("busy")

            with rt.runtime_lock(Path(d)):
                thread = threading.Thread(target=hold)
                thread.start()
                thread.join(2)
            self.assertEqual(result, ["busy"])


    def test_login_command_emits_qr_and_done_and_logout_cleans(self):
        fake = f"""#!{sys.executable}
import json, pathlib, threading, time
from http.server import BaseHTTPRequestHandler, HTTPServer
config = json.loads(pathlib.Path("config.json").read_text())
class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.path != "/api/get_login_info" or self.headers.get("Authorization") != "Bearer " + config["milky"]["http"]["accessToken"]:
            self.send_error(401)
            return
        body = json.dumps({{"status": "ok", "retcode": 0, "data": {{"uin": config["protocol"]["uin"]}}}}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
server = HTTPServer(("127.0.0.1", config["milky"]["http"]["port"]), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()
print("https://example.test/qr", flush=True)
pathlib.Path("session-store.json").write_text("{{}}")
while True:
    time.sleep(0.1)
"""
        with tempfile.TemporaryDirectory() as d:
            data_dir = Path(d)
            exe = rt.binary_path(data_dir)
            exe.parent.mkdir(parents=True, exist_ok=True)
            exe.write_text(fake)
            exe.chmod(0o755)
            env = dict(os.environ, ANIMUS_PLUGIN_DATA_DIR=str(data_dir))
            proc = subprocess.Popen(
                [sys.executable, str(ROOT / "login.py")],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                env=env,
            )
            events = []
            errors = []

            def read_events():
                try:
                    for line in proc.stdout:
                        if line.strip():
                            events.append(json.loads(line))
                except Exception as exc:
                    errors.append(str(exc))

            reader = threading.Thread(target=read_events)
            reader.start()
            proc.stdin.write(json.dumps({
                "fields": {"uin": "10001", "sign_token": "sign"},
                "settings": {},
            }) + "\n")
            proc.stdin.flush()
            reader.join(15)
            if reader.is_alive():
                proc.kill()
                proc.wait(timeout=5)
                self.fail(f"login command timed out; events={events} stderr={proc.stderr.read()}")
            proc.stdin.close()
            proc.wait(timeout=5)
            stderr = proc.stderr.read()
            proc.stdout.close()
            proc.stderr.close()
            self.assertEqual(errors, [])
            self.assertEqual(proc.returncode, 0, stderr)
            self.assertIn("qr", [event.get("type") for event in events])
            done = next(event for event in events if event.get("type") == "done")
            self.assertEqual(done["metadata"]["account_hint"], "10001")
            self.assertEqual(done["metadata"]["endpoint"], done["metadata"]["endpoint"])
            self.assertTrue(done["access_token"])
            self.assertTrue((data_dir / "config.json").exists())
            self.assertTrue((data_dir / "session-store.json").exists())
            (data_dir / "qrcode.png").write_bytes(b"png")
            logout = subprocess.run(
                [sys.executable, str(ROOT / "login.py"), "logout"],
                input="",
                text=True,
                capture_output=True,
                env=env,
                timeout=10,
            )
            self.assertEqual(logout.returncode, 0, logout.stderr)
            self.assertFalse((data_dir / "config.json").exists())
            self.assertFalse((data_dir / "session-store.json").exists())
            self.assertFalse((data_dir / "qrcode.png").exists())
            self.assertTrue(exe.exists())


if __name__ == "__main__":
    unittest.main()


class TestConnection(unittest.TestCase):
    def _serve(self, response):
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length", 0)))
                if self.headers.get("Authorization") != "Bearer test-secret":
                    self.send_error(401)
                    return
                body = json.dumps(response).encode()
                self.send_response(200)
                self.end_headers()
                self.wfile.write(body)

        server = HTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return f"http://127.0.0.1:{server.server_port}"

    def test_probe_binding(self):
        import connection
        one = connection.probe(
            "onebot11",
            self._serve({"status": "ok", "retcode": 0, "data": {"user_id": 10001, "nickname": "Ada"}}),
            "test-secret",
        )
        milky = connection.probe(
            "milky",
            self._serve({"status": "ok", "retcode": 0, "data": {"uin": 10001, "nickname": "Ada"}}),
            "test-secret",
        )
        self.assertEqual(one["uin"], milky["uin"])
        self.assertNotIn("test-secret", repr(one))
        self.assertEqual(one["operations"], milky["operations"])
        self.assertEqual(len(one["operations"]), 14)
        for name in ("history", "message", "reply", "react", "mark_read",
                     "recall", "announcements", "feed", "moods", "comment",
                     "comment_text"):
            self.assertIn(name, one["operations"])
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            rt.ensure_config(root, {"uin": "10001", "sign_token": "sign"}, {})
            previous = rt.read_config(root)
            with self.assertRaises(RuntimeError):
                rt.ensure_config(root, {"uin": "not-a-number", "sign_token": "sign"}, {})
            self.assertEqual(rt.read_config(root), previous)
