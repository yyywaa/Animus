import { useEffect, useMemo, useRef, useState } from "react";
import type { AnimusClient, CharacterConfig, ExperienceSummary } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: {
    button: "经历",
    title: "经历目录",
    search: "搜索标题、摘要或对话内容",
    tags: "按标签筛选（空格或逗号分隔）",
    device: "来源设备 ID",
    from: "开始日期",
    to: "结束日期",
    close: "关闭",
    back: "返回经历目录",
    empty: "没有符合条件的经历",
    untitled: "未命名经历",
    noSummary: "暂无摘要，点击进入可手动填写或让模型总结",
    active: "进行中",
    completed: "已归档",
    open: "维护 / 查看",
    fieldTitle: "标题",
    fieldTitlePlaceholder: "给这段经历起个好找的标题",
    fieldStatus: "状态",
    fieldTags: "标签（空格或逗号分隔）",
    fieldSummary: "摘要（写入目录，供你和角色检索）",
    fieldSummaryPlaceholder: "用 1～3 句话记下这段经历的主题、结论或待办…",
    save: "保存修改",
    saved: "已保存",
    summarize: "AI 总结",
    summarizing: "总结中…",
    showTranscript: "展开对话记录",
    hideTranscript: "收起对话记录",
    emptyTranscript: "本机暂无可展示的对话记录",
    more: "加载更早记录",
    user: "我",
    metaHit: "标题/摘要",
    hitsCount: (n: number) => `命中 ${n} 条`,
  },
  en: {
    button: "Experiences",
    title: "Experiences",
    search: "Search titles, summaries, or messages",
    tags: "Filter by tags (space or comma)",
    device: "Source device ID",
    from: "From",
    to: "Through",
    close: "Close",
    back: "Back to directory",
    empty: "No matching experiences",
    untitled: "Untitled experience",
    noSummary: "No summary yet — open to write one or generate with AI",
    active: "Active",
    completed: "Completed",
    open: "Manage",
    fieldTitle: "Title",
    fieldTitlePlaceholder: "Short, searchable title for this experience",
    fieldStatus: "Status",
    fieldTags: "Tags (space or comma)",
    fieldSummary: "Summary (indexed for you and the agent)",
    fieldSummaryPlaceholder: "1–3 sentences covering the topic, conclusions, and open items…",
    save: "Save",
    saved: "Saved",
    summarize: "AI Summarize",
    summarizing: "Summarizing…",
    showTranscript: "Show transcript",
    hideTranscript: "Hide transcript",
    emptyTranscript: "No local conversation messages for this experience",
    more: "Load older messages",
    user: "You",
    metaHit: "Title/Summary",
    hitsCount: (n: number) => `${n} matches`,
  },
  ja: {
    button: "履歴",
    title: "履歴ディレクトリ",
    search: "件名・要約・メッセージを検索",
    tags: "タグ絞り込み（空白またはカンマ区切り）",
    device: "端末 ID",
    from: "開始日",
    to: "終了日",
    close: "閉じる",
    back: "一覧に戻る",
    empty: "該当する履歴がありません",
    untitled: "無題の履歴",
    noSummary: "要約はまだありません（開いて編集または AI 要約）",
    active: "進行中",
    completed: "アーカイブ済み",
    open: "編集 / 詳細",
    fieldTitle: "件名",
    fieldTitlePlaceholder: "検索しやすい件名を入力",
    fieldStatus: "状態",
    fieldTags: "タグ（空白またはカンマ区切り）",
    fieldSummary: "要約（あなたとエージェントの検索用）",
    fieldSummaryPlaceholder: "話題・結論・残タスクを 1〜3 文で記入…",
    save: "保存",
    saved: "保存しました",
    summarize: "AI 要約",
    summarizing: "要約中…",
    showTranscript: "会話ログを表示",
    hideTranscript: "会話ログを隠す",
    emptyTranscript: "表示できるローカル会話ログがありません",
    more: "さらに古い記録",
    user: "自分",
    metaHit: "件名/要約",
    hitsCount: (n: number) => `${n} 件ヒット`,
  },
};

type SearchHitRow = Awaited<ReturnType<AnimusClient["searchExperiences"]>>[number];

const field =
  "min-w-0 border border-[var(--border)] rounded-md bg-[var(--bg)] px-2.5 py-1.5 text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]";

function parseTagInput(raw: string): string[] {
  return raw
    .split(/[\s,，]+/)
    .map((s) => s.trim().replace(/^#+/, "").toLowerCase())
    .filter(Boolean);
}

function makeSnippet(text: string, query: string, maxLen = 180): string {
  const flat = text.replace(/\s+/g, " ").trim();
  if (flat.length <= maxLen) return flat;
  const q = query.trim().toLowerCase();
  if (q) {
    const idx = flat.toLowerCase().indexOf(q);
    if (idx >= 0) {
      const start = Math.max(0, idx - 48);
      const end = Math.min(flat.length, start + maxLen);
      return (start > 0 ? "…" : "") + flat.slice(start, end) + (end < flat.length ? "…" : "");
    }
  }
  return flat.slice(0, maxLen) + "…";
}

export function ExperienceSearch({
  client,
  characters,
  selected,
  locale,
}: {
  client: AnimusClient;
  characters: CharacterConfig[];
  selected: string | null;
  locale: Locale;
}) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);

  const [character, setCharacter] = useState("");
  const [text, setText] = useState("");
  const [tagFilter, setTagFilter] = useState("");
  const [device, setDevice] = useState("");
  const [start, setStart] = useState("");
  const [end, setEnd] = useState("");

  const [experiences, setExperiences] = useState<ExperienceSummary[]>([]);
  const [hits, setHits] = useState<SearchHitRow[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [reloadTick, setReloadTick] = useState(0);

  // Detail / editor state
  const [detailId, setDetailId] = useState<string | null>(null);
  const [draftTitle, setDraftTitle] = useState("");
  const [draftSummary, setDraftSummary] = useState("");
  const [draftTags, setDraftTags] = useState("");
  const [draftStatus, setDraftStatus] = useState<"active" | "completed">("active");
  const [saving, setSaving] = useState(false);
  const [summarizing, setSummarizing] = useState(false);
  const [savedHint, setSavedHint] = useState(false);

  // Optional chronological transcript preview inside detail view
  const [transcriptOpen, setTranscriptOpen] = useState(false);
  const [transcriptRows, setTranscriptRows] = useState<SearchHitRow[]>([]);
  const [transcriptBefore, setTranscriptBefore] = useState<[number, number] | undefined>();
  const [transcriptMore, setTranscriptMore] = useState(false);
  const [transcriptBusy, setTranscriptBusy] = useState(false);

  const charName = characters.find((c) => c.character_id === character)?.display_name ?? character;
  const trimmedQuery = text.trim();

  // Load full experience directory whenever character or reloadTick changes.
  useEffect(() => {
    if (!character) return;
    let stale = false;
    setBusy(true);
    setError("");
    client
      .listExperiences(character)
      .then((list) => {
        if (!stale) setExperiences(list);
      })
      .catch((e) => {
        if (!stale) setError(String(e));
      })
      .finally(() => {
        if (!stale) setBusy(false);
      });
    return () => {
      stale = true;
    };
  }, [client, character, reloadTick]);

  // Run full-text search only when the user actually enters a keyword query.
  useEffect(() => {
    if (!character || detailId) return;
    if (!trimmedQuery) {
      setHits([]);
      return;
    }
    let stale = false;
    setBusy(true);
    setError("");
    const timer = setTimeout(async () => {
      try {
        const parsedTags = parseTagInput(tagFilter);
        const page = await client.searchExperiences(character, {
          query: trimmedQuery,
          tags: parsedTags.length ? parsedTags : undefined,
          source_device_id: device.trim() || undefined,
          since: start ? new Date(start + "T00:00:00").getTime() : undefined,
          until: end ? new Date(end + "T23:59:59.999").getTime() : undefined,
          limit: 100,
        });
        if (!stale) setHits(page);
      } catch (e) {
        if (!stale) setError(String(e));
      } finally {
        if (!stale) setBusy(false);
      }
    }, 180);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [client, character, detailId, trimmedQuery, tagFilter, device, start, end, reloadTick]);

  // Load chronological transcript lazily only when expanded in detail view.
  useEffect(() => {
    if (!character || !detailId || !transcriptOpen) return;
    let stale = false;
    setTranscriptBusy(true);
    client
      .searchExperiences(character, {
        query: "",
        experience_id: detailId,
        before: transcriptBefore,
        limit: 40,
      })
      .then((page) => {
        if (stale) return;
        const messageRows = page.filter(
          (row) => row.kind === "input_recorded" || row.kind === "agent_step_completed",
        );
        setTranscriptRows((old) => (transcriptBefore ? [...old, ...messageRows] : messageRows));
        setTranscriptMore(page.length === 40);
      })
      .catch((e) => {
        if (!stale) setError(String(e));
      })
      .finally(() => {
        if (!stale) setTranscriptBusy(false);
      });
    return () => {
      stale = true;
    };
  }, [client, character, detailId, transcriptOpen, transcriptBefore]);

  const expById = useMemo(() => {
    const map = new Map<string, ExperienceSummary>();
    for (const exp of experiences) {
      map.set(exp.experience_id, exp);
    }
    return map;
  }, [experiences]);

  const filteredDirectory = useMemo(() => {
    const reqTags = parseTagInput(tagFilter);
    const dev = device.trim();
    const sinceMs = start ? new Date(start + "T00:00:00").getTime() : null;
    const untilMs = end ? new Date(end + "T23:59:59.999").getTime() : null;
    return experiences.filter((exp) => {
      // The daytime directory intentionally keeps Dream experiences out; use "最近做梦".
      if (exp.category === "dream") return false;
      if (dev && exp.source_device_id !== dev) return false;
      if (sinceMs !== null && exp.last_active_at < sinceMs) return false;
      if (untilMs !== null && exp.created_at > untilMs) return false;
      if (reqTags.length) {
        const expTags = new Set(exp.tags ?? []);
        if (!reqTags.every((tag) => expTags.has(tag))) return false;
      }
      return true;
    });
  }, [experiences, tagFilter, device, start, end]);

  // Group keyword search hits by experience_id so we never dump raw ungrouped context walls.
  const groupedHits = useMemo(() => {
    if (!trimmedQuery) return [];
    const groups = new Map<string, SearchHitRow[]>();
    for (const row of hits) {
      const list = groups.get(row.experience_id);
      if (list) list.push(row);
      else groups.set(row.experience_id, [row]);
    }
    return Array.from(groups.entries())
      .filter(([experience_id]) => expById.get(experience_id)?.category !== "dream")
      .map(([experience_id, rows]) => ({
        experience_id,
        experience: expById.get(experience_id),
        rows,
      }));
  }, [trimmedQuery, hits, expById]);

  const activeDetail = detailId ? expById.get(detailId) : undefined;
  const chronologicalTranscript = useMemo(
    () => [...transcriptRows].reverse(),
    [transcriptRows],
  );

  function openDetail(expId: string) {
    const exp = expById.get(expId);
    setDetailId(expId);
    setDraftTitle(exp?.title ?? "");
    setDraftSummary(exp?.summary ?? "");
    setDraftTags((exp?.tags ?? []).join(" "));
    setDraftStatus(exp?.status ?? "active");
    setSavedHint(false);
    setError("");
    setTranscriptOpen(false);
    setTranscriptRows([]);
    setTranscriptBefore(undefined);
    setTranscriptMore(false);
  }

  function closeDetail() {
    setDetailId(null);
    setSavedHint(false);
    setError("");
    setTranscriptOpen(false);
    setTranscriptRows([]);
    setTranscriptBefore(undefined);
    setTranscriptMore(false);
  }

  function handleDialogClose() {
    closeDetail();
    setCharacter("");
    setText("");
    setTagFilter("");
    setDevice("");
    setStart("");
    setEnd("");
    setExperiences([]);
    setHits([]);
  }

  async function handleSave() {
    if (!character || !detailId) return;
    setSaving(true);
    setSavedHint(false);
    setError("");
    try {
      const nextTags = parseTagInput(draftTags);
      const res = await client.updateExperience(character, detailId, {
        title: draftTitle,
        summary: draftSummary,
        tags: nextTags,
        status: draftStatus,
      });
      setDraftTitle(res.title ?? "");
      setDraftSummary(res.summary ?? "");
      setDraftTags(res.tags.join(" "));
      setDraftStatus(res.status);
      setExperiences((prev) =>
        prev.map((e) =>
          e.experience_id === detailId
            ? {
                ...e,
                title: res.title,
                summary: res.summary,
                tags: res.tags,
                status: res.status,
              }
            : e,
        ),
      );
      setSavedHint(true);
      setTimeout(() => setSavedHint(false), 1800);
      setReloadTick((n) => n + 1);
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  }

  async function handleSummarize() {
    if (!character || !detailId) return;
    setSummarizing(true);
    setSavedHint(false);
    setError("");
    try {
      const res = await client.summarizeExperience(character, detailId);
      setDraftSummary(res.summary);
      setExperiences((prev) =>
        prev.map((e) =>
          e.experience_id === detailId ? { ...e, summary: res.summary } : e,
        ),
      );
      setSavedHint(true);
      setTimeout(() => setSavedHint(false), 1800);
      setReloadTick((n) => n + 1);
    } catch (e) {
      setError(String(e));
    } finally {
      setSummarizing(false);
    }
  }

  return (
    <>
      <button
        className="no-drag shrink-0 ml-auto mr-2 px-2 py-1 text-xs cursor-pointer rounded hover:bg-current/5"
        disabled={!selected}
        onClick={() => {
          setCharacter(selected ?? "");
          dialog.current?.showModal();
        }}
      >
        {t.button}
      </button>

      <dialog
        ref={dialog}
        aria-label={t.title}
        onClose={handleDialogClose}
        className="no-drag m-auto rounded-xl w-[720px] max-w-[94vw] max-h-[84vh] bg-[var(--surface)] text-[var(--fg)] backdrop:bg-black/45 text-xs select-text"
      >
        <header className="sticky top-0 z-10 bg-[var(--surface)] p-4 border-b border-[var(--border)] space-y-3">
          <div className="flex items-center justify-between gap-2">
            <strong className="truncate">
              {t.title} · {charName}
            </strong>
            <button
              type="button"
              onClick={() => dialog.current?.close()}
              className="cursor-pointer text-[var(--fg-muted)] hover:text-[var(--fg)]"
            >
              {t.close}
            </button>
          </div>

          {detailId ? (
            <div className="flex items-center justify-between gap-2 text-[var(--fg-muted)]">
              <button
                type="button"
                className="cursor-pointer text-[var(--accent)] hover:underline"
                onClick={closeDetail}
              >
                ← {t.back}
              </button>
              {activeDetail && (
                <div className="flex items-center gap-2 truncate">
                  <span className="truncate">{activeDetail.source_device_id}</span>
                  <span>·</span>
                  <time>{new Date(activeDetail.last_active_at).toLocaleString(locale)}</time>
                </div>
              )}
            </div>
          ) : (
            <div className="grid grid-cols-2 sm:grid-cols-4 gap-2">
              <input
                type="search"
                autoFocus
                maxLength={256}
                className={field + " col-span-2 sm:col-span-4"}
                placeholder={t.search}
                aria-label={t.search}
                value={text}
                onChange={(e) => setText(e.target.value)}
              />
              <input
                className={field + " col-span-2 sm:col-span-4"}
                maxLength={256}
                placeholder={t.tags}
                aria-label={t.tags}
                value={tagFilter}
                onChange={(e) => setTagFilter(e.target.value)}
              />
              <select
                className={field}
                value={character}
                onChange={(e) => {
                  closeDetail();
                  setCharacter(e.target.value);
                }}
              >
                {characters.map((c) => (
                  <option key={c.character_id} value={c.character_id}>
                    {c.display_name}
                  </option>
                ))}
              </select>
              <input
                className={field}
                value={device}
                placeholder={t.device}
                aria-label={t.device}
                onChange={(e) => setDevice(e.target.value)}
              />
              <input
                className={field}
                type="date"
                aria-label={t.from}
                title={t.from}
                value={start}
                onChange={(e) => setStart(e.target.value)}
              />
              <input
                className={field}
                type="date"
                aria-label={t.to}
                title={t.to}
                value={end}
                onChange={(e) => setEnd(e.target.value)}
              />
            </div>
          )}
        </header>

        {error && (
          <p role="alert" className="px-4 py-3 text-[var(--danger)] border-b border-[var(--border)]">
            {error}
          </p>
        )}

        {detailId ? (
          <div className="p-4 space-y-4">
            <div className="space-y-3 rounded-lg border border-[var(--border)] bg-[var(--bg)]/50 p-3.5">
              <div className="grid grid-cols-1 sm:grid-cols-3 gap-2">
                <label className="sm:col-span-2 flex flex-col gap-1">
                  <span className="text-[11px] text-[var(--fg-muted)]">{t.fieldTitle}</span>
                  <input
                    className={field}
                    value={draftTitle}
                    placeholder={t.fieldTitlePlaceholder}
                    onChange={(e) => setDraftTitle(e.target.value)}
                  />
                </label>
                <label className="flex flex-col gap-1">
                  <span className="text-[11px] text-[var(--fg-muted)]">{t.fieldStatus}</span>
                  <select
                    className={field}
                    value={draftStatus}
                    onChange={(e) => setDraftStatus(e.target.value as "active" | "completed")}
                  >
                    <option value="active">{t.active}</option>
                    <option value="completed">{t.completed}</option>
                  </select>
                </label>
              </div>

              <label className="flex flex-col gap-1">
                <span className="text-[11px] text-[var(--fg-muted)]">{t.fieldTags}</span>
                <input
                  className={field}
                  value={draftTags}
                  placeholder={t.tags}
                  onChange={(e) => setDraftTags(e.target.value)}
                />
              </label>

              <label className="flex flex-col gap-1">
                <div className="flex items-center justify-between">
                  <span className="text-[11px] text-[var(--fg-muted)]">{t.fieldSummary}</span>
                  <span className="text-[10px] text-[var(--fg-muted)]">
                    {draftSummary.trim().length} / 1000
                  </span>
                </div>
                <textarea
                  rows={4}
                  maxLength={1000}
                  className={field + " resize-y leading-relaxed"}
                  value={draftSummary}
                  placeholder={t.fieldSummaryPlaceholder}
                  onChange={(e) => setDraftSummary(e.target.value)}
                />
              </label>

              <div className="flex items-center justify-between gap-2 pt-1">
                <button
                  type="button"
                  disabled={summarizing || saving}
                  onClick={() => void handleSummarize()}
                  className="px-3 py-1.5 rounded-md border border-[var(--border)] hover:border-[var(--accent)] text-[var(--fg)] cursor-pointer disabled:opacity-50"
                >
                  {summarizing ? t.summarizing : t.summarize}
                </button>
                <div className="flex items-center gap-2">
                  {savedHint && (
                    <span className="text-[11px] text-[var(--accent)]">{t.saved}</span>
                  )}
                  <button
                    type="button"
                    disabled={saving || summarizing}
                    onClick={() => void handleSave()}
                    className="px-3.5 py-1.5 rounded-md bg-[var(--accent-soft)] text-[var(--accent)] font-medium cursor-pointer disabled:opacity-50"
                  >
                    {saving ? "…" : t.save}
                  </button>
                </div>
              </div>
            </div>

            <div className="space-y-2">
              <button
                type="button"
                onClick={() => setTranscriptOpen((v) => !v)}
                className="text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
              >
                {transcriptOpen ? `▾ ${t.hideTranscript}` : `▸ ${t.showTranscript}`}
              </button>

              {transcriptOpen && (
                <div className="rounded-lg border border-[var(--border)] divide-y divide-[var(--border)]">
                  {transcriptMore && (
                    <button
                      type="button"
                      disabled={transcriptBusy}
                      onClick={() => setTranscriptBefore(transcriptRows.at(-1)?.cursor)}
                      className="w-full py-2.5 text-[var(--accent)] cursor-pointer disabled:opacity-50"
                    >
                      {transcriptBusy ? "…" : t.more}
                    </button>
                  )}
                  {!transcriptBusy && chronologicalTranscript.length === 0 && (
                    <p className="p-4 text-center text-[var(--fg-muted)]">{t.emptyTranscript}</p>
                  )}
                  {chronologicalTranscript.map((row) => (
                    <article key={row.event_id} className="p-3 space-y-1">
                      <div className="flex items-center gap-2 text-[11px] text-[var(--fg-muted)]">
                        <strong>{row.kind === "input_recorded" ? t.user : charName}</strong>
                        <time>{new Date(row.cursor[0]).toLocaleString(locale)}</time>
                        <span className="truncate">{row.source_device_id}</span>
                      </div>
                      <p className="whitespace-pre-wrap break-words leading-relaxed">{row.text}</p>
                    </article>
                  ))}
                  {transcriptBusy && chronologicalTranscript.length === 0 && (
                    <p className="p-4 text-center text-[var(--fg-muted)]">…</p>
                  )}
                </div>
              )}
            </div>
          </div>
        ) : trimmedQuery ? (
          <div className="divide-y divide-[var(--border)]">
            {!busy && !error && groupedHits.length === 0 && (
              <p className="text-center p-8 text-[var(--fg-muted)]">{t.empty}</p>
            )}
            {groupedHits.map(({ experience_id, experience, rows }) => (
              <article key={experience_id} className="p-4 space-y-2">
                <div className="flex items-center gap-2 flex-wrap">
                  <button
                    type="button"
                    className="font-semibold text-left hover:text-[var(--accent)] cursor-pointer"
                    onClick={() => openDetail(experience_id)}
                  >
                    {experience?.title || t.untitled}
                  </button>
                  <span className="px-1.5 py-0.5 rounded bg-[var(--surface-muted)] text-[10px] text-[var(--fg-muted)]">
                    {t.hitsCount(rows.length)}
                  </span>
                  {(experience?.tags ?? rows[0]?.tags ?? []).map((tag) => (
                    <button
                      key={tag}
                      type="button"
                      className="px-1.5 py-0.5 rounded bg-[var(--surface-muted)] text-[10px] cursor-pointer hover:text-[var(--accent)]"
                      onClick={() => setTagFilter(tag)}
                    >
                      #{tag}
                    </button>
                  ))}
                  <button
                    type="button"
                    className="ml-auto shrink-0 cursor-pointer text-[var(--accent)] hover:underline"
                    onClick={() => openDetail(experience_id)}
                  >
                    {t.open}
                  </button>
                </div>

                {experience?.summary && (
                  <p className="text-[var(--fg-muted)] leading-relaxed">{experience.summary}</p>
                )}

                <div className="space-y-1.5 pl-2.5 border-l-2 border-[var(--border)]">
                  {rows.slice(0, 3).map((row) => (
                    <div key={row.event_id} className="space-y-0.5">
                      <div className="flex items-center gap-2 text-[10px] text-[var(--fg-muted)]">
                        <strong>
                          {row.kind === "input_recorded"
                            ? t.user
                            : row.kind === "agent_step_completed"
                              ? charName
                              : t.metaHit}
                        </strong>
                        <time>{new Date(row.cursor[0]).toLocaleString(locale)}</time>
                      </div>
                      <p className="text-[var(--fg-muted)] leading-snug break-words">
                        {makeSnippet(row.text, trimmedQuery)}
                      </p>
                    </div>
                  ))}
                </div>
              </article>
            ))}
          </div>
        ) : (
          <div className="divide-y divide-[var(--border)]">
            {!busy && !error && filteredDirectory.length === 0 && (
              <p className="text-center p-8 text-[var(--fg-muted)]">{t.empty}</p>
            )}
            {filteredDirectory.map((exp) => (
              <article key={exp.experience_id} className="p-4 space-y-2 hover:bg-current/[0.02]">
                <div className="flex items-center gap-2 flex-wrap">
                  <button
                    type="button"
                    className="font-semibold text-left hover:text-[var(--accent)] cursor-pointer"
                    onClick={() => openDetail(exp.experience_id)}
                  >
                    {exp.title || t.untitled}
                  </button>
                  <span
                    className={`px-1.5 py-0.5 rounded text-[10px] ${
                      exp.status === "active"
                        ? "bg-[var(--accent-soft)] text-[var(--accent)]"
                        : "bg-[var(--surface-muted)] text-[var(--fg-muted)]"
                    }`}
                  >
                    {exp.status === "active" ? t.active : t.completed}
                  </span>
                  <time className="text-[var(--fg-muted)]">
                    {new Date(exp.last_active_at).toLocaleString(locale)}
                  </time>
                  <button
                    type="button"
                    className="truncate text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
                    title={t.device}
                    onClick={() => setDevice(exp.source_device_id)}
                  >
                    {exp.source_device_id}
                  </button>
                  <button
                    type="button"
                    className="ml-auto shrink-0 cursor-pointer text-[var(--accent)] hover:underline"
                    onClick={() => openDetail(exp.experience_id)}
                  >
                    {t.open}
                  </button>
                </div>

                {exp.summary ? (
                  <p className="leading-relaxed whitespace-pre-wrap break-words">{exp.summary}</p>
                ) : (
                  <p className="text-[var(--fg-muted)] italic">{t.noSummary}</p>
                )}

                {exp.tags && exp.tags.length > 0 && (
                  <div className="flex items-center gap-1.5 flex-wrap">
                    {exp.tags.map((tag) => (
                      <button
                        key={tag}
                        type="button"
                        className="px-1.5 py-0.5 rounded bg-[var(--surface-muted)] text-[10px] cursor-pointer hover:text-[var(--accent)]"
                        onClick={() => setTagFilter(tag)}
                      >
                        #{tag}
                      </button>
                    ))}
                  </div>
                )}
              </article>
            ))}
          </div>
        )}
      </dialog>
    </>
  );
}
