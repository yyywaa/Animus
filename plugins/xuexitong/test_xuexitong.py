"""Unit tests for the pure-stdlib Xuexitong plugin (unittest only, no third-party deps)."""

import datetime as dt
import json
import os
import sys
import tempfile
import unittest
import unittest.mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import aes_cbc  # noqa: E402
import auth_helper  # noqa: E402
import chaoxing  # noqa: E402
import server  # noqa: E402


class FakeResponse:
    def __init__(self, status, url, headers=None, body=b""):
        self.status = status
        self.code = status
        self._url = url
        self.headers = headers or {}
        self._body = body
        self._pos = 0

    def read(self, n=-1):
        if n is None or n < 0:
            data = self._body[self._pos :]
            self._pos = len(self._body)
            return data
        data = self._body[self._pos : self._pos + n]
        self._pos += len(data)
        return data

    def geturl(self):
        return self._url

    def close(self):
        pass


class FakeOpener:
    def __init__(self, factory):
        self.factory = factory
        self.requests = []

    def open(self, req, timeout=None):
        self.requests.append(req)
        return self.factory(req)


class AesCbcTests(unittest.TestCase):
    def test_aes_cbc_nist_vector_and_chaoxing_roundtrip(self):
        key = bytes.fromhex("2b7e151628aed2a6abf7158809cf4f3c")
        iv = bytes.fromhex("000102030405060708090a0b0c0d0e0f")
        pt = bytes.fromhex("6bc1bee22e409f96e93d7e117393172a")
        expected = "7649abac8119b246cee98e9b12e9197d"
        self.assertEqual(aes_cbc.aes_cbc_encrypt(pt, key, iv).hex(), expected)
        self.assertEqual(aes_cbc.aes_cbc_decrypt(bytes.fromhex(expected), key, iv), pt)

        xxt_key = b"u2oh6Vu^HWe4_AES"
        xxt_iv = b"u2oh6Vu^HWe4_AES"
        encrypted = aes_cbc.aes_cbc_encrypt_b64("13800138000", xxt_key, xxt_iv)
        self.assertEqual(
            aes_cbc.aes_cbc_decrypt_b64(encrypted, xxt_key, xxt_iv), "13800138000"
        )
        # PKCS#7: 11-byte plaintext pads to a 16-byte block -> 24 base64 chars.
        self.assertEqual(len(encrypted), 24)


class SessionExpiryTests(unittest.TestCase):
    def test_session_expiry_only_checks_redirect_not_body(self):
        client = chaoxing.ChaoxingClient("13800000000", "pw", cookies_json="[]")
        login_calls = []

        # A 200 OK page mentioning 用户登录 must NOT trigger re-login.
        base_url = "https://i.chaoxing.com/base"
        body = "<html><body>关于用户登录系统维护的通知</body></html>".encode("utf-8")
        client._opener = FakeOpener(
            lambda req: FakeResponse(200, req.full_url, {}, body)
        )
        client.login = lambda: (login_calls.append(1) or {"ok": True})
        resp = client._request("GET", base_url)
        self.assertIn("用户登录", resp.text)
        self.assertEqual(login_calls, [])

        # A 302 whose Location points to passport2.chaoxing.com/login MUST
        # trigger exactly one re-login and retry the original request.
        hits = {"n": 0}

        def redirect_factory(req):
            if req.full_url == base_url:
                hits["n"] += 1
                if hits["n"] == 1:
                    return FakeResponse(
                        302,
                        req.full_url,
                        {
                            "Location": "https://passport2.chaoxing.com/login?refer=https%3A%2F%2Fi.chaoxing.com"
                        },
                        b"",
                    )
                return FakeResponse(200, req.full_url, {}, b"<html>ok</html>")
            return FakeResponse(404, req.full_url, {}, b"")

        client._opener = FakeOpener(redirect_factory)
        client.login = lambda: (login_calls.append(2) or {"ok": True})
        resp = client._request("GET", base_url)
        self.assertEqual(resp.text, "<html>ok</html>")
        self.assertEqual(len(login_calls), 1)
        self.assertEqual(hits["n"], 2)


class PathSafetyTests(unittest.TestCase):
    def test_resolve_safe_output_path_blocks_traversal(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = os.path.realpath(os.path.join(tmp, "downloads"))
            outside = os.path.realpath(os.path.join(tmp, "outside"))
            os.makedirs(base)
            os.makedirs(outside)
            os.symlink(outside, os.path.join(base, "link"))

            with self.assertRaises(ValueError):
                chaoxing.resolve_safe_output_path(base, "../evil.pdf")
            with self.assertRaises(ValueError):
                chaoxing.resolve_safe_output_path(base, "/etc/passwd")
            with self.assertRaises(ValueError):
                chaoxing.resolve_safe_output_path(base, "link/escape.pdf")
            with self.assertRaises(ValueError):
                chaoxing.resolve_safe_output_path(base, "report.pdf", "../escape")

            nested = chaoxing.resolve_safe_output_path(base, "sub/report.pdf")
            self.assertEqual(nested, os.path.join(base, "sub", "report.pdf"))
            self.assertTrue(nested.startswith(base + os.sep))
            with_sub_dir = chaoxing.resolve_safe_output_path(
                base, "report.pdf", "sub"
            )
            self.assertEqual(with_sub_dir, os.path.join(base, "sub", "report.pdf"))

    def test_sanitize_filename(self):
        self.assertEqual(chaoxing.sanitize_filename("a/b:c?.pdf"), "a_b_c_.pdf")
        self.assertEqual(chaoxing.sanitize_filename("   "), "download.bin")


class DownloadTests(unittest.TestCase):
    def test_download_antispider_raises_without_bypass(self):
        with tempfile.TemporaryDirectory() as tmp:
            client = chaoxing.ChaoxingClient(
                "13800000000", "pw", cookies_json="[]", download_dir=tmp
            )

            def factory(req):
                self.assertIn("downloadData", req.full_url)
                return FakeResponse(
                    302,
                    req.full_url,
                    {"Location": "https://mooc1.chaoxing.com/antispiderShowVerify.ac"},
                    b"",
                )

            client._opener = FakeOpener(factory)
            course = {"courseid": "1", "clazzid": "2", "cpi": "3", "name": "C"}
            with self.assertRaises(chaoxing.AntispiderError) as ctx:
                client.download_material(course, 42)
            self.assertIn("9010", str(ctx.exception))
            self.assertEqual(os.listdir(tmp), [])


class ParserTests(unittest.TestCase):
    def test_parsers_and_ics_builder(self):
        courses_html = (
            '<a href="stucoursemiddle?courseid=1001&clazzid=2002&cpi=3">'
            '<span class="course-name" title="高等数学"></span>'
            '<p class="line2 color3" title="张老师"></p></a>'
            '<a href="stucoursemiddle?courseid=1001&clazzid=2002&cpi=3">dup</a>'
        )
        courses = chaoxing.parse_courses(courses_html)
        self.assertEqual(len(courses), 1)
        self.assertEqual(
            courses[0],
            {
                "name": "高等数学",
                "teacher": "张老师",
                "courseid": "1001",
                "clazzid": "2002",
                "cpi": "3",
            },
        )

        materials_html = (
            "<dt onclick=\"toOpen('%E8%AF%BE%E4%BB%B6.pdf','pdf',123,'fid',"
            "'x','y',1,2,'','ENC123')\"></dt>"
        )
        materials = chaoxing.parse_materials(materials_html)
        self.assertEqual(
            materials,
            [{"type": "pdf", "name": "课件.pdf", "data_id": 123, "enc": "ENC123"}],
        )

        hw_html = (
            "<div class=\"progress\"><span>1/3</span></div></div>"
            '<li onclick="goTask(this);" data="https://mooc1.chaoxing.com/task%3Fx%3D1">'
            '<p class="overHidden2 fl">作业一</p>'
            '<p class="status fl">待提交</p></li>'
        )
        hw = chaoxing.parse_homework_list(hw_html)
        self.assertEqual(hw["progress"], (1, 3))
        self.assertEqual(
            hw["items"],
            [
                {
                    "index": 1,
                    "title": "作业一",
                    "status": "待提交",
                    "url": "https://mooc1.chaoxing.com/task?x=1",
                }
            ],
        )

        detail_html = (
            "<html><body>作业详情 实验4 整体调试 题量: 1 满分: 100 "
            "作答时间: 06-21 18:51 至 07-01 18:51 智能分析 68 分</body></html>"
        )
        detail = chaoxing.parse_homework_detail(detail_html)
        self.assertEqual(detail["title"], "实验4 整体调试")
        self.assertEqual(detail["question_count"], 1)
        self.assertEqual(detail["full_score"], 100)
        self.assertEqual(detail["start_time"], "06-21 18:51")
        self.assertEqual(detail["deadline"], "07-01 18:51")
        self.assertEqual(detail["score"], "68")

        exams_html = (
            '<tr class="dataTr"><td>1</td><td>数学考试</td>'
            "<td>2024-06-20 09:00 至 2024-06-20 11:00</td>"
            "<td>120分钟</td><td>未开始</td><td>未作答</td><td></td><td>线上</td>"
            "<td>闭卷</td></tr>"
        )
        exams = chaoxing.parse_exams(exams_html)
        self.assertEqual(len(exams), 1)
        self.assertEqual(exams[0]["name"], "数学考试")
        self.assertEqual(exams[0]["start"], "2024-06-20 09:00")
        self.assertEqual(exams[0]["end"], "2024-06-20 11:00")
        self.assertEqual(exams[0]["duration"], "120分钟")
        self.assertEqual(exams[0]["status"], "未开始")

        chapters_html = (
            "已完成任务点: <span>2</span>/5"
            '<div class="catalog_num fl"><span><i><em class="x">1</em></i></span></div>'
            '<div class="catalog_name newCatalog_name"><a class="clicktitle">'
            '<span title="第一章"></span></a></div>'
            '<div class="chapter_item" title="1.1 小节">'
            '<span class="catalog_sbar">1.1</span>'
            '<span class="catalog_task"><i class="icon_yiwanc"></i></span>'
            "</div></li>"
        )
        chapters = chaoxing.parse_chapters(chapters_html)
        self.assertEqual(chapters["progress"], (2, 5))
        self.assertIn((0, "1. 第一章"), chapters["nodes"])
        self.assertTrue(
            any(level == 1 and "1.1 小节" in text for level, text in chapters["nodes"])
        )

        first_monday = dt.datetime(
            2024, 9, 2, tzinfo=dt.timezone(dt.timedelta(hours=8))
        )
        schedule_data = {
            "curriculum": {
                "firstWeekDate": int(first_monday.timestamp() * 1000),
                "lessonTimeConfigArray": ["8:00-8:50", "8:55-9:40"],
            },
            "lessons": [
                {
                    "lessonId": "l1",
                    "name": "高等数学",
                    "location": "A101",
                    "teacherName": "张老师",
                    "dayOfWeek": 1,
                    "beginNumber": 1,
                    "length": 2,
                    "weeks": "1-2",
                }
            ],
        }
        ics = chaoxing.build_schedule_ics(schedule_data)
        self.assertIn("BEGIN:VCALENDAR", ics)
        self.assertIn("BEGIN:VEVENT", ics)
        self.assertIn("END:VCALENDAR", ics)
        self.assertIn("SUMMARY:高等数学", ics)
        self.assertIn("DTSTART:20240902T080000", ics)
        self.assertEqual(ics.count("BEGIN:VEVENT"), 2)

        cookie_json = json.dumps(
            [
                {
                    "name": "UID",
                    "value": "u1",
                    "domain": ".chaoxing.com",
                    "path": "/",
                    "secure": True,
                    "expires": None,
                }
            ]
        )
        c1 = chaoxing.ChaoxingClient("", "", cookies_json=cookie_json)
        exported = json.loads(c1.export_cookies_json())
        entry = next(item for item in exported if item["name"] == "UID")
        self.assertEqual(entry["value"], "u1")
        self.assertEqual(entry["domain"], ".chaoxing.com")
        self.assertEqual(entry["path"], "/")

        c2 = chaoxing.ChaoxingClient("", "", cookies_json=c1.export_cookies_json())
        exported2 = json.loads(c2.export_cookies_json())
        entry2 = next(item for item in exported2 if item["name"] == "UID")
        self.assertEqual(entry2["value"], "u1")
        self.assertEqual(entry2["domain"], ".chaoxing.com")
        self.assertEqual(entry2["path"], "/")


if __name__ == "__main__":
    unittest.main()


class Task6PluginTests(unittest.TestCase):
    def test_manifest_schema_and_tool_permissions_match_server(self):
        manifest_path = os.path.join(
            os.path.dirname(os.path.abspath(__file__)), "manifest.json"
        )
        with open(manifest_path, encoding="utf-8") as fh:
            manifest = json.load(fh)
        self.assertEqual(manifest["id"], "xuexitong")
        self.assertEqual(manifest["auth"]["kind"], "credentials")
        self.assertEqual(
            manifest["auth"]["verify_command"], ["python3", "auth_helper.py"]
        )
        self.assertNotIn("login", manifest["tool_permissions"])

        server_names = [tool["name"] for tool in server.TOOLS]
        self.assertEqual(len(server_names), 15)
        self.assertNotIn("login", server_names)
        self.assertEqual(len(set(server_names)), 15)
        self.assertEqual(len(manifest["tool_permissions"]), 15)
        for name in server_names:
            self.assertIn(manifest["tool_permissions"].get(name), ("read", "download"))

        perms = {p["key"]: p for p in manifest["permissions"]}
        self.assertTrue(perms["read"]["default"])
        self.assertFalse(perms["download"]["default"])
        self.assertEqual(manifest["mcp"]["env"]["ANIMUS_XXT_PHONE"], "${auth.secret.phone}")
        self.assertEqual(manifest["mcp"]["env"]["ANIMUS_XXT_COOKIES"], "${auth.secret.cookies_json}")
        self.assertEqual(
            manifest["mcp"]["env"]["ANIMUS_XXT_DOWNLOAD_DIR"], "${settings.download_dir}"
        )

    def test_auth_helper_handle_payload_success_and_error(self):
        class StubClient:
            def __init__(self, phone, password):
                self.phone = phone
                self.password = password

            def login(self):
                return {"ok": True, "status": True}

            def fetch_profile(self):
                return {
                    "name": "张三",
                    "school": "长沙理工大学",
                    "uid": "1",
                    "fid": "2",
                }

            def export_cookies_json(self):
                return json.dumps(
                    [
                        {
                            "name": "UID",
                            "value": "cookie-u1",
                            "domain": ".chaoxing.com",
                            "path": "/",
                        }
                    ]
                )

        ok = auth_helper.handle_login_payload(
            {"fields": {"phone": "138", "password": "pw"}},
            client_factory=StubClient,
        )
        self.assertTrue(ok["ok"])
        self.assertEqual(ok["account_hint"], "张三 · 长沙理工大学")
        self.assertIn("cookies_json", ok["secrets"])
        self.assertIn("cookie-u1", ok["secrets"]["cookies_json"])
        self.assertEqual(ok["secrets"]["phone"], "138")
        self.assertEqual(ok["metadata"]["uid"], "1")
        self.assertEqual(ok["metadata"]["fid"], "2")

        class FailingClient(StubClient):
            def login(self):
                return {"ok": False, "message": "bad password super-secret-pw-9"}

        failed = auth_helper.handle_login_payload(
            {"fields": {"phone": "138", "password": "super-secret-pw-9"}},
            client_factory=FailingClient,
        )
        self.assertFalse(failed["ok"])
        self.assertNotIn("super-secret-pw-9", failed["error"])
        self.assertNotIn("pw", failed["error"])

    def test_mcp_server_jsonrpc_handshake_and_tool_call(self):
        init = server.handle_request(
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}
        )
        self.assertEqual(init["protocolVersion"], "2024-11-05")
        self.assertIn("tools", init["capabilities"])

        listed = server.handle_request(
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}
        )
        names = [tool["name"] for tool in listed["tools"]]
        self.assertEqual(len(names), 15)
        self.assertNotIn("login", names)

        class StubToolClient:
            def fetch_profile(self):
                return {"name": "张三", "school": "长沙理工大学"}

        called = server.handle_request(
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "get_profile", "arguments": {}},
            },
            client=StubToolClient(),
        )
        self.assertNotIn("isError", called)
        self.assertIn("张三", called["content"][0]["text"])

        with unittest.mock.patch.dict(
            os.environ,
            {
                "ANIMUS_XXT_PHONE": "",
                "ANIMUS_XXT_PASSWORD": "",
                "ANIMUS_XXT_COOKIES": "",
                "ANIMUS_XXT_DOWNLOAD_DIR": "",
            },
            clear=False,
        ):
            unauthenticated = server.handle_request(
                {
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "tools/call",
                    "params": {"name": "get_profile", "arguments": {}},
                }
            )
        self.assertTrue(unauthenticated.get("isError"))
        self.assertEqual(
            unauthenticated["content"][0]["text"],
            "Not signed in. Sign in from Plugin Center first.",
        )
