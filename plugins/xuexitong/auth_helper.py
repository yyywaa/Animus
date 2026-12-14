"""Animus Auth ``verify_command`` hook for Xuexitong.

Reads one JSON line from stdin::

    {"fields": {"phone": "...", "password": "..."}}

and prints one JSON object on stdout for the node Auth manager. Failure
messages never echo submitted credential values.
"""

import json
import sys

from chaoxing import ChaoxingClient

MAX_ERROR_CHARS = 300


def _redact(message, *values) -> str:
    text = str(message or "Login failed")
    for value in values:
        if value:
            text = text.replace(str(value), "[redacted]")
    text = " ".join(text.split())
    if len(text) > MAX_ERROR_CHARS:
        text = text[:MAX_ERROR_CHARS]
    return text or "Login failed"


def handle_login_payload(payload, client_factory=ChaoxingClient) -> dict:
    fields = payload.get("fields") if isinstance(payload, dict) else None
    if not isinstance(fields, dict):
        fields = {}
    phone = str(fields.get("phone") or "").strip()
    password = str(fields.get("password") or "")
    if not phone or not password:
        return {"ok": False, "error": "Missing phone or password"}

    try:
        client = client_factory(phone, password)
        login = client.login()
        if not isinstance(login, dict) or not login.get("ok"):
            message = login.get("message") if isinstance(login, dict) else None
            return {
                "ok": False,
                "error": _redact(message or "Login failed", phone, password),
            }
        profile = client.fetch_profile()
        if not isinstance(profile, dict):
            profile = {}
        name = str(profile.get("name") or "").strip()
        school = str(profile.get("school") or "").strip()
        parts = [p for p in (name, school) if p and p != "?"]
        account_hint = " · ".join(parts) if parts else phone
        cookies = client.export_cookies_json()
        metadata = {
            key: str(profile.get(key) or "") for key in ("name", "school", "uid", "fid")
        }
        return {
            "ok": True,
            "account_hint": account_hint,
            "access_token": "",
            "secrets": {
                "phone": phone,
                "password": password,
                "cookies_json": cookies,
            },
            "metadata": metadata,
        }
    except Exception as exc:
        return {"ok": False, "error": _redact(exc, phone, password)}


def main() -> None:
    try:
        raw = sys.stdin.read()
        payload = json.loads(raw) if raw.strip() else {}
    except Exception:
        print(json.dumps({"ok": False, "error": "Invalid login payload"}, ensure_ascii=False))
        return
    result = handle_login_payload(payload)
    print(json.dumps(result, ensure_ascii=False))


if __name__ == "__main__":
    main()
