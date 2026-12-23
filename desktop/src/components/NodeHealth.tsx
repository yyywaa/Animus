import { useEffect, useRef, useState } from "react";
import type { AnimusClient } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: { name: "节点健康", ok: "正常", offline: "离线", calls: "模型调用", errors: "模型错误", pending: "待同步", rate: "过去一分钟", tasks: "运行中任务 · 总时长 / 无输出", history: "最近异常", close: "关闭", refresh: "刷新", month: "本月用量估算", active: "模型进行中", longest: "最长等待" },
  en: { name: "Node health", ok: "Healthy", offline: "Offline", calls: "Model calls", errors: "Model errors", pending: "Sync pending", rate: "Last minute", tasks: "Running tasks · elapsed / quiet", history: "Recent incidents", close: "Close", refresh: "Refresh", month: "Monthly estimates", active: "In flight", longest: "Longest wait" },
  ja: { name: "ノード状態", ok: "正常", offline: "オフライン", calls: "モデル呼出", errors: "エラー", pending: "同期待ち", rate: "直近1分", tasks: "実行中 · 経過 / 出力なし", history: "最近の異常", close: "閉じる", refresh: "更新", month: "今月の推定使用量", active: "処理中", longest: "最長待ち時間" },
};
const reasons: Record<string, [string, string, string]> = {
  slow_model: ["模型响应已超过两分钟", "Model request exceeded two minutes", "モデル応答が2分を超えました"],
  quiet_task: ["有任务超过十分钟没有输出，请检查进度", "A task has been quiet for ten minutes. Check its progress.", "10分以上出力のないタスクがあります"],
  repeating_tool: ["连续三次请求同一工具和参数", "Same tools and arguments requested three times", "同一ツール・引数の呼び出しが3回連続"],
  model: ["模型请求失败", "Model request failed", "モデル呼び出し失敗"],
  sync: ["后台同步或合并失败", "Background sync or merge failed", "バックグラウンド同期に失敗"],
  backup: ["自动备份或上传失败", "Automatic backup or upload failed", "自動バックアップまたは転送に失敗"],
  dreaming: ["记忆整理失败", "Dreaming failed", "記憶の整理に失敗"],
  burst: ["一分钟内模型调用达到 20 次", "At least 20 calls in one minute", "1分間に20回以上の呼び出し"],
  budget: ["已记录费用达到月预算的 80%", "Recorded cost reached 80% of budget", "月額上限の80%に到達"],
  tokens: ["Token 已达月限额的 80%", "Token usage reached 80% of limit", "トークン上限の80%に到達"],
  unknown_cost: ["本月存在未计价或未报告的请求", "Some requests lack prices or usage", "単価または使用量が不明な呼び出しがあります"],
};
type Report = Awaited<ReturnType<AnimusClient["diagnostics"]>>;

export function NodeHealth({ client, locale, online }: { client: AnimusClient; locale: Locale; online: boolean }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const t = labels[locale];
  const reason = (id: string) => reasons[id]?.[locale === "zh" ? 0 : locale === "en" ? 1 : 2] ?? id;
  const [report, update] = useState<Report>();
  const [failed, setFailed] = useState(false);
  const [tick, refresh] = useState(0);
  const [open, setOpen] = useState(false);
  const unavailable = !online ? t.offline : failed
    ? { zh: "诊断不可用", en: "Diagnostics unavailable", ja: "診断を取得できません" }[locale]
    : null;
  const usage = report?.storage.usage;
  const count = report?.alerts.length ?? 0;

  useEffect(() => {
    if (!online) { update(undefined); return; }
    let stale = false;
    let timer: number;
    async function poll() {
      try {
        const next = await client.diagnostics();
        if (!stale) { update(next); setFailed(false); }
      } catch {
        if (!stale) { update(undefined); setFailed(true); }
      }
      if (!stale) timer = window.setTimeout(poll, open ? 4000 : 15000);
    }
    void poll();
    return () => { stale = true; clearTimeout(timer); };
  }, [client, online, tick, open]);

  return <>
    <button type="button" className="flex items-center justify-between w-full text-[11px] py-1 px-2 cursor-pointer"
      onClick={() => { setOpen(true); dialog.current?.showModal(); }}>
      {t.name}
      <span className={unavailable || count ? "text-[var(--danger)] font-semibold" : "text-[var(--accent)]"}>
        {unavailable ?? (report ? count || t.ok : "…")}
      </span>
    </button>
    <dialog ref={dialog} aria-label={t.name} onClose={() => setOpen(false)}
      className="m-auto w-[550px] max-w-[92vw] max-h-[80vh] rounded-xl text-xs bg-[var(--surface)] text-[var(--fg)] backdrop:bg-black/45 select-text">
      <header className="p-4 sticky top-0 bg-[var(--surface)] flex gap-4">
        <strong className="mr-auto">{t.name}</strong>
        <button type="button" onClick={() => refresh(n => n + 1)}>{t.refresh}</button>
        <button type="button" onClick={() => dialog.current?.close()}>{t.close}</button>
      </header>
      {report ? <div className="p-4 space-y-4">
        {count > 0 && <ul role="alert" className="text-[var(--danger)] space-y-1">
          {report.alerts.map(id => <li key={id}>{reason(id)}</li>)}
        </ul>}
        <dl className="grid grid-cols-3 gap-3 rounded-lg p-3 bg-[var(--surface-muted)]">
          {[[t.calls,report.calls],[t.errors,report.errors],[t.rate,report.per_minute],
            [t.active,report.active],[t.longest,report.longest + " s"],[t.pending,report.storage.pending],
            ["SQLite",report.storage.ledger_bytes == null ? "—" : (report.storage.ledger_bytes/1e6).toFixed(1)+" MB"],
            ["D1",report.storage.d1_bytes ? (report.storage.d1_bytes/1e6).toFixed(1)+" MB" : "—"]].map(([label, val]) =>
              <div key={String(label)}><dt className="text-[var(--fg-muted)]">{label}</dt><dd className="text-base">{val}</dd></div>)}
        </dl>
        {usage && <p>{t.month} · {usage.tokens} tokens · {usage.unknown ? "—" : "$" + (usage.cost_nanos / 1e9).toFixed(4)}</p>}
        {report.tasks.length > 0 && <div>
          <strong>{t.tasks}</strong>
          {report.tasks.map(([id,total,quiet]) => <p className="mt-1 text-[11px] font-mono break-all" key={id}>
            {id} · {total}s / {quiet}s
          </p>)}
        </div>}
        <h3 className="font-medium">{t.history}</h3>
        {report.history.map((line, i) => <div className="flex justify-between gap-4" key={i}>
          <time>{new Date(line.time).toLocaleString(locale)}</time>
          <span>{reason(line.kind)}</span>
        </div>)}
      </div> : <p className="p-6 text-center">{unavailable ?? "…"}</p>}
    </dialog>
  </>;
}
