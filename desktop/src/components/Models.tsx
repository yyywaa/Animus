import { useEffect, useRef, useState } from "react";
import type { AnimusClient, ModelBackend, PublicLlmSettings } from "@animus/client";
import type { AnimusShellProps } from "../plugins/types";
import { CloseIcon } from "./Icons";

type Provider = { name: string; url: string; models: string[]; backend?: ModelBackend };
const openai: Provider = { name: "OpenAI · GPT", url: "https://api.openai.com/v1", models: ["gpt-5", "gpt-5-mini", "gpt-6.2-sol"] };
const custom: Provider = { name: "Custom", url: "", models: [] };
const providers: Provider[] = [
  { name: "DeepSeek", url: "https://api.deepseek.com", models: ["deepseek-v4-pro", "deepseek-flash"] },
  { name: "Google · Gemini", url: "https://generativelanguage.googleapis.com/v1beta/openai", backend: "chat_completions", models: ["gemini-3.8-flash", "gemini-helium"] },
  openai,
  { name: "Antigravity · ACP", url: "acp://agy", backend: "agy", models: ["auto"] },
  { name: "Kimi · Moonshot", url: "https://api.moonshot.cn/v1", models: ["kimi-k3.1-pro", "kimi-k2.5"] },
  { name: "Kimi Code", url: "https://api.kimi.com/coding/v1", models: ["kimi-for-coding", "k3", "k3.1-pro"] },
  { name: "GLM · 智谱", url: "https://open.bigmodel.cn/api/paas/v4", models: ["glm-5.4", "glm-5.3-flash"] },
  custom,
];

const copy = {
  zh: { cancel: "取消", custom: "自定义", auth: "鉴权方式", model: "节点默认模型", apply: "同时应用到", scope: "此节点的所有角色共用当前服务商与凭据。各地址的 API Key 会按地址分别缓存，其他角色的模型名保持不变。", login: "使用 ChatGPT 继续", wait: "请在此节点的浏览器中完成授权", logout: "断开连接", upgrade: "请先升级节点以支持此接口。", protocol: "接口协议", empty: "账号没有可用模型", updated: "节点已保存，角色更新失败", warning: "断开后，使用此授权的模型将停止工作。", retry: "重试" },
  en: { cancel: "Cancel", custom: "Custom", auth: "Authentication", model: "Node default model", apply: "Also apply to", scope: "All characters on this node share the active provider and credentials. API keys are cached per endpoint. Other model IDs stay unchanged.", login: "Continue with ChatGPT", wait: "Finish sign-in in this node’s browser", logout: "Disconnect", upgrade: "Update the node to use this backend.", protocol: "Protocol", empty: "No available models for this account", updated: "Node saved, character update failed", warning: "Models using this connection will stop working.", retry: "Retry" },
  ja: { cancel: "キャンセル", custom: "カスタム", auth: "認証方法", model: "ノードの既定モデル", apply: "こちらにも適用", scope: "このノードの全キャラクターで現在の接続先と認証情報を共有します。API キーは接続先ごとに保持されます。他のモデル名は変更されません。", login: "ChatGPT で続行", wait: "このノードのブラウザで認証してください", logout: "接続解除", upgrade: "ノードを更新してください。", protocol: "プロトコル", empty: "利用可能なモデルがありません", updated: "ノードの保存後にキャラクターの更新に失敗しました", warning: "この接続を使うモデルは動作しなくなります。", retry: "再試行" },
};

type Props = Pick<AnimusShellProps, "appearance" | "t" | "nodeConfig" | "selectedChar" | "usagePanel"> & {
  client: AnimusClient; refresh: () => Promise<void>; onClose: () => void;
};
const input = "block w-full mt-1 rounded-md border border-[var(--border)] bg-[var(--bg)] px-3 py-2 text-[var(--fg)] focus:border-[var(--accent)]";
const action = "cursor-pointer rounded-md border border-[var(--accent-border)] bg-[var(--accent-soft)] px-3 py-2 disabled:opacity-50";
const clean = (s: string) => s.trim().replace(/\/+$/, "");

export function Models(props: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => { dialog.current?.showModal(); }, []);
  const { t, nodeConfig, onClose, usagePanel } = props;
  return <dialog ref={dialog} onClose={onClose} aria-label={t.modelLabel}
    className="m-auto w-[600px] max-w-[94vw] rounded-xl bg-[var(--surface)] text-[var(--fg)] backdrop:bg-black/40 text-xs">
    <header className="flex items-center gap-3 border-b border-[var(--border)] px-5 py-4">
      <strong className="mr-auto text-sm">{t.modelLabel}</strong>
      {usagePanel}
      <button aria-label={t.closeSettings} className="cursor-pointer p-1" onClick={onClose}><CloseIcon /></button>
    </header>
    {nodeConfig ? <ModelForm {...props} llm={nodeConfig.llm} /> : <p className="p-5">{t.nodeOffline}</p>}
  </dialog>;
}

function ModelForm({ t, appearance, llm, client, selectedChar, refresh, onClose }: Props & { llm: PublicLlmSettings }) {
  const l = copy[appearance.locale];
  const [provider, setProvider] = useState(() => providers.find(p => p.url && p.url === clean(llm.base_url)
    && (llm.backend === "chatgpt" || (p.backend ?? "responses") === (llm.backend ?? "responses"))) ?? custom);
  const [url, setUrl] = useState(llm.base_url);
  const [backend, setBackend] = useState<ModelBackend>(llm.backend ?? "responses");
  const [key, setKey] = useState("");
  const [model, setModel] = useState(llm.default_model);
  const [apply, setApply] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [pending, setPending] = useState(false);
  const [connected, setConnected] = useState(false);
  const [catalog, setCatalog] = useState<Awaited<ReturnType<AnimusClient["chatGptModels"]>>>([]);
  const [revision, reload] = useState(0);
  const acp = backend === "agy";
  const oauth = backend === "chatgpt";
  const endpoint = clean(url);
  const keep = (llm.api_key_set && endpoint === clean(llm.base_url))
    || Boolean(endpoint && llm.api_key_endpoints?.includes(endpoint));
  const unsupported = !llm.backend && backend !== "responses";

  function choose(p: Provider, mode: ModelBackend = p.backend ?? "responses") {
    setProvider(p);
    setUrl(p.url);
    setBackend(mode);
    setKey("");
    setModel(p.url === clean(llm.base_url) && mode === llm.backend ? llm.default_model : p.models[0] ?? "");
    setError("");
    setCatalog([]);
    setConnected(false);
    setPending(false);
  }

  useEffect(() => {
    if (!oauth || unsupported) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    async function check() {
      try {
        const state = await client.chatGptStatus();
        if (stopped) return;
        setPending(state.status === "pending");
        setConnected(state.connected);
        if (state.status === "pending") {
          timer = setTimeout(check, 1500);
        } else if (state.connected) {
          if (state.status && state.status !== "connected") setError(state.status);
          const choices = await client.chatGptModels();
          if (stopped) return;
          if (!choices.length) throw Error(l.empty);
          setCatalog(choices);
          setModel(old => choices.some(m => m.id === old) ? old : choices[0]!.id);
        } else if (state.status) setError(state.status);
      } catch (e) {
        if (!stopped) { setCatalog([]); setPending(false); setError(String(e)); }
      }
    }
    void check();
    return () => { stopped = true; clearTimeout(timer); };
  }, [client, oauth, unsupported, revision, l]);

  async function connect(reauthorize = false) {
    setBusy(true);
    setError("");
    try {
      if (!reauthorize && (connected || pending)) {
        if (connected && !window.confirm(l.warning)) return;
        await client.disconnectOAuth({ kind: "provider", id: "chatgpt" });
        setCatalog([]);
        setConnected(false);
        setPending(false);
      } else {
        const { url } = await client.chatGptSignIn();
        if (new URL(url).origin !== "https://auth.openai.com") throw Error("Invalid sign-in URL");
        if (window.animusDesktop?.openExternal) await window.animusDesktop.openExternal(url);
        else window.open(url, "_blank", "noopener,noreferrer");
        setPending(true);
      }
      reload(n => n + 1);
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  async function save(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError("");
    let saved = false;
    try {
      const name = model.trim();
      await client.patchConfig({ llm: { backend, base_url: clean(url), default_model: name,
        ...(!oauth && !acp && key.trim() ? { api_key: key.trim() } : {}) } });
      saved = true;
      setKey("");
      if (apply && selectedChar && selectedChar.model !== name) {
        await client.patchCharacter(selectedChar.character_id, { model: name });
      }
      onClose();
    } catch (e) {
      setError((saved ? l.updated + " · " : "") + String(e));
    } finally {
      setBusy(false);
      if (saved) await refresh();
    }
  }

  return <form onSubmit={save} className="p-5">
    <fieldset disabled={busy} className="space-y-4">
      <div className="grid grid-cols-3 gap-2">
        {providers.map(p => <button type="button" key={p.name} aria-pressed={p === provider}
          className="rounded-md border border-[var(--border)] px-2 py-2.5 cursor-pointer hover:bg-current/5 aria-pressed:bg-[var(--accent-soft)] aria-pressed:border-[var(--accent-border)] aria-pressed:text-[var(--accent)]"
          onClick={() => { if (p !== provider) choose(p); }}>{p === custom ? l.custom : p.name}</button>)}
      </div>
      {provider === custom && <div className="grid grid-cols-[2fr_1fr] gap-3">
        <label>{t.baseUrlLabel}<input required type="url" className={input} value={url}
          onChange={e => { setUrl(e.target.value); setKey(""); }} /></label>
        <label>{l.protocol}<select value={backend} className={input} onChange={e => setBackend(e.target.value as ModelBackend)}>
          <option value="responses">Responses</option><option value="chat_completions">Chat Completions</option>
        </select></label>
      </div>}
      {provider === openai && <label className="block">{l.auth}
        <select className={input} value={backend} onChange={e => choose(openai, e.target.value as ModelBackend)}>
          <option value="responses">API Key</option><option value="chatgpt">ChatGPT · OAuth</option>
        </select>
      </label>}
      {unsupported && <p role="alert">{l.upgrade}</p>}
      {acp ? <div className="space-y-2 rounded-md bg-[var(--surface-muted)] p-3 leading-relaxed">
        <code>agy acp --login</code>
        <p>{{
          zh: "在运行节点的设备上安装并登录 Antigravity CLI。auto 使用 CLI 默认模型，也可填写 agy models 中的模型 ID。CLI 有自己的工具与权限设置。",
          en: "Install and sign in to Antigravity CLI on this node. Use auto for its default or enter an ID from agy models. The CLI has its own tools and permissions.",
          ja: "このノードで Antigravity CLI にログインしてください。auto は既定モデルです。agy models の ID も指定できます。CLI 独自のツールと権限があります。",
        }[appearance.locale]}</p>
      </div> : oauth ? <div className="flex items-center gap-3">
        <button type="button" disabled={unsupported} className={action} onClick={() => connect()}>
          {pending ? l.cancel : connected ? l.logout : l.login}
        </button>
        {pending ? l.wait : connected ? t.configured : ""}
        {connected && !pending && <button type="button" className="cursor-pointer underline" onClick={() => connect(true)}>{l.login}</button>}
        {error && <button type="button" onClick={() => { setError(""); reload(n => n + 1); }}>{l.retry}</button>}
      </div> : <label className="block">API Key
        <input type="password" autoComplete="off" className={input} value={key}
          placeholder={keep ? t.apiKeyKeepPlaceholder : "API Key"} onChange={e => setKey(e.target.value)} />
      </label>}
      <label className="block">{l.model}
        {oauth ? <select className={input} value={model} onChange={e => setModel(e.target.value)}>
          {catalog.map(m => <option key={m.id} value={m.id}>{m.label || m.id}</option>)}
        </select> : <input className={input} required value={model} onChange={e => setModel(e.target.value)} />}
      </label>
      {!oauth && <div className="flex flex-wrap gap-2">
        {provider.models.map(id => <button key={id} type="button" aria-pressed={model === id} onClick={() => setModel(id)}
          className="rounded bg-[var(--surface-muted)] px-2 py-1 cursor-pointer aria-pressed:text-[var(--accent)]">{id}</button>)}
      </div>}
      {selectedChar && <label className="flex gap-2 items-center">
        <input type="checkbox" checked={apply} onChange={e => setApply(e.target.checked)} />
        {l.apply} {selectedChar.display_name} <code className="truncate">{selectedChar.model}</code>
      </label>}
      <p className="text-[var(--fg-muted)] leading-relaxed">{l.scope}</p>
      {error && <p role="alert" className="break-all text-[var(--danger)]">{error}</p>}
      <button type="submit" className={action + " w-full"} disabled={unsupported || !model.trim() || !clean(url)
        || (oauth ? pending || !connected || !catalog.some(m => m.id === model) : !acp && !keep && !key.trim() && provider !== custom)}>
        {busy ? t.saving : t.saveConfig}
      </button>
    </fieldset>
  </form>;
}
