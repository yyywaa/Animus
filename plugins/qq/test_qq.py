import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import patch

ROOT = Path(__file__).parent
spec = importlib.util.spec_from_file_location("qq_plugin", ROOT / "server.py")
qq = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qq)


class Gateway(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls.append((self.path, body))
        if self.headers.get("Authorization") != "Bearer test-token":
            self.send_error(401)
            return
        result = {"status": "ok", "retcode": 0, "data": self.server.data}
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

    def run_tool(self, name, ok=True, **args):
        req = dict(tool="qq." + name, args=args, settings=self.config)
        p = subprocess.run([sys.executable, ROOT / "server.py"], input=json.dumps(req) + "\nY",
                           text=True, capture_output=True, timeout=5)
        self.assertNotIn("test-token", p.stdout + p.stderr)
        self.assertEqual(p.returncode == 0, ok, p.stderr)
        return json.loads(p.stdout.removeprefix("?")) if ok else p.stderr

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
        with patch.dict(qq.settings, self.config), patch.dict(os.environ), \
                patch("subprocess.run", side_effect=[None, subprocess.TimeoutExpired("stop", 8)]), \
                patch("builtins.open", return_value=tempfile.TemporaryFile()), \
                patch.object(qq, "milky", return_value={}), \
                patch.object(qq, "dispatch", return_value={"sent": 13}) as send:
            result = qq.managed_call("reply", {}, "hello")
            send.assert_called_once()
            self.assertEqual(result["sent"], 13)
            self.assertIn("Do not resend", result["warning"])

    def test_managed_shutdown_on_failure(self):
        with tempfile.TemporaryDirectory() as temp, patch.dict(qq.settings, self.config), \
                patch.dict(os.environ), patch("subprocess.run") as run, \
                patch("builtins.open", return_value=tempfile.TemporaryFile(dir=temp)), \
                patch.object(qq, "milky", return_value={}), \
                patch.object(qq, "dispatch", side_effect=qq.Failure("delivery unknown")):
            with self.assertRaisesRegex(qq.Failure, "delivery unknown"):
                qq.managed_call("reply", {}, "hello")
            self.assertEqual([c.args[0][2] for c in run.call_args_list], ["start", "stop"])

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


if __name__ == "__main__":
    unittest.main()
