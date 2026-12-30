import React, { useEffect, useRef, useState } from "react";
import type { NodeConfigPatch, PublicNodeConfig } from "@animus/client";
import type { AnimusShellProps } from "../plugins/types";
import type { Locale } from "../i18n";
import { ACCENT_PRESETS, type ThemeMode } from "../theme";
import { CloseIcon, TrashIcon } from "./Icons";

import { NotificationSettings, notificationLabels } from "./Notifications";
import { Sharing, sharingLabels } from "./Sharing";

export type SettingsTab = "models" | "plugins" | "devices" | "backup" | "node" | "appearance" | "sharing" | "notifications";

type Props = Pick<
  AnimusShellProps,
  | "t"
  | "client"
  | "appearance"
  | "onChangeAppearance"
  | "uiPlugins"
  | "onImportUiPlugin"
  | "onRemoveUiPlugin"
  | "nodeConfig"
  | "onSaveConfig"
  | "identity"
  | "characters"
  | "selectedChar"
  | "taskCenter"
>;

export function Settings({
  t,
  client,
  appearance,
  onChangeAppearance,
  uiPlugins,
  onImportUiPlugin,
  onRemoveUiPlugin,
  nodeConfig,
  onSaveConfig,
  identity,
  characters,
  selectedChar,
  taskCenter,
  onClose,
  tab,
  setTab,
  children,
}: Props & {
  onClose: () => void;
  tab: SettingsTab;
  setTab: (tab: SettingsTab) => void;
  children: React.ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [copied, setCopied] = useState(false);
  const [profileName, setProfileName] = useState("");
  const [profileSaved, setProfileSaved] = useState(false);
  const endpoint = identity?.endpoint_id || identity?.device_id;
  useEffect(() => {
    dialog.current?.showModal();
    void client
      .getPhoneProfile()
      .then((res) => setProfileName(res.display_name ?? ""))
      .catch(() => {});
  }, [client]);

  return (
    <dialog
      ref={dialog}
      onClose={onClose}
      aria-label={t.settings}
      className="m-auto w-[940px] max-w-[94vw] rounded-xl bg-[var(--surface)] text-[var(--fg)] backdrop:bg-black/40 text-xs"
    >
      <header className="flex items-center justify-between border-b border-[var(--border)] px-5 py-4">
        <strong className="text-sm">{t.settings}</strong>
        <button
          aria-label={t.closeSettings}
          className="cursor-pointer p-1"
          onClick={() => dialog.current?.close()}
        >
          <CloseIcon />
        </button>
      </header>
      <div className="flex h-[min(640px,78vh)]">
        <nav className="w-36 overflow-y-auto shrink-0 space-y-1 p-2 bg-[var(--surface-muted)]">
          {(
            [
              ["node", t.localNode],
              ["models", { zh: "全局模型", en: "Global model", ja: "既定モデル" }[appearance.locale]],
              ["plugins", t.services],
              ["devices", t.devices],
              ["backup", t.backup],
              ["notifications", notificationLabels[appearance.locale].title],
              ["sharing", sharingLabels[appearance.locale].title],
              ["appearance", t.appearance],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              aria-pressed={tab === id}
              onClick={() => setTab(id)}
              className="w-full rounded-md text-left px-3 py-2.5 cursor-pointer hover:bg-current/5 aria-pressed:bg-[var(--accent-soft)] aria-pressed:text-[var(--accent)]"
            >
              {label}
            </button>
          ))}
        </nav>
        <div className={`min-w-0 flex-1 overflow-y-auto ${["models", "plugins", "devices", "backup"].includes(tab) ? "" : "p-5 space-y-4"}`}>
          {children}
          {tab === "node" && (
            <>
              <div className="rounded-lg border border-[var(--border)] bg-[var(--bg)] p-3 space-y-2">
                <div className="font-medium">
                  {{ zh: "我的用户名（群聊显示名）", en: "Display name (group chat)", ja: "表示名（グループチャット）" }[appearance.locale]}
                </div>
                <div className="flex items-center gap-2">
                  <input
                    value={profileName}
                    onChange={(e) => {
                      setProfileName(e.target.value);
                      setProfileSaved(false);
                    }}
                    maxLength={64}
                    placeholder={{ zh: "输入你想在群聊里显示的名字", en: "Name shown in group chats", ja: "グループチャットで表示する名前" }[appearance.locale]}
                    className="flex-1 px-2.5 py-1.5 rounded border border-[var(--border)] bg-[var(--surface)] text-xs text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
                  />
                  <button
                    type="button"
                    disabled={!profileName.trim()}
                    onClick={async () => {
                      await client.updatePhoneProfile(profileName.trim());
                      setProfileSaved(true);
                    }}
                    className="px-3 py-1.5 rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-xs text-[var(--fg)] disabled:opacity-40 cursor-pointer"
                  >
                    {profileSaved ? "✓" : t.save}
                  </button>
                </div>
              </div>
              <div className="font-medium">{identity?.device_id || t.localNode}</div>
              {endpoint && (
                <button
                  className="text-left text-[var(--fg-muted)] cursor-pointer"
                  onClick={async () => {
                    await navigator.clipboard.writeText(endpoint);
                    setCopied(true);
                  }}
                >
                  <code className="block break-all mb-1">{endpoint}</code>
                  {copied ? "✓ " : ""}
                  {t.copyHashTitle}
                </button>
              )}
              {taskCenter}
            </>
          )}
          {nodeConfig ? (
            <NodeForm t={t} nodeConfig={nodeConfig} tab={tab} onSaveConfig={onSaveConfig} />
          ) : (
            tab === "node" && <p>{t.nodeOffline}</p>
          )}
          {tab === "notifications" && <NotificationSettings characters={characters} locale={appearance.locale} />}
          {tab === "sharing" && (
            <Sharing
              characters={characters}
              selected={selectedChar?.character_uuid}
              locale={appearance.locale}
            />
          )}
          {tab === "appearance" && (
            <div className="p-2 rounded border border-[var(--border)] bg-[var(--surface-muted)] space-y-2">
              <div className="flex items-center justify-between">
                <span className="text-[11px] text-[var(--fg-muted)]">{t.languageLabel}</span>
                <div className="flex gap-1">
                  {(
                    [
                      ["zh", "中文"],
                      ["ja", "日本語"],
                      ["en", "EN"],
                    ] as Array<[Locale, string]>
                  ).map(([loc, label]) => (
                    <button
                      key={loc}
                      type="button"
                      onClick={() => onChangeAppearance({ ...appearance, locale: loc })}
                      className={`px-1.5 py-0.5 text-[10px] font-mono rounded border cursor-pointer ${
                        appearance.locale === loc
                          ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
                          : "border-[var(--border)] bg-[var(--surface)] text-[var(--fg-muted)]"
                      }`}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              </div>

              <div className="flex items-center justify-between">
                <span className="text-[11px] text-[var(--fg-muted)]">{t.themeLabel}</span>
                <div className="flex gap-1">
                  {(["light", "dark", "system"] as ThemeMode[]).map((mode) => (
                    <button
                      key={mode}
                      type="button"
                      onClick={() => onChangeAppearance({ ...appearance, theme: mode })}
                      className={`px-1.5 py-0.5 text-[10px] font-mono rounded border cursor-pointer ${
                        appearance.theme === mode
                          ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
                          : "border-[var(--border)] bg-[var(--surface)] text-[var(--fg-muted)]"
                      }`}
                    >
                      {mode === "light" ? t.themeLight : mode === "dark" ? t.themeDark : t.themeAuto}
                    </button>
                  ))}
                </div>
              </div>

              <div className="flex items-center justify-between gap-2">
                <span className="text-[11px] text-[var(--fg-muted)]">{t.accentLabel}</span>
                <div className="flex items-center gap-1.5">
                  {ACCENT_PRESETS.map((p) => (
                    <button
                      key={p.hex}
                      type="button"
                      title={p.name}
                      onClick={() => onChangeAppearance({ ...appearance, accent: p.hex })}
                      className="w-4 h-4 rounded-full cursor-pointer border"
                      style={{
                        backgroundColor: p.hex,
                        borderColor:
                          appearance.accent.toLowerCase() === p.hex.toLowerCase()
                            ? "var(--fg)"
                            : "transparent",
                      }}
                    />
                  ))}
                  <input
                    type="color"
                    title={t.customAccentTitle}
                    value={appearance.accent}
                    onChange={(e) => onChangeAppearance({ ...appearance, accent: e.target.value })}
                    className="w-5 h-5 p-0 border-0 bg-transparent cursor-pointer"
                  />
                </div>
              </div>

              {/* UI Components / Skins Selector + Import */}
              <div className="pt-2 border-t border-[var(--border)] space-y-1.5">
                <div className="text-[11px] text-[var(--fg-muted)]">{t.uiPluginsLabel}</div>
                <div className="space-y-1">
                  <button
                    type="button"
                    onClick={() => onChangeAppearance({ ...appearance, activePluginId: null })}
                    className={`w-full text-left px-2 py-1 text-[11px] rounded border cursor-pointer ${
                      appearance.activePluginId === null
                        ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
                        : "border-[var(--border)] bg-[var(--surface)] text-[var(--fg-muted)]"
                    }`}
                  >
                    {t.defaultSvgSkin}
                  </button>
                  {uiPlugins.map((p) => {
                    const active = appearance.activePluginId === p.id;
                    return (
                      <div key={p.id} className="flex items-center gap-1">
                        <button
                          type="button"
                          onClick={() => onChangeAppearance({ ...appearance, activePluginId: p.id })}
                          className={`flex-1 min-w-0 text-left px-2 py-1 text-[11px] rounded border cursor-pointer flex items-center justify-between gap-1 ${
                            active
                              ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
                              : "border-[var(--border)] bg-[var(--surface)] text-[var(--fg-muted)]"
                          }`}
                        >
                          <span className="truncate">{p.name}</span>
                          {p.builtin && (
                            <span className="text-[9px] font-mono opacity-75 shrink-0">{t.builtinTag}</span>
                          )}
                        </button>
                        {!p.builtin && (
                          <button
                            type="button"
                            onClick={() => void onRemoveUiPlugin(p.id)}
                            className="p-1 rounded border border-[var(--border)] text-[var(--danger)] hover:bg-[var(--surface)] cursor-pointer shrink-0"
                          >
                            <TrashIcon />
                          </button>
                        )}
                      </div>
                    );
                  })}
                </div>
                <button
                  type="button"
                  onClick={() => void onImportUiPlugin()}
                  className="w-full py-1 text-[11px] rounded border border-dashed border-[var(--border-strong)] text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
                >
                  {t.importUiPlugin}
                </button>
              </div>
            </div>
          )}
        </div>
      </div>
    </dialog>
  );
}

function NodeForm({
  t,
  nodeConfig,
  tab,
  onSaveConfig,
}: Pick<Props, "t" | "onSaveConfig"> & {
  nodeConfig: PublicNodeConfig;
  tab: SettingsTab;
}) {
  const [sandboxMem, setSandboxMem] = useState(String(nodeConfig.sandbox.memory_limit_mb));
  const [sandboxTimeout, setSandboxTimeout] = useState(String(nodeConfig.sandbox.default_timeout_ms));
  const [bashWait, setBashWait] = useState(String(nodeConfig.bash.default_wait_ms));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState("");
  if (tab !== "node") return null;

  async function save(e: React.FormEvent) {
    e.preventDefault();
    setSaving(true);
    setError("");
    setSaved("");
    try {
      const patch: NodeConfigPatch = {
        sandbox: {
          memory_limit_mb: Math.max(8, Number(sandboxMem) || 32),
          default_timeout_ms: Math.max(1000, Number(sandboxTimeout) || 60000),
        },
        bash: {
          default_wait_ms: Math.max(500, Number(bashWait) || 15000),
        },
      };
      await onSaveConfig(patch);
      setSaved(tab);
    } catch (err) {
      setError(String(err));
    } finally {
      setSaving(false);
    }
  }

  return (
    <form onSubmit={save} className="space-y-4" onChange={() => setSaved("")}>
      <fieldset disabled={saving} className="space-y-3">
        <div className="grid grid-cols-2 gap-3">
          <label className="space-y-1">
            <span className="text-[11px] text-[var(--fg-muted)]">{t.sandboxMemLabel}</span>
            <input
              type="number"
              min={8}
              value={sandboxMem}
              onChange={(e) => setSandboxMem(e.target.value)}
              className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)]"
            />
          </label>
          <label className="space-y-1">
            <span className="text-[11px] text-[var(--fg-muted)]">{t.bashWaitLabel}</span>
            <input
              type="number"
              min={500}
              value={bashWait}
              onChange={(e) => setBashWait(e.target.value)}
              className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)]"
            />
          </label>
        </div>

        <label className="block space-y-1">
          <span className="text-[11px] text-[var(--fg-muted)]">{t.sandboxTimeoutLabel}</span>
          <input
            type="number"
            min={1000}
            value={sandboxTimeout}
            onChange={(e) => setSandboxTimeout(e.target.value)}
            className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)]"
          />
        </label>
      </fieldset>
      {error && (
        <p role="alert" className="break-all text-[var(--danger)]">
          {error}
        </p>
      )}
      <button
        type="submit"
        disabled={saving}
        className="w-full py-1.5 text-xs font-medium rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)] hover:border-[var(--accent)] disabled:opacity-50 cursor-pointer"
      >
        {saving ? t.saving : saved === tab ? t.savedHint : t.saveConfig}
      </button>
    </form>
  );
}
