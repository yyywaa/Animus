import { useState } from "react";
import type { AnimusClient } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: { title: "加密备份与恢复", make: "创建便携备份", recover: "验证与恢复", hint: "便携文件使用独立口令。请将 .animus 文件和口令分开保管。", location: "备份目录 · 可将其他设备的 .animus 文件复制到这里", local: "本机自动备份依赖原节点的 backup.key。", verify: "验证备份", restore: "恢复到新目录", password: "口令", repeat: "再次输入口令", rule: "至少 12 个字符，两次输入须一致。", next: "原目录未变。检查恢复内容后，用 ANIMUS_DATA_DIR 指向新目录，重新配置凭据和配对。", refresh: "刷新", files: "个文件通过校验", none: "暂无备份" },
  en: { title: "Encrypted recovery", make: "Create portable backup", recover: "Verify and restore", hint: "Store your .animus archive and its passphrase separately.", location: "Backup directory · Copy .animus archives here to import", local: "Automatic backups require this node’s backup.key.", verify: "Verify archive", restore: "Restore to a new folder", password: "Passphrase", repeat: "Repeat passphrase", rule: "Enter the same passphrase twice, at least 12 characters.", next: "Original data unchanged. Review the new folder, set ANIMUS_DATA_DIR to it, then configure credentials and peers.", refresh: "Refresh", files: "files verified", none: "No archives yet" },
  ja: { title: "暗号化バックアップと復元", make: "移行用バックアップを作成", recover: "確認と復元", hint: ".animus ファイルとパスフレーズは別々に保管してください。", location: "他の端末の .animus ファイルをここにコピー", local: "自動バックアップには元の backup.key が必要です。", verify: "確認", restore: "新しいフォルダに復元", password: "パスフレーズ", repeat: "再入力", rule: "12文字以上の同じパスフレーズを2回入力してください。", next: "元データは変更されません。確認後、ANIMUS_DATA_DIR に新しい場所を指定し、認証情報とペアリングを再設定してください。", refresh: "更新", files: "件を確認", none: "バックアップなし" },
};

export function Recovery({ client, locale }: { client: AnimusClient; locale: Locale }) {
  const t = labels[locale];
  const [create, creating] = useState(false);
  const [index, setIndex] = useState<{ names: string[]; directory: string }>();
  const [name, choose] = useState("");
  const [password, setPassword] = useState("");
  const [confirm, repeat] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [result, show] = useState("");
  const [verified, verify] = useState(false);
  const field = "w-full rounded p-2 bg-[var(--bg)] border border-[var(--border)]";
  function reset() {
    setPassword(""); repeat(""); verify(false); show(""); setError("");
  }
  async function refresh() {
    reset();
    try {
      const list = await client.listArchives();
      setIndex(list);
      choose(list.names[0] ?? "");
    } catch (e) { setError(String(e)); }
  }
  async function submit() {
    setError("");
    setBusy(true);
    try {
      if (create) {
        if (password !== confirm || Array.from(password).length < 12) throw new Error(t.rule);
        const file = await client.createPortableArchive(password);
        await refresh();
        choose(file.name);
        creating(false);
        show(file.name);
      } else {
        const report = await client.recoverArchive(name, name.endsWith(".auto") ? undefined : password, !verified);
        show(report.directory ? report.directory + "\n" + t.next : report.files + " " + t.files + " · " + report.bytes + " B");
        verify(!report.directory);
        if (report.directory) setPassword("");
      }
    } catch (e) { setError(String(e)); verify(false); show(""); }
    finally { setBusy(false); }
  }
  return <details onToggle={e => { if (e.currentTarget.open) void refresh(); else reset(); }}>
    <summary className="py-1 cursor-pointer font-semibold">{t.title}</summary>
    <fieldset disabled={busy} className="space-y-2 py-2 disabled:opacity-60">
      <div className="flex gap-3">
        {[false, true].map(mode => <button type="button" key={String(mode)}
          className="cursor-pointer rounded px-2 py-1 aria-pressed:bg-[var(--accent-soft)]"
          aria-pressed={mode === create} onClick={() => { reset(); creating(mode); }}>{mode ? t.make : t.recover}</button>)}
      </div>
      {index && <p className="text-[var(--fg-muted)] break-all select-text">{t.location}<br />{index.directory}</p>}
      {!create && <div className="flex gap-1">
        <select className={field + " min-w-0"} value={name} onChange={e => { reset(); choose(e.target.value); }}>
          {!index?.names.length && <option value="">{t.none}</option>}
          {index?.names.map(file => <option key={file} value={file}>{file}</option>)}
        </select>
        <button type="button" className="shrink-0 cursor-pointer" onClick={() => void refresh()}>{t.refresh}</button>
      </div>}
      {create && <p>{t.hint}</p>}
      {(create || name.endsWith(".animus")) && <input className={field} type="password" placeholder={t.password} aria-label={t.password}
        autoComplete="off" value={password} onChange={e => { verify(false); setPassword(e.target.value); show(""); }} />}
      {create && <input className={field} type="password" value={confirm} onChange={e => repeat(e.target.value)}
        autoComplete="off" placeholder={t.repeat} aria-label={t.repeat} />}
      {!create && name.endsWith(".auto") && <p>{t.local}</p>}
      <button type="button" disabled={!create && !name} onClick={() => void submit()}
        className="rounded-md px-3 py-2 cursor-pointer bg-[var(--accent-soft)] disabled:opacity-50">
        {busy ? "…" : create ? t.make : verified ? t.restore : t.verify}
      </button>
      {error && <p className="break-all text-[var(--danger)]" role="alert">{error}</p>}
      {result && <p className="break-words whitespace-pre-wrap select-text" role="status">{result}</p>}
    </fieldset>
  </details>;
}
