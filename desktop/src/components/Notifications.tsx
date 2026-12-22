import { useCallback, useEffect, useRef, useState } from "react";
import type { AnimusClient, CharacterConfig } from "@animus/client";
import type { Locale } from "../i18n";
import type { ChatTurnItem } from "./ChatPane";

const labels = {
  zh: {
    title: "通知",
    notify: "桌面通知",
    quiet: "22:00–08:00 免打扰",
    except: "以下角色可以在免打扰期间通知你",
    new: "收到了新的主动消息",
    denied: "请在系统设置中允许通知",
  },
  en: {
    title: "Notifications",
    notify: "Desktop notifications",
    quiet: "Quiet hours 22:00–08:00",
    except: "Allow these characters during quiet hours",
    new: "New proactive reply",
    denied: "Allow notifications in system settings",
  },
  ja: {
    title: "通知",
    notify: "デスクトップ通知",
    quiet: "22:00–08:00 は通知しない",
    except: "この時間帯も通知するキャラクター",
    new: "新しいメッセージがあります",
    denied: "通知を許可してください",
  },
};
type Items = Awaited<ReturnType<AnimusClient["listInbox"]>>;
const preference = "animus.inbox.notify";

function priorityIds(): string[] {
  try {
    const saved = JSON.parse(localStorage.getItem("animus.inbox.priority") ?? "[]");
    return Array.isArray(saved) ? saved.filter((id) => typeof id === "string") : [];
  } catch {
    return [];
  }
}

export function NotificationSettings({
  characters,
  locale,
}: {
  characters: CharacterConfig[];
  locale: Locale;
}) {
  const t = labels[locale];
  const [notify, setNotify] = useState(() => localStorage.getItem(preference) === "yes");
  const [quiet, setQuiet] = useState(() => localStorage.getItem("animus.inbox.quiet") === "yes");
  const [priority, setPriority] = useState(priorityIds);
  const [notice, setNotice] = useState("");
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
  return (
    <section className="space-y-4">
      <label className="flex gap-2">
        <input
          type="checkbox"
          disabled={typeof Notification === "undefined"}
          checked={notify}
          onChange={() => void toggle()}
        />
        {t.notify}
      </label>
      {notice && <p role="alert">{notice}</p>}
      <label className="flex gap-2">
        <input
          type="checkbox"
          checked={quiet}
          onChange={(e) => {
            setQuiet(e.target.checked);
            localStorage.setItem("animus.inbox.quiet", e.target.checked ? "yes" : "no");
          }}
        />
        {t.quiet}
      </label>
      {quiet && (
        <fieldset className="space-y-2">
          <legend className="text-[var(--fg-muted)]">{t.except}</legend>
          {characters.map((c) => (
            <label className="flex gap-2" key={c.character_id}>
              <input
                type="checkbox"
                checked={priority.includes(c.character_id)}
                onChange={(e) => {
                  const next = e.target.checked
                    ? [...priority, c.character_id]
                    : priority.filter((id) => id !== c.character_id);
                  setPriority(next);
                  localStorage.setItem("animus.inbox.priority", JSON.stringify(next));
                }}
              />
              {c.display_name}
            </label>
          ))}
        </fieldset>
      )}
    </section>
  );
}

function belongs(row: Items[number], character: CharacterConfig) {
  return row.character_uuid
    ? row.character_uuid === character.character_uuid
    : row.character === character.character_id;
}

// Preserve ledger order and never write remote messages into the active experience.
export function withProactiveMessages(items: ChatTurnItem[], rows: Items, character: CharacterConfig | null) {
  if (!character || !rows.length) return items;
  const result = items.slice();
  const shown = new Set(items.flatMap((item) => item.eventIds));
  for (const row of rows.slice().reverse()) {
    if (!belongs(row, character) || shown.has(row.id)) continue;
    const index = result.findIndex((item) => (item.time ?? Infinity) > row.time);
    result.splice(index < 0 ? result.length : index, 0, {
      id: row.id,
      eventIds: [],
      role: "assistant",
      text: row.text,
      time: row.time,
    });
    shown.add(row.id);
  }
  const unread = new Set(rows.filter((r) => !r.read && belongs(r, character)).map((r) => r.id));
  return result.map((item) => {
    if (item.role === "divider") return item;
    const id = item.eventIds[0] ?? item.id;
    return !item.revoked && item.text && unread.has(id) ? { ...item, unreadId: id } : item;
  });
}

export function useProactiveMessages(client: AnimusClient, online: boolean, locale: Locale) {
  const [rows, setRows] = useState<Items>([]);
  const seen = useRef<Set<string> | null>(null);
  const reading = useRef(new Set<string>());
  useEffect(() => {
    if (!online) return;
    let cancelled = false;
    let timer: number;
    async function load() {
      try {
        const items = await client.listInbox();
        if (cancelled) return;
        const hour = new Date().getHours();
        const quiet = localStorage.getItem("animus.inbox.quiet") === "yes" && (hour >= 22 || hour < 8);
        const priority = priorityIds();
        const fresh =
          seen.current &&
          items.some(
            (row) => !row.read && !seen.current!.has(row.id) && (!quiet || priority.includes(row.character)),
          );
        seen.current = new Set(items.map((row) => row.id));
        setRows(items);
        if (
          fresh &&
          localStorage.getItem(preference) === "yes" &&
          !(Number(document.documentElement.dataset.animusMutedUntil) > Date.now()) &&
          typeof Notification !== "undefined" &&
          Notification.permission === "granted"
        ) {
          new Notification("Animus", { body: labels[locale].new, tag: "animus-inbox" });
        }
      } catch {
        /* Keep the last snapshot through reconnects. */
      }
      if (!cancelled) timer = window.setTimeout(load, 15000);
    }
    void load();
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [client, online, locale]);
  function unreadBadge(character: CharacterConfig) {
    const count = rows.filter((row) => !row.read && belongs(row, character)).length;
    return count ? (
      <strong className="float-right ml-1 shrink-0 rounded-full px-1.5 text-[11px] bg-[var(--accent-soft)] text-[var(--fg)]">
        {count}
      </strong>
    ) : null;
  }
  const read = useCallback(
    async (id: string) => {
      if (reading.current.has(id)) return;
      reading.current.add(id);
      try {
        if (await client.markInboxRead(id))
          setRows((prev) => prev.map((row) => (row.id === id ? { ...row, read: true } : row)));
      } catch {
        /* Retry on the next visible snapshot. */
      } finally {
        reading.current.delete(id);
      }
    },
    [client],
  );
  return { rows, unreadBadge, read };
}

export function useVisibleReceipts(items: ChatTurnItem[], read: (id: string) => void) {
  const unread = items.filter((item) => item.unreadId);
  useEffect(() => {
    if (!unread.length) return;
    const observer = new IntersectionObserver((entries) => {
      if (!document.hasFocus() || document.hidden || document.querySelector("dialog[open]")) return;
      for (const { target, isIntersecting, intersectionRect: rect } of entries) {
        const id = target.getAttribute("data-unread");
        if (!id || !isIntersecting || rect.height < 1) continue;
        const top = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
        if (top && target.contains(top)) read(id);
      }
    });
    function observe() {
      observer.disconnect();
      document.querySelectorAll("main [data-unread]").forEach((el) => observer.observe(el));
    }
    observe();
    window.addEventListener("focus", observe);
    document.addEventListener("close", observe, true);
    return () => {
      observer.disconnect();
      window.removeEventListener("focus", observe);
      document.removeEventListener("close", observe, true);
    };
  }, [items, read]);
}
export { labels as notificationLabels };
