"""Animus QQ. No event subscription, local message database or media prefetch."""
import json
import re
import sys

import connection
import milky_runtime
from urllib.parse import urlsplit
from urllib.request import Request, build_opener, HTTPRedirectHandler, ProxyHandler

settings = {}
MAX_RESPONSE = 2 * 1024 * 1024


class Failure(Exception):
    """Only explicit, credential-free errors cross the command boundary."""


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise Failure("Unexpected redirect")


def request(action, **args):
    base = settings.get("endpoint", "").rstrip("/")
    token = settings.get("token", "")
    url = urlsplit(base)
    local = url.scheme == "http" and url.hostname in ("127.0.0.1", "::1", "localhost")
    if (not token or not url.hostname or url.username is not None or url.query
            or url.fragment or (not local and url.scheme != "https")):
        raise Failure("Configure a QQ service token and HTTPS or loopback HTTP endpoint")
    req = Request(base + "/" + action, json.dumps(args).encode(), {
        "Content-Type": "application/json", "Authorization": "Bearer " + token})
    with build_opener(ProxyHandler({}), NoRedirect()).open(req, timeout=6) as resp:
        raw = resp.read(MAX_RESPONSE + 1)
    if len(raw) > MAX_RESPONSE:
        raise Failure("QQ response exceeds 2 MiB")
    result = json.loads(raw)
    if result.get("status") != "ok" or result.get("retcode") != 0:
        raise Failure("QQ service rejected " + action)
    return result.get("data")


def milky(action, **args):
    return request("api/" + action, **args) or {}


ID = {"type": "integer", "minimum": 1, "maximum": 9007199254740991}
SCENE = {"type": "string", "enum": ["friend", "group"]}
CHAT = {"scene": SCENE, "peer": ID}
PAGE = {"limit": {"type": "integer", "minimum": 1, "maximum": 30}}
SEARCH = {**PAGE, "offset": {"type": "integer", "minimum": 0},
          "query": {"type": "string", "maxLength": 100}}
POST = {"author": ID, "tid": {"type": "string", "pattern": "^[a-zA-Z0-9_-]{1,128}$"}}
BODY = {"text": {"type": "string", "maxLength": 2000}}
SCHEMAS = {
    "announcements": ({"group": ID, **PAGE}, ["group"]),
    "react": ({"group": ID, "seq": ID, "face": ID}, ["group", "seq", "face"]),
    "mark_read": ({**CHAT, "seq": ID}, [*CHAT, "seq"]),
    "recall": ({**CHAT, "seq": ID}, [*CHAT, "seq"]),
    "contacts": ({"scene": SCENE, **SEARCH}, ["scene"]),
    "members": ({"group": ID, **SEARCH}, ["group"]),
    "history": ({**CHAT, **PAGE, "cursor": ID}, CHAT),
    "message": ({**CHAT, "seq": ID}, [*CHAT, "seq"]),
    "feed": ({"page": ID, **PAGE}, []),
    "moods": ({"author": ID, **PAGE}, ["author"]),
    "reply": ({**CHAT, "seq": ID, "mention": ID}, [*CHAT, "seq"]),
    "send_text": ({**CHAT, "seq": ID, "mention": ID, **BODY}, [*CHAT, "text"]),
    "comment": (POST, POST),
    "comment_text": ({**POST, **BODY}, [*POST, "text"]),
}


def validate(name, args):
    if name not in SCHEMAS or not isinstance(args, dict):
        raise Failure("Unknown QQ tool or invalid request")
    fields, required = SCHEMAS[name]
    if not args.keys() >= set(required):
        raise Failure("Missing arguments")
    for key, val in args.items():
        spec = fields.get(key)
        if not spec:
            raise Failure("Unexpected argument")
        if spec["type"] == "integer":
            if type(val) is not int or not spec["minimum"] <= val <= spec.get("maximum", ID["maximum"]):
                raise Failure("Invalid integer")
        elif (not isinstance(val, str) or len(val) > spec.get("maxLength", 128)
              or ("enum" in spec and val not in spec["enum"])
              or ("pattern" in spec and not re.fullmatch(spec["pattern"], val))):
            raise Failure("Invalid string")
    if "mention" in args and args["scene"] != "group":
        raise Failure("Mentions require a group")


def directory(a, onebot=False):
    if "group" in a:
        action, key, params = "get_group_member_list", "members", {"group_id": a["group"]}
    elif a["scene"] == "group":
        action, key, params = "get_group_list", "groups", {}
    else:
        action, key, params = "get_friend_list", "friends", {}
    rows = request(action, **params) if onebot else milky(action, **params)[key]
    query = a.get("query", "").casefold()
    start, size = a.get("offset", 0), a.get("limit", 20)
    found = []
    for row in rows:
        item = {k: row[k] for k in ("user_id", "group_id", "group_name", "nickname",
                                    "remark", "card", "member_count") if k in row}
        if query and not any(query in str(v).casefold() for v in item.values()):
            continue
        if start:
            start -= 1
        elif len(found) == size:
            return {"items": found, "next_offset": a.get("offset", 0) + size}
        else:
            found.append(item)
    return {"items": found}


def compact(msg, a):
    if msg["peer_id"] != a["peer"] or msg["message_scene"] != a["scene"]:
        raise Failure("Wrong conversation")
    parts = []
    for seg in msg["segments"][:32]:
        data = seg.get("data", {})
        kind = seg["type"]
        field = {"text": "text", "mention": "user_id", "face": "face_id",
                 "reply": "message_seq", "file": "file_name"}.get(kind)
        parts.append(str(data.get(field, ""))[:1500] if kind == "text"
                     else f"[{kind} {data.get(field, '')}]")
    return {"seq": msg["message_seq"], "sender": msg["sender_id"],
            "time": msg["time"], "content": "".join(parts)[:3000]}


def send(a, text):
    group = a["scene"] == "group"
    segments = []
    if "seq" in a:
        segments.append({"type": "reply", "data": {"message_seq": a["seq"]}})
    if "mention" in a:
        segments.append({"type": "mention", "data": {"user_id": a["mention"]}})
    segments.append({"type": "text", "data": {"text": text}})
    target = {"group_id" if group else "user_id": a["peer"]}
    result = milky("send_group_message" if group else "send_private_message",
                   message=segments, **target)
    return {"sent": result["message_seq"], "text": text}


async def space(name, a, text):
    try:
        from qzone_sdk import ManualCookieProvider, QZoneClient
    except ImportError:
        raise Failure("Install qzone-sdk==1.0.1 for Qzone")
    uin = str(milky("get_login_info")["uin"])
    cookie = milky("get_cookies", domain="qzone.qq.com")["cookies"]
    client = QZoneClient(auth_provider=ManualCookieProvider(cookie, uin), timeout=8)
    client._http._opener = build_opener(ProxyHandler({}), NoRedirect())
    authorize()
    if name == "feed":
        feeds = await client.get_feed_list(page=a.get("page", 1), count=a.get("limit", 10))
        return [{"key": row["key"], "author": row["uin"], "name": row["nickname"], "time": row["abstime"],
                 "type": row["appid_name"], "content": row["content"][:3000],
                 "images": len(row["images"])} for row in feeds[:a.get("limit", 10)]]
    author = str(a["author"])
    if text is not None:
        result = await client.comment(author, author + "_" + a["tid"] + "__1", text)
        if not result.get("success"):
            raise Failure("Qzone rejected comment")
        return {"commented": a["tid"], "text": text}
    rows = await client.get_friend_moods(author, num=a.get("limit", 30))
    posts = [{"author": a["author"], "tid": row["tid"], "time": row["created_time"],
              "content": row["content"][:3000], "images": len(row["pic"])}
             for row in rows if str(row["uin"]) == author]
    if name == "moods":
        return posts[:a.get("limit", 30)]
    for post in posts:
        if post["tid"] == a["tid"]:
            return post
    raise Failure("Post no longer in author's recent posts")


def configure(req):
    global settings
    settings = dict(req["settings"])
    if settings.get("managed", True):
        auth = req.get("auth")
        metadata = auth.get("metadata") if isinstance(auth, dict) else None
        endpoint = metadata.get("endpoint") if isinstance(metadata, dict) else None
        token = auth.get("access_token") if isinstance(auth, dict) else None
        if (not isinstance(endpoint, str) or not endpoint.strip()
                or not isinstance(token, str) or not token.strip()):
            raise Failure("QQ is not connected. Scan the QR code in QQ settings.")
        settings["endpoint"] = endpoint.strip()
        settings["token"] = token.strip()
        settings["bound_uin"] = metadata.get("uin")
        settings["protocol"] = "milky"


def invoke(name, args):
    # The host supplies _generated only after its separate tool-free model call.
    a = dict(args)
    text = a.pop("_generated", None) if name in ("reply", "comment") else a.get("text")
    validate(name, a)
    if text is not None and (not isinstance(text, str) or not text.strip() or len(text) > 2000):
        raise Failure("Invalid outgoing text")
    if not settings.get("token"):
        raise Failure("Configure a Milky access token")
    if settings.get("managed", True):
        return managed_call(name, a, text)
    return dispatch(name, a, text)


def authorize():
    """Ask the host after cold startup. A cancelled invocation closes stdin."""
    sys.stdout.write("?")
    sys.stdout.flush()
    if sys.stdin.read(1) != "Y":
        raise Failure("QQ invocation cancelled or permissions changed. Nothing sent.")


def onebot_dispatch(name, a, text):
    if name in ("contacts", "members"):
        return directory(a, onebot=True)
    if name != "send_text" or "seq" in a:
        raise Failure("This OneBot connection supports directories and plain messages only")
    group = a["scene"] == "group"
    segments = []
    if "mention" in a:
        segments.append({"type": "at", "data": {"qq": str(a["mention"])}})
    segments.append({"type": "text", "data": {"text": text}})
    target = {"group_id" if group else "user_id": a["peer"]}
    result = request("send_group_msg" if group else "send_private_msg", message=segments, **target)
    return {"sent": result["message_id"], "text": text}


def dispatch(name, a, text):
    onebot = settings.get("protocol") == "onebot11"
    expected = settings.get("bound_uin")
    if onebot and not expected:
        raise Failure("Verify the OneBot account before use")
    if expected:
        actual = connection.login_uin(
            "onebot11" if onebot else "milky",
            settings.get("endpoint", ""),
            settings.get("token", ""),
        )
        if str(actual) != str(expected):
            raise Failure("QQ account changed. Reconnect in QQ settings.")
    if onebot:
        authorize()
        return onebot_dispatch(name, a, text)
    if name in ("feed", "moods", "comment", "comment_text"):
        import asyncio
        return asyncio.run(space(name, a, text))
    authorize()
    if name == "announcements":
        rows = milky("get_group_announcements", group_id=a["group"])["announcements"]
        return [{"author": row["user_id"], "time": row["time"], "content": row["content"][:3000]}
                for row in rows[:a.get("limit", 10)]]
    if name == "react":
        milky("send_group_message_reaction", group_id=a["group"], message_seq=a["seq"],
              reaction=str(a["face"]), reaction_type="face", is_add=True)
        return {"reacted": a["seq"]}
    if name == "mark_read":
        milky("mark_message_as_read", message_scene=a["scene"], peer_id=a["peer"], message_seq=a["seq"])
        return {"read": a["seq"]}
    if name == "recall":
        if a["scene"] == "group":
            milky("recall_group_message", group_id=a["peer"], message_seq=a["seq"])
        else:
            milky("recall_private_message", user_id=a["peer"], message_seq=a["seq"])
        return {"recalled": a["seq"]}
    if name in ("contacts", "members"):
        return directory(a)
    if text is not None:
        return send(a, text)
    params = {"message_scene": a["scene"], "peer_id": a["peer"]}
    if name in ("message", "reply"):
        msg = milky("get_message", **params, message_seq=a["seq"])["message"]
        if msg["message_seq"] != a["seq"]:
            raise Failure("Wrong message")
        return compact(msg, a)
    if "cursor" in a:
        params["start_message_seq"] = a["cursor"]
    size = a.get("limit", 10)
    page = milky("get_history_messages", **params, limit=size)
    return {"messages": [compact(m, a) for m in page["messages"][:size]],
            "next_message_seq": page.get("next_message_seq")}


def managed_call(name, args, text):
    import subprocess
    import time

    if urlsplit(settings.get("endpoint", "")).hostname not in ("127.0.0.1", "::1", "localhost"):
        raise Failure("Managed Milky requires loopback")
    data_dir = milky_runtime.runtime_dir()
    result = None
    try:
        with milky_runtime.runtime_lock(data_dir):
            proc = None
            try:
                proc = milky_runtime.launch_yogurt(data_dir)
                deadline = time.monotonic() + 20
                while True:
                    try:
                        milky("get_login_info")
                        break
                    except (OSError, Failure):
                        if time.monotonic() >= deadline:
                            raise Failure(
                                "Milky login unavailable. Scan the QR code in QQ settings or check the QQ service."
                            )
                        time.sleep(0.4)
                result = dispatch(name, args, text)
            finally:
                try:
                    milky_runtime.stop_process(proc)
                except (OSError, subprocess.SubprocessError, RuntimeError):
                    # Never mask a delivery receipt or the original operation error.
                    if isinstance(result, dict):
                        result["warning"] = "QQ service stop failed. Check the service. Do not resend."
    except RuntimeError as error:
        raise Failure(str(error)) from error
    return result

if __name__ == "__main__":
    if sys.platform == "linux":
        import resource
        soft, hard = resource.getrlimit(resource.RLIMIT_AS)
        cap = 128 * 1024 * 1024
        resource.setrlimit(resource.RLIMIT_AS, (min(cap, soft) if soft >= 0 else cap, hard))
    try:
        req = json.loads(sys.stdin.readline())
        configure(req)
        print(json.dumps(invoke(req["tool"].removeprefix("qq."), req["args"]), ensure_ascii=False))
    except Failure as error:
        sys.exit(str(error))
    except Exception:
        sys.exit("QQ request failed. Check service, login and delivery before retrying.")
