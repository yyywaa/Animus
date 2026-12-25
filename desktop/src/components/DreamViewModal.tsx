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
  const lastLatestRef = useRef<string | null>(null);
  const reloadedForLatestRef = useRef<string | null>(null);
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
    if (!dreams.some((dream) => dream.experience_id === latestDreamId)) {
      if (reloadedForLatestRef.current !== latestDreamId) {
        reloadedForLatestRef.current = latestDreamId;
        void loadDreams(true);
      }
      return;
    }
    lastLatestRef.current = latestDreamId;
    if (dreaming) {
      setSelectedId(latestDreamId);
      setStreamRefresh((value) => value + 1);
    }
  }, [latestDreamId, dreaming, dreams, loadDreams]);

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
                  onChange={(event) => setSelectedId(event.target.value || null)}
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
            </>
          )}
        </div>
      </div>
    </div>
  );
}
