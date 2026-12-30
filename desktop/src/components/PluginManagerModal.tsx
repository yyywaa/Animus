import React, { useEffect, useMemo, useState } from "react";
import type {
  CharacterConfig,
  PluginConfigField,
  PluginPatch,
  PluginGrants,
  PluginPermissionDecl,
  PluginRecord,
  PluginsOverviewResponse,
} from "@animus/client";
import type { AnimusClient } from "@animus/client";
import { MESSAGES } from "../i18n";
import type { AppearanceSettings } from "../theme";
import { PluginAccountsPanel } from "./PluginAccountsPanel";
import { PluginOAuthPanel } from "./PluginOAuthPanel";
import { PluginWebhookPanel } from "./PluginWebhookPanel";
import { QQSetupPanel } from "./QQSetupPanel";

import { groupPlugins } from "../pluginCenter";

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
  onRefresh: () => Promise<void>;
  onReload: () => Promise<void>;
  onImportCapabilityPlugin: () => Promise<void>;
  onPatchPlugin: (id: string, patch: PluginPatch) => Promise<void>;
  onDeletePlugin: (id: string, revision?: number) => Promise<void>;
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

export const PluginManagerModal: React.FC<PluginManagerModalProps> = ({
  client: localClient,
  overview,
  characters,
  loading,
  error,
  appearance,
  onRefresh,
  onReload,
  onImportCapabilityPlugin,
  onPatchPlugin: patchLocal,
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
  const [selected, setSelected] = useState<string | null>(null);
  const [peer, setPeer] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [remoteError, setRemoteError] = useState("");
  const [search, setSearch] = useState("");
  const [actionDevice, setActionDevice] = useState("");
  const actionNodes = overview?.nodes ?? [];
  const actionNode =
    actionNodes.find((node) => (node.management_id || node.peer_id || node.device_id) === actionDevice) ??
    actionNodes.find((node) => node.is_self);
  const cards = groupPlugins(overview?.nodes ?? []);
  const card = cards.find(c => c.id === selected);
  const active = card?.devices.find(d => (d.node.peer_id ?? null) === peer);
  const client = useMemo(() => peer ? localClient.forPluginDevice(peer) : localClient, [localClient, peer]);
  const names: Record<string, string> = directory.names;
  const icons: Record<string, string> = { qq: "QQ", mail: "✉", search: "⌕", xuexitong: "学", channels: "#" };

  async function onPatchPlugin(id: string, patch: PluginPatch) {
    if (!peer) return patchLocal(id, patch);
    setRemoteError("");
    try {
      await client.patchPlugin(id, patch);
      await onRefresh();
    } catch (err) {
      setRemoteError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleImport() {
    const key = actionNode?.peer_id ?? actionNode?.management_id;
    if (actionNode && !actionNode.is_self && key) {
      const path = window.prompt(
        locale === "zh" ? "目标设备上的插件目录路径" : "Plugin folder path on the target device",
      );
      if (!path?.trim()) return;
      setRemoteError("");
      try {
        await localClient.forPluginDevice(key).importPlugin(path.trim());
        await onRefresh();
      } catch (err) {
        setRemoteError(err instanceof Error ? err.message : String(err));
      }
      return;
    }
    await onImportCapabilityPlugin();
  }

  async function handleReload() {
    const key = actionNode?.peer_id ?? actionNode?.management_id;
    if (actionNode && !actionNode.is_self && key) {
      setRemoteError("");
      try {
        await localClient.forPluginDevice(key).reloadPlugins();
        await onRefresh();
      } catch (err) {
        setRemoteError(err instanceof Error ? err.message : String(err));
      }
      return;
    }
    await onReload();
  }

  async function handleToggle(rec: PluginRecord) {
    setBusyId(rec.id);
    try {
      await onPatchPlugin(rec.id, { expected_revision: rec.revision, enabled: !rec.enabled });
    } finally {
      setBusyId(null);
    }
  }

  async function grant(rec: PluginRecord, grants: PluginGrants, account?: string) {
    if (!card || !active) return;
    setBusyId(rec.id);
    setRemoteError("");
    try {
      if (account) {
        // Account-level changes are reconciled by the local plugin center so
        // every device holding the account is read before any write.
        const holders = card.devices.filter(d =>
          d.record.access?.accounts.some(b => b.account.id === account));
        const binding = holders[0]?.record.access?.accounts.find(b => b.account.id === account);
        if (!binding) throw new Error(locale === "zh" ? "账户暂不可用" : "Account unavailable");
        const expectedOf = (devices: typeof card.devices) => {
          const expected: Record<string, number> = {};
          for (const { node, record } of devices) {
            const key = node.management_id || node.peer_id || node.device_id;
            expected[key] = record.revision ?? 0;
          }
          return expected;
        };
        let view = card;
        let statuses = await localClient.savePluginAccount(
          rec.id, { ...binding.account, grants }, expectedOf(holders));
        if (Object.values(statuses).some(status => status !== "saved")) {
          // The page may be one revision behind (for example after a change
          // from another surface). Refresh once and retry with fresh grants.
          const fresh = await localClient.listPlugins();
          const freshCard = groupPlugins(fresh.nodes ?? []).find(item => item.id === rec.id);
          const freshHolders = freshCard?.devices.filter(d =>
            d.record.access?.accounts.some(b => b.account.id === account)) ?? [];
          const freshBinding = freshHolders[0]?.record.access?.accounts.find(b => b.account.id === account);
          if (freshCard && freshBinding) {
            view = freshCard;
            statuses = await localClient.savePluginAccount(
              rec.id, { ...freshBinding.account, grants }, expectedOf(freshHolders));
          }
        }
        const labelOf = (key: string) => view.devices.find(d =>
          (d.node.management_id || d.node.peer_id || d.node.device_id) === key)?.node.label ?? key;
        const text = locale === "zh"
          ? { saved: "已保存", rejected: "失败", unknown: "待核实" }
          : locale === "ja"
            ? { saved: "保存済み", rejected: "失敗", unknown: "要確認" }
            : { saved: "Saved", rejected: "Rejected", unknown: "Verify" };
        const outcomes = Object.entries(statuses).map(([key, status]) =>
          `${labelOf(key)} · ${text[status]}`);
        if (Object.values(statuses).some(status => status !== "saved")) {
          setRemoteError(outcomes.join(" / "));
        }
      } else {
        const target = active.node.peer_id
          ? localClient.forPluginDevice(active.node.peer_id)
          : localClient;
        await target.patchPlugin(rec.id, {
          expected_revision: rec.revision,
          access: { accounts: [], device_grants: grants },
        });
      }
      await onRefresh();
    } catch (err) {
      setRemoteError(String(err));
    } finally {
      setBusyId(null);
    }
  }

  function rolePermissions(rec: PluginRecord, grants: PluginGrants, id?: string) {
    const operations = (rec.permission_schema ?? []).filter(p => p.key !== "webhook");
    const options = operations.length ? operations : [{key:"use", label:directory.enable, default:true}];
    return characters.map(ch => {
      const actor = ch.character_uuid;
      if (!actor) return null;
      const selected = grants[actor] ?? [];
      return <div key={actor} className="py-2 flex flex-wrap gap-2 items-center">
        <span className="font-medium mr-1">{ch.display_name || ch.character_id}</span>
        {options.map(op => <label key={op.key} className="flex gap-1 items-center">
          <input type="checkbox" checked={selected.includes(op.key)}
            disabled={busyId !== null || (!selected.includes(op.key) && !(rec.permissions?.[op.key] ?? op.default))}
            onChange={e => {
              const next = e.target.checked ? [...selected, op.key] : selected.filter(v => v !== op.key);
              void grant(rec, {...grants, [actor]: next}, id);
            }} />
          {op.label}
        </label>)}
      </div>;
    });
  }

  async function handleDelete(rec: PluginRecord) {
    setBusyId(rec.id);
    setRemoteError("");
    try {
      const target = peer ? localClient.forPluginDevice(peer) : localClient;
      await target.deletePlugin(rec.id, rec.revision);
      await onRefresh();
    } catch (err) {
      setRemoteError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  }

  function renderPluginCard(rec: PluginRecord, allowMutate: boolean) {
    const cardId = `${peer ?? "local"}:${rec.id}`;
    const hiddenConfigKeys = new Set([
      "managed",
      "endpoint",
      "token",
      "sign_api_url",
      "protocol_version",
    ]);
    const configSchema = rec.id === "qq"
      ? (rec.config_schema ?? []).filter((field) => !hiddenConfigKeys.has(field.key))
      : (rec.config_schema ?? []);
    const isExpanded = true;
    const names: Record<string, string> = directory.names;
    const descriptions: Record<string, string> = directory.descriptions;
    const title = rec.bundled ? names[rec.id] : undefined;
    const description = (rec.bundled && descriptions[rec.id]) || rec.description;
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
          <div className="flex-1 min-w-0 text-left">
            <div className="flex items-center gap-2 flex-wrap">
              <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${statusColor}`} />

              <span className="font-medium text-[var(--fg)] truncate">{title || rec.name || rec.id}</span>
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
          </div>

          {allowMutate && !rec.builtin && (
            <div className="flex items-center gap-1.5 shrink-0">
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
            {allowMutate && !rec.builtin && (rec.id === "qq" ? (
              <QQSetupPanel
                device={active?.node.management_id || active?.node.peer_id || active?.node.device_id || ""}
                expectedUin={typeof rec.settings?.bound_uin === "string" ? rec.settings.bound_uin : undefined}
                client={client}
                record={rec}
                locale={locale}
                onRefresh={onRefresh}
                onPatchPlugin={(id, patch) => onPatchPlugin(id, { ...patch, expected_revision: rec.revision })}
              />
            ) : rec.auth_status ? (
              rec.auth_status.multi_account ? (
                <PluginAccountsPanel locale={locale} client={client} record={rec} onRefresh={onRefresh} />
              ) : (
                <PluginOAuthPanel client={client} record={rec} locale={locale} onRefresh={onRefresh} />
              )
            ) : null)}
            {!rec.builtin && (!rec.auth_status || !!rec.access?.accounts.length) && (
              <section className="border-t border-[var(--border)] pt-2">
                <strong>{locale === "zh" ? "角色权限" : locale === "ja" ? "キャラクター権限" : "Character access"}</strong>
                {!rec.access && <p>{labels.scope} · {rec.character_scope || labels.all}</p>}
                {rec.access?.accounts.length ? rec.access.accounts.map(binding => (
                  <div key={binding.local_account_id} className="mt-2 rounded border border-[var(--border)] px-2 py-1">
                    <div>{binding.account.label} · {binding.local_account_id}</div>
                    {rolePermissions(rec, binding.account.grants, binding.account.id)}
                  </div>
                )) : rolePermissions(rec, rec.access?.device_grants ?? {})}
              </section>
            )}
            {allowMutate &&
              !peer && !rec.builtin &&
              rec.permission_schema?.some((p) => p.key === "webhook") && (
                <details>
                  <summary className="cursor-pointer py-1">{labels.automation}</summary>
                  <PluginWebhookPanel client={client} record={rec} characters={characters} />
                </details>
              )}
            {allowMutate && !rec.builtin && (rec.permission_schema?.length || configSchema.length) ? (
              <details>
                <summary className="cursor-pointer py-1">{labels.permissions}</summary>
                {!!rec.permission_schema?.length && <PluginPermissionsPanel
                  record={rec} schema={rec.permission_schema}
                  onSave={(permissions) => onPatchPlugin(rec.id, { expected_revision: rec.revision, permissions })}
                />}
                {!!configSchema.length && <PluginSettingsForm
                  record={rec} schema={configSchema}
                  onSave={(settings) => onPatchPlugin(rec.id, { expected_revision: rec.revision, settings })}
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
      <div className="flex flex-col h-full">
        {/* Action bar for capability tabs */}
          <div className="px-4 py-2 border-b border-[var(--border)] bg-[var(--surface-muted)] flex items-center justify-between gap-2 shrink-0">
            <div className="text-[11px] text-[var(--fg-muted)] min-w-0">
              {labels.heading}
            </div>
            <div className="flex items-center gap-1.5 shrink-0">
              <select
                aria-label={locale === "zh" ? "目标设备" : "Target device"}
                value={actionNode ? (actionNode.management_id || actionNode.peer_id || actionNode.device_id) : ""}
                onChange={(event) => setActionDevice(event.target.value)}
                className="px-1.5 py-1 rounded text-[11px] border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]"
              >
                {actionNodes.map((node) => {
                  const key = node.management_id || node.peer_id || node.device_id;
                  return <option key={key} value={key}>{node.is_self ? labels.local : node.label}</option>;
                })}
              </select>
              <button
                type="button"
                disabled={loading}
                onClick={() => void handleImport()}
                className="px-2.5 py-1 rounded border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
              >
                {labels.add}
              </button>
              <button
                type="button"
                disabled={loading}
                onClick={() => void handleReload()}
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

        {(error || remoteError) && (
          <div className="px-4 py-2 bg-red-500/10 border-b border-red-500/30 text-red-500 text-[11px] shrink-0">
            {error || remoteError}
          </div>
        )}

        <div className="flex-1 min-h-0 flex">
          <div className="w-[37%] min-w-[145px] border-r border-[var(--border)] p-3 overflow-y-auto">
            <input type="search" value={search} onChange={e => setSearch(e.target.value)}
              placeholder={locale === "zh" ? "查找插件" : locale === "ja" ? "プラグイン検索" : "Find plugin"}
              className="w-full mb-3 px-2 py-1.5 rounded border border-[var(--border)] bg-[var(--surface)]" />
            <div className="grid grid-cols-[repeat(auto-fill,minmax(76px,1fr))] gap-2">
              {cards.filter(c => [c.id, c.name, names[c.id]].join(" ").toLowerCase().includes(search.trim().toLowerCase())).map(c => {
                const title = names[c.id] || c.name;
                return <button key={c.id} aria-pressed={c.id === selected} title={title}
                  className={`flex flex-col items-center gap-1.5 min-w-0 py-3 rounded-lg cursor-pointer hover:bg-[var(--surface-muted)] ${selected === c.id ? "bg-[var(--accent-soft)] text-[var(--accent)]" : ""}`}
                  onClick={() => {
                    setSelected(c.id);
                    setPeer(c.devices[0]!.node.peer_id ?? null);
                    setRemoteError("");
                  }}>
                  <span aria-hidden="true" className="w-9 h-9 rounded-xl border border-[var(--border)] bg-[var(--surface)] grid place-items-center font-semibold text-sm">
                    {icons[c.id] || title.slice(0, 2).toUpperCase()}
                  </span>
                  <span className="w-full truncate px-1">{title}</span>
                </button>;
              })}
            </div>
          </div>
          <div className="flex-1 min-w-0 overflow-y-auto p-4 space-y-3">
            {!card && <p className="text-[var(--fg-muted)]">{cards.length ? labels.heading : labels.none}</p>}
            {card && <>
              {card.accounts.length > 0 && <div className="space-y-1 rounded border border-[var(--border)] p-2">
                {card.accounts.map(account => <div key={account.id}>
                  <strong>{account.label}</strong>
                  <span className="ml-2 text-[11px] text-[var(--fg-muted)]">{account.id}</span>
                  <div className="flex flex-wrap gap-2 mt-1">
                    {account.devices.map(device => <span key={device.node.peer_id || device.node.device_id}
                      className="text-[11px] text-[var(--fg-muted)]">
                      {device.node.label} · {device.node.online ? (device.record.enabled ? directory.on : directory.off)
                        : device.lastKnown === "connected" ? (locale === "zh" ? "离线 · 上次已连接" : "Offline · last connected")
                        : device.lastKnown === "disabled" ? (locale === "zh" ? "离线 · 上次未启用" : "Offline · last disabled")
                        : (locale === "zh" ? "状态未知" : "Status unknown")}
                    </span>)}
                  </div>
                </div>)}
              </div>}
              <div className="flex flex-wrap gap-2">
                {card.devices.map(({node, record, lastKnown}) => <button key={node.peer_id || node.device_id || "self"}
                  onClick={() => {setPeer(node.peer_id ?? null); setRemoteError("");}}
                  aria-pressed={active?.node === node}
                  className={`px-2 py-1.5 rounded border cursor-pointer ${active?.node === node ? "text-[var(--accent)] border-[var(--accent)]" : "border-[var(--border)]"}`}>
                  {node.label} · {node.online ? (record.enabled ? directory.on : directory.off)
                    : lastKnown === "connected" ? (locale === "zh" ? "离线 · 上次已连接" : "Offline · last connected")
                    : lastKnown === "disabled" ? (locale === "zh" ? "离线 · 上次未启用" : "Offline · last disabled")
                    : (locale === "zh" ? "状态未知" : "Status unknown")}
                </button>)}
              </div>
              {active?.node.online ? renderPluginCard(active.record, true) :
                <span className="text-[var(--fg-muted)]">{locale === "zh" ? "离线，无法修改；重新连接后会刷新状态" : "Offline: changes are disabled until reconnect"}</span>}
            </>}
          </div>
        </div>
      </div>
  );
};
