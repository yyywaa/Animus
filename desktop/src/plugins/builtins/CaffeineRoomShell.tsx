import React, { useEffect, useRef, useState } from "react";
import { saveAndApplyAppearance } from "../../theme";
import type { AnimusShellProps } from "../types";
import { MarkdownContent } from "../../components/MarkdownContent";
import { GroupChatPane, PhoneGroupList } from "../../components/GroupChatPane";
import { MemberApprovalCard } from "../../components/MemberApprovalCard";
import { useTimelineScroll } from "../../useTimelineScroll";

type CaffeineMode = "light" | "dark" | "mono";

function basename(filePath: string): string {
  const parts = filePath.split(/[/\\]/).filter(Boolean);
  return parts[parts.length - 1] || filePath;
}

export const CaffeineRoomShell: React.FC<AnimusShellProps> = ({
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
  const [caffeineTheme, setCaffeineTheme] = useState<CaffeineMode>(() =>
    appearance.theme === "dark" ? "dark" : "light",
  );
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
      el.style.height = "240px";
      return;
    }
    el.style.height = "auto";
    el.style.height = `${Math.min(Math.max(el.scrollHeight, 52), 220)}px`;
  }, [draft, expandedInput]);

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
            <PhoneGroupList
              t={t}
              chats={phoneChats}
              selectedGroupId={selectedGroupId}
              onSelectGroup={onSelectGroup}
              onOpenCreateGroup={onOpenCreateGroup}
            />
            <div className="px-1.5 py-0.5 text-[12px]" style={{ color: p.comment }}>
              * {t.charactersHeading}
            </div>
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
                      {unreadBadge(ch)}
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

        <div style={boxStyle}>{navigation}</div>
      </aside>

      {/* ==================== CENTER PANE: Plain-text Chat Stream + Composer ==================== */}
      <main
        onDragOver={handleDragOver}
        onDragLeave={handleDragLeave}
        onDrop={handleDrop}
        className="relative flex-1 min-w-0 h-full flex flex-col gap-[6px]"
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
            {!rightOpen && search}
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
          ref={containerRef}
          onScroll={handleScroll}
          className="flex-1 min-h-0 overflow-y-auto px-4 py-3 space-y-2 select-text"
          style={boxStyle}
        >
          {hasOlderExperiences && onLoadOlderExperiences && (
            <div className="flex justify-center pb-1">
              <button
                type="button"
                disabled={loadingOlderExperiences}
                onClick={triggerLoadOlder}
                className="px-2.5 py-0.5 text-[12px] cursor-pointer disabled:opacity-50"
                style={btnStyle}
              >
                {loadingOlderExperiences ? t.loadingOlderExperiences : t.loadOlderExperiences}
              </button>
            </div>
          )}

          {chatItems.length === 0 && (
            <div className="py-10 text-center text-[13px]" style={{ color: p.comment }}>
              * {t.emptyChatHint}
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
                  className="py-1.5 text-center text-[11px] opacity-75 select-none"
                  style={{ color: p.comment }}
                >
                  ── {item.text} ──
                </div>
              );
            }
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
                data-unread={item.unreadId}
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
          </>
        )}
      </main>
      {inspector}
    </div>
  );
};
