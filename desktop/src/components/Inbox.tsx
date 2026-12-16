import { useEffect, useRef, useState } from "react";
import type { AnimusClient, CharacterConfig } from "@animus/client";
import { MESSAGES, type Locale } from "../i18n";

const labels = {
  zh: {
    title: "消息中心",
    empty: "暂无主动消息",
    read: "标为已读",
    close: "关闭",
    notify: "桌面通知",
    new: "收到了新的主动消息",
    denied: "请在系统设置中允许通知",
  },
  ja: {
    title: "受信箱",
    empty: "メッセージはありません",
    read: "既読にする",
    close: "閉じる",
    notify: "デスクトップ通知",
    new: "新しいメッセージがあります",
    denied: "通知を許可してください",
  },
  en: {
    title: "Inbox",
    empty: "No proactive replies yet",
    read: "Mark read",
    close: "Close",
    notify: "Desktop notifications",
    new: "New proactive reply",
    denied: "Allow notifications in system settings",
  },
};

type Items = Awaited<ReturnType<AnimusClient["listInbox"]>>;
const preference = "animus.inbox.notify";

export function Inbox({
  client,
  locale,
  online,
  characters,
  onSelect,
}: {
  characters: CharacterConfig[];
  onSelect: (id: string) => void;
  client: AnimusClient;
  locale: Locale;
  online: boolean;
}) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const [items, setItems] = useState<Items>([]);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [notify, setNotify] = useState(() => localStorage.getItem(preference) === "yes");
  const [quiet, setQuiet] = useState(() => localStorage.getItem("animus.inbox.quiet") === "yes");
  const [priority, setPriority] = useState<string[]>(() => {
    try {
      const saved = JSON.parse(localStorage.getItem("animus.inbox.priority") ?? "[]");
      return Array.isArray(saved) ? saved.filter((id) => typeof id === "string") : [];
    } catch {
      return [];
    }
  });
  const [revision, reload] = useState(0);
  const seen = useRef<Set<string> | null>(null);
  const unread = items.filter((item) => !item.read).length;

  useEffect(() => {
    if (!online) return;
    let cancelled = false;
    let timer: number;
    async function load() {
      try {
        const rows = await client.listInbox();
        if (cancelled) return;
        const hour = new Date().getHours();
        const silent = quiet && (hour >= 22 || hour < 8);
        const hasNew =
          seen.current &&
          rows.some(
            (row) => !row.read && !seen.current!.has(row.id) && (!silent || priority.includes(row.character)),
          );
        seen.current = new Set(rows.map((row) => row.id));
        setItems(rows);
        setError("");
        const delegated = Number(document.documentElement.dataset.animusMutedUntil || 0) > Date.now();
        if (
          notify &&
          !delegated &&
          hasNew &&
          typeof Notification !== "undefined" &&
          Notification.permission === "granted"
        ) {
          // Never put model text or tool output on the lock screen.
          new Notification("Animus", { body: t.new, tag: "animus-inbox" });
        }
      } catch (e) {
        if (!cancelled) setError(String(e));
      }
      if (!cancelled) timer = window.setTimeout(load, 15000);
    }
    void load();
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [client, online, revision, notify, quiet, priority, t]);

  async function toggle() {
    setNotice("");
    try {
      if (!notify && (await Notification.requestPermission()) !== "granted") {
        setNotice(t.denied);
        return;
      }
      localStorage.setItem(preference, notify ? "no" : "yes");
      setNotify(!notify);
    } catch (e) {
      setNotice(String(e));
    }
  }

  async function read(id: string) {
    try {
      await client.markInboxRead(id);
      reload((n) => n + 1);
    } catch (e) {
      setNotice(String(e));
    }
  }

  return (
    <>
      <button
        className="w-full flex justify-between items-center px-2 py-1.5 rounded text-xs cursor-pointer hover:bg-current/5"
        onClick={() => {
          reload((n) => n + 1);
          dialog.current?.showModal();
        }}
      >
        {t.title}
        {unread > 0 && (
          <strong className="rounded-full px-2 bg-[var(--accent-soft)] text-[var(--accent)]">{unread}</strong>
        )}
      </button>
      <dialog
        ref={dialog}
        aria-label={t.title}
        className="m-auto w-[540px] max-w-[90vw] max-h-[75vh] rounded-lg bg-[var(--surface)] text-[var(--fg)] text-xs select-text backdrop:bg-black/45"
      >
        <header className="sticky top-0 bg-[var(--surface)] p-4 flex gap-4 items-center">
          <strong className="mr-auto">
            {t.title} · {unread}
          </strong>
          {typeof Notification !== "undefined" && (
            <label className="flex gap-1">
              <input type="checkbox" checked={notify} onChange={() => void toggle()} />
              {t.notify}
            </label>
          )}
          <button className="cursor-pointer" onClick={() => dialog.current?.close()}>
            {t.close}
          </button>
        </header>
        <label className="flex gap-1 px-4 pb-2">
          <input
            type="checkbox"
            checked={quiet}
            onChange={(e) => {
              setQuiet(e.target.checked);
              localStorage.setItem("animus.inbox.quiet", e.target.checked ? "yes" : "no");
            }}
          />
          {locale === "zh"
            ? "22:00–08:00 免打扰，星标角色除外"
            : locale === "ja"
              ? "22:00–08:00 は通知しない（★以外）"
              : "Quiet 22:00–08:00 except starred characters"}
        </label>
        {(error || notice) && (
          <p role="alert" className="px-4 pb-3 text-[var(--danger)]">
            {error || notice}
          </p>
        )}
        {!error && !items.length && <p className="p-6 text-center">{t.empty}</p>}
        {items.map((item) => {
          const sender = characters.find((c) =>
            item.character_uuid
              ? c.character_uuid === item.character_uuid
              : c.character_id === item.character,
          );
          return (
            <article key={item.id} className="p-4 border-t border-[var(--border)]">
              <div className="flex gap-3 mb-2 items-center text-[var(--fg-muted)]">
                <button
                  type="button"
                  className="truncate cursor-pointer"
                  aria-pressed={priority.includes(item.character)}
                  onClick={() => {
                    const next = priority.includes(item.character)
                      ? priority.filter((id) => id !== item.character)
                      : [...priority, item.character];
                    setPriority(next);
                    localStorage.setItem("animus.inbox.priority", JSON.stringify(next));
                  }}
                >
                  {priority.includes(item.character) ? "★" : "☆"} {sender?.display_name ?? item.character}
                </button>
                <time>{new Date(item.time).toLocaleString(locale)}</time>
                {!item.read && (
                  <button
                    onClick={() => void read(item.id)}
                    className="ml-auto text-[var(--accent)] cursor-pointer"
                  >
                    {t.read}
                  </button>
                )}
              </div>
              {sender ? (
                <button
                  className="block w-full text-left cursor-pointer hover:text-[var(--accent)]"
                  onClick={() => {
                    onSelect(sender.character_id);
                    dialog.current?.close();
                    if (!item.read) void read(item.id);
                  }}
                >
                  <span className="block leading-relaxed whitespace-pre-wrap break-words">{item.text}</span>
                  <span className="block mt-2 text-[var(--accent)]">{MESSAGES[locale].openChat} →</span>
                </button>
              ) : (
                <p className="leading-relaxed whitespace-pre-wrap break-words">{item.text}</p>
              )}
            </article>
          );
        })}
      </dialog>
    </>
  );
}
