#!/usr/bin/env python3
"""Animus QQ QR login/logout command."""
import json
import os
import queue
import sys
import threading
import time
from pathlib import Path

import milky_runtime as rt


def emit(event):
    sys.stdout.write(json.dumps(event, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def safe_error(exc, request):
    text = str(exc or "QQ login failed")[:512]
    fields = request.get("fields") if isinstance(request, dict) else {}
    if isinstance(fields, dict):
        for value in fields.values():
            if isinstance(value, str) and value:
                text = text.replace(value, "***")
    return text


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
    with rt.runtime_lock(data_dir):
        rt.ensure_yogurt(data_dir)
        config = rt.ensure_config(data_dir, fields, settings)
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
        proc = rt.launch_yogurt(data_dir)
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
                        emit({"type": "qr", "url": url, "expires_in": 180})
                    stage = rt.qr_stage(line)
                    if stage:
                        emit({"type": "stage", "stage": stage})
                try:
                    info = rt.milky_request(endpoint, token, "get_login_info")
                except (RuntimeError, OSError):
                    info = None
                if isinstance(info, dict) and info.get("uin"):
                    uin = str(info["uin"])
                    emit({
                        "type": "done",
                        "access_token": token,
                        "metadata": {
                            "endpoint": endpoint,
                            "uin": uin,
                            "account_hint": uin,
                        },
                        "secrets": {
                            "sign_token": str(fields.get("sign_token", "")),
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
            try:
                (data_dir / "qrcode.png").unlink()
            except FileNotFoundError:
                pass


def main(argv):
    if "logout" in argv[1:]:
        return logout()
    request = json.loads(sys.stdin.readline())
    return run_login(request)


if __name__ == "__main__":
    request = None
    try:
        sys.exit(main(sys.argv))
    except Exception as exc:
        emit({"type": "error", "error": safe_error(exc, request)})
        sys.exit(1)
