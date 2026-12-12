const el = id => document.getElementById(id);
let session = "";
let generation = 0;
let expiry;
let controller = new AbortController();

function lock() {
  generation++;
  controller.abort();
  controller = new AbortController();
  clearTimeout(expiry);
  const previous = session;
  session = "";
  el("login").reset();
  el("compose").reset();
  el("compose").querySelector("button").disabled = false;
  el("history").replaceChildren();
  el("characters").replaceChildren();
  el("workspace").hidden = el("logout").hidden = true;
  el("login").hidden = false;
  el("status").textContent = "";
  if (previous) {
    void fetch("/session", {
      method: "DELETE", headers: { Authorization: "Bearer " + previous }, keepalive: true,
    }).catch(() => {});
  }
}

async function api(path, data) {
  const signal = controller.signal;
  const headers = session ? {Authorization: "Bearer " + session} : {};
  if (data !== undefined) headers["Content-Type"] = "application/json";
  const res = await fetch(path, {
    method: data === undefined ? "GET" : "POST", headers,
    body: JSON.stringify(data), cache: "no-store", signal,
  });
  if (signal.aborted) throw new DOMException("Cancelled", "AbortError");
  if (res.status === 401) {
    if (session) lock();
    throw new Error("凭据无效或会话已过期，请重新登录。");
  }
  if (!res.ok) throw new Error("请求失败（HTTP " + res.status + "）");
  const result = await res.json();
  signal.throwIfAborted();
  return result;
}

function characterPath() {
  return "/api/v1/characters/" + encodeURIComponent(el("characters").value);
}

async function loadHistory() {
  const path = characterPath();
  el("history").replaceChildren();
  const stream = await api(path + "/active-stream");
  if (path !== characterPath()) return;
  const revoked = new Set(stream.revoked_event_ids);
  for (const {event_id, payload} of stream.events) {
    if (revoked.has(event_id)) continue;
    const lines = payload.type === "input_recorded" ? [payload.content]
      : (payload.outputs ?? []).filter(item => item.type === "message").map(item => item.text);
    for (const line of lines) {
      const article = document.createElement("article");
      article.textContent = line;
      el("history").appendChild(article);
    }
  }
}

function handleError(error) {
  if (error.name !== "AbortError") el("status").textContent = error.message;
}

el("login").onsubmit = async event => {
  event.preventDefault();
  lockPendingLogin();
  const start = generation;
  const name = el("account").value;
  const key = el("key").value;
  el("key").value = "";
  try {
    const result = await api("/session", {account: name, key});
    if (start !== generation) return;
    session = result.session;
    expiry = setTimeout(lock, 30 * 60 * 1000);
    el("login").reset();
    el("login").hidden = true;
    el("logout").hidden = el("workspace").hidden = false;
    const {characters} = await api("/api/v1/characters");
    for (const char of characters) el("characters").add(new Option(char.display_name, char.character_id));
    await loadHistory();
  } catch (e) { handleError(e); }
};

function lockPendingLogin() {
  controller.abort();
  controller = new AbortController();
  generation++;
  el("status").textContent = "";
}

el("compose").onsubmit = async event => {
  event.preventDefault();
  const start = generation;
  const button = el("compose").querySelector("button");
  button.disabled = true;
  el("status").textContent = "正在回复…";
  try {
    await api(characterPath() + "/messages", {text: el("message").value});
    el("message").value = "";
    await loadHistory();
    el("status").textContent = "";
  } catch (e) { handleError(e); }
  finally { if (start === generation) button.disabled = false; }
};
el("characters").onchange = () => loadHistory().catch(handleError);
el("logout").onclick = lock;
window.addEventListener("pagehide", lock);
window.addEventListener("pageshow", event => { if (event.persisted) lock(); });

// A hidden tab must not reveal the previous person's conversation when reopened.
document.addEventListener("visibilitychange", () => {
  if (document.hidden) lock();
});
