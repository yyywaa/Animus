#!/usr/bin/python3
import fcntl
import getpass
import json
import os
import re
import secrets
import signal
import subprocess
import threading
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEMO = Path.home() / "Library/Application Support/Animus"
MODEL_CHOICES = ("gpt-5", "gpt-5-mini", "gpt-5-nano")


def choose_model(current):
    choices = {str(n): name for n, name in enumerate(MODEL_CHOICES, 1)}
    for number, name in choices.items():
        print(f"  {number}. {name}" + ("（当前）" if name == current else ""))
    while True:
        choice = input("输入编号或模型 ID，直接回车取消 > ").strip()
        if choice in choices:
            return choices[choice]
        if not choice.isdecimal():
            return choice
        print("请输入列表中的编号。")


def chat(base, api_token):
    local_http = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def api(path, body=None, method=None):
        payload = None if body is None else json.dumps(body).encode()
        headers = {
            "Content-Type": "application/json",
            "Authorization": f"Bearer {api_token}",
        }
        req = urllib.request.Request(base + "/api/v1/" + path, data=payload,
                                     headers=headers, method=method)
        try:
            with local_http.open(req, timeout=180) as response:
                return json.load(response)
        except urllib.error.HTTPError as err:
            raise RuntimeError(err.read().decode(errors="replace")) from err

    config = api("config")
    model = config["llm"]["default_model"]
    characters = api("characters")["characters"]
    character = next((c for c in characters if c["character_id"] == "mac-demo"), None)
    if character is None:
        api("characters", {"character_id": "mac-demo", "display_name": "Animus",
                           "base_instructions": "请用中文回答。", "model": model})
    else:
        model = character["model"]
    llm = config["llm"]
    active = (character or {}).get("connection_id")
    if not active or active == "global":
        active = llm["connection_id"]
    connection = next((c for c in llm["connections"] if c["id"] == active), None)
    key_set = connection and (connection["api_key_set"] or connection["backend"] in ("agy", "chatgpt"))
    print(f"当前模型：{model}。输入 /model 切换，/quit 退出。")
    while True:
        message = input("你 > ").strip()
        if message == "/quit":
            return
        parts = message.split(maxsplit=1)
        if parts and parts[0] == "/model":
            print("当前模型：", model)
            selected = parts[1] if len(parts) == 2 else choose_model(model)
            if selected:
                try:
                    api("characters/mac-demo", {"model": selected}, "PATCH")
                except (OSError, RuntimeError) as exc:
                    print("切换失败：", exc)
                    continue
                model = selected
                print(f"已选择 {model}，下一条消息生效。")
            continue
        if message:
            if not key_set:
                key = getpass.getpass("API Key（输入隐藏，直接回车取消发送）：").strip()
                if not key:
                    continue
                try:
                    if connection:
                        edit = {k: connection[k] for k in ("id", "name", "backend", "base_url")}
                        patch = {"connection": {**edit, "api_key": key}}
                    else:
                        patch = {"connection": {"id": "mac-demo", "name": "OpenAI · Mac",
                                 "backend": "responses", "base_url": "https://api.openai.com/v1", "api_key": key},
                                 "connection_id": "mac-demo", "default_model": model}
                    api("config", {"llm": patch}, "PATCH")
                except (OSError, RuntimeError) as exc:
                    print("保存 API Key 失败：", exc)
                    continue
                key_set = True
            try:
                reply = api("characters/mac-demo/messages", {"text": message})
            except (OSError, RuntimeError) as exc:
                print("发送失败：", exc)
                continue
            print("Animus >", reply.get("final_message") or "（本轮没有文字回复）")


def main():
    os.umask(0o077)
    work = DEMO / "workspace"
    work.mkdir(parents=True, exist_ok=True)
    with (DEMO / "launcher.lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print("试聊窗口已打开，请切回原来的终端窗口。")
            return
        run_node(work)


def drain_stream(stream):
    try:
        for _ in stream:
            pass
    except Exception:
        pass


def run_node(work):
    candidates = [
        ROOT / "node/target/release/animus-node",
        ROOT / "node/target/debug/animus-node",
    ]
    binary = next((p for p in candidates if p.is_file() and os.access(p, os.X_OK)), None)
    if binary is None:
        raise RuntimeError("未找到编译好的 animus-node，请先在 node/ 下运行 cargo build。")

    api_token = secrets.token_hex(32)
    env = dict(
        os.environ,
        ANIMUS_DATA_DIR=str(DEMO / "data"),
        ANIMUS_ADDR="127.0.0.1:0",
        ANIMUS_API_TOKEN=api_token,
    )
    node = subprocess.Popen([str(binary)], cwd=work, env=env,
                            stdout=subprocess.PIPE, text=True)
    try:
        for line in node.stdout:
            print(line, end="")
            match = re.search(r"animus-node listening on (http://127\.0\.0\.1:\d+)", line)
            if match:
                threading.Thread(target=drain_stream, args=(node.stdout,), daemon=True).start()
                chat(match.group(1), api_token)
                return
        raise RuntimeError("节点在开始监听前退出。")
    finally:
        if node.poll() is None:
            node.send_signal(signal.SIGINT)
            try:
                node.wait(timeout=5)
            except subprocess.TimeoutExpired:
                node.kill()
                node.wait()


if __name__ == "__main__":
    try:
        main()
    except (KeyboardInterrupt, EOFError):
        pass
    except (OSError, RuntimeError, subprocess.CalledProcessError) as exc:
        print("运行失败：", exc)
        try:
            input("按回车关闭。")
        except EOFError:
            pass
