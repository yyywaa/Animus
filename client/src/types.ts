export interface ModelPolicy {
  background: string;
  fallback: string;
  monthly_budget_nanos: number;
  monthly_tokens: number;
  rates: Record<string, { input: number; cached: number; output: number }>;
}

export interface PublicLlmSettings {
  policy: ModelPolicy;
  base_url: string;
  api_key_set: boolean;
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
  llm?: {
    policy?: ModelPolicy;
    base_url?: string;
    api_key?: string;
    default_model?: string;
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
  character_id: string;
  display_name: string;
  base_instructions: string;
  model: string;
  max_steps?: number;
  max_recent_experiences?: number;
}

export interface CharacterPatch {
  display_name?: string;
  base_instructions?: string;
  model?: string;
  max_steps?: number;
  max_recent_experiences?: number;
}

export type MemoryLayerName = "soul" | "user_long_term" | "user_recent";

export interface CharacterMemorySnapshot {
  character_id: string;
  soul: { content: string; revision: number };
  user_long_term: { content: string; revision: number };
  user_recent: { content: string; revision: number };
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
}

export interface RevokeEventsResponse {
  character_id: string;
  revoke_event_id: string;
  revoked_count: number;
}

export interface ExperienceSummary {
  experience_id: string;
  title: string | null;
  status: "active" | "completed";
  source_device_id: string;
  created_at: number;
  last_active_at: number;
  latest_checkpoint_id: string | null;
}

export type PeerScope =
  | "capabilities"
  | "client_chat"
  | "client_admin"
  | "experience_pull"
  | "notify"
  | "rpc_tool"
  | "rpc_shell";

export interface PeerRecord {
  peer_id: string;
  label: string;
  scopes: PeerScope[];
  endpoint_addr?: NetworkIdentity["endpoint_addr"];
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
    }
  | {
      type: "step_committed";
      step: number;
      event_id: string;
    }
  | {
      type: "turn_completed";
      experience_id: string;
      steps_executed: number;
      final_message: string | null;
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
      type: "metered_prompt_pending";
      prompt: PendingMeteredPrompt;
    }
  | {
      type: "state_changed";
      character_id?: string | null;
    };

export type PluginKind = "builtin" | "js" | "command" | "mcp";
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

export interface PluginRecord {
  id: string;
  name: string;
  version: string;
  description: string;
  author?: string;
  scope: PluginScope;
  kind: PluginKind;
  builtin: boolean;
  enabled: boolean;
  status: PluginStatus;
  error?: string;
  character_scope?: string | null;
  settings?: Record<string, unknown>;
  config_schema?: PluginConfigField[];
  configured_secrets?: string[];
  capabilities: PluginCapabilitySpec[];
}

export interface PluginNodeGroup {
  device_id: string;
  label: string;
  peer_id?: string;
  is_self: boolean;
  online: boolean;
  plugins: PluginRecord[];
}

export interface PluginsOverviewResponse {
  plugins_dir: string;
  global: PluginRecord[];
  nodes: PluginNodeGroup[];
}

export interface PluginPatch {
  enabled?: boolean;
  character_scope?: string | null;
  settings?: Record<string, unknown>;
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
