import { useRef, useState } from "react";
import type { AnimusClient, ModelPolicy } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: { title: "模型、用量与预算", month: "本机本月 · UTC", prices: "每百万 Token 单价（美元）", budget: "月预算（美元）", tokens: "月 Token 限额", fallback: "备用模型", background: "后台整理模型", hint: "留空沿用角色模型。限额填 0 表示不限制。达到限额后停止下一次调用。", input: "输入", cached: "缓存输入", output: "输出", cost: "估算费用", unknown: "费用或用量未知", save: "保存", add: "添加模型", close: "关闭", calls: "调用", invalid: "请检查模型名、重复项和非负数值。", empty: "本月尚无调用" },
  en: { title: "Models & budget", month: "Local · Current UTC month", prices: "USD per million tokens", budget: "Monthly USD", tokens: "Monthly tokens", fallback: "Fallback model", background: "Background model", hint: "Blank uses character model. Zero disables a limit. Limits stop the next request.", input: "Input", cached: "Cached", output: "Output", cost: "Estimated", unknown: "Unpriced or unreported", save: "Save", add: "Add model", close: "Close", calls: "Calls", invalid: "Check for duplicate names and invalid or negative values.", empty: "No usage yet" },
  ja: { title: "モデル・使用量・予算", month: "この端末 · 今月 UTC", prices: "100万トークンあたりの米ドル", budget: "月額上限 USD", tokens: "月間トークン上限", fallback: "予備モデル", background: "バックグラウンドモデル", hint: "空欄はキャラクター設定。0は制限なし。上限に達すると次のリクエストを停止します。", input: "入力", cached: "キャッシュ", output: "出力", cost: "推定料金", unknown: "不明な料金または使用量", save: "保存", add: "モデル追加", close: "閉じる", calls: "回数", invalid: "モデル名・重複・数値を確認してください。", empty: "使用履歴なし" },
};
const field = "min-w-0 w-full rounded-md border border-[var(--border)] bg-[var(--bg)] p-2";
type Rate = { model: string; input: string; cached: string; output: string };
type Rows = Awaited<ReturnType<AnimusClient["modelUsage"]>>;
const usd = (n: number) => "$" + (n / 1e9).toFixed(6);

export function ModelUsage({ client, locale, refresh }: {
  client: AnimusClient; locale: Locale; refresh: () => Promise<void>;
}) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const [rows, setRows] = useState<Rows>([]);
  const [policy, setPolicy] = useState<ModelPolicy>();
  const [rates, setRates] = useState<Rate[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  async function open() {
    dialog.current?.showModal();
    setError(""); setBusy(true); setPolicy(undefined);
    try {
      const [config, usage] = await Promise.all([client.getConfig(), client.modelUsage()]);
      const next = config.llm.policy;
      setRows(usage);
      setPolicy(next);
      setRates(Object.entries(next.rates).map(([model, r]) => ({
        model, input: String(r.input / 1000), cached: String(r.cached / 1000), output: String(r.output / 1000),
      })));
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  async function save() {
    if (!policy) return;
    setBusy(true);
    setError("");
    try {
      const unique = new Set<string>();
      const value = (x: number) => {
        if (x < 0 || !Number.isSafeInteger(x)) throw new Error(t.invalid);
        return x;
      };
      const rate = (x: string) => {
        if (!/^\d+(\.\d{1,3})?$/.test(x)) throw new Error(t.invalid);
        return value(Math.round(Number(x) * 1000));
      };
      const next = { ...policy, background: policy.background.trim(), fallback: policy.fallback.trim(),
        monthly_tokens: value(policy.monthly_tokens), monthly_budget_nanos: value(policy.monthly_budget_nanos),
        rates: Object.fromEntries(rates.map(r => {
          const name = r.model.trim();
          if (!name || unique.has(name)) throw new Error(t.invalid);
          unique.add(name);
          return [name, { input: rate(r.input), cached: rate(r.cached), output: rate(r.output) }];
        })) };
      await client.patchConfig({ llm: { policy: next } });
      await refresh();
      dialog.current?.close();
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  return <>
    <button type="button" className="cursor-pointer text-xs text-[var(--accent)]" onClick={() => void open()}>{t.title} ↗</button>
    <dialog ref={dialog} aria-label={t.title} className="m-auto w-[690px] max-w-[92vw] max-h-[82vh] rounded-xl bg-[var(--surface)] text-[var(--fg)] text-xs select-text backdrop:bg-black/45">
      <header className="sticky top-0 p-4 flex items-center bg-[var(--surface)]">
        <strong className="mr-auto">{t.title}</strong>
        <button type="button" className="cursor-pointer" onClick={() => dialog.current?.close()}>{t.close}</button>
      </header>
      {policy && <fieldset className="px-4 pb-4 space-y-4" disabled={busy}>
        <div className="flex items-center justify-between">
          <span>{t.month}</span><strong>{rows.some(r => r.unpriced) ? "—" : usd(rows.reduce((n, r) => n + r.cost_nanos, 0))}</strong>
        </div>
        <table className="w-full text-right tabular-nums">
          <thead><tr>{["Model", t.calls, t.input, t.cached, t.output, t.cost].map((x, i) =>
            <th className={i ? "" : "text-left"} key={i}>{x}</th>)}</tr></thead>
          <tbody>{rows.map(r => <tr key={r.model} className="border-t border-[var(--border)]">
            <td className="py-2 text-left break-all">{r.model}</td>
            <td>{r.calls}</td><td>{r.input}</td><td>{r.cached}</td><td>{r.output}</td>
            <td>{r.unpriced ? "—" : usd(r.cost_nanos)}</td>
          </tr>)}</tbody>
        </table>
        {!rows.length && <p>{t.empty}</p>}
        {rows.some(r => r.unpriced > 0) && <p className="text-[var(--warning)]">
          {t.unknown} · {rows.reduce((n, r) => n + r.unpriced, 0)}
        </p>}
        <div className="grid grid-cols-2 gap-3">
          {(["background", "fallback"] as const).map(k => <label key={k}>{t[k]}
            <input className={field} value={policy[k]} onChange={e => setPolicy({ ...policy, [k]: e.target.value })} />
          </label>)}
          <label>{t.budget}<input type="number" min={0} step="any" className={field}
            value={policy.monthly_budget_nanos / 1e9} onChange={e => setPolicy({ ...policy, monthly_budget_nanos: Math.round(Number(e.target.value) * 1e9) })} /></label>
          <label>{t.tokens}<input type="number" min={0} className={field}
            value={policy.monthly_tokens} onChange={e => setPolicy({ ...policy, monthly_tokens: Number(e.target.value) })} /></label>
        </div>
        <p className="text-[var(--fg-muted)]">{t.hint}</p>
        <strong>{t.prices}</strong>
        {rates.map((row, i) => <div key={i} className="grid grid-cols-[2fr_1fr_1fr_1fr_24px] gap-2">
          {(["model", "input", "cached", "output"] as const).map(k => <label key={k} className="min-w-0">
            {k === "model" ? "Model" : t[k]}
            <input className={field} value={row[k]} onChange={e => setRates(rates.map((r, j) => i === j ? { ...r, [k]: e.target.value } : r))} />
          </label>)}
          <button type="button" onClick={() => setRates(rates.filter((_, j) => j !== i))}>×</button>
        </div>)}
        <div className="flex justify-between">
          <button type="button" onClick={() => setRates([...rates, { model: "", input: "", cached: "", output: "" }])}>+ {t.add}</button>
          <button type="button" className="py-2 px-4 rounded bg-[var(--accent-soft)] text-[var(--accent)]" onClick={() => void save()}>{t.save}</button>
        </div>
      </fieldset>}
      {error && <p className="px-4 pb-4 text-[var(--danger)]" role="alert">{error}</p>}
    </dialog>
  </>;
}
