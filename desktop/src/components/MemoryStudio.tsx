import { useRef, useState } from "react";
import type { AnimusClient, MemoryLayerName } from "@animus/client";
import type { Locale } from "../i18n";

type Versions = Awaited<ReturnType<AnimusClient["memoryHistory"]>>;
const layers: MemoryLayerName[] = ["soul", "user_long_term", "user_recent"];
const labels = {
  zh: { title: "管理记忆", soul: "人格", user_long_term: "长期", user_recent: "近期", history: "历史版本", edit: "当前版本", protect: "锁定本层，禁止自动改写", save: "保存为新版本", clear: "清空并锁定", restore: "恢复此版本", close: "关闭", reload: "重新加载", empty: "暂无版本", sources: "本次整理参考的经历", discard: "放弃未保存的修改？", forget: "确认清空当前记忆并锁定本层？原始经历、历史版本和备份仍保留。", rollback: "将此内容和锁定状态保存为最新版本？", conflict: "记忆已变更。请复制你的草稿并重新加载。", manual: "手动", agent_tool: "角色", dreaming: "整理", conflict_fix: "冲突合并" },
  en: { title: "Manage memory", soul: "Soul", user_long_term: "Long-term", user_recent: "Recent", history: "History", edit: "Current", protect: "Block automatic updates", save: "Save new version", clear: "Clear and lock", restore: "Restore version", close: "Close", reload: "Reload", empty: "No versions yet", sources: "Inputs to this consolidation", discard: "Discard unsaved edits?", forget: "Clear this layer and lock it? Experiences, versions and backups are retained.", rollback: "Restore content and protection as a new version?", conflict: "Memory changed. Copy your draft before reloading.", manual: "Manual", agent_tool: "Agent", dreaming: "Dreaming", conflict_fix: "Merge" },
  ja: { title: "記憶を管理", soul: "人格", user_long_term: "長期", user_recent: "短期", history: "履歴", edit: "現在", protect: "自動変更を禁止", save: "新しい版を保存", clear: "消去してロック", restore: "この版に戻す", close: "閉じる", reload: "再読み込み", empty: "履歴なし", sources: "整理に使用した記録", discard: "編集を破棄しますか？", forget: "この層を消去してロックしますか？履歴、元の記録、バックアップは残ります。", rollback: "内容とロック状態を新しい版として復元しますか？", conflict: "記憶が変更されました。下書きをコピーして再読み込みしてください。", manual: "手動", agent_tool: "エージェント", dreaming: "整理", conflict_fix: "統合" },
};

export function MemoryStudio({ id, name, client, locale }: {
  id: string; name: string; client: AnimusClient; locale: Locale;
}) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const [layer, setLayer] = useState<MemoryLayerName>("user_recent");
  const [history, setHistory] = useState<Versions>([]);
  const [draft, edit] = useState("");
  const [locked, lock] = useState(false);
  const [compare, pick] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [ready, setReady] = useState(false);
  const versions = history.filter(v => v.layer === layer);
  const latest = versions[0];
  const previous = versions.find(v => v.id === compare);
  const dirty = draft !== (latest?.content ?? "") || locked !== (latest?.locked ?? false);
  const canLeave = () => !busy && (!dirty || window.confirm(t.discard));

  function select(next: MemoryLayerName, rows: Versions) {
    const versions = rows.filter(v => v.layer === next);
    setLayer(next);
    edit(versions[0]?.content ?? "");
    lock(versions[0]?.locked ?? false);
    pick(versions[1]?.id ?? versions[0]?.id ?? "");
  }

  async function load() {
    setBusy(true);
    setError("");
    setReady(false);
    try {
      const rows = await client.memoryHistory(id);
      setHistory(rows);
      select(layer, rows);
      setReady(true);
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  async function save(content: string, protect: boolean) {
    setBusy(true);
    setError("");
    try {
      await client.updateMemoryLayer(id, layer, content, {
        expected_revision: latest?.revision ?? 0, locked: protect,
      });
      await load();
    } catch (e) { setError(String(e).includes("(409)") ? t.conflict : String(e)); }
    finally { setBusy(false); }
  }

  return <>
    <button type="button" className="cursor-pointer text-[var(--accent)] hover:underline"
      onClick={() => { dialog.current?.showModal(); void load(); }}>{t.title} ↗</button>
    <dialog ref={dialog} aria-label={t.title} onCancel={e => { if (!canLeave()) e.preventDefault(); }}
      className="m-auto w-[780px] max-w-[92vw] max-h-[84vh] rounded-xl bg-[var(--surface)] text-[var(--fg)] text-xs font-sans select-text backdrop:bg-black/45">
      <header className="p-4 flex gap-4 items-center border-b border-[var(--border)]">
        <strong className="mr-auto">{name} · {t.title}</strong>
        <button type="button" disabled={busy} onClick={() => canLeave() && void load()}>{t.reload}</button>
        <button type="button" disabled={busy} onClick={() => canLeave() && dialog.current?.close()}>{t.close}</button>
      </header>
      {error && <p className="px-4 pt-3 text-[var(--danger)]" role="alert">{error}</p>}
      <fieldset disabled={busy || !ready} className="p-4 space-y-4 disabled:opacity-60">
        <nav className="flex gap-2">
          {layers.map(l => <button key={l} type="button" aria-pressed={layer === l}
            className="cursor-pointer rounded-md px-3 py-1.5 aria-pressed:bg-[var(--accent-soft)] aria-pressed:text-[var(--accent)]"
            onClick={() => { if (l !== layer && canLeave()) select(l, history); }}>{t[l]}</button>)}
        </nav>
        {ready && <div className="grid grid-cols-2 gap-4">
          <div className="space-y-3">
            <div className="h-7 flex items-center font-semibold">{t.edit} · r{latest?.revision ?? 0}</div>
            <textarea aria-label={t.edit} value={draft} onChange={e => edit(e.target.value)}
              className="w-full h-60 resize-none rounded-lg p-3 bg-[var(--bg)] border border-[var(--border)] leading-relaxed" />
            <label className="flex gap-2"><input type="checkbox" checked={locked} onChange={e => lock(e.target.checked)} />{t.protect}</label>
            <div className="flex items-center justify-between gap-3">
              <button type="button" disabled={!dirty} className="rounded px-3 py-2 bg-[var(--accent-soft)] text-[var(--accent)] disabled:opacity-40"
                onClick={() => void save(draft, locked)}>{t.save}</button>
              <button type="button" className="text-[var(--danger)]" onClick={() => window.confirm(t.forget) && void save("", true)}>{t.clear}</button>
            </div>
          </div>
          <div className="space-y-3">
            <select aria-label={t.history} className="h-7 w-full bg-[var(--bg)] rounded" value={compare} onChange={e => pick(e.target.value)}>
              {!versions.length && <option>{t.empty}</option>}
              {versions.map(v => <option key={v.id} value={v.id}>r{v.revision} · {t[v.source]} · {new Date(v.time).toLocaleString(locale)}</option>)}
            </select>
            <div className="h-60 overflow-y-auto whitespace-pre-wrap break-words p-3 rounded-lg bg-[var(--surface-muted)] leading-relaxed">
              {previous?.content}
            </div>
            {previous && <>
              <div className="flex gap-2 items-center justify-between">
                <span className="truncate text-[var(--fg-muted)]">{previous.device}{previous.locked ? " · 🔒" : ""}</span>
                <button type="button" disabled={previous.id === latest?.id || dirty} className="shrink-0 disabled:opacity-40"
                  onClick={() => window.confirm(t.rollback) && void save(previous.content, previous.locked)}>{t.restore}</button>
              </div>
              {previous.evidence.length > 0 && <details>
                <summary className="cursor-pointer">{t.sources} · {previous.evidence.length}</summary>
                {previous.evidence.map(item => <div key={item.event_id} className="border-t border-[var(--border)] space-y-1 py-2">
                  <strong>{item.title ?? item.experience_id.slice(0, 8)}</strong>
                  <time className="ml-2">{new Date(item.time).toLocaleString(locale)}</time>
                  <p className="whitespace-pre-wrap break-words">{item.text}</p>
                </div>)}
              </details>}
            </>}
          </div>
        </div>}
      </fieldset>
    </dialog>
  </>;
}
