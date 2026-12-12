import { Recovery } from "./Recovery";
import type { Locale } from "../i18n";
import type { AnimusClient } from "@animus/client";
import React, { useState } from "react";
import type { BackupSyncStatus, MeteredDecision } from "@animus/client";
import type { Messages } from "../i18n";
import { CloseIcon } from "./Icons";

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
