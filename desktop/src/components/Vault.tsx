import { useEffect, useRef, useState } from "react";
import type { AnimusClient } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: { title: "R2 文件与备份", intro: "仅上传选定的工作区文件或备份目录中的 .animus 便携备份。普通文件不会额外加密，同一账本的设备可下载。", select: "选择文件", upload: "上传或续传", download: "下载", waiting: "未完成", refresh: "刷新", empty: "暂无文件", busy: "传输中…", done: "已上传", back: "上一页", next: "下一页" },
  en: { title: "R2 files & backups", intro: "Select a workspace file or a portable .animus archive in backups. Ordinary files have no extra encryption. Other devices sharing this ledger can download them.", select: "Select file", upload: "Upload or resume", download: "Download", waiting: "Incomplete", refresh: "Refresh", empty: "No files yet", busy: "Transferring…", done: "Uploaded", back: "Previous", next: "Next" },
  ja: { title: "R2ファイルとバックアップ", intro: "作業フォルダのファイルまたはバックアップ内の .animus を選択。通常ファイルには追加暗号化はありません。同じ台帳の端末が取得できます。", select: "選択", upload: "送信・再開", download: "取得", waiting: "未完了", refresh: "更新", empty: "ファイルなし", busy: "転送中…", done: "送信済み", back: "前へ", next: "次へ" },
};

export function Vault({ client, locale }: { client: AnimusClient; locale: Locale }) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const [page, setPage] = useState(0);
  const [open, setOpen] = useState(false);
  const [path, select] = useState("");
  const [backups, setBackups] = useState<string[]>([]);
  const [list, setList] = useState<Awaited<ReturnType<AnimusClient["listVault"]>>>([]);
  const [busy, setBusy] = useState(false);
  const [revision, reload] = useState(0);
  const [fail, setFail] = useState("");
  const [message, show] = useState("");
  useEffect(() => {
    if (!open) return;
    let closed = false;
    let timer: number;
    async function load() {
      try {
        const [entries, local] = await Promise.all([client.listVault(page), client.localVaultBackups()]);
        if (!closed) { setList(entries); setBackups(local); setFail(""); }
      } catch (e) {
        if (!closed) setFail(String(e));
      }
      if (!closed && busy) timer = window.setTimeout(load, 2500);
    }
    void load();
    return () => { closed = true; clearTimeout(timer); };
  }, [client, open, page, busy, revision]);

  async function pick() {
    try {
      const [file] = await window.animusDesktop?.pickFiles?.() ?? [];
      if (file) { select(file); show(""); }
    } catch (e) { show(String(e)); }
  }
  async function transfer(id?: string) {
    setBusy(true);
    show("");
    try {
      if (id) {
        show((await client.downloadVault(id)).path);
      } else {
        const sent = await client.uploadVault(path);
        show(t.done + " · " + sent.name);
        select("");
        setPage(0);
      }
    } catch (e) { show(String(e)); }
    finally { setBusy(false); }
  }

  return <>
    <button type="button" className="text-[var(--accent)] cursor-pointer"
      onClick={() => { setOpen(true); dialog.current?.showModal(); }}>{t.title} ↗</button>
    <dialog ref={dialog} aria-label={t.title} onClose={() => { setOpen(false); select(""); }}
      className="m-auto rounded-lg w-[600px] max-w-[90vw] max-h-[80vh] text-xs text-[var(--fg)] bg-[var(--surface)] backdrop:bg-black/45 select-text">
      <header className="p-4 sticky top-0 flex items-center gap-4 bg-[var(--surface)]">
        <strong className="mr-auto">{t.title}</strong>
        <button onClick={() => reload(n => n + 1)}>{t.refresh}</button>
        <button className="text-lg" aria-label="Close" onClick={() => dialog.current?.close()}>×</button>
      </header>
      <fieldset disabled={busy} className="p-4 space-y-3">
        <p className="text-[var(--fg-muted)] leading-relaxed">{t.intro}</p>
        {backups.length > 0 && <select className="rounded border border-[var(--border)] w-full bg-[var(--bg)] p-2"
          value={backups.includes(path) ? path : ""} onChange={e => select(e.target.value)}>
          <option value="">{locale === "zh" ? "选择便携备份" : locale === "ja" ? "バックアップを選択" : "Choose portable backup"}</option>
          {backups.map(file => <option key={file} value={file}>{file.split(/[\\/]/).at(-1)}</option>)}
        </select>}
        <div className="flex items-center gap-3">
          <button className="px-2 py-1 rounded-md border border-[var(--border)]" onClick={() => void pick()}>{t.select}</button>
          <button disabled={!path} className="px-2 py-1 rounded-md bg-[var(--accent-soft)] disabled:opacity-50"
            onClick={() => void transfer()}>{t.upload}</button>
          {busy && <span>{t.busy}</span>}
        </div>
        {path && <p className="break-all font-mono">{path}</p>}
        {fail && <p role="alert" className="break-words text-[var(--danger)]">{fail}</p>}
        {message && <p role="status" className="break-all">{message}</p>}
        {!fail && list.length === 0 && <p>{t.empty}</p>}
        {list.map(row => <article key={row.id} className="flex items-center gap-3 pt-3 border-t border-[var(--border)]">
          <div className="min-w-0 flex-1">
            <bdi className="block truncate">{row.name}</bdi>
            <p className="text-[var(--fg-muted)]">{new Date(row.created).toLocaleString(locale)} · {(row.size / 1048576).toFixed(2)} MiB</p>
            {row.received < row.size && <progress value={row.received} max={row.size} />}
          </div>
          {row.received === row.size ?
            <button className="text-[var(--accent)]" onClick={() => void transfer(row.id)}>{t.download}</button> : t.waiting}
        </article>)}
        <div className="flex gap-4 justify-end">
          {page > 0 && <button onClick={() => setPage(page - 1)}>{t.back}</button>}
          {list.length === 50 && <button onClick={() => setPage(page + 1)}>{t.next}</button>}
        </div>
      </fieldset>
    </dialog>
  </>;
}
