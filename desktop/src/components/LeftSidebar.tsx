import React, { useState } from "react";
import type { CharacterConfig, PhoneChatSummary } from "@animus/client";
import type { Messages } from "../i18n";
import { PluginSlot } from "../plugins/PluginSlot";
import type { AnimusShellProps, UiPluginContext, UiPluginDefinition } from "../plugins/types";
import { CloudIcon, PlusIcon } from "./Icons";
import { PhoneGroupList } from "./GroupChatPane";

interface LeftSidebarProps {
  t: Messages;
  phoneChats: PhoneChatSummary[];
  selectedGroupId: string | null;
  onSelectGroup: (id: string | null) => void;
  onOpenCreateGroup: () => void;
  characters: CharacterConfig[];
  selectedId: string | null;
  unreadBadge: (character: CharacterConfig) => React.ReactNode;
  onSelect: (id: string) => void;
  onCreateCharacter: (id: string, displayName: string) => Promise<void>;
  navigation: React.ReactNode;
  activePlugin: UiPluginDefinition | null;
  pluginCtx: UiPluginContext;
}

export const LeftSidebar: React.FC<LeftSidebarProps> = ({
  t,
  phoneChats,
  selectedGroupId,
  onSelectGroup,
  onOpenCreateGroup,
  characters,
  selectedId,
  unreadBadge,
  onSelect,
  onCreateCharacter,
  navigation,
  activePlugin,
  pluginCtx,
}) => {
  const [creating, setCreating] = useState(false);
  const [newName, setNewName] = useState("");

  async function submitCreate(e: React.FormEvent) {
    e.preventDefault();
    const trimmed = newName.trim();
    if (!trimmed) return;
    const slug =
      trimmed
        .toLowerCase()
        .replace(/[^a-z0-9_-]+/g, "-")
        .replace(/^-+|-+$/g, "") || `char-${Date.now().toString(36)}`;
    await onCreateCharacter(slug, trimmed);
    setNewName("");
    setCreating(false);
  }

  return (
    <aside className="w-[216px] shrink-0 h-full flex flex-col border-r border-[var(--border)] bg-[var(--surface)] select-none">
      {/* Top titlebar spacer (macOS traffic lights occupy ~72px on the left) */}
      <div className="h-10 px-3 flex items-center justify-between border-b border-[var(--border)] drag-region">
        <span
          className={`${
            window.animusDesktop?.platform === "darwin" ? "pl-[68px]" : ""
          } text-xs font-mono tracking-wider text-[var(--fg-muted)]`}
        >
          ANIMUS
        </span>
        <button
          onClick={() => setCreating((v) => !v)}
          title={t.newCharacterTitle}
          className="no-drag w-6 h-6 rounded flex items-center justify-center border border-[var(--border)] text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
        >
          <PlusIcon />
        </button>
      </div>

      {/* Inline create character */}
      {creating && (
        <form
          onSubmit={submitCreate}
          className="p-2 border-b border-[var(--border)] bg-[var(--surface-muted)] flex gap-1.5"
        >
          <input
            autoFocus
            value={newName}
            onChange={(e) => setNewName(e.target.value)}
            placeholder={t.characterNamePlaceholder}
            className="flex-1 min-w-0 px-2 py-1 text-xs rounded border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
          />
          <button
            type="submit"
            className="px-2 py-1 text-xs rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)] cursor-pointer"
          >
            {t.createShort}
          </button>
        </form>
      )}

      {/* Character list (No Sessions!) */}
      <div className="flex-1 overflow-y-auto p-2 space-y-1">
        <div className="px-2 py-1 text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
          {t.charactersHeading}
        </div>
        {characters.length === 0 ? (
          <div className="px-2 py-3 text-xs text-[var(--fg-muted)]">{t.noCharactersHint}</div>
        ) : (
          characters.map((ch) => {
            const active = ch.character_id === selectedId;
            return (
              <button
                key={ch.character_id}
                onClick={() => onSelect(ch.character_id)}
                className={`w-full text-left px-2.5 py-2 rounded-md border transition-colors cursor-pointer flex items-center justify-between gap-2 ${
                  active
                    ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
                    : "border-transparent hover:bg-[var(--surface-muted)] text-[var(--fg-muted)] hover:text-[var(--fg)]"
                }`}
              >
                <div className="min-w-0">
                  <div className="text-xs font-medium truncate text-[var(--fg)]">{ch.display_name}</div>
                  <div className="text-[11px] font-mono truncate text-[var(--fg-muted)]">{ch.model}</div>
                </div>
                {unreadBadge(ch)}
                {active && <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] shrink-0" />}
              </button>
            );
          })
        )}
        <div className="pt-2 mt-2 border-t border-[var(--border)]">
          <PhoneGroupList
            t={t}
            chats={phoneChats}
            selectedGroupId={selectedGroupId}
            onSelectGroup={onSelectGroup}
            onOpenCreateGroup={onOpenCreateGroup}
          />
        </div>
      </div>

      <PluginSlot plugin={activePlugin} slot="sidebar.footer" ctx={pluginCtx} />
      {navigation}
    </aside>
  );
};

export function Navigation({
  t,
  identity,
  syncStatus,
  nodeOnline,
  healthPanel,
  peers,
  onOpenActivitySpace,
  onOpenPlugins,
  onOpenBackup,
  onSettings,
  onModels,
  appearance,
  nodeConfig,
}: Pick<
  AnimusShellProps,
  | "t"
  | "identity"
  | "syncStatus"
  | "nodeOnline"
  | "healthPanel"
  | "peers"
  | "onOpenActivitySpace"
  | "onOpenPlugins"
  | "onOpenBackup"
  | "nodeConfig"
  | "appearance"
> & { onSettings: () => void; onModels: () => void }) {
  const pendingExpCount = syncStatus?.pending_experiences.length ?? 0;
  const hasMeteredPrompt = Boolean(syncStatus?.pending_metered_prompt);
  const row =
    "flex items-center justify-between w-full px-2 py-2 text-xs rounded-md hover:bg-current/5 cursor-pointer";
  return (
    <nav className="shrink-0 border-t border-[var(--border)] p-2 bg-[var(--surface)]">
      <button className={row} onClick={onOpenActivitySpace}>
        {t.devices}
        <span className="text-[var(--fg-muted)]">{peers.length}</span>
      </button>
      <button className={row} onClick={onOpenPlugins}>
        {t.services}
      </button>
      <button className={row} onClick={onModels}>
        {{ zh: "全局模型", en: "Global model", ja: "既定モデル" }[appearance.locale]}
        <span className="max-w-[65%] truncate text-[var(--fg-muted)]">{nodeConfig?.llm.connection_id ? nodeConfig.llm.default_model : "＋"}</span>
      </button>
      <button className={row} onClick={onSettings}>
        {t.settings}
      </button>
      <div className="mt-1 pt-1 border-t border-[var(--border)]">
        {healthPanel}
        {/* Network & Backup trigger */}
        <button
          title={t.backup}
          aria-label={t.backup}
          onClick={onOpenBackup}
          className={`w-full px-2 py-1.5 rounded border text-left flex items-center justify-between gap-2 cursor-pointer transition-colors ${
            hasMeteredPrompt
              ? "border-[var(--warning)] bg-[var(--surface-muted)]"
              : "border-[var(--border)] hover:border-[var(--accent-border)] bg-[var(--surface)]"
          }`}
        >
          <div className="flex items-center gap-1.5 min-w-0">
            <span
              className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                !nodeOnline
                  ? "bg-[var(--danger)]"
                  : syncStatus?.is_metered_network
                    ? "bg-[var(--warning)]"
                    : "bg-[var(--accent)]"
              }`}
            />
            <span className="text-[11px] truncate text-[var(--fg)]">
              {!nodeOnline
                ? t.nodeOffline
                : syncStatus?.is_metered_network
                  ? t.meteredNetwork
                  : identity?.enabled
                    ? t.p2pOnline
                    : t.localOnline}
            </span>
          </div>
          <div className="flex items-center gap-1 text-[11px] font-mono text-[var(--fg-muted)] shrink-0">
            <CloudIcon />
            <span>{pendingExpCount > 0 ? t.pendingCount(pendingExpCount) : t.backup}</span>
          </div>
        </button>
      </div>
    </nav>
  );
}
