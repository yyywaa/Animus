import React, { useEffect, useMemo, useState } from "react";
import type {
  CharacterConfig,
  OAuthStartResult,
  PluginConfigField,
  PluginNodeGroup,
  PluginPatch,
  PluginPermissionDecl,
  PluginRecord,
  PluginsOverviewResponse,
} from "@animus/client";
import type { AnimusClient } from "@animus/client";
import { MESSAGES } from "../i18n";
import type { AppearanceSettings } from "../theme";
import { CloseIcon } from "./Icons";
import { PluginAccountsPanel } from "./PluginAccountsPanel";
import { PluginWebhookPanel } from "./PluginWebhookPanel";

type ManagerTab = "catalog" | "global" | "nodes";

const serviceDirectory = {
  zh: {
    title: "内置服务", imported: "本机导入版", enable: "启用", disable: "停用", off: "未启用", on: "已启用",
    hint: "展开服务即可配置账号和权限。启用后，所选角色才能调用。",
    names: { qq: "QQ", mail: "邮箱管理", search: "网络搜索", xuexitong: "学习通", channels: "消息渠道" },
    descriptions: {
      mail: "收取、搜索和整理多账号邮件，起草或发送回复",
      search: "使用 DeepSeek 搜索网页并提取正文，需要 API Key",
      xuexitong: "查看课程、作业、考试和通知，下载课程资料",
      channels: "连接消息、邮件和日历账号，设置自动触发",
      qq: "按需查看群聊、私聊和 QQ 空间，通过 Milky 协议端收发消息",
    },
  },
  ja: {
    title: "標準サービス", imported: "インポート版", enable: "有効化", disable: "無効化", off: "無効", on: "有効",
    hint: "サービスを開いてアカウントと権限を設定し、有効にするとキャラクターが利用できます。",
    names: { qq: "QQ", mail: "メール管理", search: "ウェブ検索", xuexitong: "学習通", channels: "メッセージ連携" },
    descriptions: {},
  },
  en: {
    title: "Included services", imported: "Imported copy", enable: "Enable", disable: "Disable", off: "Disabled", on: "Enabled",
    hint: "Expand a service to configure accounts and permissions. Enable it to grant access to the selected characters.",
    names: { qq: "QQ", mail: "Mail", search: "Web search", xuexitong: "Xuexitong", channels: "Communication channels" },
    descriptions: {},
  },
};

interface PluginManagerModalProps {
  client: AnimusClient;
  overview: PluginsOverviewResponse | null;
  characters: CharacterConfig[];
  loading: boolean;
  error: string | null;
  appearance: AppearanceSettings;
  onClose: () => void;
  onRefresh: () => Promise<void>;
  onReload: () => Promise<void>;
  onImportCapabilityPlugin: () => Promise<void>;
  onPatchPlugin: (id: string, patch: PluginPatch) => Promise<void>;
  onDeletePlugin: (id: string) => Promise<void>;
}


interface PluginSettingsFormProps {
  record: PluginRecord;
  schema: PluginConfigField[];
  onSave: (settings: Record<string, unknown>) => Promise<void>;
}

const PluginSettingsForm: React.FC<PluginSettingsFormProps> = ({ record, schema, onSave }) => {
  const configuredSecrets = useMemo(
    () => new Set(record.configured_secrets ?? []),
    [record.configured_secrets],
  );
  const [draft, setDraft] = useState<Record<string, unknown>>(() => {
    const initial: Record<string, unknown> = {};
    for (const field of schema) {
      if (field.type === "secret") {
        initial[field.key] = "";
      } else if (record.settings && record.settings[field.key] !== undefined) {
        initial[field.key] = record.settings[field.key];
      } else if (field.default !== undefined) {
        initial[field.key] = field.default;
      } else {
        initial[field.key] = field.type === "boolean" ? false : "";
      }
    }
    return initial;
  });
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState<{ ok: boolean; msg: string } | null>(null);

  useEffect(() => {
    const next: Record<string, unknown> = {};
    for (const field of schema) {
      if (field.type === "secret") {
        next[field.key] = "";
      } else if (record.settings && record.settings[field.key] !== undefined) {
        next[field.key] = record.settings[field.key];
      } else if (field.default !== undefined) {
        next[field.key] = field.default;
      } else {
        next[field.key] = field.type === "boolean" ? false : "";
      }
    }
    setDraft(next);
  }, [record.id, record.settings, schema]);

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setSaving(true);
    setFeedback(null);
    try {
      const payload: Record<string, unknown> = {};
      for (const field of schema) {
        const val = draft[field.key];
        if (field.type === "secret") {
          const str = typeof val === "string" ? val.trim() : "";
          if (str.length > 0) {
            payload[field.key] = str;
          }
        } else if (field.type === "number") {
          const num = Number(val);
          if (!Number.isNaN(num)) {
            payload[field.key] = num;
          }
        } else if (field.type === "boolean") {
          payload[field.key] = Boolean(val);
        } else {
          payload[field.key] = val ?? "";
        }
      }
      await onSave(payload);
      setFeedback({ ok: true, msg: "Saved & reloaded." });
    } catch (err) {
      setFeedback({
        ok: false,
        msg: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setSaving(false);
    }
  }

  return (
    <form
      onSubmit={handleSubmit}
      className="p-2.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] space-y-2"
    >
      <div className="flex items-center justify-between">
        <span className="text-[11px] font-medium text-[var(--fg)]">Plugin Configuration</span>
        {feedback && (
          <span className={`text-[10px] ${feedback.ok ? "text-emerald-500" : "text-red-500"}`}>
            {feedback.msg}
          </span>
        )}
      </div>
      <div className="space-y-2">
        {schema.map((field) => {
          const isSecretConfigured = field.type === "secret" && configuredSecrets.has(field.key);
          const rawVal = draft[field.key];
          return (
            <label key={field.key} className="block space-y-1">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[11px] text-[var(--fg)]">
                  {field.label}
                  {field.required && <span className="text-red-500 ml-0.5">*</span>}
                </span>
                {isSecretConfigured && (
                  <span className="text-[10px] text-emerald-500 font-mono">configured</span>
                )}
              </div>
              {field.type === "boolean" ? (
                <input
                  type="checkbox"
                  checked={Boolean(rawVal)}
                  onChange={(e) => setDraft((d) => ({ ...d, [field.key]: e.target.checked }))}
                  className="cursor-pointer"
                />
              ) : field.type === "select" && field.options && field.options.length > 0 ? (
                <select
                  value={String(rawVal ?? "")}
                  onChange={(e) => setDraft((d) => ({ ...d, [field.key]: e.target.value }))}
                  className="w-full px-2 py-1 text-[11px] rounded border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]"
                >
                  {field.options.map((opt) => (
                    <option key={opt} value={opt}>
                      {opt}
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  type={
                    field.type === "secret"
                      ? "password"
                      : field.type === "number"
                        ? "number"
                        : "text"
                  }
                  value={String(rawVal ?? "")}
                  placeholder={
                    isSecretConfigured
                      ? "Leave blank to keep existing secret"
                      : (field.placeholder ?? "")
                  }
                  onChange={(e) => setDraft((d) => ({ ...d, [field.key]: e.target.value }))}
                  className="w-full px-2 py-1 text-[11px] font-mono rounded border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]"
                />
              )}
              {field.description && (
                <div className="text-[10px] text-[var(--fg-muted)]">{field.description}</div>
              )}
            </label>
          );
        })}
      </div>
      <div className="flex justify-end">
        <button
          type="submit"
          disabled={saving}
          className="px-2.5 py-1 rounded text-[11px] border border-[var(--accent)] text-[var(--accent)] hover:bg-[var(--accent-soft)] cursor-pointer disabled:opacity-50"
        >
          {saving ? "Saving..." : "Save settings"}
        </button>
      </div>
    </form>
  );
};

interface PluginPermissionsPanelProps {
  record: PluginRecord;
  schema: PluginPermissionDecl[];
  onSave: (permissions: Record<string, boolean>) => Promise<void>;
}

const PluginPermissionsPanel: React.FC<PluginPermissionsPanelProps> = ({
  record,
  schema,
  onSave,
}) => {
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);

  async function togglePermission(key: string, nextValue: boolean) {
    setBusyKey(key);
    setErr(null);
    try {
      const next: Record<string, boolean> = { ...(record.permissions ?? {}), [key]: nextValue };
      await onSave(next);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setBusyKey(null);
    }
  }

  return (
    <div className="p-2.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] space-y-2">
      <div className="flex items-center justify-between">
        <span className="text-[11px] font-medium text-[var(--fg)]">
          Permissions (Exposed Model Tools)
        </span>
        {err && <span className="text-[10px] text-red-500">{err}</span>}
      </div>
      <div className="space-y-1.5">
        {schema.map((perm) => {
          const checked = record.permissions?.[perm.key] ?? perm.default;
          return (
            <label
              key={perm.key}
              className="flex items-start justify-between gap-2 cursor-pointer"
            >
              <div>
                <div className="text-[11px] text-[var(--fg)] font-medium">
                  {perm.label}{" "}
                  <span className="font-mono text-[10px] text-[var(--fg-muted)]">
                    ({perm.key})
                  </span>
                </div>
                {perm.description && (
                  <div className="text-[10px] text-[var(--fg-muted)]">{perm.description}</div>
                )}
              </div>
              <input
                type="checkbox"
                checked={checked}
                disabled={busyKey !== null}
                onChange={(e) => void togglePermission(perm.key, e.target.checked)}
                className="mt-0.5 cursor-pointer"
              />
            </label>
          );
        })}
      </div>
    </div>
  );
};

interface PluginOAuthPanelProps {
  client: AnimusClient;
  record: PluginRecord;
  onRefresh: () => Promise<void>;
}

const PluginOAuthPanel: React.FC<PluginOAuthPanelProps> = ({ client, record, onRefresh }) => {
  const status = record.auth_status;
  const isCredentials = status?.auth_kind === "credentials" || status?.flow === "credentials";
  const [busy, setBusy] = useState(false);
  const [activeFlow, setActiveFlow] = useState<OAuthStartResult | null>(null);
  const [showManual, setShowManual] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [credentialValues, setCredentialValues] = useState<Record<string, string>>({});
  const [feedback, setFeedback] = useState<{ ok: boolean; msg: string } | null>(null);

  useEffect(() => {
    if (!activeFlow) return;
    let cancelled = false;
    const timer = window.setInterval(() => {
      void (async () => {
        try {
          const view = await client.getOAuthFlowStatus(activeFlow.flow_id);
          if (cancelled) return;
          if (view.status === "completed") {
            setActiveFlow(null);
            setManualInput("");
            setShowManual(false);
            setFeedback({ ok: true, msg: "Signed in and reloaded." });
            await onRefresh();
          } else if (view.status === "failed" || view.status === "expired") {
            setActiveFlow(null);
            setFeedback({ ok: false, msg: view.error ?? `OAuth ${view.status}` });
          }
        } catch {
          // Keep waiting while user finishes browser login.
        }
      })();
    }, 2000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [activeFlow, client, onRefresh]);

  if (!status) return null;

  async function openInBrowser(url: string) {
    if (window.animusDesktop?.openExternal) {
      await window.animusDesktop.openExternal(url);
    } else {
      window.open(url, "_blank", "noopener,noreferrer");
    }
  }

  async function handleStart() {
    setBusy(true);
    setFeedback(null);
    try {
      const started = await client.startOAuth({ kind: "plugin", id: record.id });
      setActiveFlow(started);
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
      setActiveFlow(null);
      setCredentialValues({});
      setFeedback({ ok: true, msg: "Disconnected." });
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
            Account ({status.provider_label})
          </div>
          <div className="text-[10px] text-[var(--fg-muted)]">
            {status.connected
              ? `Connected${status.account_hint ? ` · ${status.account_hint}` : ""}`
              : "Not signed in"}
          </div>
        </div>
        <div className="flex items-center gap-1.5">
          {!isCredentials && (
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleStart()}
              className="px-2.5 py-1 rounded text-[11px] border border-[var(--accent)] text-[var(--accent)] hover:bg-[var(--accent-soft)] cursor-pointer disabled:opacity-50"
            >
              {status.connected
                ? `Reconnect ${status.provider_label}`
                : `Sign in with ${status.provider_label}`}
            </button>
          )}
          {status.connected && (
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleDisconnect()}
              className="px-2 py-1 rounded text-[11px] border border-[var(--border)] text-[var(--fg-muted)] hover:text-red-500 cursor-pointer disabled:opacity-50"
            >
              Disconnect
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

      {!isCredentials && activeFlow?.flow === "device_code" && activeFlow.user_code && (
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

      {!isCredentials && activeFlow?.flow === "authorization_code" && (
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

export const PluginManagerModal: React.FC<PluginManagerModalProps> = ({
  client,
  overview,
  characters,
  loading,
  error,
  appearance,
  onClose,
  onRefresh,
  onReload,
  onImportCapabilityPlugin,
  onPatchPlugin,
  onDeletePlugin,
}) => {
  const { locale } = appearance;
  const t = MESSAGES[locale];
  const labels = {
    zh: { enabled: "启用中", disabled: "已停用", remove: "移除服务", scope: "适用角色", offline: "离线", empty: "暂无设备", none: "暂无服务", services: "服务", automation: "自动触发", permissions: "权限与配置", close: "关闭", nodes: "设备服务", global: "全局服务", local: "本机", remote: "请在这台设备上修改账号和权限", all: "所有角色", linked: "已连接", login: "未连接", functions: "技术详情", filter: "查找设备", add: "导入服务", reload: "重新加载", refresh: "刷新", heading: "选择服务，管理账号和角色权限", shared: "这些服务可供各设备上的角色使用" },
    ja: { enabled: "有効", disabled: "無効", remove: "削除", scope: "対象キャラクター", offline: "オフライン", empty: "端末がありません", none: "サービスがありません", services: "サービス", automation: "自動実行", permissions: "権限と設定", close: "閉じる", nodes: "端末のサービス", global: "共通サービス", local: "この端末", remote: "アカウントと権限は対象端末で変更できます", all: "すべてのキャラクター", linked: "接続済み", login: "未接続", functions: "技術情報", filter: "端末を検索", add: "インポート", reload: "再読み込み", refresh: "更新", heading: "サービスを選択してアカウントと権限を管理", shared: "各端末から利用できます" },
    en: { enabled: "Enabled", disabled: "Disabled", remove: "Remove service", scope: "Character scope", offline: "Offline", empty: "No devices", none: "No services", services: "services", automation: "Automation", permissions: "Permissions & settings", close: "Close", nodes: "Device services", global: "Global services", local: "This device", remote: "Manage accounts and permissions on that device", all: "All characters", linked: "Connected", login: "Disconnected", functions: "Technical details", filter: "Find a device", add: "Import service", reload: "Reload", refresh: "Refresh", heading: "Select a service to manage accounts and permissions", shared: "Available to characters across devices" },
  }[locale];
  const directory = serviceDirectory[locale];
  const [selectedTab, setTab] = useState<ManagerTab | null>(null);
  const local = overview?.nodes.find(node => node.is_self);
  const catalog = (overview?.catalog ?? []).flatMap(id =>
    local?.plugins.filter(rec => rec.id === id && !rec.builtin) ?? [],
  );
  const tab = selectedTab ?? (catalog.length ? "catalog" : "nodes");
  const [nodeSearch, setNodeSearch] = useState("");
  const [selectedDeviceId, setSelectedDeviceId] = useState<string | null>(null);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  const nodes = overview?.nodes ?? [];
  const globalPlugins = overview?.global ?? [];

  useEffect(() => {
    const first = nodes.find(n => n.is_self) ?? nodes[0];
    if (!selectedDeviceId && first) {
      setSelectedDeviceId(first.device_id);
    }
  }, [nodes, selectedDeviceId]);

  const filteredNodes = useMemo(() => {
    const q = nodeSearch.trim().toLowerCase();
    if (!q) return nodes;
    return nodes.filter(
      (n) =>
        n.device_id.toLowerCase().includes(q) ||
        n.label.toLowerCase().includes(q) ||
        (n.peer_id ?? "").toLowerCase().includes(q),
    );
  }, [nodes, nodeSearch]);

  const activeNode: PluginNodeGroup | null = useMemo(() => {
    return nodes.find((n) => n.device_id === selectedDeviceId) ?? nodes[0] ?? null;
  }, [nodes, selectedDeviceId]);

  async function handleToggle(rec: PluginRecord) {
    setBusyId(rec.id);
    try {
      await onPatchPlugin(rec.id, { enabled: !rec.enabled });
    } finally {
      setBusyId(null);
    }
  }

  async function handleCharacterScopeChange(rec: PluginRecord, nextScope: string) {
    setBusyId(rec.id);
    try {
      await onPatchPlugin(rec.id, {
        character_scope: nextScope.trim() ? nextScope.trim() : null,
      });
    } finally {
      setBusyId(null);
    }
  }

  async function handleDelete(rec: PluginRecord) {
    setBusyId(rec.id);
    try {
      await onDeletePlugin(rec.id);
    } finally {
      setBusyId(null);
    }
  }

  function renderPluginCard(rec: PluginRecord, allowMutate: boolean) {
    const cardId = `${tab}:${tab === "nodes" ? activeNode?.device_id : ""}:${rec.id}:${rec.character_scope ?? ""}`;
    const isExpanded = expandedId === cardId;
    const inCatalog = tab === "catalog";
    const names: Record<string, string> = directory.names;
    const descriptions: Record<string, string> = directory.descriptions;
    const title = inCatalog && rec.bundled ? names[rec.id] : undefined;
    const description = (inCatalog && rec.bundled && descriptions[rec.id]) || rec.description;
    const isBusy = busyId === rec.id;
    const connected = rec.auth_status?.accounts?.filter(account => account.connected).length;
    const statusColor =
      rec.status === "loaded"
        ? "bg-emerald-500"
        : rec.status === "disabled"
          ? "bg-zinc-400"
          : "bg-red-500";

    return (
      <div
        key={cardId}
        className="rounded-md border border-[var(--border)] bg-[var(--surface-muted)] overflow-hidden"
      >
        <div className="px-3 py-2.5 flex items-center justify-between gap-2">
          <button
            type="button"
            aria-expanded={isExpanded}
            onClick={() => setExpandedId(isExpanded ? null : cardId)}
            className="flex-1 min-w-0 text-left cursor-pointer"
          >
            <div className="flex items-center gap-2 flex-wrap">
              <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${statusColor}`} />
              <span aria-hidden="true">{isExpanded ? "▾" : "▸"}</span>
              <span className="font-medium text-[var(--fg)] truncate">{title || rec.name || rec.id}</span>
              {inCatalog && (
                <span className="text-[11px] text-[var(--fg-muted)]">
                  {!rec.bundled && directory.imported + " · "}
                  {rec.scope === "global" ? labels.global : labels.local}
                  {!rec.error && " · " + (rec.enabled ? directory.on : directory.off)}
                </span>
              )}
              {rec.auth_status && (
                <span className="text-[11px] text-[var(--fg-muted)]">
                  {connected ? `${labels.linked} · ${connected}` : rec.auth_status.connected ? labels.linked : labels.login}
                </span>
              )}
              {rec.character_scope && <span className="text-[var(--accent)]">@{rec.character_scope}</span>}
            </div>
            {description && (
              <div className="text-[11px] text-[var(--fg-muted)] mt-0.5 truncate">
                {description}
              </div>
            )}
            {rec.error && (
              <div className="text-[11px] text-red-500 mt-1 break-all">{rec.error}</div>
            )}
          </button>

          {allowMutate && !rec.builtin && (
            <div className="flex items-center gap-1.5 shrink-0">
              <select
                disabled={isBusy}
                value={rec.character_scope ?? ""}
                onChange={(e) => void handleCharacterScopeChange(rec, e.target.value)}
                aria-label={labels.scope}
                className="max-w-32 px-1.5 py-1 rounded text-[11px] border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] cursor-pointer"
              >
                <option value="">{labels.all}</option>
                {characters.map((ch) => (
                  <option key={ch.character_id} value={ch.character_id}>
                    {ch.display_name} ({ch.character_id})
                  </option>
                ))}
              </select>
              <button
                type="button"
                disabled={isBusy}
                onClick={() => handleToggle(rec)}
                className={`px-2 py-1 rounded text-[11px] border cursor-pointer transition-colors ${
                  rec.enabled
                    ? "border-[var(--accent)] text-[var(--accent)]"
                    : "border-[var(--border)] text-[var(--fg-muted)]"
                }`}
              >
                {rec.enabled ? directory.disable : directory.enable}
              </button>
            </div>
          )}
        </div>

        {isExpanded && (
          <div className="px-3 pb-3 pt-1 border-t border-[var(--border)] space-y-2 bg-[var(--surface)]">
            {allowMutate && !rec.builtin && rec.auth_status && (
              rec.auth_status.multi_account ? (
                <PluginAccountsPanel locale={locale} client={client} record={rec} onRefresh={onRefresh} />
              ) : (
                <PluginOAuthPanel client={client} record={rec} onRefresh={onRefresh} />
              )
            )}
            {allowMutate &&
              !rec.builtin &&
              rec.permission_schema?.some((p) => p.key === "webhook") && (
                <details>
                  <summary className="cursor-pointer py-1">{labels.automation}</summary>
                  <PluginWebhookPanel client={client} record={rec} characters={characters} />
                </details>
              )}
            {allowMutate && !rec.builtin && (rec.permission_schema?.length || rec.config_schema?.length) ? (
              <details>
                <summary className="cursor-pointer py-1">{labels.permissions}</summary>
                {!!rec.permission_schema?.length && <PluginPermissionsPanel
                  record={rec} schema={rec.permission_schema}
                  onSave={(permissions) => onPatchPlugin(rec.id, { permissions })}
                />}
                {!!rec.config_schema?.length && <PluginSettingsForm
                  record={rec} schema={rec.config_schema}
                  onSave={(settings) => onPatchPlugin(rec.id, { settings })}
                />}
              </details>
            ) : null}
            <details>
              <summary className="cursor-pointer text-[var(--fg-muted)]">{labels.functions}</summary>
              <code className="block py-2">{rec.id} · {rec.kind} {rec.version}</code>
              {rec.capabilities.length === 0 ? (
                <div className="text-[11px] text-[var(--fg-muted)]">No exported functions.</div>
              ) : (
                <div className="space-y-1">
                  {rec.capabilities.map((cap) => (
                    <div
                      key={cap.name}
                      className="p-2 rounded border border-[var(--border)] bg-[var(--surface-muted)]"
                    >
                      <div className="font-mono text-[11px] text-[var(--fg)]">{cap.name}</div>
                      <div className="font-mono text-[10px] text-[var(--fg-muted)] break-all mt-0.5">
                        {cap.signature}
                      </div>
                      {cap.description && (
                        <div className="text-[11px] text-[var(--fg-muted)] mt-0.5">
                          {cap.description}
                        </div>
                      )}
                    </div>
                  ))}
                </div>
              )}
              {allowMutate && !rec.builtin && !rec.bundled && (
              <button
                type="button"
                disabled={isBusy}
                onClick={() => handleDelete(rec)}
                className="px-2 py-1 rounded text-[11px] border border-[var(--border)] text-[var(--fg-muted)] hover:text-red-500 cursor-pointer"
              >
                {labels.remove}
              </button>
              )}
            </details>
          </div>
        )}
      </div>
    );
  }

  return (
    <div className="fixed inset-0 z-50 bg-black/45 flex items-center justify-center p-4">
      <div className="w-full max-w-[780px] max-h-[82vh] rounded-lg border border-[var(--border)] bg-[var(--surface)] overflow-hidden text-xs flex flex-col">
        {/* Header */}
        <div className="h-11 px-4 border-b border-[var(--border)] flex items-center justify-between shrink-0">
          <div className="flex items-center gap-3">
            <span className="font-semibold text-[var(--fg)]">{t.services}</span>
            <div className="flex items-center gap-1">
              {(
                [
                  ...(catalog.length ? [["catalog", directory.title]] : []),
                  ["nodes", `${labels.nodes} (${nodes.length})`],
                  ["global", `${labels.global} (${globalPlugins.length})`],
                ] as Array<[ManagerTab, string]>
              ).map(([key, label]) => (
                <button
                  key={key}
                  type="button"
                  onClick={() => setTab(key)}
                  className={`px-2.5 py-1 rounded text-[11px] cursor-pointer transition-colors ${
                    tab === key
                      ? "bg-[var(--accent)] text-white font-medium"
                      : "text-[var(--fg-muted)] hover:text-[var(--fg)]"
                  }`}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>
          <button
            type="button"
            aria-label={labels.close}
            onClick={onClose}
            className="w-6 h-6 rounded flex items-center justify-center text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
          >
            <CloseIcon />
          </button>
        </div>

        {/* Action bar for capability tabs */}
          <div className="px-4 py-2 border-b border-[var(--border)] bg-[var(--surface-muted)] flex items-center justify-between gap-2 shrink-0">
            <div className="text-[11px] text-[var(--fg-muted)] min-w-0">
              {tab === "catalog" ? directory.hint : tab === "global" ? labels.shared : labels.heading}
            </div>
            <div className="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                disabled={loading}
                onClick={() => void onImportCapabilityPlugin()}
                className="px-2.5 py-1 rounded border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
              >
                {labels.add}
              </button>
              <button
                type="button"
                disabled={loading}
                onClick={() => void onReload()}
                className="px-2.5 py-1 rounded border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
              >
                {labels.reload}
              </button>
              <button
                type="button"
                disabled={loading}
                onClick={() => void onRefresh()}
                className="px-2.5 py-1 rounded border border-[var(--border)] bg-[var(--surface)] text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
              >
                {loading ? "…" : labels.refresh}
              </button>
            </div>
          </div>

        {error && (
          <div className="px-4 py-2 bg-red-500/10 border-b border-red-500/30 text-red-500 text-[11px] shrink-0">
            {error}
          </div>
        )}

        {/* Body */}
        <div className="flex-1 min-h-0 overflow-hidden flex">
          {tab === "catalog" && (
            <div className="flex-1 min-w-0 overflow-y-auto p-4 space-y-2">
              {catalog.map(rec => renderPluginCard(rec, true))}
            </div>
          )}
          {tab === "global" && (
            <div className="flex-1 overflow-y-auto p-4 space-y-2">
              {overview?.plugins_dir && (
                <div className="text-[10px] font-mono text-[var(--fg-muted)] mb-2">
                  dir: {overview.plugins_dir}
                </div>
              )}
              {globalPlugins.length === 0 ? (
                <div className="text-center py-8 text-[var(--fg-muted)]">
                  {labels.none}
                </div>
              ) : (
                globalPlugins.map((rec) => renderPluginCard(rec, true))
              )}
            </div>
          )}

          {tab === "nodes" && (
            <>
              {/* Left node selector (scales cleanly to many cluster devices) */}
              <div className="w-[210px] border-r border-[var(--border)] flex flex-col shrink-0">
                <div className="p-2 border-b border-[var(--border)]">
                  <input
                    type="text"
                    value={nodeSearch}
                    onChange={(e) => setNodeSearch(e.target.value)}
                    placeholder={labels.filter}
                    className="w-full px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[var(--fg)] text-[11px] outline-none"
                  />
                </div>
                <div className="flex-1 overflow-y-auto p-2 space-y-1">
                  {filteredNodes.map((n) => {
                    const isActive = activeNode?.device_id === n.device_id;
                    return (
                      <button
                        key={n.device_id}
                        type="button"
                        onClick={() => setSelectedDeviceId(n.device_id)}
                        className={`w-full px-2.5 py-2 rounded text-left cursor-pointer border transition-colors ${
                          isActive
                            ? "border-[var(--accent)] bg-[var(--surface-muted)]"
                            : "border-transparent hover:bg-[var(--surface-muted)]"
                        }`}
                      >
                        <div className="flex items-center justify-between gap-1">
                          <span className="font-medium text-[var(--fg)] truncate">
                            {n.label}
                            {n.is_self ? ` (${labels.local})` : ""}
                          </span>
                          <span
                            className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                              n.online ? "bg-emerald-500" : "bg-zinc-400"
                            }`}
                          />
                        </div>
                        <div className="text-[10px] text-[var(--fg-muted)] mt-0.5">
                          {n.online ? `${n.plugins.length} ${labels.services}` : labels.offline}
                        </div>
                      </button>
                    );
                  })}
                </div>
              </div>

              {/* Right plugin list for selected node */}
              <div className="flex-1 overflow-y-auto p-4 space-y-2">
                {!activeNode ? (
                  <div className="text-center py-8 text-[var(--fg-muted)]">{labels.empty}</div>
                ) : !activeNode.online ? (
                  <div className="text-center py-8 text-[var(--fg-muted)]">
                    {activeNode.label} · {labels.offline}
                  </div>
                ) : activeNode.plugins.length === 0 ? (
                  <div className="text-center py-8 text-[var(--fg-muted)]">
                    {activeNode.label} · {labels.none}
                  </div>
                ) : (
                  <>
                    <div className="text-[11px] text-[var(--fg-muted)] mb-2">
                      <span className="font-mono text-[var(--fg)]">{activeNode.label}</span>
                      {!activeNode.is_self && <span> · {labels.remote}</span>}
                    </div>
                    {activeNode.plugins.map((rec) => renderPluginCard(rec, activeNode.is_self))}
                  </>
                )}
              </div>
            </>
          )}

        </div>
      </div>
    </div>
  );
};
