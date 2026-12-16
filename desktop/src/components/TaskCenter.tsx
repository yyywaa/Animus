import { useEffect, useRef, useState } from "react";
import type { AnimusClient } from "@animus/client";
import type { Locale } from "../i18n";
import { Jobs } from "./Jobs";

const labels = {
  zh: {
    pause: "暂停",
    resume: "继续",
    paused: "已暂停",
    title: "本机 Shell 任务",
    hint: "本机 Shell · 最近 100 条",
    empty: "暂无任务",
    running: "运行中",
    killed: "已取消",
    completed: "已完成",
    unknown: "状态未知",
    failed: "失败",
    stop: "取消",
    close: "关闭",
    confirm: "确认停止此 Shell 任务？",
  },
  en: {
    pause: "Pause",
    resume: "Resume",
    paused: "Paused",
    title: "Shell tasks",
    hint: "Local shell · Latest 100",
    empty: "No tasks yet",
    running: "Running",
    killed: "Cancelled",
    completed: "Done",
    unknown: "Unknown",
    failed: "Failed",
    stop: "Cancel",
    close: "Close",
    confirm: "Stop this shell task?",
  },
  ja: {
    pause: "一時停止",
    resume: "再開",
    paused: "停止中",
    title: "シェルタスク",
    hint: "ローカルシェル · 最新100件",
    empty: "タスクなし",
    running: "実行中",
    killed: "中止",
    completed: "完了",
    unknown: "不明",
    failed: "失敗",
    stop: "中止",
    close: "閉じる",
    confirm: "このタスクを停止しますか？",
  },
};

type Tasks = Awaited<ReturnType<AnimusClient["listTasks"]>>;

export function Assignments({
  client,
  character,
  locale,
  name,
  title,
}: {
  client: AnimusClient;
  character: string;
  locale: Locale;
  name: string;
  title: string;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        type="button"
        onClick={() => {
          setOpen(true);
          dialog.current?.showModal();
        }}
      >
        {title} ↗
      </button>
      <dialog
        ref={dialog}
        aria-label={title}
        onClose={() => setOpen(false)}
        className="m-auto rounded-xl w-[600px] max-w-[92vw] max-h-[80vh] bg-[var(--surface)] text-[var(--fg)] backdrop:bg-black/45 text-xs select-text"
      >
        <header className="flex items-center justify-between p-4">
          <strong>
            {name} · {title}
          </strong>
          <button className="cursor-pointer" onClick={() => dialog.current?.close()}>
            {labels[locale].close}
          </button>
        </header>
        {open && <Jobs character={character} locale={locale} client={client} />}
      </dialog>
    </>
  );
}

export function TaskCenter({ client, locale }: { client: AnimusClient; locale: Locale }) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const [open, setOpen] = useState(false);
  const [tasks, setTasks] = useState<Tasks>();
  const [error, setError] = useState("");
  const [cancelError, setCancelError] = useState("");

  useEffect(() => {
    if (!open) return;
    let closed = false;
    let timer: number;
    async function refresh() {
      try {
        const rows = await client.listTasks();
        if (!closed) {
          setTasks(rows);
          setError("");
        }
      } catch (e) {
        if (!closed) setError(String(e));
      }
      if (!closed) timer = window.setTimeout(refresh, 2000);
    }
    void refresh();
    return () => {
      closed = true;
      clearTimeout(timer);
    };
  }, [open, client]);

  async function pause(id: string, next: boolean) {
    setCancelError("");
    try {
      await client.pauseTask(id, next);
      setTasks(await client.listTasks());
    } catch (e) {
      setCancelError(String(e));
    }
  }

  async function cancel(id: string) {
    if (!window.confirm(t.confirm)) return;
    setCancelError("");
    try {
      await client.cancelTask(id);
    } catch (e) {
      setCancelError(String(e));
    }
  }

  return (
    <>
      <button
        className="w-full text-left px-2 py-1.5 text-xs rounded border border-current/20 hover:bg-current/5 cursor-pointer"
        onClick={() => {
          dialog.current?.showModal();
          setOpen(true);
        }}
      >
        {t.title}
      </button>
      <dialog
        ref={dialog}
        aria-label={t.title}
        onClose={() => {
          setOpen(false);
          setCancelError("");
        }}
        className="m-auto rounded-lg w-[540px] max-w-[90vw] max-h-[75vh] bg-[var(--surface)] text-[var(--fg)] backdrop:bg-black/45 text-xs select-text"
      >
        <header className="sticky top-0 flex items-center justify-between p-4 bg-[var(--surface)]">
          <strong>{t.title}</strong>
          <button className="cursor-pointer" onClick={() => dialog.current?.close()}>
            {t.close}
          </button>
        </header>
        <h3 className="px-4 py-2 font-semibold text-[var(--fg-muted)]">{t.hint}</h3>
        {(error || cancelError) && (
          <p role="alert" className="px-4 pb-3 text-[var(--danger)]">
            {error || cancelError}
          </p>
        )}
        {!error && !tasks?.length && <p className="p-5 text-center">{tasks ? t.empty : "…"}</p>}
        {tasks?.map((task) => (
          <article key={task.id} className="border-t border-[var(--border)] p-4 space-y-2">
            <div className="flex gap-3 items-center">
              <strong className={task.status === "failed" ? "text-[var(--danger)]" : ""}>
                {t[task.status]} {task.code != null && task.code !== 0 && `(${task.code})`}
              </strong>
              <span className="truncate">{task.character}</span>
              <time className="ml-auto text-[var(--fg-muted)]">
                {new Date(task.started).toLocaleString(locale)}
              </time>
              {(task.status === "running" || task.status === "paused") && (
                <>
                  <button
                    className="cursor-pointer"
                    onClick={() => void pause(task.id, task.status === "running")}
                  >
                    {task.status === "running" ? t.pause : t.resume}
                  </button>
                  <button
                    className="cursor-pointer text-[var(--danger)]"
                    onClick={() => void cancel(task.id)}
                  >
                    {t.stop}
                  </button>
                </>
              )}
            </div>
            <code className="block break-all whitespace-pre-wrap">{task.command}</code>
          </article>
        ))}
      </dialog>
    </>
  );
}
