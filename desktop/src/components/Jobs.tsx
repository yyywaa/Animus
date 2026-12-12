import { useEffect, useState } from "react";
import type { AnimusClient } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: { create: "新建委托", ready: "排队中", running: "执行中", pausing: "本步完成后暂停", paused: "已暂停", review: "需核对", failed: "失败", done: "完成", cancelled: "已取消", title: "任务名", steps: "每行一个步骤，依次执行", tools: "允许角色使用工具", waiting: "等待前置任务", dependency: "无前置任务", pause: "暂停", resume: "继续", cancel: "取消", retry: "重试", handoff: "移交", device: "输入接收设备 ID", confirm: "此操作可能已部分执行。核对进度后确认重新执行当前步骤？", stop: "取消后不再执行后续步骤。已经开始的操作可能继续，确认取消？", pending: "待同步", local: "本机", needsApproval: "请先暂停，再在本机确认继续", experience: "关联经历", stepDone: "已完成", stepPending: "待执行" },
  en: { create: "New assignment", ready: "Queued", running: "Running", pausing: "Pausing after step", paused: "Paused", review: "Review required", failed: "Failed", done: "Done", cancelled: "Cancelled", title: "Task name", steps: "One step per line, in order", tools: "Let this character use tools", waiting: "Waiting for", dependency: "No dependency", pause: "Pause", resume: "Resume", cancel: "Cancel", retry: "Retry", handoff: "Hand off", device: "Destination device ID", confirm: "The step may have partially executed. Reviewed the result and ready to retry?", stop: "Cancel future steps? An operation already in progress may continue.", pending: "Sync pending", local: "Local", needsApproval: "Pause, then resume here to authorize", experience: "Experience", stepDone: "Done", stepPending: "Pending" },
  ja: { create: "新しい依頼", ready: "待機中", running: "実行中", pausing: "完了後に一時停止", paused: "一時停止", review: "要確認", failed: "失敗", done: "完了", cancelled: "キャンセル済み", title: "名前", steps: "1行に1ステップ", tools: "ツール使用を許可", waiting: "先行タスク待ち", dependency: "先行タスクなし", pause: "一時停止", resume: "再開", cancel: "キャンセル", retry: "再試行", handoff: "引き継ぐ", device: "引継ぎ端末 ID", confirm: "実行済みの可能性があります。結果を確認して再試行しますか？", stop: "後続ステップを取り消しますか？実行中の操作は継続する場合があります。", pending: "同期待ち", local: "ローカル", needsApproval: "一時停止し、この端末で再開してください", experience: "関連経験", stepDone: "完了", stepPending: "待機中" },
};
type Snapshot = Awaited<ReturnType<AnimusClient["listJobs"]>>;
type Row = Snapshot["jobs"][number];
type Action = Parameters<AnimusClient["controlJob"]>[3];
const field = "border border-[var(--border)] rounded p-2 bg-[var(--bg)] w-full";

export function Jobs({ character, client, locale }: {
  character: string; client: AnimusClient; locale: Locale;
}) {
  const t = labels[locale];
  const [snapshot, update] = useState<Snapshot>();
  const [title, setTitle] = useState("");
  const [steps, setSteps] = useState("");
  const [dependency, waitFor] = useState("");
  const [tools, allowTools] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [revision, reload] = useState(0);
  const [destination, setDestination] = useState("");
  const [target, chooseTarget] = useState("");
  const rows = snapshot?.jobs ?? [];

  useEffect(() => {
    let closed = false;
    let timer: number;
    async function refresh() {
      try {
        const next = await client.listJobs(character);
        if (!closed) update(next);
      } catch (e) {
        if (!closed) setError(String(e));
      }
      if (!closed) timer = window.setTimeout(refresh, 2500);
    }
    void refresh();
    return () => { closed = true; clearTimeout(timer); };
  }, [revision, character, client]);

  async function act(run: () => Promise<unknown>) {
    setBusy(true); setError("");
    try { await run(); }
    catch (e) { setError(String(e)); }
    finally { setBusy(false); reload(n => n + 1); }
  }

  function control(row: Row, action: Action) {
    if (action === "cancel" && !window.confirm(t.stop)) return;
    if (action === "retry" && row.job.phase === "review" && !window.confirm(t.confirm)) return;
    void act(async () => {
      await client.controlJob(character, row.job.id, row.revision, action,
        action === "handoff" ? destination.trim() : undefined);
      chooseTarget(""); setDestination("");
    });
  }

  return <fieldset className="px-4 pb-3 space-y-3" disabled={busy}>
    <details className="rounded-md p-3 bg-[var(--surface-muted)] space-y-2">
      <summary className="cursor-pointer font-semibold">+ {t.create} · {snapshot?.device}</summary>
      <input className={field} value={title} maxLength={200} placeholder={t.title} onChange={e => setTitle(e.target.value)} />
      <textarea className={field} rows={4} placeholder={t.steps} value={steps} onChange={e => setSteps(e.target.value)} />
      <select className={field} value={dependency} onChange={e => waitFor(e.target.value)}>
        <option value="">{t.dependency}</option>
        {rows.filter(r => r.job.phase !== "cancelled").map(({ job }) => <option key={job.id} value={job.id}>{job.title}</option>)}
      </select>
      <div className="flex items-center justify-between">
        <label className="flex gap-2"><input type="checkbox" checked={tools} onChange={e => allowTools(e.target.checked)} />{t.tools}</label>
        <button type="button" disabled={!title.trim() || !steps.trim()}
          className="px-3 py-2 rounded bg-[var(--accent-soft)] text-[var(--accent)] disabled:opacity-40 cursor-pointer"
          onClick={() => void act(async () => {
            await client.createJob(character, {
              title: title.trim(), steps: steps.split("\n").map(s => s.trim()).filter(Boolean),
              depends_on: dependency || undefined, allow_tools: tools,
            });
            setTitle(""); setSteps(""); waitFor(""); allowTools(false);
          })}>{t.create}</button>
      </div>
    </details>
    {error && <p role="alert" className="text-[var(--danger)]">{error}</p>}
    {rows.map(row => {
      const j = row.job;
      const dep = rows.find(r => r.job.id === j.depends_on);
      const finished = j.phase === "done" || j.phase === "cancelled";
      const running = j.phase === "running" || j.phase === "pausing";
      const canExecute = !j.allow_tools || j.target === snapshot?.device;
      return <article key={j.id} className="rounded-lg border border-[var(--border)] p-3 space-y-2">
        <div className="flex justify-between gap-2 items-center">
          <strong className="truncate">{j.title}</strong>
          <span className="shrink-0">{t[j.phase]} · {j.completed_steps}/{j.steps.length}</span>
        </div>
        <progress className="w-full h-1.5" value={j.completed_steps} max={j.steps.length} />
        <div className="text-[var(--fg-muted)]">{j.owner} {j.target && j.target !== j.owner && " → " + j.target}
          {!j.global ? " · " + t.local : !row.synced && " · " + t.pending}
          {" · " + t.experience + ": " + j.experience_id.slice(0, 8)}</div>
        {j.depends_on && dep?.job.phase !== "done" && <p>{t.waiting} · {dep?.job.title ?? j.depends_on}</p>}
        {j.phase === "ready" && j.allow_tools && canExecute && !row.local_grant && <p>{t.needsApproval}</p>}
        <ol className="space-y-1 pl-4 list-decimal">
          {j.steps.map((step, index) => <li key={index} className="break-words">
            <span className={index < j.completed_steps ? "line-through text-[var(--fg-muted)]" : ""}>{step}</span>
            <span className="ml-2 text-[var(--fg-muted)]">({index < j.completed_steps ? t.stepDone : t.stepPending})</span>
          </li>)}
        </ol>
        {j.error && <p className="text-[var(--danger)] break-words">{j.error}</p>}
        {!finished && <div className="flex items-center gap-4 text-[var(--accent)]">
          {(j.phase === "ready" || j.phase === "running") && <button onClick={() => control(row, "pause")}>{t.pause}</button>}
          {j.phase === "paused" && canExecute && <button onClick={() => control(row, "resume")}>{t.resume}</button>}
          {(j.phase === "failed" || j.phase === "review") && canExecute && <button onClick={() => control(row, "retry")}>{t.retry}</button>}
          {j.global && !running && <button onClick={() => chooseTarget(target === j.id ? "" : j.id)}>{t.handoff}</button>}
          <button className="ml-auto text-[var(--danger)]" onClick={() => control(row, "cancel")}>{t.cancel}</button>
        </div>}
        {target === j.id && !finished && !running && <div className="flex gap-2">
          <input className={field} placeholder={t.device} value={destination} onChange={e => setDestination(e.target.value)} />
          <button className="shrink-0" disabled={!destination.trim()} onClick={() => control(row, "handoff")}>{t.handoff}</button>
        </div>}
      </article>;
    })}
  </fieldset>;
}
