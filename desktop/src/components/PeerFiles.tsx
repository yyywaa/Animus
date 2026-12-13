import { useEffect, useState } from "react";
import type { AnimusClient, NetworkIdentity, PeerRecord } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: { offer: "留给手机领取", queued: "已保存，等待对方领取", title: "收发文件", send: "发送给", save: "另存", remove: "删除", refresh: "刷新", copy: "复制含地址的连接码", copied: "已复制", done: "对方已接收", confirm: "确认删除收发文件？", limit: "单个文件最大 128 MiB" },
  en: { offer: "Offer for download", queued: "Ready for recipient", title: "Files", send: "Send to", save: "Save", remove: "Delete", refresh: "Refresh", copy: "Copy code with address", copied: "Copied", done: "Received by peer", confirm: "Delete received file?", limit: "128 MiB per file" },
  ja: { offer: "スマホ用に保存", queued: "受取待ち", title: "ファイル", send: "送信先", save: "保存", remove: "削除", refresh: "更新", copy: "アドレス付きコードをコピー", copied: "コピー済み", done: "受信を確認", confirm: "ファイルを削除しますか？", limit: "最大 128 MiB" },
};

type Files = Awaited<ReturnType<AnimusClient["receivedFiles"]>>;

export function PeerFiles({ client, peer, identity, locale }: {
  client: AnimusClient;
  peer: PeerRecord | null;
  identity: NetworkIdentity | null;
  locale: Locale;
}) {
  const t = labels[locale];
  const [files, setFiles] = useState<Files>([]);
  const [file, setFile] = useState<File | null>(null);
  const [status, setStatus] = useState("");
  const [busy, setBusy] = useState(false);
  const [revision, reload] = useState(0);
  useEffect(() => {
    if (peer) return;
    let stale = false;
    void client.receivedFiles().then(rows => {
      if (!stale) setFiles(rows);
    }).catch(e => { if (!stale) setStatus(String(e)); });
    return () => { stale = true; };
  }, [peer, client, revision]);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setStatus("");
    try { await action(); }
    catch (e) { setStatus(String(e)); }
    finally { setBusy(false); }
  }

  async function send(offer: boolean) {
    if (!peer || !file) return;
    if (file.size > 128 * 1024 * 1024) throw new Error(t.limit);
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", await file.arrayBuffer()));
    const digest = Array.from(hash, b => b.toString(16).padStart(2, "0")).join("");
    let offset = 0;
    do {
      const bytes = new Uint8Array(await file.slice(offset, offset + 1048576).arrayBuffer());
      let raw = "";
      for (let i = 0; i < bytes.length; i += 8192) {
        raw += String.fromCharCode(...bytes.subarray(i, i + 8192));
      }
      const { next } = await client.sendFileChunk(peer.peer_id, offer, {
        name: file.name, size: file.size, offset, digest, data: btoa(raw),
      });
      if (!Number.isSafeInteger(next) || next > file.size || (next <= offset && file.size > 0)) {
        throw new Error("Invalid transfer acknowledgement");
      }
      offset = next;
      setStatus(Math.floor(100 * offset / Math.max(1, file.size)) + "%");
    } while (offset < file.size);
    setStatus(offer ? t.queued : t.done);
  }

  async function save(row: Files[number]) {
    const bytes = new Uint8Array(row.size);
    for (let offset = 0; offset < row.size;) {
      const raw = atob(await client.downloadFile(row.id, offset));
      if (!raw.length) throw new Error("Incomplete transfer");
      bytes.set(Uint8Array.from(raw, c => c.charCodeAt(0)), offset);
      offset += raw.length;
    }
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
    if (Array.from(hash, b => b.toString(16).padStart(2, "0")).join("") !== row.digest) {
      throw new Error("SHA-256 mismatch");
    }
    const a = document.createElement("a");
    a.href = URL.createObjectURL(new Blob([bytes], { type: "application/octet-stream" }));
    a.download = row.name;
    a.click();
    window.setTimeout(() => URL.revokeObjectURL(a.href), 30000);
  }

  return <section className="p-4 border-b border-[var(--border)] text-xs text-[var(--fg)] space-y-2">
    {peer ? <div className="flex flex-wrap items-center gap-3">
      <input type="file" className="max-w-[230px]" disabled={busy}
        onChange={e => { setStatus(""); setFile(e.target.files?.[0] ?? null); }} />
      <span className="text-[var(--fg-muted)]">{t.limit}</span>
      <button disabled={busy || !file} onClick={() => void run(() => send(false))}
        className="rounded border border-[var(--border)] px-2 py-1 cursor-pointer disabled:opacity-40">
        {busy ? "…" : t.send + " · " + peer.label}
      </button>
      {(peer.scopes ?? []).includes("file_collect") && <button disabled={busy || !file}
        onClick={() => void run(() => send(true))}
        className="rounded border border-[var(--border)] px-2 py-1 cursor-pointer disabled:opacity-40">
        {t.offer}
      </button>}
    </div> : <>
      <div className="flex gap-4 items-center">
        <strong>{t.title} · {files.length}</strong>
        <button className="cursor-pointer" onClick={() => { setStatus(""); reload(n => n + 1); }}>{t.refresh}</button>
        {identity?.endpoint_addr != null && <button className="ml-auto cursor-pointer" onClick={() => void run(async () => {
          await navigator.clipboard.writeText(JSON.stringify({
            endpoint_id: identity.endpoint_id, endpoint_addr: identity.endpoint_addr,
          }));
          setStatus(t.copied);
        })}>{t.copy}</button>}
      </div>
      <div className="max-h-32 overflow-y-auto">
        {files.map(row => <div key={row.id} className="flex items-center gap-3 py-1">
          <bdi className="truncate max-w-[200px]">{row.name}</bdi>
          <span className="text-[var(--fg-muted)]" title={row.sender}>{row.sender.slice(0, 12)}… · {row.size} B</span>
          <button className="ml-auto cursor-pointer" disabled={busy} onClick={() => void run(() => save(row))}>{t.save}</button>
          <button className="text-[var(--danger)] cursor-pointer" disabled={busy} onClick={() => void run(async () => {
            if (!window.confirm(t.confirm)) return;
            await client.deleteFile(row.id);
            reload(n => n + 1);
          })}>{t.remove}</button>
        </div>)}
      </div>
    </>}
    {status && <p role="status" className="break-all">{status}</p>}
  </section>;
}
