import { useEffect, useRef, useState } from "react";
import type { AnimusClient, ModelBackend, ModelConnection, PublicLlmSettings, ModelOptions, NodeConfigPatch } from "@animus/client";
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
  zh: {
    global: "全局模型", follow: "跟随全局", provider: "服务商", add: "添加服务商", edit: "管理连接",
    name: "连接名称", remove: "删除连接", confirm: "确定删除这个连接？", back: "返回", custom: "自定义",
    advanced: "高级设置", threshold: "自动压缩阈值（tokens，0 关闭）", effort: "推理强度", auto: "模型默认", background: "后台模型", fallback: "备用模型",
    same: "同一连接内的模型 ID，留空使用主模型或不启用备用。", local: "保存后将为该角色使用独立配置。",
    other: "输入其他模型 ID", choose: "使用", empty: "添加服务商后，在这里选择模型。",
    protocol: "接口协议", auth: "鉴权方式", login: "使用 ChatGPT 登录", wait: "请在节点浏览器完成授权",
    logout: "断开连接", warning: "所有使用此授权的角色都将停止使用它。", retry: "重试", cancel: "取消",
    upgrade: "请先升级节点。", shared: "修改凭据会影响使用此连接的所有角色。", noModels: "账号没有可用模型",
    acp: "请在节点上登录 Antigravity CLI。auto 使用默认模型，其他 ID 可通过 agy models 查看。",
  },
  en: {
    global: "Global model", follow: "Use global", provider: "Provider", add: "Add provider", edit: "Manage connection",
    name: "Connection name", remove: "Delete connection", confirm: "Delete this connection?", back: "Back", custom: "Custom",
    advanced: "Advanced", threshold: "Auto-compact threshold (tokens, 0 disables)", effort: "Reasoning effort", auto: "Model default", background: "Background model", fallback: "Fallback model",
    same: "Model IDs on this connection. Leave blank for the main model and no fallback.", local: "Saving creates a character override.",
    other: "Enter another model ID", choose: "Use", empty: "Add a provider to select a model.",
    protocol: "Protocol", auth: "Authentication", login: "Continue with ChatGPT", wait: "Complete authorization on this node.",
    logout: "Disconnect", warning: "All characters using this login will lose access.", retry: "Retry", cancel: "Cancel",
    upgrade: "Update the node first.", shared: "Credential changes affect every character using this connection.", noModels: "No available models",
    acp: "Sign in to Antigravity CLI on this node. Use auto or an ID from agy models.",
  },
  ja: {
    global: "既定モデル", follow: "既定を使う", provider: "プロバイダー", add: "接続を追加", edit: "接続を管理",
    name: "接続名", remove: "接続を削除", confirm: "この接続を削除しますか？", back: "戻る", custom: "カスタム",
    advanced: "詳細設定", threshold: "自動圧縮のしきい値（トークン、0 で無効）", effort: "思考強度", auto: "デフォルト", background: "バックグラウンドモデル", fallback: "予備モデル",
    same: "同じ接続のモデル ID。空欄では主モデルを使い、予備は無効です。", local: "保存すると個別設定になります。",
    other: "他のモデル ID を入力", choose: "選択", empty: "接続を追加してモデルを選択してください。",
    protocol: "プロトコル", auth: "認証方法", login: "ChatGPT で続行", wait: "このノードで認証を完了してください。",
    logout: "接続解除", warning: "この認証を使う全キャラクターが利用できなくなります。", retry: "再試行", cancel: "キャンセル",
    upgrade: "ノードを更新してください。", shared: "認証情報の変更はこの接続を使う全員に適用されます。", noModels: "利用可能なモデルがありません",
    acp: "このノードで Antigravity CLI にログインしてください。auto または agy models の ID を使います。",
  },
};

type Props = Pick<AnimusShellProps, "appearance" | "t" | "nodeConfig" | "selectedChar" | "usagePanel"> & {
  client: AnimusClient; refresh: () => Promise<void>; onClose: () => void;
};
type Settings = Props & { llm: PublicLlmSettings };
type Options = ModelOptions & { background: string; fallback: string };
type Edit = NonNullable<NodeConfigPatch["llm"]>;
const input = "block w-full min-w-0 mt-1 rounded-md border border-[var(--border)] bg-[var(--bg)] px-3 py-2 text-[var(--fg)] focus:border-[var(--accent)]";
const action = "cursor-pointer rounded-md border border-[var(--accent-border)] bg-[var(--accent-soft)] px-3 py-2 disabled:opacity-50";
const row = "w-full flex items-center justify-between text-left gap-2 p-2.5 rounded-md cursor-pointer hover:bg-[var(--surface-muted)] aria-pressed:bg-[var(--accent-soft)] aria-pressed:text-[var(--accent)]";
const link = "cursor-pointer text-[var(--fg-muted)] hover:text-[var(--accent)]";
const clean = (s: string) => s.trim().replace(/\/+$/, "");
const preset = (c: ModelConnection) => providers.find(p => p.url && p.url === clean(c.base_url)
  && (c.backend === "chatgpt" || (p.backend ?? "responses") === c.backend)) ?? custom;

export function Models(props: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => { dialog.current?.showModal(); }, []);
  const { t, onClose, usagePanel, selectedChar, appearance } = props;
  const l = copy[appearance.locale];
  return <dialog ref={dialog} onClose={onClose} aria-label={t.modelLabel}
    className="m-auto w-[630px] max-w-[94vw] max-h-[90vh] rounded-xl border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] backdrop:bg-black/40 text-xs">
    <header className="flex items-center gap-3 border-b border-[var(--border)] px-5 py-4">
      <strong className="mr-auto text-sm truncate">{selectedChar ? selectedChar.display_name + " · " + t.modelLabel : l.global}</strong>
      {usagePanel}
      <button aria-label={t.closeSettings} className="cursor-pointer p-1" onClick={onClose}><CloseIcon /></button>
    </header>
    <ModelSettings {...props} />
  </dialog>;
}

export function ModelSettings(props: Props) {
  const { nodeConfig, t, appearance } = props;
  return nodeConfig?.llm.connections ? <Picker {...props} llm={nodeConfig.llm} /> :
    <p className="p-5">{nodeConfig ? copy[appearance.locale].upgrade : t.nodeOffline}</p>;
}

function Picker(props: Settings) {
  const { llm, t, selectedChar: ch, client, refresh, onClose, appearance } = props;
  const l = copy[appearance.locale];
  const follows = ch?.connection_id === "global";
  const active = (follows ? null : ch?.connection_id) || llm.connection_id;
  const current = ch?.model ?? llm.default_model;
  const globalName = llm.connections.find(c => c.id === llm.connection_id)?.name;
  const [browse, setBrowse] = useState(active);
  const conn = llm.connections.find(c => c.id === browse) ?? llm.connections[0];
  const [page, setPage] = useState<"pick" | "add" | "edit" | "advanced">(conn ? "pick" : "add");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [other, setOther] = useState("");
  const [catalog, setCatalog] = useState<{ id: string; label: string | null }[]>([]);
  const [options, setOptions] = useState<Options>({
    auto_compact_threshold_tokens: ch?.auto_compact_threshold_tokens ?? llm.auto_compact_threshold_tokens,
    max_steps: ch?.max_steps ?? llm.max_steps, max_recent_experiences: ch?.max_recent_experiences ?? llm.max_recent_experiences,
    reasoning_effort: (ch ? ch.reasoning_effort : llm.reasoning_effort) ?? "",
    background: ch?.background ?? llm.policy.background, fallback: ch?.fallback ?? llm.policy.fallback,
  });

  useEffect(() => {
    if (conn?.backend !== "chatgpt" || page !== "pick") return;
    let ignore = false;
    setCatalog([]);
    client.chatGptModels().then(list => {
      if (!ignore) { setCatalog(list); if (!list.length) setError(l.noModels); }
    }).catch(e => { if (!ignore) setError(String(e)); });
    return () => { ignore = true; };
  }, [conn?.backend, page, client, l]);

  function show(next: typeof page) {
    setError(""); setOther(""); setPage(next);
  }

  async function save(id: string, model: string, settings?: Options) {
    setBusy(true); setError("");
    try {
      if (ch) {
        await client.patchCharacter(ch.character_id, id === "global" ? { connection_id: id }
          : { connection_id: id, model, ...settings });
      } else {
        await client.patchConfig({ llm: { connection_id: id, default_model: model, ...settings } });
      }
      await refresh();
      if (ch) onClose();
      else show("pick");
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  if (page === "add" || page === "edit") return <ConnectionForm {...props}
    existing={page === "edit" ? conn : undefined}
    back={id => { if (id !== undefined) setBrowse(id); show("pick"); }} />;

  const choices = !conn ? [] : conn.backend === "chatgpt" ? catalog :
    [...new Set([...preset(conn).models, ...conn.models, ...(active === conn.id ? [current] : [])])]
      .filter(Boolean).map(id => ({ id, label: null }));
  return <fieldset className="min-w-0" disabled={busy}>
    {page === "advanced" ? <form className="space-y-4 p-5" onSubmit={e => { e.preventDefault(); void save(active, current, options); }}>
      <button type="button" className={link} onClick={() => show("pick")}>‹ {l.back}</button>
      <strong className="ml-4">{l.advanced} · {current}</strong>
      {follows && <p className="text-[var(--fg-muted)]">{l.local}</p>}
      <label className="block">{l.effort}
        <select className={input} value={options.reasoning_effort ?? ""} onChange={e => setOptions({ ...options, reasoning_effort: e.target.value })}>
          <option value="">{l.auto}</option>
          {["none","minimal","light","low","medium","high","xhigh","max"].map(v => <option key={v}>{v}</option>)}
        </select>
      </label>
      <div className="grid grid-cols-2 gap-3">
        {(["max_steps","max_recent_experiences"] as const).map(k => <label key={k}>{k === "max_steps" ? t.maxStepsLabel : t.maxExpsLabel}
          <input type="number" required min={k === "max_steps" ? 0 : 1} className={input} value={Number.isNaN(options[k]) ? "" : options[k]}
            onChange={e => setOptions({ ...options, [k]: e.target.valueAsNumber })} /></label>)}
        <label className="col-span-2">{l.threshold}
          {llm.auto_compact_threshold_tokens == null ? <p className="mt-1 text-[var(--fg-muted)]">{l.upgrade}</p> :
          <input type="number" required min={0} max={Number.MAX_SAFE_INTEGER} className={input}
            value={Number.isNaN(options.auto_compact_threshold_tokens) ? "" : options.auto_compact_threshold_tokens}
            onChange={e => setOptions({ ...options, auto_compact_threshold_tokens: e.target.valueAsNumber })} />}
        </label>
        {(conn?.backend === "agy" ? ["background"] as const : ["background","fallback"] as const).map(k => <label key={k}>{l[k]}
          <input className={input} value={options[k]} list="model-ids" onChange={e => setOptions({ ...options, [k]: e.target.value })} /></label>)}
        <datalist id="model-ids">{choices.map(m => <option key={m.id} value={m.id} />)}</datalist>
      </div>
      {conn?.backend !== "agy" && <p className="text-[var(--fg-muted)]">{l.same}</p>}
      <button className={action}>{t.saveConfig}</button>
    </form> : <>
      {ch && globalName && <div className="px-3 py-2 border-b border-[var(--border)]">
        <button className={row} aria-pressed={follows} onClick={() => void save("global", llm.default_model)}>
          <span>{follows && "✓ "}{l.follow}</span><span className="truncate">{globalName} · {llm.default_model}</span>
        </button>
      </div>}
      <div className="grid grid-cols-[39%_1fr] min-h-64">
        <section className="p-3 border-r border-[var(--border)]">
          <h3 className="px-2 py-1 mb-1 text-[var(--fg-muted)]">{l.provider}</h3>
          <div className="overflow-y-auto max-h-[40vh]">
            {llm.connections.map(c => <button key={c.id} className={row} aria-pressed={conn?.id === c.id}
              onClick={() => { setBrowse(c.id); setOther(""); setError(""); }}>
              <span className="truncate">{c.name}</span>
              <span className="text-[10px] opacity-75">{c.backend === "agy" ? "ACP" : c.backend === "chatgpt" ? "OAuth" : "API"}</span>
            </button>)}
          </div>
          <button className={row + " mt-1 text-[var(--accent)]"} onClick={() => show("add")}>＋ {l.add}</button>
        </section>
        <section className="min-w-0 p-3">
          <h3 className="px-2 py-1 mb-1 text-[var(--fg-muted)]">{t.modelLabel}</h3>
          {!conn && <p className="p-2">{l.empty}</p>}
          <div className="max-h-[40vh] overflow-y-auto">
            {conn && choices.map(m => {
              const checked = !follows && active === conn.id && current === m.id;
              return <button key={m.id} className={row} aria-pressed={checked} onClick={() => void save(conn.id, m.id)}>
                <span className="break-all">{m.label || m.id}</span>{checked && "✓"}
              </button>;
            })}
          </div>
          {conn && conn.backend !== "chatgpt" && <details key={conn.id} className="mt-2 px-2" open={choices.length === 0}>
            <summary className={link}>{l.other}</summary>
            <form className="flex gap-2 items-center mt-1" onSubmit={e => {
              e.preventDefault(); if (other.trim()) void save(conn.id, other.trim());
            }}>
              <input className={input} placeholder={l.other} value={other} onChange={e => setOther(e.target.value)} />
              {other.trim() && <button className={action + " shrink-0"}>{l.choose}</button>}
            </form>
          </details>}
        </section>
      </div>
      <footer className="flex justify-between border-t border-[var(--border)] p-4">
        <button className={link + " disabled:opacity-40"} disabled={!active} onClick={() => { setBrowse(active); show("advanced"); }}>{l.advanced} ›</button>
        {conn && <button className={link} onClick={() => show("edit")}>{l.edit} ›</button>}
      </footer>
    </>}
    {error && <p role="alert" className="p-4 break-all text-[var(--danger)]">{error}</p>}
  </fieldset>;
}

function ConnectionForm({ client, t, appearance, existing, back, llm, refresh }: Settings & {
  existing?: ModelConnection; back: (id?: string) => void;
}) {
  const l = copy[appearance.locale];
  const [provider, setProvider] = useState<Provider | undefined>(existing && preset(existing));
  const [backend, setBackend] = useState<ModelBackend>(existing?.backend ?? "responses");
  const [url, setUrl] = useState(existing?.base_url ?? "");
  const [name, setName] = useState(existing?.name ?? "");
  const [key, setKey] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [pending, setPending] = useState(false);
  const [connected, setConnected] = useState(false);
  const [revision, reload] = useState(0);
  const oauth = backend === "chatgpt";
  const acp = backend === "agy";

  function choose(p: Provider, mode: ModelBackend = p.backend ?? "responses") {
    setProvider(p); setBackend(mode); setUrl(p.url);
    const base = mode === "chatgpt" ? "ChatGPT" : p === custom ? l.custom : p.name;
    let label = base;
    for (let n = 2; llm.connections.some(c => c.name === label); n++) label = base + " " + n;
    setName(label); setKey(""); setError(""); setConnected(false); setPending(false);
  }

  useEffect(() => {
    if (!oauth) return;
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
        } else if (state.status) setError(state.status);
      } catch (e) {
        if (!stopped) { setPending(false); setError(String(e)); }
      }
    }
    void check();
    return () => { stopped = true; clearTimeout(timer); };
  }, [client, oauth, revision, l]);

  async function connect(reauthorize = false) {
    setBusy(true);
    setError("");
    try {
      if (!reauthorize && (connected || pending)) {
        if (connected && !window.confirm(l.warning)) return;
        await client.disconnectOAuth({ kind: "provider", id: "chatgpt" });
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

  async function change(edit: Edit) {
    setBusy(true); setError("");
    try {
      await client.patchConfig({ llm: edit });
      await refresh();
      back(edit.connection?.id ?? llm.connection_id);
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  return <form className="p-5" onSubmit={e => {
    e.preventDefault();
    if (!provider) return;
    void change({ connection: { id: existing?.id ?? crypto.randomUUID(), name: name.trim(), backend,
      base_url: existing?.base_url ?? clean(url), ...(!oauth && !acp && key.trim() ? { api_key: key.trim() } : {}) } });
  }}>
    <fieldset disabled={busy} className="space-y-4">
      <button type="button" className={link} onClick={() => back()}>‹ {l.back}</button>
      <strong className="ml-4">{existing ? l.edit : l.add}</strong>
      {!existing && <div className="grid grid-cols-3 gap-2">
        {providers.map(p => <button type="button" key={p.name} aria-pressed={p === provider}
          className={row + " border border-[var(--border)]"} onClick={() => choose(p)}>{p === custom ? l.custom : p.name}</button>)}
      </div>}
      {provider && <>
      <details open={Boolean(existing || provider === custom || llm.connections.some(c => preset(c) === provider))}>
        <summary className={link}>{l.name} · {name}</summary>
        <input aria-label={l.name} required className={input} value={name} onChange={e => setName(e.target.value)} />
      </details>
      {existing && <p className="text-[var(--fg-muted)] break-all">{provider === custom && existing.base_url + " · "}{l.shared}</p>}
      {!existing && provider === custom && <div className="grid grid-cols-[2fr_1fr] gap-3">
        <label>{t.baseUrlLabel}<input required type="url" className={input} value={url}
          onChange={e => { setUrl(e.target.value); setKey(""); }} /></label>
        <label>{l.protocol}<select value={backend} className={input} onChange={e => setBackend(e.target.value as ModelBackend)}>
          <option value="responses">Responses</option><option value="chat_completions">Chat Completions</option>
        </select></label>
      </div>}
      {!existing && provider === openai && <label className="block">{l.auth}
        <select className={input} value={backend} onChange={e => choose(openai, e.target.value as ModelBackend)}>
          <option value="responses">API Key</option><option value="chatgpt">ChatGPT · OAuth</option>
        </select>
      </label>}
      {acp ? <div className="space-y-2 rounded-md bg-[var(--surface-muted)] p-3 leading-relaxed">
        <code>agy acp --login</code>
        <p>{l.acp}</p>
      </div> : oauth ? <div className="flex items-center gap-3">
        <button type="button" className={action} onClick={() => connect()}>
          {pending ? l.cancel : connected ? l.logout : l.login}
        </button>
        {pending ? l.wait : connected ? t.configured : ""}
        {connected && !pending && <button type="button" className="cursor-pointer underline" onClick={() => connect(true)}>{l.login}</button>}
        {error && <button type="button" onClick={() => { setError(""); reload(n => n + 1); }}>{l.retry}</button>}
      </div> : <label className="block">API Key
        <input type="password" autoComplete="off" className={input} value={key}
          placeholder={existing?.api_key_set ? t.apiKeyKeepPlaceholder : "API Key"} onChange={e => setKey(e.target.value)} />
      </label>}
      <div className="flex justify-between items-center">
        <button className={action} disabled={!name.trim() || !clean(url) ||
          (oauth ? pending || !connected : !acp && !existing?.api_key_set && !key.trim() && provider !== custom)}>
          {busy ? t.saving : t.saveConfig}
        </button>
        {existing && <button type="button" className="cursor-pointer text-[var(--danger)]" onClick={() => {
          if (window.confirm(l.confirm)) void change({ delete_connection: existing.id });
        }}>{l.remove}</button>}
      </div>
      </>}
      {error && <p role="alert" className="break-all text-[var(--danger)]">{error}</p>}
    </fieldset>
  </form>;
}
