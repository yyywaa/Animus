import React, { useState } from "react";
import type { AnimusClient, BackupSyncStatus, MeteredDecision } from "@animus/client";
import type { Locale, Messages } from "../i18n";
import { CloseIcon } from "./Icons";
import { Recovery } from "./Recovery";
import { Vault } from "./Vault";

interface BackupModalProps {
  client: AnimusClient;
  locale: Locale;
  t: Messages;
  status: BackupSyncStatus | null;
  onClose: () => void;
  onUploadExperiences: (ids: string[]) => Promise<void>;
  onFullBackup: (localOnly: boolean) => Promise<void>;
  onRespondMetered: (decision: MeteredDecision, remember: boolean) => Promise<void>;
}

export const BackupModal: React.FC<BackupModalProps> = ({
  client,
  locale,
  t,
  status,
  onClose,
  onUploadExperiences,
  onFullBackup,
  onRespondMetered,
}) => {
  const [selected, setSelected] = useState<string[]>([]);
  const [remember, setRemember] = useState(false);
  const [busy, setBusy] = useState(false);

  const pending = status?.pending_experiences ?? [];
  const prompt = status?.pending_metered_prompt ?? null;

  function toggleId(id: string) {
    setSelected((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));
  }

  return (
    <div className="fixed inset-0 z-50 bg-black/45 flex items-center justify-center p-4">
      <div className="w-full max-w-[460px] rounded-lg border border-[var(--border)] bg-[var(--surface)] overflow-hidden text-xs">
        <div className="h-10 px-4 border-b border-[var(--border)] flex items-center justify-between">
          <span className="font-semibold text-[var(--fg)]">{t.backupModalTitle}</span>
          <button
            onClick={onClose}
            className="w-6 h-6 rounded flex items-center justify-center text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
          >
            <CloseIcon />
          </button>
        </div>

        <div className="p-4 space-y-3 max-h-[80vh] overflow-y-auto">
          <Recovery client={client} locale={locale} />
          <LedgerMaintenance client={client} locale={locale} />
          {/* Metered network confirmation banner if pending */}
          {prompt && (
            <div className="p-3 rounded border border-[var(--warning)] bg-[var(--surface-muted)] space-y-2">
              <div className="font-medium text-[var(--fg)]">
                {t.meteredPromptBanner(
                  prompt.pending_event_count,
                  Math.max(1, Math.round(prompt.approx_bytes / 1024)),
                )}
              </div>
              <label className="flex items-center gap-1.5 text-[11px] text-[var(--fg-muted)] cursor-pointer">
                <input
                  type="checkbox"
                  checked={remember}
                  onChange={(e) => setRemember(e.target.checked)}
                />
                <span>{t.dontRemindAgain}</span>
              </label>
              <div className="flex gap-2">
                <button
                  disabled={busy}
                  onClick={async () => {
                    setBusy(true);
                    try {
                      await onRespondMetered("allow", remember);
                    } finally {
                      setBusy(false);
                    }
                  }}
                  className="flex-1 py-1 rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)] cursor-pointer"
                >
                  {t.allowUpload}
                </button>
                <button
                  disabled={busy}
                  onClick={async () => {
                    setBusy(true);
                    try {
                      await onRespondMetered("skip", remember);
                    } finally {
                      setBusy(false);
                    }
                  }}
                  className="flex-1 py-1 rounded border border-[var(--border)] bg-[var(--surface)] text-[var(--fg-muted)] cursor-pointer"
                >
                  {t.skipThisTime}
                </button>
              </div>
            </div>
          )}

          {/* Per-experience manual upload list */}
          <div className="space-y-1.5">
            <div className="flex items-center justify-between text-[11px] text-[var(--fg-muted)]">
              <span>{t.manualUploadHeading}</span>
              <span className="font-mono">{t.pendingProjectsCount(pending.length)}</span>
            </div>
            {pending.length === 0 ? (
              <div className="p-3 rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg-muted)] text-center">
                {t.noPendingStreams}
              </div>
            ) : (
              <div className="max-h-44 overflow-y-auto divide-y divide-[var(--border)] rounded border border-[var(--border)] bg-[var(--bg)]">
                {pending.map((item) => (
                  <label
                    key={item.experience_id}
                    className="px-2.5 py-2 flex items-center justify-between gap-2 cursor-pointer hover:bg-[var(--surface-muted)]"
                  >
                    <div className="flex items-center gap-2 min-w-0">
                      <input
                        type="checkbox"
                        checked={selected.includes(item.experience_id)}
                        onChange={() => toggleId(item.experience_id)}
                      />
                      <div className="min-w-0">
                        <div className="truncate text-[var(--fg)]">
                          {item.title || item.experience_id.slice(0, 8)}
                        </div>
                        <div className="text-[10px] font-mono text-[var(--fg-muted)]">
                          {item.character_id} · {t.itemsCount(item.pending_count)}
                        </div>
                      </div>
                    </div>
                    <span className="font-mono text-[10px] text-[var(--fg-muted)] shrink-0">
                      {Math.max(1, Math.round(item.approx_bytes / 1024))} KB
                    </span>
                  </label>
                ))}
              </div>
            )}
          </div>

          <Vault client={client} locale={locale} />
          {/* Action buttons */}
          <div className="flex gap-2">
            <button
              disabled={busy || selected.length === 0}
              onClick={async () => {
                setBusy(true);
                try {
                  await onUploadExperiences(selected);
                  setSelected([]);
                } finally {
                  setBusy(false);
                }
              }}
              className="flex-1 py-1.5 rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)] disabled:opacity-40 cursor-pointer"
            >
              {t.uploadSelected(selected.length)}
            </button>
            <button
              disabled={busy}
              onClick={async () => {
                setBusy(true);
                try {
                  await onFullBackup(false);
                } finally {
                  setBusy(false);
                }
              }}
              className="px-3 py-1.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[var(--fg)] hover:border-[var(--accent)] cursor-pointer"
            >
              {t.fullBackupNow}
            </button>
          </div>

          <div className="text-[10px] font-mono text-[var(--fg-muted)] flex justify-between pt-1 border-t border-[var(--border)]">
            <span>
              {t.lastFullBackup}
              {status?.last_full_backup_at_ms
                ? new Date(status.last_full_backup_at_ms).toLocaleString()
                : t.never}
            </span>
            <span>
              {t.meteredPolicyLabel}
              {t.meteredPolicyNames[status?.metered_stream_policy ?? "ask"]}
            </span>
          </div>
        </div>
      </div>
    </div>
  );
};

const ledgerLabels = {
  zh: {
    title: "归档历史", preview: "预览可归档记录", stale: "包含超过以下天数未活动的进行中经历",
    local: "单机模式。归档只有本机一份，请另存独立备份。",
    warning: "确认后将从热库永久移除下列原始记录。聊天工具只能查看目录和新增消息，旧内容需从冷归档恢复。",
    commit: "确认归档并移除", cancel: "取消", done: "已归档", rows: "条", waiting: "云端将分批清理", empty: "没有可归档记录",
  },
  en: {
    title: "Archive history", preview: "Preview eligible records", stale: "Include active experiences idle for at least this many days",
    local: "Standalone mode keeps one local archive. Make an independent backup.",
    warning: "This permanently removes the listed records from hot storage. Only directory entries and new messages remain available in chat. Older messages require recovery from cold storage.",
    commit: "Archive and remove", cancel: "Cancel", done: "Archived", rows: "records", waiting: "Cloud cleanup pending", empty: "No eligible records",
  },
  ja: {
    title: "履歴の保管", preview: "対象を確認", stale: "次の日数以上更新がない進行中の履歴も含める",
    local: "単独モードではこの端末にのみ保存されます。別の場所にもバックアップしてください。",
    warning: "以下の原本を通常の台帳から完全に削除します。チャットで表示できるのは目録と新規メッセージのみです。過去の履歴にはアーカイブからの復元が必要です。",
    commit: "保管して削除", cancel: "キャンセル", done: "保管済み", rows: "件", waiting: "クラウドの削除待ち", empty: "対象なし",
  },
};

function LedgerMaintenance({client, locale}: Pick<BackupModalProps, "client" | "locale">) {
  const t = ledgerLabels[locale];
  const [stale, setStale] = useState(false);
  const [days, setDays] = useState(180);
  const [busy, setBusy] = useState(false);
  const [preview, setPreview] = useState<Awaited<ReturnType<AnimusClient["compactLedger"]>>>();
  const [message, setMessage] = useState("");
  async function run(confirm: boolean) {
    setBusy(true);
    setMessage("");
    try {
      const result = await client.compactLedger({
        dry_run: !confirm, confirm,
        force_include_stale_active_days: stale ? days : undefined,
        expected_cutoffs: confirm && preview ? Object.fromEntries(preview.characters.map(c => [c.character_uuid, c.cutoff ?? 0])) : undefined,
      });
      const count = result.characters.reduce((n,c) => n + (c.rows ?? 0), 0);
      const skipped = result.characters.filter(c => c.blocked).map(c => c.blocked).join(" · ");
      if (!confirm && count) setPreview(result);
      else {
        setPreview(undefined);
        setMessage([count ? `${t.done} · ${count} ${t.rows}` : t.empty, skipped,
          result.characters.some(c => c.delete_pending) ? t.waiting : ""].filter(Boolean).join(" · "));
      }
    } catch (e) { setPreview(undefined); setMessage(String(e)); }
    finally { setBusy(false); }
  }
  return <section className="space-y-2 border-t border-[var(--border)] pt-3">
    <h3 className="font-semibold">{t.title}</h3>
    <fieldset disabled={busy || !!preview} className="flex gap-2 items-center">
      <label><input type="checkbox" checked={stale} onChange={e => setStale(e.target.checked)} /> {t.stale}</label>
      {stale && <input type="number" min={1} aria-label={t.stale} value={days} className="w-16 bg-[var(--bg)] p-1" onChange={e => setDays(e.target.valueAsNumber)} />}
    </fieldset>
    {!preview && <button disabled={busy || (stale && (!Number.isInteger(days) || days < 1))} className="underline" onClick={() => run(false)}>{t.preview}</button>}
    {preview && <div role="alertdialog" aria-label={t.title} className="rounded border border-[var(--warning)] p-3 space-y-2">
      <p>{t.warning}</p>
      {preview.local_only && <strong>{t.local}</strong>}
      {preview.characters.map(c => <div key={c.character_uuid}>{c.character_uuid.slice(0,8)} · {c.blocked ?? `${c.rows} ${t.rows}`}</div>)}
      <div className="flex justify-end gap-4">
        <button disabled={busy} onClick={() => setPreview(undefined)}>{t.cancel}</button>
        <button disabled={busy} className="font-semibold text-[var(--warning)]" onClick={() => run(true)}>{t.commit}</button>
      </div>
    </div>}
    <p role="status" className="break-words">{message}</p>
  </section>;
}
