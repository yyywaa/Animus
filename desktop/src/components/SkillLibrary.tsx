import { useRef, useState } from "react";
import type { AnimusClient, ExperienceSummary } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: { name: "技能库", learn: "提炼草稿", source: "选择成功的经历", review: "只提取本机可见对话。请核对草稿并移除隐私信息，确认后才会保存。", title: "技能名称", guide: "适用场景、步骤与验证方法", save: "确认保存", retire: "停用", task: "输入要复用此技能的新任务", use: "发送任务", confirm: "停用后不能再调用，原始经历和事件仍然保留。继续吗？", close: "关闭", reuse: "请先用 skill.read 读取以下已审核的技能，再处理任务。", empty: "此角色暂无已审核的技能" },
  en: { name: "Skills", learn: "Draft method", source: "Choose a successful experience", review: "Uses locally available dialogue. Review the draft and remove private details before saving.", title: "Skill name", guide: "When to use it, steps and verification", save: "Approve and save", retire: "Retire", task: "New task using this method", use: "Send task", confirm: "Retire this method? The original experience and event history remain.", close: "Close", reuse: "Use skill.read to read this approved procedure before working on the task.", empty: "No approved skills for this character" },
  ja: { name: "スキル", learn: "下書き作成", source: "成功した記録を選択", review: "端末上の対話のみ使用します。保存前に内容を確認して機密情報を削除してください。", title: "スキル名", guide: "適用条件、手順と確認方法", save: "承認して保存", retire: "無効化", task: "この手順で行うタスク", use: "送信", confirm: "無効にしますか？元の記録は残ります。", close: "閉じる", reuse: "まず skill.read で承認済みスキルを参照してください。", empty: "承認済みのスキルなし" },
};
const field = "w-full bg-[var(--bg)] text-[var(--fg)] border border-[var(--border)] p-2 rounded";
const action = "shrink-0 px-3 py-2 rounded-md bg-[var(--accent-soft)] text-[var(--accent)] disabled:opacity-40 cursor-pointer";
type Skills = Awaited<ReturnType<AnimusClient["listSkills"]>>;

export function SkillLibrary({ client, id, locale, streaming, send }: {
  client: AnimusClient; id: string; locale: Locale; streaming: boolean; send: (text: string) => void;
}) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const [skills, setSkills] = useState<Skills>([]);
  const [sources, setSources] = useState<ExperienceSummary[]>([]);
  const [source, choose] = useState("");
  const [title, setTitle] = useState("");
  const [guide, setGuide] = useState("");
  const [tasks, edit] = useState<Record<string,string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  async function run(fn: () => Promise<void>) {
    setBusy(true); setError("");
    try { await fn(); } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  function select(value: string) {
    choose(value); setTitle(""); setGuide("");
  }

  async function load() {
    const [rows, directory] = await Promise.all([client.listSkills(id), client.listExperiences(id)]);
    setSkills(rows); setSources(directory);
  }

  return <>
    <button type="button" className="text-xs text-[var(--accent)] cursor-pointer py-1"
      onClick={() => { dialog.current?.showModal(); void run(load); }}>{t.name} ↗</button>
    <dialog ref={dialog} aria-label={t.name} className="m-auto w-[620px] max-w-[92vw] max-h-[80vh] rounded-xl bg-[var(--surface)] text-[var(--fg)] text-xs select-text backdrop:bg-black/45">
      <header className="flex items-center justify-between sticky top-0 bg-[var(--surface)] p-4">
        <strong>{t.name} · {id}</strong>
        <button type="button" onClick={() => dialog.current?.close()}>{t.close}</button>
      </header>
      <fieldset className="px-4 pb-4 space-y-3" disabled={busy}>
        <p className="text-[var(--fg-muted)]">{t.review}</p>
        <div className="flex items-center gap-2">
          <select className={field + " min-w-0"} aria-label={t.source} value={source} onChange={e => select(e.target.value)}>
            <option value="">{t.source}</option>
            {sources.map(s => <option key={s.experience_id} value={s.experience_id}>
              {s.title || s.experience_id.slice(0, 8)} · {new Date(s.last_active_at).toLocaleString(locale)}
            </option>)}
          </select>
          <button type="button" className={action} disabled={!source || !!guide}
            onClick={() => void run(async () => {
              const draft = await client.learnSkill(id, source);
              setTitle(draft.title); setGuide(draft.guide);
            })}>{busy ? "…" : t.learn}</button>
        </div>
        {source && <>
          <input className={field} maxLength={80} placeholder={t.title} value={title} onChange={e => setTitle(e.target.value)} />
          <textarea className={field} rows={7} placeholder={t.guide} value={guide} onChange={e => setGuide(e.target.value)} />
          <button type="button" className={action} disabled={!title.trim() || !guide.trim()}
            onClick={() => void run(async () => {
              await client.saveSkill(id, source, title, guide);
              select(""); await load();
            })}>{t.save}</button>
        </>}
        {error && <p role="alert" className="text-[var(--danger)]">{error}</p>}
        {!skills.length && !busy && <p className="p-6 text-center">{t.empty}</p>}
        {skills.map(skill => <details key={skill.id} className="border-t border-[var(--border)] py-3 space-y-3">
          <summary className="cursor-pointer font-medium">{skill.title}</summary>
          <span className="text-[var(--fg-muted)]">{sources.find(s => s.experience_id === skill.source)?.title ?? skill.source}</span>
          <p className="whitespace-pre-wrap break-words leading-relaxed">{skill.guide}</p>
          <div className="flex gap-2">
            <input className={field} placeholder={t.task} value={tasks[skill.id] ?? ""}
              onChange={e => edit({ ...tasks, [skill.id]: e.target.value })} />
            <button type="button" className={action} disabled={streaming || !tasks[skill.id]?.trim()} onClick={() => {
              send(`${t.reuse}\nskill://${skill.id}\n\n${tasks[skill.id]}`);
              edit({ ...tasks, [skill.id]: "" }); dialog.current?.close();
            }}>{t.use}</button>
            <button type="button" className="shrink-0 text-[var(--danger)]" onClick={() => {
              if (window.confirm(t.confirm)) void run(async () => { await client.retireSkill(id, skill.id); await load(); });
            }}>{t.retire}</button>
          </div>
        </details>)}
      </fieldset>
    </dialog>
  </>;
}
