import React, { useEffect, useRef, useState } from "react";
import { QRCodeSVG } from "qrcode.react";
import type {
  AnimusClient,
  OAuthFlowStatusView,
  OAuthStartResult,
  PluginRecord,
} from "@animus/client";
import type { Locale } from "../i18n";
import { qrFlowView } from "../oauthFlow";

interface PluginOAuthPanelProps {
  client: AnimusClient;
  record: PluginRecord;
  locale: Locale;
  onRefresh: () => Promise<void>;
}

type QrLabels = {
  connected: string;
  notSigned: string;
  reconnect: string;
  disconnect: string;
  qrLogin: string;
  qrHint: string;
  qrHelp: string;
  qrCancel: string;
  qrPreparing: string;
  qrWaiting: string;
  qrScanned: string;
  qrConfirming: string;
  qrCancelled: string;
  qrSubmitted: string;
  signedIn: string;
  disconnected: string;
};

const qrLabels: Record<Locale, QrLabels> = {
  zh: {
    connected: "已连接",
    notSigned: "未登录",
    reconnect: "重新扫码",
    disconnect: "退出登录",
    qrLogin: "登录 QQ",
    qrHint: "填写 QQ 号和签名 Token。签名 Token 按 SignApiGuide 申请并绑定 QQ 号，不是 Milky Token。",
    qrHelp: "如何申请签名 Token ↗",
    qrCancel: "取消登录",
    qrPreparing: "正在准备协议端…",
    qrWaiting: "请用手机 QQ 扫码登录",
    qrScanned: "已扫码，请在手机 QQ 确认",
    qrConfirming: "正在确认登录…",
    qrCancelled: "已取消登录。",
    qrSubmitted: "登录流程已启动。",
    signedIn: "登录成功。",
    disconnected: "已退出登录。",
  },
  en: {
    connected: "Connected",
    notSigned: "Not signed in",
    reconnect: "Scan again",
    disconnect: "Sign out",
    qrLogin: "Sign in to QQ",
    qrHint: "Enter your QQ number and signing token. Request the signing token through SignApiGuide and bind it to the QQ number; it is not the Milky token.",
    qrHelp: "How to get a signing token ↗",
    qrCancel: "Cancel login",
    qrPreparing: "Preparing the protocol runtime…",
    qrWaiting: "Scan with mobile QQ to sign in",
    qrScanned: "Scanned. Confirm on mobile QQ.",
    qrConfirming: "Confirming sign-in…",
    qrCancelled: "Login cancelled.",
    qrSubmitted: "Login flow started.",
    signedIn: "Signed in.",
    disconnected: "Signed out.",
  },
  ja: {
    connected: "接続済み",
    notSigned: "未接続",
    reconnect: "再スキャン",
    disconnect: "ログアウト",
    qrLogin: "QQ にログイン",
    qrHint: "QQ 番号と署名トークンを入力してください。署名トークンは SignApiGuide で申請し QQ 番号に紐付けます。Milky トークンではありません。",
    qrHelp: "署名トークンの申請方法 ↗",
    qrCancel: "ログインをキャンセル",
    qrPreparing: "プロトコル実行環境を準備中…",
    qrWaiting: "手機の QQ でスキャンしてログイン",
    qrScanned: "スキャン済み。手機の QQ で確認してください。",
    qrConfirming: "ログインを確認中…",
    qrCancelled: "ログインをキャンセルしました。",
    qrSubmitted: "ログインを開始しました。",
    signedIn: "ログインしました。",
    disconnected: "ログアウトしました。",
  },
};

export const PluginOAuthPanel: React.FC<PluginOAuthPanelProps> = ({
  client,
  record,
  locale,
  onRefresh,
}) => {
  const status = record.auth_status;
  const isCredentials = status?.auth_kind === "credentials" || status?.flow === "credentials";
  const isQr = status?.flow === "qr" || status?.auth_kind === "qr";
  const labels = qrLabels[locale];
  const [busy, setBusy] = useState(false);
  const [activeFlow, setActiveFlow] = useState<OAuthStartResult | null>(null);
  const [flowStatus, setFlowStatus] = useState<OAuthFlowStatusView | null>(null);
  const [showManual, setShowManual] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [credentialValues, setCredentialValues] = useState<Record<string, string>>({});
  const [feedback, setFeedback] = useState<{ ok: boolean; msg: string } | null>(null);
  const pendingQrFlow = useRef<string | null>(null);

  useEffect(() => {
    if (!activeFlow) return;
    let cancelled = false;
    const poll = async () => {
      try {
        const view = await client.getOAuthFlowStatus(activeFlow.flow_id);
        if (cancelled) return;
        setFlowStatus(view);
        if (view.status === "completed") {
          pendingQrFlow.current = null;
          setActiveFlow(null);
          setManualInput("");
          setShowManual(false);
          setFeedback({
            ok: true,
            msg: isQr ? labels.signedIn : "Signed in and reloaded.",
          });
          await onRefresh();
        } else if (view.status === "failed" || view.status === "expired") {
          pendingQrFlow.current = null;
          setActiveFlow(null);
          setFeedback({
            ok: false,
            msg: view.error ?? (isQr ? labels.qrCancelled : `OAuth ${view.status}`),
          });
        }
      } catch {
        // Keep waiting while the user completes sign-in.
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 2000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [activeFlow, client, onRefresh, isQr, labels]);

  useEffect(
    () => () => {
      const flowId = pendingQrFlow.current;
      if (flowId) {
        pendingQrFlow.current = null;
        void client.cancelOAuthFlow(flowId).catch(() => {});
      }
    },
    [client],
  );

  if (!status) return null;

  const qr = qrFlowView(flowStatus);
  const qrStageText =
    qr.message ??
    (qr.stage === "waiting_scan"
      ? labels.qrWaiting
      : qr.stage === "scanned"
        ? labels.qrScanned
        : qr.stage === "confirming"
          ? labels.qrConfirming
          : labels.qrPreparing);

  async function openInBrowser(url: string) {
    if (window.animusDesktop?.openExternal) {
      await window.animusDesktop.openExternal(url);
    } else {
      window.open(url, "_blank", "noopener,noreferrer");
    }
  }

  async function startFlow(fields?: Record<string, string>) {
    setBusy(true);
    setFeedback(null);
    setFlowStatus(null);
    try {
      const started = await client.startOAuth(
        { kind: "plugin", id: record.id },
        fields ? { fields } : undefined,
      );
      setActiveFlow(started);
      if (started.flow === "qr") {
        pendingQrFlow.current = started.flow_id;
        setFeedback({ ok: true, msg: labels.qrSubmitted });
        if (fields) {
          setCredentialValues((prev) => {
            const next = { ...prev };
            for (const field of status?.fields ?? []) {
              if (field.type === "secret") next[field.key] = "";
            }
            return next;
          });
        }
      } else {
        const targetUrl =
          started.authorize_url ?? started.verification_uri_complete ?? started.verification_uri;
        if (targetUrl) {
          await openInBrowser(targetUrl);
        }
        setFeedback({
          ok: true,
          msg:
            started.flow === "device_code"
              ? `Enter code ${started.user_code ?? ""} in browser...`
              : "Browser opened. Complete sign-in to connect.",
        });
      }
    } catch (e) {
      setFeedback({ ok: false, msg: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  }

  async function handleQrLogin(e: React.FormEvent) {
    e.preventDefault();
    await startFlow(credentialValues);
  }

  async function handleCancelQr() {
    if (!activeFlow) return;
    setBusy(true);
    try {
      await client.cancelOAuthFlow(activeFlow.flow_id);
      pendingQrFlow.current = null;
      setActiveFlow(null);
      setFlowStatus(null);
      setFeedback({ ok: true, msg: labels.qrCancelled });
    } catch (e) {
      setFeedback({ ok: false, msg: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  }

  async function handleManualComplete(e: React.FormEvent) {
    e.preventDefault();
    if (!activeFlow || !manualInput.trim()) return;
    setBusy(true);
    setFeedback(null);
    try {
      await client.completeOAuthManual(activeFlow.flow_id, manualInput.trim());
      setActiveFlow(null);
      setFlowStatus(null);
      setManualInput("");
      setShowManual(false);
      setFeedback({ ok: true, msg: "Signed in and reloaded." });
      await onRefresh();
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
    } finally {
      setBusy(false);
    }
  }

  async function handleCredentialsLogin(e: React.FormEvent) {
    e.preventDefault();
    if (!status) return;
    setBusy(true);
    setFeedback(null);
    try {
      await client.submitAuthCredentials({ kind: "plugin", id: record.id }, credentialValues);
      setCredentialValues({});
      setFeedback({ ok: true, msg: "Signed in and reloaded." });
      await onRefresh();
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
      setCredentialValues((prev) => {
        const next = { ...prev };
        for (const field of status.fields ?? []) {
          if (field.type === "secret") next[field.key] = "";
        }
        return next;
      });
    } finally {
      setBusy(false);
    }
  }

  async function handleDisconnect() {
    setBusy(true);
    setFeedback(null);
    try {
      await client.disconnectOAuth({ kind: "plugin", id: record.id });
      pendingQrFlow.current = null;
      setActiveFlow(null);
      setFlowStatus(null);
      setCredentialValues({});
      setFeedback({ ok: true, msg: isQr ? labels.disconnected : "Disconnected." });
      await onRefresh();
    } catch (e) {
      setFeedback({ ok: false, msg: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="p-2.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] space-y-2">
      <div className="flex items-center justify-between gap-2">
        <div>
          <div className="text-[11px] font-medium text-[var(--fg)]">
            {isQr ? status.provider_label : `Account (${status.provider_label})`}
          </div>
          <div className="text-[10px] text-[var(--fg-muted)]">
            {status.connected
              ? `${isQr ? labels.connected : "Connected"}${status.account_hint ? ` · ${status.account_hint}` : ""}`
              : isQr
                ? labels.notSigned
                : "Not signed in"}
          </div>
        </div>
        <div className="flex items-center gap-1.5">
          {!isCredentials && !isQr && (
            <button
              type="button"
              disabled={busy}
              onClick={() => void startFlow()}
              className="px-2.5 py-1 rounded text-[11px] border border-[var(--accent)] text-[var(--accent)] hover:bg-[var(--accent-soft)] cursor-pointer disabled:opacity-50"
            >
              {status.connected
                ? `Reconnect ${status.provider_label}`
                : `Sign in with ${status.provider_label}`}
            </button>
          )}
          {isQr && status.connected && !activeFlow && (
            <button
              type="button"
              disabled={busy}
              onClick={() => void startFlow()}
              className="px-2.5 py-1 rounded text-[11px] border border-[var(--accent)] text-[var(--accent)] hover:bg-[var(--accent-soft)] cursor-pointer disabled:opacity-50"
            >
              {labels.reconnect}
            </button>
          )}
          {status.connected && !(isQr && activeFlow) && (
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleDisconnect()}
              className="px-2 py-1 rounded text-[11px] border border-[var(--border)] text-[var(--fg-muted)] hover:text-red-500 cursor-pointer disabled:opacity-50"
            >
              {isQr ? labels.disconnect : "Disconnect"}
            </button>
          )}
        </div>
      </div>

      {isCredentials && !status.connected && (
        <form onSubmit={(e) => void handleCredentialsLogin(e)} className="space-y-2">
          {(status.fields ?? []).map((field) => (
            <label key={field.key} className="block space-y-0.5">
              <span className="text-[10px] text-[var(--fg-muted)]">
                {field.label}
                {field.required ? " *" : ""}
              </span>
              <input
                type={field.type === "secret" ? "password" : "text"}
                autoComplete="off"
                required={field.required}
                placeholder={field.placeholder}
                aria-label={field.label}
                value={credentialValues[field.key] ?? ""}
                disabled={busy}
                onChange={(e) =>
                  setCredentialValues((prev) => ({ ...prev, [field.key]: e.target.value }))
                }
                className="w-full px-2 py-1 rounded text-[11px] border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]"
              />
              {field.description && (
                <span className="block text-[10px] text-[var(--fg-muted)]">
                  {field.description}
                </span>
              )}
            </label>
          ))}
          <button
            type="submit"
            disabled={busy}
            className="px-2.5 py-1 rounded text-[11px] border border-[var(--accent)] text-[var(--accent)] hover:bg-[var(--accent-soft)] cursor-pointer disabled:opacity-50"
          >
            Sign in
          </button>
        </form>
      )}

      {isQr && !status.connected && !activeFlow && (
        <form onSubmit={(e) => void handleQrLogin(e)} className="space-y-2">
          <p className="text-[10px] text-[var(--fg-muted)]">{labels.qrHint}</p>
          {(status.fields ?? []).map((field) => (
            <label key={field.key} className="block space-y-0.5">
              <span className="text-[10px] text-[var(--fg-muted)]">
                {field.label}
                {field.required ? " *" : ""}
              </span>
              <input
                type={field.type === "secret" ? "password" : "text"}
                autoComplete="off"
                required={field.required}
                placeholder={field.placeholder}
                aria-label={field.label}
                value={credentialValues[field.key] ?? ""}
                disabled={busy}
                onChange={(e) =>
                  setCredentialValues((prev) => ({ ...prev, [field.key]: e.target.value }))
                }
                className="w-full px-2 py-1 rounded text-[11px] border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]"
              />
              {field.description && (
                <span className="block text-[10px] text-[var(--fg-muted)]">
                  {field.description}
                </span>
              )}
            </label>
          ))}
          {status.help_url && (
            <button
              type="button"
              onClick={() => void openInBrowser(status.help_url!)}
              className="text-[10px] text-[var(--accent)] underline cursor-pointer"
            >
              {labels.qrHelp}
            </button>
          )}
          <button
            type="submit"
            disabled={busy}
            className="px-2.5 py-1 rounded text-[11px] border border-[var(--accent)] text-[var(--accent)] hover:bg-[var(--accent-soft)] cursor-pointer disabled:opacity-50"
          >
            {labels.qrLogin}
          </button>
        </form>
      )}

      {isQr && activeFlow && (
        <div className="space-y-2">
          <div className="text-[10px] text-[var(--fg-muted)] text-center">{qrStageText}</div>
          {qr.qrUrl && (
            <>
              <div className="flex justify-center bg-white p-2 rounded border border-[var(--border)]" data-qr-url={qr.qrUrl}>
                <QRCodeSVG value={qr.qrUrl} size={220} level="M" marginSize={4} />
              </div>
              <div className="text-[10px] text-[var(--fg-muted)] text-center">{labels.qrWaiting}</div>
            </>
          )}
          <div className="flex justify-center">
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleCancelQr()}
              className="px-2.5 py-1 rounded text-[11px] border border-[var(--border)] text-[var(--fg-muted)] hover:text-red-500 cursor-pointer disabled:opacity-50"
            >
              {labels.qrCancel}
            </button>
          </div>
        </div>
      )}

      {isCredentials && status.connected && (
        <div className="flex items-center gap-1.5">
          <span className="inline-flex items-center gap-1 text-[10px] font-medium text-emerald-500">
            <span aria-hidden="true">●</span> Connected
          </span>
          {status.account_hint && (
            <span className="text-[10px] text-[var(--fg-muted)]">{status.account_hint}</span>
          )}
        </div>
      )}

      {!isCredentials && !isQr && activeFlow?.flow === "device_code" && activeFlow.user_code && (
        <div className="p-2 rounded border border-[var(--border)] bg-[var(--surface)] space-y-1">
          <div className="text-[10px] text-[var(--fg-muted)]">Device verification code:</div>
          <div className="font-mono text-sm font-semibold tracking-wider text-[var(--fg)] select-all">
            {activeFlow.user_code}
          </div>
          {activeFlow.verification_uri && (
            <div className="text-[10px] font-mono text-[var(--fg-muted)] break-all">
              {activeFlow.verification_uri}
            </div>
          )}
        </div>
      )}

      {!isCredentials && !isQr && activeFlow?.flow === "authorization_code" && (
        <div className="space-y-1.5">
          <button
            type="button"
            onClick={() => setShowManual((v) => !v)}
            className="text-[10px] text-[var(--fg-muted)] underline cursor-pointer"
          >
            {showManual
              ? "Hide manual callback paste"
              : "Remote node? Paste callback URL or code manually"}
          </button>
          {showManual && (
            <form onSubmit={(e) => void handleManualComplete(e)} className="flex gap-1.5">
              <input
                type="text"
                value={manualInput}
                onChange={(e) => setManualInput(e.target.value)}
                placeholder="Paste http://127.0.0.1:.../callback?code=... or raw code"
                className="flex-1 px-2 py-1 rounded text-[11px] border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]"
              />
              <button
                type="submit"
                disabled={busy || !manualInput.trim()}
                className="px-2 py-1 rounded text-[11px] border border-[var(--accent)] text-[var(--accent)] cursor-pointer disabled:opacity-50"
              >
                Complete
              </button>
            </form>
          )}
        </div>
      )}

      {feedback && (
        <div className={`text-[10px] ${feedback.ok ? "text-emerald-500" : "text-red-500"}`}>
          {feedback.msg}
        </div>
      )}
    </div>
  );
};
