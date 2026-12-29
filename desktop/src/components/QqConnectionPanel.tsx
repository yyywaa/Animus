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

type QqLabels = {
  advanced: string;
  signApiUrl: string;
  protocolVersion: string;
  save: string;
  useExternal: string;
  externalTitle: string;
  externalHint: string;
  endpoint: string;
  token: string;
  keepToken: string;
  useBuiltin: string;
  saved: string;
  endpointRequired: string;
};

const qqLabels: Record<Locale, QqLabels> = {
  zh: {
    advanced: "高级设置",
    signApiUrl: "签名服务地址",
    protocolVersion: "QQ 协议版本",
    save: "保存",
    useExternal: "使用外部 Milky",
    externalTitle: "外部 Milky",
    externalHint: "外部模式下不托管协议端；本机回环 HTTP 或远程 HTTPS。",
    endpoint: "Milky HTTP 地址",
    token: "Milky Access Token",
    keepToken: "留空保留现有令牌",
    useBuiltin: "改回内置 Yogurt",
    saved: "已保存。",
    endpointRequired: "请填写 Milky HTTP 地址。",
  },
  en: {
    advanced: "Advanced",
    signApiUrl: "Signing service URL",
    protocolVersion: "QQ protocol version",
    save: "Save",
    useExternal: "Use external Milky",
    externalTitle: "External Milky",
    externalHint: "External mode does not manage the protocol runtime; use loopback HTTP or remote HTTPS.",
    endpoint: "Milky HTTP endpoint",
    token: "Milky access token",
    keepToken: "Leave blank to keep the existing token",
    useBuiltin: "Use built-in Yogurt",
    saved: "Saved.",
    endpointRequired: "Enter a Milky HTTP endpoint.",
  },
  ja: {
    advanced: "詳細設定",
    signApiUrl: "署名サービス URL",
    protocolVersion: "QQ プロトコルバージョン",
    save: "保存",
    useExternal: "外部 Milky を使用",
    externalTitle: "外部 Milky",
    externalHint: "外部モードではプロトコル実行環境を管理しません。ローカルループバック HTTP または HTTPS を指定してください。",
    endpoint: "Milky HTTP アドレス",
    token: "Milky アクセストークン",
    keepToken: "空欄なら既存のトークンを保持",
    useBuiltin: "内蔵 Yogurt に戻す",
    saved: "保存しました。",
    endpointRequired: "Milky HTTP アドレスを入力してください。",
  },
};

function defaultField(record: PluginRecord, key: string, fallback: string): string {
  const value = record.settings?.[key];
  if (typeof value === "string") return value;
  const field = record.config_schema?.find((item) => item.key === key);
  if (typeof field?.default === "string") return field.default;
  if (typeof field?.default === "number") return String(field.default);
  return fallback;
}

export const QqConnectionPanel: React.FC<QqConnectionPanelProps> = ({
  client,
  record,
  locale,
  onRefresh,
  onPatchPlugin,
}) => {
  const labels = qqLabels[locale];
  const managed = record.settings?.managed !== false;
  const configuredToken = record.configured_secrets?.includes("token") ?? false;
  const [signApiUrl, setSignApiUrl] = useState(() =>
    defaultField(record, "sign_api_url", "https://sign.lagrangecore.org/"),
  );
  const [protocolVersion, setProtocolVersion] = useState(() =>
    defaultField(record, "protocol_version", "46494"),
  );
  const [endpoint, setEndpoint] = useState(() =>
    defaultField(record, "endpoint", "http://127.0.0.1:3000"),
  );
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ ok: boolean; msg: string } | null>(null);

  useEffect(() => {
    setSignApiUrl(defaultField(record, "sign_api_url", "https://sign.lagrangecore.org/"));
    setProtocolVersion(defaultField(record, "protocol_version", "46494"));
    setEndpoint(defaultField(record, "endpoint", "http://127.0.0.1:3000"));
    setToken("");
    setFeedback(null);
  }, [record.id, record.settings, record.config_schema]);

  async function patch(settings: Record<string, unknown>) {
    setBusy(true);
    setFeedback(null);
    try {
      await onPatchPlugin("qq", { settings });
      setFeedback({ ok: true, msg: labels.saved });
    } catch (error) {
      setFeedback({ ok: false, msg: error instanceof Error ? error.message : String(error) });
    } finally {
      setBusy(false);
    }
  }

  async function saveAdvanced() {
    await patch({
      sign_api_url: signApiUrl.trim(),
      protocol_version: protocolVersion.trim(),
    });
  }

  async function saveExternal() {
    if (!endpoint.trim()) {
      setFeedback({ ok: false, msg: labels.endpointRequired });
      return;
    }
    const settings: Record<string, unknown> = { endpoint: endpoint.trim() };
    if (token.trim()) settings.token = token.trim();
    await patch(settings);
    setToken("");
  }

  const button =
    "px-2.5 py-1 rounded text-[11px] border border-[var(--accent)] text-[var(--accent)] hover:bg-[var(--accent-soft)] cursor-pointer disabled:opacity-50";
  const secondary =
    "px-2.5 py-1 rounded text-[11px] border border-[var(--border)] text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer disabled:opacity-50";
  const input =
    "w-full px-2 py-1 rounded text-[11px] border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]";

  if (!managed) {
    return (
      <div className="p-2.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] space-y-2">
        <div className="text-[11px] font-medium text-[var(--fg)]">{labels.externalTitle}</div>
        <p className="text-[10px] text-[var(--fg-muted)]">{labels.externalHint}</p>
        <label className="block space-y-0.5">
          <span className="text-[10px] text-[var(--fg-muted)]">{labels.endpoint}</span>
          <input
            type="text"
            aria-label={labels.endpoint}
            value={endpoint}
            disabled={busy}
            onChange={(event) => setEndpoint(event.target.value)}
            className={input}
          />
        </label>
        <label className="block space-y-0.5">
          <span className="text-[10px] text-[var(--fg-muted)]">{labels.token}</span>
          <input
            type="password"
            autoComplete="off"
            aria-label={labels.token}
            value={token}
            disabled={busy}
            placeholder={configuredToken ? labels.keepToken : ""}
            onChange={(event) => setToken(event.target.value)}
            className={input}
          />
        </label>
        <div className="flex items-center gap-1.5">
          <button type="button" disabled={busy} onClick={() => void saveExternal()} className={button}>
            {labels.save}
          </button>
          <button type="button" disabled={busy} onClick={() => void patch({ managed: true })} className={secondary}>
            {labels.useBuiltin}
          </button>
        </div>
        {feedback && (
          <div className={`text-[10px] ${feedback.ok ? "text-emerald-500" : "text-red-500"}`}>
            {feedback.msg}
          </div>
        )}
      </div>
    );
  }

  return (
    <>
      <PluginOAuthPanel client={client} record={record} locale={locale} onRefresh={onRefresh} />
      <details className="p-2.5 rounded border border-[var(--border)] bg-[var(--surface-muted)]">
        <summary className="cursor-pointer text-[11px] font-medium text-[var(--fg)]">
          {labels.advanced}
        </summary>
        <div className="space-y-2 pt-2">
          <label className="block space-y-0.5">
            <span className="text-[10px] text-[var(--fg-muted)]">{labels.signApiUrl}</span>
            <input
              type="text"
              aria-label={labels.signApiUrl}
              value={signApiUrl}
              disabled={busy}
              onChange={(event) => setSignApiUrl(event.target.value)}
              className={input}
            />
          </label>
          <label className="block space-y-0.5">
            <span className="text-[10px] text-[var(--fg-muted)]">{labels.protocolVersion}</span>
            <input
              type="text"
              aria-label={labels.protocolVersion}
              value={protocolVersion}
              disabled={busy}
              onChange={(event) => setProtocolVersion(event.target.value)}
              className={input}
            />
          </label>
          <div className="flex items-center gap-1.5">
            <button type="button" disabled={busy} onClick={() => void saveAdvanced()} className={button}>
              {labels.save}
            </button>
            <button type="button" disabled={busy} onClick={() => void patch({ managed: false })} className={secondary}>
              {labels.useExternal}
            </button>
          </div>
          {feedback && (
            <div className={`text-[10px] ${feedback.ok ? "text-emerald-500" : "text-red-500"}`}>
              {feedback.msg}
            </div>
          )}
        </div>
      </details>
    </>
  );
};
