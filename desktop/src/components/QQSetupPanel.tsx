import React, { useEffect, useState } from "react";
import type { AnimusClient, PluginPatch, PluginRecord } from "@animus/client";
import type { Locale } from "../i18n";
import { PluginOAuthPanel } from "./PluginOAuthPanel";

type Protocol = "onebot11" | "milky";
type Identity = {
  uin: string;
  nickname: string;
  implementation?: string;
  version?: string;
  operations?: string[];
};
type Screen = "home" | "napcat" | "existing" | "yogurt";

interface QQSetupPanelProps {
  /** Target device id; the panel performs all actions on this device. */
  device: string;
  /** Existing QQ number that must match when adding a device to an account. */
  expectedUin?: string;
  client: AnimusClient;
  record: PluginRecord;
  locale: Locale;
  onRefresh: () => Promise<void>;
  onPatchPlugin: (id: string, patch: PluginPatch) => Promise<void>;
}

const button =
  "px-2.5 py-1 rounded border border-[var(--border)] hover:bg-[var(--accent-soft)] cursor-pointer disabled:opacity-50";
const input =
  "w-full px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]";

/**
 * QQ onboarding: NapCat (new), an existing OneBot 11/Milky service, or the
 * advanced Yogurt signing setup. Only a confirmed probe result is saved.
 */
export const QQSetupPanel: React.FC<QQSetupPanelProps> = ({
  device,
  expectedUin,
  client,
  record,
  locale,
  onRefresh,
  onPatchPlugin,
}) => {
  const t = (zh: string, en: string, ja: string) =>
    locale === "zh" ? zh : locale === "ja" ? ja : en;
  const [screen, setScreen] = useState<Screen>("home");
  const [protocol, setProtocol] = useState<Protocol>("onebot11");
  const [picked, setPicked] = useState(false);
  const [endpoint, setEndpoint] = useState("");
  const [token, setToken] = useState("");
  const [identity, setIdentity] = useState<Identity | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);
  const [reveal, setReveal] = useState(false);
  const external = record.settings?.managed === false;
  const previous = record.settings?.protocol === "onebot11" ? "onebot11" : "milky";
  const bound = String(record.settings?.bound_uin ?? expectedUin ?? "");
  const connected = Boolean(record.auth_status?.connected);

  useEffect(() => {
    setScreen("home");
    setPicked(false);
    setIdentity(null);
    setError("");
    setToken("");
    setEndpoint("");
    setCopied(false);
    setReveal(false);
  }, [record.id, record.revision]);

  function entry(kind: Screen, nextProtocol?: Protocol) {
    setIdentity(null);
    setError("");
    setToken("");
    setCopied(false);
    setPicked(Boolean(nextProtocol));
    if (nextProtocol) setProtocol(nextProtocol);
    setEndpoint(
      external && (nextProtocol ?? previous) === previous
        ? String(record.settings?.endpoint ?? "")
        : "http://127.0.0.1:3000",
    );
    setScreen(kind);
  }

  async function check(confirm: boolean) {
    setBusy(true);
    setError("");
    try {
      const settings = {
        protocol,
        endpoint: endpoint.trim().replace(/\/+$/, ""),
        token: token.trim(),
      };
      const result = await client.probeQQ(settings);
      if ((bound && result.uin !== bound) || (identity && result.uin !== identity.uin)) {
        setIdentity(null);
        throw new Error(
          t(
            "账号不匹配，请在协议端切换账号",
            "Switch accounts in the provider",
            "接続先のアカウントを確認してください",
          ),
        );
      }
      if (!confirm || !identity) {
        setIdentity(result);
        return;
      }
      await onPatchPlugin("qq", {
        settings: { ...settings, managed: false, bound_uin: result.uin },
      });
      await onRefresh();
      setScreen("home");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  function generateToken() {
    setToken(
      Array.from(crypto.getRandomValues(new Uint8Array(32)), (b) =>
        b.toString(16).padStart(2, "0"),
      ).join(""),
    );
    setIdentity(null);
    setCopied(false);
  }

  async function copyToken() {
    if (!token) return;
    try {
      if (window.animusDesktop?.copyText) {
        await window.animusDesktop.copyText(token);
      } else {
        await navigator.clipboard.writeText(token);
      }
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      setError(t("复制失败", "Copy failed", "コピー失敗"));
    }
  }

  function form(nextProtocol: Protocol) {
    const onebot = nextProtocol === "onebot11";
    return (
      <fieldset disabled={busy} className="space-y-2 rounded border border-[var(--border)] p-3 text-[11px]">
        {onebot ? (
          <>
            <button
              type="button"
              className="text-[var(--accent)] underline"
              onClick={() =>
                void window.animusDesktop?.openExternal?.("https://github.com/NapNeko/NapCatQQ")
              }
            >
              {t("打开 NapCat 安装说明 ↗", "NapCat installation guide ↗", "NapCat 導入ガイド ↗")}
            </button>
            <p>
              {t(
                "在电脑上启动 NapCat 并扫码。打开网络配置，添加 OneBot 11 HTTP 服务，监听 127.0.0.1，端口须与下方一致。第三方客户端需保持运行，账号可能受限。",
                "Start NapCat, scan in NapCat, then add an HTTP Server on 127.0.0.1 using the port below. Keep it running. Account restrictions are possible.",
                "NapCat でログインし、HTTP サーバーを 127.0.0.1 と下記ポートに設定します。常駐が必要で、アカウントが制限される場合があります。",
              )}
            </p>
          </>
        ) : (
          <p>
            {t(
              "在 Milky HTTP 配置中找到 host、port 和 accessToken。地址不含 /api。",
              "Find host, port and accessToken in Milky HTTP settings. Omit /api.",
              "Milky HTTP 設定で host、port、accessToken を確認し、/api は省いてください。",
            )}
          </p>
        )}
        <label className="block">
          {onebot ? "OneBot" : "Milky"} {t("HTTP 地址", "HTTP URL", "HTTP アドレス")}
          <input
            className={input}
            value={endpoint}
            onChange={(e) => {
              setEndpoint(e.target.value);
              setToken("");
              setCopied(false);
              setIdentity(null);
            }}
          />
        </label>
        <p>
          {t(
            "已有服务请复制 HTTP 访问密钥。新建时可生成密钥，复制到服务的 Token 栏，保存并启动服务。不要填写管理面板密码。",
            "Paste the HTTP token, or generate one and copy it to the server Token field before starting it. Never use the admin password.",
            "HTTP トークンを入力するか、生成してサーバーの Token 欄に貼り付けて起動します。管理パスワードは使用しないでください。",
          )}
        </p>
        <div className="flex gap-1.5">
          <input
            className={input}
            type={reveal ? "text" : "password"}
            aria-label="HTTP Token"
            autoComplete="off"
            value={token}
            onChange={(e) => {
              setToken(e.target.value);
              setCopied(false);
              setIdentity(null);
            }}
          />
          <button type="button" className={button} disabled={!token} onClick={() => setReveal(v => !v)}>
            {reveal ? t("隐藏", "Hide", "隠す") : t("显示", "Show", "表示")}
          </button>
          <button type="button" className={button} disabled={!token} onClick={() => void copyToken()}>
            {copied ? t("已复制", "Copied", "コピー済み") : t("复制密钥", "Copy token", "トークンをコピー")}
          </button>
        </div>
        <div className="flex flex-wrap gap-2">
          <button type="button" className={button} onClick={generateToken}>
            {t("生成访问密钥", "Generate token", "トークンを生成")}
          </button>
          <button
            type="button"
            className={button}
            disabled={!token.trim() || !endpoint.trim()}
            onClick={() => void check(false)}
          >
            {t("检查连接", "Check connection", "接続確認")}
          </button>
        </div>
        {identity && (
          <>
            <p>
              {identity.nickname} · {identity.uin}
            </p>
            {(identity.implementation || identity.version) && (
              <p>{[identity.implementation, identity.version].filter(Boolean).join(" ")}</p>
            )}
            {identity.operations?.length ? <p>{identity.operations.join(", ")}</p> : null}
            <button type="button" className={button} onClick={() => void check(true)}>
              {t("连接此账号", "Connect account", "このアカウントを接続")}
            </button>
          </>
        )}
        {error && (
          <p role="alert" className="text-red-500">
            {error}
          </p>
        )}
      </fieldset>
    );
  }

  if (screen === "yogurt") {
    return (
      <div className="space-y-2">
        <div className="flex justify-between items-center text-[11px]">
          <strong>{t("高级 · 使用 Yogurt", "Advanced · Use Yogurt", "詳細 · Yogurt を使用")}</strong>
          <button type="button" className={button} onClick={() => setScreen("home")}>
            {t("返回", "Back", "戻る")}
          </button>
        </div>
        <PluginOAuthPanel client={client} record={record} locale={locale} onRefresh={onRefresh} />
      </div>
    );
  }

  if (screen === "napcat" || screen === "existing") {
    const chooseProtocol = screen === "existing" && !picked;
    return (
      <div className="space-y-2 text-[11px]">
        <div className="flex justify-between items-center">
          <strong>
            {screen === "napcat"
              ? "NapCat · OneBot 11"
              : t("连接已有服务", "Connect existing service", "既存サービスに接続")}
          </strong>
          <button type="button" className={button} onClick={() => setScreen("home")}>
            {t("返回", "Back", "戻る")}
          </button>
        </div>
        {chooseProtocol ? (
          <div className="flex flex-wrap gap-2">
            <button type="button" className={button} onClick={() => entry("existing", "onebot11")}>
              OneBot 11
            </button>
            <button type="button" className={button} onClick={() => entry("existing", "milky")}>
              Milky
            </button>
          </div>
        ) : (
          form(protocol)
        )}
      </div>
    );
  }

  if (external) {
    return (
      <div className="space-y-2 text-[11px]">
        <div className="text-[10px] text-[var(--fg-muted)]">
          {t("目标设备", "Target device", "対象端末")}: {device}
        </div>
        <p>
          {previous === "onebot11" ? "OneBot 11" : "Milky"} ·{" "}
          {bound || record.settings?.endpoint?.toString()}
        </p>
        <div className="flex flex-wrap gap-2">
          <button type="button" className={button} onClick={() => entry("existing", previous)}>
            {t("重新配置连接", "Reconfigure connection", "接続を再設定")}
          </button>
          <button
            type="button"
            className={button}
            onClick={() => void onPatchPlugin("qq", { settings: { managed: true } })}
          >
            {t("改回内置 Yogurt", "Use Yogurt", "内蔵 Yogurt に戻す")}
          </button>
        </div>
      </div>
    );
  }

  if (connected) {
    return <PluginOAuthPanel client={client} record={record} locale={locale} onRefresh={onRefresh} />;
  }

  return (
    <div className="space-y-2 text-[11px]">
      <div className="text-[10px] text-[var(--fg-muted)]">
        {t("目标设备", "Target device", "対象端末")}: {device}
      </div>
      <div className="flex flex-wrap gap-2">
        <button type="button" className={button} onClick={() => entry("napcat", "onebot11")}>
          {t("用 NapCat 接入", "Connect with NapCat", "NapCat で接続")}
        </button>
        <button type="button" className={button} onClick={() => entry("existing")}>
          {t("连接已有服务", "Connect existing service", "既存サービスに接続")}
        </button>
        <button type="button" className={button} onClick={() => setScreen("yogurt")}>
          {t("高级 · 使用 Yogurt", "Advanced · Use Yogurt", "詳細 · Yogurt を使用")}
        </button>
      </div>
    </div>
  );
};
