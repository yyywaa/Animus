import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { AnimusClient, ExperienceSummary } from "@animus/client";
import type { Locale } from "../i18n";
import type { TimelineEvent } from "../timeline";
import {
  dreamLiveForSelected,
  dreamScopeLabel,
  parseDreamSteps,
  selectDreamExperiences,
  type DreamStep,
} from "../dreamView";

export interface DreamLiveTool {
  callId: string;
  toolName: string;
  status: "running" | "done" | "error";
}

export interface DreamLiveStep {
  step: number;
  eventId?: string;
  text: string;
  reasoning: string;
  tools: DreamLiveTool[];
}

export interface DreamLiveState {
  active: boolean;
  pendingUsers: Array<{ id: string; text: string; queued?: boolean }>;
  steps: DreamLiveStep[];
  error?: string;
}

type CompactLedgerResult = Awaited<ReturnType<AnimusClient["compactLedger"]>>;

const labels = {
  zh: {
    title: "最近做梦",
    close: "关闭",
    loading: "正在读取梦境…",
    noDreams: "还没有记录过梦境。",
    choose: "切换梦境",
    archived: "详细整理轨迹已归档，仅保留摘要。",
    note: "留给醒来的自己",
    noNote: "这次没有留下话。",
    steps: "整理过程",
    live: "正在实时整理中…",
    reasoning: "思考",
    message: "话语",
    tools: "工具调用",
    args: "参数",
    result: "结果",
    emptySteps: "暂时没有可显示的过程记录。",
    cleanupTitle: "清理旧梦境轨迹",
    cleanupHint: "仅本地账本支持按梦境清理。会先冷归档再顶出过程流，只保留目录与摘要；未完成或被任务保护的经历不可选择。",
    selectAll: "全选可清理项",
    clearSelection: "清空选择",
    preview: "预览清理",
    previewing: "正在生成预览…",
    confirm: "确认清理",
    cancel: "取消",
    cleaning: "正在清理…",
    confirmWarning: "即将从热库移除所选梦境的过程轨迹并写入冷归档，目录与摘要会保留。操作不可逆，请确认。",
    previewSummary: (dreams: number, rows: number, bytes: number) =>
      `将处理 ${dreams} 个梦境、${rows} 行事件，约 ${(bytes / 1024).toFixed(1)} KB。`,
    cleaned: "已清理所选梦境的过程轨迹，摘要仍然保留。",
    noSelection: "请先勾选至少一个已完成的旧梦境。",
    localOnlyHint: "云端同步账本请使用完整的前缀归档维护。",
  },
  en: {
    title: "Recent dreams",
    close: "Close",
    loading: "Loading dreams…",
    noDreams: "No dreams have been recorded yet.",
    choose: "Switch dream",
    archived: "The detailed trace has been archived; only the summary remains hot.",
    note: "Note to waking self",
    noNote: "Nothing was left for waking.",
    steps: "Dream trace",
    live: "Dreaming live…",
    reasoning: "Reasoning",
    message: "Message",
    tools: "Tool calls",
    args: "Arguments",
    result: "Result",
    emptySteps: "No trace is available yet.",
    cleanupTitle: "Clean old dream traces",
    cleanupHint: "Per-dream cleanup is available on a local-only ledger. Traces are cold-archived and evicted while the directory and summary stay; active or job-protected experiences cannot be selected.",
    selectAll: "Select cleanable",
    clearSelection: "Clear",
    preview: "Preview cleanup",
    previewing: "Building preview…",
    confirm: "Confirm cleanup",
    cancel: "Cancel",
    cleaning: "Cleaning…",
    confirmWarning: "The selected dream traces will be removed from the hot ledger and written to a cold archive. Directory entries and summaries remain. This cannot be undone automatically; please confirm.",
    previewSummary: (dreams: number, rows: number, bytes: number) =>
      `Will process ${dreams} dream(s), ${rows} event row(s), about ${(bytes / 1024).toFixed(1)} KB.`,
    cleaned: "Selected dream traces were cleaned; summaries remain available.",
    noSelection: "Select at least one completed old dream first.",
    localOnlyHint: "Cloud-synced ledgers use full prefix archive maintenance.",
  },
  ja: {
    title: "最近の夢",
    close: "閉じる",
    loading: "夢を読み込み中…",
    noDreams: "まだ夢の記録はありません。",
    choose: "夢を切り替える",
    archived: "詳細な記録はアーカイブされ、要約のみが残っています。",
    note: "目覚めた自分へのメモ",
    noNote: "今回は何も残していません。",
    steps: "整理の過程",
    live: "リアルタイムで整理中…",
    reasoning: "思考",
    message: "言葉",
    tools: "ツール呼び出し",
    args: "引数",
    result: "結果",
    emptySteps: "表示できる過程記録はまだありません。",
    cleanupTitle: "古い夢の記録を整理",
    cleanupHint: "夢ごとの整理はローカル台帳でのみ利用できます。記録をコールドアーカイブしてからホット台帳から外し、目録と要約は残します。進行中やタスク保護中の経験は選べません。",
    selectAll: "整理可能をすべて選択",
    clearSelection: "選択解除",
    preview: "整理をプレビュー",
    previewing: "プレビューを作成中…",
    confirm: "整理を確定",
    cancel: "キャンセル",
    cleaning: "整理中…",
    confirmWarning: "選択した夢の過程記録をホット台帳から外し、コールドアーカイブへ書き込みます。目録と要約は残ります。自動で元に戻せません。確認してください。",
    previewSummary: (dreams: number, rows: number, bytes: number) =>
      `${dreams} 件の夢、${rows} 行のイベント、約 ${(bytes / 1024).toFixed(1)} KB を処理します。`,
    cleaned: "選択した夢の過程記録を整理しました。要約は残っています。",
    noSelection: "先に完了済みの古い夢を1件以上選択してください。",
    localOnlyHint: "クラウド同期台帳は完全なプレフィックスアーカイブで保守してください。",
  },
} as const;

function formatTime(ms: number, locale: Locale): string {
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return "";
  return date.toLocaleString(locale);
}

function StepCard({ step, locale, live }: { step: DreamStep; locale: Locale; live?: boolean }) {
  const t = labels[locale];
  return (
    <article className="rounded-lg border border-[var(--border)] bg-[var(--bg)]/40 p-3 space-y-2">
      <div className="flex items-center gap-2 text-[10px] text-[var(--fg-muted)]">
        <span>{live ? t.live : formatTime(step.occurredAt, locale)}</span>
      </div>
      {step.reasoning && (
        <div className="space-y-1">
          <div className="text-[10px] uppercase tracking-wider text-[var(--fg-muted)]">{t.reasoning}</div>
          <p className="whitespace-pre-wrap break-words leading-relaxed text-[var(--fg-muted)]">
            {step.reasoning}
          </p>
        </div>
      )}
      {step.message && (
        <div className="space-y-1">
          <div className="text-[10px] uppercase tracking-wider text-[var(--fg-muted)]">{t.message}</div>
          <p className="whitespace-pre-wrap break-words leading-relaxed">{step.message}</p>
        </div>
      )}
      {step.tools.length > 0 && (
        <div className="space-y-1.5">
          <div className="text-[10px] uppercase tracking-wider text-[var(--fg-muted)]">{t.tools}</div>
          {step.tools.map((tool) => (
            <div key={tool.callId} className="rounded-md border border-[var(--border)] p-2 space-y-1">
              <div className="flex items-center gap-2">
                <span className="font-mono text-[11px]">{tool.toolName}</span>
                {tool.isError && <span className="text-[10px] text-[var(--danger)]">error</span>}
              </div>
              {tool.argumentsJson && (
                <div className="text-[10px] text-[var(--fg-muted)]">
                  {t.args}: <span className="break-all font-mono">{tool.argumentsJson}</span>
                </div>
              )}
              {tool.output !== undefined && (
                <div className="text-[10px] text-[var(--fg-muted)]">
                  {t.result}:{" "}
                  <span className="break-all font-mono whitespace-pre-wrap">{tool.output}</span>
                </div>
              )}
            </div>
          ))}
        </div>
      )}
    </article>
  );
}

export function DreamViewModal({
  client,
  characterId,
  characterName,
  locale,
  latestDreamId,
  dreaming,
  liveState,
  onClose,
}: {
  client: AnimusClient;
  characterId: string;
  characterName: string;
  locale: Locale;
  latestDreamId: string | null;
  dreaming: boolean;
  liveState: DreamLiveState | null;
  onClose: () => void;
}) {
  const t = labels[locale];
  const [dreams, setDreams] = useState<ExperienceSummary[]>([]);
  const [loadingDreams, setLoadingDreams] = useState(true);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [events, setEvents] = useState<TimelineEvent[]>([]);
  const [loadingStream, setLoadingStream] = useState(false);
  const [error, setError] = useState("");
  const [streamRefresh, setStreamRefresh] = useState(0);
  const [selectedForCleanup, setSelectedForCleanup] = useState<Set<string>>(new Set());
  const [preview, setPreview] = useState<CompactLedgerResult | null>(null);
  const [cleanupBusy, setCleanupBusy] = useState(false);
  const [cleanupMessage, setCleanupMessage] = useState("");
  const [cleanupError, setCleanupError] = useState("");
  const lastLatestRef = useRef<string | null>(null);
  const wasLiveRef = useRef(false);

  const loadDreams = useCallback(
    async (preferLatest: boolean) => {
      setLoadingDreams(true);
      setError("");
      try {
        const list = await client.listExperiences(characterId, { category: "dream" });
        const dreamList = selectDreamExperiences(list);
        setDreams(dreamList);
        setSelectedId((prev) => {
          if (prev && dreamList.some((dream) => dream.experience_id === prev)) return prev;
          if (preferLatest && latestDreamId && dreamList.some((d) => d.experience_id === latestDreamId)) {
            return latestDreamId;
          }
          return dreamList[0]?.experience_id ?? null;
        });
      } catch (err) {
        setError(String(err));
      } finally {
        setLoadingDreams(false);
      }
    },
    [client, characterId, latestDreamId],
  );

  useEffect(() => {
    void loadDreams(true);
  }, [loadDreams]);

  useEffect(() => {
    if (!latestDreamId || latestDreamId === lastLatestRef.current) return;
    if (!dreams.some((dream) => dream.experience_id === latestDreamId)) return;
    lastLatestRef.current = latestDreamId;
    if (dreaming) {
      setSelectedId(latestDreamId);
      setStreamRefresh((value) => value + 1);
    }
  }, [latestDreamId, dreaming, dreams]);

  useEffect(() => {
    if (!selectedId) {
      setEvents([]);
      return;
    }
    let stale = false;
    setLoadingStream(true);
    setError("");
    client
      .getExperienceStream(characterId, selectedId)
      .then((res) => {
        if (!stale) setEvents((res.events ?? []) as TimelineEvent[]);
      })
      .catch((err) => {
        if (!stale) setError(String(err));
      })
      .finally(() => {
        if (!stale) setLoadingStream(false);
      });
    return () => {
      stale = true;
    };
  }, [client, characterId, selectedId, streamRefresh]);

  useEffect(() => {
    const active = Boolean(liveState?.active);
    if (!active && wasLiveRef.current) {
      void loadDreams(false);
      setStreamRefresh((value) => value + 1);
    }
    wasLiveRef.current = active;
  }, [liveState?.active, loadDreams]);

  const selectedDream = useMemo(
    () => dreams.find((dream) => dream.experience_id === selectedId) ?? null,
    [dreams, selectedId],
  );
  const selectedLiveState = dreamLiveForSelected(liveState, selectedId, latestDreamId);
  const committedSteps = useMemo(() => parseDreamSteps(events), [events]);
  const committedStepIds = useMemo(
    () => new Set(committedSteps.map((step) => step.eventId)),
    [committedSteps],
  );
  const liveSteps = useMemo(
    () =>
      (selectedLiveState?.steps ?? [])
        .filter((step) => !step.eventId || !committedStepIds.has(step.eventId))
        .map(
          (step): DreamStep => ({
            eventId: step.eventId ?? `live-${step.step}`,
            occurredAt: Date.now(),
            reasoning: step.reasoning,
            message: step.text,
            tools: step.tools.map((tool) => ({
              callId: tool.callId,
              toolName: tool.toolName,
              argumentsJson: "",
              output: tool.status === "running" ? "running…" : tool.status,
              isError: tool.status === "error",
            })),
          }),
        ),
    [selectedLiveState?.steps, committedStepIds],
  );
  const cleanable = dreams.filter((dream) => dream.status === "completed" && !dream.stream_archived);
  const previewRows = preview?.characters.reduce((sum, item) => sum + (item.rows ?? 0), 0) ?? 0;
  const previewBytes = preview?.characters.reduce((sum, item) => sum + (item.bytes ?? 0), 0) ?? 0;
  const previewBlocked = (preview?.characters ?? [])
    .map((item) => item.blocked)
    .filter(Boolean)
    .join(" · ");

  function toggleCleanup(experienceId: string) {
    setPreview(null);
    setCleanupError("");
    setSelectedForCleanup((prev) => {
      const next = new Set(prev);
      if (next.has(experienceId)) next.delete(experienceId);
      else next.add(experienceId);
      return next;
    });
  }

  async function handlePreviewCleanup() {
    if (selectedForCleanup.size === 0) {
      setCleanupError(t.noSelection);
      return;
    }
    setCleanupBusy(true);
    setCleanupError("");
    setCleanupMessage("");
    try {
      const result = await client.compactLedger({
        dry_run: true,
        experience_ids: Array.from(selectedForCleanup),
      });
      setPreview(result);
    } catch (err) {
      setCleanupError(err instanceof Error ? err.message : String(err));
    } finally {
      setCleanupBusy(false);
    }
  }

  async function handleConfirmCleanup() {
    if (selectedForCleanup.size === 0) {
      setCleanupError(t.noSelection);
      return;
    }
    setCleanupBusy(true);
    setCleanupError("");
    try {
      const result = await client.compactLedger({
        dry_run: false,
        confirm: true,
        experience_ids: Array.from(selectedForCleanup),
      });
      const blocked = result.characters.map((item) => item.blocked).filter(Boolean);
      if (blocked.length > 0) {
        setCleanupError(blocked.join(" · "));
        return;
      }
      setPreview(null);
      setSelectedForCleanup(new Set());
      setCleanupMessage(t.cleaned);
      await loadDreams(false);
      setStreamRefresh((value) => value + 1);
    } catch (err) {
      setCleanupError(err instanceof Error ? err.message : String(err));
    } finally {
      setCleanupBusy(false);
    }
  }

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 no-drag"
      role="dialog"
      aria-modal="true"
      aria-label={t.title}
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="w-[760px] max-w-[96vw] max-h-[88vh] rounded-xl border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] shadow-2xl flex flex-col overflow-hidden text-xs select-text">
        <header className="flex items-center justify-between gap-3 border-b border-[var(--border)] px-4 py-3">
          <div className="min-w-0">
            <strong className="block truncate">
              {t.title} · {characterName}
            </strong>
            <span className="text-[11px] text-[var(--fg-muted)]">
              {selectedLiveState?.active
                ? t.live
                : selectedDream
                  ? formatTime(selectedDream.last_active_at, locale)
                  : ""}
            </span>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="shrink-0 cursor-pointer text-[var(--fg-muted)] hover:text-[var(--fg)]"
          >
            {t.close}
          </button>
        </header>

        <div className="flex-1 overflow-y-auto p-4 space-y-4">
          {error && (
            <p role="alert" className="rounded-md border border-[var(--border)] p-2 text-[var(--danger)]">
              {error}
            </p>
          )}

          {selectedLiveState?.error && (
            <p role="alert" className="rounded-md border border-[var(--border)] p-2 text-[var(--danger)]">
              {selectedLiveState.error}
            </p>
          )}

          {loadingDreams ? (
            <p className="text-[var(--fg-muted)]">{t.loading}</p>
          ) : dreams.length === 0 ? (
            <p className="text-[var(--fg-muted)]">{t.noDreams}</p>
          ) : (
            <>
              <label className="flex items-center gap-2">
                <span className="text-[11px] text-[var(--fg-muted)]">{t.choose}</span>
                <select
                  value={selectedId ?? ""}
                  onChange={(event) => {
                    setSelectedId(event.target.value || null);
                    setPreview(null);
                    setCleanupError("");
                  }}
                  className="min-w-0 flex-1 rounded border border-[var(--border)] bg-[var(--bg)] px-2 py-1 text-xs"
                >
                  {dreams.map((dream) => (
                    <option key={dream.experience_id} value={dream.experience_id}>
                      {(dream.title ?? "Dream") +
                        " · " +
                        formatTime(dream.last_active_at, locale) +
                        (dream.stream_archived ? " · archived" : "")}
                    </option>
                  ))}
                </select>
              </label>

              {selectedDream && (
                <section className="space-y-3">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[10px] text-[var(--fg-muted)]">
                      {dreamScopeLabel(selectedDream)}
                    </span>
                    <span className="text-[10px] text-[var(--fg-muted)]">
                      {selectedDream.status === "completed" ? "completed" : "active"}
                    </span>
                  </div>

                  <div className="rounded-lg border border-[var(--border)] bg-[var(--bg)]/50 p-3">
                    <div className="mb-1 text-[10px] uppercase tracking-wider text-[var(--fg-muted)]">
                      {t.note}
                    </div>
                    <p className="whitespace-pre-wrap break-words leading-relaxed">
                      {selectedDream.summary?.trim() ? selectedDream.summary : t.noNote}
                    </p>
                  </div>

                  {selectedDream.stream_archived && (
                    <p className="rounded-md border border-[var(--border)] p-2 text-[var(--fg-muted)]">
                      {t.archived}
                    </p>
                  )}

                  <div className="space-y-2">
                    <div className="flex items-center justify-between">
                      <span className="text-[11px] font-medium">{t.steps}</span>
                      {selectedLiveState?.active && (
                        <span className="flex items-center gap-1.5 text-[10px] text-[var(--accent)]">
                          <span className="inline-block h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--accent)]" />
                          {t.live}
                        </span>
                      )}
                    </div>
                    {loadingStream && events.length === 0 ? (
                      <p className="text-[var(--fg-muted)]">{t.loading}</p>
                    ) : (
                      <>
                        {committedSteps.map((step) => (
                          <StepCard key={step.eventId} step={step} locale={locale} />
                        ))}
                        {liveSteps.map((step) => (
                          <StepCard key={step.eventId} step={step} locale={locale} live />
                        ))}
                        {committedSteps.length === 0 &&
                          liveSteps.length === 0 &&
                          !selectedDream.stream_archived && (
                            <p className="text-[var(--fg-muted)]">{t.emptySteps}</p>
                          )}
                        {committedSteps.length === 0 &&
                          liveSteps.length === 0 &&
                          selectedDream.stream_archived && null}
                      </>
                    )}
                  </div>
                </section>
              )}

              <details className="rounded-lg border border-[var(--border)] p-3">
                <summary className="cursor-pointer text-[11px] font-medium">{t.cleanupTitle}</summary>
                <div className="mt-3 space-y-3">
                  <p className="text-[11px] leading-relaxed text-[var(--fg-muted)]">{t.cleanupHint}</p>
                  <div className="space-y-1.5">
                    {dreams.map((dream) => {
                      const checkable = dream.status === "completed" && !dream.stream_archived;
                      return (
                        <label
                          key={dream.experience_id}
                          className={`flex items-center gap-2 rounded border border-[var(--border)] px-2 py-1.5 ${
                            checkable ? "cursor-pointer" : "opacity-60"
                          }`}
                        >
                          <input
                            type="checkbox"
                            disabled={!checkable}
                            checked={selectedForCleanup.has(dream.experience_id)}
                            onChange={() => toggleCleanup(dream.experience_id)}
                          />
                          <span className="min-w-0 flex-1 truncate">
                            {(dream.title ?? "Dream") + " · " + formatTime(dream.last_active_at, locale)}
                          </span>
                          <span className="text-[10px] text-[var(--fg-muted)]">
                            {dream.stream_archived ? "archived" : dream.status}
                          </span>
                        </label>
                      );
                    })}
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      disabled={cleanable.length === 0}
                      onClick={() => setSelectedForCleanup(new Set(cleanable.map((d) => d.experience_id)))}
                      className="rounded border border-[var(--border)] px-2 py-1 text-[11px] hover:border-[var(--accent)] disabled:opacity-50 cursor-pointer"
                    >
                      {t.selectAll}
                    </button>
                    <button
                      type="button"
                      disabled={selectedForCleanup.size === 0}
                      onClick={() => {
                        setSelectedForCleanup(new Set());
                        setPreview(null);
                      }}
                      className="rounded border border-[var(--border)] px-2 py-1 text-[11px] hover:border-[var(--accent)] disabled:opacity-50 cursor-pointer"
                    >
                      {t.clearSelection}
                    </button>
                    <button
                      type="button"
                      disabled={cleanupBusy || selectedForCleanup.size === 0}
                      onClick={() => void handlePreviewCleanup()}
                      className="rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] px-2.5 py-1 text-[11px] disabled:opacity-50 cursor-pointer"
                    >
                      {cleanupBusy ? t.previewing : t.preview}
                    </button>
                  </div>
                  {previewBlocked && (
                    <p role="alert" className="text-[var(--danger)]">{previewBlocked}</p>
                  )}
                  {preview && !previewBlocked && (
                    <div className="space-y-2 rounded-md border border-[var(--border)] p-2.5">
                      <p>{t.previewSummary(selectedForCleanup.size, previewRows, previewBytes)}</p>
                      <p className="text-[var(--fg-muted)]">{t.confirmWarning}</p>
                      <div className="flex items-center gap-2">
                        <button
                          type="button"
                          disabled={cleanupBusy}
                          onClick={() => void handleConfirmCleanup()}
                          className="rounded border border-[var(--danger)] px-2.5 py-1 text-[11px] text-[var(--danger)] disabled:opacity-50 cursor-pointer"
                        >
                          {cleanupBusy ? t.cleaning : t.confirm}
                        </button>
                        <button
                          type="button"
                          disabled={cleanupBusy}
                          onClick={() => setPreview(null)}
                          className="rounded border border-[var(--border)] px-2 py-1 text-[11px] disabled:opacity-50 cursor-pointer"
                        >
                          {t.cancel}
                        </button>
                      </div>
                    </div>
                  )}
                  {cleanupError && (
                    <p role="alert" className="text-[var(--danger)]">{cleanupError}</p>
                  )}
                  {cleanupMessage && <p className="text-[var(--accent)]">{cleanupMessage}</p>}
                  <p className="text-[10px] text-[var(--fg-muted)]">{t.localOnlyHint}</p>
                </div>
              </details>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
