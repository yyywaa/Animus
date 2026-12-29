import { useProactiveMessages, useVisibleReceipts, withProactiveMessages } from "./components/Notifications";
import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AnimusClient,
  type ActiveStreamResponse,
  type BackupSyncStatus,
  type CharacterConfig,
  type CharacterMemorySnapshot,
  type CharacterPatch,
  type ExecutionReceipt,
  type ExperienceSummary,
  type MeteredDecision,
  type NetworkIdentity,
  type NodeConfigPatch,
  type PeerRecord,
  type PeerScope,
  type PhoneChatSummary,
  type PluginPatch,
  type PluginsOverviewResponse,
  type PublicNodeConfig,
  type RootIdentityResponse,
  type RuntimeStreamEvent,
  type TrustedUserRecord,
} from "@animus/client";
import { TaskCenter } from "./components/TaskCenter";
import { createElectronApiFetch } from "./ipcFetch";
import { DevicePanel } from "./components/DevicePanel";
import { ActivitySpaceModal } from "./components/ActivitySpaceModal";
import { BackupModal } from "./components/BackupModal";
import { PluginManagerModal } from "./components/PluginManagerModal";
import { ExperienceSearch } from "./components/ExperienceSearch";
import { DreamViewModal } from "./components/DreamViewModal";
import { ChatPane, type ChatTurnItem } from "./components/ChatPane";
import { GroupChatPane } from "./components/GroupChatPane";
import { CreateGroupDialog } from "./components/GroupSettingsDrawer";
import { Models, ModelSettings } from "./components/Models";
import { Settings, type SettingsTab } from "./components/Settings";
import { Assignments } from "./components/TaskCenter";
import { LeftSidebar, Navigation } from "./components/LeftSidebar";
import { MemoryStudio } from "./components/MemoryStudio";
import { ModelUsage } from "./components/ModelUsage";
import { NodeHealth } from "./components/NodeHealth";
import { SkillStudio } from "./components/SkillStudio";
import { RightInspector } from "./components/RightInspector";
import { MESSAGES } from "./i18n";
import { dreamLiveBase, selectDreamExperiences } from "./dreamView";
import { applyActivePluginStyle, mergeUiPlugins } from "./plugins/registry";
import type {
  InspectorSectionsState,
  UiPluginContext,
  UiPluginDefinition,
} from "./plugins/types";
import {
  loadAppearance,
  saveAndApplyAppearance,
  type AppearanceSettings,
} from "./theme";
import {
  assembleTimelineItems,
  convertEventsToChatItems,
  resolveRevokeExperienceId,
  selectDirectTimelineExperiences,
  sliceTimelineWindow,
  type TimelineEvent,
  type TimelineExperienceSegment,
} from "./timeline";

const INITIAL_TIMELINE_EXPERIENCES = 3;
const LOAD_OLDER_EXPERIENCES_BATCH = 2;
const INITIAL_VISIBLE_ITEMS = 60;
const LOAD_MORE_ITEMS_BATCH = 60;

interface LiveToolEntry {
  callId: string;
  toolName: string;
  status: "running" | "done" | "error";
  receipt?: ExecutionReceipt;
  receipts?: ExecutionReceipt[];
}

interface LiveStepDraft {
  step: number;
  eventId?: string;
  text: string;
  reasoning: string;
  tools: LiveToolEntry[];
}

interface LiveTurnState {
  active: boolean;
  pendingUsers: Array<{ id: string; text: string; queued?: boolean }>;
  steps: LiveStepDraft[];
  error?: string;
}

function emptyLiveTurn(): LiveTurnState {
  return { active: false, pendingUsers: [], steps: [] };
}

function formatLiveToolLine(tool: LiveToolEntry): string {
  const base =
    tool.status === "running"
      ? `running ${tool.toolName}…`
      : tool.status === "error"
        ? `failed ${tool.toolName}`
        : `done ${tool.toolName}`;
  const receipts = tool.receipts?.length ? tool.receipts : tool.receipt ? [tool.receipt] : [];
  if (receipts.length === 0) return base;
  const lines = receipts.map((receipt) => {
    const account = receipt.account_label ? ` · ${receipt.account_label}` : "";
    const device = receipt.executed_device
      ? receipt.executed_device
      : `attempted ${receipt.attempted_device} (unconfirmed)`;
    return `${base}${account} · ${device}`;
  });
  return lines.join("\n");
}

function applyRuntimeEventToLiveTurn(
  prev: LiveTurnState | undefined,
  ev: RuntimeStreamEvent,
): LiveTurnState {
  const base = prev ?? emptyLiveTurn();

  if (ev.type === "turn_started") {
    return {
      ...base,
      active: true,
      error: undefined,
    };
  }

  if (ev.type === "input_queued") {
    const alreadyPending = base.pendingUsers.some((u) => u.text === ev.text);
    return {
      ...base,
      active: true,
      pendingUsers: alreadyPending
        ? base.pendingUsers.map((u) => (u.text === ev.text ? { ...u, queued: true } : u))
        : [...base.pendingUsers, { id: `queued-${Date.now()}-${Math.random()}`, text: ev.text, queued: true }],
    };
  }

  if (ev.type === "input_injected") {
    let removed = false;
    const nextPending = base.pendingUsers.filter((u) => {
      if (!removed && u.text === ev.text) {
        removed = true;
        return false;
      }
      return true;
    });
    return {
      ...base,
      active: true,
      pendingUsers: nextPending,
    };
  }

  if (ev.type === "delta") {
    const steps = [...base.steps];
    let idx = steps.findIndex((s) => s.step === ev.step);
    if (idx === -1) {
      steps.push({ step: ev.step, text: "", reasoning: "", tools: [] });
      idx = steps.length - 1;
    }
    const target = { ...steps[idx]! };
    if (ev.field === "message") {
      target.text += ev.delta;
    } else if (ev.field === "reasoning_summary") {
      target.reasoning += ev.delta;
    }
    steps[idx] = target;
    return { ...base, active: true, steps, error: undefined };
  }

  if (ev.type === "tool_started") {
    const steps = [...base.steps];
    let idx = steps.findIndex((s) => s.step === ev.step);
    if (idx === -1) {
      steps.push({ step: ev.step, text: "", reasoning: "", tools: [] });
      idx = steps.length - 1;
    }
    const target = { ...steps[idx]!, tools: [...steps[idx]!.tools] };
    const existingIdx = target.tools.findIndex((t) => t.callId === ev.call_id);
    if (existingIdx === -1) {
      target.tools.push({ callId: ev.call_id, toolName: ev.tool_name, status: "running" });
    } else {
      target.tools[existingIdx] = { callId: ev.call_id, toolName: ev.tool_name, status: "running" };
    }
    steps[idx] = target;
    return { ...base, active: true, steps, error: undefined };
  }

  if (ev.type === "tool_finished") {
    const steps = base.steps.map((s) => {
      if (s.step !== ev.step) return s;
      return {
        ...s,
        tools: s.tools.map((t) =>
          t.callId === ev.call_id
            ? {
                ...t,
                status: ev.is_error ? ("error" as const) : ("done" as const),
                receipt: ev.receipt,
                receipts: ev.receipts,
              }
            : t,
        ),
      };
    });
    return { ...base, active: true, steps };
  }

  if (ev.type === "step_committed") {
    const steps = base.steps.map((s) =>
      s.step === ev.step ? { ...s, eventId: ev.event_id } : s,
    );
    return { ...base, active: true, steps };
  }

  if (ev.type === "turn_completed" || ev.type === "turn_cancelled") {
    return {
      ...base,
      active: false,
    };
  }

  if (ev.type === "error") {
    return {
      ...base,
      active: false,
      error: ev.message,
    };
  }

  return base;
}

const nodeMessages = {
  zh: {
    fields: ["配置", "角色列表", "网络身份", "设备列表", "同步状态", "主人身份", "信任列表"],
    failed: "无法刷新 ", retry: "重试", offline: "无法连接节点，正在重试。",
    missing: "找不到 animus-node，请检查安装或手动启动节点。",
    launch: "节点启动失败，请检查程序的执行权限。",
    exited: "节点进程已退出，请检查节点启动日志。", timeout: "节点启动超时，正在重试连接。",
  },
  en: {
    fields: ["config", "characters", "network identity", "devices", "sync", "owner", "trusted users"],
    failed: "Couldn’t refresh ", retry: "Retry", offline: "Node unreachable. Reconnecting…",
    missing: "Can’t find animus-node. Check the installation or start the node manually.",
    launch: "Node launch failed. Check executable permissions.",
    exited: "Node exited. Check the startup logs.", timeout: "Node startup timed out. Reconnecting…",
  },
  ja: {
    fields: ["設定", "キャラクター", "ネットワーク ID", "デバイス", "同期", "所有者", "信頼済みユーザー"],
    failed: "更新できませんでした　", retry: "再試行", offline: "ノードに再接続しています。",
    missing: "animus-node が見つかりません。インストールを確認するか手動で起動してください。",
    launch: "起動に失敗しました。実行権限を確認してください。",
    exited: "ノードが終了しました。起動ログを確認してください。", timeout: "起動がタイムアウトしました。再接続しています。",
  },
};

export const App: React.FC = () => {
  const apiUrl = window.animusDesktop?.apiUrl || "http://127.0.0.1:8787";
  const client = useMemo(
    () => new AnimusClient({ baseUrl: apiUrl, fetchImpl: createElectronApiFetch(apiUrl) }),
    [apiUrl],
  );

  const [appearance, setAppearance] = useState<AppearanceSettings>(() => loadAppearance());
  const t = MESSAGES[appearance.locale];
  const [uiPlugins, setUiPlugins] = useState<UiPluginDefinition[]>(() => mergeUiPlugins([]));
  const [nodeOnline, setNodeOnline] = useState(false);
  const [nodeConfig, setNodeConfig] = useState<PublicNodeConfig | null>(null);
  const [identity, setIdentity] = useState<NetworkIdentity | null>(null);
  const [rootIdentity, setRootIdentity] = useState<RootIdentityResponse | null>(null);
  const rootUserIdRef = useRef<string | null>(null);
  rootUserIdRef.current = rootIdentity?.user_id ?? null;
  const [trustedUsers, setTrustedUsers] = useState<TrustedUserRecord[]>([]);
  const [peers, setPeers] = useState<PeerRecord[]>([]);
  const [syncStatus, setSyncStatus] = useState<BackupSyncStatus | null>(null);

  const [characters, setCharacters] = useState<CharacterConfig[]>([]);
  const [phoneChats, setPhoneChats] = useState<PhoneChatSummary[]>([]);
  const [selectedGroupId, setSelectedGroupId] = useState<string | null>(null);
  const [createGroupOpen, setCreateGroupOpen] = useState(false);
  const [selectedCharId, setSelectedCharId] = useState<string | null>(null);
  const selectedCharRef = useRef<string | null>(null);
  selectedCharRef.current = selectedCharId;
  const globalRefresh = useRef({ requested: 0, applied: 0 });
  const viewReqSeqRef = useRef(0);
  const selectedChar = useMemo(
    () => characters.find((c) => c.character_id === selectedCharId) ?? null,
    [characters, selectedCharId],
  );

  const characterKey = selectedChar?.character_uuid || selectedCharId;
  const characterKeyRef = useRef(characterKey);
  characterKeyRef.current = characterKey;

  const refreshPhoneChats = useCallback(async () => {
    try {
      setPhoneChats(await client.listPhoneChats());
    } catch {
      // Phone chats load lazily; node may still be starting.
    }
  }, [client]);

  useEffect(() => {
    if (nodeOnline) void refreshPhoneChats();
  }, [nodeOnline, refreshPhoneChats]);

  const [phoneApprovalsTick, setPhoneApprovalsTick] = useState(0);
  const [phoneApprovals, setPhoneApprovals] = useState<
    Awaited<ReturnType<AnimusClient["listPhoneApprovals"]>>
  >([]);

  useEffect(() => {
    if (!nodeOnline || !selectedCharId) {
      setPhoneApprovals([]);
      return;
    }
    let cancelled = false;
    void client
      .listPhoneApprovals(selectedCharId)
      .then((rows) => {
        if (!cancelled) setPhoneApprovals(rows);
      })
      .catch(() => {
        // Non-fatal: keep existing approval cards if transient error.
      });
    return () => {
      cancelled = true;
    };
  }, [client, nodeOnline, selectedCharId, phoneApprovalsTick]);

  useEffect(() => {
    if (!nodeOnline) return;
    const controller = new AbortController();
    let backoffMs = 1000;
    (async () => {
      while (!controller.signal.aborted) {
        try {
          for await (const event of client.streamPhoneEvents(controller.signal)) {
            backoffMs = 1000;
            void refreshPhoneChats();
            if (event.type === "approval_changed") {
              setPhoneApprovalsTick((n) => n + 1);
            }
          }
        } catch {
          if (controller.signal.aborted) break;
        }
        await new Promise((r) => setTimeout(r, backoffMs));
        backoffMs = Math.min(backoffMs * 2, 10_000);
        if (!controller.signal.aborted) {
          void refreshPhoneChats();
          setPhoneApprovalsTick((n) => n + 1);
        }
      }
    })();
    return () => controller.abort();
  }, [client, nodeOnline, refreshPhoneChats]);
  const [snapshot, setSnapshot] = useState<{
    key: string;
    memory: CharacterMemorySnapshot | null;
    experienceId: string | null;
    timelineExperiences: ExperienceSummary[];
    loadedCount: number;
    revokedIds: string[];
    items: ChatTurnItem[];
  } | null>(null);
  const experienceStreamsRef = useRef<Map<string, TimelineEvent[]>>(new Map());
  const loadedExpCountRef = useRef<Record<string, number>>({});
  const [visibleLimitByChar, setVisibleLimitByChar] = useState<Record<string, number>>({});
  const [loadingOlderExperiences, setLoadingOlderExperiences] = useState(false);
  const current = snapshot?.key === characterKey ? snapshot : null;
  const memory = current?.memory ?? null;
  const activeExpId = current?.experienceId ?? null;
  const committedItems = current?.items ?? [];
  const visibleLimit = (characterKey && visibleLimitByChar[characterKey]) || INITIAL_VISIBLE_ITEMS;
  const { items: visibleCommittedItems, hasHidden: hasHiddenCommittedItems } = useMemo(
    () => sliceTimelineWindow(committedItems, visibleLimit),
    [committedItems, visibleLimit],
  );
  const hasOlderExperiences = Boolean(
    hasHiddenCommittedItems ||
      (current && current.timelineExperiences.length > current.loadedCount),
  );
  const [viewFailure, setViewFailure] = useState<{ key: string; message: string } | null>(null);
  const [liveTurns, setLiveTurns] = useState<Record<string, LiveTurnState>>({});
  const liveTurnsRef = useRef<Record<string, LiveTurnState>>({});
  liveTurnsRef.current = liveTurns;
  const [dreamingByChar, setDreamingByChar] = useState<Record<string, boolean>>({});
  const dreamingRef = useRef<Record<string, boolean>>({});
  dreamingRef.current = dreamingByChar;
  const [latestDreamIdByChar, setLatestDreamIdByChar] = useState<Record<string, string | null>>({});
  const latestDreamIdRef = useRef<Record<string, string | null>>({});
  latestDreamIdRef.current = latestDreamIdByChar;
  const updateLatestDream = useCallback((cid: string, dreamId: string | null, key?: string) => {
    const next = {
      ...latestDreamIdRef.current,
      [cid]: dreamId,
      ...(key ? { [key]: dreamId } : {}),
    };
    latestDreamIdRef.current = next;
    setLatestDreamIdByChar(next);
  }, []);
  const [dreamLiveByChar, setDreamLiveByChar] = useState<Record<string, LiveTurnState>>({});
  const [dreamModalOpen, setDreamModalOpen] = useState(false);
  const [dreamFeedback, setDreamFeedback] = useState<{
    charId: string;
    tone: "info" | "ok" | "error";
    text: string;
  } | null>(null);
  const localPrimaryStreamRef = useRef<Record<string, number>>({});
  const [errorBanner, setErrorBanner] = useState<string | null>(null);
  const [drafts, setDrafts] = useState<Record<string, { text: string; files: string[] }>>({});
  const composer = characterKey ? drafts[characterKey] : undefined;
  const draft = composer?.text ?? "";
  const attachedFiles = composer?.files ?? [];
  const setDraft = (text: string) => {
    if (!characterKey) return;
    setDrafts(prev => ({ ...prev, [characterKey]: { text, files: prev[characterKey]?.files ?? [] } }));
  };
  // Capture the original recipient even if a native file picker finishes after a switch.
  const setAttachedFiles = useCallback((update: (files: string[]) => string[]) => {
    if (!characterKey) return;
    setDrafts(prev => {
      const old = prev[characterKey];
      return { ...prev, [characterKey]: { text: old?.text ?? "", files: update(old?.files ?? []) } };
    });
  }, [characterKey]);
  const abortRef = useRef<AbortController | null>(null);

  const selectedLiveTurn = selectedCharId ? liveTurns[selectedCharId] : undefined;
  const isStreaming = Boolean(selectedLiveTurn?.active);

  const streamItems = useMemo<ChatTurnItem[]>(() => {
    if (!selectedLiveTurn) return visibleCommittedItems;

    const committedEventIds = new Set<string>();
    for (const item of committedItems) {
      for (const eid of item.eventIds) committedEventIds.add(eid);
    }

    const merged: ChatTurnItem[] = [...visibleCommittedItems];

    // Append uncommitted in-progress assistant steps first, then any still-queued user inputs.
    const uncommittedSteps = selectedLiveTurn.steps.filter(
      (s) => !(s.eventId && committedEventIds.has(s.eventId)),
    );
    for (const s of uncommittedSteps) {
      const toolLog = s.tools.map(formatLiveToolLine);
      merged.push({
        id: `live-step-${s.step}`,
        eventIds: s.eventId ? [s.eventId] : [],
        role: "assistant",
        text: s.text,
        reasoning: s.reasoning || undefined,
        toolLog: toolLog.length > 0 ? toolLog : undefined,
        streaming: selectedLiveTurn.active && !s.eventId,
      });
    }

    // If a turn is active but no delta/tool has arrived yet for the current step, show a live placeholder.
    const hasActiveUncommittedStep = uncommittedSteps.some((s) => !s.eventId);
    if (selectedLiveTurn.active && !hasActiveUncommittedStep) {
      merged.push({
        id: "live-step-waiting",
        eventIds: [],
        role: "assistant",
        text: "",
        streaming: true,
      });
    }

    // Append optimistic / queued user messages that have not yet appeared at the tail of committedItems.
    const recentCommittedUserTexts = new Set(
      committedItems
        .slice(-6)
        .filter((i) => i.role === "user")
        .map((i) => i.text),
    );
    for (const u of selectedLiveTurn.pendingUsers) {
      if (!u.queued && recentCommittedUserTexts.has(u.text)) {
        continue;
      }
      merged.push({
        id: u.id,
        eventIds: [],
        role: "user",
        text: u.text,
        streaming: Boolean(u.queued),
      });
    }

    if (selectedLiveTurn.error) {
      merged.push({
        id: "live-error",
        eventIds: [],
        role: "assistant",
        text: `[Error] ${selectedLiveTurn.error}`,
        streaming: false,
      });
    }

    return merged;
  }, [committedItems, visibleCommittedItems, selectedLiveTurn]);

  const { rows, unreadBadge, read } = useProactiveMessages(client, nodeOnline, appearance.locale);
  const chatItems = useMemo(() => {
    const base = withProactiveMessages(streamItems, rows, selectedChar);
    if (phoneApprovals.length === 0) return base;
    const seen = new Set(
      base
        .map((item) => item.phoneApproval?.requestId)
        .filter((id): id is string => Boolean(id)),
    );
    const cards: ChatTurnItem[] = phoneApprovals
      .filter((ap) => !seen.has(ap.request_id))
      .map((ap) => ({
        id: `approval:${ap.request_id}`,
        eventIds: [],
        time: ap.created_at,
        role: "system",
        text: "",
        kind: "phone_approval",
        phoneApproval: {
          requestId: ap.request_id,
          action: ap.action,
          channelId: ap.channel_id ?? null,
          groupName: ap.group_name,
          targetMembers: ap.target_members,
          reason: ap.reason ?? null,
          status: ap.status,
          resolvedChannelId: ap.resolved_channel_id ?? null,
        },
      }));
    if (cards.length === 0) return base;
    return [...base, ...cards].sort((a, b) => (a.time ?? 0) - (b.time ?? 0));
  }, [streamItems, rows, selectedChar, phoneApprovals]);
  useVisibleReceipts(chatItems, read);

  function selectCharacter(id: string) {
    setSelectedGroupId(null);
    if (id === selectedCharId) {
      document.querySelector("main [data-unread]")?.scrollIntoView({ block: "center" });
    } else {
      setSelectedCharId(id);
    }
  }

  function selectGroup(id: string | null) {
    setSelectedGroupId(id);
    if (id) {
      setSelectedCharId(null);
      void refreshPhoneChats();
    } else if (!selectedCharId && characters[0]) {
      setSelectedCharId(characters[0].character_id);
    }
  }

  const [sections, setSections] = useState<InspectorSectionsState>({
    rightOpen: true,
    instructionsOpen: false,
  });
  const handleChangeSections = useCallback((patch: Partial<InspectorSectionsState>) => {
    setSections((prev) => ({ ...prev, ...patch }));
  }, []);
  const [characterModelsOpen, setCharacterModelsOpen] = useState(false);
  const openCharacterModels = () => setCharacterModelsOpen(true);
  const [settingsTab, setSettingsTab] = useState<SettingsTab | null>(null);
  const [pluginsOverview, setPluginsOverview] = useState<PluginsOverviewResponse | null>(null);
  const [pluginsLoading, setPluginsLoading] = useState(false);
  const [pluginsError, setPluginsError] = useState<string | null>(null);

  const refreshPlugins = useCallback(async () => {
    setPluginsLoading(true);
    setPluginsError(null);
    try {
      const data = await client.listPlugins();
      setPluginsOverview(data);
    } catch (err) {
      setPluginsError(err instanceof Error ? err.message : String(err));
    } finally {
      setPluginsLoading(false);
    }
  }, [client]);

  useEffect(() => {
    if (settingsTab === "plugins") void refreshPlugins();
  }, [settingsTab, refreshPlugins]);

  const activePlugin = useMemo(
    () => uiPlugins.find((p) => p.id === appearance.activePluginId) ?? null,
    [uiPlugins, appearance.activePluginId],
  );

  const pluginCtx = useMemo<UiPluginContext>(
    () => ({
      locale: appearance.locale,
      theme: appearance.theme,
      accent: appearance.accent,
      characterName: selectedChar?.display_name ?? "",
      characterModel: selectedChar?.model ?? "",
      nodeOnline,
      peerCount: peers.length,
    }),
    [appearance, selectedChar, nodeOnline, peers.length],
  );

  // Load user-imported UI plugins from Electron userData on startup
  useEffect(() => {
    void (async () => {
      try {
        const packs = await window.animusDesktop?.listUserUiPlugins?.();
        if (packs) setUiPlugins(mergeUiPlugins(packs));
      } catch {
        // running in plain browser without Electron preload
      }
    })();
  }, []);

  // Apply theme, accent, and active UI plugin stylesheet
  useEffect(() => {
    saveAndApplyAppearance(appearance);
  }, [appearance]);

  useEffect(() => {
    applyActivePluginStyle(activePlugin);
  }, [activePlugin]);

  const [nodeWarning, setNodeWarning] = useState<string | null>(null);
  const statusText = nodeMessages[appearance.locale];
  const refreshGlobal = useCallback(async () => {
    const seq = ++globalRefresh.current.requested;
    const results = await Promise.allSettled([
      client.getConfig(), client.listCharacters(), client.getNetworkIdentity(),
      client.listPeers(), client.getSyncStatus(), client.getRootIdentity(), client.listUsers(),
    ]);
    const [cfg, chars, id, peerList, sync, rootId, usersList] = results;
    // One successful response proves reachability. Probe health only if all reads failed.
    const online = results.some(r => r.status === "fulfilled") ||
      await client.health().then(() => true, () => false);
    const issue = online ? null : await window.animusDesktop?.startupIssue?.().catch(() => null);
    if (seq < globalRefresh.current.applied) return;
    globalRefresh.current.applied = seq;
    setNodeOnline(online);
    const failed = results.flatMap((r, i) => r.status === "rejected" ? [statusText.fields[i]] : []);
    setNodeWarning(!online ? statusText[issue ?? "offline"] :
      failed.length ? statusText.failed + failed.join(" · ") : null);
    if (cfg.status === "fulfilled") setNodeConfig(cfg.value);
    if (chars.status === "fulfilled") {
      setCharacters(chars.value);
      setSelectedCharId(prev => prev && chars.value.some(c => c.character_id === prev)
        ? prev : chars.value[0]?.character_id ?? null);
    }
    setIdentity(id.status === "fulfilled" ? id.value : null);
    setRootIdentity(rootId.status === "fulfilled" ? rootId.value : null);
    setTrustedUsers(usersList.status === "fulfilled" ? usersList.value : []);
    setPeers(peerList.status === "fulfilled" ? peerList.value : []);
    setSyncStatus(sync.status === "fulfilled" ? sync.value : null);
  }, [client, statusText]);

  const refreshCharacterView = useCallback(
    async (cid: string) => {
      const key = characterKeyRef.current;
      if (!key || selectedCharRef.current !== cid) return;
      const seq = ++viewReqSeqRef.current;
      try {
        const [memResult, streamResult, expsResult, jobsResult, dreamsResult] =
          await Promise.allSettled([
            client.getMemory(cid),
            client.getActiveStream(cid),
            client.listExperiences(cid),
            client.listJobs(cid),
            client.listExperiences(cid, { category: "dream" }),
          ]);
        if (viewReqSeqRef.current !== seq || characterKeyRef.current !== key) {
          return;
        }
        if (dreamsResult.status === "fulfilled") {
          const latestDream = selectDreamExperiences(dreamsResult.value)[0] ?? null;
          updateLatestDream(cid, latestDream?.experience_id ?? null, key);
        }
        const failures = [memResult, streamResult].flatMap((r) =>
          r.status === "rejected" ? [String(r.reason)] : [],
        );
        setViewFailure(failures.length ? { key, message: failures.join(" · ") } : null);
        if (streamResult.status === "rejected") return;
        const stream = streamResult.value;
        const mem = memResult.status === "fulfilled" ? memResult.value : null;
        const revokedSet = new Set(stream.revoked_event_ids);

        if (stream.experience_id) {
          experienceStreamsRef.current.set(`${key}:${stream.experience_id}`, stream.events);
        }

        const jobExpIds = new Set<string>(
          jobsResult.status === "fulfilled"
            ? jobsResult.value.jobs
                .map((j) => j.job.experience_id)
                .filter((eid): eid is string => Boolean(eid))
            : [],
        );
        const rawExps = (expsResult.status === "fulfilled" ? expsResult.value : []).filter(
          (exp) => exp.category !== "dream",
        );
        const orderedExps = selectDirectTimelineExperiences(
          rawExps,
          jobExpIds,
          rootUserIdRef.current,
          stream.experience_id,
        );
        if (
          stream.experience_id &&
          !orderedExps.some((e) => e.experience_id === stream.experience_id)
        ) {
          const fallbackTs = stream.events[0]?.occurred_at ?? Date.now();
          orderedExps.push({
            experience_id: stream.experience_id,
            title: null,
            status: "active",
            source_device_id: "",
            created_at: fallbackTs,
            last_active_at: stream.events[stream.events.length - 1]?.occurred_at ?? fallbackTs,
            latest_checkpoint_id: null,
          });
        }

        const targetCount = Math.max(
          INITIAL_TIMELINE_EXPERIENCES,
          loadedExpCountRef.current[key] ?? 0,
        );
        const windowExps = orderedExps.slice(Math.max(0, orderedExps.length - targetCount));
        const missingOlder = windowExps.filter(
          (exp) =>
            exp.experience_id !== stream.experience_id &&
            !experienceStreamsRef.current.has(`${key}:${exp.experience_id}`),
        );
        if (missingOlder.length > 0) {
          const fetched = await Promise.allSettled(
            missingOlder.map(async (exp) => ({
              expId: exp.experience_id,
              res: await client.getExperienceStream(cid, exp.experience_id),
            })),
          );
          if (viewReqSeqRef.current !== seq || characterKeyRef.current !== key) {
            return;
          }
          for (const item of fetched) {
            if (item.status === "fulfilled") {
              experienceStreamsRef.current.set(
                `${key}:${item.value.expId}`,
                item.value.res.events as TimelineEvent[],
              );
            }
          }
        }

        let nextCommitted: ChatTurnItem[];
        if (windowExps.length > 0) {
          const segments: TimelineExperienceSegment[] = windowExps.map((exp) => ({
            experience: exp,
            events:
              exp.experience_id === stream.experience_id
                ? stream.events
                : (experienceStreamsRef.current.get(`${key}:${exp.experience_id}`) ?? []),
          }));
          nextCommitted = assembleTimelineItems(segments, revokedSet);
        } else {
          nextCommitted = convertEventsToChatItems(
            stream.events,
            revokedSet,
            stream.experience_id,
          );
        }

        loadedExpCountRef.current[key] = windowExps.length;
        const committedIds = new Set<string>();
        for (const item of nextCommitted) {
          for (const eid of item.eventIds) committedIds.add(eid);
        }
        setSnapshot({
          key,
          memory: mem,
          experienceId: stream.experience_id,
          timelineExperiences: orderedExps,
          loadedCount: windowExps.length,
          revokedIds: stream.revoked_event_ids,
          items: nextCommitted,
        });
        setLiveTurns((prev) => {
          const cur = prev[cid];
          const backendBusy = Boolean(stream.active_turn);
          if (!cur) {
            if (!backendBusy) return prev;
            return { ...prev, [cid]: { ...emptyLiveTurn(), active: true } };
          }
          // A reconnect snapshot supersedes missed completion/cancellation events.
          // A direct request can still be in flight before the backend starts its turn.
          if (!backendBusy && !localPrimaryStreamRef.current[cid]) {
            const next = { ...prev };
            delete next[cid];
            return next;
          }
          const remainingSteps = cur.steps.filter(
            (s) => !(s.eventId && committedIds.has(s.eventId)),
          );
          const recentCommittedUserTexts = new Set(
            nextCommitted
              .slice(-8)
              .filter((i) => i.role === "user")
              .map((i) => i.text),
          );
          const remainingUsers = cur.pendingUsers.filter(
            (u) => u.queued || !recentCommittedUserTexts.has(u.text),
          );
          return {
            ...prev,
            [cid]: {
              ...cur,
              active: true,
              steps: remainingSteps,
              pendingUsers: remainingUsers,
            },
          };
        });
      } catch (err) {
        if (viewReqSeqRef.current === seq && selectedCharRef.current === cid) {
          setViewFailure({ key, message: String(err) });
        }
      }
    },
    [client, updateLatestDream],
  );

  useEffect(() => {
    void refreshGlobal();
  }, [refreshGlobal]);

  // Retry connecting to local node while offline (local loopback only)
  useEffect(() => {
    if (nodeOnline) return;
    const timer = window.setInterval(() => {
      void refreshGlobal();
    }, 2000);
    return () => window.clearInterval(timer);
  }, [nodeOnline, refreshGlobal]);

  useEffect(() => {
    if (selectedCharId) {
      void refreshCharacterView(selectedCharId);
    } else {
      setSnapshot(null);
    }
  }, [selectedCharId, characterKey, refreshCharacterView]);

  const handleRuntimeEvent = useCallback(
    (cid: string, ev: RuntimeStreamEvent) => {
      if (ev.type === "turn_started" && cid === selectedCharRef.current) {
        ++viewReqSeqRef.current;
      }
      if (ev.type === "error" && cid === selectedCharRef.current) {
        setErrorBanner(ev.message);
      }
      setLiveTurns((prev) => ({
        ...prev,
        [cid]: applyRuntimeEventToLiveTurn(prev[cid], ev),
      }));
      if (
        cid === selectedCharRef.current &&
        (ev.type === "turn_started" ||
          ev.type === "step_committed" ||
          ev.type === "input_injected" ||
          ev.type === "turn_completed" ||
          ev.type === "turn_cancelled")
      ) {
        void refreshCharacterView(cid);
      }
    },
    [refreshCharacterView],
  );

  // Subscribe to global proactive server SSE events with automatic reconnect
  useEffect(() => {
    const controller = new AbortController();
    void (async () => {
      while (!controller.signal.aborted) {
        try {
          for await (const ev of client.streamServerEvents(controller.signal)) {
            if (ev.type === "metered_prompt_pending") {
              void refreshGlobal();
            } else if (ev.type === "state_changed") {
              void refreshGlobal();
              const activeId = selectedCharRef.current;
              if (activeId && (!ev.character_id || ev.character_id === activeId)) {
                void refreshCharacterView(activeId);
              }
            } else if (ev.type === "dreaming_state_changed") {
              setDreamingByChar((prev) => ({ ...prev, [ev.character_id]: ev.running }));
              if (ev.dream_experience_id) {
                updateLatestDream(ev.character_id, ev.dream_experience_id);
              }
              if (!ev.running) {
                const activeId = selectedCharRef.current;
                if (activeId && activeId === ev.character_id) {
                  void refreshCharacterView(activeId);
                }
              }
            } else if (ev.type === "dream_stream") {
              setDreamLiveByChar((prev) => ({
                ...prev,
                [ev.character_id]: applyRuntimeEventToLiveTurn(
                  dreamLiveBase(prev[ev.character_id], ev.event),
                  ev.event,
                ),
              }));
            } else if (ev.type === "character_stream") {
              // Skip duplicate delivery when this tab already holds the direct primary SSE stream.
              if (localPrimaryStreamRef.current[ev.character_id]) {
                continue;
              }
              handleRuntimeEvent(ev.character_id, ev.event);
            }
          }
        } catch {
          // disconnected or aborted
        }
        if (controller.signal.aborted) break;
        await new Promise((r) => setTimeout(r, 2000));
      }
    })();
    return () => controller.abort();
  }, [client, refreshGlobal, refreshCharacterView, handleRuntimeEvent, updateLatestDream]);

  async function runWithErrorSurface(fn: () => Promise<void>) {
    setErrorBanner(null);
    try {
      await fn();
    } catch (err) {
      setErrorBanner(err instanceof Error ? err.message : String(err));
      throw err;
    }
  }

  async function handleCreateCharacter(id: string, displayName: string) {
    await runWithErrorSurface(async () => {
      const model = nodeConfig?.llm.default_model || "gpt-5";
      const created = await client.upsertCharacter({
        character_id: id,
        display_name: displayName,
        base_instructions: "Be direct, logical, and concise.",
        connection_id: "global",
        model,
      });
      await refreshGlobal();
      setSelectedCharId(created.character_id);
    });
  }

  async function handleDeleteCharacter(id: string) {
    const target = characters.find((c) => c.character_id === id);
    const label = target ? `${target.display_name} (${id})` : id;
    if (!window.confirm(`Remove character ${label}?`)) {
      return;
    }
    await runWithErrorSurface(async () => {
      await client.deleteCharacter(id);
      const key = characters.find(c => c.character_id === id)?.character_uuid || id;
      setDrafts(prev => { const next = { ...prev }; delete next[key]; return next; });
      setLiveTurns(prev => { const next = { ...prev }; delete next[id]; return next; });
      const remaining = characters.filter((c) => c.character_id !== id);
      setCharacters(remaining);
      if (selectedCharId === id) {
        setSelectedCharId(remaining[0]?.character_id ?? null);
        setSnapshot(null);
      }
      await refreshGlobal();
    });
  }

  const handleAddAttachedFiles = useCallback((paths: string[]) => {
    const cleaned = paths.map((p) => p.trim()).filter(Boolean);
    if (cleaned.length === 0) return;
    setAttachedFiles((prev) => {
      const next = [...prev];
      for (const p of cleaned) {
        if (!next.includes(p)) next.push(p);
      }
      return next;
    });
  }, [setAttachedFiles]);

  const handleRemoveAttachedFile = useCallback((filePath: string) => {
    setAttachedFiles((prev) => prev.filter((p) => p !== filePath));
  }, [setAttachedFiles]);

  const handlePickFiles = useCallback(async () => {
    await runWithErrorSurface(async () => {
      if (!window.animusDesktop?.pickFiles) {
        throw new Error("File picker is only available inside the Electron desktop app.");
      }
      const picked = await window.animusDesktop.pickFiles();
      handleAddAttachedFiles(picked);
    });
  }, [handleAddAttachedFiles]);

  async function handleSend(rawText: string) {
    const targetCharId = selectedCharId;
    if (!targetCharId) return;
    const trimmed = rawText.trim();
    const filesToSend = attachedFiles;
    if (!trimmed && filesToSend.length === 0) return;

    const attachmentBlock =
      filesToSend.length > 0
        ? `[Attached files]\n${filesToSend.map((p) => `- ${p}`).join("\n")}`
        : "";
    const text = trimmed && attachmentBlock ? `${trimmed}\n\n${attachmentBlock}` : trimmed || attachmentBlock;

    setAttachedFiles(() => []);
    setErrorBanner(null);

    const alreadyActive = Boolean(liveTurnsRef.current[targetCharId]?.active);
    const tempUserId = `tmp-u-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;

    setLiveTurns((prev) => {
      const cur = prev[targetCharId] ?? emptyLiveTurn();
      return {
        ...prev,
        [targetCharId]: {
          ...cur,
          active: true,
          error: undefined,
          pendingUsers: [
            ...cur.pendingUsers,
            { id: tempUserId, text, queued: alreadyActive },
          ],
        },
      };
    });

    const controller = new AbortController();
    const streamToken = Date.now() + Math.random();
    const ownsPrimaryStream = !alreadyActive && !localPrimaryStreamRef.current[targetCharId];
    if (ownsPrimaryStream) {
      localPrimaryStreamRef.current[targetCharId] = streamToken;
      abortRef.current = controller;
    }

    let wasQueued = false;
    let streamError: string | null = null;

    try {
      for await (const ev of client.streamMessage(targetCharId, text, controller.signal)) {
        if (ev.type === "input_queued") {
          wasQueued = true;
          handleRuntimeEvent(targetCharId, ev);
          break;
        }
        if (ev.type === "error") {
          streamError = ev.message;
        }
        handleRuntimeEvent(targetCharId, ev);
      }
    } catch (err) {
      if ((err as Error).name !== "AbortError") {
        const msg = err instanceof Error ? err.message : String(err);
        streamError = msg;
        if (selectedCharRef.current === targetCharId) setErrorBanner(msg);
        setLiveTurns((prev) => {
          const cur = prev[targetCharId] ?? emptyLiveTurn();
          return {
            ...prev,
            [targetCharId]: {
              ...cur,
              active: wasQueued ? cur.active : false,
              pendingUsers: cur.pendingUsers.filter((u) => u.id !== tempUserId),
              error: msg,
            },
          };
        });
      }
    } finally {
      if (ownsPrimaryStream && localPrimaryStreamRef.current[targetCharId] === streamToken) {
        delete localPrimaryStreamRef.current[targetCharId];
      }
      if (abortRef.current === controller) {
        abortRef.current = null;
      }
      if (!wasQueued) {
        setLiveTurns((prev) => {
          const cur = prev[targetCharId];
          if (!cur) return prev;
          return {
            ...prev,
            [targetCharId]: {
              ...cur,
              active: false,
              pendingUsers: cur.pendingUsers.filter((u) => u.id !== tempUserId),
            },
          };
        });
        if (!streamError && selectedCharRef.current === targetCharId) {
          await refreshCharacterView(targetCharId);
        }
        void refreshGlobal();
      }
    }
  }

  function handleStop() {
    if (selectedCharId) {
      void client.stopTurn(selectedCharId).catch(() => {});
    }
  }

  async function handleRevoke(eventIds: string[]) {
    if (!selectedCharId || eventIds.length === 0) return;
    const targetExpId = resolveRevokeExperienceId(committedItems, eventIds, activeExpId);
    if (!targetExpId) return;
    await runWithErrorSurface(async () => {
      await client.revokeEvents(selectedCharId, targetExpId, eventIds, "user_revoked");
      await refreshCharacterView(selectedCharId);
    });
  }

  async function handleLoadOlderExperiences() {
    if (!selectedCharId || !characterKey || !current || loadingOlderExperiences) return;
    const cid = selectedCharId;
    const key = characterKey;
    const curLimit = visibleLimitByChar[key] || INITIAL_VISIBLE_ITEMS;
    const nextLimit = curLimit + LOAD_MORE_ITEMS_BATCH;
    const hasMoreUnfetchedExps = current.loadedCount < current.timelineExperiences.length;

    // Always expand the DOM window first; if we're already reaching the start of fetched items
    // and older experiences exist on the node, fetch the next batch in the same step.
    setVisibleLimitByChar((prev) => ({ ...prev, [key]: nextLimit }));
    if (!hasMoreUnfetchedExps || nextLimit < committedItems.length) {
      return;
    }

    const nextCount = Math.min(
      current.timelineExperiences.length,
      current.loadedCount + LOAD_OLDER_EXPERIENCES_BATCH,
    );
    const windowExps = current.timelineExperiences.slice(
      Math.max(0, current.timelineExperiences.length - nextCount),
    );
    const missing = windowExps.filter(
      (exp) => !experienceStreamsRef.current.has(`${key}:${exp.experience_id}`),
    );
    setLoadingOlderExperiences(true);
    try {
      if (missing.length > 0) {
        const fetched = await Promise.allSettled(
          missing.map(async (exp) => ({
            expId: exp.experience_id,
            res: await client.getExperienceStream(cid, exp.experience_id),
          })),
        );
        for (const item of fetched) {
          if (item.status === "fulfilled") {
            experienceStreamsRef.current.set(
              `${key}:${item.value.expId}`,
              item.value.res.events as TimelineEvent[],
            );
          }
        }
      }
      if (characterKeyRef.current !== key) return;
      loadedExpCountRef.current[key] = windowExps.length;
      setSnapshot((prev) => {
        if (!prev || prev.key !== key) return prev;
        const latestWindow = prev.timelineExperiences.slice(
          Math.max(0, prev.timelineExperiences.length - nextCount),
        );
        const segments: TimelineExperienceSegment[] = latestWindow.map((exp) => ({
          experience: exp,
          events: experienceStreamsRef.current.get(`${key}:${exp.experience_id}`) ?? [],
        }));
        const nextItems = assembleTimelineItems(segments, new Set(prev.revokedIds));
        return {
          ...prev,
          loadedCount: latestWindow.length,
          items: nextItems,
        };
      });
    } finally {
      setLoadingOlderExperiences(false);
    }
  }

  const warning = [nodeWarning, viewFailure?.key === characterKey && viewFailure.message]
    .filter(Boolean).join(" · ");
  const ActiveShell = activePlugin?.ShellComponent;

  const shellProps = {
    t,
    appearance,
    onChangeAppearance: setAppearance,
    sections,
    usagePanel: <ModelUsage client={client} locale={appearance.locale} refresh={refreshGlobal} />,
    onChangeSections: handleChangeSections,
    nodeOnline,
    nodeConfig,
    identity,
    peers,
    syncStatus,
    client,
    phoneChats,
    selectedGroupId,
    onSelectGroup: selectGroup,
    onOpenCreateGroup: () => setCreateGroupOpen(true),
    characters,
    selectedChar,
    memory,
    chatItems,
    isStreaming,
    errorBanner,
    onDismissError: () => setErrorBanner(null),
    unreadBadge,
    onSelectCharacter: selectCharacter,
    onCreateCharacter: handleCreateCharacter,
    onDeleteCharacter: handleDeleteCharacter,
    onSend: (text: string) => void handleSend(text),
    onStop: handleStop,
    search: (
      <ExperienceSearch
        client={client}
        characters={characters}
        locale={appearance.locale}
        selected={selectedCharId}
      />
    ),
    onRevoke: (ids: string[]) => void handleRevoke(ids),
    hasOlderExperiences,
    loadingOlderExperiences,
    onLoadOlderExperiences: () => void handleLoadOlderExperiences(),
    draft,
    setDraft,
    attachedFiles,
    onPickFiles: handlePickFiles,
    onAddAttachedFiles: handleAddAttachedFiles,
    onRemoveAttachedFile: handleRemoveAttachedFile,
    onSaveCharacter: async (patch: CharacterPatch) => {
      if (!selectedCharId) return;
      await runWithErrorSurface(async () => {
        await client.patchCharacter(selectedCharId, patch);
        await refreshGlobal();
      });
    },
    onSaveConfig: async (patch: NodeConfigPatch) => {
      await runWithErrorSurface(async () => {
        await client.patchConfig(patch);
        await refreshGlobal();
      });
    },
    memoryStudio: selectedCharId ? (
      <MemoryStudio
        key={selectedCharId}
        id={selectedCharId}
        name={selectedChar?.display_name ?? selectedCharId}
        client={client}
        locale={appearance.locale}
      />
    ) : null,
    skillStudio: selectedCharId ? (
      <SkillStudio
        key={selectedCharId}
        client={client}
        characterId={selectedCharId}
        locale={appearance.locale}
      />
    ) : null,
    onTriggerCompact: async () => {
      if (!selectedCharId) return;
      await runWithErrorSurface(async () => {
        await client.triggerCompact(selectedCharId);
        await refreshCharacterView(selectedCharId);
      });
    },
    dreaming: Boolean(
      (selectedCharId && dreamingByChar[selectedCharId]) ||
        (characterKey && dreamingByChar[characterKey]),
    ),
    dreamFeedback:
      dreamFeedback &&
      (dreamFeedback.charId === selectedCharId || dreamFeedback.charId === characterKey)
        ? { tone: dreamFeedback.tone, text: dreamFeedback.text }
        : null,
    onTriggerDream: async () => {
      if (!selectedCharId) return;
      const charId = selectedCharId;
      const charKey = characterKey || charId;
      const loc = appearance.locale;
      if (dreamingRef.current[charId] || dreamingRef.current[charKey]) {
        setDreamFeedback({
          charId,
          tone: "info",
          text:
            loc === "zh"
              ? "正在整理记忆中，请稍候…"
              : loc === "ja"
                ? "記憶を整理中です。しばらくお待ちください…"
                : "Dreaming is already in progress…",
        });
        return;
      }
      dreamingRef.current = { ...dreamingRef.current, [charId]: true, [charKey]: true };
      setDreamingByChar((prev) => ({ ...prev, [charId]: true, [charKey]: true }));
      setDreamFeedback({
        charId,
        tone: "info",
        text:
          loc === "zh"
            ? "正在整理记忆中…"
            : loc === "ja"
              ? "記憶を整理しています…"
              : "Dreaming in progress…",
      });
      try {
        const res = await client.triggerDream(charId);
        await refreshCharacterView(charId);
        const updatedLayers = res.updated_layers?.length ?? 0;
        const exps = res.experiences_processed ?? 0;
        const text =
          res.status === "skipped" || res.outcome === "SkippedNoNewEvents"
            ? loc === "zh"
              ? "没有新的对话内容需要整理。"
              : loc === "ja"
                ? "整理する新しい会話はありません。"
                : "No new events to consolidate."
            : loc === "zh"
              ? `记忆整理完成（处理 ${exps} 段经历，更新 ${updatedLayers} 页记忆）。`
              : loc === "ja"
                ? `記憶の整理が完了しました（${exps} 件の経験、${updatedLayers} ページ更新）。`
                : `Dreaming complete (${exps} experiences, ${updatedLayers} memory pages updated).`;
        setDreamFeedback({ charId, tone: "ok", text });
      } catch (err) {
        const raw = err instanceof Error ? err.message : String(err);
        const busy = raw.includes("(409)");
        const text = busy
          ? loc === "zh"
            ? "正在整理记忆中，请勿重复点击。"
            : loc === "ja"
              ? "記憶の整理が実行中です。"
              : "Dreaming is already running."
          : raw;
        setDreamFeedback({ charId, tone: busy ? "info" : "error", text });
        if (!busy) setErrorBanner(raw);
      } finally {
        dreamingRef.current = { ...dreamingRef.current, [charId]: false, [charKey]: false };
        setDreamingByChar((prev) => ({ ...prev, [charId]: false, [charKey]: false }));
      }
    },
    onOpenActivitySpace: () => setSettingsTab("devices"),
    taskCenter: <TaskCenter client={client} locale={appearance.locale} />,
    onOpenBackup: () => setSettingsTab("backup"),
    onOpenPlugins: () => setSettingsTab("plugins"),
    healthPanel: <NodeHealth client={client} locale={appearance.locale} online={nodeOnline} />,
    uiPlugins,
    onImportUiPlugin: async () => {
      await runWithErrorSurface(async () => {
        if (!window.animusDesktop?.importUiPlugin) {
          throw new Error("UI plugin import is only available inside the Electron desktop app.");
        }
        const res = await window.animusDesktop.importUiPlugin();
        setUiPlugins(mergeUiPlugins(res.plugins));
        if (!res.cancelled && res.importedId) {
          setAppearance((prev) => ({ ...prev, activePluginId: res.importedId! }));
        }
      });
    },
    onRemoveUiPlugin: async (id: string) => {
      await runWithErrorSurface(async () => {
        if (!window.animusDesktop?.removeUserUiPlugin) return;
        const remaining = await window.animusDesktop.removeUserUiPlugin(id);
        setUiPlugins(mergeUiPlugins(remaining));
        setAppearance((prev) =>
          prev.activePluginId === id ? { ...prev, activePluginId: null } : prev,
        );
      });
    },
  };

  const navigation = <Navigation {...shellProps} onSettings={() => setSettingsTab("node")} />;
  const inspector = sections.rightOpen && (
    <RightInspector onModels={openCharacterModels} key={`inspector-${characterKey ?? "none"}`} {...shellProps} onOpenDreams={() => setDreamModalOpen(true)} activePlugin={activePlugin} pluginCtx={pluginCtx}
      assignments={selectedChar && (
        <Assignments client={client} locale={appearance.locale} title={t.assignments}
          character={selectedChar.character_id} name={selectedChar.display_name} />
      )}
    />
  );

  const isCurrentDreaming = shellProps.dreaming;
  const currentDreamFeedback = shellProps.dreamFeedback;

  return (
    <div className="h-full w-full flex flex-col overflow-hidden bg-[var(--bg)] text-[var(--fg)]">
      {(isCurrentDreaming || currentDreamFeedback) && (
        <div
          role="status"
          className="relative px-10 py-1.5 text-xs border-b border-[var(--border)] bg-[var(--surface)] flex items-center justify-center gap-2 shrink-0"
        >
          <button
            type="button"
            disabled={!selectedCharId}
            onClick={() => setDreamModalOpen(true)}
            aria-label={{ zh: "打开最近做梦", en: "Open recent dreams", ja: "最近の夢を開く" }[appearance.locale]}
            className="flex items-center justify-center gap-2 min-w-0 cursor-pointer disabled:cursor-default"
          >
            {isCurrentDreaming && (
              <span className="inline-block w-2 h-2 rounded-full bg-[var(--accent)] animate-pulse shrink-0" />
            )}
            <span
              className={`truncate text-center ${
                currentDreamFeedback?.tone === "error"
                  ? "text-[var(--danger)]"
                  : currentDreamFeedback?.tone === "ok"
                    ? "text-[var(--accent)]"
                    : "text-[var(--fg)]"
              }`}
            >
              {currentDreamFeedback?.text ||
                {
                  zh: `${selectedChar?.display_name ?? ""} 正在整理记忆中…`,
                  en: `${selectedChar?.display_name ?? ""} is dreaming…`,
                  ja: `${selectedChar?.display_name ?? ""} の記憶を整理中…`,
                }[appearance.locale]}
            </span>
          </button>
          {!isCurrentDreaming && currentDreamFeedback && (
            <button
              type="button"
              onClick={() => setDreamFeedback(null)}
              className="absolute right-3 text-[11px] text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
            >
              ×
            </button>
          )}
        </div>
      )}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {ActiveShell ? (
          <ActiveShell {...shellProps} navigation={navigation} inspector={inspector} />
        ) : (
          <>
            <LeftSidebar
              t={t}
              phoneChats={phoneChats}
              selectedGroupId={selectedGroupId}
              onSelectGroup={selectGroup}
              onOpenCreateGroup={() => setCreateGroupOpen(true)}
              characters={characters}
              selectedId={selectedGroupId ? null : selectedCharId}
              unreadBadge={unreadBadge}
              onSelect={selectCharacter}
              onCreateCharacter={handleCreateCharacter}
              navigation={navigation}
              activePlugin={activePlugin}
              pluginCtx={pluginCtx}
            />

            {selectedGroupId ? (
              <GroupChatPane
                client={client}
                t={t}
                characters={characters}
                chats={phoneChats}
                selectedGroupId={selectedGroupId}
                onSelectGroup={selectGroup}
                onChatsChanged={refreshPhoneChats}
              />
            ) : (
              <>
                <ChatPane
                  key={`chat-${characterKey ?? "none"}`}
                  client={client}
                  draft={draft}
                  setDraft={setDraft}
                  t={t}
                  characterName={selectedChar?.display_name ?? ""}
                  onModels={openCharacterModels}
                  model={selectedChar?.model ?? ""}
                  items={chatItems}
                  isStreaming={isStreaming}
                  errorBanner={errorBanner}
                  onDismissError={() => setErrorBanner(null)}
                  rightOpen={sections.rightOpen}
                  onToggleRight={() => handleChangeSections({ rightOpen: !sections.rightOpen })}
                  onSend={(text) => void handleSend(text)}
                  onStop={handleStop}
                  search={!sections.rightOpen && shellProps.search}
                  onRevoke={(ids) => void handleRevoke(ids)}
                  hasOlderExperiences={hasOlderExperiences}
                  loadingOlderExperiences={loadingOlderExperiences}
                  onLoadOlderExperiences={() => void handleLoadOlderExperiences()}
                  attachedFiles={attachedFiles}
                  onPickFiles={handlePickFiles}
                  onAddAttachedFiles={handleAddAttachedFiles}
                  onRemoveAttachedFile={handleRemoveAttachedFile}
                  activePlugin={activePlugin}
                  pluginCtx={pluginCtx}
                />
                {inspector}
              </>
            )}
          </>
        )}
      </div>
      {warning && (
        <div role="status" className="shrink-0 flex items-center justify-center gap-3 border-t border-[var(--border)] bg-[var(--bg)] px-4 py-2 text-xs">
          <span className="break-all min-w-0 max-h-16 overflow-y-auto select-text">{warning}</span>
          <button className="shrink-0 underline" onClick={() => {
            void refreshGlobal();
            if (selectedCharId) void refreshCharacterView(selectedCharId);
          }}>{statusText.retry}</button>
        </div>
      )}

      {characterModelsOpen && selectedChar && (
        <Models {...shellProps} key={characterKey} client={client}
          refresh={refreshGlobal} onClose={() => setCharacterModelsOpen(false)} />
      )}
      {createGroupOpen && (
        <CreateGroupDialog
          client={client}
          t={t}
          characters={characters}
          onClose={() => setCreateGroupOpen(false)}
          onCreated={(channelId) => {
            setCreateGroupOpen(false);
            setSelectedCharId(null);
            setSelectedGroupId(channelId);
            void refreshPhoneChats();
          }}
        />
      )}
      {settingsTab && (
        <Settings {...shellProps} tab={settingsTab} setTab={setSettingsTab} onClose={() => setSettingsTab(null)}>
          {settingsTab === "models" && (
            <>
              <div className="flex items-center justify-between px-5 py-3 border-b border-[var(--border)]">
                <strong>{nodeConfig?.llm.default_model}</strong>
                {shellProps.usagePanel}
              </div>
              <ModelSettings {...shellProps} selectedChar={null} client={client}
                refresh={refreshGlobal} onClose={() => setSettingsTab(null)} />
            </>
          )}
          {settingsTab === "devices" && (
            <ActivitySpaceModal
              client={client}
              locale={appearance.locale}
              t={t}
              characterName={selectedChar?.display_name || "Animus"}
              identity={identity}
              rootIdentity={rootIdentity}
              peers={peers}
              trustedUsers={trustedUsers}
              devicePanel={
                <DevicePanel
                  character={rootIdentity?.has_root_key ? selectedChar : null}
                  client={client}
                  peers={peers}
                  locale={appearance.locale}
                  refresh={refreshGlobal}
                />
              }
              onGrantsChanged={refreshGlobal}
              onAddPeer={async (
                peerId: string,
                label: string,
                scopes: PeerScope[],
                ttlMs?: number | null,
              ) => {
                await runWithErrorSurface(async () => {
                  let resolvedId = peerId;
                  if (peerId.startsWith("{")) {
                    const code = JSON.parse(peerId);
                    if (typeof code.endpoint_id !== "string" || code.endpoint_addr?.id !== code.endpoint_id) {
                      throw new Error("Invalid Animus pairing code");
                    }
                    resolvedId = code.endpoint_id;
                    await client.pairPeer(code.endpoint_id, label, scopes, code.endpoint_addr);
                  } else {
                    await client.pairPeer(peerId, label, scopes);
                  }
                  if (ttlMs != null) {
                    await client.setPeerExpiry(resolvedId, ttlMs);
                  }
                  if (rootIdentity?.user_id && scopes.length > 0) {
                    await client.upsertTerritoryRule({
                      user_id: rootIdentity.user_id,
                      device_id: resolvedId,
                      target: { kind: "any_of_owner" },
                      scopes,
                    });
                  }
                  await refreshGlobal();
                });
              }}
              onUpdatePeerExpiry={async (peerId: string, ttlMs: number | null) => {
                await runWithErrorSurface(async () => {
                  await client.setPeerExpiry(peerId, ttlMs);
                  await refreshGlobal();
                });
              }}
              onRemovePeer={async (peerId: string) => {
                await runWithErrorSurface(async () => {
                  await client.unpairPeer(peerId);
                  await refreshGlobal();
                });
              }}
              onAddTrustedUser={async (label, publicKey) => {
                await runWithErrorSurface(async () => {
                  await client.upsertUser({ label, public_key: publicKey, verified: false });
                  await refreshGlobal();
                });
              }}
              onVerifyTrustedUser={async (userId) => {
                await runWithErrorSurface(async () => {
                  await client.verifyUser(userId);
                  await refreshGlobal();
                });
              }}
              onRemoveTrustedUser={async (userId) => {
                await runWithErrorSurface(async () => {
                  await client.removeUser(userId);
                  await refreshGlobal();
                });
              }}
            />
          )}

          {settingsTab === "backup" && (
            <BackupModal
              client={client}
              locale={appearance.locale}
              t={t}
              status={syncStatus}
              onUploadExperiences={async (ids) => {
                await runWithErrorSurface(async () => {
                  await client.uploadExperiences(ids);
                  await refreshGlobal();
                });
              }}
              onFullBackup={async (localOnly) => {
                await runWithErrorSurface(async () => {
                  const result = await client.triggerFullBackup({ localOnly });
                  await refreshGlobal();
                  if (result.stream_upload.status === "failed") {
                    setErrorBanner(result.stream_upload.error);
                  }
                });
              }}
              onRespondMetered={async (decision: MeteredDecision, remember: boolean) => {
                await runWithErrorSurface(async () => {
                  await client.respondMeteredDecision(decision, remember);
                  await refreshGlobal();
                });
              }}
            />
          )}

          {settingsTab === "plugins" && (
            <PluginManagerModal
              client={client}
              overview={pluginsOverview}
              characters={characters}
              loading={pluginsLoading}
              error={pluginsError}
              appearance={appearance}
              onRefresh={refreshPlugins}
              onReload={async () => {
                setPluginsLoading(true);
                setPluginsError(null);
                try {
                  await client.reloadPlugins();
                  await refreshPlugins();
                } catch (err) {
                  setPluginsError(err instanceof Error ? err.message : String(err));
                  setPluginsLoading(false);
                }
              }}
              onImportCapabilityPlugin={async () => {
                setPluginsError(null);
                try {
                  const folder = window.animusDesktop?.pickFolder
                    ? await window.animusDesktop.pickFolder()
                    : window.prompt("Plugin folder path (containing manifest.json):");
                  if (!folder) return;
                  setPluginsLoading(true);
                  await client.importPlugin(folder);
                  await refreshPlugins();
                } catch (err) {
                  setPluginsError(err instanceof Error ? err.message : String(err));
                  setPluginsLoading(false);
                }
              }}
              onPatchPlugin={async (id: string, patch: PluginPatch) => {
                setPluginsError(null);
                try {
                  await client.patchPlugin(id, patch);
                  await refreshPlugins();
                } catch (err) {
                  setPluginsError(err instanceof Error ? err.message : String(err));
                }
              }}
              onDeletePlugin={async (id: string, revision?: number) => {
                setPluginsError(null);
                try {
                  await client.deletePlugin(id, revision);
                  await refreshPlugins();
                } catch (err) {
                  setPluginsError(err instanceof Error ? err.message : String(err));
                }
              }}
            />
          )}
        </Settings>
      )}
      {dreamModalOpen && selectedCharId && (
        <DreamViewModal
          key={selectedCharId}
          client={client}
          characterId={selectedCharId}
          characterName={selectedChar?.display_name ?? selectedCharId}
          locale={appearance.locale}
          latestDreamId={
            latestDreamIdByChar[selectedCharId] ??
            (characterKey ? latestDreamIdByChar[characterKey] ?? null : null)
          }
          dreaming={isCurrentDreaming}
          liveState={dreamLiveByChar[selectedCharId] ?? null}
          onClose={() => setDreamModalOpen(false)}
        />
      )}
    </div>
  );
};
