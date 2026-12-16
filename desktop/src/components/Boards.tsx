import { useEffect, useRef, useState } from "react";
import type { AnimusClient, CharacterConfig } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: { title: "群聊白板", create: "新建群聊", name: "群聊名称", members: "选择 2–8 个角色", all: "邀请所有未静音角色", mute: "点击成员切换静音", hint: "输入 @角色 ID 邀请发言", send: "发布", pass: "本轮不发言", failed: "未能回应", waiting: "等待回应", close: "关闭", you: "我", empty: "白板上的发言对群内角色可见。角色可以选择不发言。" },
  en: { title: "Group boards", create: "Create board", name: "Board name", members: "Choose 2–8 characters", all: "Invite everyone except muted members", mute: "Click a member to mute", hint: "Mention @character_id to invite", send: "Post", pass: "Passed", failed: "No response", waiting: "Waiting", close: "Close", you: "You", empty: "All board members can see public posts. Each decides whether to speak." },
  ja: { title: "グループボード", create: "ボードを作成", name: "ボード名", members: "2〜8 人を選択", all: "ミュート以外の全員を招待", mute: "メンバーを押してミュート", hint: "@キャラクターID で発言を依頼", send: "投稿", pass: "発言なし", failed: "応答なし", waiting: "応答待ち", close: "閉じる", you: "自分", empty: "投稿はメンバーに公開されます。各自が発言するかどうかを決めます。" },
};

type Board = Awaited<ReturnType<AnimusClient["readBoard"]>>;
type Directory = Awaited<ReturnType<AnimusClient["listBoards"]>>;
const field = "rounded-lg border border-[var(--border)] bg-[var(--bg)] px-3 py-2 w-full";
const button = "rounded-md px-3 py-2 cursor-pointer bg-[var(--accent-soft)] text-[var(--accent)] disabled:opacity-40";

export function Boards({ client, characters, locale }: {
  client: AnimusClient; characters: CharacterConfig[]; locale: Locale;
}) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const timeline = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [rooms, setRooms] = useState<Directory>([]);
  const [active, choose] = useState("");
  const [board, show] = useState<Board>();
  const [name, setName] = useState("");
  const [members, setMembers] = useState<string[]>([]);
  const [muted, setMuted] = useState<string[]>([]);
  const [all, setAll] = useState(false);
  const [draft, edit] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [clock, refresh] = useState(0);
  const pending = useRef<{ key: string; id: string } | null>(null);

  function switchTo(id: string) {
    choose(id); show(undefined); edit(""); setAll(false); setMuted([]); setError("");
    pending.current = null;
  }

  async function launch() {
    dialog.current?.showModal(); setOpen(true);
    try {
      const rows = await client.listBoards();
      setRooms(rows);
      switchTo(rows.find(row => row.id === active)?.id ?? rows[0]?.id ?? "");
    } catch (e) { setError(String(e)); }
  }

  useEffect(() => {
    if (!active || !open) return;
    let closed = false;
    let timer: number;
    async function poll() {
      try {
        const next = await client.readBoard(active);
        if (!closed) show(next);
      } catch (e) { if (!closed) setError(String(e)); }
      if (!closed) timer = window.setTimeout(poll, 2200);
    }
    void poll();
    return () => { closed = true; clearTimeout(timer); };
  }, [active, client, open, clock]);

  const last = board?.turns.at(-1);
  const replies = Object.keys(last?.replies ?? {}).length;
  useEffect(() => {
    if (timeline.current) timeline.current.scrollTop = timeline.current.scrollHeight;
  }, [last?.id, replies]);

  async function submit() {
    setBusy(true); setError("");
    try {
      if (!active) {
        const created = await client.createBoard(name.trim(), members);
        setRooms(await client.listBoards());
        setName(""); setMembers([]); switchTo(created.id);
      } else {
        const key = JSON.stringify([active, draft, muted, all]);
        if (pending.current?.key !== key) pending.current = { key, id: crypto.randomUUID() };
        await client.postBoard(active, { id: pending.current.id, text: draft.trim(), muted, all });
        pending.current = null;
        edit(""); refresh(n => n + 1);
      }
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  return <>
    <button type="button" className="block w-full rounded text-left px-2 py-1.5 text-xs cursor-pointer hover:bg-current/5" onClick={() => void launch()}>
      {t.title}
    </button>
    <dialog ref={dialog} aria-label={t.title} onClose={() => setOpen(false)}
      className="m-auto w-[740px] max-w-[92vw] rounded-xl bg-[var(--surface)] text-[var(--fg)] backdrop:bg-black/45 text-xs select-text">
      <header className="flex gap-3 items-center p-4 border-b border-[var(--border)]">
        <strong className="mr-auto">{t.title}</strong>
        <select disabled={busy} className="bg-[var(--bg)] p-2 rounded max-w-72" value={active} onChange={e => switchTo(e.target.value)}>
          <option value="">+ {t.create}</option>
          {rooms.map(r => <option key={r.id} value={r.id}>{r.name} ({r.members.length})</option>)}
        </select>
        <button type="button" onClick={() => dialog.current?.close()}>{t.close}</button>
      </header>
      <fieldset disabled={busy} className="p-4 space-y-3">
        {error && <p role="alert" className="text-[var(--danger)]">{error}</p>}
        {!active ? <>
          <input className={field} value={name} placeholder={t.name} maxLength={64} onChange={e => setName(e.target.value)} />
          <strong>{t.members}</strong>
          <div className="max-h-[40vh] overflow-auto grid grid-cols-2 gap-2">
            {characters.map(c => <label key={c.character_id} className="p-3 border border-[var(--border)] rounded-lg flex gap-2">
              <input type="checkbox" checked={members.includes(c.character_id)} onChange={e =>
                setMembers(e.target.checked ? [...members, c.character_id] : members.filter(m => m !== c.character_id))} />
              {c.display_name} · @{c.character_id}
            </label>)}
          </div>
          <button type="button" className={button} disabled={!name.trim() || members.length < 2 || members.length > 8} onClick={() => void submit()}>{t.create}</button>
        </> : board && <>
          <div className="flex gap-2 flex-wrap items-center">
            <span>{t.mute}</span>
            {board.members.map(id => <button key={id} type="button" aria-pressed={muted.includes(id)}
              className="p-1.5 rounded bg-[var(--surface-muted)] aria-pressed:line-through aria-pressed:opacity-50"
              onClick={() => setMuted(muted.includes(id) ? muted.filter(m => m !== id) : [...muted, id])}>@{id}</button>)}
          </div>
          <div ref={timeline} className="h-[42vh] overflow-y-auto space-y-4 rounded-lg bg-[var(--bg)] p-4">
            {!board.turns.length && <p className="text-center text-[var(--fg-muted)] py-8">{t.empty}</p>}
            {board.turns.map(turn => <article key={turn.id} className="space-y-3 whitespace-pre-wrap break-words">
              <div className="ml-auto rounded-lg bg-[var(--accent-soft)] px-3 py-2 max-w-[86%]">
                <strong>{t.you} · {new Date(turn.time).toLocaleString(locale)}</strong>
                <p className="mt-1 leading-relaxed">{turn.text}</p>
              </div>
              {turn.targets.map(id => {
                const reply = turn.replies[id];
                return <div key={id} className="rounded-lg bg-[var(--surface)] px-3 py-2 max-w-[86%]">
                  <strong>@{id}</strong>
                  <p className="mt-1 leading-relaxed">{!reply ? t.waiting : reply.status === "posted" ? reply.text :
                    reply.status === "passed" ? t.pass : t.failed}</p>
                </div>;
              })}
            </article>)}
          </div>
          <textarea className={field} rows={3} value={draft} onChange={e => edit(e.target.value)} placeholder={t.hint} />
          <div className="flex items-center justify-between">
            <label className="flex gap-2"><input type="checkbox" checked={all} onChange={e => setAll(e.target.checked)} />{t.all}</label>
            <button type="button" className={button} disabled={!draft.trim()} onClick={() => void submit()}>{t.send}</button>
          </div>
        </>}
      </fieldset>
    </dialog>
  </>;
}
