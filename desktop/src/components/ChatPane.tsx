import React, { useEffect, useRef, useState } from "react";
import type { AnimusClient } from "@animus/client";
import type { Messages } from "../i18n";
import { MemberApprovalCard } from "./MemberApprovalCard";
import { PluginSlot } from "../plugins/PluginSlot";
import type { UiPluginContext, UiPluginDefinition } from "../plugins/types";
import { ChevronIcon, CloseIcon, PaperclipIcon, RevokeIcon, SendIcon, SidebarIcon, StopIcon } from "./Icons";
import { MarkdownContent } from "./MarkdownContent";
import { useTimelineScroll } from "../useTimelineScroll";

function basename(filePath: string): string {
  const parts = filePath.split(/[/\\]/).filter(Boolean);
  return parts[parts.length - 1] || filePath;
}

export interface PhoneApprovalCardData {
  requestId: string;
  action: "create_group" | "add_member";
  channelId: string | null;
  groupName: string;
  targetMembers: string[];
  reason: string | null;
  status: "pending" | "approved" | "rejected";
  resolvedChannelId: string | null;
}

export interface ChatTurnItem {
  id: string;
  eventIds: string[];
  experienceId?: string;
  time?: number;
  unreadId?: string;
  role: "user" | "assistant" | "system" | "divider";
  text: string;
  reasoning?: string;
  toolLog?: string[];
  revoked?: boolean;
  streaming?: boolean;
  kind?: "phone_approval";
  phoneApproval?: PhoneApprovalCardData;
}

interface ChatPaneProps {
  t: Messages;
  client: AnimusClient;
  characterName: string;
  model: string;
  onModels: () => void;
  items: ChatTurnItem[];
  isStreaming: boolean;
  errorBanner: string | null;
  onDismissError: () => void;
  rightOpen: boolean;
  onToggleRight: () => void;
  onSend: (text: string) => void;
  onStop: () => void;
  search: React.ReactNode;
  onRevoke: (eventIds: string[]) => void;
  hasOlderExperiences?: boolean;
  loadingOlderExperiences?: boolean;
  onLoadOlderExperiences?: () => void;
  draft: string;
  setDraft: (value: string) => void;
  attachedFiles: string[];
  onPickFiles: () => Promise<void>;
  onAddAttachedFiles: (paths: string[]) => void;
  onRemoveAttachedFile: (filePath: string) => void;
  activePlugin: UiPluginDefinition | null;
  pluginCtx: UiPluginContext;
}

export const ChatPane: React.FC<ChatPaneProps> = ({
  t,
  client,
  characterName,
  model,
  onModels,
  items,
  isStreaming,
  errorBanner,
  onDismissError,
  rightOpen,
  onToggleRight,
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
  activePlugin,
  pluginCtx,
}) => {
  const [expandedInput, setExpandedInput] = useState(false);
  const [dragActive, setDragActive] = useState(false);
  const [openReasoning, setOpenReasoning] = useState<Record<string, boolean>>({});
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const { containerRef, bottomRef, handleScroll, triggerLoadOlder } = useTimelineScroll({
    items,
    isStreaming,
    hasOlder: hasOlderExperiences,
    loadingOlder: loadingOlderExperiences,
    onLoadOlder: onLoadOlderExperiences,
  });

  // Auto-grow textarea cleanly for long messages
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    if (expandedInput) {
      el.style.height = "260px";
      return;
    }
    el.style.height = "auto";
    const next = Math.min(Math.max(el.scrollHeight, 56), 240);
    el.style.height = `${next}px`;
  }, [draft, expandedInput]);

  function handleSubmit(e?: React.FormEvent) {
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

  function onKeyDown(e: React.KeyboardEvent<HTMLTextAreaElement>) {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      handleSubmit();
    }
  }

  return (
    <main
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
      className="relative flex-1 min-w-0 h-full flex flex-col bg-[var(--bg)]"
    >
      {dragActive && (
        <div className="pointer-events-none absolute inset-3 z-20 rounded-lg border-2 border-dashed border-[var(--accent)] bg-[var(--surface)]/85 flex items-center justify-center">
          <div className="px-4 py-2 rounded-md border border-[var(--border)] bg-[var(--bg)] text-xs font-mono text-[var(--fg)]">
            {t.dropFilesHint}
          </div>
        </div>
      )}
      {/* Compact Header */}
      <header className="h-10 px-4 border-b border-[var(--border)] bg-[var(--surface)] flex items-center justify-between drag-region">
        <div className="flex items-center gap-2 min-w-0">
          <span className="text-xs font-semibold truncate text-[var(--fg)]">
            {characterName || t.noCharacterSelected}
          </span>
          {model && (
            <button onClick={onModels} className="no-drag cursor-pointer truncate text-[11px] font-mono px-1.5 py-0.5 rounded border border-[var(--border)] text-[var(--fg-muted)] hover:text-[var(--accent)]">
              {model} ⌄
            </button>
          )}
        </div>
        {search}
        <button
          onClick={onToggleRight}
          title={rightOpen ? t.toggleRightCollapse : t.toggleRightExpand}
          className="no-drag w-6 h-6 rounded flex items-center justify-center border border-[var(--border)] text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
        >
          <SidebarIcon />
        </button>
      </header>

      {/* Non-swallowing Error Banner */}
      {errorBanner && (
        <div className="px-4 py-2 border-b border-[var(--danger)] bg-[var(--surface-muted)] flex items-start justify-between gap-3">
          <div className="text-xs font-mono text-[var(--danger)] break-all whitespace-pre-wrap">
            {errorBanner}
          </div>
          <button
            type="button"
            onClick={onDismissError}
            className="shrink-0 text-[11px] font-mono px-1.5 py-0.5 rounded border border-[var(--border)] text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
          >
            {t.dismiss}
          </button>
        </div>
      )}

      {/* Message Stream */}
      <div
        ref={containerRef}
        onScroll={handleScroll}
        className="flex-1 overflow-y-auto px-5 py-4"
      >
        <div className="max-w-3xl mx-auto space-y-3">
          {hasOlderExperiences && onLoadOlderExperiences && (
            <div className="flex justify-center pb-1">
              <button
                type="button"
                disabled={loadingOlderExperiences}
                onClick={triggerLoadOlder}
                className="px-3 py-1 rounded-full border border-[var(--border)] bg-[var(--surface)] text-[11px] font-mono text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--accent)] disabled:opacity-50 cursor-pointer disabled:cursor-wait"
              >
                {loadingOlderExperiences ? t.loadingOlderExperiences : t.loadOlderExperiences}
              </button>
            </div>
          )}

          {items.length === 0 && (
            <div className="py-14 text-center space-y-2 text-[var(--fg-muted)]">
              {activePlugin ? (
                <PluginSlot plugin={activePlugin} slot="chat.empty" ctx={pluginCtx} />
              ) : (
                <svg
                  viewBox="0 0 48 48"
                  className="w-9 h-9 mx-auto opacity-50"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.25"
                >
                  <circle cx="24" cy="24" r="16" strokeDasharray="3 3" />
                  <circle cx="24" cy="24" r="4" />
                </svg>
              )}
              <div className="text-xs">{t.emptyChatHint}</div>
            </div>
          )}

          {items.map((item) => {
            if (item.role === "divider") {
              return (
                <div
                  key={item.id}
                  className="flex items-center gap-3 py-2 text-[11px] font-mono text-[var(--fg-muted)] select-none"
                >
                  <div className="flex-1 h-px bg-[var(--border)]" />
                  <span className="truncate max-w-[65%] opacity-80">{item.text}</span>
                  <div className="flex-1 h-px bg-[var(--border)]" />
                </div>
              );
            }

            if (item.revoked) {
              return (
                <div
                  key={item.id}
                  className="text-[11px] font-mono text-[var(--fg-muted)] text-center py-0.5 opacity-60"
                >
                  {t.revokedMarker}
                </div>
              );
            }

            if (item.kind === "phone_approval" && item.phoneApproval) {
              return (
                <MemberApprovalCard
                  key={item.id}
                  client={client}
                  approval={item.phoneApproval}
                  characterName={characterName}
                />
              );
            }

            const isUser = item.role === "user";
            const isSystem = item.role === "system";
            const reasoningOpen = Boolean(openReasoning[item.id]);

            if (isSystem) {
              return (
                <div
                  key={item.id}
                  className="px-3 py-1.5 rounded border border-dashed border-[var(--border-strong)] bg-[var(--surface-muted)] text-[11px] font-mono text-[var(--fg-muted)] whitespace-pre-wrap break-words"
                >
                  {item.text}
                </div>
              );
            }

            return (
              <div
                key={item.id}
                data-unread={item.unreadId}
                className={`group flex flex-col ${isUser ? "items-end" : "items-start"}`}
              >
                <div
                  className={`max-w-[85%] rounded-lg px-3 py-2 border text-[13px] leading-relaxed whitespace-pre-wrap break-words ${
                    isUser
                      ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
                      : "border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]"
                  }`}
                >
                  {/* Collapsible Reasoning Summary */}
                  {item.reasoning && (
                    <div className="mb-1.5 pb-1.5 border-b border-[var(--border)]">
                      <button
                        onClick={() =>
                          setOpenReasoning((prev) => ({ ...prev, [item.id]: !prev[item.id] }))
                        }
                        className="flex items-center gap-1 text-[11px] font-mono text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
                      >
                        <ChevronIcon open={reasoningOpen} className="w-3 h-3" />
                        <span>{t.reasoningSummary}</span>
                      </button>
                      {reasoningOpen && (
                        <div className="mt-1 text-xs text-[var(--fg-muted)] whitespace-pre-wrap">
                          {item.reasoning}
                        </div>
                      )}
                    </div>
                  )}

                  {/* Compact Tool Call Logs */}
                  {item.toolLog && item.toolLog.length > 0 && (
                    <div className="mb-1.5 space-y-1">
                      {item.toolLog.map((line, i) => (
                        <div
                          key={i}
                          className="text-[11px] font-mono px-2 py-1 rounded bg-[var(--surface-muted)] border border-[var(--border)] text-[var(--fg-muted)] truncate"
                        >
                          {line}
                        </div>
                      ))}
                    </div>
                  )}

                  {item.text ? (
                    <MarkdownContent content={item.text} />
                  ) : (
                    <div>{item.streaming ? "…" : ""}</div>
                  )}
                </div>

                {/* Hover Revoke Action */}
                {!item.streaming && item.eventIds.length > 0 && (
                  <button
                    onClick={() => onRevoke(item.eventIds)}
                    title={t.revokeTooltip}
                    className="mt-0.5 px-1.5 py-0.5 rounded text-[10px] font-mono text-[var(--fg-muted)] hover:text-[var(--fg)] opacity-0 group-hover:opacity-100 transition-opacity flex items-center gap-1 cursor-pointer"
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

      {/* Auto-growing & Expandable Composer */}
      <form
        onSubmit={handleSubmit}
        className="px-5 py-3 border-t border-[var(--border)] bg-[var(--surface)]"
      >
        <div className="max-w-3xl mx-auto space-y-1.5">
          {attachedFiles.length > 0 && (
            <div className="flex flex-wrap gap-1.5">
              {attachedFiles.map((filePath) => (
                <span
                  key={filePath}
                  title={filePath}
                  className="inline-flex items-center gap-1.5 max-w-full px-2 py-0.5 rounded border border-[var(--border)] bg-[var(--bg)] text-[11px] font-mono text-[var(--fg)]"
                >
                  <PaperclipIcon className="w-3 h-3 shrink-0 text-[var(--fg-muted)]" />
                  <span className="truncate max-w-[240px]">{basename(filePath)}</span>
                  <button
                    type="button"
                    onClick={() => onRemoveAttachedFile(filePath)}
                    title={t.removeAttachmentTooltip}
                    className="text-[var(--fg-muted)] hover:text-[var(--danger)] cursor-pointer shrink-0"
                  >
                    <CloseIcon className="w-3 h-3" />
                  </button>
                </span>
              ))}
            </div>
          )}

          <div className="flex items-end gap-2">
            <textarea
              ref={textareaRef}
              rows={2}
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={onKeyDown}
              placeholder={t.composerPlaceholder}
              className="flex-1 min-h-[56px] max-h-[320px] resize-y px-3 py-2 rounded-md border border-[var(--border)] bg-[var(--bg)] text-[13px] leading-relaxed text-[var(--fg)] placeholder:text-[var(--fg-muted)] focus:outline-none focus:border-[var(--accent)]"
            />
            <div className="flex flex-col gap-1.5 shrink-0">
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={() => void onPickFiles()}
                  title={t.attachFileTooltip}
                  className="h-6 px-1.5 rounded border border-[var(--border)] text-[10px] font-mono text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--accent)] flex items-center gap-1 cursor-pointer"
                >
                  <PaperclipIcon className="w-3 h-3" />
                  <span>{t.attachFileAction}</span>
                </button>
                <button
                  type="button"
                  onClick={() => setExpandedInput((v) => !v)}
                  className="h-6 px-2 rounded border border-[var(--border)] text-[10px] font-mono text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
                >
                  {expandedInput ? t.collapseInput : t.expandInput}
                </button>
              </div>
              <div className="flex items-center gap-1.5">
                {isStreaming && (
                  <button
                    type="button"
                    onClick={onStop}
                    className="h-8 px-2.5 rounded-md border border-[var(--danger)] text-[var(--danger)] hover:bg-[var(--surface-muted)] flex items-center justify-center gap-1 text-xs cursor-pointer"
                  >
                    <StopIcon />
                    <span>{t.stopAction}</span>
                  </button>
                )}
                <button
                  type="submit"
                  disabled={!draft.trim() && attachedFiles.length === 0}
                  className="h-8 px-3 rounded-md border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)] hover:border-[var(--accent)] disabled:opacity-40 flex items-center justify-center gap-1 text-xs cursor-pointer disabled:cursor-not-allowed"
                >
                  <SendIcon />
                  <span>{t.sendAction}</span>
                </button>
              </div>
            </div>
          </div>
        </div>
      </form>
    </main>
  );
};
