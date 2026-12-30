import React, { useEffect, useState } from "react";
import type {
  AnimusClient,
  AuthProfileView,
  OAuthStartResult,
  PluginAccountSummary,
  PluginRecord,
} from "@animus/client";

interface PluginAccountsPanelProps {
  locale: "zh" | "en" | "ja";
  client: AnimusClient;
  record: PluginRecord;
  onRefresh: () => Promise<void>;
}

// The mail driver resolves the actual hosts, ports and TLS settings.
const mailProviders = [
  ["qq", "QQ 邮箱", "QQ Mail"],
  ["163", "网易 163 邮箱", "NetEase 163"],
  ["126", "网易 126 邮箱", "NetEase 126"],
  ["icloud", "iCloud 邮箱", "iCloud Mail"],
  ["fastmail", "Fastmail", "Fastmail"],
  ["gmail_app", "Gmail", "Gmail"],
  ["outlook_app", "Outlook / Microsoft 365", "Outlook / Microsoft 365"],
  ["custom", "其他邮箱（手动配置）", "Other mailbox (manual setup)"],
];

const oauthProviders: Record<string, string> = {
  qq: "qq_oauth", gmail_app: "gmail_oauth", outlook_app: "outlook_oauth", fastmail: "fastmail_oauth",
};

async function openBrowser(url: string) {
  if (window.animusDesktop?.openExternal) await window.animusDesktop.openExternal(url);
  else window.open(url, "_blank", "noopener,noreferrer");
}

const mailLabels: Record<string, string> = {
  email: "邮箱地址", password: "应用专用密码或授权码",
  imap_host: "收件服务器（IMAP）", imap_port: "收件端口",
  smtp_host: "发件服务器（SMTP，可选）", smtp_port: "发件端口", smtp_security: "发件加密方式",
};

export const PluginAccountsPanel: React.FC<PluginAccountsPanelProps> = ({
  locale,
  client,
  record,
  onRefresh,
}) => {
  const profiles: AuthProfileView[] = record.auth_status?.profiles ?? [];
  const accounts: PluginAccountSummary[] = record.auth_status?.accounts ?? [];

  const mail = record.id === "mail" && profiles.some(p => p.id === "imap_smtp");
  const zh = locale === "zh";
  const [qqRejected, setQqRejected] = useState(false);
  const [adding, setAdding] = useState(false);
  const [accountId, setAccountId] = useState("");
  const [selectedProfileId, setSelectedProfileId] = useState(profiles[0]?.id ?? "");
  const [fields, setFields] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [oauthFlow, setOauthFlow] = useState<OAuthStartResult | null>(null);
  const [manualCallback, setManualCallback] = useState("");
  const [feedback, setFeedback] = useState<{ ok: boolean; msg: string } | null>(null);

  const selectedProfile = profiles.find((p) => p.id === selectedProfileId) ?? profiles[0];

  const imap = mail && selectedProfile?.id === "imap_smtp";
  const preset = imap ? fields.preset : mail
    ? Object.keys(oauthProviders).find(key => oauthProviders[key] === selectedProfileId)
    : undefined;
  const oauthOption = preset && profiles.find(p => p.id === oauthProviders[preset] && p.auth_kind === "oauth2");
  const connectionMessage = zh
    ? "授权成功，账号已连接。" + (record.enabled ? "" : "点击「启用」后，角色才能使用此服务。")
    : "Account authorized and connected.";
  const qq = preset === "qq";
  const googleSetup = selectedProfile?.id === "gmail_oauth" && mail &&
    !String(record.settings?.google_oauth_client_id ?? "").trim();
  const qqSetup = qq && !imap && qqRejected && !String(record.settings?.qq_oauth_client_id ?? "").trim();
  const code = qq || preset === "163" || preset === "126";
  const fieldList = (selectedProfile?.fields ?? []).filter(f =>
    !imap || (f.key !== "preset" && (preset === "custom" || f.key === "email" || f.key === "password")),
  );

  useEffect(() => {
    if (!selectedProfileId && profiles[0]) {
      setSelectedProfileId(profiles[0].id);
    }
  }, [profiles, selectedProfileId]);

  useEffect(() => {
    if (!oauthFlow) return;
    let cancelled = false;
    const timer = window.setInterval(async () => {
      try {
        const st = await client.getOAuthFlowStatus(oauthFlow.flow_id);
        if (cancelled) return;
        if (st.status === "completed") {
          window.clearInterval(timer);
          setOauthFlow(null);
          setAdding(false);
          setAccountId("");
          setFeedback({ ok: true, msg: connectionMessage });
          await onRefresh();
        } else if (st.status === "failed" || st.status === "expired") {
          window.clearInterval(timer);
          setOauthFlow(null);
          setFeedback({ ok: false, msg: st.error || `Authorization ${st.status}.` });
        }
      } catch {
        // ignore transient polling error
      }
    }, 1500);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [client, oauthFlow, onRefresh, connectionMessage]);

  function resetForm() {
    setAccountId("");
    setFields({});
    setSelectedProfileId(mail ? "imap_smtp" : profiles[0]?.id ?? "");
    setOauthFlow(null);
    setManualCallback("");
    setFeedback(null);
  }

  async function importGoogleClient(file: File) {
    setBusy(true);
    setFeedback(null);
    try {
      // Never accept token endpoints or redirect URLs from a credentials file.
      const { installed } = JSON.parse(await file.text());
      if (typeof installed?.client_id !== "string" || !installed.client_id.endsWith(".apps.googleusercontent.com") ||
          typeof installed.client_secret !== "string" || !installed.client_secret.trim()) {
        throw new Error();
      }
      await saveClient({
        google_oauth_client_id: installed.client_id.trim(),
        google_oauth_client_secret: installed.client_secret.trim(),
      });
    } catch {
      setFeedback({ ok: false, msg: zh ? "请选择 Google Cloud 下载的桌面应用 OAuth 客户端 JSON 文件。" : "Select a Google Desktop app OAuth client JSON file." });
    } finally {
      setBusy(false);
    }
  }

  async function saveClient(settings: Record<string, string>) {
    try {
      await client.patchPlugin(record.id, { settings, expected_revision: record.revision });
      setFields({});
      await onRefresh();
      setFeedback({ ok: true, msg: zh ? "客户端已保存。现在可以在浏览器中授权。" : "Client saved. Continue with browser authorization." });
    } catch {
      setFeedback({ ok: false, msg: zh ? "客户端配置保存失败，请检查节点连接和服务设置。" : "Could not save client settings. Check the node connection." });
    }
  }

  async function handleAddSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (busy || oauthFlow || (imap && !preset)) return;
    if (googleSetup) return;
    if (qqSetup) {
      const id = fields.clientId?.trim();
      if (!id) return;
      setBusy(true);
      await saveClient({ qq_oauth_client_id: id });
      setBusy(false);
      return;
    }
    let alias = accountId.trim();
    if (preset) {
      const base = preset === "custom" ? "mail" : preset.replace(/_app$/, "");
      alias = base;
      for (let n = 2; accounts.some(a => a.account_id.toLowerCase() === alias); n++) {
        alias = base + "-" + n;
      }
    }
    if (!alias) {
      setFeedback({ ok: false, msg: "Please enter an account alias (e.g. work, qq, gmail)." });
      return;
    }
    if (!selectedProfile) return;
    setBusy(true);
    setFeedback(null);
    try {
      const owner = { kind: "plugin_account" as const, plugin_id: record.id, account_id: alias };
      if (selectedProfile.auth_kind === "oauth2") {
        const started = await client.startOAuth(owner, {
          profile_id: selectedProfile.id,
          ...(record.revision !== undefined ? { expected_revision: record.revision } : {}),
          ...(alias.includes("@") ? { expected_account: alias.trim().toLowerCase() } : {}),
        });
        const url = started.authorize_url || started.verification_uri_complete || started.verification_uri;
        if (!url) throw new Error(zh ? "节点没有返回授权地址。" : "Missing authorization URL.");
        await openBrowser(url);
        setOauthFlow(started);
        setFeedback({ ok: true, msg: zh ? "请在浏览器完成授权，完成后自动连接。" : "Opened browser for OAuth authorization." });
      } else {
        const credentials = imap ? { ...fields, email: (fields.email ?? "").trim() } : fields;
        await client.submitAuthCredentials(owner, credentials, selectedProfile.id, {
          ...(record.revision !== undefined ? { expected_revision: record.revision } : {}),
          ...(credentials.email
            ? { expected_account: credentials.email.trim().toLowerCase() }
            : {}),
        });
        setAdding(false);
        setAccountId("");
        setFields({});
        setFeedback({ ok: true, msg: zh && imap
          ? `${credentials.email} 已连接。${record.enabled ? "" : "点击「启用」后，角色才能使用邮箱。"}`
          : `Account "${alias}" verified and connected.` });
        await onRefresh();
      }
    } catch (err) {
      const detail = err instanceof Error ? err.message : String(err);
      if (qq && !imap && /rejected Animus registration.*403/i.test(detail)) {
        setQqRejected(true);
        setFeedback(null);
      } else {
        setFeedback({ ok: false, msg: detail });
      }
    } finally {
      setBusy(false);
    }
  }

  async function handleManualComplete() {
    if (!oauthFlow || !manualCallback.trim()) return;
    setBusy(true);
    try {
      await client.completeOAuthManual(oauthFlow.flow_id, manualCallback.trim());
      setOauthFlow(null);
      setManualCallback("");
      setAdding(false);
      setAccountId("");
      setFeedback({ ok: true, msg: connectionMessage });
      await onRefresh();
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
    } finally {
      setBusy(false);
    }
  }

  async function handleSetDefault(aid: string) {
    setBusy(true);
    setFeedback(null);
    try {
      await client.setDefaultPluginAccount(record.id, aid, record.revision);
      await onRefresh();
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
    } finally {
      setBusy(false);
    }
  }

  async function handleRemove(aid: string) {
    setBusy(true);
    setFeedback(null);
    try {
      await client.disconnectOAuth({ kind: "plugin_account", plugin_id: record.id, account_id: aid });
      await onRefresh();
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="p-2.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] space-y-2">
      <div className="flex items-center justify-between gap-2">
        <div className="text-[11px] font-medium text-[var(--fg)]">
          {zh ? (mail ? "邮箱账号" : "账号") : "Accounts"} ({accounts.length})
        </div>
        <button
          type="button"
          disabled={busy}
          onClick={() => {
            resetForm();
            setAdding((v) => !v);
          }}
          className="px-2 py-0.5 rounded text-[10px] border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] hover:bg-[var(--surface-hover)] cursor-pointer"
        >
          {adding ? (zh ? "取消" : "Cancel") : zh ? (mail ? "+ 添加邮箱" : "+ 添加账号") : "+ Add Account"}
        </button>
      </div>

      {accounts.length === 0 ? (
        <div className="text-[11px] text-[var(--fg-muted)]">
          {!adding && (zh ? (mail ? "添加邮箱后，可在「权限与配置」中选择允许角色执行的操作。" : "尚未连接账号。") : "No accounts connected yet.")}
        </div>
      ) : (
        <div className="space-y-1">
          {accounts.map((acc) => (
            <div
              key={acc.account_id}
              className="flex items-center justify-between gap-2 px-2 py-1.5 rounded border border-[var(--border)] bg-[var(--surface)]"
            >
              <div className="min-w-0">
                <div className="flex items-center gap-1.5">
                  <span className="font-mono text-[11px] text-[var(--fg)] font-medium">
                    {acc.account_id}
                  </span>
                  {acc.profile_id && (
                    <span className="px-1 py-0.5 rounded text-[9px] font-mono bg-[var(--surface-muted)] text-[var(--fg-muted)]">
                      {mail ? acc.profile_id === "imap_smtp" ? "IMAP" : profiles.find(p => p.id === acc.profile_id)?.label ?? acc.profile_id : acc.profile_id}
                    </span>
                  )}
                  {acc.is_default && (
                    <span className="px-1 py-0.5 rounded text-[9px] bg-emerald-500/15 text-emerald-600 dark:text-emerald-400">
                      {zh ? "默认" : "default"}
                    </span>
                  )}
                </div>
                {acc.account_hint && (
                  <div className="text-[10px] text-[var(--fg-muted)] truncate">
                    {acc.account_hint}
                  </div>
                )}
              </div>
              <div className="flex items-center gap-1 shrink-0">
                {!acc.is_default && (
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => handleSetDefault(acc.account_id)}
                    className="px-1.5 py-0.5 rounded text-[10px] border border-[var(--border)] text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
                  >
                    {zh ? "设为默认" : "Set default"}
                  </button>
                )}
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => handleRemove(acc.account_id)}
                  className="px-1.5 py-0.5 rounded text-[10px] border border-[var(--border)] text-[var(--fg-muted)] hover:text-red-500 cursor-pointer"
                >
                  {zh ? "移除" : "Remove"}
                </button>
              </div>
            </div>
          ))}
        </div>
      )}

      {adding && selectedProfile && (
        <form
          onSubmit={handleAddSubmit}
          className="p-2 rounded border border-[var(--border)] bg-[var(--surface)] space-y-2"
        >
          <fieldset disabled={busy || !!oauthFlow} className="space-y-2">
            <label className="block space-y-1">
              <span>{mail ? (zh ? "邮箱服务商" : "Email provider") : (zh ? "连接方式" : "Connection type")}</span>
              <select
                required
                value={preset ?? (imap ? "" : selectedProfile.id)}
                onChange={(e) => {
                  const id = e.target.value;
                  const isPreset = mail && mailProviders.some(([key]) => key === id);
                  resetForm();
                  setSelectedProfileId(isPreset ? "imap_smtp" : id);
                  if (isPreset) setFields({ preset: id });
                }}
                className="w-full px-2 py-1.5 rounded border border-[var(--border)] bg-[var(--surface-muted)]"
              >
                {mail && <option value="" disabled>{zh ? "请选择邮箱服务商" : "Choose your email provider"}</option>}
                {mail && mailProviders.map(([id, cn, en]) => (
                  <option key={id} value={id}>{zh ? cn : en}</option>
                ))}
                {profiles.filter(p => !mail || (p.id !== "imap_smtp" && !Object.values(oauthProviders).includes(p.id))).map(p => (
                  <option key={p.id} value={p.id}>{p.label}</option>
                ))}
              </select>
            </label>
            {oauthOption && preset && (
              <div className="space-y-1.5">
                <div className="flex gap-1 rounded-md bg-[var(--surface-muted)] p-1" role="group" aria-label={zh ? "登录方式" : "Sign-in method"}>
                  {[["imap_smtp", zh ? "IMAP · 授权码" : "IMAP · App password"],
                    [oauthOption.id, qq ? "OAuth · 腾讯 MCP" : zh ? "OAuth · 浏览器授权" : "OAuth · Browser"]].map(([id, label]) => (
                    <button key={id} type="button" aria-pressed={selectedProfile.id === id}
                      className="flex-1 rounded px-2 py-1.5 text-[11px] cursor-pointer aria-pressed:bg-[var(--surface)] aria-pressed:text-[var(--accent)] aria-pressed:shadow-sm"
                      onClick={() => {
                        if (!id || id === selectedProfile.id) return;
                        resetForm();
                        setSelectedProfileId(id);
                        setFields(id === "imap_smtp" ? { preset } : {});
                      }}>{label}</button>
                  ))}
                </div>
                {googleSetup && (
                  <div className="space-y-2 text-[11px] leading-relaxed">
                    <p>{zh ? "此节点尚未配置 Google 客户端。请在 Google Cloud 启用 Gmail API，创建「桌面应用」OAuth 客户端并下载 JSON。若应用处于测试阶段，请将自己的邮箱添加为测试用户。" : "Enable Gmail API in Google Cloud, create a Desktop app OAuth client and download its JSON. Add your address as a test user if the app is in testing."}</p>
                    <div className="flex gap-3 text-[var(--accent)]">
                      <button type="button" onClick={() => void openBrowser("https://console.cloud.google.com/apis/library/gmail.googleapis.com")}>{zh ? "启用 Gmail API ↗" : "Enable Gmail API ↗"}</button>
                      <button type="button" onClick={() => void openBrowser("https://console.cloud.google.com/auth/clients")}>{zh ? "创建客户端 ↗" : "Create client ↗"}</button>
                    </div>
                    <label className="block">
                      {zh ? "导入后，客户端 ID 和密钥会保存到当前节点，供邮箱服务共用。" : "Import saves the client ID and secret on this node for the mail service."}
                      <input type="file" accept=".json,application/json" className="block mt-1 w-full"
                        onChange={event => {
                          const file = event.currentTarget.files?.[0];
                          event.currentTarget.value = "";
                          if (file) void importGoogleClient(file);
                        }} />
                    </label>
                  </div>
                )}
                {qqSetup && (
                  <div className="space-y-2 text-[11px] leading-relaxed">
                    <p role="alert">{zh ? "腾讯拒绝了 Animus 的客户端注册（403），尚未进入账号登录。请选择上方 IMAP，使用 QQ 邮箱客户端授权码。" : "Tencent rejected Animus registration (403) before sign-in. Choose IMAP above and use a QQ Mail app authorization code."}</p>
                    <label className="block">
                      {zh ? "如果你已有腾讯批准的 OAuth Client ID，可在此配置" : "Already have an approved Tencent OAuth Client ID?"}
                      <input className="mt-1 block w-full p-1.5 border rounded border-[var(--border)] bg-[var(--surface-muted)]"
                        placeholder="QQ Mail OAuth Client ID" value={fields.clientId ?? ""}
                        onChange={e => setFields({ clientId: e.target.value })} />
                    </label>
                  </div>
                )}
                {!imap && !googleSetup && !qqSetup && (
                  <p className="text-[11px] leading-relaxed text-[var(--fg-muted)]">
                    {qq
                      ? zh ? "使用腾讯 MCP 授权，无需填写密码。腾讯可能限制第三方接入，若授权失败可切换到 IMAP。草稿与整理邮件请使用 IMAP。"
                        : "Tencent MCP may restrict third-party access. Use IMAP for drafts and mailbox management."
                      : preset === "fastmail"
                        ? (zh ? "Fastmail 支持查阅、搜索和标记，发信请用 IMAP/SMTP。" : "Fastmail supports reading, searching and flagging. Use IMAP/SMTP to send.")
                      : zh ? "请确认「权限与配置」中的客户端信息。修改权限后可能需要重新授权。"
                        : "Configure the provider’s OAuth Client ID and any required secret under Permissions & settings first."}
                  </p>
                )}
              </div>
            )}
            {!imap && !preset && (
              <label className="block space-y-1">
                <span>{zh ? "账号别名" : "Account alias"}</span>
                <input required value={accountId} onChange={e => setAccountId(e.target.value)}
                  placeholder="work / qq / gmail"
                  className="w-full px-2 py-1.5 rounded border border-[var(--border)] bg-[var(--surface-muted)]" />
              </label>
            )}
            {selectedProfile.auth_kind === "credentials" && (!imap || preset) && fieldList.map(f => (
              <label key={f.key} className="block space-y-1">
                <span>{imap && zh ? (code && f.key === "password" ? "客户端授权码" : mailLabels[f.key] || f.label) : f.label}</span>
                <input
                  type={f.type === "secret" ? "password" : imap && f.key === "email" ? "email" : "text"}
                  required={f.required || (imap && f.key === "imap_host")}
                  value={fields[f.key] ?? ""}
                  onChange={e => setFields({ ...fields, [f.key]: e.target.value })}
                  placeholder={qq && f.key === "email" ? "123456@qq.com" : code && f.key === "password"
                    ? (zh ? "粘贴授权码，请勿输入登录密码" : "App authorization code") : f.placeholder || ""}
                  className="w-full px-2 py-1.5 rounded border border-[var(--border)] bg-[var(--surface-muted)]"
                />
              </label>
            ))}
            {code && (
              <p className="text-[11px] leading-relaxed text-[var(--fg-muted)]">
                {zh ? `在${qq ? " QQ " : "网易"}邮箱网页版的设置中找到 IMAP/SMTP 服务，开启后生成客户端授权码，粘贴到上方。`
                  : "In webmail settings, enable IMAP/SMTP and generate an app authorization code. Paste it above instead of your login password."}
              </p>
            )}
          </fieldset>

          {oauthFlow && (
            <div className="space-y-1 pt-1 border-t border-[var(--border)]">
              <div className="text-[10px] text-[var(--fg-muted)]">
                {zh ? "正在等待浏览器回调。如未自动返回，可粘贴回调地址或授权代码。" : "Waiting for authorization. If needed, paste the callback URL or code below."}
              </div>
              <div className="flex gap-1">
                <input
                  type="text"
                  value={manualCallback}
                  onChange={(e) => setManualCallback(e.target.value)}
                  placeholder="http://127.0.0.1:8787/api/v1/oauth/callback?code=..."
                  className="flex-1 px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[10px] font-mono"
                />
                <button
                  type="button"
                  disabled={busy}
                  onClick={handleManualComplete}
                  className="px-2 py-1 rounded text-[10px] border border-[var(--border)] bg-[var(--surface-muted)] cursor-pointer"
                >
                  {zh ? "完成授权" : "Complete"}
                </button>
              </div>
            </div>
          )}

          {(!imap || preset) && !oauthFlow && !googleSetup && (!qqSetup || fields.clientId?.trim()) && <div className="flex justify-end">
            <button
              type="submit"
              disabled={busy}
              className="px-2.5 py-1 rounded text-[11px] bg-[var(--accent)] text-white disabled:opacity-50 cursor-pointer"
            >
              {busy
                ? (zh ? "正在连接…" : "Working...")
                : qqSetup ? (zh ? "保存客户端 ID" : "Save Client ID")
                : selectedProfile.auth_kind === "oauth2"
                  ? (zh ? "在浏览器中授权" : "Authorize in Browser")
                  : (zh ? "验证并连接" : "Verify & Save Account")}
            </button>
          </div>}
        </form>
      )}

      {feedback && (
        <div
          className={`text-[10px] ${
            feedback.ok ? "text-emerald-600 dark:text-emerald-400" : "text-red-500"
          }`}
        >
          {feedback.msg}
        </div>
      )}
    </div>
  );
};
