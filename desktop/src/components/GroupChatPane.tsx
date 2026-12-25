import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type {
  AnimusClient,
  CharacterConfig,
  PhoneAttachment,
  PhoneChatDetail,
  PhoneChatSummary,
} from "@animus/client";
import type { Messages } from "../i18n";
import { GroupSettingsDrawer } from "./GroupSettingsDrawer";

function shortParticipant(participant: string): string {
  if (participant.startsWith("user:u1:") && participant.length > 20) return "你";
  return participant.replace(/^(character|user):/, "");
}

function displayName(
  participant: string,
  characters: CharacterConfig[],
  ownerDisplayName?: string | null,
): string {
  if (participant.startsWith("user:")) return ownerDisplayName || "你";
  if (participant.startsWith("character:")) {
    const id = participant.slice("character:".length);
    const found = characters.find(
      (character) =>
        character.character_id === id || character.character_uuid === id,
    );
    return found?.display_name || id;
  }
  return participant;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const res = String(reader.result ?? "");
      const idx = res.indexOf(",");
      resolve(idx >= 0 ? res.slice(idx + 1) : res);
    };
    reader.onerror = () => reject(reader.error ?? new Error("read file failed"));
    reader.readAsDataURL(file);
  });
}

const GroupAttachmentView: React.FC<{
  client: AnimusClient;
  channelId: string;
  attachment: PhoneAttachment;
}> = ({ client, channelId, attachment }) => {
  const [url, setUrl] = useState<string | null>(null);
  const isImage = attachment.kind === "image" || attachment.kind === "sticker";

  useEffect(() => {
    if (!isImage) return;
    let active = true;
    let objectUrl: string | null = null;
    void client
      .downloadPhoneAttachment(channelId, attachment.attachment_id)
      .then((blob) => {
        if (!active) return;
        objectUrl = URL.createObjectURL(blob);
        setUrl(objectUrl);
      })
      .catch(() => {});
    return () => {
      active = false;
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [client, channelId, attachment.attachment_id, isImage]);

  async function downloadFile() {
    try {
      const blob = await client.downloadPhoneAttachment(
        channelId,
        attachment.attachment_id,
      );
      const href = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = href;
      a.download = attachment.filename;
      a.click();
      setTimeout(() => URL.revokeObjectURL(href), 5000);
    } catch {
      // ignore transient download failure
    }
  }

  if (isImage) {
    return (
      <div className="mt-1.5">
        {url ? (
          <img
            src={url}
            alt={attachment.filename}
            onClick={() => window.open(url, "_blank")}
            className="max-h-60 max-w-full rounded border border-[var(--border)] object-contain cursor-pointer"
          />
        ) : (
          <div className="text-[11px] font-mono text-[var(--fg-muted)]">
            [图片加载中: {attachment.filename}]
          </div>
        )}
      </div>
    );
  }

  return (
    <button
      type="button"
      onClick={() => void downloadFile()}
      className="mt-1.5 flex items-center gap-2 rounded border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1.5 text-left text-xs hover:border-[var(--accent)] cursor-pointer"
    >
      <span className="truncate max-w-[220px] text-[var(--fg)]">
        📎 {attachment.filename}
      </span>
      <span className="shrink-0 font-mono text-[10px] text-[var(--fg-muted)]">
        {formatBytes(attachment.size_bytes)}
      </span>
    </button>
  );
};

const POLICY_ICON: Record<string, string> = {
  special_care: "★",
  normal: "",
  do_not_disturb: "🔕",
  muted: "🔇",
};

interface PhoneGroupListProps {
  t: Messages;
  chats: PhoneChatSummary[];
  selectedGroupId: string | null;
  onSelectGroup: (id: string) => void;
  onOpenCreateGroup: () => void;
}

export const PhoneGroupList: React.FC<PhoneGroupListProps> = ({
  t,
  chats,
  selectedGroupId,
  onSelectGroup,
  onOpenCreateGroup,
}) => (
  <div className="space-y-1">
    <div className="flex items-center justify-between px-2 py-1">
      <span className="text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
        {t.phoneGroupsHeading}
      </span>
      <button
        type="button"
        onClick={onOpenCreateGroup}
        title={t.phoneNewGroup}
        className="px-1.5 py-0.5 rounded border border-[var(--border)] text-[10px] text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
      >
        {t.phoneNewGroup}
      </button>
    </div>
    {chats.length === 0 && (
      <div className="px-2 py-2 text-[11px] text-[var(--fg-muted)]">
        {t.phoneNoGroups}
      </div>
    )}
    {chats.map((chat) => {
      const active = chat.channel_id === selectedGroupId;
      return (
        <button
          key={chat.channel_id}
          type="button"
          onClick={() => onSelectGroup(chat.channel_id)}
          className={`w-full text-left px-2.5 py-2 rounded-md border flex items-center justify-between gap-2 cursor-pointer ${
            active
              ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
              : "border-transparent hover:bg-[var(--surface-muted)] text-[var(--fg-muted)] hover:text-[var(--fg)]"
          }`}
        >
          <span className="min-w-0 flex items-center gap-1.5">
            <span className="truncate text-xs font-medium text-[var(--fg)]">
              {chat.name}
            </span>
            {chat.policy !== "normal" && (
              <span title={chat.policy} className="text-[10px] shrink-0">
                {POLICY_ICON[chat.policy] ?? ""}
              </span>
            )}
          </span>
          {chat.unread_count > 0 && (
            <span className="shrink-0 min-w-[18px] px-1 rounded-full bg-[var(--accent)] text-[10px] leading-[18px] text-center text-[var(--bg)]">
              {chat.unread_count}
            </span>
          )}
        </button>
      );
    })}
  </div>
);

interface GroupChatPaneProps {
  client: AnimusClient;
  t: Messages;
  characters: CharacterConfig[];
  chats: PhoneChatSummary[];
  selectedGroupId: string;
  onSelectGroup: (id: string | null) => void;
  onChatsChanged?: () => void;
}

export const GroupChatPane: React.FC<GroupChatPaneProps> = ({
  client,
  t,
  characters,
  chats,
  selectedGroupId,
  onSelectGroup,
  onChatsChanged,
}) => {
  const [detail, setDetail] = useState<PhoneChatDetail | null>(null);
  const [draft, setDraft] = useState("");
  const [pendingFiles, setPendingFiles] = useState<File[]>([]);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const atBottomRef = useRef(true);
  const lastMarkedRef = useRef<string | null>(null);
  const onChatsChangedRef = useRef(onChatsChanged);
  onChatsChangedRef.current = onChatsChanged;

  const refresh = useCallback(async () => {
    try {
      const next = await client.getPhoneChat(selectedGroupId);
      setDetail(next);
      setError(null);
      const last = [...next.timeline]
        .reverse()
        .find((entry) => entry.type === "message");
      if (
        last &&
        last.type === "message" &&
        atBottomRef.current &&
        lastMarkedRef.current !== last.event_id
      ) {
        lastMarkedRef.current = last.event_id;
        try {
          await client.markPhoneRead(
            selectedGroupId,
            last.event_id,
            last.occurred_at,
          );
        } catch {
          // A transient read failure must not hide the messages.
        }
        onChatsChangedRef.current?.();
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }, [client, selectedGroupId]);

  useEffect(() => {
    lastMarkedRef.current = null;
    atBottomRef.current = true;
    setDraft("");
    setSettingsOpen(false);
    setDetail(null);
    void refresh();
  }, [refresh]);

  useEffect(() => {
    const controller = new AbortController();
    let backoffMs = 1000;
    (async () => {
      while (!controller.signal.aborted) {
        try {
          for await (const event of client.streamPhoneEvents(controller.signal)) {
            backoffMs = 1000;
            if (
              (event.type === "message_posted" ||
                event.type === "channel_changed") &&
              event.channel_id === selectedGroupId
            ) {
              void refresh();
            } else if (event.type === "phone_changed") {
              void refresh();
            }
          }
        } catch {
          if (controller.signal.aborted) break;
        }
        await new Promise((r) => setTimeout(r, backoffMs));
        backoffMs = Math.min(backoffMs * 2, 10_000);
        if (!controller.signal.aborted) {
          void refresh();
        }
      }
    })();
    return () => controller.abort();
  }, [client, selectedGroupId, refresh]);

  useEffect(() => {
    const list = listRef.current;
    if (list && atBottomRef.current) {
      list.scrollTop = list.scrollHeight;
    }
  }, [detail?.timeline.length]);

  const chat = chats.find((item) => item.channel_id === selectedGroupId);
  const groupName = detail?.name || chat?.name || "群聊";
  const members = detail?.members ?? chat?.members ?? [];

  const mentionQuery = (() => {
    const match = draft.match(/@([a-zA-Z0-9_-]*)$/);
    return match ? (match[1] ?? "") : null;
  })();

  const suggestions = useMemo(() => {
    if (mentionQuery === null || !detail) return [];
    const lowered = mentionQuery.toLowerCase();
    const names = detail.members
      .filter((member) => !member.startsWith("user:"))
      .map((member) => ({
        token: shortParticipant(member),
        label: displayName(member, characters),
      }))
      .filter(
        (item) =>
          item.token.toLowerCase().startsWith(lowered) ||
          item.label.toLowerCase().startsWith(lowered),
      );
    return [{ token: "所有人", label: "所有人" }, ...names];
  }, [mentionQuery, detail, characters]);

  function insertMention(token: string) {
    setDraft((previous) =>
      previous.replace(/@([a-zA-Z0-9_-]*)$/, `@${token} `),
    );
  }

  function addFiles(files: FileList | File[]) {
    const incoming = Array.from(files).slice(0, 8);
    if (incoming.length === 0) return;
    setPendingFiles((prev) => [...prev, ...incoming].slice(0, 8));
  }

  async function send() {
    const text = draft.trim();
    if ((!text && pendingFiles.length === 0) || sending) return;
    setSending(true);
    setError(null);
    try {
      const uploaded: PhoneAttachment[] = [];
      for (const file of pendingFiles) {
        const data_base64 = await fileToBase64(file);
        const att = await client.uploadPhoneAttachment(selectedGroupId, {
          filename: file.name || `image-${Date.now()}.png`,
          mime_type: file.type || "application/octet-stream",
          kind: file.type.startsWith("image/") ? "image" : "file",
          data_base64,
        });
        uploaded.push(att);
      }
      const result = await client.sendPhoneMessage(selectedGroupId, {
        id: crypto.randomUUID(),
        text,
        attachments: uploaded.length > 0 ? uploaded : undefined,
      });
      lastMarkedRef.current = result.event_id;
      setDraft("");
      setPendingFiles([]);
      await refresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSending(false);
    }
  }

  return (
    <div className="relative flex-1 min-w-0 h-full flex flex-col bg-[var(--bg)]">
      <header className="h-10 px-4 border-b border-[var(--border)] bg-[var(--surface)] flex items-center justify-between gap-2 drag-region">
        <div className="flex items-center gap-2 min-w-0">
          <button
            type="button"
            onClick={() => onSelectGroup(null)}
            className="no-drag px-1.5 py-0.5 rounded border border-[var(--border)] text-[10px] text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
          >
            {t.phoneGroupBack}
          </button>
          <span className="text-xs font-semibold truncate text-[var(--fg)]">
            {groupName}
          </span>
          <span className="text-[11px] font-mono text-[var(--fg-muted)]">
            {members.length} 人
          </span>
        </div>
        <button
          type="button"
          onClick={() => setSettingsOpen((open) => !open)}
          className="no-drag px-2 py-0.5 rounded border border-[var(--border)] text-[11px] text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
        >
          {t.phoneGroupSettings}
        </button>
      </header>

      {error && (
        <div className="px-4 py-2 border-b border-[var(--danger)] bg-[var(--surface-muted)] text-xs text-[var(--danger)] break-words">
          {error}
        </div>
      )}

      <div
        ref={listRef}
        onScroll={() => {
          const list = listRef.current;
          if (!list) return;
          atBottomRef.current =
            list.scrollHeight - list.scrollTop - list.clientHeight < 40;
        }}
        className="flex-1 overflow-y-auto px-5 py-4"
      >
        <div className="max-w-3xl mx-auto space-y-3">
          {!detail && (
            <div className="py-12 text-center text-xs text-[var(--fg-muted)]">
              正在加载群聊…
            </div>
          )}
          {detail?.timeline.map((entry) => {
            if (entry.type === "system") {
              return (
                <div
                  key={entry.event_id}
                  className="text-center text-[11px] font-mono text-[var(--fg-muted)] py-0.5"
                >
                  {entry.text}
                </div>
              );
            }
            const own = entry.sender.startsWith("user:");
            return (
              <div
                key={entry.event_id}
                className={`flex flex-col ${own ? "items-end" : "items-start"}`}
              >
                <div className="mb-0.5 text-[10px] text-[var(--fg-muted)]">
                  {displayName(
                    entry.sender,
                    characters,
                    detail.owner_display_name,
                  )}
                </div>
                <div
                  className={`max-w-[85%] rounded-lg px-3 py-2 border text-[13px] leading-relaxed whitespace-pre-wrap break-words ${
                    own
                      ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
                      : "border-[var(--border)] bg-[var(--surface)] text-[var(--fg)]"
                  }`}
                >
                  {entry.text && <div>{entry.text}</div>}
                  {entry.attachments?.map((att) => (
                    <GroupAttachmentView
                      key={att.attachment_id}
                      client={client}
                      channelId={selectedGroupId}
                      attachment={att}
                    />
                  ))}
                </div>
              </div>
            );
          })}
        </div>
      </div>

      {mentionQuery !== null && suggestions.length > 0 && (
        <div className="absolute bottom-[92px] left-5 right-5 z-10">
          <div className="max-w-3xl mx-auto flex flex-wrap gap-1 rounded-md border border-[var(--border)] bg-[var(--surface)] p-2 shadow-lg">
            {suggestions.map((suggestion) => (
              <button
                key={suggestion.token}
                type="button"
                onClick={() => insertMention(suggestion.token)}
                className="px-2 py-1 rounded border border-[var(--border)] text-[11px] text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
              >
                {suggestion.label}
              </button>
            ))}
          </div>
        </div>
      )}

      <form
        onSubmit={(event) => {
          event.preventDefault();
          void send();
        }}
        className="px-5 py-3 border-t border-[var(--border)] bg-[var(--surface)]"
      >
        {pendingFiles.length > 0 && (
          <div className="max-w-3xl mx-auto mb-2 flex flex-wrap gap-1.5">
            {pendingFiles.map((file, idx) => (
              <span
                key={`${file.name}-${idx}`}
                className="inline-flex items-center gap-1.5 rounded border border-[var(--border)] bg-[var(--bg)] px-2 py-1 text-[11px]"
              >
                <span className="truncate max-w-[160px]">{file.name}</span>
                <button
                  type="button"
                  onClick={() =>
                    setPendingFiles((prev) => prev.filter((_, i) => i !== idx))
                  }
                  className="text-[var(--fg-muted)] hover:text-[var(--danger)] cursor-pointer"
                >
                  ×
                </button>
              </span>
            ))}
          </div>
        )}
        <div className="max-w-3xl mx-auto flex items-end gap-2">
          <input
            ref={fileInputRef}
            type="file"
            multiple
            className="hidden"
            onChange={(event) => {
              if (event.target.files) addFiles(event.target.files);
              event.target.value = "";
            }}
          />
          <button
            type="button"
            disabled={sending}
            onClick={() => fileInputRef.current?.click()}
            className="h-8 px-2.5 rounded-md border border-[var(--border)] bg-[var(--bg)] text-xs text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
          >
            图片/文件
          </button>
          <textarea
            rows={2}
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            onPaste={(event) => {
              const files = Array.from(event.clipboardData.files);
              if (files.length > 0) addFiles(files);
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey) {
                event.preventDefault();
                void send();
              }
            }}
            placeholder="发消息… 输入 @ 提及成员，支持粘贴图片或附加文件"
            className="flex-1 min-h-[56px] max-h-[240px] resize-y px-3 py-2 rounded-md border border-[var(--border)] bg-[var(--bg)] text-[13px] leading-relaxed text-[var(--fg)] placeholder:text-[var(--fg-muted)] focus:outline-none focus:border-[var(--accent)]"
          />
          <button
            type="submit"
            disabled={sending || (!draft.trim() && pendingFiles.length === 0)}
            className="h-8 px-3 rounded-md border border-[var(--accent-border)] bg-[var(--accent-soft)] text-xs text-[var(--fg)] disabled:opacity-40 cursor-pointer"
          >
            {sending ? "发送中…" : "发送"}
          </button>
        </div>
      </form>

      {settingsOpen && detail && (
        <GroupSettingsDrawer
          client={client}
          t={t}
          characters={characters}
          detail={detail}
          onChanged={refresh}
          onLeft={() => onSelectGroup(null)}
          onClose={() => setSettingsOpen(false)}
        />
      )}
    </div>
  );
};
