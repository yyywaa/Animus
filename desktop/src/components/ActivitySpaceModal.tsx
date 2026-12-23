import React, { useState } from "react";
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
  zh: { label: "授权有效期", never: "永不过期", d7: "7 天", d30: "30 天", d90: "90 天", save: "更新有效期", expired: "已过期", until: "有效期至" },
  en: { label: "Access expiry", never: "Never expires", d7: "7 days", d30: "30 days", d90: "90 days", save: "Update expiry", expired: "Expired", until: "Expires" },
  ja: { label: "有効期限", never: "無期限", d7: "7日", d30: "30日", d90: "90日", save: "期限を更新", expired: "期限切れ", until: "期限" },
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
      setNewPeerId("");
      setNewLabel("");
      setNewPeerExpiry("never");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="fixed inset-0 z-50 bg-black/45 flex items-center justify-center p-4">
      <div className="w-full max-w-[680px] rounded-lg border border-[var(--border)] bg-[var(--surface)] overflow-hidden">
        {/* Header */}
        <div className="h-10 px-4 border-b border-[var(--border)] flex items-center justify-between">
          <span className="text-xs font-semibold text-[var(--fg)]">
            {t.activitySpaceModalTitle(characterName)}
          </span>
          {devicePanel}
          <button
            onClick={onClose}
            className="w-6 h-6 rounded flex items-center justify-center text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
          >
            <CloseIcon />
          </button>
        </div>

        {/* Pure SVG Device Graph */}
        <div className="p-4 border-b border-[var(--border)] bg-[var(--bg)]">
          <svg
            viewBox="0 0 480 280"
            className="w-full h-[240px] select-none"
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

        <PeerFiles key={selectedPeerId} client={client} locale={locale} peer={activePeer} identity={identity} />

        {/* Bottom split: Selected Node Details + Add Peer Form */}
        <div className="p-4 grid grid-cols-1 sm:grid-cols-2 gap-4 text-xs">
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
                <div className="flex flex-wrap gap-1">
                  {(activePeer.scopes ?? []).length === 0 ? (
                    <span className="px-1.5 py-0.5 rounded border border-[var(--border)] bg-[var(--surface)] text-[10px] text-[var(--fg-muted)]">
                      {t.noInboundScopes}
                    </span>
                  ) : (
                    (activePeer.scopes ?? []).map((s) => (
                      <span
                        key={s}
                        className="px-1.5 py-0.5 rounded border border-[var(--border)] bg-[var(--surface)] text-[10px]"
                      >
                        {t.scopeLabels[s] ?? s}
                      </span>
                    ))
                  )}
                </div>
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

          {/* Pair New Device */}
          <form onSubmit={handlePair} className="space-y-2">
            <div className="text-[11px] font-mono uppercase tracking-wider text-[var(--fg-muted)]">
              {t.pairNewDeviceHeading}
            </div>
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
            <div className="space-y-1.5">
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
            </div>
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
        </div>

        {/* PQC Identity & Trusted Users */}
        <div className="p-4 border-t border-[var(--border)] space-y-3 text-xs max-h-[220px] overflow-y-auto">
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
  );
};
