"""Offline ACP fixture for chat + isolated Dreaming tool sessions."""

import json
import urllib.request


def request(method):
    msg = json.loads(input())
    assert msg["method"] == method, (msg, method)
    return msg


def respond(msg, **result):
    print(json.dumps(dict(jsonrpc="2.0", id=msg["id"], result=result)), flush=True)


USAGE = dict(inputTokens=10, outputTokens=5)


def finish(msg, text):
    update = dict(
        sessionUpdate="agent_message_chunk",
        content=dict(type="text", text=text),
    )
    print(
        json.dumps(
            dict(jsonrpc="2.0", method="session/update", params=dict(sessionId="s", update=update))
        ),
        flush=True,
    )
    respond(msg, stopReason="end_turn", usage=USAGE)


def call_tool(server, name, arguments):
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    payload = dict(
        jsonrpc="2.0",
        id=7,
        method="tools/call",
        params=dict(name=name, arguments=arguments),
    )
    headers = {h["name"]: h["value"] for h in server["headers"]}
    headers["Content-Type"] = "application/json"
    req = urllib.request.Request(server["url"], json.dumps(payload).encode(), headers)
    with opener.open(req, timeout=5) as response:
        result = json.load(response)["result"]
    assert result["content"], result
    return result["content"][0]["text"]


respond(request("initialize"), protocolVersion=1, agentCapabilities={})
created = request("session/new")
server = created["params"]["mcpServers"][0]
respond(created, sessionId="s")
respond(request("session/set_model"))

prompt = request("session/prompt")
text = prompt["params"]["prompt"][0]["text"]
if "CHAT_TURN" in text:
    result_text = call_tool(server, "run_js", {"code": "return 42"})
    assert result_text == "host-result", result_text
    finish(prompt, "chat step one")
    prompt = request("session/prompt")
    text = prompt["params"]["prompt"][0]["text"]
    assert "CHAT_RESUME" in text, text
    finish(prompt, "chat resumed")
elif "DREAM_TURN" in text:
    result_text = call_tool(server, "experience_list", {})
    assert result_text == "dream-list-result", result_text
    finish(prompt, "dream ok")
else:
    raise AssertionError("unknown fixture prompt: " + text)
