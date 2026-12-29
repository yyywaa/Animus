#!/usr/bin/env python3
"""Animus QQ QR login/logout command."""
import json
import os
import queue
import sys
import tempfile
import threading
import time
from pathlib import Path

import milky_runtime as rt


def emit(event):
    sys.stdout.write(json.dumps(event, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def safe_error(exc, request):
    text = str(exc or "QQ login failed")
    fields = request.get("fields") if isinstance(request, dict) else {}
    if isinstance(fields, dict):
        for value in fields.values():
            if isinstance(value, str) and value:
                text = text.replace(value, "***")
    return text[:512]


def logout():
    data_dir = rt.runtime_dir()
    with rt.runtime_lock(data_dir):
        for name in (
            "config.json",
            "session-store.json",
            "session-store-android.json",
            "qrcode.png",
        ):
            try:
                (data_dir / name).unlink()
            except FileNotFoundError:
                pass
    return 0


def run_login(request):
    fields = request.get("fields") or {}
    settings = request.get("settings") or {}
    data_dir = rt.runtime_dir()
    emit({"type": "stage", "stage": "preparing", "message": "准备协议端"})
    with rt.runtime_lock(data_dir), tempfile.TemporaryDirectory(dir=data_dir) as temp:
        # A failed or cancelled scan must not replace the current account.
        candidate = Path(temp)
        config = rt.ensure_config(candidate, fields, settings)
        rt.ensure_yogurt(data_dir)
        http = config["milky"]["http"]
        endpoint = f"http://127.0.0.1:{http['port']}"
        token = http["accessToken"]
        cancel = threading.Event()

        def watch_stdin():
            try:
                os.read(sys.stdin.fileno(), 1)
            except Exception:
                pass
            cancel.set()

        threading.Thread(target=watch_stdin, daemon=True).start()
        proc = rt.launch_yogurt(data_dir, work_dir=candidate)
        lines = queue.Queue()

        def read_stdout():
            try:
                for raw in proc.stdout:
                    lines.put(raw)
            except Exception:
                pass
            finally:
                lines.put(None)

        def drain_stderr():
            try:
                for _ in proc.stderr:
                    pass
            except Exception:
                pass

        threading.Thread(target=read_stdout, daemon=True).start()
        threading.Thread(target=drain_stderr, daemon=True).start()
        emit({"type": "stage", "stage": "waiting_scan"})
        deadline = time.monotonic() + 300
        seen_qr = False
        try:
            while time.monotonic() < deadline:
                if cancel.is_set():
                    return 0
                while True:
                    try:
                        raw = lines.get_nowait()
                    except queue.Empty:
                        break
                    if raw is None:
                        continue
                    line = raw.decode("utf-8", "replace")
                    url = rt.extract_qr_url(line)
                    if url:
                        seen_qr = True
                        emit({"type": "qr", "url": url, "expires_in": 180})
                    stage = rt.qr_stage(line)
                    if stage:
                        emit({"type": "stage", "stage": stage})
                try:
                    info = rt.milky_request(endpoint, token, "get_login_info")
                except (RuntimeError, OSError):
                    info = None
                if isinstance(info, dict) and info.get("uin"):
                    if not seen_qr:
                        # The protocol process may report login before the
                        # stdout reader drains the pending QR line.
                        grace = time.monotonic() + 0.3
                        while time.monotonic() < grace:
                            try:
                                extra = lines.get(timeout=0.05)
                            except queue.Empty:
                                continue
                            if extra is None:
                                continue
                            line = extra.decode("utf-8", "replace")
                            url = rt.extract_qr_url(line)
                            if url:
                                seen_qr = True
                                emit({"type": "qr", "url": url, "expires_in": 180})
                                break
                    uin = str(info["uin"])
                    if uin != str(config["protocol"]["uin"]):
                        raise RuntimeError("扫码账号不匹配，请切换账号后重新扫码")
                    rt.stop_process(proc)
                    if cancel.is_set():
                        return 0
                    for name in ("session-store.json", "session-store-android.json"):
                        session = candidate / name
                        if session.exists():
                            session.replace(data_dir / name)
                        else:
                            (data_dir / name).unlink(missing_ok=True)
                    rt.write_config(data_dir / "config.json", config)
                    emit({
                        "type": "done",
                        "access_token": token,
                        "metadata": {
                            "endpoint": endpoint,
                            "uin": uin,
                            "account_hint": uin,
                        },
                        "secrets": {
                            "sign_mode": fields.get("sign_mode", "legacy"),
                            "sign_token": config["protocol"]["pcLagrangeSignToken"],
                            "sign_api_url": config["protocol"].get("signApiUrl", rt.DEFAULT_SIGN_API_URL),
                            "protocol_version": config["protocol"].get("version", rt.DEFAULT_PROTOCOL_VERSION),
                        },
                    })
                    return 0
                if proc.poll() is not None:
                    emit({"type": "error", "error": "QQ login process exited before completing login"})
                    return 1
                time.sleep(0.05)
            emit({"type": "error", "error": "QQ login timed out"})
            return 1
        finally:
            rt.stop_process(proc)



if __name__ == "__main__":
    request = None
    try:
        if "logout" in sys.argv[1:]:
            sys.exit(logout())
        request = json.loads(sys.stdin.readline())
        sys.exit(run_login(request))
    except Exception as exc:
        emit({"type": "error", "error": safe_error(exc, request)})
        sys.exit(1)
