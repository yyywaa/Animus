import { useEffect, useRef, useState } from "react";
import { QRCodeSVG } from "qrcode.react";
import type { AnimusClient, CharacterConfig, PeerRecord } from "@animus/client";
import type { Locale } from "../i18n";

const DAY_MS = 24 * 60 * 60 * 1000;
const TTL_OPTIONS = [
  { key: "never", ms: null },
  { key: "7d", ms: 7 * DAY_MS },
  { key: "30d", ms: 30 * DAY_MS },
  { key: "90d", ms: 90 * DAY_MS },
] as const;

const labels = {
  zh: { title: "扫码配对、角色托管与诊断", start: "生成手机配对码", help: "用 Android 的节点配对页扫码。两分钟有效，只能使用一次。", confirm: "核对手机 ID 后仅授予查看设备和聊天权限", cancel: "取消", done: "已配对", close: "关闭", online: "在线", restricted: "在线 · 权限不足", unreachable: "无法连接", timeout: "超时", probing: "正在连接", capabilities: "可用工具", hint: "每 15 秒重试。仅作为客户端的手机可能无法响应探测。", expired: "邀请码已失效，请重新生成。", ttlLabel: "授权有效期", never: "永不过期", d7: "7 天", d30: "30 天", d90: "90 天", saveTtl: "更新", ttlSaved: "有效期已更新", ttlExpired: "已过期", ttlUntil: "有效期至" },
  en: { title: "Pair, host & diagnose", start: "Generate phone QR", help: "Scan from Android pairing. Single use, expires in two minutes.", confirm: "Verify phone ID and grant metadata + chat only", cancel: "Cancel", done: "Paired", close: "Close", online: "Online", restricted: "Online · Restricted", unreachable: "Unreachable", timeout: "Timeout", probing: "Checking", capabilities: "Available tools", hint: "Retries every 15 seconds. Client-only phones may not respond.", expired: "Invitation expired. Generate a new code.", ttlLabel: "Access expiry", never: "Never expires", d7: "7 days", d30: "30 days", d90: "90 days", saveTtl: "Update", ttlSaved: "Expiry updated", ttlExpired: "Expired", ttlUntil: "Expires" },
  ja: { title: "ペアリング・配置・診断", start: "スマホ用QRを発行", help: "Androidのペアリング画面でスキャン。2分間、1回限り有効です。", confirm: "IDを確認して端末情報とチャットのみ許可", cancel: "キャンセル", done: "接続済み", close: "閉じる", online: "オンライン", restricted: "オンライン・権限不足", unreachable: "接続不可", timeout: "タイムアウト", probing: "確認中", capabilities: "ツール", hint: "15秒ごとに再試行。クライアント専用端末は応答しない場合があります。", expired: "期限切れ。再発行してください。", ttlLabel: "有効期限", never: "無期限", d7: "7日", d30: "30日", d90: "90日", saveTtl: "更新", ttlSaved: "有効期限を更新しました", ttlExpired: "期限切れ", ttlUntil: "期限" },
};

function ttlOptionLabel(t: (typeof labels)[Locale], key: (typeof TTL_OPTIONS)[number]["key"]) {
  if (key === "7d") return t.d7;
  if (key === "30d") return t.d30;
  if (key === "90d") return t.d90;
  return t.never;
}

const hosting = {
  zh: {
    action: "托管当前角色", confirm: "允许此设备读取该角色的历史与后续记忆，发送配置和角色密钥？即使传输失败，已签发的授权仍会保留。",
    installed: "角色已安装，历史同步进度请在目标设备确认。", pending: "角色已安装，本机云同步未完成。",
    noCloud: "目标节点未配置云同步。请在目标节点配置同一 Cloudflare 账本。",
    waiting: "目标节点尚未收到最新角色策略。请稍后刷新手机列表，若仍为空请检查目标节点同步状态。",
    restricted: "仅同一所有者的完整领地设备可托管角色。",
  },
  en: {
    action: "Host current character", confirm: "Send the config and character keys and grant access to past and future memories? Grants persist if transfer fails.",
    installed: "Installed. Check history sync on the receiving device.", pending: "Installed. Local cloud sync is incomplete.",
    noCloud: "Cloud sync is off on the target. Configure the same Cloudflare ledger there.",
    waiting: "The target is waiting for the latest character policy. Refresh the phone list shortly, then check target sync if still empty.",
    restricted: "Hosting requires a FullTerritory device of the same owner.",
  },
  ja: {
    action: "現在のキャラクターを配置", confirm: "設定とキャラクター鍵を送信し、過去と今後の記憶へのアクセスを許可しますか？転送に失敗しても付与済みの権限は残ります。",
    installed: "配置しました。履歴の同期状況は受信側で確認してください。", pending: "配置しました。クラウド同期が完了していません。",
    noCloud: "対象ノードのクラウド同期が未設定です。同じ Cloudflare 台帳を設定してください。",
    waiting: "対象ノードは最新のキャラクターポリシーを待っています。少し待ってスマホで更新し、空のままなら対象の同期状態を確認してください。",
    restricted: "同じ所有者の FullTerritory 端末が必要です。",
  },
};

type Invitation = Awaited<ReturnType<AnimusClient["createInvitation"]>>;
type Probe = Awaited<ReturnType<AnimusClient["probePeer"]>>;

function DeviceStatus({ peer, client, locale, character, refresh }: {
  peer: PeerRecord; client: AnimusClient; locale: Locale; character: CharacterConfig | null; refresh: () => Promise<void>;
}) {
  const h = hosting[locale];
  const [sending, setSending] = useState(false);
  const [savingTtl, setSavingTtl] = useState(false);
  const [ttlKey, setTtlKey] = useState<(typeof TTL_OPTIONS)[number]["key"]>(peer.expires_at ? "7d" : "never");
  const [message, setMessage] = useState("");

  async function saveExpiry() {
    setSavingTtl(true);
    setMessage("");
    try {
      const ttlMs = TTL_OPTIONS.find((o) => o.key === ttlKey)?.ms ?? null;
      await client.setPeerExpiry(peer.peer_id, ttlMs);
      await refresh();
      setMessage(t.ttlSaved);
    } catch (error) {
      setMessage(String(error));
    } finally {
      setSavingTtl(false);
    }
  }

  async function host() {
    if (!character || !window.confirm(
      `${character.display_name} (${character.character_id}) → ${peer.label}\n${peer.peer_id}\n\n${h.confirm}`
    )) return;
    setSending(true);
    setMessage("");
    try {
      const target = await client.authorizeAndHost(character.character_id, peer.peer_id);
      const sync = await client.triggerPrioritySync().catch(() => null);
      const notices = [];
      if (!sync?.cloud_configured || sync.rejected_count) notices.push(h.pending);
      if (target.cloud_configured === false) notices.push(h.noCloud);
      else if (target.policy_ready === false) notices.push(h.waiting);
      setMessage(notices.join(" ") || h.installed);
    } catch (error) {
      setMessage(String(error));
    } finally {
      setSending(false);
    }
  }

  const t = labels[locale];
  const [result, setResult] = useState<Probe>();
  useEffect(() => {
    let closed = false;
    let timer: number;
    async function poll() {
      try {
        const status = await client.probePeer(peer.peer_id);
        if (!closed) setResult(status);
      } catch {
        if (!closed) setResult({ status: "unreachable" });
      }
      if (!closed) timer = window.setTimeout(poll, 15000);
    }
    void poll();
    return () => { closed = true; clearTimeout(timer); };
  }, [peer.peer_id, client]);
  return <div className="py-3 border-t border-[var(--border)] space-y-1">
    <div className="flex gap-3">
      <strong>{peer.label}</strong>
      <span className="ml-auto">{result ? t[result.status] : t.probing}</span>
      {result?.latency_ms != null && <span>{result.latency_ms} ms</span>}
    </div>
    <p className="font-mono text-[var(--fg-muted)] break-all">{peer.peer_id}</p>
    <div className="flex flex-wrap items-center gap-2 pt-0.5 text-[11px]">
      <span className={peer.expires_at && peer.expires_at <= Date.now() ? "text-[var(--danger)]" : "text-[var(--fg-muted)]"}>
        {t.ttlLabel}:{" "}
        {peer.expires_at == null
          ? t.never
          : peer.expires_at <= Date.now()
            ? `${t.ttlExpired} (${new Date(peer.expires_at).toLocaleDateString()})`
            : `${t.ttlUntil} ${new Date(peer.expires_at).toLocaleDateString()}`}
      </span>
      <select
        value={ttlKey}
        onChange={(e) => setTtlKey(e.target.value as (typeof TTL_OPTIONS)[number]["key"])}
        className="px-1.5 py-0.5 rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] text-[11px]"
      >
        {TTL_OPTIONS.map((opt) => (
          <option key={opt.key} value={opt.key}>{ttlOptionLabel(t, opt.key)}</option>
        ))}
      </select>
      <button
        type="button"
        disabled={savingTtl}
        onClick={() => void saveExpiry()}
        className="px-2 py-0.5 rounded border border-[var(--border)] hover:border-[var(--accent)] text-[var(--fg)] cursor-pointer disabled:opacity-50"
      >
        {t.saveTtl}
      </button>
    </div>
    {result?.tools && <details>
      <summary className="cursor-pointer">{result.device} · {t.capabilities} ({result.tools.length})</summary>
      <p className="break-words pt-2">{result.tools.join(" · ")}</p>
    </details>}
    {character && result?.status === "online" && (result.same_owner_territory ?
      <button type="button" disabled={sending} onClick={() => void host()}
        className="cursor-pointer text-[var(--accent)] disabled:opacity-50">
        {h.action} · {character.display_name}{sending ? " …" : ""}
      </button> : <p className="text-[var(--fg-muted)]">{h.restricted}</p>)}
    {message && <p role="status" className="break-words">{message}</p>}
    {result?.reason && <span>{result.reason}</span>}
  </div>;
}

export function DevicePanel({ client, peers, locale, refresh, character }: {
  character: CharacterConfig | null;
  client: AnimusClient; peers: PeerRecord[]; locale: Locale; refresh: () => Promise<void>;
}) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const [open, setOpen] = useState(false);
  const [invite, setInvite] = useState<Invitation>();
  const [candidate, setCandidate] = useState<string | null>(null);
  const [inviteTtlKey, setInviteTtlKey] = useState<(typeof TTL_OPTIONS)[number]["key"]>("never");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const active = useRef<string | undefined>(undefined);

  function cancel() {
    const token = active.current;
    active.current = undefined;
    if (token) void client.finishInvitation(token).catch(() => {});
    setInvite(undefined);
    setCandidate(null);
  }

  useEffect(() => () => {
    if (active.current) void client.finishInvitation(active.current).catch(() => {});
  }, [client]);

  useEffect(() => {
    if (!invite) return;
    let timer: number;
    async function poll(token: string) {
      try {
        const status = await client.invitationStatus(token);
        if (active.current !== token) return;
        setCandidate(status.candidate);
        timer = window.setTimeout(() => void poll(token), 1500);
      } catch (e) {
        if (active.current !== token) return;
        cancel();
        setNotice(String(e).includes("(410)") ? t.expired : String(e));
      }
    }
    void poll(invite.token);
    return () => clearTimeout(timer);
  }, [invite, client, t]);

  async function handle() {
    setBusy(true);
    setNotice("");
    try {
      if (invite && candidate) {
        const ttlMs = TTL_OPTIONS.find((o) => o.key === inviteTtlKey)?.ms ?? null;
        await client.finishInvitation(invite.token, candidate, ttlMs);
        active.current = undefined;
        setInvite(undefined);
        setCandidate(null);
        setNotice(t.done);
        await refresh();
      } else {
        const created = await client.createInvitation();
        if (!dialog.current?.open) {
          await client.finishInvitation(created.token);
          return;
        }
        active.current = created.token;
        setInvite(created);
      }
    } catch (e) { setNotice(String(e)); }
    finally { setBusy(false); }
  }

  return <>
    <button className="ml-auto mr-4 text-xs text-[var(--accent)] cursor-pointer"
      onClick={() => { setOpen(true); dialog.current?.showModal(); }}>{t.title}</button>
    <dialog ref={dialog} onClose={() => { setOpen(false); cancel(); setNotice(""); }} aria-label={t.title}
      className="m-auto bg-[var(--surface)] text-[var(--fg)] rounded-xl max-h-[85vh] w-[540px] max-w-[90vw] p-5 shadow-lg backdrop:bg-black/45 text-xs space-y-4">
      <header className="flex justify-between items-center">
        <strong>{t.title}</strong>
        <button type="button" onClick={() => dialog.current?.close()}>{t.close}</button>
      </header>
      {notice && <p role="status" className="break-words">{notice}</p>}
      {invite && !candidate && <>
        <p>{t.help}</p>
        <QRCodeSVG className="mx-auto max-w-full" value={JSON.stringify(invite)} level="M" marginSize={4} size={300} />
      </>}
      {candidate && <>
        <pre className="font-mono break-all whitespace-pre-wrap">{candidate}</pre>
        <label className="flex items-center gap-2">
          <span className="text-[var(--fg-muted)]">{t.ttlLabel}</span>
          <select
            value={inviteTtlKey}
            onChange={(e) => setInviteTtlKey(e.target.value as (typeof TTL_OPTIONS)[number]["key"])}
            className="px-2 py-1 rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)]"
          >
            {TTL_OPTIONS.map((opt) => (
              <option key={opt.key} value={opt.key}>{ttlOptionLabel(t, opt.key)}</option>
            ))}
          </select>
        </label>
      </>}
      <div className="flex items-center gap-4">
        {(!invite || candidate) && <button type="button" disabled={busy}
          className="rounded-md bg-[var(--accent-soft)] text-[var(--accent)] cursor-pointer px-3 py-2"
          onClick={() => void handle()}>{candidate ? t.confirm : t.start}</button>}
        {invite && <button type="button" disabled={busy} onClick={cancel}>{t.cancel}</button>}
      </div>
      <p className="text-[var(--fg-muted)]">{t.hint}</p>
      {open && peers.map(peer => <DeviceStatus character={character} key={peer.peer_id + ":" + character?.character_id} peer={peer} client={client} locale={locale} refresh={refresh} />)}
    </dialog>
  </>;
}
