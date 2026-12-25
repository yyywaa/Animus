import React, { useEffect, useMemo, useState } from "react";
import type {
  AnimusClient,
  CharacterConfig,
  NotifyPolicy,
  PhoneChatDetail,
} from "@animus/client";
import type { Messages } from "../i18n";

function shortParticipant(participant: string): string {
  if (participant.startsWith("user:u1:") && participant.length > 20) return "你";
  return participant.replace(/^(character|user):/, "");
}

const POLICY_LABELS: Record<NotifyPolicy, string> = {
  special_care: "特别关心",
  normal: "普通",
  do_not_disturb: "免打扰",
  muted: "屏蔽",
};

const PRIVACY_WARNING =
  "隐私开放提示：群聊属于开放上下文环境，角色会带着日常记忆与上下文参与对话，群内成员均可看到公开发言。确认将所选成员加入群聊？";

interface GroupSettingsDrawerProps {
  client: AnimusClient;
  t: Messages;
  characters: CharacterConfig[];
  detail: PhoneChatDetail;
  onChanged: () => Promise<void> | void;
  onLeft: () => void;
  onClose: () => void;
}

export const GroupSettingsDrawer: React.FC<GroupSettingsDrawerProps> = ({
  client,
  t,
  characters,
  detail,
  onChanged,
  onLeft,
  onClose,
}) => {
  const channelId = detail.channel_id;
  const humanParticipant =
    detail.members.find((member) => member.startsWith("user:")) ?? null;
  const [name, setName] = useState(detail.name ?? "");
  const [addSelection, setAddSelection] = useState<Set<string>>(new Set());
  const [privacyAck, setPrivacyAck] = useState(false);
  const [transferTarget, setTransferTarget] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    setName(detail.name ?? "");
    setAddSelection(new Set());
    setPrivacyAck(false);
    setTransferTarget("");
  }, [detail.channel_id, detail.name, detail.is_admin]);

  function memberLabel(member: string): string {
    if (member.startsWith("character:")) {
      const id = member.slice("character:".length);
      const found = characters.find(
        (character) =>
          character.character_id === id || character.character_uuid === id,
      );
      return found?.display_name || id;
    }
    if (member.startsWith("user:")) {
      return member === humanParticipant
        ? detail.owner_display_name || "你"
        : shortParticipant(member);
    }
    return member;
  }

  const addableCharacters = useMemo(
    () =>
      characters.filter((character) => {
        const id = character.character_id || character.character_uuid || "";
        return Boolean(id) && !detail.members.includes(`character:${id}`);
      }),
    [characters, detail.members],
  );

  async function run(action: () => Promise<void>, success: string) {
    if (busy) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await action();
      setNotice(success);
      await onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  async function handleRename(event: React.FormEvent) {
    event.preventDefault();
    const trimmed = name.trim();
    if (!trimmed) return;
    await run(
      () => client.renamePhoneGroup(channelId, trimmed).then(() => undefined),
      "群名已更新",
    );
  }

  async function handleAddMembers() {
    if (!privacyAck || addSelection.size === 0) return;
    await run(async () => {
      for (const id of addSelection) {
        await client.addPhoneMember(channelId, `character:${id}`);
      }
      setAddSelection(new Set());
      setPrivacyAck(false);
    }, "成员已添加");
  }

  async function handleRemove(member: string) {
    if (!window.confirm(`将 ${memberLabel(member)} 移出群聊？`)) return;
    await run(
      () => client.removePhoneMember(channelId, member).then(() => undefined),
      "成员已移出",
    );
  }

  async function handleTransfer() {
    if (!transferTarget) return;
    await run(
      () =>
        client.transferPhoneAdmin(channelId, transferTarget).then(() => undefined),
      "管理员已转让",
    );
  }

  async function handleDissolve() {
    if (!window.confirm(`确定解散群聊「${detail.name ?? ""}」？`)) return;
    await run(
      () => client.dissolvePhoneGroup(channelId).then(() => undefined),
      "群聊已解散",
    );
    onLeft();
  }

  async function handleLeave() {
    if (!humanParticipant) return;
    if (!window.confirm("确定退出该群聊？")) return;
    await run(
      () =>
        client
          .removePhoneMember(channelId, humanParticipant)
          .then(() => undefined),
      "已退出群聊",
    );
    onLeft();
  }

  async function handlePolicy(policy: NotifyPolicy) {
    await run(
      () => client.setPhonePolicy(channelId, policy).then(() => undefined),
      "推送设置已更新",
    );
  }

  const policyOptions: NotifyPolicy[] = [
    "special_care",
    "normal",
    "do_not_disturb",
    "muted",
  ];

  return (
    <aside className="absolute right-0 top-0 z-20 h-full w-80 max-w-[92%] overflow-y-auto border-l border-[var(--border)] bg-[var(--surface)] p-4 space-y-4 shadow-xl">
      <header className="flex items-center justify-between gap-2">
        <div className="text-sm font-semibold text-[var(--fg)]">群设置</div>
        <button
          type="button"
          onClick={onClose}
          className="px-2 py-0.5 rounded border border-[var(--border)] text-xs text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
        >
          关闭
        </button>
      </header>

      {error && (
        <div className="rounded border border-[var(--danger)] bg-[var(--surface-muted)] px-2 py-1.5 text-[11px] text-[var(--danger)] break-words">
          {error}
        </div>
      )}
      {notice && (
        <div className="rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] px-2 py-1.5 text-[11px] text-[var(--fg)]">
          {notice}
        </div>
      )}

      <section className="space-y-2">
        <div className="text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
          推送策略
        </div>
        <div className="grid grid-cols-2 gap-1.5">
          {policyOptions.map((policy) => (
            <button
              key={policy}
              type="button"
              disabled={busy || detail.policy === policy}
              onClick={() => void handlePolicy(policy)}
              className={`px-2 py-1.5 rounded border text-xs cursor-pointer disabled:cursor-default ${
                detail.policy === policy
                  ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
                  : "border-[var(--border)] text-[var(--fg-muted)] hover:text-[var(--fg)]"
              }`}
            >
              {POLICY_LABELS[policy]}
            </button>
          ))}
        </div>
      </section>

      <section className="space-y-2">
        <div className="text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
          成员（{detail.members.length}）
        </div>
        <div className="space-y-1">
          {detail.members.map((member) => (
            <div
              key={member}
              className="flex items-center justify-between gap-2 rounded border border-[var(--border)] px-2 py-1.5 text-xs"
            >
              <span className="min-w-0 truncate text-[var(--fg)]">
                {memberLabel(member)}
                {member === detail.admin && (
                  <span className="ml-1.5 text-[10px] font-mono text-[var(--accent)]">
                    管理员
                  </span>
                )}
                {member === humanParticipant && (
                  <span className="ml-1.5 text-[10px] font-mono text-[var(--fg-muted)]">
                    你
                  </span>
                )}
              </span>
              {detail.is_admin &&
                !detail.dissolved &&
                member !== humanParticipant && (
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleRemove(member)}
                    className="shrink-0 px-1.5 py-0.5 rounded border border-[var(--border)] text-[10px] text-[var(--fg-muted)] hover:text-[var(--danger)] cursor-pointer"
                  >
                    移出
                  </button>
                )}
            </div>
          ))}
        </div>
      </section>

      {!detail.is_admin && !detail.dissolved && (
        <button
          type="button"
          disabled={busy}
          onClick={() => void handleLeave()}
          className="w-full px-3 py-2 rounded border border-[var(--border)] text-xs text-[var(--fg)] hover:border-[var(--danger)] hover:text-[var(--danger)] cursor-pointer"
        >
          退出群聊
        </button>
      )}

      {detail.is_admin && !detail.dissolved && (
        <>
          <section className="space-y-2">
            <div className="text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
              修改群名
            </div>
            <form onSubmit={handleRename} className="flex gap-1.5">
              <input
                value={name}
                onChange={(event) => setName(event.target.value)}
                className="flex-1 min-w-0 px-2 py-1 rounded border border-[var(--border)] bg-[var(--bg)] text-xs text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
              />
              <button
                type="submit"
                disabled={busy || !name.trim()}
                className="px-2 py-1 rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-xs text-[var(--fg)] disabled:opacity-50 cursor-pointer"
              >
                保存
              </button>
            </form>
          </section>

          <section className="space-y-2">
            <div className="text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
              添加本机角色
            </div>
            {addableCharacters.length === 0 ? (
              <div className="text-[11px] text-[var(--fg-muted)]">
                没有可添加的本机角色
              </div>
            ) : (
              <>
                <div className="space-y-1">
                  {addableCharacters.map((character) => {
                    const id = character.character_id || character.character_uuid || "";
                    const checked = addSelection.has(id);
                    return (
                      <label
                        key={id}
                        className="flex items-center gap-2 rounded border border-[var(--border)] px-2 py-1.5 text-xs text-[var(--fg)] cursor-pointer"
                      >
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={() => {
                            setAddSelection((previous) => {
                              const next = new Set(previous);
                              if (next.has(id)) next.delete(id);
                              else next.add(id);
                              return next;
                            });
                            setPrivacyAck(false);
                          }}
                        />
                        <span className="truncate">{character.display_name}</span>
                      </label>
                    );
                  })}
                </div>
                {addSelection.size > 0 && (
                  <div className="space-y-1.5 rounded border-2 border-amber-500 bg-amber-50 p-2 text-[11px] text-amber-950">
                    <div className="leading-relaxed">{t.phonePrivacyWarning}</div>
                    <label className="flex items-start gap-1.5 cursor-pointer">
                      <input
                        type="checkbox"
                        checked={privacyAck}
                        onChange={(event) => setPrivacyAck(event.target.checked)}
                      />
                      <span>我已经确认将所选成员加入该开放群聊</span>
                    </label>
                  </div>
                )}
                <button
                  type="button"
                  disabled={busy || addSelection.size === 0 || !privacyAck}
                  onClick={() => void handleAddMembers()}
                  className="w-full px-3 py-1.5 rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-xs text-[var(--fg)] disabled:opacity-50 cursor-pointer"
                >
                  添加成员
                </button>
              </>
            )}
          </section>

          <section className="space-y-2">
            <div className="text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
              管理员
            </div>
            <div className="flex gap-1.5">
              <select
                value={transferTarget}
                onChange={(event) => setTransferTarget(event.target.value)}
                className="flex-1 min-w-0 px-2 py-1 rounded border border-[var(--border)] bg-[var(--bg)] text-xs text-[var(--fg)]"
              >
                <option value="">选择成员</option>
                {detail.members
                  .filter((member) => member !== humanParticipant)
                  .map((member) => (
                    <option key={member} value={member}>
                      {memberLabel(member)}
                    </option>
                  ))}
              </select>
              <button
                type="button"
                disabled={busy || !transferTarget}
                onClick={() => void handleTransfer()}
                className="px-2 py-1 rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-xs text-[var(--fg)] disabled:opacity-50 cursor-pointer"
              >
                转让
              </button>
            </div>
          </section>

          <button
            type="button"
            disabled={busy}
            onClick={() => void handleDissolve()}
            className="w-full px-3 py-2 rounded border border-[var(--danger)] text-xs text-[var(--danger)] hover:bg-[var(--surface-muted)] cursor-pointer"
          >
            解散群聊
          </button>
        </>
      )}

      {detail.dissolved && (
        <div className="rounded border border-[var(--border)] bg-[var(--surface-muted)] px-2 py-1.5 text-[11px] text-[var(--fg-muted)]">
          群聊已解散
        </div>
      )}
    </aside>
  );
};

interface CreateGroupDialogProps {
  client: AnimusClient;
  t: Messages;
  characters: CharacterConfig[];
  onCreated: (channelId: string) => void;
  onClose: () => void;
}

export const CreateGroupDialog: React.FC<CreateGroupDialogProps> = ({
  client,
  t,
  characters,
  onCreated,
  onClose,
}) => {
  const [name, setName] = useState("");
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [privacyAck, setPrivacyAck] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    const trimmed = name.trim();
    if (!trimmed || selected.size === 0 || !privacyAck || busy) return;
    setBusy(true);
    setError(null);
    try {
      const result = await client.createPhoneGroup(
        trimmed,
        [...selected].map((id) => `character:${id}`),
      );
      onCreated(result.channel_id);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/35 p-4">
      <form
        onSubmit={submit}
        className="w-full max-w-md rounded-lg border border-[var(--border)] bg-[var(--surface)] p-4 space-y-3 shadow-2xl"
      >
        <div className="flex items-center justify-between">
          <div className="text-sm font-semibold text-[var(--fg)]">新建群聊</div>
          <button
            type="button"
            onClick={onClose}
            className="px-2 py-0.5 rounded border border-[var(--border)] text-xs text-[var(--fg-muted)] cursor-pointer"
          >
            关闭
          </button>
        </div>
        {error && (
          <div className="rounded border border-[var(--danger)] px-2 py-1.5 text-[11px] text-[var(--danger)] break-words">
            {error}
          </div>
        )}
        <input
          autoFocus
          value={name}
          onChange={(event) => setName(event.target.value)}
          placeholder="群聊名称"
          className="w-full px-2.5 py-1.5 rounded border border-[var(--border)] bg-[var(--bg)] text-xs text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
        />
        <div className="max-h-48 overflow-y-auto space-y-1">
          {characters.map((character) => {
            const id = character.character_id || character.character_uuid || "";
            return (
              <label
                key={id}
                className="flex items-center gap-2 rounded border border-[var(--border)] px-2 py-1.5 text-xs text-[var(--fg)] cursor-pointer"
              >
                <input
                  type="checkbox"
                  checked={selected.has(id)}
                  onChange={() => {
                    setSelected((previous) => {
                      const next = new Set(previous);
                      if (next.has(id)) next.delete(id);
                      else next.add(id);
                      return next;
                    });
                    setPrivacyAck(false);
                  }}
                />
                <span className="truncate">{character.display_name}</span>
              </label>
            );
          })}
        </div>
        <div className="rounded border-2 border-amber-500 bg-amber-50 p-2 text-[11px] text-amber-950 space-y-1.5">
          <div className="leading-relaxed">{t.phonePrivacyWarning}</div>
          <label className="flex items-start gap-1.5 cursor-pointer">
            <input
              type="checkbox"
              checked={privacyAck}
              onChange={(event) => setPrivacyAck(event.target.checked)}
            />
            <span>我已经确认群聊是开放上下文环境</span>
          </label>
        </div>
        <button
          type="submit"
          disabled={busy || !name.trim() || selected.size === 0 || !privacyAck}
          className="w-full px-3 py-2 rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-xs font-medium text-[var(--fg)] disabled:opacity-50 cursor-pointer"
        >
          {busy ? "创建中…" : "创建群聊"}
        </button>
      </form>
    </div>
  );
};

export { POLICY_LABELS, PRIVACY_WARNING, shortParticipant };
