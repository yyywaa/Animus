import base64
import hashlib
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


class TestRuntime(unittest.TestCase):
    def test_runtime_platform_mapping_and_unsupported(self):
        self.assertEqual(rt.detect_platform("Linux", "x86_64"), "linux-x64")
        self.assertEqual(rt.detect_platform("Linux", "aarch64"), "linux-arm64")
        self.assertEqual(rt.detect_platform("Darwin", "arm64"), "darwin-arm64")
        self.assertEqual(rt.detect_platform("Windows", "AMD64"), "win32-x64")
        with self.assertRaises(RuntimeError):
            rt.detect_platform("Darwin", "x86_64")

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


if __name__ == "__main__":
    unittest.main()
