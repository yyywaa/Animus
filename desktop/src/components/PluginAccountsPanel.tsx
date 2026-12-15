import React, { useEffect, useState } from "react";
import type {
  AnimusClient,
  AuthProfileView,
  OAuthStartResult,
  PluginAccountSummary,
  PluginRecord,
} from "@animus/client";

interface PluginAccountsPanelProps {
  client: AnimusClient;
  record: PluginRecord;
  onRefresh: () => Promise<void>;
}

const IMAP_PRESETS: Record<
  string,
  { imap_host: string; imap_port: string; smtp_host: string; smtp_port: string; smtp_security: string }
> = {
  qq: { imap_host: "imap.qq.com", imap_port: "993", smtp_host: "smtp.qq.com", smtp_port: "465", smtp_security: "ssl" },
  "163": { imap_host: "imap.163.com", imap_port: "993", smtp_host: "smtp.163.com", smtp_port: "465", smtp_security: "ssl" },
  "126": { imap_host: "imap.126.com", imap_port: "993", smtp_host: "smtp.126.com", smtp_port: "465", smtp_security: "ssl" },
  gmail_app: { imap_host: "imap.gmail.com", imap_port: "993", smtp_host: "smtp.gmail.com", smtp_port: "465", smtp_security: "ssl" },
  outlook_app: { imap_host: "outlook.office365.com", imap_port: "993", smtp_host: "smtp.office365.com", smtp_port: "587", smtp_security: "starttls" },
  icloud: { imap_host: "imap.mail.me.com", imap_port: "993", smtp_host: "smtp.mail.me.com", smtp_port: "587", smtp_security: "starttls" },
  fastmail: { imap_host: "imap.fastmail.com", imap_port: "993", smtp_host: "smtp.fastmail.com", smtp_port: "465", smtp_security: "ssl" },
};

export const PluginAccountsPanel: React.FC<PluginAccountsPanelProps> = ({
  client,
  record,
  onRefresh,
}) => {
  const profiles: AuthProfileView[] = record.auth_status?.profiles ?? [];
  const accounts: PluginAccountSummary[] = record.auth_status?.accounts ?? [];

  const [adding, setAdding] = useState(false);
  const [accountId, setAccountId] = useState("");
  const [selectedProfileId, setSelectedProfileId] = useState(profiles[0]?.id ?? "");
  const [fields, setFields] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [oauthFlow, setOauthFlow] = useState<OAuthStartResult | null>(null);
  const [manualCallback, setManualCallback] = useState("");
  const [feedback, setFeedback] = useState<{ ok: boolean; msg: string } | null>(null);

  const selectedProfile = profiles.find((p) => p.id === selectedProfileId) ?? profiles[0];

  useEffect(() => {
    if (!selectedProfileId && profiles.length > 0) {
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
          setFeedback({ ok: true, msg: "Account authorized and connected." });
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
  }, [client, oauthFlow, onRefresh]);

  function handleFieldChange(key: string, val: string) {
    setFields((prev) => {
      const next = { ...prev, [key]: val };
      if (key === "preset" && IMAP_PRESETS[val.trim().toLowerCase()]) {
        const p = IMAP_PRESETS[val.trim().toLowerCase()];
        next.imap_host = p.imap_host;
        next.imap_port = p.imap_port;
        next.smtp_host = p.smtp_host;
        next.smtp_port = p.smtp_port;
        next.smtp_security = p.smtp_security;
      }
      return next;
    });
  }

  async function handleAddSubmit(e: React.FormEvent) {
    e.preventDefault();
    const alias = accountId.trim();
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
        const started = await client.startOAuth(owner, { profile_id: selectedProfile.id });
        setOauthFlow(started);
        const url = started.authorize_url || started.verification_uri_complete || started.verification_uri;
        if (url) {
          window.open(url, "_blank", "noopener,noreferrer");
        }
        setFeedback({ ok: true, msg: "Opened browser for OAuth authorization." });
      } else {
        await client.submitAuthCredentials(owner, fields, selectedProfile.id);
        setAdding(false);
        setAccountId("");
        setFields({});
        setFeedback({ ok: true, msg: `Account "${alias}" verified and connected.` });
        await onRefresh();
      }
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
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
      setFeedback({ ok: true, msg: "Account authorized." });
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
      await client.setDefaultPluginAccount(record.id, aid);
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
          Accounts ({accounts.length})
        </div>
        <button
          type="button"
          onClick={() => {
            setAdding((v) => !v);
            setFeedback(null);
          }}
          className="px-2 py-0.5 rounded text-[10px] border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] hover:bg-[var(--surface-hover)] cursor-pointer"
        >
          {adding ? "Cancel" : "+ Add Account"}
        </button>
      </div>

      {accounts.length === 0 ? (
        <div className="text-[11px] text-[var(--fg-muted)]">
          No accounts connected yet. Add one or more accounts to route requests by alias.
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
                      {acc.profile_id}
                    </span>
                  )}
                  {acc.is_default && (
                    <span className="px-1 py-0.5 rounded text-[9px] bg-emerald-500/15 text-emerald-600 dark:text-emerald-400">
                      default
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
                    Set default
                  </button>
                )}
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => handleRemove(acc.account_id)}
                  className="px-1.5 py-0.5 rounded text-[10px] border border-[var(--border)] text-[var(--fg-muted)] hover:text-red-500 cursor-pointer"
                >
                  Remove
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
          <div className="grid grid-cols-2 gap-2">
            <label className="space-y-0.5">
              <div className="text-[10px] text-[var(--fg-muted)]">Account Alias</div>
              <input
                type="text"
                value={accountId}
                onChange={(e) => setAccountId(e.target.value)}
                placeholder="work / qq / gmail"
                className="w-full px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px] font-mono"
              />
            </label>
            <label className="space-y-0.5">
              <div className="text-[10px] text-[var(--fg-muted)]">Connection Type</div>
              <select
                value={selectedProfile.id}
                onChange={(e) => {
                  setSelectedProfileId(e.target.value);
                  setFields({});
                }}
                className="w-full px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px]"
              >
                {profiles.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.label}
                  </option>
                ))}
              </select>
            </label>
          </div>

          {selectedProfile.auth_kind === "credentials" &&
            (selectedProfile.fields ?? []).map((f) => (
              <label key={f.key} className="block space-y-0.5">
                <div className="text-[10px] text-[var(--fg-muted)]">
                  {f.label}
                  {f.required ? " *" : ""}
                </div>
                {f.key === "preset" ? (
                  <select
                    value={fields[f.key] ?? ""}
                    onChange={(e) => handleFieldChange(f.key, e.target.value)}
                    className="w-full px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px]"
                  >
                    <option value="custom">Custom IMAP / SMTP</option>
                    <option value="qq">QQ Mail (imap.qq.com)</option>
                    <option value="163">NetEase 163 (imap.163.com)</option>
                    <option value="126">NetEase 126 (imap.126.com)</option>
                    <option value="gmail_app">Gmail App Password</option>
                    <option value="outlook_app">Outlook / Office365</option>
                    <option value="icloud">iCloud Mail</option>
                    <option value="fastmail">Fastmail</option>
                  </select>
                ) : (
                  <input
                    type={f.type === "secret" ? "password" : "text"}
                    value={fields[f.key] ?? ""}
                    onChange={(e) => handleFieldChange(f.key, e.target.value)}
                    placeholder={f.placeholder || ""}
                    className="w-full px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px]"
                  />
                )}
              </label>
            ))}

          {oauthFlow && (
            <div className="space-y-1 pt-1 border-t border-[var(--border)]">
              <div className="text-[10px] text-[var(--fg-muted)]">
                Waiting for OAuth callback... For remote/headless nodes, paste the callback URL or code below:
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
                  Complete
                </button>
              </div>
            </div>
          )}

          <div className="flex justify-end">
            <button
              type="submit"
              disabled={busy}
              className="px-2.5 py-1 rounded text-[11px] bg-[var(--accent)] text-white disabled:opacity-50 cursor-pointer"
            >
              {busy
                ? "Working..."
                : selectedProfile.auth_kind === "oauth2"
                  ? "Authorize in Browser"
                  : "Verify & Save Account"}
            </button>
          </div>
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
