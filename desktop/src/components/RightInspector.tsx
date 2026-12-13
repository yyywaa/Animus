import React, { useEffect, useState } from "react";
import type {
  CharacterConfig,
  CharacterMemorySnapshot,
  CharacterPatch,
  NodeConfigPatch,
  PublicNodeConfig,
} from "@animus/client";
import type { Locale, Messages } from "../i18n";
import { PluginSlot } from "../plugins/PluginSlot";
import type {
  InspectorSectionsState,
  UiPluginContext,
  UiPluginDefinition,
} from "../plugins/types";
import { ACCENT_PRESETS, type AppearanceSettings, type ThemeMode } from "../theme";
import { ChevronIcon, NodesIcon, TrashIcon } from "./Icons";

interface RightInspectorProps {
  t: Messages;
  character: CharacterConfig | null;
  nodeConfig: PublicNodeConfig | null;
  memory: CharacterMemorySnapshot | null;
  peerCount: number;
  appearance: AppearanceSettings;
  onChangeAppearance: (next: AppearanceSettings) => void;
  sections: InspectorSectionsState;
  usagePanel: React.ReactNode;
  onChangeSections: (patch: Partial<InspectorSectionsState>) => void;
  uiPlugins: UiPluginDefinition[];
  activePlugin: UiPluginDefinition | null;
  pluginCtx: UiPluginContext;
  onImportUiPlugin: () => Promise<void>;
  onRemoveUiPlugin: (id: string) => Promise<void>;
  onSaveCharacter: (patch: CharacterPatch) => Promise<void>;
  onDeleteCharacter: (id: string) => Promise<void>;
  onSaveConfig: (patch: NodeConfigPatch) => Promise<void>;
  memoryStudio: React.ReactNode;
  skillStudio: React.ReactNode;
  onTriggerCompact: () => Promise<void>;
  onTriggerDream: () => Promise<void>;
  onOpenActivitySpace: () => void;
}

export const RightInspector: React.FC<RightInspectorProps> = ({
  t,
  character,
  nodeConfig,
  memory,
  peerCount,
  appearance,
  onChangeAppearance,
  sections,
  usagePanel,
  onChangeSections,
  uiPlugins,
  activePlugin,
  pluginCtx,
  onImportUiPlugin,
  onRemoveUiPlugin,
  onSaveCharacter,
  onDeleteCharacter,
  onSaveConfig,
  memoryStudio,
  skillStudio,
  onTriggerCompact,
  onTriggerDream,
  onOpenActivitySpace,
}) => {
  const [displayName, setDisplayName] = useState("");
  const [model, setModel] = useState("");
  const [instructions, setInstructions] = useState("");
  const [maxSteps, setMaxSteps] = useState("12");
  const [maxExps, setMaxExps] = useState("20");
  const [reasoningEffort, setReasoningEffort] = useState("");

  const [baseUrl, setBaseUrl] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [sandboxMem, setSandboxMem] = useState("32");
  const [sandboxTimeout, setSandboxTimeout] = useState("60000");
  const [bashWait, setBashWait] = useState("15000");

  const { instructionsOpen, providerOpen, advancedOpen } = sections;
  const [saving, setSaving] = useState(false);
  const [savedHint, setSavedHint] = useState<string | null>(null);

  useEffect(() => {
    if (!character) return;
    setDisplayName(character.display_name);
    setModel(character.model);
    setInstructions(character.base_instructions);
    setMaxSteps(String(character.max_steps ?? 12));
    setMaxExps(String(character.max_recent_experiences ?? 20));
    setReasoningEffort(character.reasoning_effort ?? "");
  }, [character]);

  useEffect(() => {
    if (!nodeConfig) return;
    setBaseUrl(nodeConfig.llm.base_url);
    setApiKey("");
    setSandboxMem(String(nodeConfig.sandbox.memory_limit_mb));
    setSandboxTimeout(String(nodeConfig.sandbox.default_timeout_ms));
    setBashWait(String(nodeConfig.bash.default_wait_ms));
  }, [nodeConfig]);

  async function saveAll(e: React.FormEvent) {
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
      const cfgPatch: NodeConfigPatch = {
        llm: {
          base_url: baseUrl.trim() || undefined,
          ...(apiKey.trim() ? { api_key: apiKey.trim() } : {}),
        },
        sandbox: {
          memory_limit_mb: Math.max(8, Number(sandboxMem) || 32),
          default_timeout_ms: Math.max(1000, Number(sandboxTimeout) || 60000),
        },
        bash: {
          default_wait_ms: Math.max(500, Number(bashWait) || 15000),
        },
      };
      await onSaveConfig(cfgPatch);
      setApiKey("");
      setSavedHint(t.savedHint);
      setTimeout(() => setSavedHint(null), 1500);
    } finally {
      setSaving(false);
    }
  }

  return (
    <aside className="w-[276px] shrink-0 h-full flex flex-col border-l border-[var(--border)] bg-[var(--surface)]">
      <div className="h-10 px-3 border-b border-[var(--border)] flex items-center justify-between drag-region">
        <span className="text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
          {t.inspectorHeader}
        </span>
        {savedHint && (
          <span className="text-[11px] font-mono text-[var(--accent)]">{savedHint}</span>
        )}
      </div>

      <form onSubmit={saveAll} className="flex-1 overflow-y-auto p-3 space-y-3">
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
                {appearance.locale === "zh" ? "思考强度" : appearance.locale === "ja" ? "思考強度" : "Reasoning effort"}
              </span>
              <select
                value={reasoningEffort}
                onChange={(e) => setReasoningEffort(e.target.value)}
                className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
              >
                <option value="">{appearance.locale === "zh" ? "默认（模型决定）" : appearance.locale === "ja" ? "デフォルト" : "Default"}</option>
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

        {/* Collapsible Provider & API Key */}
        <div className="pt-2 border-t border-[var(--border)] space-y-2">
          <button
            type="button"
            onClick={() => onChangeSections({ providerOpen: !providerOpen })}
            className="w-full flex items-center justify-between text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
          >
            <span>{t.providerSection}</span>
            <div className="flex items-center gap-1.5">
              <span
                className={`text-[10px] font-mono ${
                  nodeConfig?.llm.api_key_set ? "text-[var(--accent)]" : "text-[var(--danger)]"
                }`}
              >
                {nodeConfig?.llm.api_key_set ? t.configured : t.notSet}
              </span>
              <ChevronIcon open={providerOpen} />
            </div>
          </button>

          {usagePanel}
          {providerOpen && (
            <div className="space-y-2 pt-0.5">
              <label className="block space-y-1">
                <span className="text-[11px] text-[var(--fg-muted)]">{t.baseUrlLabel}</span>
                <input
                  value={baseUrl}
                  onChange={(e) => setBaseUrl(e.target.value)}
                  placeholder="https://api.openai.com/v1"
                  className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
                />
              </label>
              <label className="block space-y-1">
                <span className="text-[11px] text-[var(--fg-muted)]">{t.apiKeyLabel}</span>
                <input
                  type="password"
                  value={apiKey}
                  onChange={(e) => setApiKey(e.target.value)}
                  placeholder={nodeConfig?.llm.api_key_set ? t.apiKeyKeepPlaceholder : "sk-..."}
                  className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
                />
              </label>
            </div>
          )}
        </div>

        {/* Collapsible Advanced Panel */}
        <div className="pt-2 border-t border-[var(--border)] space-y-2">
          <button
            type="button"
            onClick={() => onChangeSections({ advancedOpen: !advancedOpen })}
            className="w-full flex items-center justify-between text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
          >
            <span>{t.advancedSection}</span>
            <ChevronIcon open={advancedOpen} />
          </button>

          {advancedOpen && (
            <div className="space-y-2.5 pt-1">
              {/* Model & Sandbox limits */}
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

              {/* Memory status + Compact / Dream actions */}
              {character && (
                <div className="p-2 rounded border border-[var(--border)] bg-[var(--surface-muted)] space-y-1.5">
                  <div className="flex items-center justify-between text-[11px] font-mono text-[var(--fg-muted)]">
                    <div className="flex items-center gap-2">
                      {memoryStudio ?? <span>{t.memoryLayersLabel}</span>}
                      {skillStudio}
                    </div>
                    <span>
                      r{memory?.soul.revision ?? 0}/r{memory?.user_long_term.revision ?? 0}/r
                      {memory?.user_recent.revision ?? 0}
                    </span>
                  </div>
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
                </div>
              )}

              {/* Theme + Custom Accent + Language */}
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
                        {mode === "light"
                          ? t.themeLight
                          : mode === "dark"
                            ? t.themeDark
                            : t.themeAuto}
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
                      onClick={() =>
                        onChangeAppearance({ ...appearance, activePluginId: null })
                      }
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
                            onClick={() =>
                              onChangeAppearance({ ...appearance, activePluginId: p.id })
                            }
                            className={`flex-1 min-w-0 text-left px-2 py-1 text-[11px] rounded border cursor-pointer flex items-center justify-between gap-1 ${
                              active
                                ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
                                : "border-[var(--border)] bg-[var(--surface)] text-[var(--fg-muted)]"
                            }`}
                          >
                            <span className="truncate">{p.name}</span>
                            {p.builtin && (
                              <span className="text-[9px] font-mono opacity-75 shrink-0">
                                {t.builtinTag}
                              </span>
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

              <PluginSlot plugin={activePlugin} slot="inspector.extra" ctx={pluginCtx} />
            </div>
          )}
        </div>

        <button
          type="submit"
          disabled={saving}
          className="w-full py-1.5 text-xs font-medium rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)] hover:border-[var(--accent)] disabled:opacity-50 cursor-pointer"
        >
          {saving ? t.saving : t.saveConfig}
        </button>

        {character && (
          <button
            type="button"
            disabled={saving}
            onClick={() => void onDeleteCharacter(character.character_id)}
            className="w-full py-1.5 text-xs rounded border border-[var(--border)] text-red-500 hover:border-red-500 disabled:opacity-50 cursor-pointer"
          >
            {appearance.locale === "zh" ? "移除角色" : "Delete character"}
          </button>
        )}
      </form>

      {/* Bottom: "{Character}'s Activity Space" -> opens SVG Device Node Graph */}
      <div className="p-2.5 border-t border-[var(--border)]">
        <button
          type="button"
          onClick={onOpenActivitySpace}
          className="w-full px-3 py-2 rounded-md border border-[var(--border)] hover:border-[var(--accent)] bg-[var(--surface-muted)] flex items-center justify-between gap-2 cursor-pointer transition-colors group"
        >
          <div className="flex items-center gap-2 min-w-0">
            <span className="text-[var(--accent)] shrink-0">
              <NodesIcon />
            </span>
            <div className="text-left min-w-0">
              <div className="text-xs font-medium truncate text-[var(--fg)]">
                {character ? t.activitySpaceOf(character.display_name) : t.activitySpaceDefault}
              </div>
              <div className="text-[10px] font-mono text-[var(--fg-muted)]">
                {t.pairedDevicesCount(peerCount)}
              </div>
            </div>
          </div>
          <span className="text-xs font-mono text-[var(--fg-muted)] group-hover:text-[var(--accent)]">
            ↗
          </span>
        </button>
      </div>
    </aside>
  );
};
