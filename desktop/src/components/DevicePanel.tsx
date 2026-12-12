import { useEffect, useRef, useState } from "react";
import { QRCodeSVG } from "qrcode.react";
import type { AnimusClient, PeerRecord } from "@animus/client";
import type { Locale } from "../i18n";

const labels = {
  zh: { title: "扫码与连接诊断", start: "生成手机配对码", help: "用 Android 的节点配对页扫码。两分钟有效，只能使用一次。", confirm: "核对手机 ID 后仅授予查看设备和聊天权限", cancel: "取消", done: "已配对", close: "关闭", online: "在线", restricted: "在线 · 权限不足", unreachable: "无法连接", timeout: "超时", probing: "正在连接", capabilities: "可用工具", hint: "每 15 秒重试。仅作为客户端的手机可能无法响应探测。", expired: "邀请码已失效，请重新生成。" },
  en: { title: "Pair & diagnose", start: "Generate phone QR", help: "Scan from Android pairing. Single use, expires in two minutes.", confirm: "Verify phone ID and grant metadata + chat only", cancel: "Cancel", done: "Paired", close: "Close", online: "Online", restricted: "Online · Restricted", unreachable: "Unreachable", timeout: "Timeout", probing: "Checking", capabilities: "Available tools", hint: "Retries every 15 seconds. Client-only phones may not respond.", expired: "Invitation expired. Generate a new code." },
  ja: { title: "QRと接続診断", start: "スマホ用QRを発行", help: "Androidのペアリング画面でスキャン。2分間、1回限り有効です。", confirm: "IDを確認して端末情報とチャットのみ許可", cancel: "キャンセル", done: "接続済み", close: "閉じる", online: "オンライン", restricted: "オンライン・権限不足", unreachable: "接続不可", timeout: "タイムアウト", probing: "確認中", capabilities: "ツール", hint: "15秒ごとに再試行。クライアント専用端末は応答しない場合があります。", expired: "期限切れ。再発行してください。" },
};

type Invitation = Awaited<ReturnType<AnimusClient["createInvitation"]>>;
type Probe = Awaited<ReturnType<AnimusClient["probePeer"]>>;

function DeviceStatus({ peer, client, locale }: { peer: PeerRecord; client: AnimusClient; locale: Locale }) {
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
    {result?.tools && <details>
      <summary className="cursor-pointer">{result.device} · {t.capabilities} ({result.tools.length})</summary>
      <p className="break-words pt-2">{result.tools.join(" · ")}</p>
    </details>}
    {result?.reason && <span>{result.reason}</span>}
  </div>;
}

export function DevicePanel({ client, peers, locale, refresh }: {
  client: AnimusClient; peers: PeerRecord[]; locale: Locale; refresh: () => Promise<void>;
}) {
  const t = labels[locale];
  const dialog = useRef<HTMLDialogElement>(null);
  const [open, setOpen] = useState(false);
  const [invite, setInvite] = useState<Invitation>();
  const [candidate, setCandidate] = useState<string | null>(null);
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
        await client.finishInvitation(invite.token, candidate);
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
      {candidate && <pre className="font-mono break-all whitespace-pre-wrap">{candidate}</pre>}
      <div className="flex items-center gap-4">
        {(!invite || candidate) && <button type="button" disabled={busy}
          className="rounded-md bg-[var(--accent-soft)] text-[var(--accent)] cursor-pointer px-3 py-2"
          onClick={() => void handle()}>{candidate ? t.confirm : t.start}</button>}
        {invite && <button type="button" disabled={busy} onClick={cancel}>{t.cancel}</button>}
      </div>
      <p className="text-[var(--fg-muted)]">{t.hint}</p>
      {open && peers.map(peer => <DeviceStatus key={peer.peer_id} peer={peer} client={client} locale={locale} />)}
    </dialog>
  </>;
}
