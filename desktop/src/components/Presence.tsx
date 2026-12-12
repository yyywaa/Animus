import { useEffect, useState } from "react";
import type { AnimusClient } from "@animus/client";
import type { Locale } from "../i18n";

const copy = {
  zh: ["在活跃桌面提醒", "只向个人账本报告设备 ID 和活跃时间。90 秒失效，云端离线时保留本机通知。", "当前设备", "无人活跃", "无法同步"],
  en: ["Alert on active desktop", "Share only device ID and activity time with your ledger. Expires after 90s. Local notifications remain available offline.", "Active", "Away", "Sync unavailable"],
  ja: ["使用中の端末で通知", "端末IDと活動時間のみを共有。90秒で期限切れ。オフライン時はローカル通知。", "使用中", "離席", "同期不可"],
};
const key = "animus.presence.enabled";
export function usePresence(client: AnimusClient, locale: Locale, online: boolean) {
  const t = copy[locale];
  const [enabled, enable] = useState(() => localStorage.getItem(key) === "yes");
  const [active, update] = useState<string | null>(null);
  const [failed, fail] = useState(false);
  useEffect(() => {
    const root = document.documentElement;
    delete root.dataset.animusMutedUntil;
    if (!enabled || !online) return;
    let closed = false;
    let busy = false;
    let dirty = document.hasFocus();
    let last = 0;
    async function send() {
      if (busy || closed) return;
      busy = true;
      const claim = dirty && document.hasFocus() && !document.hidden;
      dirty = false;
      last = Date.now();
      try {
        const result = await client.presence(claim ? "active" : "check");
        if (closed) return;
        fail(false);
        update(result.active?.device ?? null);
        if (result.active && result.active.device !== result.here) {
          root.dataset.animusMutedUntil = String(Date.now() + 30000);
        } else delete root.dataset.animusMutedUntil;
      } catch {
        if (!closed) { fail(true); delete root.dataset.animusMutedUntil; }
      } finally { busy = false; }
    }
    function activity(e: Event) {
      if (!e.isTrusted || !document.hasFocus()) return;
      dirty = true;
      if (Date.now() - last > 5000) void send();
    }
    const events = ["focus", "pointerdown", "keydown", "wheel"];
    events.forEach(e => window.addEventListener(e, activity, {passive:true}));
    const timer = window.setInterval(() => void send(), 20000);
    void send();
    return () => {
      closed = true;
      events.forEach(e => window.removeEventListener(e, activity));
      clearInterval(timer);
      delete root.dataset.animusMutedUntil;
    };
  }, [enabled, online, client]);
  return <div className="space-y-1 text-xs">
    <label className="flex items-center gap-2">
      <input type="checkbox" checked={enabled} onChange={e => {
        const next = e.target.checked;
        localStorage.setItem(key, next ? "yes" : "no");
        if (!next) void client.presence("away").catch(() => {});
        enable(next);
      }} />{t[0]}
    </label>
    <p className="text-[var(--fg-muted)]">{t[1]}</p>
    {enabled && <p>{failed || !online ? t[4] : active ? t[2] + " · " + active : t[3]}</p>}
  </div>;
}
