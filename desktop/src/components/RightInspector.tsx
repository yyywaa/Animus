import React, { useState } from "react";
import type { AnimusShellProps, UiPluginContext, UiPluginDefinition } from "../plugins/types";
import { PluginSlot } from "../plugins/PluginSlot";
import { ChevronIcon } from "./Icons";

type Props = Pick<
  AnimusShellProps,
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
  | "search"
> & {
  activePlugin: UiPluginDefinition | null;
  pluginCtx: UiPluginContext;
  assignments: React.ReactNode;
};

export function RightInspector({
  t,
  appearance,
  selectedChar: character,
  sections: { instructionsOpen },
  onChangeSections,
  onSaveCharacter,
  onDeleteCharacter,
  memoryStudio,
  skillStudio,
  search,
  assignments,
  onTriggerCompact,
  onTriggerDream,
  activePlugin,
  pluginCtx,
}: Props) {
  const [displayName, setDisplayName] = useState(character?.display_name ?? "");
  const [model, setModel] = useState(character?.model ?? "");
  const [instructions, setInstructions] = useState(character?.base_instructions ?? "");
  const [maxSteps, setMaxSteps] = useState(String(character?.max_steps ?? 12));
  const [maxExps, setMaxExps] = useState(String(character?.max_recent_experiences ?? 20));
  const [reasoningEffort, setReasoningEffort] = useState(character?.reasoning_effort ?? "");
  const [saving, setSaving] = useState(false);
  const [savedHint, setSavedHint] = useState<string | null>(null);

  async function saveCharacter(e: React.FormEvent) {
    e.preventDefault();
    setSaving(true);
    try {
      if (character) {
        await onSaveCharacter({
          display_name: displayName.trim() || character.display_name,
          model: model.trim() || character.model,
          base_instructions: instructions,
          max_steps: Math.max(1, Number(maxSteps) || 12),
          max_recent_experiences: Math.max(1, Number(maxExps) || 20),
          reasoning_effort: reasoningEffort,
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
        <PluginSlot plugin={activePlugin} slot="inspector.extra" ctx={pluginCtx} />
        <form onSubmit={saveCharacter} className="space-y-3">
          {/* Character basics */}
          {character ? (
            <div className="space-y-2">
              <div className="grid grid-cols-2 gap-2">
                <label className="space-y-1">
                  <span className="text-[11px] text-[var(--fg-muted)]">{t.characterNameLabel}</span>
                  <input
                    value={displayName}
                    onChange={(e) => setDisplayName(e.target.value)}
                    className="w-full px-2 py-1 text-xs rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
                  />
                </label>
                <label className="space-y-1">
                  <span className="text-[11px] text-[var(--fg-muted)]">{t.modelLabel}</span>
                  <input
                    value={model}
                    onChange={(e) => setModel(e.target.value)}
                    className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
                  />
                </label>
              </div>
              <label className="block space-y-1">
                <span className="text-[11px] text-[var(--fg-muted)]">
                  {appearance.locale === "zh"
                    ? "思考强度"
                    : appearance.locale === "ja"
                      ? "思考強度"
                      : "Reasoning effort"}
                </span>
                <select
                  value={reasoningEffort}
                  onChange={(e) => setReasoningEffort(e.target.value)}
                  className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
                >
                  <option value="">
                    {appearance.locale === "zh"
                      ? "默认（模型决定）"
                      : appearance.locale === "ja"
                        ? "デフォルト"
                        : "Default"}
                  </option>
                  <option value="low">low</option>
                  <option value="medium">medium</option>
                  <option value="high">high</option>
                  <option value="xhigh">xhigh</option>
                  <option value="max">max</option>
                </select>
              </label>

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
              <details>
                <summary className="cursor-pointer text-[var(--fg-muted)]">{t.limits}</summary>
                <div className="grid grid-cols-2 gap-2">
                  <label className="space-y-1">
                    <span className="text-[11px] text-[var(--fg-muted)]">{t.maxStepsLabel}</span>
                    <input
                      type="number"
                      min={1}
                      value={maxSteps}
                      onChange={(e) => setMaxSteps(e.target.value)}
                      className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)]"
                    />
                  </label>
                  <label className="space-y-1">
                    <span className="text-[11px] text-[var(--fg-muted)]">{t.maxExpsLabel}</span>
                    <input
                      type="number"
                      min={1}
                      value={maxExps}
                      onChange={(e) => setMaxExps(e.target.value)}
                      className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)]"
                    />
                  </label>
                </div>
              </details>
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
              <div className="grid grid-cols-2 gap-1.5">
                <button
                  type="button"
                  onClick={() => void onTriggerCompact()}
                  className="py-1 text-[11px] rounded border border-[var(--border)] bg-[var(--surface)] hover:border-[var(--accent)] cursor-pointer"
                >
                  {t.compactAction}
                </button>
                <button
                  type="button"
                  onClick={() => void onTriggerDream()}
                  className="py-1 text-[11px] rounded border border-[var(--border)] bg-[var(--surface)] hover:border-[var(--accent)] cursor-pointer"
                >
                  {t.dreamAction}
                </button>
              </div>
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
