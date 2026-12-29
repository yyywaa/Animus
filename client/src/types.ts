export interface ModelPolicy {
  background: string;
  fallback: string;
  monthly_budget_nanos: number;
  monthly_tokens: number;
  rates: Record<string, { input: number; cached: number; output: number }>;
}

export type ModelBackend = "responses" | "chat_completions" | "chatgpt" | "agy";

export interface ModelConnection {
  id: string;
  name: string;
  backend: ModelBackend;
  base_url: string;
  api_key_set: boolean;
  models: string[];
}

export interface ModelOptions {
  max_recent_experiences: number;
  auto_compact_threshold_tokens: number;
  reasoning_effort: string | null;
}

export interface PublicLlmSettings extends ModelOptions {
  policy: ModelPolicy;
  connections: ModelConnection[];
  connection_id: string;
  default_model: string;
}

export interface SandboxSettings {
  memory_limit_mb: number;
  default_timeout_ms: number;
  max_timeout_ms: number | null;
}

export interface BashSettings {
  default_wait_ms: number;
}

export type P2pRelayMode = "default" | "custom" | "disabled";

export interface P2pSettings {
  relay_mode: P2pRelayMode;
  relay_url: string | null;
  udp_port: number | null;
}

export type MeteredStreamPolicy = "ask" | "allow" | "block";

export interface PublicCloudSettings {
  sync_url: string | null;
  sync_token_set: boolean;
  metered_network_override: boolean | null;
  metered_stream_policy: MeteredStreamPolicy;
  backup_retention_count: number;
}

export interface PublicNodeConfig {
  device_id: string;
  workspace_root: string;
  llm: PublicLlmSettings;
  sandbox: SandboxSettings;
  bash: BashSettings;
  p2p: P2pSettings;
  cloud: PublicCloudSettings;
}

export interface NodeConfigPatch {
  device_id?: string;
  workspace_root?: string;
  llm?: Partial<ModelOptions> & {
    policy?: ModelPolicy;
    connection?: Omit<ModelConnection, "api_key_set" | "models"> & { api_key?: string };
    delete_connection?: string;
    connection_id?: string;
    default_model?: string;
    background?: string;
    fallback?: string;
  };
  sandbox?: {
    memory_limit_mb?: number;
    default_timeout_ms?: number;
    max_timeout_ms?: number | null;
  };
  bash?: {
    default_wait_ms?: number;
  };
  p2p?: {
    relay_mode?: P2pRelayMode;
    relay_url?: string | null;
    udp_port?: number | null;
  };
  cloud?: {
    sync_url?: string | null;
    sync_token?: string | null;
    metered_network_override?: boolean | null;
    metered_stream_policy?: MeteredStreamPolicy;
    backup_retention_count?: number;
  };
}

export interface CharacterConfig {
  connection_id?: string | null;
  background?: string;
  fallback?: string;
  character_id: string;
  character_uuid?: string;
  display_name: string;
  base_instructions: string;
  model: string;
  max_recent_experiences?: number;
  auto_compact_threshold_tokens?: number;
  reasoning_effort?: string | null;
}

export interface CharacterPatch {
  connection_id?: string | null;
  background?: string;
  fallback?: string;
  display_name?: string;
  base_instructions?: string;
  model?: string;
  max_recent_experiences?: number;
  auto_compact_threshold_tokens?: number;
  reasoning_effort?: string | null;
}

export type MemoryLayerName = "soul" | "user_long_term" | "user_recent";

export type MemorySlot =
  | { kind: "soul" }
  | { kind: "relationship"; user_id: string }
  | { kind: "private_long_term"; user_id: string }
  | { kind: "private_recent"; user_id: string };

export interface MemorySlotEntry {
  slot: MemorySlot;
  slot_key: string;
  content: string;
  revision: number;
}

export interface CharacterMemorySnapshot {
  character_id: string;
  character_uuid?: string;
  soul: { content: string; revision: number };
  user_long_term: { content: string; revision: number };
  user_recent: { content: string; revision: number };
  slots?: MemorySlotEntry[];
}

export interface PendingExperienceSummary {
  experience_id: string;
  character_id: string;
  title: string | null;
  pending_count: number;
  approx_bytes: number;
}

export type MeteredDecision = "allow" | "skip";

export type MeteredPromptScope =
  | "full_backup"
  | { selected_experiences: { experience_ids: string[] } };

export interface PendingMeteredPrompt {
  created_at_ms: number;
  scope: MeteredPromptScope;
  pending_event_count: number;
  approx_bytes: number;
}

export interface BackupSyncStatus {
  cloud_configured: boolean;
  is_metered_network: boolean;
  metered_network_override: boolean | null;
  metered_stream_policy: MeteredStreamPolicy;
  last_full_backup_at_ms: number | null;
  next_auto_backup_at_ms: number | null;
  last_backup_path: string | null;
  pending_metered_prompt: PendingMeteredPrompt | null;
  pending_experiences: PendingExperienceSummary[];
}

export type StreamUploadOutcome =
  | { status: "failed"; error: string }
  | {
      status: "uploaded";
      pushed_count: number;
      acked_count: number;
      pulled_count: number;
    }
  | { status: "skipped_cloud_not_configured" }
  | { status: "skipped_metered_blocked" }
  | {
      status: "awaiting_metered_confirmation";
      prompt: PendingMeteredPrompt;
    };

export interface FullBackupOutcome {
  backup_path: string;
  completed_at_ms: number;
  pruned_old_backups: number;
  stream_upload: StreamUploadOutcome;
}

export interface PrioritySyncResponse {
  cloud_configured: boolean;
  acked_count: number;
  rejected_count: number;
  pulled_count: number;
}

export interface ActiveStreamResponse {
  character_id: string;
  experience_id: string | null;
  events: Array<{
    event_id: string;
    character_id: string;
    occurred_at: number;
    source_device_id: string;
    payload: Record<string, unknown> & { type: string };
  }>;
  revoked_event_ids: string[];
  active_turn?: boolean;
}

export interface RevokeEventsResponse {
  character_id: string;
  revoke_event_id: string;
  revoked_count: number;
}

export type ExperienceKind =
  | { kind: "direct"; peer_user_id: string }
  | { kind: "group" };

export interface ExperienceSummary {
  experience_id: string;
  title: string | null;
  summary?: string | null;
  kind?: ExperienceKind;
  participants?: string[];
  tags?: string[];
  category?: "conversation" | "dream";
  status: "active" | "completed";
  stream_archived?: boolean;
  source_device_id: string;
  created_at: number;
  last_active_at: number;
  latest_checkpoint_id: string | null;
}

export type DeviceTrustTier = "standard_device" | "full_territory";

export interface HybridVerifyKey {
  ed25519: string;
  mldsa65: string;
}

export interface XWingPublicKey {
  bytes: string;
}

export interface RootIdentityResponse {
  has_root_key: boolean;
  user_id: string | null;
  public_key: HybridVerifyKey | null;
  device_id: string;
  device_sig_pk: HybridVerifyKey;
  device_kem_pk: XWingPublicKey;
  p2p_enabled: boolean;
  endpoint_id: string | null;
  endpoint_addr: unknown;
}

export interface TrustedUserRecord {
  user_id: string;
  label: string;
  public_key: HybridVerifyKey;
  added_at: number;
  verified_at: number | null;
}

export type CharacterTarget =
  | { kind: "character"; character_uuid: string }
  | { kind: "any_of_owner" }
  | { kind: "any_character" };

export interface TerritoryInboundRule {
  rule_id: string;
  user_id: string;
  device_id?: string | null;
  target: CharacterTarget;
  scopes: PeerScope[];
  enabled: boolean;
  added_at: number;
}

export type GroupAccessRole = "chat" | "observe";

export interface CharacterPolicy {
  owner_user_id: string;
  direct_chat_users: string[];
  group_members: Record<string, GroupAccessRole>;
  share_owner_private_memory_externally: boolean;
  sync_device_ids: string[];
  territory_grants: Record<string, PeerScope[]>;
  revoked_device_ids: string[];
  active_dek_version: number;
}

export interface CharacterPolicyResponse {
  character_uuid: string;
  policy_revision: number;
  policy: CharacterPolicy;
  auth_claim: Record<string, unknown> | null;
}

export interface BilateralDeviceGrant {
  device_id: string;
  character_scopes: PeerScope[];
  landlord_scopes: PeerScope[];
  effective_scopes: PeerScope[];
}

export type PeerScope =
  | "capabilities"
  | "client_inbox"
  | "client_chat"
  | "client_admin"
  | "experience_pull"
  | "notify"
  | "file_collect"
  | "file_receive"
  | "rpc_tool"
  | "rpc_shell";

export interface PeerRecord {
  owner_user_id?: string | null;
  peer_id: string;
  label: string;
  scopes: PeerScope[];
  endpoint_addr?: NetworkIdentity["endpoint_addr"];
  expires_at?: number | null;
  added_at: number;
}

export interface NetworkIdentity {
  enabled: boolean;
  device_id: string;
  endpoint_id: string | null;
  endpoint_addr: unknown;
}

export interface ToolSpec {
  name: string;
  signature: string;
  description: string;
}

export interface CompactReference {
  kind: string;
  target: string;
  note?: string | null;
}

export type CompactOutcome =
  | { status: "skipped_no_uncovered_events" }
  | {
      status: "compacted";
      checkpoint_event_id: string;
      experience_id: string;
      previous_checkpoint_id: string | null;
      covered_count: number;
      references: CompactReference[];
      summary: string;
    };

export interface TurnOutcome {
  experience_id: string;
  steps_executed: number;
  final_message: string | null;
}

/** Semantic field tag for every streamed text chunk. */
export type StreamDeltaField =
  | "reasoning_summary"
  | "message"
  | "tool_arguments";

export type RuntimeStreamEvent =
  | { type: "input_already_recorded"; experience_id: string }
  | { type: "input_queued"; text: string }
  | {
      type: "input_injected";
      experience_id: string;
      event_id: string;
      text: string;
    }
  | {
      type: "turn_started";
      character_id: string;
      experience_id: string;
    }
  | {
      type: "delta";
      step: number;
      field: StreamDeltaField;
      item_id?: string;
      call_id?: string;
      delta: string;
    }
  | {
      type: "tool_started";
      step: number;
      call_id: string;
      tool_name: string;
      arguments_json: string;
    }
  | {
      type: "tool_finished";
      step: number;
      call_id: string;
      output: string;
      is_error: boolean;
      receipt?: ExecutionReceipt;
      receipts?: ExecutionReceipt[];
    }
  | {
      type: "step_committed";
      step: number;
      event_id: string;
    }
  | {
      type: "compacted";
      experience_id: string;
      checkpoint_event_id: string;
      covered_count: number;
      trigger: string;
    }
  | {
      type: "turn_completed";
      experience_id: string;
      steps_executed: number;
      final_message: string | null;
    }
  | {
      type: "turn_cancelled";
      experience_id: string;
      steps_executed: number;
    }
  | {
      type: "error";
      message: string;
    };

export type ServerPushEvent =
  | {
      type: "background_task_finished";
      character_id: string | null;
      task_id: string;
      command: string;
      exit_code: number | null;
      killed: boolean;
    }
  | {
      type: "character_stream";
      character_id: string;
      event: RuntimeStreamEvent;
    }
  | {
      type: "dream_stream";
      character_id: string;
      event: RuntimeStreamEvent;
    }
  | {
      type: "metered_prompt_pending";
      prompt: PendingMeteredPrompt;
    }
  | {
      type: "state_changed";
      character_id?: string | null;
    }
  | {
      type: "dreaming_state_changed";
      character_id: string;
      running: boolean;
      dream_experience_id?: string | null;
    };

export type PluginKind = "builtin" | "js" | "command" | "mcp" | "skill" | "bundle";
export type PluginScope = "global" | "node";
export type PluginStatus = "loaded" | "disabled" | "error";

export interface PluginCapabilitySpec {
  name: string;
  signature: string;
  description: string;
}

export type PluginConfigFieldType = "string" | "secret" | "number" | "boolean" | "select";

export interface PluginConfigField {
  key: string;
  label: string;
  type: PluginConfigFieldType;
  required?: boolean;
  default?: unknown;
  placeholder?: string;
  description?: string;
  options?: string[];
}

export type OAuthOwner =
  | { kind: "plugin"; id: string }
  | { kind: "plugin_account"; plugin_id: string; account_id: string }
  | { kind: "provider"; id: string };

export type OAuthFlowKind = "authorization_code" | "device_code" | "credentials" | "qr";

export interface AuthFieldDecl {
  key: string;
  label: string;
  type: "string" | "secret";
  required?: boolean;
  placeholder?: string;
  description?: string;
}

export interface AuthProfileView {
  id: string;
  label: string;
  auth_kind: "oauth2" | "credentials";
  flow: OAuthFlowKind;
  fields?: AuthFieldDecl[];
}

export interface PluginAccountSummary {
  account_id: string;
  profile_id?: string;
  connected: boolean;
  is_default: boolean;
  account_hint?: string;
  expires_at?: number;
  metadata?: Record<string, string>;
}

export interface OAuthStatus {
  provider_label: string;
  flow: OAuthFlowKind;
  auth_kind?: "oauth2" | "credentials" | "qr";
  connected: boolean;
  account_hint?: string;
  expires_at?: number;
  granted_scopes?: string[];
  fields?: AuthFieldDecl[];
  help_url?: string;
  multi_account?: boolean;
  profiles?: AuthProfileView[];
  accounts?: PluginAccountSummary[];
}

export interface PluginWebhookRuleItem {
  character_id: string;
  character_name: string;
  rule: {
    rule_id: string;
    name: string;
    prompt: string;
    kind: {
      type: "plugin_event";
      plugin_id: string;
      event_type?: string;
      source?: string;
      channel?: string;
      filters?: Record<string, string>;
    };
    target_device?: string | null;
    cooldown_secs: number;
    enabled: boolean;
  };
}

export interface WebhookDeliveryMatch {
  character_id: string;
  rule_id: string;
  rule_name: string;
  event_type: string;
  outcome: string;
}

export interface WebhookDeliveryRecord {
  delivery_id: string;
  received_at_ms: number;
  plugin_id: string;
  channel?: string;
  method: string;
  is_test: boolean;
  dry_run: boolean;
  status: string;
  events_count: number;
  matched_rules: number;
  summaries?: string[];
  matches?: WebhookDeliveryMatch[];
  headers?: Record<string, string>;
  error?: string;
}

export interface OAuthStartResult {
  flow_id: string;
  flow: OAuthFlowKind;
  authorize_url?: string;
  verification_uri?: string;
  verification_uri_complete?: string;
  user_code?: string;
  expires_in: number;
  interval?: number;
}

export interface OAuthFlowStatusView {
  flow_id: string;
  owner: OAuthOwner;
  status: "pending" | "completed" | "failed" | "expired";
  error?: string;
  qr_url?: string;
  stage?: string;
  message?: string;
}

export interface PluginPermissionDecl {
  key: string;
  label: string;
  description?: string;
  default: boolean;
}

export type PluginGrants = Record<string, string[]>;

export interface PluginAccess {
  accounts: {
    local_account_id: string;
    enabled: boolean;
    account: { id: string; label: string; devices: string[]; grants: PluginGrants };
  }[];
  device_grants: PluginGrants;
}

export interface PluginRecord {
  access?: PluginAccess;
  revision?: number;
  id: string;
  name: string;
  version: string;
  description: string;
  author?: string;
  scope: PluginScope;
  kind: PluginKind;
  builtin: boolean;
  bundled?: boolean;
  enabled: boolean;
  status: PluginStatus;
  error?: string;
  character_scope?: string | null;
  settings?: Record<string, unknown>;
  config_schema?: PluginConfigField[];
  configured_secrets?: string[];
  permission_schema?: PluginPermissionDecl[];
  permissions?: Record<string, boolean>;
  auth_status?: OAuthStatus;
  skills?: string[];
  capabilities: PluginCapabilitySpec[];
}

export type SkillActor = "agent" | "user";

export type SkillChangeOp =
  | {
      op: "upsert_file";
      slug: string;
      path: string;
      name?: string;
      description?: string;
      content: string;
    }
  | { op: "delete_file"; slug: string; path: string }
  | { op: "delete_skill"; slug: string };

export interface SkillEntry {
  slug: string;
  name: string;
  description: string;
  source: string;
  readonly: boolean;
  files: Record<string, string>;
  updated_at?: number;
  updated_by?: SkillActor;
}

export interface SkillAuditEntry {
  event_id: string;
  occurred_at: number;
  source_device_id: string;
  actor: SkillActor;
  reason: string;
  op: SkillChangeOp;
}

export interface PluginNodeGroup {
  management_id?: string;
  device_id: string;
  label: string;
  peer_id?: string;
  is_self: boolean;
  online: boolean;
  /** True when plugins are the last confirmed view of an offline device. */
  last_known?: boolean;
  plugins: PluginRecord[];
}

/** Per-device result of an account-level save. */
export type PluginSaveStatus = "saved" | "rejected" | "unknown";

/** Where a plugin operation was attempted and, when confirmed, executed. */
export interface ExecutionReceipt {
  attempted_device: string;
  executed_device?: string | null;
  account_label?: string | null;
  reason?: string | null;
}

/** One management request forwarded to a target device's plugin center. */
export interface CenterRequest {
  method: "GET" | "PATCH" | "POST" | "DELETE";
  path: string;
  body?: unknown;
}

export type CenterReply =
  | PluginsOverviewResponse
  | PluginMutationResponse
  | Record<string, unknown>;

export interface PluginsOverviewResponse {
  catalog?: string[];
  plugins_dir: string;
  global: PluginRecord[];
  nodes: PluginNodeGroup[];
}

export interface PluginPatch {
  access?: PluginAccess;
  expected_revision?: number;
  enabled?: boolean;
  character_scope?: string | null;
  settings?: Record<string, unknown>;
  permissions?: Record<string, boolean>;
}

export interface PluginReloadResponse {
  summary: {
    loaded: string[];
    disabled: string[];
    errors: Record<string, string>;
  };
  cloud_sync_triggered: boolean;
}

export interface PluginMutationResponse {
  plugin: PluginRecord;
  cloud_sync_triggered: boolean;
}

export type NotifyPolicy = "special_care" | "normal" | "do_not_disturb" | "muted";

export interface PhoneChatSummary {
  channel_id: string;
  kind: "group";
  name: string;
  members: string[];
  admin: string | null;
  is_admin: boolean;
  dissolved: boolean;
  policy: NotifyPolicy;
  unread_count: number;
  last_message?: {
    event_id: string;
    sender: string;
    text: string;
    occurred_at: number;
  };
  updated_at: number;
}

export type PhoneAttachmentKind = "image" | "file" | "sticker";

export interface PhoneAttachment {
  attachment_id: string;
  kind: PhoneAttachmentKind;
  filename: string;
  mime_type: string;
  size_bytes: number;
  storage_key?: string | null;
}

export type PhoneTimelineItem =
  | {
      type: "message";
      event_id: string;
      occurred_at: number;
      sender: string;
      text: string;
      mentions: string[];
      mention_all: boolean;
      attachments?: PhoneAttachment[];
    }
  | {
      type: "system";
      event_id: string;
      occurred_at: number;
      text: string;
    };

export interface PhoneChatDetail {
  channel_id: string;
  name: string | null;
  members: string[];
  admin: string | null;
  is_admin: boolean;
  dissolved: boolean;
  policy: NotifyPolicy;
  owner_display_name?: string | null;
  timeline: PhoneTimelineItem[];
  has_more: boolean;
}

export interface PhoneApprovalItem {
  request_id: string;
  character_uuid: string;
  character_id: string;
  action: "create_group" | "add_member";
  channel_id: string | null;
  group_name: string;
  target_members: string[];
  reason: string | null;
  created_at: number;
  status: "pending" | "approved" | "rejected";
  resolved_channel_id: string | null;
}

export type PhoneUiEvent =
  | { type: "message_posted"; channel_id: string }
  | { type: "channel_changed"; channel_id: string }
  | { type: "approval_changed"; character_uuid: string }
  | { type: "phone_changed"; character_uuid: string };
