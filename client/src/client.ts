import type {
  ActiveStreamResponse,
  BackupSyncStatus,
  BilateralDeviceGrant,
  CenterReply,
  CenterRequest,
  CharacterConfig,
  CharacterMemorySnapshot,
  CharacterPatch,
  CharacterPolicyResponse,
  CharacterTarget,
  CompactOutcome,
  CompactReference,
  DeviceTrustTier,
  ExperienceKind,
  ExperienceSummary,
  FullBackupOutcome,
  GroupAccessRole,
  HybridVerifyKey,
  MemoryLayerName,
  MemorySlot,
  MeteredDecision,
  NetworkIdentity,
  NodeConfigPatch,
  PeerRecord,
  PeerScope,
  PluginMutationResponse,
  OAuthFlowStatusView,
  OAuthOwner,
  OAuthStartResult,
  OAuthStatus,
  AuthProfileView,
  NotifyPolicy,
  PhoneApprovalItem,
  PhoneAttachment,
  PhoneChatDetail,
  PhoneChatSummary,
  PhoneUiEvent,
  PluginAccountSummary,
  PluginAccess,
  PluginPatch,
  PluginReloadResponse,
  PluginSaveStatus,
  PluginWebhookRuleItem,
  PluginsOverviewResponse,
  WebhookDeliveryRecord,
  PrioritySyncResponse,
  PublicNodeConfig,
  RevokeEventsResponse,
  RootIdentityResponse,
  RuntimeStreamEvent,
  ServerPushEvent,
  StreamUploadOutcome,
  TerritoryInboundRule,
  ToolSpec,
  TrustedUserRecord,
  TurnOutcome,
  XWingPublicKey,
} from "./types.js";

export interface AnimusClientOptions {
  baseUrl?: string;
  apiToken?: string;
  fetchImpl?: typeof fetch;
}

/**
 * Zero-dependency HTTP/SSE client for `animus-node`.
 * Works directly in Electron renderer/main, browsers, and Node 20+.
 */
export class AnimusClient {
  private readonly baseUrl: string;
  private readonly apiToken?: string;
  private readonly fetchImpl: typeof fetch;
  private managementPeer?: string;

  forPluginDevice(peerId: string): AnimusClient {
    const remote = new AnimusClient({ baseUrl: this.baseUrl, apiToken: this.apiToken, fetchImpl: this.fetchImpl });
    remote.managementPeer = peerId;
    return remote;
  }

  constructor(options: AnimusClientOptions = {}) {
    this.baseUrl = (options.baseUrl ?? "http://127.0.0.1:8787").replace(/\/+$/, "");
    this.apiToken = options.apiToken;
    this.fetchImpl = options.fetchImpl ?? globalThis.fetch.bind(globalThis);
  }

  getBaseUrl(): string {
    return this.baseUrl;
  }

  private buildHeaders(extra?: Record<string, string>): Record<string, string> | undefined {
    if (!this.apiToken && !extra) return undefined;
    return {
      ...(extra ?? {}),
      ...(this.apiToken ? { Authorization: `Bearer ${this.apiToken}` } : {}),
    };
  }

  async diagnostics() {
    return this.jsonRequest<{
      alerts: string[];
      active: number;
      longest: number;
      calls: number;
      errors: number;
      per_minute: number;
      tasks: [string, number, number][];
      history: Array<{ kind: string; time: number }>;
      storage: {
        ledger_bytes?: number;
        d1_bytes?: number;
        pending: number;
        usage: null | { calls: number; tokens: number; cost_nanos: number; unknown: number };
      };
    }>("GET", "/api/v1/diagnostics");
  }

  async health(): Promise<{ status: string; service: string }> {
    return this.jsonRequest("GET", "/health");
  }

  // --- Node Configuration ---

  async modelUsage() {
    return this.jsonRequest<
      Array<{
        model: string;
        calls: number;
        redirected: number;
        input: number;
        cached: number;
        output: number;
        cost_nanos: number;
        unreported: number;
        unpriced: number;
      }>
    >("GET", "/api/v1/usage");
  }

  chatGptSignIn() {
    return this.jsonRequest<{ url: string }>("POST", "/api/v1/oauth/chatgpt");
  }

  chatGptStatus() {
    return this.jsonRequest<{ connected: boolean; status: string | null }>("GET", "/api/v1/oauth/chatgpt");
  }

  chatGptModels() {
    return this.jsonRequest<Array<{ id: string; label: string | null }>>("GET", "/api/v1/oauth/chatgpt/models");
  }

  async getConfig(): Promise<PublicNodeConfig> {
    return this.jsonRequest("GET", "/api/v1/config");
  }

  async patchConfig(patch: NodeConfigPatch): Promise<PublicNodeConfig> {
    return this.jsonRequest("PATCH", "/api/v1/config", patch);
  }

  async listJobs(character: string) {
    return this.jsonRequest<{
      device: string;
      jobs: Array<{
        revision: number;
        event_id: string;
        synced: boolean;
        local_grant: boolean;
        job: {
          id: string;
          experience_id: string;
          title: string;
          steps: string[];
          completed_steps: number;
          depends_on: string | null;
          target: string | null;
          owner: string;
          global: boolean;
          allow_tools: boolean;
          attempts: number;
          error: string | null;
          phase:
            | "ready"
            | "running"
            | "pausing"
            | "paused"
            | "review"
            | "failed"
            | "done"
            | "cancelled";
        };
      }>;
    }>("GET", `/api/v1/jobs/${encodeURIComponent(character)}`);
  }

  async createJob(
    character: string,
    data: {
      title: string;
      steps: string[];
      allow_tools: boolean;
      depends_on?: string;
    },
  ) {
    return this.jsonRequest<{ id: string }>(
      "POST",
      `/api/v1/jobs/${encodeURIComponent(character)}`,
      data,
    );
  }

  async controlJob(
    character: string,
    id: string,
    revision: number,
    action: "cancel" | "pause" | "resume" | "retry" | "handoff",
    destination?: string,
  ) {
    return this.jsonRequest<boolean>(
      "POST",
      `/api/v1/jobs/${encodeURIComponent(character)}/${encodeURIComponent(id)}`,
      { revision, action, destination },
    );
  }

  async listTasks() {
    return this.jsonRequest<Array<{
      id: string;
      character: string | null;
      command: string;
      started: number;
      finished: number | null;
      status: "running" | "paused" | "completed" | "failed" | "killed" | "unknown";
      code: number | null;
    }>>("GET", "/api/v1/tasks");
  }

  async pauseTask(id: string, pause: boolean) {
    return this.jsonRequest<boolean>("POST", `/api/v1/tasks/${encodeURIComponent(id)}/pause`, pause);
  }

  async cancelTask(id: string) {
    return this.jsonRequest<{ killing: boolean }>("POST", `/api/v1/tasks/${encodeURIComponent(id)}/cancel`);
  }

  // --- Tools & Plugins ---

  async listTools(): Promise<ToolSpec[]> {
    const res = await this.jsonRequest<{ tools: ToolSpec[] }>("GET", "/api/v1/tools");
    return res.tools;
  }

  async unregisterPlugin(
    pluginId: string,
    revision: number,
  ): Promise<{ plugin_id: string; removed_tools: string[] }> {
    return this.deletePlugin(pluginId, revision);
  }

  async startOAuth(
    owner: OAuthOwner,
    extra?: {
      profile_id?: string;
      client_id?: string;
      client_secret?: string;
      spec?: Record<string, unknown>;
      fields?: Record<string, string>;
      expected_account?: string;
      expected_revision?: number;
    },
  ): Promise<OAuthStartResult> {
    return this.jsonRequest("POST", "/api/v1/oauth/start", { owner, ...(extra ?? {}) });
  }

  async completeOAuthManual(
    flowId: string,
    callbackInput: string,
  ): Promise<{ ok: boolean; owner: OAuthOwner }> {
    return this.jsonRequest("POST", "/api/v1/oauth/complete", {
      flow_id: flowId,
      callback_input: callbackInput,
    });
  }

  async getOAuthFlowStatus(flowId: string): Promise<OAuthFlowStatusView> {
    return this.jsonRequest("GET", `/api/v1/oauth/flows/${encodeURIComponent(flowId)}`);
  }

  async cancelOAuthFlow(flowId: string): Promise<{ ok: boolean }> {
    return this.jsonRequest(
      "POST",
      `/api/v1/oauth/flows/${encodeURIComponent(flowId)}/cancel`,
    );
  }

  async disconnectOAuth(owner: OAuthOwner): Promise<{ ok: boolean }> {
    return this.jsonRequest("POST", "/api/v1/oauth/disconnect", { owner });
  }

  async submitAuthCredentials(
    owner: OAuthOwner,
    fields: Record<string, string>,
    profileId?: string,
    expected?: { expected_account?: string; expected_revision?: number },
  ): Promise<{ ok: boolean; status: OAuthStatus; accounts?: PluginAccountSummary[] }> {
    return this.jsonRequest("POST", "/api/v1/oauth/credentials", {
      owner,
      fields,
      ...(profileId ? { profile_id: profileId } : {}),
      ...(expected ?? {}),
    });
  }

  async listPluginAccounts(pluginId: string): Promise<{
    plugin_id: string;
    multi_account: boolean;
    profiles: AuthProfileView[];
    accounts: PluginAccountSummary[];
  }> {
    return this.jsonRequest("GET", `/api/v1/oauth/accounts/${encodeURIComponent(pluginId)}`);
  }

  async setDefaultPluginAccount(
    pluginId: string,
    accountId: string,
    expectedRevision?: number,
  ): Promise<{ ok: boolean; accounts: PluginAccountSummary[] }> {
    const query = expectedRevision === undefined ? "" : `?expected_revision=${expectedRevision}`;
    return this.jsonRequest(
      "PATCH",
      `/api/v1/oauth/accounts/${encodeURIComponent(pluginId)}/${encodeURIComponent(accountId)}/default${query}`,
    );
  }

  async listPluginWebhookRules(pluginId: string): Promise<{
    plugin_id: string;
    character_scope?: string | null;
    rules: PluginWebhookRuleItem[];
  }> {
    return this.jsonRequest("GET", `/api/v1/plugins/${encodeURIComponent(pluginId)}/webhooks/rules`);
  }

  async createPluginWebhookRule(
    pluginId: string,
    params: {
      character_id: string;
      name: string;
      prompt: string;
      event_type?: string;
      source?: string;
      channel?: string;
      filters?: Record<string, string>;
      cooldown_secs?: number;
      enabled?: boolean;
    },
  ): Promise<PluginWebhookRuleItem> {
    return this.jsonRequest(
      "POST",
      `/api/v1/plugins/${encodeURIComponent(pluginId)}/webhooks/rules`,
      params,
    );
  }

  async patchPluginWebhookRule(
    pluginId: string,
    characterId: string,
    ruleId: string,
    patch: { enabled?: boolean; name?: string; prompt?: string; cooldown_secs?: number },
  ): Promise<{ character_id: string; rule: PluginWebhookRuleItem["rule"] }> {
    return this.jsonRequest(
      "PATCH",
      `/api/v1/plugins/${encodeURIComponent(pluginId)}/webhooks/rules/${encodeURIComponent(characterId)}/${encodeURIComponent(ruleId)}`,
      patch,
    );
  }

  async deletePluginWebhookRule(
    pluginId: string,
    characterId: string,
    ruleId: string,
  ): Promise<{ deleted: boolean; rule_id: string }> {
    return this.jsonRequest(
      "DELETE",
      `/api/v1/plugins/${encodeURIComponent(pluginId)}/webhooks/rules/${encodeURIComponent(characterId)}/${encodeURIComponent(ruleId)}`,
    );
  }

  async listPluginWebhookDeliveries(
    pluginId: string,
    limit = 30,
  ): Promise<{ plugin_id: string; deliveries: WebhookDeliveryRecord[] }> {
    return this.jsonRequest(
      "GET",
      `/api/v1/plugins/${encodeURIComponent(pluginId)}/webhooks/deliveries?limit=${limit}`,
    );
  }

  async testPluginWebhook(
    pluginId: string,
    params: {
      channel?: string;
      headers?: Record<string, string>;
      payload?: unknown;
      raw_body?: string;
      dry_run?: boolean;
    },
  ): Promise<{
    ok: boolean;
    dry_run: boolean;
    parsed: Record<string, unknown>;
    delivery: WebhookDeliveryRecord;
  }> {
    return this.jsonRequest(
      "POST",
      `/api/v1/plugins/${encodeURIComponent(pluginId)}/webhooks/test`,
      params,
    );
  }

  // --- PQC Identity, Trusted Users & Bilateral Territory Rules ---

  async getRootIdentity(): Promise<RootIdentityResponse> {
    return this.jsonRequest("GET", "/api/v1/identity");
  }

  async delegateDeviceOffline(params: {
    device_id: string;
    device_sig_pk: HybridVerifyKey;
    device_kem_pk: XWingPublicKey;
    tier?: DeviceTrustTier;
    ttl_ms?: number;
  }): Promise<{ delegation: Record<string, unknown> }> {
    return this.jsonRequest("POST", "/api/v1/identity/delegate-device", params);
  }

  async listUsers(): Promise<TrustedUserRecord[]> {
    const res = await this.jsonRequest<{ users: TrustedUserRecord[] }>("GET", "/api/v1/users");
    return res.users;
  }

  async upsertUser(params: {
    label: string;
    public_key: HybridVerifyKey;
    verified?: boolean;
  }): Promise<TrustedUserRecord> {
    return this.jsonRequest("POST", "/api/v1/users", params);
  }

  async verifyUser(userId: string): Promise<TrustedUserRecord> {
    return this.jsonRequest("POST", `/api/v1/users/${encodeURIComponent(userId)}/verify`);
  }

  async removeUser(userId: string): Promise<{ user_id: string; removed: boolean }> {
    return this.jsonRequest("DELETE", `/api/v1/users/${encodeURIComponent(userId)}`);
  }

  async listTerritoryRules(): Promise<TerritoryInboundRule[]> {
    const res = await this.jsonRequest<{ rules: TerritoryInboundRule[] }>(
      "GET",
      "/api/v1/network/territory/rules",
    );
    return res.rules;
  }

  async upsertTerritoryRule(params: {
    user_id: string;
    device_id?: string | null;
    target: CharacterTarget;
    scopes: PeerScope[];
  }): Promise<TerritoryInboundRule> {
    return this.jsonRequest("POST", "/api/v1/network/territory/rules", params);
  }

  async removeTerritoryRule(ruleId: string): Promise<{ rule_id: string; removed: boolean }> {
    return this.jsonRequest(
      "DELETE",
      `/api/v1/network/territory/rules/${encodeURIComponent(ruleId)}`,
    );
  }

  async getCharacterPolicy(characterId: string): Promise<CharacterPolicyResponse> {
    return this.jsonRequest(
      "GET",
      `/api/v1/characters/${encodeURIComponent(characterId)}/policy`,
    );
  }

  async putCharacterPolicy(
    characterId: string,
    policy: {
      direct_chat_users?: string[];
      group_members?: Record<string, GroupAccessRole>;
      share_owner_private_memory_externally?: boolean;
      sync_device_ids?: string[];
      territory_grants?: Record<string, PeerScope[]>;
      revoked_device_ids?: string[];
      auth_claim_ttl_ms?: number;
    },
  ): Promise<CharacterPolicyResponse> {
    return this.jsonRequest(
      "PUT",
      `/api/v1/characters/${encodeURIComponent(characterId)}/policy`,
      policy,
    );
  }

  async getCharacterDeviceGrants(characterId: string): Promise<{
    character_uuid: string;
    owner_user_id: string;
    grants: BilateralDeviceGrant[];
    inbound_rules: TerritoryInboundRule[];
  }> {
    return this.jsonRequest(
      "GET",
      `/api/v1/characters/${encodeURIComponent(characterId)}/device-grants`,
    );
  }

  async putMemorySlot(
    characterId: string,
    slot: MemorySlot,
    content: string,
  ): Promise<{ character_uuid: string; slot: MemorySlot; slot_key: string; content: string; revision: number }> {
    return this.jsonRequest(
      "PUT",
      `/api/v1/characters/${encodeURIComponent(characterId)}/memory/slot`,
      { slot, content },
    );
  }

  async createExperience(
    characterId: string,
    params: { title?: string; kind: ExperienceKind; participants?: string[] },
  ): Promise<{ experience_id: string; title: string | null; kind: ExperienceKind; participants: string[] }> {
    return this.jsonRequest(
      "POST",
      `/api/v1/characters/${encodeURIComponent(characterId)}/experiences`,
      params,
    );
  }

  async updateExperienceParticipants(
    characterId: string,
    experienceId: string,
    participants: string[],
  ): Promise<{ experience_id: string; participants: string[] }> {
    return this.jsonRequest(
      "PUT",
      `/api/v1/characters/${encodeURIComponent(characterId)}/experiences/${encodeURIComponent(experienceId)}/participants`,
      { participants },
    );
  }

  // --- P2P Network & Peer Pairing ---

  async sendFile(peer_id: string, name: string, data: string): Promise<boolean> {
    return this.jsonRequest("POST", "/api/v1/files/send", { peer_id, name, data });
  }

  async sendFileChunk(
    peer_id: string,
    offer: boolean,
    part: {
      name: string;
      offset: number;
      size: number;
      digest: string;
      data: string;
    },
  ) {
    return this.jsonRequest<{ next: number }>("POST", "/api/v1/files/chunk", {
      peer_id,
      offer,
      part,
    });
  }

  async receivedFiles() {
    return this.jsonRequest<Array<{
      id: number;
      name: string;
      sender: string;
      digest: string;
      size: number;
    }>>("GET", "/api/v1/files");
  }

  async downloadFile(id: number, offset = 0): Promise<string> {
    return this.jsonRequest("GET", `/api/v1/files/${id}?offset=${offset}`);
  }

  async deleteFile(id: number): Promise<boolean> {
    return this.jsonRequest("DELETE", `/api/v1/files/${id}`);
  }

  async getNetworkIdentity(): Promise<NetworkIdentity> {
    return this.jsonRequest("GET", "/api/v1/network/identity");
  }

  async listPeers(): Promise<PeerRecord[]> {
    const res = await this.jsonRequest<{ peers: PeerRecord[] }>("GET", "/api/v1/network/peers");
    return res.peers;
  }

  /** Pass the remote node's getNetworkIdentity().endpoint_addr when available. */
  async pairPeer(
    peerId: string,
    label: string,
    scopes: PeerScope[],
    endpointAddr?: NetworkIdentity["endpoint_addr"],
  ): Promise<PeerRecord> {
    return this.jsonRequest("POST", "/api/v1/network/peers", {
      peer_id: peerId,
      label,
      scopes,
      endpoint_addr: endpointAddr,
    });
  }

  async createInvitation() {
    return this.jsonRequest<{
      animus: number;
      token: string;
      endpoint_id: string;
      endpoint_addr: unknown;
      owner_user_id: string;
    }>("POST", "/api/v1/network/invite");
  }

  async invitationStatus(token: string) {
    return this.jsonRequest<{ candidate: string | null; label?: string | null }>(
      "POST",
      "/api/v1/network/candidate",
      { token },
    );
  }

  async finishInvitation(token: string, accept?: string, ttlMs?: number | null) {
    const body: { token: string; accept?: string; ttl_ms?: number } = { token, accept };
    if (ttlMs != null) body.ttl_ms = ttlMs;
    return this.jsonRequest<boolean>("POST", "/api/v1/network/confirm", body);
  }

  async setPeerExpiry(peerId: string, ttlMs: number | null): Promise<PeerRecord> {
    return this.jsonRequest<PeerRecord>(
      "PATCH",
      `/api/v1/network/peers/${encodeURIComponent(peerId)}/expiry`,
      { ttl_ms: ttlMs },
    );
  }

  async authorizeAndHost(characterId: string, endpoint: string) {
    return this.jsonRequest<{ installed: string; policy_ready?: boolean; cloud_configured?: boolean }>(
      "POST",
      `/api/v1/characters/${encodeURIComponent(characterId)}/host/${encodeURIComponent(endpoint)}?authorize=true`,
    );
  }

  async peerGrants(id: string) {
    return this.jsonRequest<{
      owner: string | null;
      inbound: PeerScope[] | null;
      outbound: PeerScope[] | null;
    }>("POST", `/api/v1/network/peers/${encodeURIComponent(id)}/grants`);
  }

  async probePeer(id: string) {
    return this.jsonRequest<{
      status: "online" | "restricted" | "unreachable" | "timeout";
      latency_ms?: number;
      same_owner_territory?: boolean;
      device?: string;
      tools?: string[];
      reason?: string;
    }>("POST", `/api/v1/network/peers/${encodeURIComponent(id)}/probe`);
  }

  async unpairPeer(peerId: string): Promise<{ peer_id: string; removed: boolean }> {
    return this.jsonRequest("DELETE", `/api/v1/network/peers/${encodeURIComponent(peerId)}`);
  }

  // --- Characters ---

  async listInbox() {
    return this.jsonRequest<Array<{
      id: string;
      character: string;
      character_uuid: string;
      time: number;
      read: boolean;
      text: string;
    }>>("GET", "/api/v1/inbox");
  }

  async markInboxRead(id: string): Promise<boolean> {
    return this.jsonRequest("PUT", `/api/v1/inbox/${encodeURIComponent(id)}/read`);
  }

  async listCharacters(): Promise<CharacterConfig[]> {
    const res = await this.jsonRequest<{ characters: CharacterConfig[] }>(
      "GET",
      "/api/v1/characters",
    );
    return res.characters;
  }

  async upsertCharacter(config: CharacterConfig): Promise<CharacterConfig> {
    return this.jsonRequest("POST", "/api/v1/characters", config);
  }

  // --- Agent Phone: human-facing group chats and approvals ---

  async getPhoneProfile(): Promise<{ user_id: string; display_name: string | null }> {
    return this.jsonRequest("GET", "/api/v1/phone/profile");
  }

  async updatePhoneProfile(displayName: string): Promise<{ user_id: string; display_name: string }> {
    return this.jsonRequest("PATCH", "/api/v1/phone/profile", { display_name: displayName });
  }

  async uploadPhoneAttachment(
    channelId: string,
    payload: {
      filename: string;
      mime_type: string;
      kind?: "image" | "file" | "sticker";
      data_base64: string;
    },
  ): Promise<PhoneAttachment> {
    return this.jsonRequest(
      "POST",
      `/api/v1/phone/chats/${encodeURIComponent(channelId)}/attachments`,
      payload,
    );
  }

  async downloadPhoneAttachment(channelId: string, attachmentId: string): Promise<Blob> {
    const res = await this.fetchImpl(
      `${this.baseUrl}/api/v1/phone/chats/${encodeURIComponent(channelId)}/attachments/${encodeURIComponent(attachmentId)}`,
      { headers: this.buildHeaders() },
    );
    if (!res.ok) {
      throw new Error(`HTTP ${res.status} downloading attachment`);
    }
    return res.blob();
  }

  async listPhoneChats(): Promise<PhoneChatSummary[]> {
    return this.jsonRequest("GET", "/api/v1/phone/chats");
  }

  async createPhoneGroup(name: string, members: string[]) {
    return this.jsonRequest<{ channel_id: string }>("POST", "/api/v1/phone/groups", {
      name,
      members,
    });
  }

  async getPhoneChat(
    channelId: string,
    opts: { before?: string; limit?: number } = {},
  ): Promise<PhoneChatDetail> {
    const query = new URLSearchParams();
    if (opts.before) query.set("before", opts.before);
    if (opts.limit !== undefined) query.set("limit", String(opts.limit));
    const suffix = query.toString() ? `?${query.toString()}` : "";
    return this.jsonRequest(
      "GET",
      `/api/v1/phone/chats/${encodeURIComponent(channelId)}${suffix}`,
    );
  }

  async sendPhoneMessage(
    channelId: string,
    message: {
      id: string;
      text: string;
      mentions?: string[];
      mention_all?: boolean;
      attachments?: PhoneAttachment[];
    },
  ) {
    return this.jsonRequest<{ event_id: string; accepted: boolean }>(
      "POST",
      `/api/v1/phone/chats/${encodeURIComponent(channelId)}/messages`,
      message,
    );
  }

  async markPhoneRead(
    channelId: string,
    lastReadEventId: string,
    lastReadAt: number,
  ) {
    return this.jsonRequest<{ ok: true }>(
      "POST",
      `/api/v1/phone/chats/${encodeURIComponent(channelId)}/read`,
      { last_read_event_id: lastReadEventId, last_read_at: lastReadAt },
    );
  }

  async setPhonePolicy(channelId: string, policy: NotifyPolicy) {
    return this.jsonRequest<{ ok: true }>(
      "PATCH",
      `/api/v1/phone/chats/${encodeURIComponent(channelId)}/policy`,
      { policy },
    );
  }

  async renamePhoneGroup(channelId: string, name: string) {
    return this.jsonRequest<{ ok: true }>(
      "PATCH",
      `/api/v1/phone/groups/${encodeURIComponent(channelId)}`,
      { name },
    );
  }

  async addPhoneMember(channelId: string, member: string) {
    return this.jsonRequest<{ ok: true }>(
      "POST",
      `/api/v1/phone/groups/${encodeURIComponent(channelId)}/members`,
      { member },
    );
  }

  async removePhoneMember(
    channelId: string,
    participantId: string,
    nextAdmin?: string,
  ) {
    const query = nextAdmin ? `?next_admin=${encodeURIComponent(nextAdmin)}` : "";
    return this.jsonRequest<{ ok: true }>(
      "DELETE",
      `/api/v1/phone/groups/${encodeURIComponent(channelId)}/members/${encodeURIComponent(participantId)}${query}`,
    );
  }

  async transferPhoneAdmin(channelId: string, newAdmin: string) {
    return this.jsonRequest<{ ok: true }>(
      "POST",
      `/api/v1/phone/groups/${encodeURIComponent(channelId)}/admin`,
      { new_admin: newAdmin },
    );
  }

  async dissolvePhoneGroup(channelId: string) {
    return this.jsonRequest<{ ok: true }>(
      "DELETE",
      `/api/v1/phone/groups/${encodeURIComponent(channelId)}`,
    );
  }

  async listPhoneApprovals(characterId?: string): Promise<PhoneApprovalItem[]> {
    const query = characterId
      ? `?character_id=${encodeURIComponent(characterId)}`
      : "";
    return this.jsonRequest("GET", `/api/v1/phone/approvals${query}`);
  }

  async resolvePhoneApproval(requestId: string, approved: boolean) {
    return this.jsonRequest<{
      status: "approved" | "rejected";
      channel_id?: string;
    }>(
      "POST",
      `/api/v1/phone/approvals/${encodeURIComponent(requestId)}`,
      { approved },
    );
  }

  async *streamPhoneEvents(
    signal?: AbortSignal,
  ): AsyncGenerator<PhoneUiEvent, void, void> {
    const resp = await this.fetchImpl(`${this.baseUrl}/api/v1/phone/stream`, {
      method: "GET",
      headers: this.buildHeaders({ Accept: "text/event-stream" }),
      signal,
    });
    if (!resp.ok) {
      const errText = await resp.text().catch(() => "");
      throw new Error(`Animus phone stream failed (${resp.status}): ${errText}`);
    }
    if (!resp.body) {
      throw new Error("Animus phone stream response has no body");
    }
    const reader = resp.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let extracted = extractSseFrame(buffer);
        while (extracted) {
          buffer = extracted.rest;
          const parsed = parseSseJson<PhoneUiEvent>(extracted.frame);
          if (parsed) yield parsed;
          extracted = extractSseFrame(buffer);
        }
      }
      buffer += decoder.decode();
      if (buffer.trim().length > 0) {
        const parsed = parseSseJson<PhoneUiEvent>(buffer);
        if (parsed) yield parsed;
      }
    } finally {
      reader.releaseLock();
    }
  }

  async getCharacter(characterId: string): Promise<CharacterConfig> {
    return this.jsonRequest("GET", `/api/v1/characters/${encodeURIComponent(characterId)}`);
  }

  async patchCharacter(characterId: string, patch: CharacterPatch): Promise<CharacterConfig> {
    return this.jsonRequest(
      "PATCH",
      `/api/v1/characters/${encodeURIComponent(characterId)}`,
      patch,
    );
  }

  async deleteCharacter(characterId: string): Promise<{ character_id: string; deleted: boolean }> {
    return this.jsonRequest("DELETE", `/api/v1/characters/${encodeURIComponent(characterId)}`);
  }

  // --- Memory, Experiences & Dreaming ---

  async getMemory(characterId: string): Promise<CharacterMemorySnapshot> {
    return this.jsonRequest(
      "GET",
      `/api/v1/characters/${encodeURIComponent(characterId)}/memory`,
    );
  }

  async wakeWebhooks(characterId: string) {
    return this.jsonRequest<Array<{ name: string; path: string; token: string }>>(
      "GET",
      `/api/v1/characters/${encodeURIComponent(characterId)}/wake-webhooks`,
    );
  }

  async memoryHistory(characterId: string) {
    return this.jsonRequest<
      Array<{
        id: string;
        layer: MemoryLayerName;
        slot_key: string;
        revision: number;
        time: number;
        device: string;
        content: string;
        locked: boolean;
        source: "manual" | "agent_tool" | "dreaming" | "conflict_fix";
        evidence: Array<{
          event_id: string;
          experience_id: string;
          title: string | null;
          time: number;
          text: string;
        }>;
      }>
    >("GET", `/api/v1/characters/${encodeURIComponent(characterId)}/memory/history`);
  }

  async updateMemoryLayer(
    characterId: string,
    layer: MemoryLayerName,
    content: string,
    options?: { locked: boolean; expected_revision: number },
  ): Promise<{ character_id: string; layer: MemoryLayerName; revision: number }> {
    return this.jsonRequest(
      "PUT",
      `/api/v1/characters/${encodeURIComponent(characterId)}/memory/${encodeURIComponent(layer)}`,
      { content, ...options },
    );
  }

  async listSkills(characterId: string) {
    return this.jsonRequest<{
      skills: import("./types.js").SkillEntry[];
      audit: import("./types.js").SkillAuditEntry[];
    }>("GET", `/api/v1/characters/${encodeURIComponent(characterId)}/skills`);
  }

  async upsertSkillFile(
    characterId: string,
    payload: {
      slug: string;
      path?: string;
      name?: string;
      description?: string;
      content: string;
      reason?: string;
    },
  ) {
    return this.jsonRequest<{ event_id: string; slug: string; path: string }>(
      "POST",
      `/api/v1/characters/${encodeURIComponent(characterId)}/skills/files`,
      payload,
    );
  }

  async deleteSkillFile(characterId: string, slug: string, path: string, reason = "") {
    const qs = new URLSearchParams({ path, reason }).toString();
    return this.jsonRequest<{ event_id: string; deleted: boolean }>(
      "DELETE",
      `/api/v1/characters/${encodeURIComponent(characterId)}/skills/${encodeURIComponent(slug)}/files?${qs}`,
    );
  }

  async deleteSkill(characterId: string, slug: string, reason = "") {
    const qs = new URLSearchParams({ reason }).toString();
    return this.jsonRequest<{ event_id: string; deleted: boolean }>(
      "DELETE",
      `/api/v1/characters/${encodeURIComponent(characterId)}/skills/${encodeURIComponent(slug)}?${qs}`,
    );
  }

  async listExperiences(
    characterId: string,
    options?: { category?: "conversation" | "dream" },
  ): Promise<ExperienceSummary[]> {
    const category = options?.category;
    const query = category ? `?category=${encodeURIComponent(category)}` : "";
    const res = await this.jsonRequest<{ experiences: ExperienceSummary[] }>(
      "GET",
      `/api/v1/characters/${encodeURIComponent(characterId)}/experiences${query}`,
    );
    return res.experiences;
  }

  async searchExperiences(
    characterId: string,
    query: {
      query: string;
      tags?: string[];
      source_device_id?: string;
      experience_id?: string;
      since?: number;
      until?: number;
      before?: [number, number];
      limit?: number;
    },
  ) {
    return this.jsonRequest<
      Array<{
        event_id: string;
        experience_id: string;
        source_device_id: string;
        kind: string;
        text: string;
        tags: string[];
        cursor: [number, number];
      }>
    >("POST", `/api/v1/characters/${encodeURIComponent(characterId)}/experiences/search`, query);
  }

  async updateExperienceTags(
    characterId: string,
    experienceId: string,
    tags: string[],
  ): Promise<{ character_uuid: string; experience_id: string; tags: string[] }> {
    return this.jsonRequest(
      "PUT",
      `/api/v1/characters/${encodeURIComponent(characterId)}/experiences/${encodeURIComponent(experienceId)}/tags`,
      { tags },
    );
  }

  async updateExperience(
    characterId: string,
    experienceId: string,
    patch: {
      title?: string;
      summary?: string;
      tags?: string[];
      status?: "active" | "completed";
    },
  ): Promise<{
    character_uuid: string;
    experience_id: string;
    title: string | null;
    summary: string | null;
    tags: string[];
    status: "active" | "completed";
  }> {
    return this.jsonRequest(
      "PATCH",
      `/api/v1/characters/${encodeURIComponent(characterId)}/experiences/${encodeURIComponent(experienceId)}`,
      patch,
    );
  }

  async summarizeExperience(
    characterId: string,
    experienceId: string,
  ): Promise<{
    character_uuid: string;
    experience_id: string;
    summary: string;
  }> {
    return this.jsonRequest(
      "POST",
      `/api/v1/characters/${encodeURIComponent(characterId)}/experiences/${encodeURIComponent(experienceId)}/summarize`,
      {},
    );
  }

  async getExperienceStream(
    characterId: string,
    experienceId: string,
  ): Promise<{ character_id: string; experience_id: string; events: unknown[] }> {
    return this.jsonRequest(
      "GET",
      `/api/v1/characters/${encodeURIComponent(characterId)}/experiences/${encodeURIComponent(experienceId)}/stream`,
    );
  }

  async getActiveStream(characterId: string): Promise<ActiveStreamResponse> {
    return this.jsonRequest(
      "GET",
      `/api/v1/characters/${encodeURIComponent(characterId)}/active-stream`,
    );
  }

  async revokeEvents(
    characterId: string,
    experienceId: string,
    targetEventIds: string[],
    reason?: string,
  ): Promise<RevokeEventsResponse> {
    return this.jsonRequest(
      "POST",
      `/api/v1/characters/${encodeURIComponent(characterId)}/revoke`,
      {
        experience_id: experienceId,
        target_event_ids: targetEventIds,
        reason,
      },
    );
  }

  async triggerDream(characterId: string): Promise<{
    outcome: string;
    status?: "updated" | "skipped";
    digested_count?: number;
    experiences_processed?: number;
    updated_layers?: unknown[];
  }> {
    return this.jsonRequest(
      "POST",
      `/api/v1/characters/${encodeURIComponent(characterId)}/dream`,
    );
  }

  async triggerCompact(
    characterId: string,
    extraReferences: CompactReference[] = [],
  ): Promise<CompactOutcome> {
    return this.jsonRequest(
      "POST",
      `/api/v1/characters/${encodeURIComponent(characterId)}/compact`,
      { extra_references: extraReferences },
    );
  }

  // --- Cloud Sync, Per-Experience Stream Upload & 24h Backup ---

  async getSyncStatus(): Promise<BackupSyncStatus> {
    return this.jsonRequest("GET", "/api/v1/sync/status");
  }

  async triggerPrioritySync(): Promise<PrioritySyncResponse> {
    return this.jsonRequest("POST", "/api/v1/sync/priority");
  }

  async uploadExperiences(
    experienceIds: string[],
    forceOnMetered = false,
  ): Promise<StreamUploadOutcome> {
    return this.jsonRequest("POST", "/api/v1/sync/experiences", {
      experience_ids: experienceIds,
      force_on_metered: forceOnMetered,
    });
  }

  async listArchives() {
    return this.jsonRequest<{ directory: string; names: string[] }>(
      "GET",
      "/api/v1/backup/archives",
    );
  }

  async createPortableArchive(password: string) {
    return this.jsonRequest<{ name: string }>("POST", "/api/v1/backup/archives", { password });
  }

  async recoverArchive(name: string, password: string | undefined, verifyOnly: boolean) {
    return this.jsonRequest<{ files: number; bytes: number; directory: string | null }>(
      "POST",
      "/api/v1/backup/restore",
      { name, password, verify_only: verifyOnly },
    );
  }

  async compactLedger(options: {
    dry_run: boolean;
    confirm?: boolean;
    force_include_stale_active_days?: number;
    expected_cutoffs?: Record<string, number>;
  }) {
    return this.jsonRequest<{
      local_only: boolean;
      ledger_bytes: number;
      d1_bytes: number;
      characters: Array<{ character_uuid: string; rows?: number; cutoff?: number; blocked?: string; delete_pending?: boolean }>;
    }>("POST", "/api/v1/storage/compact-ledger", options);
  }

  async triggerFullBackup(options?: {
    localOnly?: boolean;
    forceOnMetered?: boolean;
  }): Promise<FullBackupOutcome> {
    return this.jsonRequest("POST", "/api/v1/backup/full", {
      local_only: options?.localOnly ?? false,
      force_on_metered: options?.forceOnMetered ?? false,
    });
  }

  async listVault(page: number) {
    return this.jsonRequest<
      Array<{
        id: string;
        kind: "backup";
        name: string;
        digest: string;
        size: number;
        received: number;
        created: number;
      }>
    >("GET", `/api/v1/vault?page=${page}`);
  }

  async localVaultBackups() {
    return this.jsonRequest<string[]>("GET", "/api/v1/vault/local");
  }

  async uploadVault(path: string) {
    return this.jsonRequest<{ name: string }>("POST", "/api/v1/vault", { path });
  }

  async downloadVault(id: string) {
    return this.jsonRequest<{ path: string }>("POST", "/api/v1/vault/download", { id });
  }

  async respondMeteredDecision(
    decision: MeteredDecision,
    remember = false,
  ): Promise<StreamUploadOutcome> {
    return this.jsonRequest("POST", "/api/v1/backup/metered-decision", {
      decision,
      remember,
    });
  }

  // --- Messaging (Non-streaming & Field-tagged SSE Streaming) ---

  async sendMessage(characterId: string, text: string): Promise<TurnOutcome> {
    return this.jsonRequest(
      "POST",
      `/api/v1/characters/${encodeURIComponent(characterId)}/messages`,
      { text },
    );
  }

  async stopTurn(characterId: string): Promise<{ character_id: string; stopped: boolean }> {
    return this.jsonRequest(
      "POST",
      `/api/v1/characters/${encodeURIComponent(characterId)}/stop`,
    );
  }

  /**
   * Streams typed `RuntimeStreamEvent` frames over SSE.
   * Each `delta` frame explicitly tags `field`: `"reasoning_summary" | "message" | "tool_arguments"`.
   */
  async *streamMessage(
    characterId: string,
    text: string,
    signal?: AbortSignal,
  ): AsyncGenerator<RuntimeStreamEvent, void, void> {
    const resp = await this.fetchImpl(
      `${this.baseUrl}/api/v1/characters/${encodeURIComponent(characterId)}/messages/stream`,
      {
        method: "POST",
        headers: this.buildHeaders({
          "Content-Type": "application/json",
          Accept: "text/event-stream",
        }),
        body: JSON.stringify({ text }),
        signal,
      },
    );

    if (!resp.ok) {
      const errText = await resp.text().catch(() => "");
      throw new Error(`Animus stream failed (${resp.status}): ${errText}`);
    }
    if (!resp.body) {
      throw new Error("Animus stream response has no body");
    }

    const reader = resp.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";

    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });

        let extracted = extractSseFrame(buffer);
        while (extracted) {
          buffer = extracted.rest;
          const parsed = parseSseFrame(extracted.frame);
          if (parsed) {
            yield parsed;
          }
          extracted = extractSseFrame(buffer);
        }
      }

      buffer += decoder.decode();
      if (buffer.trim().length > 0) {
        const parsed = parseSseFrame(buffer);
        if (parsed) {
          yield parsed;
        }
      }
    } finally {
      reader.releaseLock();
    }
  }

  /**
   * Subscribes to proactive server-pushed events (background task wakeups,
   * character proactive replies, and metered-network upload prompts).
   */
  async *streamServerEvents(
    signal?: AbortSignal,
  ): AsyncGenerator<ServerPushEvent, void, void> {
    const resp = await this.fetchImpl(`${this.baseUrl}/api/v1/events/stream`, {
      method: "GET",
      headers: this.buildHeaders({ Accept: "text/event-stream" }),
      signal,
    });

    if (!resp.ok) {
      const errText = await resp.text().catch(() => "");
      throw new Error(`Animus event stream failed (${resp.status}): ${errText}`);
    }
    if (!resp.body) {
      throw new Error("Animus event stream response has no body");
    }

    const reader = resp.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";

    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });

        let extracted = extractSseFrame(buffer);
        while (extracted) {
          buffer = extracted.rest;
          const parsed = parseSseJson<ServerPushEvent>(extracted.frame);
          if (parsed) {
            yield parsed;
          }
          extracted = extractSseFrame(buffer);
        }
      }

      buffer += decoder.decode();
      if (buffer.trim().length > 0) {
        const parsed = parseSseJson<ServerPushEvent>(buffer);
        if (parsed) {
          yield parsed;
        }
      }
    } finally {
      reader.releaseLock();
    }
  }

  // --- Distributed Capability Plugins (Global + Per-Node) ---

  async listPlugins(): Promise<PluginsOverviewResponse> {
    return this.jsonRequest("GET", "/api/v1/plugins");
  }

  async reloadPlugins(): Promise<PluginReloadResponse> {
    return this.jsonRequest("POST", "/api/v1/plugins/reload");
  }

  async probeQQ(input: { protocol: "onebot11" | "milky"; endpoint: string; token: string }): Promise<{
    uin: string;
    nickname: string;
    implementation?: string;
    version?: string;
    operations?: string[];
  }> {
    return this.jsonRequest("POST", "/api/v1/plugins/qq/probe", input);
  }

  async patchPlugin(pluginId: string, patch: PluginPatch): Promise<PluginMutationResponse> {
    return this.jsonRequest("PATCH", `/api/v1/plugins/${encodeURIComponent(pluginId)}`, patch);
  }

  /** Aggregated, sanitized view of the owner's devices for the plugin center. */
  async pluginCenter(): Promise<CenterReply> {
    return this.listPlugins();
  }

  /** Send one management request directly to a target device. */
  async managePlugin(device: string, request: CenterRequest): Promise<CenterReply> {
    const resp = await this.fetchImpl(
      `${this.baseUrl}/api/v1/plugins/center/${encodeURIComponent(device)}`,
      {
        method: "POST",
        headers: this.buildHeaders({ "Content-Type": "application/json" }),
        body: JSON.stringify(request),
      },
    );
    const text = await resp.text();
    if (!resp.ok) {
      throw new Error(
        `Animus API POST /api/v1/plugins/center/${device} failed (${resp.status}): ${text}`,
      );
    }
    return JSON.parse(text) as CenterReply;
  }

  /**
   * Submit an account-level change to the local plugin center, which reads and
   * writes every device that holds the account and returns one status per device.
   */
  async savePluginAccount(
    pluginId: string,
    account: PluginAccess["accounts"][number]["account"],
    expected: Record<string, number>,
  ): Promise<Record<string, PluginSaveStatus>> {
    return this.jsonRequest("POST", "/api/v1/plugins/center/account/save", {
      plugin_id: pluginId,
      account,
      expected,
    });
  }

  async importPlugin(sourceDir: string): Promise<PluginMutationResponse> {
    return this.jsonRequest("POST", "/api/v1/plugins/import", {
      source_dir: sourceDir,
    });
  }

  async deletePlugin(
    pluginId: string,
    revision?: number,
  ): Promise<{ plugin_id: string; removed_tools: string[]; cloud_sync_triggered: boolean }> {
    if (this.managementPeer) {
      return this.managePlugin(this.managementPeer, {
        method: "DELETE",
        path: `/api/v1/plugins/${encodeURIComponent(pluginId)}`,
        body: { expected_revision: revision },
      }) as Promise<{ plugin_id: string; removed_tools: string[]; cloud_sync_triggered: boolean }>;
    }
    const query = revision === undefined ? "" : `?expected_revision=${revision}`;
    return this.jsonRequest("DELETE", `/api/v1/plugins/${encodeURIComponent(pluginId)}${query}`);
  }

  private async jsonRequest<T>(method: string, path: string, body?: unknown): Promise<T> {
    if (this.managementPeer) {
      body = { method, path, body };
      path = `/api/v1/plugins/center/${encodeURIComponent(this.managementPeer)}`;
      method = "POST";
    }
    const resp = await this.fetchImpl(`${this.baseUrl}${path}`, {
      method,
      headers: this.buildHeaders(
        body !== undefined ? { "Content-Type": "application/json" } : undefined,
      ),
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });

    const text = await resp.text();
    if (!resp.ok) {
      throw new Error(`Animus API ${method} ${path} failed (${resp.status}): ${text}`);
    }
    return JSON.parse(text) as T;
  }
}

function extractSseFrame(buffer: string): { frame: string; rest: string } | null {
  const lfIdx = buffer.indexOf("\n\n");
  const crlfIdx = buffer.indexOf("\r\n\r\n");
  if (lfIdx === -1 && crlfIdx === -1) return null;
  if (crlfIdx !== -1 && (lfIdx === -1 || crlfIdx < lfIdx)) {
    return { frame: buffer.slice(0, crlfIdx), rest: buffer.slice(crlfIdx + 4) };
  }
  return { frame: buffer.slice(0, lfIdx), rest: buffer.slice(lfIdx + 2) };
}

function parseSseFrame(frame: string): RuntimeStreamEvent | null {
  return parseSseJson<RuntimeStreamEvent>(frame);
}

function parseSseJson<T>(frame: string): T | null {
  const dataLines: string[] = [];
  for (const rawLine of frame.split("\n")) {
    const line = rawLine.replace(/\r$/, "");
    if (line.startsWith("data:")) {
      dataLines.push(line.slice(5).trimStart());
    }
  }
  if (dataLines.length === 0) return null;
  const payload = dataLines.join("\n").trim();
  if (!payload || payload === "[DONE]") return null;
  try {
    return JSON.parse(payload) as T;
  } catch {
    return null;
  }
}
