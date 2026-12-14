import React, { useEffect, useRef, useState } from "react";
import type { Locale } from "../../i18n";
import { saveAndApplyAppearance } from "../../theme";
import type { AnimusShellProps } from "../types";
import { MarkdownContent } from "../../components/MarkdownContent";

type CaffeineMode = "light" | "dark" | "mono";

function basename(filePath: string): string {
  const parts = filePath.split(/[/\\]/).filter(Boolean);
  return parts[parts.length - 1] || filePath;
}

/**
 * Caffeine Ink built-in UI component pack:
 * Keeps Animus's three-pane product layout intact (Left Characters + Identity/Network,
 * Center Chat + Auto-growing Composer, Right Collapsible Config + Activity Space),
 * while rewriting every component in Caffeine Ink's own typographic box style
 * (no SVG frame chrome, no default accent palette).
 */
export const CaffeineRoomShell: React.FC<AnimusShellProps> = ({
  t,
  appearance,
  onChangeAppearance,
  sections,
  usagePanel,
  onChangeSections,
  nodeOnline,
  nodeConfig,
  identity,
  peers,
  syncStatus,
  boards,
  characters,
  selectedChar,
  memory,
  chatItems,
  isStreaming,
  errorBanner,
  onDismissError,
  inbox,
  onSelectCharacter,
  onCreateCharacter,
  onSend,
  onStop,
  search,
  onRevoke,
  attachedFiles,
  onPickFiles,
  onAddAttachedFiles,
  capture,
  onRemoveAttachedFile,
  onSaveCharacter,
  onDeleteCharacter,
  onSaveConfig,
  memoryStudio,
  skillStudio,
  onTriggerCompact,
  onTriggerDream,
  onOpenActivitySpace,
  taskCenter,
  onOpenBackup,
  onOpenPlugins,
  healthPanel,
  uiPlugins,
  onImportUiPlugin,
  onRemoveUiPlugin,
}) => {
  const [caffeineTheme, setCaffeineTheme] = useState<CaffeineMode>(() =>
    appearance.theme === "dark" ? "dark" : "light",
  );
  const { rightOpen, instructionsOpen, providerOpen, advancedOpen } = sections;
  const [creating, setCreating] = useState(false);
  const [newName, setNewName] = useState("");
  const [copied, setCopied] = useState(false);

  // Composer state
  const [draft, setDraft] = useState("");
  const [expandedInput, setExpandedInput] = useState(false);
  const [dragActive, setDragActive] = useState(false);
  const [openReasoning, setOpenReasoning] = useState<Record<string, boolean>>({});
  const bottomRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  // Right inspector form state
  const [displayName, setDisplayName] = useState("");
  const [model, setModel] = useState("");
  const [instructions, setInstructions] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [maxSteps, setMaxSteps] = useState("12");
  const [maxExps, setMaxExps] = useState("20");
  const [sandboxMem, setSandboxMem] = useState("32");
  const [sandboxTimeout, setSandboxTimeout] = useState("60000");
  const [bashWait, setBashWait] = useState("15000");
  const [saving, setSaving] = useState(false);
  const [savedHint, setSavedHint] = useState(false);

  const lastChatItem = chatItems[chatItems.length - 1];
  const scrollSignal = `${chatItems.length}:${lastChatItem?.text.length ?? 0}:${lastChatItem?.toolLog?.length ?? 0}:${isStreaming}`;

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ behavior: "auto" });
  }, [scrollSignal]);

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    if (expandedInput) {
      el.style.height = "240px";
      return;
    }
    el.style.height = "auto";
    el.style.height = `${Math.min(Math.max(el.scrollHeight, 52), 220)}px`;
  }, [draft, expandedInput]);

  useEffect(() => {
    if (!selectedChar) return;
    setDisplayName(selectedChar.display_name);
    setModel(selectedChar.model);
    setInstructions(selectedChar.base_instructions);
    setMaxSteps(String(selectedChar.max_steps ?? 12));
    setMaxExps(String(selectedChar.max_recent_experiences ?? 20));
  }, [selectedChar]);

  useEffect(() => {
    if (!nodeConfig) return;
    setBaseUrl(nodeConfig.llm.base_url);
    setApiKey("");
    setSandboxMem(String(nodeConfig.sandbox.memory_limit_mb));
    setSandboxTimeout(String(nodeConfig.sandbox.default_timeout_ms));
    setBashWait(String(nodeConfig.bash.default_wait_ms));
  }, [nodeConfig]);

  const p =
    caffeineTheme === "dark"
      ? {
          bg: "#242931",
          surface: "#2e3640",
          muted: "#39424e",
          active: "#444f5d",
          border: "#555c68",
          text: "#e9f0f5",
          comment: "#888e9d",
          btnBg: "#2e3640",
          green: "#a7d3a6",
          red: "#d67a85",
          warn: "#f9e1bd",
          userNom: "#a7c6ec",
          charNom: "#9d9de8",
        }
      : caffeineTheme === "mono"
        ? {
            bg: "#ffffff",
            surface: "#ffffff",
            muted: "#f2f2f2",
            active: "#e5e5e5",
            border: "#777777",
            text: "#000000",
            comment: "#666666",
            btnBg: "#ffffff",
            green: "#000000",
            red: "#000000",
            warn: "#000000",
            userNom: "#000000",
            charNom: "#000000",
          }
        : {
            bg: "#d8e3ed",
            surface: "#e9eff5",
            muted: "#dbe4ed",
            active: "#ced9e3",
            border: "#a2adb9",
            text: "#444f5d",
            comment: "#69727d",
            btnBg: "#f4f7f9",
            green: "#347b68",
            red: "#c05858",
            warn: "#b87924",
            userNom: "#5d8dc7",
            charNom: "#7474de",
          };

  // Sync Caffeine's own palette & inkscreen font onto :root so modals
  // (ActivitySpaceModal, BackupModal) and scrollbars match seamlessly without leaking the default accent.
  useEffect(() => {
    const root = document.documentElement;
    const vars: Record<string, string> = {
      "--bg": p.bg,
      "--surface": p.surface,
      "--surface-muted": p.muted,
      "--border": p.border,
      "--border-strong": p.border,
      "--fg": p.text,
      "--fg-muted": p.comment,
      "--accent": p.userNom,
      "--accent-soft": p.active,
      "--accent-border": p.border,
      "--danger": p.red,
      "--warning": p.warn,
    };
    for (const [k, v] of Object.entries(vars)) {
      root.style.setProperty(k, v);
    }
    const prevFont = document.body.style.fontFamily;
    document.body.style.fontFamily =
      '"inkscreen", "Inksans CJK SC W4", "Inksans CJK JP W4", sans-serif';

    return () => {
      for (const k of Object.keys(vars)) {
        root.style.removeProperty(k);
      }
      document.body.style.fontFamily = prevFont;
      saveAndApplyAppearance(appearance);
    };
  }, [caffeineTheme, appearance, p]);

  const shortHash = identity?.endpoint_id
    ? `${identity.endpoint_id.slice(0, 8)}..${identity.endpoint_id.slice(-6)}`
    : identity?.device_id || "local";

  const pendingExpCount = syncStatus?.pending_experiences.length ?? 0;

  const boxStyle: React.CSSProperties = {
    backgroundColor: p.surface,
    border: `1px solid ${p.border}`,
    borderRadius: "3px",
  };

  const inputStyle: React.CSSProperties = {
    backgroundColor: p.bg,
    border: `1px solid ${p.border}`,
    borderRadius: "2px",
    color: p.text,
  };

  const btnStyle: React.CSSProperties = {
    backgroundColor: p.btnBg,
    border: `1px solid ${p.border}`,
    borderRadius: "2px",
    color: p.text,
  };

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

  function submitSend(e?: React.FormEvent) {
    e?.preventDefault();
    const trimmed = draft.trim();
    if (!trimmed && attachedFiles.length === 0) return;
    onSend(trimmed);
    setDraft("");
  }

  function handleDragOver(e: React.DragEvent) {
    if (e.dataTransfer.types.includes("Files")) {
      e.preventDefault();
      e.dataTransfer.dropEffect = "copy";
      if (!dragActive) setDragActive(true);
    }
  }

  function handleDragLeave(e: React.DragEvent) {
    if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
      setDragActive(false);
    }
  }

  function handleDrop(e: React.DragEvent) {
    e.preventDefault();
    setDragActive(false);
    const files = Array.from(e.dataTransfer.files || []);
    if (files.length === 0) return;
    const paths = files
      .map((f) => window.animusDesktop?.getPathForFile?.(f) || f.name)
      .filter(Boolean);
    onAddAttachedFiles(paths);
  }

  async function saveAll(e: React.FormEvent) {
    e.preventDefault();
    setSaving(true);
    try {
      if (selectedChar) {
        await onSaveCharacter({
          display_name: displayName.trim() || selectedChar.display_name,
          model: model.trim() || selectedChar.model,
          base_instructions: instructions,
          max_steps: Math.max(1, Number(maxSteps) || 12),
          max_recent_experiences: Math.max(1, Number(maxExps) || 20),
        });
      }
      await onSaveConfig({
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
      });
      setApiKey("");
      setSavedHint(true);
      setTimeout(() => setSavedHint(false), 1400);
    } finally {
      setSaving(false);
    }
  }

  function copyHash() {
    const raw = identity?.endpoint_id || identity?.device_id;
    if (!raw) return;
    void navigator.clipboard?.writeText(raw);
    setCopied(true);
    setTimeout(() => setCopied(false), 1200);
  }

  return (
    <div
      className="h-full w-full flex gap-[6px] p-[6px] overflow-hidden select-none"
      style={{
        backgroundColor: p.bg,
        color: p.text,
        fontFamily: '"inkscreen", "Inksans CJK SC W4", "Inksans CJK JP W4", sans-serif',
        fontSize: "14px",
      }}
    >
      {/* ==================== LEFT PANE: Characters + Account & Network ==================== */}
      <aside className="w-[216px] shrink-0 h-full flex flex-col gap-[6px]">
        {/* Top bar */}
        <div
          className="h-9 px-2.5 flex items-center justify-between drag-region shrink-0"
          style={boxStyle}
        >
          <span
            className={`${
              window.animusDesktop?.platform === "darwin" ? "pl-[68px]" : ""
            } text-[13px] font-bold`}
          >
            animus
          </span>
          <button
            type="button"
            onClick={() => setCreating((v) => !v)}
            title={t.newCharacterTitle}
            className="no-drag px-1.5 py-0 text-[12px] cursor-pointer"
            style={btnStyle}
          >
            +
          </button>
        </div>

        {/* Character list box */}
        <div className="flex-1 min-h-0 flex flex-col overflow-hidden" style={boxStyle}>
          {creating && (
            <form
              onSubmit={submitCreate}
              className="p-2 flex gap-1"
              style={{ borderBottom: `1px solid ${p.border}`, backgroundColor: p.muted }}
            >
              <input
                autoFocus
                value={newName}
                onChange={(e) => setNewName(e.target.value)}
                placeholder={t.characterNamePlaceholder}
                className="flex-1 min-w-0 px-1.5 py-0.5 text-[12px]"
                style={inputStyle}
              />
              <button
                type="submit"
                className="px-2 py-0.5 text-[12px] cursor-pointer"
                style={btnStyle}
              >
                {t.createShort}
              </button>
            </form>
          )}

          <div className="flex-1 overflow-y-auto p-1.5 space-y-1">
            <div className="px-1.5 py-0.5 text-[12px]" style={{ color: p.comment }}>
              * {t.charactersHeading}
            </div>
            {inbox}
            {characters.length === 0 ? (
              <div className="px-1.5 py-2 text-[12px]" style={{ color: p.comment }}>
                {t.noCharactersHint}
              </div>
            ) : (
              characters.map((ch) => {
                const active = ch.character_id === selectedChar?.character_id;
                return (
                  <button
                    key={ch.character_id}
                    type="button"
                    onClick={() => onSelectCharacter(ch.character_id)}
                    className="w-full text-left px-2 py-1 cursor-pointer block"
                    style={{
                      backgroundColor: active ? p.active : "transparent",
                      border: `1px solid ${active ? p.border : "transparent"}`,
                      borderRadius: "2px",
                      color: p.text,
                    }}
                  >
                    <div className="truncate text-[13px]">
                      {active ? "> " : "  "}
                      {ch.display_name}
                    </div>
                    <div className="truncate text-[11px] pl-3" style={{ color: p.comment }}>
                      {ch.model}
                    </div>
                  </button>
                );
              })
            )}
          </div>
        </div>

        {boards}

        {/* Bottom: Account hash + Network & Sync */}
        <div className="p-2 space-y-1.5 shrink-0" style={boxStyle}>
          <div
            className="px-2 py-1 flex items-center justify-between gap-1"
            style={{ backgroundColor: p.muted, border: `1px solid ${p.border}`, borderRadius: "2px" }}
          >
            <div className="min-w-0">
              <div className="text-[11px]" style={{ color: p.comment }}>
                {identity?.device_id || t.localNode}
              </div>
              <div className="text-[12px] truncate" title={identity?.endpoint_id ?? ""}>
                {shortHash}
              </div>
            </div>
            <button
              type="button"
              onClick={copyHash}
              className="text-[11px] px-1.5 py-0.5 cursor-pointer shrink-0"
              style={btnStyle}
            >
              {copied ? "ok" : "cp"}
            </button>
          </div>

          {taskCenter}

          <button
            type="button"
            onClick={onOpenPlugins}
            className="w-full px-2 py-1 flex items-center justify-between text-[12px] cursor-pointer"
            style={btnStyle}
          >
            <span>Plugins</span>
            <span className="text-[10px] opacity-70">global / nodes</span>
          </button>

          {healthPanel}
          <button
            type="button"
            onClick={onOpenBackup}
            className="w-full px-2 py-1 flex items-center justify-between text-[12px] cursor-pointer"
            style={btnStyle}
          >
            <span
              style={{
                color: !nodeOnline
                  ? p.red
                  : syncStatus?.is_metered_network
                    ? p.warn
                    : p.green,
              }}
            >
              {!nodeOnline
                ? t.nodeOffline
                : syncStatus?.is_metered_network
                  ? t.meteredNetwork
                  : identity?.enabled
                    ? t.p2pOnline
                    : t.localOnline}
            </span>
            <span style={{ color: p.comment }}>
              {pendingExpCount > 0 ? t.pendingCount(pendingExpCount) : t.syncLabel}
            </span>
          </button>
        </div>
      </aside>

      {/* ==================== CENTER PANE: Plain-text Chat Stream + Composer ==================== */}
      <main
        onDragOver={handleDragOver}
        onDragLeave={handleDragLeave}
        onDrop={handleDrop}
        className="relative flex-1 min-w-0 h-full flex flex-col gap-[6px]"
      >
        {dragActive && (
          <div
            className="pointer-events-none absolute inset-2 z-20 flex items-center justify-center"
            style={{
              backgroundColor: `${p.surface}dd`,
              border: `1px dashed ${p.text}`,
              borderRadius: "3px",
            }}
          >
            <div className="px-3 py-1.5 text-[13px]" style={boxStyle}>
              * {t.dropFilesHint}
            </div>
          </div>
        )}
        {/* Header */}
        <header
          className="h-9 px-3 flex items-center justify-between drag-region shrink-0"
          style={boxStyle}
        >
          <div className="flex items-center gap-2 min-w-0">
            <span className="font-bold truncate">
              #{selectedChar?.display_name || t.noCharacterSelected}
            </span>
            {selectedChar?.model && (
              <span className="text-[12px]" style={{ color: p.comment }}>
                [{selectedChar.model}]
              </span>
            )}
          </div>
          <div className="no-drag flex items-center gap-2 text-[12px]">
            <button
              type="button"
              onClick={() =>
                setCaffeineTheme((m) => (m === "light" ? "dark" : m === "dark" ? "mono" : "light"))
              }
              className="px-1.5 py-0.5 cursor-pointer"
              style={btnStyle}
            >
              theme:{caffeineTheme}
            </button>
            {search}
            <button
              type="button"
              onClick={() => onChangeSections({ rightOpen: !rightOpen })}
              className="px-1.5 py-0.5 cursor-pointer"
              style={btnStyle}
            >
              {rightOpen ? "[»]" : "[«]"}
            </button>
          </div>
        </header>

        {/* Error banner */}
        {errorBanner && (
          <div
            className="px-3 py-1.5 text-[12px] flex items-start justify-between gap-2 shrink-0 select-text"
            style={{
              backgroundColor: p.surface,
              border: `1px solid ${p.red}`,
              borderRadius: "3px",
              color: p.red,
            }}
          >
            <span className="break-all whitespace-pre-wrap">{errorBanner}</span>
            <button
              type="button"
              onClick={onDismissError}
              className="px-1.5 py-0 cursor-pointer shrink-0"
              style={btnStyle}
            >
              {t.dismiss}
            </button>
          </div>
        )}

        {/* Chat log box (plain typographic lines, no SVG bubbles) */}
        <div
          className="flex-1 min-h-0 overflow-y-auto px-4 py-3 space-y-2 select-text"
          style={boxStyle}
        >
          {chatItems.length === 0 && (
            <div className="py-10 text-center text-[13px]" style={{ color: p.comment }}>
              * {t.emptyChatHint}
            </div>
          )}

          {chatItems.map((item) => {
            if (item.revoked) {
              return (
                <div key={item.id} className="text-[12px]" style={{ color: p.comment }}>
                  * {t.revokedMarker}
                </div>
              );
            }

            const isUser = item.role === "user";
            const nom = isUser
              ? "user"
              : item.role === "system"
                ? "sys"
                : selectedChar?.display_name || "animus";
            const nomColor = isUser
              ? p.userNom
              : item.role === "system"
                ? p.comment
                : p.charNom;
            const reasoningOpen = Boolean(openReasoning[item.id]);

            return (
              <div
                key={item.id}
                className="group py-0.5 whitespace-pre-wrap break-words leading-[1.6]"
              >
                {item.reasoning && (
                  <div className="mb-1 text-[12px]" style={{ color: p.comment }}>
                    <button
                      type="button"
                      onClick={() =>
                        setOpenReasoning((prev) => ({ ...prev, [item.id]: !prev[item.id] }))
                      }
                      className="underline cursor-pointer bg-transparent border-0 p-0"
                      style={{ color: p.comment }}
                    >
                      [{reasoningOpen ? "-" : "+"} {t.reasoningSummary}]
                    </button>
                    {reasoningOpen && <div className="mt-1 pl-3">{item.reasoning}</div>}
                  </div>
                )}

                {item.toolLog && item.toolLog.length > 0 && (
                  <div className="mb-1 text-[12px]" style={{ color: p.comment }}>
                    {item.toolLog.map((line, i) => (
                      <div key={i}>· {line}</div>
                    ))}
                  </div>
                )}

                <div>
                  <span style={{ color: nomColor, fontWeight: "bold" }}>{nom}</span>
                  <span style={{ color: p.comment }}>: </span>
                  {item.text ? (
                    isUser ? (
                      <span>{item.text}</span>
                    ) : (
                      <MarkdownContent content={item.text} className="mt-0.5" />
                    )
                  ) : (
                    <span>{item.streaming ? "..." : ""}</span>
                  )}
                  {!item.streaming && item.eventIds.length > 0 && (
                    <button
                      type="button"
                      onClick={() => onRevoke(item.eventIds)}
                      className="ml-2 text-[11px] opacity-0 group-hover:opacity-100 underline cursor-pointer bg-transparent border-0 p-0"
                      style={{ color: p.comment }}
                    >
                      [{t.revokeAction}]
                    </button>
                  )}
                </div>
              </div>
            );
          })}
          <div ref={bottomRef} />
        </div>

        {/* Auto-growing Composer */}
        <form onSubmit={submitSend} className="p-2 space-y-1.5 shrink-0" style={boxStyle}>
          {capture}
          {attachedFiles.length > 0 && (
            <div className="flex flex-wrap gap-1.5 text-[12px]">
              {attachedFiles.map((filePath) => (
                <span
                  key={filePath}
                  title={filePath}
                  className="inline-flex items-center gap-1.5 px-1.5 py-0.5 max-w-full"
                  style={{
                    backgroundColor: p.muted,
                    border: `1px solid ${p.border}`,
                    borderRadius: "2px",
                  }}
                >
                  <span className="truncate max-w-[240px]">@{basename(filePath)}</span>
                  <button
                    type="button"
                    onClick={() => onRemoveAttachedFile(filePath)}
                    title={t.removeAttachmentTooltip}
                    className="bg-transparent border-0 p-0 cursor-pointer shrink-0"
                    style={{ color: p.comment }}
                  >
                    [x]
                  </button>
                </span>
              ))}
            </div>
          )}

          <div className="flex items-end gap-[6px]">
            <textarea
              ref={textareaRef}
              rows={2}
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  submitSend();
                }
              }}
              placeholder={t.composerPlaceholder}
              className="flex-1 min-h-[52px] max-h-[260px] resize-y px-2.5 py-1.5 select-text"
              style={inputStyle}
            />
            <div className="flex flex-col gap-1 shrink-0">
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={() => void onPickFiles()}
                  title={t.attachFileTooltip}
                  className="px-1.5 py-0.5 text-[11px] cursor-pointer"
                  style={btnStyle}
                >
                  +{t.attachFileAction}
                </button>
                <button
                  type="button"
                  onClick={() => setExpandedInput((v) => !v)}
                  className="px-2 py-0.5 text-[11px] cursor-pointer"
                  style={btnStyle}
                >
                  {expandedInput ? t.collapseInput : t.expandInput}
                </button>
              </div>
              <div className="flex items-center gap-1">
                {isStreaming && (
                  <button
                    type="button"
                    onClick={onStop}
                    className="px-2.5 py-1.5 text-[13px] cursor-pointer"
                    style={{ ...btnStyle, borderColor: p.red, color: p.red }}
                  >
                    {t.stopAction}
                  </button>
                )}
                <button
                  type="submit"
                  disabled={!draft.trim() && attachedFiles.length === 0}
                  className="px-3 py-1.5 text-[13px] cursor-pointer disabled:opacity-45"
                  style={{ ...btnStyle, backgroundColor: p.active }}
                >
                  {t.sendAction}
                </button>
              </div>
            </div>
          </div>
        </form>
      </main>

      {/* ==================== RIGHT PANE: Collapsible Config + Activity Space ==================== */}
      {rightOpen && (
        <aside className="w-[276px] shrink-0 h-full flex flex-col gap-[6px]">
          <div
            className="h-9 px-3 flex items-center justify-between drag-region shrink-0"
            style={boxStyle}
          >
            <span className="text-[12px]" style={{ color: p.comment }}>
              {t.inspectorHeader}
            </span>
            {savedHint && (
              <span className="text-[12px]" style={{ color: p.green }}>
                {t.savedHint}
              </span>
            )}
          </div>

          <form
            onSubmit={saveAll}
            className="flex-1 min-h-0 overflow-y-auto p-2.5 space-y-2.5 text-[12px]"
            style={boxStyle}
          >
            {selectedChar ? (
              <>
                <div className="grid grid-cols-2 gap-2">
                  <label className="space-y-0.5">
                    <span style={{ color: p.comment }}>{t.characterNameLabel}</span>
                    <input
                      value={displayName}
                      onChange={(e) => setDisplayName(e.target.value)}
                      className="w-full px-1.5 py-1 select-text"
                      style={inputStyle}
                    />
                  </label>
                  <label className="space-y-0.5">
                    <span style={{ color: p.comment }}>{t.modelLabel}</span>
                    <input
                      value={model}
                      onChange={(e) => setModel(e.target.value)}
                      className="w-full px-1.5 py-1 select-text"
                      style={inputStyle}
                    />
                  </label>
                </div>

                {/* Collapsible Global Instructions */}
                <div className="pt-2 space-y-1.5" style={{ borderTop: `1px solid ${p.border}` }}>
                  <button
                    type="button"
                    onClick={() => onChangeSections({ instructionsOpen: !instructionsOpen })}
                    className="w-full flex items-center justify-between cursor-pointer bg-transparent border-0 p-0"
                    style={{ color: p.text }}
                  >
                    <span>
                      [{instructionsOpen ? "-" : "+"}] {t.globalInstructions}
                    </span>
                    <span style={{ color: p.comment }}>
                      {t.charCount(instructions.trim().length)}
                    </span>
                  </button>
                  {instructionsOpen && (
                    <textarea
                      rows={4}
                      value={instructions}
                      onChange={(e) => setInstructions(e.target.value)}
                      placeholder={t.globalInstructionsPlaceholder}
                      className="w-full px-1.5 py-1 resize-y select-text"
                      style={inputStyle}
                    />
                  )}
                </div>
              </>
            ) : (
              <div style={{ color: p.comment }}>{t.selectCharacterFirst}</div>
            )}

            {/* Collapsible Provider & API Key */}
            <div className="pt-2 space-y-1.5" style={{ borderTop: `1px solid ${p.border}` }}>
              <button
                type="button"
                onClick={() => onChangeSections({ providerOpen: !providerOpen })}
                className="w-full flex items-center justify-between cursor-pointer bg-transparent border-0 p-0"
                style={{ color: p.text }}
              >
                <span>
                  [{providerOpen ? "-" : "+"}] {t.providerSection}
                </span>
                <span style={{ color: nodeConfig?.llm.api_key_set ? p.green : p.red }}>
                  {nodeConfig?.llm.api_key_set ? t.configured : t.notSet}
                </span>
              </button>
              {usagePanel}
              {providerOpen && (
                <div className="space-y-1.5">
                  <label className="block space-y-0.5">
                    <span style={{ color: p.comment }}>{t.baseUrlLabel}</span>
                    <input
                      value={baseUrl}
                      onChange={(e) => setBaseUrl(e.target.value)}
                      className="w-full px-1.5 py-1 select-text"
                      style={inputStyle}
                    />
                  </label>
                  <label className="block space-y-0.5">
                    <span style={{ color: p.comment }}>{t.apiKeyLabel}</span>
                    <input
                      type="password"
                      value={apiKey}
                      onChange={(e) => setApiKey(e.target.value)}
                      placeholder={nodeConfig?.llm.api_key_set ? t.apiKeyKeepPlaceholder : "sk-..."}
                      className="w-full px-1.5 py-1 select-text"
                      style={inputStyle}
                    />
                  </label>
                </div>
              )}
            </div>

            {/* Collapsible Advanced & UI Plugins (NO default accent picker here!) */}
            <div className="pt-2 space-y-2" style={{ borderTop: `1px solid ${p.border}` }}>
              <button
                type="button"
                onClick={() => onChangeSections({ advancedOpen: !advancedOpen })}
                className="w-full flex items-center justify-between cursor-pointer bg-transparent border-0 p-0"
                style={{ color: p.text }}
              >
                <span>
                  [{advancedOpen ? "-" : "+"}] {t.advancedSection}
                </span>
              </button>

              {advancedOpen && (
                <div className="space-y-2">
                  <div className="grid grid-cols-2 gap-1.5">
                    <label className="space-y-0.5">
                      <span style={{ color: p.comment }}>{t.maxStepsLabel}</span>
                      <input
                        type="number"
                        min={1}
                        value={maxSteps}
                        onChange={(e) => setMaxSteps(e.target.value)}
                        className="w-full px-1.5 py-0.5"
                        style={inputStyle}
                      />
                    </label>
                    <label className="space-y-0.5">
                      <span style={{ color: p.comment }}>{t.maxExpsLabel}</span>
                      <input
                        type="number"
                        min={1}
                        value={maxExps}
                        onChange={(e) => setMaxExps(e.target.value)}
                        className="w-full px-1.5 py-0.5"
                        style={inputStyle}
                      />
                    </label>
                    <label className="space-y-0.5">
                      <span style={{ color: p.comment }}>{t.sandboxMemLabel}</span>
                      <input
                        type="number"
                        min={8}
                        value={sandboxMem}
                        onChange={(e) => setSandboxMem(e.target.value)}
                        className="w-full px-1.5 py-0.5"
                        style={inputStyle}
                      />
                    </label>
                    <label className="space-y-0.5">
                      <span style={{ color: p.comment }}>{t.bashWaitLabel}</span>
                      <input
                        type="number"
                        min={500}
                        value={bashWait}
                        onChange={(e) => setBashWait(e.target.value)}
                        className="w-full px-1.5 py-0.5"
                        style={inputStyle}
                      />
                    </label>
                  </div>

                  <label className="block space-y-0.5">
                    <span style={{ color: p.comment }}>{t.sandboxTimeoutLabel}</span>
                    <input
                      type="number"
                      min={1000}
                      value={sandboxTimeout}
                      onChange={(e) => setSandboxTimeout(e.target.value)}
                      className="w-full px-1.5 py-0.5"
                      style={inputStyle}
                    />
                  </label>

                  {selectedChar && (
                    <div
                      className="p-2 space-y-1.5"
                      style={{
                        backgroundColor: p.muted,
                        border: `1px solid ${p.border}`,
                        borderRadius: "2px",
                      }}
                    >
                      <div className="flex justify-between" style={{ color: p.comment }}>
                        <div className="flex items-center gap-2">
                          {memoryStudio ?? <span>{t.memoryLayersLabel}</span>}
                          {skillStudio}
                        </div>
                        <span>
                          r{memory?.soul.revision ?? 0}/r
                          {memory?.user_long_term.revision ?? 0}/r
                          {memory?.user_recent.revision ?? 0}
                        </span>
                      </div>
                      <div className="grid grid-cols-2 gap-1.5">
                        <button
                          type="button"
                          onClick={() => void onTriggerCompact()}
                          className="py-0.5 cursor-pointer"
                          style={btnStyle}
                        >
                          {t.compactAction}
                        </button>
                        <button
                          type="button"
                          onClick={() => void onTriggerDream()}
                          className="py-0.5 cursor-pointer"
                          style={btnStyle}
                        >
                          {t.dreamAction}
                        </button>
                      </div>
                    </div>
                  )}

                  {/* Language + Component Pack switcher */}
                  <div
                    className="p-2 space-y-2"
                    style={{
                      backgroundColor: p.muted,
                      border: `1px solid ${p.border}`,
                      borderRadius: "2px",
                    }}
                  >
                    <div className="flex items-center justify-between">
                      <span style={{ color: p.comment }}>{t.languageLabel}</span>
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
                            className="px-1.5 py-0 cursor-pointer text-[11px]"
                            style={{
                              ...btnStyle,
                              backgroundColor:
                                appearance.locale === loc ? p.active : p.btnBg,
                            }}
                          >
                            {label}
                          </button>
                        ))}
                      </div>
                    </div>

                    <div className="space-y-1 pt-1" style={{ borderTop: `1px solid ${p.border}` }}>
                      <div style={{ color: p.comment }}>{t.uiPluginsLabel}</div>
                      <button
                        type="button"
                        onClick={() =>
                          onChangeAppearance({ ...appearance, activePluginId: null })
                        }
                        className="w-full text-left px-2 py-0.5 cursor-pointer"
                        style={btnStyle}
                      >
                        {t.defaultSvgSkin}
                      </button>
                      {uiPlugins.map((pl) => (
                        <div key={pl.id} className="flex gap-1">
                          <button
                            type="button"
                            onClick={() =>
                              onChangeAppearance({ ...appearance, activePluginId: pl.id })
                            }
                            className="flex-1 text-left px-2 py-0.5 truncate cursor-pointer"
                            style={{
                              ...btnStyle,
                              backgroundColor:
                                appearance.activePluginId === pl.id ? p.active : p.btnBg,
                            }}
                          >
                            {appearance.activePluginId === pl.id ? "* " : ""}
                            {pl.name}
                          </button>
                          {!pl.builtin && (
                            <button
                              type="button"
                              onClick={() => void onRemoveUiPlugin(pl.id)}
                              className="px-1.5 py-0.5 cursor-pointer"
                              style={{ ...btnStyle, color: p.red }}
                            >
                              x
                            </button>
                          )}
                        </div>
                      ))}
                      <button
                        type="button"
                        onClick={() => void onImportUiPlugin()}
                        className="w-full py-0.5 cursor-pointer"
                        style={btnStyle}
                      >
                        {t.importUiPlugin}
                      </button>
                    </div>
                  </div>
                </div>
              )}
            </div>

            <button
              type="submit"
              disabled={saving}
              className="w-full py-1 cursor-pointer"
              style={{ ...btnStyle, backgroundColor: p.active }}
            >
              {saving ? t.saving : t.saveConfig}
            </button>

            {selectedChar && (
              <button
                type="button"
                disabled={saving}
                onClick={() => void onDeleteCharacter(selectedChar.character_id)}
                className="w-full py-1 cursor-pointer"
                style={{ ...btnStyle, color: p.red }}
              >
                {appearance.locale === "zh" ? "移除当前角色" : "Delete character"}
              </button>
            )}
          </form>

          {/* Bottom: "{Character}'s Activity Space" */}
          <button
            type="button"
            onClick={onOpenActivitySpace}
            className="w-full px-3 py-2 flex items-center justify-between cursor-pointer shrink-0"
            style={boxStyle}
          >
            <div className="text-left min-w-0">
              <div className="truncate font-bold text-[13px]">
                {selectedChar ? t.activitySpaceOf(selectedChar.display_name) : t.activitySpaceDefault}
              </div>
              <div className="text-[11px]" style={{ color: p.comment }}>
                {t.pairedDevicesCount(peers.length)}
              </div>
            </div>
            <span style={{ color: p.comment }}>[↗]</span>
          </button>
        </aside>
      )}
    </div>
  );
};
