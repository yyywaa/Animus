import React, { useEffect, useRef, useState } from "react";
import {
  ChevronIcon,
  CloseIcon,
  PaperclipIcon,
  PlusIcon,
  RevokeIcon,
  SendIcon,
  SidebarIcon,
  StopIcon,
} from "../../components/Icons";
import { MarkdownContent } from "../../components/MarkdownContent";
import { GroupChatPane, PhoneGroupList } from "../../components/GroupChatPane";
import { MemberApprovalCard } from "../../components/MemberApprovalCard";
import { useTimelineScroll } from "../../useTimelineScroll";
import { saveAndApplyAppearance } from "../../theme";
import type { AnimusShellProps } from "../types";

function basename(filePath: string): string {
  const parts = filePath.split(/[/\\]/).filter(Boolean);
  return parts[parts.length - 1] || filePath;
}

const ACID = {
  bg: "#ffffff",
  sidebar: "#f8faf2",
  inset: "#f8faf4",
  hover: "#f4f7eb",
  layer2: "#f0f4e4",
  bubble: "#f3f6e9",
  accentDim: "#f0f4df",
  createBg: "#eaf1cd",
  createHover: "#e0ebba",
  lime: "#d9ec7b",
  limeHover: "#cee365",
  limeUnderline: "#c8dd4c",
  limeInk: "#293a1e",
  fg: "#303b27",
  fgSecondary: "#4a5c3b",
  fgTertiary: "#5d704c",
  fgMuted: "#657553",
  border: "#e1e7d7",
  borderSubtle: "#e9ede2",
  borderStrong: "#b7c5a3",
  accent: "#617b3f",
  green: "#3b6d37",
  greenDim: "#e6f1df",
  yellow: "#84651e",
  yellowDim: "#faf1d2",
  red: "#ad3e43",
};

/**
 * Cloudra Acid built-in UI component pack:
 * Faithfully brings Cloudra's Acid aesthetic (paper-white canvas, botanical #f8faf2 sidebars,
 * olive-ink typography, #eaf1cd quiet create CTA, #d9ec7b acid-lime primary actions,
 * borderless research-notebook assistant prose, soft #f3f6e9 user bubbles, and 18px rounded composer)
 * onto Animus's three-pane architecture.
 */
export const CloudraAcidShell: React.FC<AnimusShellProps> = ({
  t,
  appearance,
  sections,
  onChangeSections,
  client,
  phoneChats,
  selectedGroupId,
  onSelectGroup,
  onOpenCreateGroup,
  characters,
  selectedChar,
  chatItems,
  isStreaming,
  errorBanner,
  onDismissError,
  unreadBadge,
  onSelectCharacter,
  onCreateCharacter,
  onSend,
  onStop,
  search,
  onRevoke,
  hasOlderExperiences,
  loadingOlderExperiences,
  onLoadOlderExperiences,
  draft,
  setDraft,
  attachedFiles,
  onPickFiles,
  onAddAttachedFiles,
  onRemoveAttachedFile,
  navigation, inspector,
}) => {
  const { rightOpen } = sections;
  const [creating, setCreating] = useState(false);
  const [newName, setNewName] = useState("");

  // Composer state
  const [expandedInput, setExpandedInput] = useState(false);
  const [dragActive, setDragActive] = useState(false);
  const [openReasoning, setOpenReasoning] = useState<Record<string, boolean>>({});
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const { containerRef, bottomRef, handleScroll, triggerLoadOlder } = useTimelineScroll({
    items: chatItems,
    isStreaming,
    hasOlder: hasOlderExperiences,
    loadingOlder: loadingOlderExperiences,
    onLoadOlder: onLoadOlderExperiences,
  });

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    if (expandedInput) {
      el.style.height = "260px";
      return;
    }
    el.style.height = "auto";
    el.style.height = `${Math.min(Math.max(el.scrollHeight, 56), 240)}px`;
  }, [draft, expandedInput]);

  // Sync Cloudra Acid's palette onto :root so ActivitySpaceModal, BackupModal, and scrollbars match
  useEffect(() => {
    const root = document.documentElement;
    const vars: Record<string, string> = {
      "--bg": ACID.bg,
      "--surface": ACID.sidebar,
      "--surface-muted": ACID.inset,
      "--border": ACID.border,
      "--border-strong": ACID.borderStrong,
      "--fg": ACID.fg,
      "--fg-muted": ACID.fgMuted,
      "--accent": ACID.accent,
      "--accent-soft": ACID.accentDim,
      "--accent-border": ACID.borderStrong,
      "--danger": ACID.red,
      "--warning": ACID.yellow,
    };
    for (const [k, v] of Object.entries(vars)) {
      root.style.setProperty(k, v);
    }
    return () => {
      for (const k of Object.keys(vars)) {
        root.style.removeProperty(k);
      }
      saveAndApplyAppearance(appearance);
    };
  }, [appearance]);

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

  const inputStyle: React.CSSProperties = {
    backgroundColor: ACID.bg,
    border: `1px solid ${ACID.borderStrong}`,
    borderRadius: "6px",
    color: ACID.fg,
  };

  return (
    <div
      className="h-full w-full flex overflow-hidden"
      style={{
        backgroundColor: ACID.bg,
        color: ACID.fg,
        fontFamily:
          '-apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", sans-serif',
      }}
    >
      {/* ==================== LEFT PANE: Quiet Botanical Index ==================== */}
      <aside
        className="w-[244px] shrink-0 h-full flex flex-col select-none"
        style={{ backgroundColor: ACID.sidebar, borderRight: `1px solid ${ACID.border}` }}
      >
        <div className="pt-3.5 pb-2 px-4 flex items-center justify-between drag-region">
          <span
            className={`${
              window.animusDesktop?.platform === "darwin" ? "pl-[62px]" : ""
            } text-[14px] font-semibold tracking-[0.02em]`}
            style={{ color: ACID.fg }}
          >
            Animus
          </span>
          <span
            className="text-[10px] font-medium px-1.5 py-0.5 rounded"
            style={{ backgroundColor: ACID.accentDim, color: ACID.accent }}
          >
            Acid
          </span>
        </div>

        {/* Acid signature quiet create toggle */}
        <div className="px-3.5 pt-1 pb-3">
          <button
            type="button"
            onClick={() => setCreating((v) => !v)}
            className="w-full h-[38px] px-3.5 rounded-[10px] flex items-center gap-2 text-[13px] font-semibold cursor-pointer transition-colors"
            style={{ backgroundColor: ACID.createBg, color: ACID.fg }}
          >
            <PlusIcon className="w-4 h-4" />
            <span>{t.newCharacterTitle}</span>
          </button>

          {creating && (
            <form onSubmit={submitCreate} className="mt-2.5 flex gap-1.5">
              <input
                autoFocus
                value={newName}
                onChange={(e) => setNewName(e.target.value)}
                placeholder={t.characterNamePlaceholder}
                className="flex-1 min-w-0 px-2.5 py-1.5 text-xs focus:outline-none"
                style={inputStyle}
              />
              <button
                type="submit"
                className="px-3 py-1.5 rounded-[8px] text-xs font-semibold cursor-pointer"
                style={{ backgroundColor: ACID.lime, color: ACID.limeInk }}
              >
                {t.createShort}
              </button>
            </form>
          )}
        </div>

        {/* Character list */}
        <div className="flex-1 overflow-y-auto px-3 pb-4 space-y-1">
          <PhoneGroupList
            t={t}
            chats={phoneChats}
            selectedGroupId={selectedGroupId}
            onSelectGroup={onSelectGroup}
            onOpenCreateGroup={onOpenCreateGroup}
          />
          <div
            className="px-2.5 py-1 text-[11px] font-medium tracking-wide"
            style={{ color: ACID.fgMuted }}
          >
            {t.charactersHeading}
          </div>
          {characters.length === 0 ? (
            <div className="px-2.5 py-3 text-xs" style={{ color: ACID.fgMuted }}>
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
                  className="w-full text-left px-3 py-2.5 rounded-[8px] cursor-pointer transition-colors block"
                  style={{
                    backgroundColor: active ? ACID.accentDim : "transparent",
                    color: ACID.fg,
                  }}
                >
                  <div className="flex items-center gap-2">
                    <span
                      className="w-1.5 h-1.5 rounded-full shrink-0"
                      style={{
                        backgroundColor: active ? ACID.accent : ACID.borderStrong,
                      }}
                    />
                    <span className="text-[13px] font-medium truncate">{ch.display_name}</span>
                    {unreadBadge(ch)}
                  </div>
                  <div className="pl-3.5 mt-0.5 text-[11px] truncate" style={{ color: ACID.fgMuted }}>
                    {ch.model}
                  </div>
                </button>
              );
            })
          )}
        </div>

        {navigation}
      </aside>

      {/* ==================== CENTER PANE: Paper-white Research Notebook ==================== */}
      <main
        onDragOver={handleDragOver}
        onDragLeave={handleDragLeave}
        onDrop={handleDrop}
        className="relative flex-1 min-w-0 h-full flex flex-col"
        style={{ backgroundColor: ACID.bg }}
      >
        {selectedGroupId ? (
          <GroupChatPane
            client={client}
            t={t}
            characters={characters}
            chats={phoneChats}
            selectedGroupId={selectedGroupId}
            onSelectGroup={onSelectGroup}
          />
        ) : (
          <>
        {dragActive && (
          <div
            className="pointer-events-none absolute inset-4 z-20 rounded-[14px] flex items-center justify-center"
            style={{
              backgroundColor: "rgba(248, 250, 242, 0.9)",
              border: `2px dashed ${ACID.accent}`,
            }}
          >
            <div
              className="px-4 py-2 rounded-[10px] text-xs font-medium"
              style={{ backgroundColor: ACID.bg, border: `1px solid ${ACID.borderStrong}`, color: ACID.fg }}
            >
              {t.dropFilesHint}
            </div>
          </div>
        )}

        {/* Airy Top Bar */}
        <header
          className="h-12 px-6 flex items-center justify-between drag-region shrink-0"
          style={{ borderBottom: `1px solid ${ACID.borderSubtle}`, backgroundColor: ACID.bg }}
        >
          <div className="flex items-center gap-3 min-w-0">
            <span className="text-[15px] font-semibold truncate" style={{ color: ACID.fg }}>
              {selectedChar?.display_name || t.noCharacterSelected}
            </span>
            {selectedChar?.model && (
              <span
                className="text-[11px] px-2 py-0.5 rounded-[6px]"
                style={{ backgroundColor: ACID.accentDim, color: ACID.fgSecondary }}
              >
                {selectedChar.model}
              </span>
            )}
          </div>
          {!rightOpen && search}
          <button
            type="button"
            onClick={() => onChangeSections({ rightOpen: !rightOpen })}
            title={rightOpen ? t.toggleRightCollapse : t.toggleRightExpand}
            className="no-drag w-7 h-7 rounded-[7px] flex items-center justify-center cursor-pointer"
            style={{
              backgroundColor: rightOpen ? ACID.accentDim : "transparent",
              color: ACID.fgSecondary,
            }}
          >
            <SidebarIcon />
          </button>
        </header>

        {/* Non-swallowing Error Banner */}
        {errorBanner && (
          <div
            className="px-6 py-2.5 flex items-start justify-between gap-3 shrink-0"
            style={{
              backgroundColor: "#fdf4f4",
              borderBottom: `1px solid ${ACID.red}`,
            }}
          >
            <div className="text-xs font-mono break-all whitespace-pre-wrap" style={{ color: ACID.red }}>
              {errorBanner}
            </div>
            <button
              type="button"
              onClick={onDismissError}
              className="shrink-0 text-[11px] px-2 py-0.5 rounded-[6px] cursor-pointer"
              style={{ border: `1px solid ${ACID.border}`, color: ACID.fgSecondary }}
            >
              {t.dismiss}
            </button>
          </div>
        )}

        {/* Message Stream */}
        <div
          ref={containerRef}
          onScroll={handleScroll}
          className="flex-1 overflow-y-auto px-8 py-7"
        >
          <div className="max-w-[820px] mx-auto space-y-6">
            {hasOlderExperiences && onLoadOlderExperiences && (
              <div className="flex justify-center">
                <button
                  type="button"
                  disabled={loadingOlderExperiences}
                  onClick={triggerLoadOlder}
                  className="px-3.5 py-1 rounded-full text-[11px] cursor-pointer disabled:opacity-50"
                  style={{ border: `1px solid ${ACID.border}`, color: ACID.fgSecondary }}
                >
                  {loadingOlderExperiences ? t.loadingOlderExperiences : t.loadOlderExperiences}
                </button>
              </div>
            )}

            {chatItems.length === 0 && (
              <div className="py-20 text-center space-y-2" style={{ color: ACID.fgMuted }}>
                <div
                  className="w-10 h-10 mx-auto rounded-full flex items-center justify-center"
                  style={{ backgroundColor: ACID.accentDim, color: ACID.accent }}
                >
                  <span className="w-2.5 h-2.5 rounded-full" style={{ backgroundColor: ACID.accent }} />
                </div>
                <div className="text-[13px]">{t.emptyChatHint}</div>
              </div>
            )}

            {chatItems.map((item) => {
              if (item.kind === "phone_approval" && item.phoneApproval) {
                return (
                  <MemberApprovalCard
                    key={item.id}
                    client={client}
                    approval={item.phoneApproval}
                    characterName={selectedChar?.display_name}
                  />
                );
              }
              if (item.role === "divider") {
                return (
                  <div
                    key={item.id}
                    className="flex items-center gap-3 py-1 text-[11px] select-none"
                    style={{ color: ACID.fgMuted }}
                  >
                    <div className="flex-1 h-px" style={{ backgroundColor: ACID.border }} />
                    <span className="truncate max-w-[65%]">{item.text}</span>
                    <div className="flex-1 h-px" style={{ backgroundColor: ACID.border }} />
                  </div>
                );
              }
              if (item.revoked) {
                return (
                  <div
                    key={item.id}
                    className="text-[11px] text-center py-1 opacity-65"
                    style={{ color: ACID.fgMuted }}
                  >
                    {t.revokedMarker}
                  </div>
                );
              }

              const isUser = item.role === "user";
              const isSystem = item.role === "system";
              const reasoningOpen = Boolean(openReasoning[item.id]);

              if (isSystem) {
                return (
                  <div
                    key={item.id}
                    className="px-4 py-2.5 rounded-[10px] text-xs whitespace-pre-wrap break-words"
                    style={{ backgroundColor: ACID.inset, color: ACID.fgTertiary }}
                  >
                    {item.text}
                  </div>
                );
              }

              if (isUser) {
                return (
                  <div key={item.id} className="group flex flex-col items-end">
                    <div
                      className="max-w-[82%] text-[14.5px] leading-[1.7] whitespace-pre-wrap break-words"
                      style={{
                        backgroundColor: ACID.bubble,
                        color: ACID.fg,
                        padding: "12px 18px",
                        borderRadius: "18px 18px 4px 18px",
                      }}
                    >
                      {item.text}
                    </div>
                    {!item.streaming && item.eventIds.length > 0 && (
                      <button
                        type="button"
                        onClick={() => onRevoke(item.eventIds)}
                        title={t.revokeTooltip}
                        className="mt-1 px-1.5 py-0.5 rounded text-[11px] opacity-0 group-hover:opacity-100 transition-opacity flex items-center gap-1 cursor-pointer"
                        style={{ color: ACID.fgMuted }}
                      >
                        <RevokeIcon />
                        <span>{t.revokeAction}</span>
                      </button>
                    )}
                  </div>
                );
              }

              // Assistant: borderless editorial prose on crisp #ffffff
              return (
                <div key={item.id} data-unread={item.unreadId} className="group flex flex-col items-start">
                  <div className="w-full space-y-2.5">
                    <div className="text-[12px] font-medium" style={{ color: ACID.fgTertiary }}>
                      {selectedChar?.display_name || "Animus"}
                    </div>

                    {item.reasoning && (
                      <div
                        className="rounded-[10px] px-3.5 py-2.5"
                        style={{ backgroundColor: ACID.inset }}
                      >
                        <button
                          type="button"
                          onClick={() =>
                            setOpenReasoning((prev) => ({ ...prev, [item.id]: !prev[item.id] }))
                          }
                          className="flex items-center gap-1.5 text-xs font-medium cursor-pointer"
                          style={{ color: ACID.fgTertiary }}
                        >
                          <ChevronIcon open={reasoningOpen} className="w-3 h-3" />
                          <span>{t.reasoningSummary}</span>
                        </button>
                        {reasoningOpen && (
                          <div
                            className="mt-2 text-[13px] leading-relaxed whitespace-pre-wrap"
                            style={{ color: ACID.fgSecondary }}
                          >
                            {item.reasoning}
                          </div>
                        )}
                      </div>
                    )}

                    {item.toolLog && item.toolLog.length > 0 && (
                      <div className="space-y-1">
                        {item.toolLog.map((line, i) => (
                          <div
                            key={i}
                            className="text-[12.5px] px-3 py-1.5 rounded-[8px] truncate"
                            style={{ backgroundColor: ACID.inset, color: ACID.fgTertiary }}
                          >
                            {line}
                          </div>
                        ))}
                      </div>
                    )}

                    <div
                      className="text-[14.5px] leading-[1.82] break-words"
                      style={{ color: ACID.fg }}
                    >
                      {item.text ? (
                        <MarkdownContent content={item.text} />
                      ) : (
                        <span>{item.streaming ? "…" : ""}</span>
                      )}
                    </div>
                  </div>

                  {!item.streaming && item.eventIds.length > 0 && (
                    <button
                      type="button"
                      onClick={() => onRevoke(item.eventIds)}
                      title={t.revokeTooltip}
                      className="mt-1.5 px-1.5 py-0.5 rounded text-[11px] opacity-0 group-hover:opacity-100 transition-opacity flex items-center gap-1 cursor-pointer"
                      style={{ color: ACID.fgMuted }}
                    >
                      <RevokeIcon />
                      <span>{t.revokeAction}</span>
                    </button>
                  )}
                </div>
              );
            })}
            <div ref={bottomRef} />
          </div>
        </div>

        {/* Acid 18px Rounded Composer */}
        <form onSubmit={submitSend} className="px-8 pt-2 pb-5 shrink-0" style={{ backgroundColor: ACID.bg }}>
          <div
            className="max-w-[820px] mx-auto rounded-[18px] p-3.5 space-y-2.5 transition-colors"
            style={{
              backgroundColor: ACID.bg,
              border: `1px solid ${ACID.borderStrong}`,
            }}
          >
            {attachedFiles.length > 0 && (
              <div className="flex flex-wrap gap-1.5">
                {attachedFiles.map((filePath) => (
                  <span
                    key={filePath}
                    title={filePath}
                    className="inline-flex items-center gap-1.5 max-w-full px-2.5 py-1 rounded-[8px] text-xs"
                    style={{ backgroundColor: ACID.accentDim, color: ACID.fg }}
                  >
                    <PaperclipIcon className="w-3 h-3 shrink-0" />
                    <span className="truncate max-w-[240px]">{basename(filePath)}</span>
                    <button
                      type="button"
                      onClick={() => onRemoveAttachedFile(filePath)}
                      title={t.removeAttachmentTooltip}
                      className="cursor-pointer shrink-0 opacity-70 hover:opacity-100"
                    >
                      <CloseIcon className="w-3 h-3" />
                    </button>
                  </span>
                ))}
              </div>
            )}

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
              className="w-full min-h-[52px] max-h-[280px] resize-y bg-transparent text-[14.5px] leading-[1.65] focus:outline-none"
              style={{ color: ACID.fg }}
            />

            <div className="flex items-center justify-between gap-2 pt-1">
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  onClick={() => void onPickFiles()}
                  title={t.attachFileTooltip}
                  className="h-8 px-2.5 rounded-[8px] text-xs flex items-center gap-1.5 cursor-pointer transition-colors"
                  style={{
                    backgroundColor: ACID.inset,
                    border: `1px solid ${ACID.border}`,
                    color: ACID.fgSecondary,
                  }}
                >
                  <PaperclipIcon className="w-3.5 h-3.5" />
                  <span>{t.attachFileAction}</span>
                </button>
                <button
                  type="button"
                  onClick={() => setExpandedInput((v) => !v)}
                  className="h-8 px-2.5 rounded-[8px] text-xs cursor-pointer"
                  style={{
                    backgroundColor: "transparent",
                    border: `1px solid ${ACID.border}`,
                    color: ACID.fgMuted,
                  }}
                >
                  {expandedInput ? t.collapseInput : t.expandInput}
                </button>
              </div>

              <div className="flex items-center gap-2">
                {isStreaming && (
                  <button
                    type="button"
                    onClick={onStop}
                    className="h-9 px-4 rounded-[10px] text-xs font-semibold flex items-center gap-1.5 cursor-pointer"
                    style={{
                      backgroundColor: "#fdf4f4",
                      border: `1px solid ${ACID.red}`,
                      color: ACID.red,
                    }}
                  >
                    <StopIcon />
                    <span>{t.stopAction}</span>
                  </button>
                )}
                <button
                  type="submit"
                  disabled={!draft.trim() && attachedFiles.length === 0}
                  className="h-9 px-5 rounded-[10px] text-[13px] font-semibold flex items-center gap-1.5 cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed transition-colors"
                  style={{ backgroundColor: ACID.lime, color: ACID.limeInk }}
                >
                  <SendIcon />
                  <span>{t.sendAction}</span>
                </button>
              </div>
            </div>
          </div>
        </form>
          </>
        )}
      </main>
      {inspector}
    </div>
  );
};
