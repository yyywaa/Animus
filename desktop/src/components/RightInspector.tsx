import type { AnimusClient } from "@animus/client";
import React, { useState } from "react";
import type { AnimusShellProps, UiPluginContext, UiPluginDefinition } from "../plugins/types";
import { PluginSlot } from "../plugins/PluginSlot";
import { ChevronIcon } from "./Icons";

type Props = Pick<
  AnimusShellProps,
  | "nodeConfig"
  | "t"
  | "appearance"
  | "selectedChar"
  | "sections"
  | "onChangeSections"
  | "onSaveCharacter"
  | "onDeleteCharacter"
  | "memoryStudio"
  | "skillStudio"
  | "onTriggerCompact"
  | "onTriggerDream"
  | "dreaming"
  | "dreamFeedback"
  | "search"
> & {
  onModels: () => void;
  onOpenDreams: () => void;
  activePlugin: UiPluginDefinition | null;
  pluginCtx: UiPluginContext;
  client: AnimusClient;
  assignments: React.ReactNode;
};

export function RightInspector({
  t,
  appearance,
  selectedChar: character,
  nodeConfig,
  onModels,
  onOpenDreams,
  sections: { instructionsOpen },
  onChangeSections,
  onSaveCharacter,
  onDeleteCharacter,
  memoryStudio,
  skillStudio,
  search,
  assignments,
  client,
  onTriggerCompact,
  onTriggerDream,
  dreaming = false,
  dreamFeedback = null,
  activePlugin,
  pluginCtx,
}: Props) {
  const follows = character?.connection_id === "global";
  const llm = nodeConfig?.llm;
  const connection = llm?.connections?.find(c => c.id === (follows ? llm.connection_id : character?.connection_id));
  const [displayName, setDisplayName] = useState(character?.display_name ?? "");
  const [instructions, setInstructions] = useState(character?.base_instructions ?? "");
  const [saving, setSaving] = useState(false);
  const [savedHint, setSavedHint] = useState<string | null>(null);

  async function saveCharacter(e: React.FormEvent) {
    e.preventDefault();
    setSaving(true);
    try {
      if (character) {
        await onSaveCharacter({
          display_name: displayName.trim() || character.display_name,
          base_instructions: instructions,
        });
      }
      setSavedHint(t.savedHint);
      setTimeout(() => setSavedHint(null), 1500);
    } catch {
      // App displays the save error in the chat pane.
    } finally {
      setSaving(false);
    }
  }

  return (
    <aside className="w-[276px] shrink-0 h-full flex flex-col border-l border-[var(--border)] bg-[var(--surface)]">
      <div className="h-10 px-3 border-b border-[var(--border)] flex items-center justify-between drag-region">
        <span className="truncate text-sm font-medium">{character?.display_name ?? t.inspectorHeader}</span>
        {savedHint && <span className="text-[11px] font-mono text-[var(--accent)]">{savedHint}</span>}
      </div>

      <div className="flex-1 overflow-y-auto p-3 space-y-4 text-xs">
        {character && (
          <div className="character-tools grid grid-cols-2 gap-2">
            {memoryStudio}
            {skillStudio}
            {search}
            {assignments}
          </div>
        )}
        {character && (
          <WakeWebhooks key={character.character_id} id={character.character_id} client={client} locale={appearance.locale} />
        )}
        <PluginSlot plugin={activePlugin} slot="inspector.extra" ctx={pluginCtx} />
        <form onSubmit={saveCharacter} className="space-y-3">
          {/* Character basics */}
          {character ? (
            <div className="space-y-2">
              <label className="block space-y-1">
                <span className="text-[11px] text-[var(--fg-muted)]">{t.characterNameLabel}</span>
                <input
                  value={displayName}
                  onChange={(e) => setDisplayName(e.target.value)}
                  className="w-full px-2 py-1 text-xs rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
                />
              </label>
              <button type="button" onClick={onModels}
                className="block w-full text-left cursor-pointer rounded-lg border border-[var(--border)] p-2.5 hover:border-[var(--accent)]">
                <span className="flex gap-2 text-[11px] text-[var(--fg-muted)]">
                  <span className="truncate">{connection?.name || t.modelLabel}</span>
                  {follows && <span className="ml-auto shrink-0">{{ zh: "跟随全局", en: "Global", ja: "既定" }[appearance.locale]}</span>}
                </span>
                <span className="flex items-center justify-between gap-2 mt-1">
                  <span className="truncate">{connection ? character.model : "＋ " + t.modelLabel}</span><span>›</span>
                </span>
              </button>
              <div className="pt-2 border-t border-[var(--border)] space-y-1.5">
                <button
                  type="button"
                  onClick={() => onChangeSections({ instructionsOpen: !instructionsOpen })}
                  className="w-full flex items-center justify-between text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
                >
                  <span>{t.globalInstructions}</span>
                  <div className="flex items-center gap-1.5">
                    <span className="text-[10px] font-mono opacity-75">
                      {t.charCount(instructions.trim().length)}
                    </span>
                    <ChevronIcon open={instructionsOpen} />
                  </div>
                </button>
                {instructionsOpen && (
                  <textarea
                    rows={5}
                    value={instructions}
                    onChange={(e) => setInstructions(e.target.value)}
                    placeholder={t.globalInstructionsPlaceholder}
                    className="w-full px-2 py-1.5 text-xs rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] resize-y focus:outline-none focus:border-[var(--accent)]"
                  />
                )}
              </div>
            </div>
          ) : (
            <div className="text-xs text-[var(--fg-muted)]">{t.selectCharacterFirst}</div>
          )}
          {character && (
            <>
              <button
                type="submit"
                disabled={saving}
                className="w-full py-1.5 text-xs font-medium rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)] hover:border-[var(--accent)] disabled:opacity-50 cursor-pointer"
              >
                {saving ? t.saving : t.saveCharacter}
              </button>
            </>
          )}
        </form>
        {character && (
          <details className="border-t border-[var(--border)] pt-3">
            <summary className="cursor-pointer text-[var(--fg-muted)]">{t.maintenance}</summary>
            <div className="mt-3 space-y-3">
              <div className="grid grid-cols-3 gap-1.5">
                <button
                  type="button"
                  onClick={() => void onTriggerCompact()}
                  className="py-1 text-[11px] rounded border border-[var(--border)] bg-[var(--surface)] hover:border-[var(--accent)] cursor-pointer"
                >
                  {t.compactAction}
                </button>
                <button
                  type="button"
                  disabled={dreaming}
                  onClick={() => void onTriggerDream()}
                  className="py-1 text-[11px] rounded border border-[var(--border)] bg-[var(--surface)] hover:border-[var(--accent)] disabled:opacity-60 disabled:cursor-not-allowed cursor-pointer flex items-center justify-center gap-1.5"
                >
                  {dreaming && (
                    <span className="inline-block w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
                  )}
                  <span>
                    {dreaming
                      ? { zh: "整理记忆中…", en: "Dreaming…", ja: "記憶を整理中…" }[appearance.locale]
                      : t.dreamAction}
                  </span>
                </button>
                <button
                  type="button"
                  onClick={onOpenDreams}
                  className="py-1 text-[11px] rounded border border-[var(--border)] bg-[var(--surface)] hover:border-[var(--accent)] cursor-pointer"
                >
                  {{ zh: "最近做梦", en: "Recent dreams", ja: "最近の夢" }[appearance.locale]}
                </button>
              </div>
              {dreamFeedback && (
                <p
                  role="status"
                  className={`text-[11px] leading-snug break-words ${
                    dreamFeedback.tone === "error"
                      ? "text-[var(--danger)]"
                      : dreamFeedback.tone === "ok"
                        ? "text-[var(--accent)]"
                        : "text-[var(--fg-muted)]"
                  }`}
                >
                  {dreamFeedback.text}
                </p>
              )}
              <button
                type="button"
                disabled={saving}
                onClick={() => void onDeleteCharacter(character.character_id)}
                className="w-full py-1.5 text-xs rounded border border-[var(--border)] text-red-500 hover:border-red-500 disabled:opacity-50 cursor-pointer"
              >
                {appearance.locale === "zh"
                  ? "移除角色"
                  : appearance.locale === "ja"
                    ? "キャラクターを削除"
                    : "Delete character"}
              </button>
            </div>
          </details>
        )}
      </div>
    </aside>
  );
}

function WakeWebhooks({ client, id, locale }: {
  client: AnimusClient;
  id: string;
  locale: Props["appearance"]["locale"];
}) {
  const [hooks, setHooks] = useState<Awaited<ReturnType<AnimusClient["wakeWebhooks"]>>>();
  const [failed, setFailed] = useState(false);
  const labels = {
    zh: ["查看 Webhook 凭证", "隐藏凭证", "没有 Webhook 规则", "无法读取凭证"],
    ja: ["Webhook 認証情報を表示", "非表示", "ルールがありません", "読み込めませんでした"],
    en: ["Show webhook credentials", "Hide credentials", "No webhook rules", "Could not load credentials"],
  }[locale];

  async function toggle() {
    if (hooks) return setHooks(undefined);
    setFailed(false);
    try {
      setHooks(await client.wakeWebhooks(id));
    } catch {
      setFailed(true);
    }
  }

  return (
    <section className="space-y-2">
      <button type="button" className="text-[var(--accent)]" onClick={toggle} aria-expanded={!!hooks}>
        {hooks ? labels[1] : labels[0]}
      </button>
      {failed && <p role="alert">{labels[3]}</p>}
      {hooks?.length === 0 && <p>{labels[2]}</p>}
      {hooks?.map(hook => (
        <div key={hook.path} className="space-y-1">
          <strong>{hook.name}</strong>
          <code className="block break-all select-all">{hook.path}</code>
          <code className="block break-all select-all">Bearer {hook.token}</code>
        </div>
      ))}
    </section>
  );
}
