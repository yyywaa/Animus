export type SyncChannel = "priority" | "stream";

export type DeviceTrustTier = "standard_device" | "full_territory";

export interface HybridVerifyKey {
  ed25519: string;
  mldsa65: string;
}

export interface HybridSignature {
  ed25519: string;
  mldsa65: string;
}

export interface DeviceDelegation {
  version: number;
  user_id: string;
  device_id: string;
  device_sig_pk: HybridVerifyKey;
  device_kem_pk: string;
  tier: DeviceTrustTier;
  issued_at: number;
  expires_at: number | null;
  signature: HybridSignature;
}

export interface CharacterAuthClaim {
  version: number;
  character_uuid: string;
  owner_user_id: string;
  policy_revision: number;
  active_dek_version: number;
  sync_device_ids: string[];
  territory_grants: Record<string, string[]>;
  issued_at: number;
  expires_at: number | null;
  owner_signature: HybridSignature;
}

export interface EventHeader {
  event_id: string;
  character_uuid: string;
  channel: SyncChannel;
  event_type: string;
  experience_id: string | null;
  slot_key: string | null;
  base_revision: number | null;
  resolves_conflict_id: string | null;
  occurred_at: number;
  source_device_id: string;
  dek_version: number;
}

export interface EncryptedEventWire extends EventHeader {
  payload_enc_b64: string;
  auth_claim?: CharacterAuthClaim | null;
  owner_policy_signature?: HybridSignature | null;
  owner_public_key?: HybridVerifyKey | null;
}

export interface SyncRequest {
  snapshot_version?: number;
  device_id: string;
  character_uuid?: string;
  channel: SyncChannel;
  since_cloud_seq: number;
  limit?: number;
  pending_events: EncryptedEventWire[];
}

export interface SyncedAck {
  event_id: string;
  cloud_seq: number;
}

export interface CloudEventRecord {
  cloud_seq: number;
  event: EncryptedEventWire;
}

export interface SyncConflictInfo {
  rejected_event_id: string;
  character_uuid: string;
  slot_key: string;
  base_revision: number;
  cloud_revision: number;
}

export interface SyncResponse {
  latest_cutoff_cloud_seq?: number;
  snapshot_required?: boolean;
  size_after?: number;
  channel: SyncChannel;
  acked: SyncedAck[];
  rejected_event_ids: string[];
  remote_events: CloudEventRecord[];
  next_cursor: number;
  conflicts?: SyncConflictInfo[];
}

export interface LeaseRequest {
  lease_key: string;
  device_id: string;
  ttl_ms: number;
  character_uuid?: string;
}

export interface LeaseResponse {
  acquired: boolean;
  lease_key: string;
  holder_device_id: string;
  expires_at: number;
}

export interface AuthContext {
  characterUuid: string;
  deviceId: string;
  ownerUserId: string;
  ownerPublicKeyJson: string;
  syncDeviceIds: string[];
  policyRevision: number;
  activeDekVersion: number;
  isBootstrap: boolean;
  requiresPolicyHeadCommit?: boolean;
  isPhoneChannel?: boolean;
}
