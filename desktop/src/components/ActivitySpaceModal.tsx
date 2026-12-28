import React, { useEffect, useState } from "react";
import { PeerFiles } from "./PeerFiles";
import type { Locale } from "../i18n";
import type {
  AnimusClient,
  HybridVerifyKey,
  NetworkIdentity,
  PeerRecord,
  PeerScope,
  RootIdentityResponse,
  TrustedUserRecord,
  TerritoryInboundRule,
} from "@animus/client";
import type { Messages } from "../i18n";
import { CloseIcon, TrashIcon } from "./Icons";

interface ActivitySpaceModalProps {
  client: AnimusClient;
  locale: Locale;
  t: Messages;
  characterName: string;
  identity: NetworkIdentity | null;
  rootIdentity?: RootIdentityResponse | null;
  peers: PeerRecord[];
  trustedUsers?: TrustedUserRecord[];
  onClose: () => void;
  onGrantsChanged: () => Promise<void>;
  onAddPeer: (peerId: string, label: string, scopes: PeerScope[], ttlMs?: number | null) => Promise<void>;
  onUpdatePeerExpiry?: (peerId: string, ttlMs: number | null) => Promise<void>;
  devicePanel: React.ReactNode;
  onRemovePeer: (peerId: string) => Promise<void>;
  onAddTrustedUser?: (label: string, publicKey: HybridVerifyKey) => Promise<void>;
  onVerifyTrustedUser?: (userId: string) => Promise<void>;
  onRemoveTrustedUser?: (userId: string) => Promise<void>;
}

const ALL_SCOPES: PeerScope[] = [
  "capabilities",
  "client_inbox",
  "client_chat",
  "client_admin",
  "experience_pull",
  "notify",
  "rpc_tool",
  "rpc_shell",
  "file_collect",
  "file_receive",
];

const DAY_MS = 24 * 60 * 60 * 1000;
const EXPIRY_OPTIONS = [
  { key: "never", ms: null },
  { key: "7d", ms: 7 * DAY_MS },
  { key: "30d", ms: 30 * DAY_MS },
  { key: "90d", ms: 90 * DAY_MS },
] as const;
type ExpiryKey = (typeof EXPIRY_OPTIONS)[number]["key"];

const expiryCopy = {
  zh: { label: "对方访问本机的有效期", never: "永不过期", d7: "7 天", d30: "30 天", d90: "90 天", save: "更新有效期", expired: "已过期", until: "有效期至" },
  en: { label: "Their access to this device", never: "Never expires", d7: "7 days", d30: "30 days", d90: "90 days", save: "Update expiry", expired: "Expired", until: "Expires" },
  ja: { label: "この端末へのアクセス期限", never: "無期限", d7: "7日", d30: "30日", d90: "90日", save: "期限を更新", expired: "期限切れ", until: "期限" },
};

function expiryOptionText(locale: Locale, key: ExpiryKey) {
  const c = expiryCopy[locale];
  if (key === "7d") return c.d7;
  if (key === "30d") return c.d30;
  if (key === "90d") return c.d90;
  return c.never;
}

const PRESET_WORK: PeerScope[] = [];
const PRESET_MOBILE: PeerScope[] = ["capabilities", "client_chat", "client_admin"];
const PRESET_OWN: PeerScope[] = ALL_SCOPES.filter(
  (scope) => scope !== "file_receive" && scope !== "file_collect",
);

const accessCopy = {
  zh: {
    out: "我能在对方设备上做什么", inbound: "对方能在本机做什么",
    hint: "点击节点查看双向授权。带 ✓ 的是已开启的设备权限，具体操作还受角色策略和设备信任等级限制。",
    unknown: "无法确认授权，请检查连接或更新节点。", loading: "正在核对授权…",
    configured: "本机授权（对方身份尚未在线确认）", me: "我的账号", refresh: "刷新授权", close: "关闭",
    edit: "勾选即保存，仅限这台设备和该账号的角色。", shared: "其他规则也已授权", all: "该账号的所有设备", device: "仅此设备", own: "该账号的角色", any: "所有角色", saved: "已保存", saving: "保存中…", readOnly: "由对方设置",
    pair: "仅授权使用我账号的这台设备。对方要允许我访问，需在对方设备上设置。",
  },
  en: {
    out: "What I can do on their device", inbound: "What they can do here",
    hint: "Select a node to compare access. ✓ marks enabled device grants. Character policies and device trust still apply.",
    unknown: "Access unknown. Check the connection or update the node.", loading: "Checking access…",
    configured: "Local grants (identity unconfirmed)", me: "My account", refresh: "Refresh access", close: "Close",
    edit: "Changes save immediately for this device and this account’s characters.", shared: "Also granted by other rules", all: "All devices on this account", device: "Only this device", own: "Account’s characters", any: "All characters", saved: "Saved", saving: "Saving…", readOnly: "Managed by the other device",
    pair: "Only this device using my account gets these grants. Set up reverse access on the other device.",
  },
  ja: {
    out: "相手の端末で私ができること", inbound: "この端末で相手ができること",
    hint: "ノードを選ぶと双方の権限を確認できます。✓ は有効な端末権限です。キャラクターの設定と端末の信頼レベルも適用されます。",
    unknown: "確認できません。接続とノードのバージョンをご確認ください。", loading: "確認中…",
    configured: "ローカル設定（相手の本人確認前）", me: "自分のアカウント", refresh: "権限を更新", close: "閉じる",
    edit: "この端末とアカウントのキャラクターに即時保存します。", shared: "他のルールでも許可", all: "アカウントの全端末", device: "この端末のみ", own: "アカウントのキャラクター", any: "全キャラクター", saved: "保存済み", saving: "保存中…", readOnly: "相手側で設定",
    pair: "自分のアカウントを使うこの端末だけに許可します。逆方向は相手の端末で設定してください。",
  },
};

function DeviceAccess({ client, peer, locale, t, rootIdentity, trustedUsers, onGrantsChanged }: Pick<
  ActivitySpaceModalProps, "client" | "locale" | "t" | "rootIdentity" | "trustedUsers" | "onGrantsChanged"
> & { peer: PeerRecord }) {
  const copy = accessCopy[locale];
  const [result, setResult] = useState<Awaited<ReturnType<AnimusClient["peerGrants"]>> | null>();
  const [rules, setRules] = useState<TerritoryInboundRule[]>();
  const [refresh, setRefresh] = useState(0);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");

  useEffect(() => {
    let stale = false;
    setResult(undefined);
    setRules(undefined);
    setError("");
    setNotice("");
    client.listTerritoryRules().then(data => {
      if (!stale) setRules(data);
    }).catch(e => { if (!stale) setError(String(e)); });
    client.peerGrants(peer.peer_id).catch(() => null).then(data => {
      if (!stale) setResult(data);
    });
    return () => { stale = true; };
  }, [client, peer.peer_id, refresh]);

  const expired = peer.expires_at != null && peer.expires_at <= Date.now();
  const boundUsers = new Set(rules?.filter(r => r.device_id === peer.peer_id).map(r => r.user_id));
  const owner = result?.owner || peer.owner_user_id ||
    (boundUsers.size === 1 ? [...boundUsers][0] : boundUsers.size === 0 ? rootIdentity?.user_id : null);
  const label = owner === rootIdentity?.user_id ? copy.me : trustedUsers?.find(u => u.user_id === owner)?.label;
  const matching = rules?.filter(r => r.enabled && r.user_id === owner && (!r.device_id || r.device_id === peer.peer_id)) ?? [];
  const direct = matching.find(r => r.device_id === peer.peer_id && r.target.kind === "any_of_owner");
  const others = matching.filter(r => r !== direct);
  const inherited = new Set(others.flatMap(r => r.scopes));

  async function toggle(scope: PeerScope, rule?: TerritoryInboundRule) {
    if (!owner || !rules || saving) return;
    const current = rule?.scopes ?? [];
    setSaving(true);
    setError("");
    setNotice("");
    try {
      const saved = await client.upsertTerritoryRule({
        user_id: owner,
        device_id: rule ? rule.device_id : peer.peer_id,
        target: rule?.target ?? { kind: "any_of_owner" },
        scopes: current.includes(scope) ? current.filter(s => s !== scope) : [...current, scope],
      });
      setRules([...rules.filter(r => r.rule_id !== saved.rule_id), saved]);
      setNotice(copy.saved);
      void onGrantsChanged();
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  }

  function list(scopes: PeerScope[], editable: boolean, rule?: TerritoryInboundRule) {
    return <ul className="grid gap-1">
      {ALL_SCOPES.map(scope => {
        const checked = scopes.includes(scope);
        const shared = editable && rule === direct && inherited.has(scope);
        const active = (checked || shared) && !(editable && expired);
        return <li key={scope} className={`rounded ${active
          ? "bg-[var(--accent-soft)] text-[var(--accent)] font-medium"
          : "text-[var(--fg-muted)]"}`}>
          <label className={`flex items-center gap-2 px-2 py-1.5 ${editable ? "cursor-pointer" : ""}`}>
            {editable ? <input type="checkbox" checked={checked} disabled={saving}
              className="accent-[var(--accent)]" onChange={() => void toggle(scope, rule)} />
              : <span className="w-3">{checked ? "✓" : "–"}</span>}
            {t.scopeLabels[scope]}
            {shared && <small className="ml-auto">{copy.shared}</small>}
          </label>
        </li>;
      })}
    </ul>;
  }

  return <>
    <div className="flex items-center justify-between gap-2">
      <span className="min-w-0 truncate" title={owner ?? undefined}>{owner && (label || owner)}</span>
      <button disabled={saving || result === undefined} className="shrink-0 cursor-pointer text-[var(--accent)]" onClick={() => setRefresh(n => n + 1)}>{copy.refresh}</button>
    </div>
    <div className="grid sm:grid-cols-2 gap-3">
      <section className="min-w-0 space-y-2 rounded-lg border border-[var(--border)] bg-[var(--surface)] p-3">
        <h3 className="font-semibold">{copy.out}</h3>
        <p className="text-[var(--fg-muted)]">{copy.readOnly}</p>
        {result?.outbound ? list(result.outbound, false) : <p>{result === undefined ? copy.loading : copy.unknown}</p>}
      </section>
      <section className="min-w-0 space-y-2 rounded-lg border border-[var(--border)] bg-[var(--surface)] p-3">
        <h3 className="font-semibold">{copy.inbound}</h3>
        <p className="text-[var(--fg-muted)]">{copy.edit}</p>
        {expired && <p className="text-[var(--danger)]">{expiryCopy[locale].expired}</p>}
        {error && <p role="alert" className="text-[var(--danger)]">{error}</p>}
        {rules && owner && (result !== undefined || peer.owner_user_id) ? <>
          {!result?.owner && <p>{copy.configured}</p>}
          {list(direct?.scopes ?? [], true, direct)}
          {others.map(rule => <details key={rule.rule_id}>
            <summary className="cursor-pointer py-2 font-medium">
              {rule.device_id ? copy.device : copy.all} · {rule.target.kind === "character"
                ? rule.target.character_uuid : rule.target.kind === "any_character" ? copy.any : copy.own}
            </summary>
            {list(rule.scopes, true, rule)}
          </details>)}
          <p role="status" className="text-[var(--accent)]">{saving ? copy.saving : notice}</p>
        </> : !error && <p>{result === undefined || !rules ? copy.loading : copy.unknown}</p>}
      </section>
    </div>
  </>;
}

export const ActivitySpaceModal: React.FC<ActivitySpaceModalProps> = ({
  client,
  locale,
  t,
  characterName,
  identity,
  rootIdentity,
  peers,
  trustedUsers = [],
  onClose,
  onGrantsChanged,
  onAddPeer,
  onUpdatePeerExpiry,
  devicePanel,
  onRemovePeer,
  onAddTrustedUser,
  onVerifyTrustedUser,
  onRemoveTrustedUser,
}) => {
  const [selectedPeerId, setSelectedPeerId] = useState<string | "local">("local");
  const [newPeerId, setNewPeerId] = useState("");
  const [newLabel, setNewLabel] = useState("");
  const [selectedScopes, setSelectedScopes] = useState<PeerScope[]>([]);
  const [newPeerExpiry, setNewPeerExpiry] = useState<ExpiryKey>("never");
  const [editPeerExpiry, setEditPeerExpiry] = useState<ExpiryKey>("never");
  const [newUserLabel, setNewUserLabel] = useState("");
  const [newUserPkJson, setNewUserPkJson] = useState("");
  const [userError, setUserError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const copy = accessCopy[locale];
  const cx = 240;
  const cy = 140;
  const radius = 92;

  const peerNodes = peers.map((p, idx) => {
    const angle = (Math.PI * 2 * idx) / Math.max(peers.length, 1) - Math.PI / 2;
    return {
      peer: p,
      x: cx + Math.cos(angle) * radius,
      y: cy + Math.sin(angle) * radius,
    };
  });

  const activePeer =
    selectedPeerId === "local" ? null : peers.find((p) => p.peer_id === selectedPeerId) ?? null;

  function toggleScope(scope: PeerScope) {
    setSelectedScopes((prev) =>
      prev.includes(scope) ? prev.filter((s) => s !== scope) : [...prev, scope],
    );
  }

  async function handlePair(e: React.FormEvent) {
    e.preventDefault();
    if (!newPeerId.trim() || !newLabel.trim()) return;
    setBusy(true);
    try {
      const ttlMs = EXPIRY_OPTIONS.find((o) => o.key === newPeerExpiry)?.ms ?? null;
      await onAddPeer(newPeerId.trim(), newLabel.trim(), selectedScopes, ttlMs);
      setSelectedScopes([]);
      setNewPeerId("");
      setNewLabel("");
      setNewPeerExpiry("never");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="no-drag fixed inset-0 z-50 bg-black/45 flex items-center justify-center p-4">
      <div className="flex flex-col w-full max-w-[860px] max-h-[calc(100dvh-2rem)] rounded-lg border border-[var(--border)] bg-[var(--surface)] overflow-hidden">
        {/* Header */}
        <div className="shrink-0 gap-2 min-h-12 px-4 border-b border-[var(--border)] flex items-center justify-between">
          <span className="min-w-0 truncate text-xs font-semibold text-[var(--fg)]">
            {t.activitySpaceModalTitle(characterName)}
          </span>
          {devicePanel}
          <button
            aria-label={copy.close}
            onClick={onClose}
            className="no-drag shrink-0 w-8 h-8 rounded flex items-center justify-center text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
          >
            <CloseIcon />
          </button>
        </div>

        <div className="min-h-0 overflow-y-auto [overflow-wrap:anywhere]">
        <p className="px-4 pt-3 text-xs text-[var(--fg-muted)]">{copy.hint}</p>
        <div className="p-4 border-b border-[var(--border)] bg-[var(--bg)]">
          <svg
            viewBox="0 0 480 280"
            className="w-full h-[clamp(145px,26vh,240px)] select-none"
            role="img"
            aria-label="Device Node Graph"
          >
            {/* Subtle orbit ring */}
            <circle
              cx={cx}
              cy={cy}
              r={radius}
              fill="none"
              stroke="var(--border)"
              strokeWidth="1"
              strokeDasharray="3 4"
            />

            {/* Edges from local node to peers */}
            {peerNodes.map(({ peer, x, y }) => {
              const isSelected = selectedPeerId === peer.peer_id;
              return (
                <line
                  key={`edge-${peer.peer_id}`}
                  x1={cx}
                  y1={cy}
                  x2={x}
                  y2={y}
                  stroke={isSelected ? "var(--accent)" : "var(--border-strong)"}
                  strokeWidth={isSelected ? "1.8" : "1.2"}
                  strokeDasharray="4 3"
                />
              );
            })}

            {/* Center: Local Device Node */}
            <g
              onClick={() => setSelectedPeerId("local")}
              className="cursor-pointer"
            >
              <circle
                cx={cx}
                cy={cy}
                r="26"
                fill="var(--surface)"
                stroke={selectedPeerId === "local" ? "var(--accent)" : "var(--border-strong)"}
                strokeWidth="1.8"
              />
              <circle cx={cx} cy={cy} r="5" fill="var(--accent)" />
              <text
                x={cx}
                y={cy + 40}
                textAnchor="middle"
                fill="var(--fg)"
                fontSize="11"
                fontFamily="monospace"
              >
                {identity?.device_id || t.thisDeviceTag} ({t.thisDeviceTag})
              </text>
            </g>

            {/* Surrounding Peer Nodes */}
            {peerNodes.map(({ peer, x, y }) => {
              const isSelected = selectedPeerId === peer.peer_id;
              return (
                <g
                  key={peer.peer_id}
                  onClick={() => setSelectedPeerId(peer.peer_id)}
                  className="cursor-pointer"
                >
                  <circle
                    cx={x}
                    cy={y}
                    r="20"
                    fill="var(--surface)"
                    stroke={isSelected ? "var(--accent)" : "var(--border-strong)"}
                    strokeWidth={isSelected ? "1.8" : "1.25"}
                  />
                  <circle
                    cx={x}
                    cy={y}
                    r="3.5"
                    fill={isSelected ? "var(--accent)" : "var(--fg-muted)"}
                  />
                  <text
                    x={x}
                    y={y + 32}
                    textAnchor="middle"
                    fill="var(--fg)"
                    fontSize="11"
                    fontFamily="monospace"
                  >
                    {peer.label}
                  </text>
                </g>
              );
            })}

            {peers.length === 0 && (
              <text
                x={cx}
                y={cy - 102}
                textAnchor="middle"
                fill="var(--fg-muted)"
                fontSize="11"
              >
                {t.noPeersHint}
              </text>
            )}
          </svg>
        </div>

        <div className="p-4 space-y-4 text-xs">
          {/* Selected Node Detail */}
          <div className="space-y-2">
            <div className="text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
              {t.nodeDetailsHeading}
            </div>
            {selectedPeerId === "local" ? (
              <div className="p-2.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] space-y-1.5">
                <div className="font-medium text-[var(--fg)]">
                  {t.localPrefix} · {identity?.device_id || t.thisDeviceTag}
                </div>
                <div className="font-mono text-[11px] text-[var(--fg-muted)] break-all">
                  {identity?.endpoint_id || t.p2pNotEnabled}
                </div>
                <div className="text-[11px] text-[var(--accent)]">
                  {identity?.enabled ? t.p2pReady : t.localOnlyMode}
                </div>
              </div>
            ) : activePeer ? (
              <div className="p-2.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] space-y-2">
                <div className="flex items-center justify-between">
                  <span className="font-medium text-[var(--fg)]">{activePeer.label}</span>
                  <button
                    onClick={async () => {
                      await onRemovePeer(activePeer.peer_id);
                      setSelectedPeerId("local");
                    }}
                    className="p-1 rounded text-[var(--danger)] hover:bg-[var(--surface)] cursor-pointer"
                    title={t.removeDeviceTitle}
                  >
                    <TrashIcon />
                  </button>
                </div>
                <div className="font-mono text-[11px] text-[var(--fg-muted)] break-all">
                  {activePeer.peer_id}
                </div>
                <DeviceAccess onGrantsChanged={onGrantsChanged} key={activePeer.peer_id} peer={activePeer} client={client}
                  locale={locale} t={t} rootIdentity={rootIdentity} trustedUsers={trustedUsers} />
                {onUpdatePeerExpiry && (
                  <div className="pt-1 border-t border-[var(--border)] space-y-1.5">
                    <div
                      className={`text-[10px] ${
                        activePeer.expires_at && activePeer.expires_at <= Date.now()
                          ? "text-[var(--danger)]"
                          : "text-[var(--fg-muted)]"
                      }`}
                    >
                      {expiryCopy[locale].label}:{" "}
                      {activePeer.expires_at == null
                        ? expiryCopy[locale].never
                        : activePeer.expires_at <= Date.now()
                          ? `${expiryCopy[locale].expired} (${new Date(activePeer.expires_at).toLocaleDateString()})`
                          : `${expiryCopy[locale].until} ${new Date(activePeer.expires_at).toLocaleDateString()}`}
                    </div>
                    <div className="flex items-center gap-1.5">
                      <select
                        value={editPeerExpiry}
                        onChange={(e) => setEditPeerExpiry(e.target.value as ExpiryKey)}
                        className="px-1.5 py-0.5 rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] text-[11px]"
                      >
                        {EXPIRY_OPTIONS.map((opt) => (
                          <option key={opt.key} value={opt.key}>
                            {expiryOptionText(locale, opt.key)}
                          </option>
                        ))}
                      </select>
                      <button
                        type="button"
                        disabled={busy}
                        onClick={async () => {
                          setBusy(true);
                          try {
                            const ttlMs =
                              EXPIRY_OPTIONS.find((o) => o.key === editPeerExpiry)?.ms ?? null;
                            await onUpdatePeerExpiry(activePeer.peer_id, ttlMs);
                          } finally {
                            setBusy(false);
                          }
                        }}
                        className="px-2 py-0.5 rounded border border-[var(--border)] hover:border-[var(--accent)] text-[11px] text-[var(--fg)] cursor-pointer disabled:opacity-40"
                      >
                        {expiryCopy[locale].save}
                      </button>
                    </div>
                  </div>
                )}
              </div>
            ) : null}
          </div>

          <details open={peers.length === 0}>
            <summary className="cursor-pointer font-medium text-[var(--accent)]">{t.pairNewDeviceHeading}</summary>
            <form onSubmit={handlePair} className="space-y-2 pt-3">
              <input
                value={newLabel}
                onChange={(e) => setNewLabel(e.target.value)}
                placeholder={t.deviceAliasPlaceholder}
                className="w-full px-2 py-1 text-xs rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
              />
              <input
                value={newPeerId}
                onChange={(e) => setNewPeerId(e.target.value)}
                placeholder={t.deviceCodePlaceholder}
                className="w-full px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] focus:outline-none focus:border-[var(--accent)]"
              />
              {rootIdentity?.user_id && <div className="space-y-1.5">
                <p>{copy.pair}</p>
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[10px] text-[var(--fg-muted)]">{t.permissionsLabel}</span>
                </div>
                <div className="flex flex-wrap gap-1">
                  <button
                    type="button"
                    onClick={() => setSelectedScopes([...PRESET_WORK])}
                    className="px-1.5 py-0.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[10px] text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--border-strong)] cursor-pointer"
                  >
                    {t.scopePresetWork}
                  </button>
                  <button
                    type="button"
                    onClick={() => setSelectedScopes([...PRESET_MOBILE])}
                    className="px-1.5 py-0.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[10px] text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--border-strong)] cursor-pointer"
                  >
                    {t.scopePresetMobile}
                  </button>
                  <button
                    type="button"
                    onClick={() => setSelectedScopes([...PRESET_OWN])}
                    className="px-1.5 py-0.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[10px] text-[var(--fg-muted)] hover:text-[var(--fg)] hover:border-[var(--border-strong)] cursor-pointer"
                  >
                    {t.scopePresetOwn}
                  </button>
                </div>
                <div className="flex flex-wrap gap-1.5">
                  {ALL_SCOPES.map((scope) => {
                    const on = selectedScopes.includes(scope);
                    return (
                      <button
                        key={scope}
                        type="button"
                        aria-pressed={on}
                        onClick={() => toggleScope(scope)}
                        className={`px-2 py-0.5 rounded border text-[11px] cursor-pointer ${
                          on
                            ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)]"
                            : "border-[var(--border)] text-[var(--fg-muted)]"
                        }`}
                      >
                        {t.scopeLabels[scope]}
                      </button>
                    );
                  })}
                </div>
              </div>}
              <label className="flex items-center justify-between gap-2 text-[11px]">
                <span className="text-[var(--fg-muted)]">{expiryCopy[locale].label}</span>
                <select
                  value={newPeerExpiry}
                  onChange={(e) => setNewPeerExpiry(e.target.value as ExpiryKey)}
                  className="px-2 py-0.5 rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)] text-[11px]"
                >
                  {EXPIRY_OPTIONS.map((opt) => (
                    <option key={opt.key} value={opt.key}>
                      {expiryOptionText(locale, opt.key)}
                    </option>
                  ))}
                </select>
              </label>
              <button
                type="submit"
                disabled={busy || !newPeerId.trim() || !newLabel.trim()}
                className="w-full py-1.5 rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)] hover:border-[var(--accent)] disabled:opacity-40 cursor-pointer"
              >
                {busy ? t.pairing : t.addDevice}
              </button>
            </form>
          </details>
        </div>

        <PeerFiles key={selectedPeerId} client={client} locale={locale} peer={activePeer} identity={identity} />

        {/* PQC Identity & Trusted Users */}
        <div className="p-4 border-t border-[var(--border)] space-y-3 text-xs">
          <div className="flex items-center justify-between gap-2">
            <span className="text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
              {t.trustedUsersHeading}
            </span>
            {rootIdentity?.user_id && (
              <span className="text-[10px] font-mono text-[var(--fg-muted)] truncate max-w-[340px]">
                {t.rootUserIdLabel}: {rootIdentity.user_id}
              </span>
            )}
          </div>
          {trustedUsers.length > 0 && (
            <div className="space-y-1">
              {trustedUsers.map((u) => (
                <div
                  key={u.user_id}
                  className="flex items-center justify-between gap-2 px-2 py-1 rounded border border-[var(--border)] bg-[var(--bg)]"
                >
                  <div className="min-w-0">
                    <div className="font-medium text-[var(--fg)] truncate">{u.label}</div>
                    <div className="text-[10px] font-mono text-[var(--fg-muted)] truncate">
                      {u.user_id}
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5 shrink-0">
                    {u.verified_at ? (
                      <span className="px-1.5 py-0.5 rounded bg-[var(--accent-soft)] text-[10px] text-[var(--fg)]">
                        {t.verifiedBadge}
                      </span>
                    ) : (
                      <button
                        type="button"
                        onClick={() => onVerifyTrustedUser?.(u.user_id)}
                        className="px-1.5 py-0.5 rounded border border-[var(--accent-border)] text-[10px] text-[var(--fg)] hover:bg-[var(--accent-soft)] cursor-pointer"
                      >
                        {t.verifyFingerprint}
                      </button>
                    )}
                    {onRemoveTrustedUser && (
                      <button
                        type="button"
                        onClick={() => onRemoveTrustedUser(u.user_id)}
                        className="p-1 text-[var(--fg-muted)] hover:text-red-500 cursor-pointer"
                      >
                        <TrashIcon />
                      </button>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}
          {onAddTrustedUser && (
            <div className="grid grid-cols-1 md:grid-cols-3 gap-1.5">
              <input
                value={newUserLabel}
                onChange={(e) => setNewUserLabel(e.target.value)}
                placeholder={t.userLabelPlaceholder}
                className="px-2 py-1 text-xs rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)]"
              />
              <input
                value={newUserPkJson}
                onChange={(e) => setNewUserPkJson(e.target.value)}
                placeholder={t.userPublicKeyPlaceholder}
                className="px-2 py-1 text-xs font-mono rounded border border-[var(--border)] bg-[var(--bg)] text-[var(--fg)]"
              />
              <button
                type="button"
                disabled={busy || !newUserLabel.trim() || !newUserPkJson.trim()}
                onClick={async () => {
                  setUserError(null);
                  try {
                    const pk = JSON.parse(newUserPkJson.trim()) as HybridVerifyKey;
                    setBusy(true);
                    await onAddTrustedUser(newUserLabel.trim(), pk);
                    setNewUserLabel("");
                    setNewUserPkJson("");
                  } catch (err) {
                    setUserError(String(err));
                  } finally {
                    setBusy(false);
                  }
                }}
                className="px-2 py-1 rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--fg)] disabled:opacity-40 cursor-pointer"
              >
                {t.addTrustedUser}
              </button>
            </div>
          )}
          {userError && <div className="text-[10px] text-red-500">{userError}</div>}
        </div>
        </div>
      </div>
    </div>
  );
};
