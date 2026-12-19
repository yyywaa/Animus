"""Offline ACP fixture. No agy installation or account required."""
import json
import urllib.request


def request(method):
    msg = json.loads(input())
    assert msg["method"] == method
    return msg


def respond(msg, **result):
    print(json.dumps(dict(jsonrpc="2.0", id=msg["id"], result=result)))


def finish(msg, text):
    update = dict(sessionUpdate="agent_message_chunk", content=dict(type="text", text=text))
    print(json.dumps(dict(jsonrpc="2.0", method="session/update", params=dict(sessionId="s", update=update))))
    respond(msg, stopReason="end_turn")


respond(request("initialize"), protocolVersion=1, agentCapabilities={})
created = request("session/new")
server = created["params"]["mcpServers"][0]
respond(created, sessionId="s")
respond(request("session/set_model"))
prompt = request("session/prompt")
assert "first" in prompt["params"]["prompt"][0]["text"]
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
payload = dict(jsonrpc="2.0", id=7, method="tools/call", params=dict(name="run_js", arguments=dict(code="return 42")))
headers = {h["name"]: h["value"] for h in server["headers"]}
headers["Content-Type"] = "application/json"
req = urllib.request.Request(server["url"], json.dumps(payload).encode(), headers)
with opener.open(req, timeout=5) as response:
    assert json.load(response)["result"]["content"][0]["text"] == "host-result"
finish(prompt, "ok")
prompt = request("session/prompt")
text = prompt["params"]["prompt"][0]["text"]
assert "first" not in text and "second" in text
finish(prompt, "done")
