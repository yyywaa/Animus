import React, { useEffect, useState } from "react";
import type { AnimusClient, PluginPatch, PluginRecord } from "@animus/client";
import type { Locale } from "../i18n";
import { PluginOAuthPanel } from "./PluginOAuthPanel";

interface QqConnectionPanelProps {
  client: AnimusClient;
  record: PluginRecord;
  locale: Locale;
  onRefresh: () => Promise<void>;
  onPatchPlugin: (id: string, patch: PluginPatch) => Promise<void>;
}

type Protocol = "onebot11" | "milky";
type Identity = { uin: string; nickname: string; implementation?: string; version?: string; operations?: string[] };

const button = "px-2.5 py-1 rounded border border-[var(--border)] hover:bg-[var(--accent-soft)] cursor-pointer disabled:opacity-50";
const input = "w-full px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]";

export const QqConnectionPanel: React.FC<QqConnectionPanelProps> = ({
  client, record, locale, onRefresh, onPatchPlugin,
}) => {
  const t = (zh: string, en: string, ja: string) => locale === "zh" ? zh : locale === "ja" ? ja : en;
  const external = record.settings?.managed === false;
  const [mode, setMode] = useState<Protocol | null>(null);
  const [endpoint, setEndpoint] = useState("");
  const [token, setToken] = useState("");
  const [identity, setIdentity] = useState<Identity | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);
  const onebot = mode === "onebot11";
  const previous = record.settings?.protocol === "onebot11" ? "onebot11" : "milky";
  const bound = String(record.settings?.bound_uin ?? "");

  function choose(protocol: Protocol | null) {
    setMode(protocol);
    setEndpoint(external && protocol === previous ? String(record.settings?.endpoint ?? "") : "http://127.0.0.1:3000");
    setToken("");
    setIdentity(null);
    setError("");
    setCopied(false);
  }

  useEffect(() => { choose(null); }, [record.id, record.revision]);

  async function check(confirm: boolean) {
    if (!mode) return;
    setBusy(true);
    setError("");
    try {
      const settings = { protocol: mode, endpoint: endpoint.trim().replace(/\/+$/, ""), token: token.trim() };
      const result = await client.probeQQ(settings);
      if ((bound && result.uin !== bound) || (identity && result.uin !== identity.uin)) {
        setIdentity(null);
        throw new Error(t("账号不匹配，请在协议端切换账号", "Switch accounts in the provider", "接続先のアカウントを確認してください"));
      }
      if (!confirm || !identity) {
        setIdentity(result);
        return;
      }
      await onPatchPlugin("qq", { settings: { ...settings, managed: false, bound_uin: result.uin } });
      choose(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  if (!mode) {
    return <div className="space-y-2 text-[11px]">
      {external && <p>{previous === "onebot11" ? "OneBot 11" : "Milky"} · {bound || record.settings?.endpoint?.toString()}</p>}
      {!record.auth_status?.connected && <div className="flex flex-wrap gap-2">
        <button className={button} onClick={() => choose("onebot11")}>NapCat · OneBot 11</button>
        <button className={button} onClick={() => choose("milky")}>{t("使用外部 Milky", "External Milky", "外部 Milky を使用")}</button>
      </div>}
      {external ? (
        <button className={button} onClick={() => void onPatchPlugin("qq", { settings: { managed: true } })}>
          {t("改回内置 Yogurt", "Use Yogurt", "内蔵 Yogurt に戻す")}
        </button>
      ) : <PluginOAuthPanel client={client} record={record} locale={locale} onRefresh={onRefresh} />}
    </div>;
  }

  return <fieldset disabled={busy} className="space-y-2 rounded border border-[var(--border)] p-3 text-[11px]">
    <div className="flex justify-between items-center">
      <strong>{onebot ? "NapCat · OneBot 11" : "Milky"}</strong>
      <button className={button} onClick={() => choose(null)}>{t("返回", "Back", "戻る")}</button>
    </div>
    {onebot ? <>
      <button className="text-[var(--accent)] underline" onClick={() => void window.animusDesktop?.openExternal?.("https://github.com/NapNeko/NapCatQQ")}>
        {t("打开 NapCat 安装说明 ↗", "NapCat installation guide ↗", "NapCat 導入ガイド ↗")}
      </button>
      <p>{t("在电脑上启动 NapCat 并扫码。打开网络配置，添加 OneBot 11 HTTP 服务，监听 127.0.0.1，端口须与下方一致。第三方客户端需保持运行，账号可能受限。", "Start NapCat, scan in NapCat, then add an HTTP Server on 127.0.0.1 using the port below. Keep it running. Account restrictions are possible.", "NapCat でログインし、HTTP サーバーを 127.0.0.1 と下記ポートに設定します。常駐が必要で、アカウントが制限される場合があります。")}</p>
    </> : <p>{t("在 Milky HTTP 配置中找到 host、port 和 accessToken。地址不含 /api。", "Find host, port and accessToken in Milky HTTP settings. Omit /api.", "Milky HTTP 設定で host、port、accessToken を確認し、/api は省いてください。")}</p>}
    <label className="block">{onebot ? "OneBot" : "Milky"} {t("HTTP 地址", "HTTP URL", "HTTP アドレス")}
      <input className={input} value={endpoint} onChange={e => {setEndpoint(e.target.value); setToken(""); setCopied(false); setIdentity(null);}}/>
    </label>
    <p>{t("已有服务请复制 HTTP 访问密钥。新建时可生成密钥，复制到服务的 Token 栏，保存并启动服务。不要填写管理面板密码。", "Paste the HTTP token, or generate one and copy it to the server Token field before starting it. Never use the admin password.", "HTTP トークンを入力するか、生成してサーバーの Token 欄に貼り付けて起動します。管理パスワードは使用しないでください。")}</p>
    <input className={input} type="password" aria-label="HTTP Token" autoComplete="off" value={token} onChange={e => {setToken(e.target.value); setCopied(false); setIdentity(null);}}/>
    <div className="flex flex-wrap gap-2">
      <button className={button} onClick={() => {
        setToken(Array.from(crypto.getRandomValues(new Uint8Array(32)), b => b.toString(16).padStart(2, "0")).join(""));
        setIdentity(null); setCopied(false);
      }}>{t("生成访问密钥", "Generate token", "トークンを生成")}</button>
      <button className={button} disabled={!token} onClick={() => void (window.animusDesktop?.copyText
        ? window.animusDesktop.copyText(token)
        : navigator.clipboard.writeText(token)
      ).then(() => setCopied(true), () => setError(t("复制失败", "Copy failed", "コピー失敗")))}>
        {copied ? "✓" : t("复制密钥", "Copy token", "トークンをコピー")}
      </button>
      <button className={button} disabled={!token.trim() || !endpoint.trim()} onClick={() => void check(false)}>{t("检查连接", "Check connection", "接続確認")}</button>
    </div>
    {identity && <>
      <p>{identity.nickname} · {identity.uin}</p>
      {(identity.implementation || identity.version) && <p>{[identity.implementation, identity.version].filter(Boolean).join(" ")}</p>}
      {identity.operations?.length ? <p>{identity.operations.join(", ")}</p> : null}
      <button className={button} onClick={() => void check(true)}>{t("连接此账号", "Connect account", "このアカウントを接続")}</button>
    </>}
    {error && <p role="alert" className="text-red-500">{error}</p>}
  </fieldset>;
};
