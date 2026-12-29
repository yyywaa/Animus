import { useEffect, useState } from "react";
import type { CharacterConfig } from "@animus/client";
import type { DesktopTool, SharingState } from "../env";
import type { Locale } from "../i18n";

export const sharingLabels = {
  zh: {
    title: "环境共享",
    hint: "授权后，角色可以在后台按需读取本机。本机记住所选范围。关窗、锁屏或休眠会暂停，恢复需确认。全部停止会清除选择。",
    offline: "请使用桌面端启动本机节点。外部节点无法直接读取这台电脑。",
    activity: "空闲时间与电源",
    foreground: "前台应用和窗口标题",
    screenshot: "指定窗口或屏幕",
    clipboard: "剪贴板文字",
    allow: "授权",
    revoke: "撤销",
    pause: "全部暂停",
    resume: "恢复共享",
    stop: "全部停止",
    recent: "本次访问记录",
    shared: "已读取",
    denied: "已拒绝",
    unavailable: "不可用",
    none: "请先创建角色",
    paused: "已暂停",
    active: "已授权",
  },
  en: {
    title: "Desktop sharing",
    hint: "Authorized characters can request data in the background. Selections stay on this device. Closing, locking or sleeping pauses sharing until you confirm. Stop all clears selections.",
    offline: "Start the local node from the desktop app to share this computer.",
    activity: "Idle time and power",
    foreground: "Active app and title",
    screenshot: "Selected window or display",
    clipboard: "Clipboard text",
    allow: "Allow",
    revoke: "Revoke",
    pause: "Pause all",
    resume: "Resume",
    stop: "Stop all",
    recent: "Session activity",
    shared: "Shared",
    denied: "Denied",
    unavailable: "Unavailable",
    none: "Create a character first",
    paused: "Paused",
    active: "Allowed",
  },
  ja: {
    title: "環境共有",
    hint: "許可したキャラクターはバックグラウンドでも取得できます。選択は端末に保存されます。ウィンドウを閉じるときやロック時、スリープ時に一時停止し、再開には確認が必要です。すべて停止すると選択が消えます。",
    offline: "デスクトップアプリからローカルノードを起動してください。",
    activity: "待機時間と電源",
    foreground: "アプリとウィンドウ名",
    screenshot: "選択した画面・ウィンドウ",
    clipboard: "クリップボードの文字",
    allow: "許可",
    revoke: "解除",
    pause: "すべて一時停止",
    resume: "再開",
    stop: "すべて停止",
    recent: "アクセス履歴",
    shared: "共有済み",
    denied: "拒否",
    unavailable: "利用不可",
    none: "キャラクターを作成してください",
    paused: "停止中",
    active: "許可済み",
  },
};

export function Sharing({
  characters,
  selected,
  locale,
}: {
  characters: CharacterConfig[];
  selected?: string;
  locale: Locale;
}) {
  const bridge = window.animusDesktop;
  const t = sharingLabels[locale];
  const [state, setState] = useState<SharingState>();
  const [choice, choose] = useState(selected);
  const actor =
    characters.find((c) => c.character_uuid === choice)?.character_uuid ?? characters[0]?.character_uuid;
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (!bridge?.sharing) return;
    const unsubscribe = bridge.onSharingChanged(setState);
    void bridge
      .sharing("state")
      .then(setState)
      .catch((e) => setError(String(e)));
    return unsubscribe;
  }, [bridge]);
  async function change(action: "grant" | "revoke" | "pause" | "resume" | "stop", tool?: DesktopTool) {
    if (!bridge) return;
    setBusy(true);
    setError("");
    try {
      setState(await bridge.sharing(action, actor, tool));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  const tools: Record<DesktopTool, string> = {
    "device.activity": t.activity,
    "device.foreground": t.foreground,
    "device.screenshot": t.screenshot,
    "device.clipboard": t.clipboard,
  };
  const button =
    "px-2 py-1.5 cursor-pointer rounded-md bg-[var(--accent-soft)] text-[var(--fg)] disabled:opacity-50";
  return (
    <section className="space-y-3">
      {error && (
        <p role="alert" className="text-[var(--danger)]">
          {error}
        </p>
      )}
      <p className="leading-relaxed text-[var(--fg-muted)]">{state?.connected ? t.hint : t.offline}</p>
      {state && state.grants.length > 0 && (
        <div className="flex gap-2 items-center">
          <strong className="mr-auto">
            {state.paused ? t.paused : t.active} · {state.grants.length}
          </strong>
          <button className={button} onClick={() => void change(state.paused ? "resume" : "pause")}>
            {state.paused ? t.resume : t.pause}
          </button>
          <button className={button} onClick={() => void change("stop")}>
            {t.stop}
          </button>
        </div>
      )}
      {state?.connected &&
        (characters.length ? (
          <>
            <select
              className="w-full rounded border border-[var(--border)] bg-[var(--surface)] p-2"
              value={actor}
              onChange={(e) => choose(e.target.value)}
            >
              {characters.map((c) => (
                <option key={c.character_id} value={c.character_uuid} disabled={!c.character_uuid}>
                  {c.display_name} · {c.character_id}
                </option>
              ))}
            </select>
            <div>
              {(Object.keys(tools) as DesktopTool[]).map((tool) => {
                const grant = state.grants.find((g) => g.actor === actor && g.tool === tool);
                const available = tool !== "device.foreground" || bridge?.platform === "darwin";
                return (
                  <div key={tool} className="flex items-center gap-2 py-2 border-b border-[var(--border)]">
                    <div className="flex-1 min-w-0">
                      {tools[tool]}
                      {grant?.source && (
                        <div className="truncate text-[var(--fg-muted)]">{grant.source.name}</div>
                      )}
                    </div>
                    <button
                      className={button}
                      disabled={busy || !actor || !available}
                      onClick={() => void change(grant ? "revoke" : "grant", tool)}
                    >
                      {!available ? t.unavailable : grant ? t.revoke : t.allow}
                    </button>
                  </div>
                );
              })}
            </div>
          </>
        ) : (
          <p>{t.none}</p>
        ))}
      {state && state.log.length > 0 && (
        <>
          <strong>{t.recent}</strong>
          <ol>
            {state.log.map((entry, i) => (
              <li key={i} className="py-1 flex gap-2 text-[11px]">
                <time>{new Date(entry.time).toLocaleTimeString(locale)}</time>
                <span className="truncate">
                  {characters.find((c) => c.character_uuid === entry.actor)?.display_name ?? entry.actor}
                </span>
                <span className="shrink-0">{tools[entry.tool]}</span>
                <span className="ml-auto shrink-0">{t[entry.status]}</span>
              </li>
            ))}
          </ol>
        </>
      )}
    </section>
  );
}
