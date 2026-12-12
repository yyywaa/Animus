import { useRef, useState } from "react";
import type { AnimusClient, CharacterConfig } from "@animus/client";
import type { Locale } from "../i18n";
type Profile = {name: string; kind: string; target: string};
const labels = {
  zh: ["通信", "读取最近记录", "为所选消息拟稿", "确认发送", "创建日程", "关闭", "标题", "正文或日程主题", "请导入 channels 插件并设置 profiles。", "已提交", "选中外部消息后点击拟稿，会将这条消息交给所选角色的模型。", "发送到以下目标？"],
  en: ["Channels","Read recent","Draft reply","Send","Create event","Close","Subject","Body or event summary","Import channels and configure profiles.","Submitted","Drafting shares the selected message with the character's model.","Send to this destination?"],
  ja: ["通信","履歴を取得","返信の下書き","送信","予定を作成","閉じる","件名","本文または予定","channels プラグインを設定してください。","送信済み","選択した内容をモデルに渡して下書きを作成します。","送信しますか？"],
};
const field = "w-full rounded-md bg-[var(--bg)] px-2 py-2 border border-[var(--border)]";
const button = "rounded px-3 py-2 bg-[var(--accent-soft)] text-[var(--accent)] cursor-pointer disabled:opacity-40";

export function Channels({ client, characters, locale }: {
  client: AnimusClient; characters: CharacterConfig[]; locale: Locale;
}) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const [profiles, setProfiles] = useState<Profile[]>([]);
  const [selected, select] = useState("");
  const [role, choose] = useState(characters[0]?.character_id ?? "");
  const [rows, list] = useState<string[]>([]);
  const [index, pick] = useState(-1);
  const [busy, wait] = useState(false);
  const [error, fail] = useState("");
  const [text, edit] = useState("");
  const [subject, title] = useState("");
  const [start, from] = useState("");
  const [end, until] = useState("");
  const p = profiles.find(row => row.name === selected);
  const calendar = p?.kind === "calendar";
  function change(name: string) {
    select(name); list([]); pick(-1); edit(""); title(""); from(""); until(""); fail("");
  }
  async function run(action: () => Promise<void>) {
    fail(""); wait(true);
    try { await action(); } catch (e) { fail(String(e)); } finally { wait(false); }
  }
  function open() {
    dialog.current?.showModal(); setProfiles([]); change("");
    void run(async () => {
      const data = await client.channel<Profile[]>("profiles");
      setProfiles(data); change(data[0]?.name ?? "");
    });
  }
  async function deliver() {
    if (!p || !window.confirm([t[11], p.kind, p.target, subject, start, end, text].filter(Boolean).join("\n"))) return;
    const args = {name: selected, target: p.target, subject, text,
      start: start ? new Date(start).toISOString() : null, end: end ? new Date(end).toISOString() : null};
    await client.channel("send", args, true);
    edit(""); fail(t[9]!);
  }
  return <>
    <button type="button" className={button} onClick={open}>{t[0]}</button>
    <dialog ref={dialog} aria-label={t[0]} className="m-auto p-4 rounded-lg w-[610px] max-w-[94vw] max-h-[86vh] text-xs bg-[var(--surface)] text-[var(--fg)] backdrop:bg-black/45 select-text">
      <header className="flex items-center justify-between"><strong>{t[0]}</strong><button onClick={() => dialog.current?.close()}>{t[5]}</button></header>
      <fieldset disabled={busy} className="space-y-3 mt-4">
        {error && <p role="status" className="break-words">{error}</p>}
        {busy && <p>…</p>}
        {!p && !busy && <p>{t[8]}</p>}
        {p && <>
          <select className={field} value={selected} onChange={e => change(e.target.value)}>
            {profiles.map(row => <option key={row.name} value={row.name}>{row.name} · {row.kind}</option>)}
          </select>
          <p className="break-all">{p.target}</p>
          <button className={button} onClick={() => void run(async () => {
            pick(-1); list(await client.channel<string[]>("read", {name:selected}));
          })}>{t[1]}</button>
          <div className="max-h-48 overflow-y-auto space-y-1">
            {rows.map((row,i) => <button key={i} className="w-full text-left whitespace-pre-wrap break-words p-2 rounded aria-pressed:bg-[var(--accent-soft)]"
              onClick={() => pick(i)} aria-pressed={i === index}>{row}</button>)}
          </div>
          {!calendar && index >= 0 && <>
            <p>{t[10]}</p>
            <div className="flex gap-2">
              <select className={field} value={role} onChange={e => choose(e.target.value)}>
                {characters.map(ch => <option key={ch.character_id} value={ch.character_id}>{ch.display_name}</option>)}
              </select>
              <button disabled={!role} className={button+" shrink-0"} onClick={() => void run(async () => {
                const draft = await client.channel<{draft:string}>("draft", {character: role, text:rows[index]});
                edit(draft.draft);
              })}>{t[2]}</button>
            </div>
          </>}
          {p.kind === "mail" && <input className={field} placeholder={t[6]} value={subject} onChange={e => title(e.target.value)} />}
          {calendar && <div className="flex gap-2">
            <input className={field} type="datetime-local" value={start} onChange={e => from(e.target.value)} />
            <input className={field} type="datetime-local" value={end} onChange={e => until(e.target.value)} />
          </div>}
          <textarea className={field} rows={5} maxLength={4000} placeholder={t[7]} value={text} onChange={e => edit(e.target.value)} />
          <button className={button} disabled={!text.trim() || (calendar && (!start || end <= start))}
            onClick={() => void run(deliver)}>{calendar ? t[4] : t[3]}</button>
        </>}
      </fieldset>
    </dialog>
  </>;
}
