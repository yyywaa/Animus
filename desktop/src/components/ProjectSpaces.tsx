import { useRef, useState } from "react";
import type { AnimusClient, ExperienceSummary, ProjectItem } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: { title: "项目", create: "新建项目", name: "项目名称", brief: "目标、约束和交付要求", folder: "绑定本机目录", detach: "解除绑定", file: "关联文件", experience: "关联经历", job: "关联委托", todo: "添加待办", archive: "归档", confirm: "归档项目？不会删除原文件、经历或任务。", close: "关闭", run: "发送", ask: "围绕项目提问", use: "请先调用 project.open 查阅以下项目，再处理请求。", unbind: "移除关联", refresh: "刷新", bound: "仅限当前设备，需位于工作区内", add: "添加" },
  en: { title: "Projects", create: "New project", name: "Project name", brief: "Goal, constraints and deliverables", folder: "Bind local folder", detach: "Unbind", file: "Link file", experience: "Link experience", job: "Link assignment", todo: "New to-do", archive: "Archive", confirm: "Archive this project? Original files, experiences and tasks will remain.", close: "Close", run: "Send", ask: "Ask about this project", use: "Call project.open for this project before working on the request.", unbind: "Remove link", refresh: "Refresh", bound: "Local to this device. Choose a folder under the workspace.", add: "Add" },
  ja: { title: "プロジェクト", create: "新規作成", name: "名前", brief: "目的、制約、成果物", folder: "フォルダを指定", detach: "解除", file: "ファイル追加", experience: "記録追加", job: "依頼を追加", todo: "新しいタスク", archive: "アーカイブ", confirm: "元ファイル、記録、タスクは残ります。続行しますか？", close: "閉じる", run: "送信", ask: "このプロジェクトについて質問", use: "まず project.open で次のプロジェクトを確認してください。", unbind: "関連を解除", refresh: "更新", bound: "端末ごとにワークスペース内のフォルダを指定します。", add: "追加" },
};

type Catalog = Awaited<ReturnType<AnimusClient["listProjects"]>>;
const field = "min-w-0 bg-[var(--bg)] text-[var(--fg)] border border-[var(--border)] rounded-md px-2 py-2";
const action = "px-3 py-2 rounded-md bg-[var(--accent-soft)] text-[var(--accent)] disabled:opacity-50 cursor-pointer";

export function ProjectSpaces({ client, id, locale, disabled, send }: {
  client: AnimusClient; id: string; locale: Locale; disabled: boolean; send: (text: string) => void;
}) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const [data, update] = useState<Catalog>();
  const [experiences, setExperiences] = useState<ExperienceSummary[]>([]);
  const [selected, choose] = useState("");
  const [name, setName] = useState("");
  const [brief, edit] = useState("");
  const [todo, setTodo] = useState("");
  const [question, ask] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const project = data?.projects.find(p => p.id === selected);
  const folder = data?.roots[selected];
  const title = (item: ProjectItem) => {
    switch (item.kind) {
      case "file": return item.relative;
      case "todo": return item.text;
      case "experience": return experiences.find(e => e.experience_id === item.id)?.title || item.id;
      case "job": {
        const job = data?.jobs.find(j => j.id === item.id);
        return job ? job.title + " · " + job.phase : item.id;
      }
    }
  };

  function select(value: string) {
    choose(value); setTodo(""); ask(""); setError("");
  }

  async function run(fn?: () => Promise<string | void>) {
    setBusy(true); setError("");
    try {
      const next = await fn?.();
      const [catalog, directory] = await Promise.all([client.listProjects(id), client.listExperiences(id)]);
      update(catalog); setExperiences(directory);
      if (next) select(next);
      else if (!catalog.projects.some(p => p.id === selected)) select(catalog.projects[0]?.id ?? "");
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  async function link(item: ProjectItem) {
    await client.updateProject(id, { action: "link", project: selected, item });
  }

  return <>
    <button type="button" className="h-6 px-2 text-[11px] rounded border border-current/20 cursor-pointer"
      onClick={() => { dialog.current?.showModal(); void run(); }}>{t.title}</button>
    <dialog aria-label={t.title} ref={dialog} className="m-auto w-[700px] max-w-[92vw] max-h-[80vh] rounded-xl bg-[var(--surface)] text-[var(--fg)] backdrop:bg-black/45 text-xs select-text">
      <header className="flex gap-3 items-center justify-between p-4 border-b border-[var(--border)] sticky top-0 bg-[var(--surface)]">
        <strong className="mr-auto">{t.title} · {id}</strong>
        <select className={field + " max-w-64"} value={selected} disabled={busy} onChange={e => select(e.target.value)}>
          <option value="">+ {t.create}</option>
          {data?.projects.map(p => <option key={p.id} value={p.id}>{p.name}</option>)}
        </select>
        <button type="button" onClick={() => void run()}>{t.refresh}</button>
        <button type="button" onClick={() => dialog.current?.close()}>{t.close}</button>
      </header>
      <fieldset className="p-4 space-y-3" disabled={busy}>
        {error && <p role="alert" className="text-[var(--danger)] break-words">{error}</p>}
        {!project ? <>
          <input className={field + " w-full"} placeholder={t.name} maxLength={64} value={name} onChange={e => setName(e.target.value)} />
          <textarea className={field + " w-full"} rows={4} placeholder={t.brief} value={brief} onChange={e => edit(e.target.value)} />
          <button type="button" disabled={!name.trim()} className={action} onClick={() => void run(async () => {
            const newProject = await client.updateProject(id, { action: "create", name: name.trim(), brief });
            setName(""); edit(""); return newProject.id;
          })}>{t.create}</button>
        </> : <>
          <p className="whitespace-pre-wrap leading-relaxed break-words">{project.brief}</p>
          <div className="bg-[var(--surface-muted)] rounded-md p-3 space-y-2">
            <div className="break-all font-mono">{folder || t.bound}</div>
            <div className="flex items-center gap-3">
              <button type="button" className={action} onClick={() => void run(async () => {
                const path = await window.animusDesktop?.pickFolder?.();
                if (path) await client.bindProject(id, selected, path);
              })}>{t.folder}</button>
              {folder && <>
                <button type="button" onClick={() => void run(async () => {
                  const paths = await window.animusDesktop?.pickFiles() ?? [];
                  for (const relative of paths) await link({ kind: "file", relative });
                })}>{t.file}</button>
                <button type="button" className="ml-auto" onClick={() => void run(async () => {
                  await client.bindProject(id, selected, null);
                })}>{t.detach}</button>
              </>}
            </div>
          </div>
          <div className="grid grid-cols-2 gap-3">
            <select className={field} value="" onChange={e => { const key = e.target.value; if (key) void run(() => link({ kind: "experience", id: key })); }}>
              <option value="">{t.experience}</option>
              {experiences.map(e => <option key={e.experience_id} value={e.experience_id}>{e.title || e.experience_id.slice(0, 8)}</option>)}
            </select>
            <select className={field} value="" onChange={e => { const key = e.target.value; if (key) void run(() => link({ kind: "job", id: key })); }}>
              <option value="">{t.job}</option>
              {data?.jobs.map(j => <option key={j.id} value={j.id}>{j.title} · {j.phase}</option>)}
            </select>
          </div>
          <div className="flex gap-2">
            <input className={field + " flex-1"} placeholder={t.todo} value={todo} onChange={e => setTodo(e.target.value)} />
            <button type="button" className={action} disabled={!todo.trim()} onClick={() => void run(async () => {
              await link({ kind: "todo", text: todo.trim() }); setTodo("");
            })}>{t.add}</button>
          </div>
          {Object.entries(project.items).map(([key, item]) => <div key={key} className="flex gap-2 items-center border-t border-[var(--border)] pt-2">
            {item.kind === "todo" ? <input type="checkbox" checked={project.finished.includes(key)} disabled={project.finished.includes(key)}
              onChange={() => void run(async () => { await client.updateProject(id, { action: "finish", project: selected, link: key }); })} /> :
              <span className="text-[var(--fg-muted)]">{t[item.kind]}</span>}
            <span className="break-all flex-1">{title(item)}</span>
            <button type="button" title={t.unbind} onClick={() => void run(async () => {
              await client.updateProject(id, { action: "unlink", project: selected, link: key });
            })}>×</button>
          </div>)}
          <div className="flex gap-2">
            <input className={field + " flex-1"} placeholder={t.ask} value={question} onChange={e => ask(e.target.value)} />
            <button type="button" className={action} disabled={!question.trim() || disabled} onClick={() => {
              send(t.use + "\n" + selected + "\n" + question.trim()); ask(""); dialog.current?.close();
            }}>{t.run}</button>
          </div>
          <button type="button" className="text-[var(--danger)]" onClick={() => {
            if (window.confirm(t.confirm)) void run(async () => { await client.updateProject(id, { action: "archive", project: selected }); });
          }}>{t.archive}</button>
        </>}
      </fieldset>
    </dialog>
  </>;
}
