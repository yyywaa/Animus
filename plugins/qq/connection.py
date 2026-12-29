"""Read-only probes for external OneBot 11 and Milky connections.

Probes never send messages, never mark anything read and never persist
credentials. A token only goes to the endpoint the user selected.
"""
import json
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

MAX_RESPONSE = 65536
TIMEOUT = 6

ONEBOT_OPERATIONS = ["contacts", "members", "send_text"]
MILKY_OPERATIONS = [
    "contacts", "members", "history", "message", "announcements",
    "send_text", "reply", "react", "mark_read", "recall",
]


class ProbeError(Exception):
    pass


class _NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


_OPENER = build_opener(ProxyHandler({}), _NoRedirect())


def _call(endpoint, path, token):
    base = endpoint.rstrip("/")
    parts = urlsplit(base)
    local = parts.hostname in ("127.0.0.1", "localhost", "::1")
    if (parts.scheme != "https" and not (parts.scheme == "http" and local)) \
            or parts.username or parts.password or parts.query or parts.fragment:
        raise ProbeError("请填写访问密钥和 HTTPS 地址，本机可用回环 HTTP")
    if not token.strip():
        raise ProbeError("请填写 HTTP 服务访问密钥")
    request = Request(
        base + "/" + path,
        data=b"{}",
        headers={
            "Content-Type": "application/json",
            "Authorization": "Bearer " + token.strip(),
        },
        method="POST",
    )
    try:
        with _OPENER.open(request, timeout=TIMEOUT) as response:
            raw = response.read(MAX_RESPONSE + 1)
    except HTTPError as error:
        if error.code in (401, 403):
            raise ProbeError("鉴权失败，请重新复制 HTTP 服务访问密钥") from None
        raise ProbeError("请检查接口类型及 HTTP 地址") from None
    except URLError:
        raise ProbeError("连接失败，请确认服务已启动并检查地址和端口") from None
    if len(raw) > MAX_RESPONSE:
        raise ProbeError("服务响应过大")
    try:
        result = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        raise ProbeError("请检查协议类型") from None
    if not isinstance(result, dict):
        raise ProbeError("请检查协议类型")
    if result.get("status", "ok") != "ok" or result.get("retcode", 0) != 0:
        raise ProbeError("请检查协议类型和服务状态")
    data = result.get("data")
    if not isinstance(data, dict):
        raise ProbeError("未确认账号，请在协议端登录 QQ 并检查协议类型")
    return data


def _optional(endpoint, path, token):
    """Version/implementation details are optional: missing info keeps basic ops."""
    try:
        return _call(endpoint, path, token)
    except ProbeError:
        return {}


def _uin(raw):
    value = str(raw if raw is not None else "").strip()
    if not value.isdigit() or int(value) <= 0:
        raise ProbeError("未确认账号，请在协议端登录 QQ 并检查协议类型")
    return value


def login_uin(mode, endpoint, token):
    """Recheck the currently logged-in QQ number without sending anything."""
    if mode == "onebot11":
        return _uin(_call(endpoint, "get_login_info", token).get("user_id"))
    if mode == "milky":
        return _uin(_call(endpoint, "api/get_login_info", token).get("uin"))
    raise ProbeError("请选择 OneBot 11 或 Milky")


def probe(mode, endpoint, token):
    """Return the verified identity and the operations confirmed by its mode."""
    if mode == "onebot11":
        login = _call(endpoint, "get_login_info", token)
        info = _optional(endpoint, "get_version_info", token)
        implementation = str(info.get("app_name") or "")
        version = str(info.get("app_version") or "")
        operations = list(ONEBOT_OPERATIONS)
    elif mode == "milky":
        login = _call(endpoint, "api/get_login_info", token)
        info = _optional(endpoint, "api/get_impl_info", token)
        implementation = str(info.get("impl_name") or info.get("name") or "")
        version = str(info.get("impl_version") or info.get("version") or "")
        operations = list(MILKY_OPERATIONS) if implementation and version else ["contacts", "members", "send_text"]
    else:
        raise ProbeError("请选择 OneBot 11 或 Milky")
    if mode == "onebot11":
        uin = _uin(login.get("user_id"))
    else:
        uin = _uin(login.get("uin"))
    nickname = str(login.get("nickname") or "")
    return {
        "uin": uin,
        "nickname": nickname,
        "implementation": implementation,
        "version": version,
        "operations": operations,
    }
