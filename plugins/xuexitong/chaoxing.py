"""Pure-stdlib Chaoxing (Xuexitong) read-only HTTP client and pure parsers.

Security boundaries:
- Credentials and session cookies live only in this process's memory.
  No ``config.json`` is read and no cookie file is written to disk.
- Session expiry is detected exclusively from HTTP redirects / final URLs
  pointing at ``passport2.chaoxing.com/login``; response body text is never
  substring-matched for login state.
- Downloads and .ics exports are restricted to ``download_dir`` through
  filename sanitization plus ``os.path.realpath`` prefix checks.
"""

from __future__ import annotations

import datetime as dt
import html as html_mod
import http.cookiejar
import json
import os
import re
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass

import aes_cbc

DEFAULT_DOWNLOAD_DIR = "~/Downloads/animus-xuexitong"
MAX_RESPONSE_BYTES = 8 * 1024 * 1024
MAX_DOWNLOAD_BYTES = 200 * 1024 * 1024
MAX_REDIRECTS = 5
DOWNLOAD_TIMEOUT = 120.0
CN_TZ = dt.timezone(dt.timedelta(hours=8))
UA = (
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 "
    "(KHTML, like Gecko) Chrome/118.0.0.0 Safari/537.36"
)

AES_KEY = AES_IV = b"u2oh6Vu^HWe4_AES"

URL_LOGIN = "https://passport2.chaoxing.com/fanyalogin"
URL_BASE = "https://i.chaoxing.com/base"
URL_SCHEDULE = "https://kb.chaoxing.com/pc/curriculum/getMyLessons"
URL_COURSELIST = "https://mooc2-ans.chaoxing.com/mooc2-ans/visit/courselistdata"
URL_STUMIDDLE = "https://mooc1.chaoxing.com/visit/stucoursemiddle"
URL_DATALIST = "https://mooc2-ans.chaoxing.com/mooc2-ans/coursedata/stu-datalist"
URL_DOWNLOAD = "https://mooc1.chaoxing.com/coursedata/downloadData"
URL_WORKLIST = "https://mooc1.chaoxing.com/mooc2/work/list"
URL_EXAMLIST = "https://mooc1-api.chaoxing.com/exam-ans/exam/test/examcode/examlist"
URL_CHAPTER = "https://mooc2-ans.chaoxing.com/mooc2-ans/mycourse/studentcourse"
URL_NOTICELIST = "https://notice.chaoxing.com/pc/notice/getNoticeList"
URL_PAN_INDEX = "https://pan-yz.cldisk.com/pcuserpan/index"
URL_PAN_LIST = "https://pan-yz.cldisk.com/opt/listres"

ANTISPIDER_MESSAGE = (
    "触发学习通反爬拦截（9010）：下载被要求人机验证；"
    "本插件不会绕过验证码，请在浏览器中手动完成验证后重试。"
)


class ChaoxingError(RuntimeError):
    """Human-readable Chaoxing operation failure."""


class AntispiderError(ChaoxingError):
    """The download endpoint redirected to Chaoxing's anti-spider check."""


class _SessionExpired(Exception):
    pass


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


@dataclass
class HttpResponse:
    status: int
    url: str
    headers: object
    body: bytes

    @property
    def text(self) -> str:
        return self.body.decode("utf-8", errors="replace")

    def json(self):
        return json.loads(self.text)


def is_login_url(url: str) -> bool:
    """True only when *url* is Chaoxing's passport login page."""
    try:
        parts = urllib.parse.urlsplit(str(url or ""))
    except ValueError:
        return False
    host = (parts.hostname or "").lower()
    path = parts.path or ""
    return host == "passport2.chaoxing.com" and (
        path == "/login" or path.startswith("/login/")
    )


def _is_antispider_location(location: str) -> bool:
    return "antispider" in str(location or "").lower()


def _status_of(resp) -> int:
    value = getattr(resp, "status", None)
    if value is None:
        value = getattr(resp, "code", None)
    if value is None and hasattr(resp, "getcode"):
        try:
            value = resp.getcode()
        except Exception:
            value = None
    return int(value or 0)


def _headers_of(resp):
    headers = getattr(resp, "headers", None)
    if headers is not None:
        return headers
    if hasattr(resp, "info"):
        try:
            return resp.info()
        except Exception:
            pass
    return {}


def _header(headers, name: str):
    if headers is None:
        return None
    try:
        value = headers.get(name)
        if value is not None:
            return value
    except Exception:
        pass
    wanted = name.lower()
    try:
        for key, value in headers.items():
            if str(key).lower() == wanted:
                return value
    except Exception:
        pass
    return None


def _url_of(resp, fallback: str) -> str:
    if hasattr(resp, "geturl"):
        try:
            value = resp.geturl()
            if value:
                return value
        except Exception:
            pass
    return getattr(resp, "url", None) or fallback


def _close_of(resp) -> None:
    if hasattr(resp, "close"):
        try:
            resp.close()
        except Exception:
            pass


def _read_body(resp, limit: int = MAX_RESPONSE_BYTES) -> bytes:
    chunks = []
    total = 0
    while True:
        remaining = limit + 1 - total
        if remaining <= 0:
            raise ChaoxingError("Response too large")
        chunk = resp.read(min(65536, remaining))
        if not chunk:
            break
        chunks.append(chunk)
        total += len(chunk)
        if total > limit:
            raise ChaoxingError("Response too large")
    return b"".join(chunks)


def strip_tags(text: str) -> str:
    text = re.sub(r"<script[\s\S]*?</script>|<style[\s\S]*?</style>", " ", str(text))
    text = re.sub(r"<[^>]+>", " ", text)
    return html_mod.unescape(" ".join(text.split()))


def hidden_value(page_html: str, input_id: str) -> str:
    pattern = r'id="%s"[^>]*value="([^"]*)"' % re.escape(input_id)
    m = re.search(pattern, page_html) or re.search(
        r'value="([^"]*)"[^>]*id="%s"' % re.escape(input_id), page_html
    )
    return m.group(1) if m else ""


def sanitize_filename(name: str) -> str:
    """Turn a server/caller file name into a single safe path component."""
    text = str(name or "").strip().strip(".").replace("..", "_")
    text = re.sub(r'[\\/:*?"<>|\x00-\x1f]', "_", text)
    text = " ".join(text.split())
    return (text or "download.bin")[:120]


def _relative_parts(raw: str, *, allow_empty: bool) -> list[str]:
    if raw is None:
        return []
    if "\x00" in raw:
        raise ValueError("path contains NUL byte")
    normalized = str(raw).replace("\\", "/")
    if os.path.isabs(str(raw)) or normalized.startswith("/"):
        raise ValueError("absolute paths are not allowed")
    if os.path.splitdrive(normalized)[0]:
        raise ValueError("drive-qualified paths are not allowed")
    parts: list[str] = []
    for part in normalized.split("/"):
        if part in ("", "."):
            continue
        if part == "..":
            raise ValueError("path traversal is not allowed")
        safe = sanitize_filename(part)
        if not safe:
            raise ValueError("invalid path component")
        parts.append(safe)
    if not parts and not allow_empty:
        raise ValueError("file name is required")
    return parts


def resolve_safe_output_path(base_dir: str, filename: str, sub_dir: str = "") -> str:
    """Resolve an output path and guarantee it stays inside *base_dir*.

    Rejects absolute paths, ``..`` traversal and symlink escapes.
    """
    if base_dir is None or not str(base_dir).strip():
        raise ValueError("download_dir is required")
    base = os.path.realpath(os.path.expanduser(str(base_dir)))
    sub_parts = _relative_parts(sub_dir, allow_empty=True)
    file_parts = _relative_parts(filename, allow_empty=False)
    candidate = os.path.realpath(os.path.join(base, *sub_parts, *file_parts))
    if candidate == base or not candidate.startswith(base + os.sep):
        raise ValueError("output path escapes the download directory")
    return candidate


def week_in_schedule(weeks_str: str, week: int) -> bool:
    for part in str(weeks_str or "").split(","):
        part = part.strip()
        if "-" in part:
            a, _, b = part.partition("-")
            if a.strip().isdigit() and b.strip().isdigit() and int(a) <= week <= int(b):
                return True
        elif part.isdigit() and int(part) == week:
            return True
    return False


def expand_weeks(weeks_str: str) -> list[int]:
    weeks: list[int] = []
    for part in str(weeks_str or "").split(","):
        part = part.strip()
        if "-" in part:
            a, _, b = part.partition("-")
            if a.strip().isdigit() and b.strip().isdigit():
                weeks.extend(range(int(a), int(b) + 1))
        elif part.isdigit():
            weeks.append(int(part))
    return sorted(set(weeks))


def compress_weeks(weeks) -> str:
    out: list[str] = []
    start = prev = None
    for w in sorted({int(x) for x in weeks}):
        if prev is not None and w == prev + 1:
            out[-1] = f"{start}-{w}"
        else:
            start = w
            out.append(str(w))
        prev = w
    return ",".join(out)


def ms_to_date(ms) -> dt.date:
    return dt.datetime.fromtimestamp(int(ms) / 1000, tz=CN_TZ).date()


def parse_section_times(config_array) -> list[tuple[dt.time, dt.time]]:
    out = []
    for item in config_array or []:
        m = re.match(r"(\d{1,2}):(\d{2})-(\d{1,2}):(\d{2})", str(item).strip())
        if m:
            h1, m1, h2, m2 = map(int, m.groups())
            out.append((dt.time(h1, m1), dt.time(h2, m2)))
    return out


def parse_courses(html: str) -> list[dict]:
    courses, seen = [], set()
    for m in re.finditer(r"stucoursemiddle\?courseid=(\d+)&clazzid=(\d+)&cpi=(\d+)", html):
        cid, clazz, cpi = m.groups()
        if (cid, clazz, cpi) in seen:
            continue
        seen.add((cid, clazz, cpi))
        seg = html[m.end() : m.end() + 2500]
        nm = re.search(r'course-name[^>]*title="([^"]+)"', seg)
        teacher = ""
        tp = re.search(r'<p class="line2 color3"[^>]*title="([^"]+)"', seg)
        if tp:
            teacher = tp.group(1).strip()
        else:
            for pm in re.finditer(r'<p class="overHidden2"[^>]*>([^<]{2,15})</p>', seg):
                text = pm.group(1).strip()
                if text and text != (nm.group(1) if nm else ""):
                    teacher = text
                    break
        courses.append(
            {
                "name": html_mod.unescape(nm.group(1)) if nm else "?",
                "teacher": html_mod.unescape(teacher),
                "courseid": cid,
                "clazzid": clazz,
                "cpi": cpi,
            }
        )
    return courses


def parse_materials(html: str) -> list[dict]:
    items = []
    pattern = (
        r"<dt onclick=\"toOpen\('([^']*)','([^']*)',(\d+),'([^']*)',\s*"
        r"'([^']*)','([^']*)',([^,]+),([^,]+),'([^']*)','([^']*)'"
    )
    for m in re.finditer(pattern, html):
        raw_name, dtype, dataid, enc = m.group(1), m.group(2), m.group(3), m.group(10)
        items.append(
            {
                "type": dtype,
                "name": urllib.parse.unquote(raw_name),
                "data_id": int(dataid),
                "enc": enc,
            }
        )
    return items


def parse_cd_filename(content_disposition: str) -> str:
    m = re.search(r"filename\*=(?:UTF-8|utf-8)''([^;]+)", content_disposition or "")
    if not m:
        m = re.search(r'filename="?([^";]+)"?', content_disposition or "")
    if not m:
        return ""
    raw = m.group(1).strip()
    try:
        return raw.encode("latin-1").decode("utf-8")
    except (UnicodeEncodeError, UnicodeDecodeError):
        return urllib.parse.unquote(raw)


def parse_homework_list(html: str) -> dict:
    progress = None
    m_prog = re.search(r"<span>(\d+)/(\d+)</span>\s*</div>\s*</div>", html)
    if m_prog:
        progress = (int(m_prog.group(1)), int(m_prog.group(2)))
    found = re.findall(
        r'<li onclick="goTask\(this\);" data="([^"]+)"[\s\S]*?'
        r'<p class="overHidden2 fl">([^<]+)</p>[\s\S]*?'
        r'<p class="status fl">([^<]*)</p>',
        html,
    )
    items = [
        {
            "index": i + 1,
            "title": title.strip(),
            "status": status.strip(),
            "url": urllib.parse.unquote(url),
        }
        for i, (url, title, status) in enumerate(found)
    ]
    return {"progress": progress, "items": items}


def parse_homework_detail(html: str) -> dict:
    text = strip_tags(html)
    out = {
        "title": None,
        "question_count": None,
        "full_score": None,
        "start_time": None,
        "deadline": None,
        "score": None,
    }
    m = re.search(r"题量[:：]", text)
    if m:
        head = text[: m.start()]
        k = head.rfind("作业详情")
        if k >= 0:
            title = head[k + 4 :].strip()
            if title:
                out["title"] = title
    m = re.search(r"题量[:：]\s*(\d+)", text)
    if m:
        out["question_count"] = int(m.group(1))
    m = re.search(r"满分[:：]\s*(\d+)", text)
    if m:
        out["full_score"] = int(m.group(1))
    m = re.search(
        r"作答时间[:：]\s*(\d{1,2}-\d{1,2}\s+\d{1,2}:\d{2})\s*至\s*"
        r"(\d{1,2}-\d{1,2}\s+\d{1,2}:\d{2})",
        text,
    )
    if m:
        out["start_time"], out["deadline"] = m.group(1), m.group(2)
    m = re.search(r"智能分析\s*(\d+(?:\.\d+)?)\s*分", text) or re.search(
        r"(?:得分|总评|成绩|批阅)[:：]?\s*(\d+(?:\.\d+)?)\s*分", text
    )
    if m:
        out["score"] = m.group(1)
    return out


def _cell_text(fragment: str) -> str:
    return html_mod.unescape(re.sub(r"<[^>]+>", "", fragment)).strip()


def _normalize_exam_time(raw_date: str, raw_time: str) -> str:
    try:
        y, mo, d = (int(x) for x in raw_date.split("-"))
        h, mi = (int(x) for x in raw_time.split(":"))
        return f"{y:04d}-{mo:02d}-{d:02d} {h:02d}:{mi:02d}"
    except Exception:
        return ""


def parse_exams(html: str) -> list[dict]:
    rows = []
    for row in re.findall(r'<tr[^>]*class="dataTr"[^>]*>([\s\S]*?)</tr>', html):
        tds = [
            _cell_text(td)
            for td in re.findall(r"<td[^>]*>([\s\S]*?)</td>", row)
        ]
        if len(tds) < 8:
            continue
        time_s = tds[2]
        m = re.search(r"(\d{4}-\d{2}-\d{2})\s+(\d{1,2}:\d{2})", time_s)
        e = re.search(r"至\s*(\d{4}-\d{2}-\d{2})\s+(\d{1,2}:\d{2})", time_s)
        start = _normalize_exam_time(m.group(1), m.group(2)) if m else ""
        end = _normalize_exam_time(e.group(1), e.group(2)) if e else ""
        duration = tds[3]
        answer = tds[5]
        rows.append(
            {
                "name": tds[1],
                "time": time_s,
                "start": start,
                "end": end,
                "duration": duration,
                "durationMin": duration,
                "status": tds[4],
                "answer": answer,
                "answer_status": answer,
                "score": tds[6],
                "mode": tds[7],
            }
        )
    return rows


def parse_chapters(html: str) -> dict:
    progress = None
    m_prog = re.search(r"已完成任务点:\s*<span[^>]*>(\d+)</span>/(\d+)", html)
    if m_prog:
        progress = (int(m_prog.group(1)), int(m_prog.group(2)))
    chapter_titles = {}
    for m in re.finditer(
        r'<div class="catalog_num fl"><span><i><em[^>]*>(\d+)</em></i></span></div>\s*'
        r'<div class="catalog_name newCatalog_name"[^>]*>\s*<a class="clicktitle">\s*'
        r'<span title="([^"]*)"',
        html,
    ):
        chapter_titles[m.start()] = (m.group(1), html_mod.unescape(m.group(2)))
    sections = []
    for m in re.finditer(r'<div class="chapter_item"[^>]*title="([^"]*)"', html):
        seg = html[m.start() : m.start() + 2200]
        end = seg.find("</li>")
        seg = seg[:end] if end > 0 else seg
        num = re.search(r'<span class="catalog_sbar">([\d.]+)</span>', seg)
        if not num:
            continue
        if "icon_yiwanc" in seg:
            status = "已完成"
        else:
            mp = re.search(r'<span class="catalog_points_yi">(\d+)</span>', seg)
            status = (
                f"{mp.group(1)}个待完成"
                if mp
                else ("未开放" if "暂未开放" in seg else "无任务点")
            )
        sections.append(
            (m.start(), num.group(1), html_mod.unescape(m.group(1)), status)
        )
    events = [
        (pos, 0, f"{num}. {title}") for pos, (num, title) in chapter_titles.items()
    ]
    events += [
        (pos, 1, f"   {num} {title} | {status}")
        for pos, num, title, status in sections
    ]
    nodes = [(lvl, text) for _, lvl, text in sorted(events)]
    return {"progress": progress, "nodes": nodes}


def nearest_datetime_for(month_day: str, today: dt.date) -> dt.datetime | None:
    m = re.match(r"(\d{1,2})-(\d{1,2})\s+(\d{1,2}):(\d{2})", str(month_day).strip())
    if not m:
        return None
    mo, d, hh, mm = map(int, m.groups())
    best = None
    for year in (today.year - 1, today.year, today.year + 1):
        try:
            cand = dt.datetime(year, mo, d, hh, mm)
        except ValueError:
            continue
        if best is None or abs((cand.date() - today).days) < abs(
            (best.date() - today).days
        ):
            best = cand
    return best


_DONE_MARKS = ("已完成", "已提交", "待批阅", "已批阅", "已批改")


def is_homework_pending(status: str) -> bool:
    s = (status or "").strip()
    return not any(mark in s for mark in _DONE_MARKS)


def escape_ics(text: str) -> str:
    return (
        str(text)
        .replace("\\", "\\\\")
        .replace(";", "\\;")
        .replace(",", "\\,")
        .replace("\r\n", "\\n")
        .replace("\n", "\\n")
        .replace("\r", "\\n")
    )


def build_schedule_ics(schedule_data: dict, cal_name: str = "课表") -> str:
    curriculum = (schedule_data or {}).get("curriculum") or {}
    lessons = (schedule_data or {}).get("lessons") or []
    first = curriculum.get("firstWeekDate") or curriculum.get("firstWeekDateReal")
    if not first:
        raise ChaoxingError("课表缺少 firstWeekDate，无法确定学期起始日期")
    first_monday = ms_to_date(first)
    section_times = parse_section_times(curriculum.get("lessonTimeConfigArray"))
    if not section_times:
        raise ChaoxingError("课表缺少 lessonTimeConfigArray（节次时间表）")
    lines = [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//Animus//xuexitong//CN",
        f"X-WR-CALNAME:{escape_ics(cal_name)}",
    ]
    for les in lessons:
        try:
            begin = int(les.get("beginNumber") or 1)
            length = int(les.get("length") or 1)
            dow = int(les.get("dayOfWeek") or 1)
        except (TypeError, ValueError):
            continue
        if begin < 1 or begin > len(section_times) or not 1 <= dow <= 7:
            continue
        start_t = section_times[begin - 1][0]
        end_t = section_times[min(begin + length - 2, len(section_times) - 1)][1]
        name = les.get("name") or les.get("displayCourseName") or "课程"
        where = les.get("location") or les.get("onlineLocation") or "待定"
        for w in expand_weeks(les.get("weeks")):
            day = first_monday + dt.timedelta(days=(w - 1) * 7 + dow - 1)
            uid = f"{les.get('lessonId') or 'lesson'}-{begin}-{w}@animus-xuexitong"
            lines += [
                "BEGIN:VEVENT",
                f"UID:{uid}",
                f"SUMMARY:{escape_ics(name)}",
                f"DTSTART:{day:%Y%m%d}T{start_t:%H%M}00",
                f"DTEND:{day:%Y%m%d}T{end_t:%H%M}00",
                f"LOCATION:{escape_ics(where)}",
                f"DESCRIPTION:{escape_ics(les.get('teacherName') or '')} "
                f"第{begin}-{begin + length - 1}节 第{w}周",
                "BEGIN:VALARM",
                "TRIGGER:-PT30M",
                "ACTION:DISPLAY",
                "DESCRIPTION:30分钟后上课",
                "END:VALARM",
                "END:VEVENT",
            ]
    lines.append("END:VCALENDAR")
    return "\r\n".join(lines)


class ChaoxingClient:
    def __init__(
        self,
        phone: str,
        password: str,
        cookies_json: str = "",
        download_dir: str = "",
        timeout: float = 20.0,
        opener=None,
    ):
        self._phone = (phone or "").strip()
        self._password = password or ""
        self._download_dir = (
            os.path.expanduser(download_dir)
            if str(download_dir or "").strip()
            else os.path.expanduser(DEFAULT_DOWNLOAD_DIR)
        )
        self.timeout = float(timeout or 20.0)
        self._jar = http.cookiejar.CookieJar()
        self._load_cookies(cookies_json)
        self._opener = opener or urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(self._jar), NoRedirect()
        )

    # ---------------- cookies / login ----------------

    def _load_cookies(self, cookies_json: str) -> None:
        if not cookies_json or not str(cookies_json).strip():
            return
        try:
            data = json.loads(cookies_json)
        except Exception:
            return
        if isinstance(data, dict):
            data = [
                {"name": name, "value": value, "domain": ".chaoxing.com", "path": "/"}
                for name, value in data.items()
            ]
        if not isinstance(data, list):
            return
        for item in data:
            if not isinstance(item, dict) or not item.get("name"):
                continue
            domain = str(item.get("domain") or "")
            path = str(item.get("path") or "/")
            expires = item.get("expires")
            try:
                expires = int(expires) if expires is not None else None
            except (TypeError, ValueError):
                expires = None
            try:
                cookie = http.cookiejar.Cookie(
                    version=0,
                    name=str(item["name"]),
                    value=str(item.get("value") or ""),
                    port=None,
                    port_specified=False,
                    domain=domain,
                    domain_specified=bool(domain),
                    domain_initial_dot=domain.startswith("."),
                    path=path,
                    path_specified=bool(path),
                    secure=bool(item.get("secure", False)),
                    expires=expires,
                    discard=expires is None,
                    comment=None,
                    comment_url=None,
                    rest={},
                    rfc2109=False,
                )
                self._jar.set_cookie(cookie)
            except Exception:
                continue

    def export_cookies_json(self) -> str:
        cookies = []
        for cookie in self._jar:
            cookies.append(
                {
                    "name": cookie.name,
                    "value": cookie.value,
                    "domain": cookie.domain,
                    "path": cookie.path,
                    "secure": bool(cookie.secure),
                    "expires": cookie.expires,
                }
            )
        return json.dumps(cookies, ensure_ascii=False)

    def login(self) -> dict:
        if not self._phone or not self._password:
            return {"ok": False, "status": False, "message": "Missing phone or password"}
        self._jar.clear()
        form = urllib.parse.urlencode(
            {
                "fid": "-1",
                "uname": aes_cbc.aes_cbc_encrypt_b64(self._phone, AES_KEY, AES_IV),
                "password": aes_cbc.aes_cbc_encrypt_b64(
                    self._password, AES_KEY, AES_IV
                ),
                "refer": "https%3A%2F%2Fi.chaoxing.com",
                "t": "true",
                "forbidotherlogin": "0",
                "validate": "",
                "doubleFactorLogin": "0",
                "independentId": "0",
            }
        ).encode("utf-8")
        headers = {
            "Content-Type": "application/x-www-form-urlencoded",
            "User-Agent": UA,
            "Referer": "https://passport2.chaoxing.com/",
        }
        try:
            resp = self._open_once(URL_LOGIN, "POST", form, headers, self.timeout)
        except Exception:
            return {"ok": False, "status": False, "message": "Login request failed"}
        try:
            status = _status_of(resp)
            body = _read_body(resp, MAX_RESPONSE_BYTES)
            if status < 200 or status >= 300:
                return {
                    "ok": False,
                    "status": False,
                    "message": f"Login failed (HTTP {status})",
                }
            data = json.loads(body.decode("utf-8", errors="replace"))
            ok = data.get("status") is True
            message = data.get("msg2") or (
                "Login successful" if ok else "Login failed"
            )
            return {"ok": ok, "status": ok, "message": str(message)}
        except Exception:
            return {"ok": False, "status": False, "message": "Login response was invalid"}
        finally:
            _close_of(resp)

    # ---------------- HTTP core ----------------

    def _open_once(self, url, method="GET", data=None, headers=None, timeout=None):
        req = urllib.request.Request(
            url, data=data, headers=headers or {}, method=method
        )
        try:
            return self._opener.open(
                req, timeout=timeout if timeout is not None else self.timeout
            )
        except urllib.error.HTTPError as exc:
            return exc

    @staticmethod
    def _encode_data(data):
        if data is None:
            return None
        if isinstance(data, bytes):
            return data
        if isinstance(data, str):
            return data.encode("utf-8")
        if isinstance(data, dict):
            return urllib.parse.urlencode(data, doseq=True).encode("utf-8")
        return bytes(data)

    def _follow(
        self,
        method: str,
        url: str,
        data=None,
        headers=None,
        timeout=None,
        allow_redirects: bool = True,
        max_redirects: int = MAX_REDIRECTS,
    ) -> HttpResponse:
        current_url = url
        current_method = method.upper()
        current_data = self._encode_data(data)
        current_headers = dict(headers or {})
        current_headers.setdefault("User-Agent", UA)
        redirects = 0
        while True:
            resp = self._open_once(
                current_url, current_method, current_data, current_headers, timeout
            )
            try:
                status = _status_of(resp)
                hdrs = _headers_of(resp)
                final_url = _url_of(resp, current_url)
                location = _header(hdrs, "Location")
                if status in (301, 302, 303, 307, 308) and location:
                    next_url = urllib.parse.urljoin(final_url, location)
                    if is_login_url(next_url):
                        raise _SessionExpired()
                    if not allow_redirects:
                        body = _read_body(resp, MAX_RESPONSE_BYTES)
                        return HttpResponse(status, final_url, hdrs, body)
                    if redirects >= max_redirects:
                        raise ChaoxingError("Too many redirects")
                    redirects += 1
                    if status == 303 or (
                        status in (301, 302) and current_method == "POST"
                    ):
                        current_method = "GET"
                        current_data = None
                        current_headers.pop("Content-Type", None)
                    current_url = next_url
                    continue
                if is_login_url(final_url) or is_login_url(current_url):
                    raise _SessionExpired()
                body = _read_body(resp, MAX_RESPONSE_BYTES)
                return HttpResponse(status, final_url, hdrs, body)
            finally:
                _close_of(resp)

    def _request(
        self,
        method: str,
        url: str,
        *,
        params=None,
        data=None,
        headers=None,
        timeout=None,
        allow_redirects: bool = True,
        max_redirects: int = MAX_REDIRECTS,
    ) -> HttpResponse:
        if params:
            query = urllib.parse.urlencode(params, doseq=True)
            url = f"{url}{'&' if '?' in url else '?'}{query}"
        relogin_attempted = False
        while True:
            try:
                return self._follow(
                    method,
                    url,
                    data=data,
                    headers=headers,
                    timeout=timeout,
                    allow_redirects=allow_redirects,
                    max_redirects=max_redirects,
                )
            except _SessionExpired:
                if relogin_attempted:
                    raise ChaoxingError(
                        "Session expired; sign in from Plugin Center first."
                    )
                relogin_attempted = True
                result = self.login()
                if not result.get("ok"):
                    raise ChaoxingError(
                        "Session expired and re-login failed: "
                        + str(result.get("message") or "unknown error")
                    )

    def _get(self, url: str, **kwargs) -> HttpResponse:
        return self._request("GET", url, **kwargs)

    def _post(self, url: str, **kwargs) -> HttpResponse:
        return self._request("POST", url, **kwargs)

    @staticmethod
    def _require_ok(resp: HttpResponse) -> None:
        if resp.status < 200 or resp.status >= 300:
            raise ChaoxingError(f"Request failed (HTTP {resp.status})")

    # ---------------- data operations ----------------

    def _extract_fid(self, base_html: str) -> str:
        m = re.search(r'"fid"\s*:\s*"?(\d+)"?', base_html) or re.search(
            r"var fid = '(\d+)'", base_html
        )
        return m.group(1) if m else ""

    def fetch_profile(self) -> dict:
        resp = self._get(URL_BASE)
        self._require_ok(resp)
        base = resp.text
        name = re.search(r'aria-label="账号：([^"<]{1,20})"', base) or re.search(
            r"账号：([^<\s]{1,20})", base
        )
        school = re.search(r'id="siteName"[^>]*title="([^"]+)"', base)
        uid = re.search(r"var uid =\s*'?(\d+)'?", base)
        fid = self._extract_fid(base)
        profile = {
            "name": html_mod.unescape(name.group(1)) if name else "?",
            "school": html_mod.unescape(school.group(1)) if school else "?",
            "uid": uid.group(1) if uid else "?",
            "fid": fid or "?",
        }
        try:
            sched = self._post(URL_SCHEDULE, data={})
            self._require_ok(sched)
            cur = (sched.json().get("data") or {}).get("curriculum") or {}
            if cur.get("userName"):
                profile["schoolYear"] = cur.get("schoolYear")
                profile["semester"] = cur.get("semester")
        except Exception:
            pass
        return profile

    def fetch_courses(self) -> list[dict]:
        base_resp = self._get(URL_BASE)
        self._require_ok(base_resp)
        fid = self._extract_fid(base_resp.text)
        if not fid:
            raise ChaoxingError("无法从 /base 页面解析 fid（登录态可能已失效）")
        resp = self._get(
            URL_COURSELIST,
            params={
                "courseType": 1,
                "courseFid": fid,
                "courseTeacherid": 0,
                "courseOrderBy": 0,
            },
        )
        self._require_ok(resp)
        return parse_courses(resp.text)

    def _resolve_course(self, course) -> dict:
        if isinstance(course, dict):
            if course.get("courseid") and course.get("clazzid") and course.get("cpi"):
                return course
            raise ChaoxingError("course object needs courseid, clazzid, cpi")
        keyword = str(course or "").strip()
        if not keyword:
            raise ChaoxingError("course is required")
        courses = self.fetch_courses()
        for c in courses:
            if keyword == c["name"]:
                return c
        for c in courses:
            if keyword in c["name"]:
                return c
        raise ChaoxingError(f"未找到包含「{keyword}」的课程")

    def _schedule_week(self, week) -> dict:
        data = {"week": int(week)} if week else {}
        resp = self._post(URL_SCHEDULE, data=data)
        self._require_ok(resp)
        payload = resp.json()
        if payload.get("result") != 1:
            raise ChaoxingError("课表接口返回失败: " + str(payload.get("msg")))
        body = payload.get("data") or {}
        return {
            "curriculum": body.get("curriculum") or {},
            "lessons": body.get("lessonArray") or [],
        }

    def fetch_schedule(self, week: int = 0) -> dict:
        if week and int(week) > 0:
            w = int(week)
            result = self._schedule_week(w)
            first = result["curriculum"].get("firstWeekDate") or result[
                "curriculum"
            ].get("firstWeekDateReal")
            if first:
                first_monday = ms_to_date(first)
                for les in result["lessons"]:
                    try:
                        dow = int(les.get("dayOfWeek") or 0)
                    except (TypeError, ValueError):
                        continue
                    if 1 <= dow <= 7:
                        day = first_monday + dt.timedelta(days=(w - 1) * 7 + dow - 1)
                        les["date"] = day.isoformat()
                        les["weekday"] = dow
            result["week"] = w
            return result
        base = self._schedule_week(None)
        cur = base["curriculum"]
        try:
            max_week = min(int(cur.get("maxWeek") or 25), 30)
        except (TypeError, ValueError):
            max_week = 25
        max_week = max(1, max_week)
        merged: dict[tuple, dict] = {}
        empty_streak = 0
        for w in range(1, max_week + 1):
            try:
                lessons = self._schedule_week(w)["lessons"]
            except ChaoxingError:
                raise
            if not lessons:
                empty_streak += 1
                if empty_streak >= 4:
                    break
                continue
            empty_streak = 0
            for les in lessons:
                key = (
                    les.get("lessonId"),
                    les.get("dayOfWeek"),
                    les.get("beginNumber"),
                    les.get("length"),
                    les.get("location") or "",
                    les.get("teacherName") or "",
                    les.get("name") or "",
                )
                if key in merged:
                    merged[key]["_weeknums"].append(w)
                else:
                    item = dict(les)
                    item["_weeknums"] = [w]
                    merged[key] = item
        for item in merged.values():
            item["weeks"] = compress_weeks(item.pop("_weeknums"))
        return {"curriculum": cur, "lessons": list(merged.values())}

    def fetch_materials(
        self, course, folder_data_id: int = 0, folder_enc: str = ""
    ) -> list[dict]:
        c = self._resolve_course(course)
        params = {
            "courseid": c["courseid"],
            "clazzid": c["clazzid"],
            "cpi": c["cpi"],
            "ut": "s",
        }
        if folder_data_id:
            params.update({"dataId": folder_data_id, "enc": folder_enc})
        resp = self._get(URL_DATALIST, params=params)
        self._require_ok(resp)
        return parse_materials(resp.text)

    def find_materials(self, course, keyword: str, max_depth: int = 2) -> list[dict]:
        c = self._resolve_course(course)
        kw = str(keyword or "").strip().casefold()
        if not kw:
            return []
        hits: list[dict] = []
        visited: set[tuple] = set()

        def walk(folder_id: int, enc: str, prefix: str, depth: int) -> None:
            if depth > max_depth or len(hits) >= 50:
                return
            key = (folder_id, enc)
            if key in visited:
                return
            visited.add(key)
            try:
                items = self.fetch_materials(c, folder_id, enc)
            except ChaoxingError:
                return
            for it in items:
                path = f"{prefix}{it['name']}"
                if kw in path.casefold() and len(hits) < 50:
                    hit = dict(it)
                    hit["path"] = path
                    hits.append(hit)
                if it["type"] == "afolder":
                    walk(it["data_id"], it["enc"], f"{path}/", depth + 1)

        walk(0, "", "", 1)
        return hits

    def _open_cdn(self, url: str, headers: dict, timeout: float):
        current_url = url
        redirects = 0
        while True:
            resp = self._open_once(current_url, "GET", None, headers, timeout)
            status = _status_of(resp)
            hdrs = _headers_of(resp)
            final_url = _url_of(resp, current_url)
            location = _header(hdrs, "Location")
            if status in (301, 302, 303, 307, 308) and location:
                next_url = urllib.parse.urljoin(final_url, location)
                _close_of(resp)
                if is_login_url(next_url):
                    raise _SessionExpired()
                if _is_antispider_location(next_url) or _is_antispider_location(
                    final_url
                ):
                    raise AntispiderError(ANTISPIDER_MESSAGE)
                if redirects >= MAX_REDIRECTS:
                    raise ChaoxingError("Too many redirects")
                redirects += 1
                current_url = next_url
                continue
            if is_login_url(final_url) or is_login_url(current_url):
                _close_of(resp)
                raise _SessionExpired()
            if _is_antispider_location(final_url):
                _close_of(resp)
                raise AntispiderError(ANTISPIDER_MESSAGE)
            return resp, final_url

    def _download_once(
        self,
        course: dict,
        data_id: int,
        filename: str,
        sub_dir: str,
    ) -> dict:
        early_path = None
        if filename:
            early_path = resolve_safe_output_path(
                self._download_dir, filename, sub_dir
            )
        resp = self._request(
            "GET",
            URL_DOWNLOAD,
            params={
                "dataId": data_id,
                "classId": course["clazzid"],
                "cpi": course["cpi"],
                "courseId": course["courseid"],
                "ut": "s",
            },
            headers={"Referer": "https://i.chaoxing.com/"},
            allow_redirects=False,
        )
        if resp.status in (301, 302, 303, 307, 308):
            location = _header(resp.headers, "Location") or ""
            if _is_antispider_location(location) or _is_antispider_location(resp.url):
                raise AntispiderError(ANTISPIDER_MESSAGE)
            if not location:
                raise ChaoxingError("下载接口未返回 CDN 地址")
            cdn = urllib.parse.urljoin(resp.url, location)
        elif resp.status == 200:
            raise ChaoxingError("下载接口未返回重定向 CDN 地址")
        else:
            raise ChaoxingError(f"下载接口返回 {resp.status}")
        stream_resp, _final_url = self._open_cdn(
            cdn,
            {"Referer": "https://pan-yz.chaoxing.com/", "User-Agent": UA},
            DOWNLOAD_TIMEOUT,
        )
        try:
            status = _status_of(stream_resp)
            if status != 200:
                body = b""
                try:
                    body = _read_body(stream_resp, 8192)
                except Exception:
                    body = b""
                text = body.decode("utf-8", errors="replace")
                if "9010" in text and "验证码" in text:
                    raise AntispiderError(ANTISPIDER_MESSAGE)
                raise ChaoxingError(f"CDN 下载失败 (HTTP {status})")
            hdrs = _headers_of(stream_resp)
            cd = _header(hdrs, "Content-Disposition") or ""
            fname = filename or parse_cd_filename(cd) or f"{data_id}.bin"
            dest = early_path or resolve_safe_output_path(
                self._download_dir, fname, sub_dir
            )
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            total = 0
            try:
                with open(dest, "wb") as fh:
                    while True:
                        chunk = stream_resp.read(65536)
                        if not chunk:
                            break
                        total += len(chunk)
                        if total > MAX_DOWNLOAD_BYTES:
                            raise ChaoxingError(
                                "Download exceeds the 200 MiB size limit"
                            )
                        fh.write(chunk)
            except Exception:
                try:
                    if os.path.exists(dest):
                        os.remove(dest)
                except OSError:
                    pass
                raise
            return {"path": dest, "size": total}
        finally:
            _close_of(stream_resp)

    def download_material(
        self, course, data_id: int, filename: str = "", sub_dir: str = ""
    ) -> dict:
        c = self._resolve_course(course)
        relogin_attempted = False
        while True:
            try:
                return self._download_once(c, int(data_id), filename, sub_dir)
            except _SessionExpired:
                if relogin_attempted:
                    raise ChaoxingError(
                        "Session expired; sign in from Plugin Center first."
                    )
                relogin_attempted = True
                result = self.login()
                if not result.get("ok"):
                    raise ChaoxingError(
                        "Session expired and re-login failed: "
                        + str(result.get("message") or "unknown error")
                    )

    def export_schedule_ics(
        self, filename: str = "课表.ics", sub_dir: str = ""
    ) -> dict:
        dest = resolve_safe_output_path(
            self._download_dir, filename or "课表.ics", sub_dir
        )
        schedule_data = self.fetch_schedule(0)
        content = build_schedule_ics(schedule_data)
        os.makedirs(os.path.dirname(dest), exist_ok=True)
        with open(dest, "w", encoding="utf-8", newline="") as fh:
            fh.write(content)
        return {
            "path": dest,
            "size": len(content.encode("utf-8")),
            "filename": os.path.basename(dest),
        }

    def _course_page(self, c: dict) -> str:
        resp = self._get(
            URL_STUMIDDLE,
            params={
                "courseid": c["courseid"],
                "clazzid": c["clazzid"],
                "cpi": c["cpi"],
                "ismooc2": 1,
                "v": 2,
            },
        )
        self._require_ok(resp)
        return resp.text

    def fetch_homework(self, course) -> dict:
        c = self._resolve_course(course)
        page = self._course_page(c)
        work_enc = hidden_value(page, "workEnc")
        openc = hidden_value(page, "openc")
        page_enc = hidden_value(page, "enc")
        if not work_enc:
            raise ChaoxingError("课程页未生成作业签名（workEnc），可能未开放作业功能")
        resp = self._get(
            URL_WORKLIST,
            params={
                "courseId": c["courseid"],
                "classId": c["clazzid"],
                "cpi": c["cpi"],
                "ut": "s",
                "openc": openc,
                "enc": work_enc,
                "t": int(time.time() * 1000),
                "stuenc": page_enc,
                "isdisplaytable": 2,
            },
        )
        self._require_ok(resp)
        html = resp.text
        if "没有此页面访问权限" in html:
            raise ChaoxingError("作业页签名校验失败（动态 enc），请稍后重试")
        return parse_homework_list(html)

    def fetch_homework_detail(self, course, index) -> dict:
        c = self._resolve_course(course)
        homework = self.fetch_homework(c)
        items = homework["items"]
        try:
            idx = int(index)
        except (TypeError, ValueError) as exc:
            raise ChaoxingError("index must be an integer") from exc
        if not 1 <= idx <= len(items):
            raise ChaoxingError(f"作业序号越界：该课程共 {len(items)} 份作业")
        item = items[idx - 1]
        url = str(item.get("url") or "")
        if not url.startswith("http"):
            raise ChaoxingError("该作业无详情链接（可能未开放）")
        resp = self._get(url)
        self._require_ok(resp)
        detail = parse_homework_detail(resp.text)
        detail["index"] = idx
        detail["status"] = item.get("status", "")
        if not detail.get("title"):
            detail["title"] = item.get("title")
        return detail

    def fetch_homework_deadlines(
        self, course: str = "", horizon_days: int = 90
    ) -> list[dict]:
        if course:
            courses = [self._resolve_course(course)]
        else:
            courses = self.fetch_courses()
        today = dt.datetime.now(CN_TZ).date()
        horizon = today + dt.timedelta(days=max(1, int(horizon_days)))
        rows: list[dict] = []
        for co in courses:
            try:
                hw = self.fetch_homework(co)
            except ChaoxingError:
                continue
            for it in hw["items"]:
                if not is_homework_pending(it.get("status", "")):
                    continue
                row = {
                    "course": co["name"],
                    "index": it.get("index"),
                    "title": it.get("title"),
                    "status": it.get("status") or "未知",
                    "deadline": None,
                    "deadline_at": None,
                    "overdue": False,
                }
                url = str(it.get("url") or "")
                if url.startswith("http"):
                    try:
                        resp = self._get(url)
                        self._require_ok(resp)
                        detail = parse_homework_detail(resp.text)
                        row["deadline"] = detail.get("deadline")
                        if detail.get("deadline"):
                            deadline_dt = nearest_datetime_for(
                                detail["deadline"], today
                            )
                            if deadline_dt:
                                row["deadline_at"] = deadline_dt.strftime(
                                    "%Y-%m-%d %H:%M"
                                )
                                row["overdue"] = deadline_dt.date() < today
                                row["_sort_dt"] = deadline_dt
                    except Exception:
                        pass
                rows.append(row)

        def sort_key(r: dict):
            value = r.get("_sort_dt")
            if value is None:
                return (2, dt.datetime.max)
            return (1 if value.date() < today else 0, value)

        rows.sort(key=sort_key)
        out: list[dict] = []
        for row in rows:
            deadline_dt = row.pop("_sort_dt", None)
            if deadline_dt is not None and deadline_dt.date() > horizon:
                continue
            out.append(row)
        return out

    def fetch_exams(self) -> list[dict]:
        resp = self._get(URL_EXAMLIST)
        self._require_ok(resp)
        return parse_exams(resp.text)

    def fetch_chapters(self, course) -> dict:
        c = self._resolve_course(course)
        page = self._course_page(c)
        page_enc = hidden_value(page, "enc")
        openc = hidden_value(page, "openc")
        resp = self._get(
            URL_CHAPTER,
            params={
                "courseid": c["courseid"],
                "clazzid": c["clazzid"],
                "cpi": c["cpi"],
                "enc": page_enc,
                "openc": openc,
                "fromMiddle": 1,
                "ut": "s",
                "t": int(time.time() * 1000),
            },
        )
        self._require_ok(resp)
        html = resp.text
        if "没有此页面访问权限" in html:
            raise ChaoxingError("章节页签名校验失败，请稍后重试")
        return parse_chapters(html)

    def fetch_progress_overview(self) -> list[dict]:
        courses = self.fetch_courses()
        out: list[dict] = []
        for co in courses:
            row = {
                "course": co["name"],
                "done": None,
                "total": None,
                "error": None,
            }
            try:
                data = self.fetch_chapters(co)
                if data.get("progress"):
                    row["done"], row["total"] = data["progress"]
                else:
                    row["error"] = "无进度数据"
            except Exception as exc:
                row["error"] = " ".join(str(exc).split())[:120]
            out.append(row)

        def sort_key(r: dict):
            if r["error"] or r["total"] is None:
                return (1, 0)
            return (0, -(r["total"] - r["done"]))

        out.sort(key=sort_key)
        return out

    def fetch_notices(
        self, unread_only: bool = False, limit: int = 20, keyword: str = ""
    ) -> list[dict]:
        kw = str(keyword or "").strip()
        try:
            wanted = max(1, min(int(limit or 20), 100))
        except (TypeError, ValueError):
            wanted = 20

        def matches(item: dict) -> bool:
            if unread_only and str(item.get("isread", "1")) != "0":
                return False
            if kw and kw not in (
                (item.get("title") or "") + (item.get("content") or "")
            ):
                return False
            return True

        items: list[dict] = []
        last_id = ""
        for _ in range(5):
            resp = self._post(
                URL_NOTICELIST,
                data={
                    "type": 0,
                    "notice_type": 0,
                    "lastValue": last_id,
                    "sort": 0,
                    "folderUUID": "",
                    "kw": "",
                    "startTime": "",
                    "endTime": "",
                    "gKw": "",
                    "gName": "",
                    "year": "",
                    "tag": "",
                    "fidsCode": "",
                    "filterSenderPuids": "",
                    "filterTags": "",
                },
            )
            self._require_ok(resp)
            payload = resp.json()
            if not payload.get("status"):
                raise ChaoxingError(
                    "通知接口返回失败: "
                    + str(payload.get("msg") or payload)[:120]
                )
            data = payload.get("notices") or {}
            page_items = data.get("list") or []
            items.extend(page_items)
            last_id = data.get("lastGetId") or ""
            hits = sum(1 for item in items if matches(item))
            if not page_items or data.get("lastPage") or hits >= wanted:
                break
        return [item for item in items if matches(item)][:wanted]

    def fetch_pan_files(self, folder_id: str = "") -> dict:
        index_resp = self._get(URL_PAN_INDEX)
        self._require_ok(index_resp)
        index = index_resp.text
        encstr = re.search(r'const\s+encstr\s*=\s*["\']([^"\']+)["\']', index)
        rootdir = re.search(r'const\s+rootdir\s*=\s*["\'](\d+)["\']', index)
        puid = re.search(r'const\s+currentPuid\s*=\s*["\'](\d+)["\']', index)
        if not (encstr and rootdir and puid):
            raise ChaoxingError("云盘首页解析失败（签名字段缺失）")
        parent = folder_id or rootdir.group(1)
        resp = self._get(
            URL_PAN_LIST,
            params={
                "puid": puid.group(1),
                "shareid": 0,
                "parentId": parent,
                "page": 1,
                "size": 100,
                "enc": encstr.group(1),
                "filterType": "",
                "orderField": "",
                "orderType": "",
            },
            headers={"Referer": URL_PAN_INDEX},
        )
        self._require_ok(resp)
        payload = resp.json()
        lst = payload.get("list") or []
        items = []
        for item in lst:
            if item.get("isfile"):
                size = item.get("filesize") or 0
                size_h = (
                    f"{size / 1048576:.1f}MB"
                    if size >= 1048576
                    else f"{size / 1024:.0f}KB"
                )
                items.append(
                    {
                        "kind": "file",
                        "name": item.get("name") or "?",
                        "size": size_h,
                        "id": str(item.get("id") or ""),
                    }
                )
            else:
                items.append(
                    {
                        "kind": "folder",
                        "name": item.get("name") or "?",
                        "size": None,
                        "id": str(item.get("id") or ""),
                    }
                )
        return {
            "where": "根目录" if not folder_id else f"文件夹 {folder_id}",
            "total": payload.get("totalCount", len(lst)),
            "items": items,
        }
