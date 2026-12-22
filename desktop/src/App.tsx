import { useProactiveMessages, useVisibleReceipts, withProactiveMessages } from "./components/Notifications";
import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AnimusClient,
  type ActiveStreamResponse,
  type BackupSyncStatus,
  type CharacterConfig,
  type CharacterMemorySnapshot,
  type CharacterPatch,
  type MeteredDecision,
  type NetworkIdentity,
  type NodeConfigPatch,
  type PeerRecord,
  type PeerScope,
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
import { ChatPane, type ChatTurnItem } from "./components/ChatPane";
import { Boards } from "./components/Boards";
import { Models } from "./components/Models";
import { Settings } from "./components/Settings";
import { Assignments } from "./components/TaskCenter";
import { LeftSidebar, Navigation } from "./components/LeftSidebar";
import { MemoryStudio } from "./components/MemoryStudio";
import { ModelUsage } from "./components/ModelUsage";
import { NodeHealth } from "./components/NodeHealth";
import { SkillStudio } from "./components/SkillStudio";
import { RightInspector } from "./components/RightInspector";
import { MESSAGES } from "./i18n";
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

interface LiveToolEntry {
  callId: string;
  toolName: string;
  status: "running" | "done" | "error";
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
  if (tool.status === "running") return `running ${tool.toolName}…`;
  if (tool.status === "error") return `failed ${tool.toolName}`;
  return `done ${tool.toolName}`;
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
          t.callId === ev.call_id ? { ...t, status: ev.is_error ? ("error" as const) : ("done" as const) } : t,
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

function convertStreamToChatItems(res: ActiveStreamResponse): ChatTurnItem[] {
  const revoked = new Set(res.revoked_event_ids);
  const items: ChatTurnItem[] = [];

  for (const ev of res.events) {
    const isRevoked = revoked.has(ev.event_id);
    const p = ev.payload;
    if (p.type === "input_recorded") {
      const origin = String(p.origin ?? "");
      const content = String(p.content ?? "");
      items.push({
        id: ev.event_id,
        eventIds: [ev.event_id],
        time: ev.occurred_at,
        role: origin === "user_client" ? "user" : "system",
        text: content,
        revoked: isRevoked,
      });
    } else if (p.type === "agent_step_completed") {
      const outputs = Array.isArray(p.outputs) ? (p.outputs as Array<Record<string, unknown>>) : [];
      const reasoningParts: string[] = [];
      const toolLogs: string[] = [];
      const messageParts: string[] = [];

      for (const out of outputs) {
        if (out.type === "reasoning" && Array.isArray(out.summary)) {
          reasoningParts.push(...out.summary.map(String));
        } else if (out.type === "tool_call") {
          toolLogs.push(`call ${String(out.tool_name ?? "tool")}`);
        } else if (out.type === "message") {
          messageParts.push(String(out.text ?? ""));
        }
      }

      if (messageParts.length > 0 || toolLogs.length > 0 || reasoningParts.length > 0) {
        items.push({
          id: ev.event_id,
          eventIds: [ev.event_id],
          time: ev.occurred_at,
          role: "assistant",
          text: messageParts.join("\n"),
          reasoning: reasoningParts.join("\n") || undefined,
          toolLog: toolLogs.length > 0 ? toolLogs : undefined,
          revoked: isRevoked,
        });
      }
    }
  }
  return items;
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
  const [trustedUsers, setTrustedUsers] = useState<TrustedUserRecord[]>([]);
  const [peers, setPeers] = useState<PeerRecord[]>([]);
  const [syncStatus, setSyncStatus] = useState<BackupSyncStatus | null>(null);

  const [characters, setCharacters] = useState<CharacterConfig[]>([]);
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
  const [snapshot, setSnapshot] = useState<{
    key: string;
    memory: CharacterMemorySnapshot | null;
    experienceId: string | null;
    items: ChatTurnItem[];
  } | null>(null);
  const current = snapshot?.key === characterKey ? snapshot : null;
  const memory = current?.memory ?? null;
  const activeExpId = current?.experienceId ?? null;
  const committedItems = current?.items ?? [];
  const [viewFailure, setViewFailure] = useState<{ key: string; message: string } | null>(null);
  const [liveTurns, setLiveTurns] = useState<Record<string, LiveTurnState>>({});
  const liveTurnsRef = useRef<Record<string, LiveTurnState>>({});
  liveTurnsRef.current = liveTurns;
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
    if (!selectedLiveTurn) return committedItems;

    const committedEventIds = new Set<string>();
    for (const item of committedItems) {
      for (const eid of item.eventIds) committedEventIds.add(eid);
    }

    const merged: ChatTurnItem[] = [...committedItems];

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
  }, [committedItems, selectedLiveTurn]);

  const { rows, unreadBadge, read } = useProactiveMessages(client, nodeOnline, appearance.locale);
  const chatItems = useMemo(() => withProactiveMessages(streamItems, rows, selectedChar), [streamItems, rows, selectedChar]);
  useVisibleReceipts(chatItems, read);

  function selectCharacter(id: string) {
    if (id === selectedCharId) {
      document.querySelector("main [data-unread]")?.scrollIntoView({ block: "center" });
    } else {
      setSelectedCharId(id);
    }
  }

  const [sections, setSections] = useState<InspectorSectionsState>({
    rightOpen: true,
    instructionsOpen: false,
  });
  const handleChangeSections = useCallback((patch: Partial<InspectorSectionsState>) => {
    setSections((prev) => ({ ...prev, ...patch }));
  }, []);
  const [modelScope, setModelScope] = useState<"global" | "character" | null>(null);
  const openCharacterModels = () => setModelScope("character");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [activityModalOpen, setActivityModalOpen] = useState(false);
  const [backupModalOpen, setBackupModalOpen] = useState(false);
  const [pluginModalOpen, setPluginModalOpen] = useState(false);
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

  const handleOpenPlugins = useCallback(() => {
    setPluginModalOpen(true);
    void refreshPlugins();
  }, [refreshPlugins]);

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
        const [memResult, streamResult] = await Promise.allSettled([
          client.getMemory(cid),
          client.getActiveStream(cid),
        ]);
        if (viewReqSeqRef.current !== seq || characterKeyRef.current !== key) {
          return;
        }
        const failures = [memResult, streamResult].flatMap(r => r.status === "rejected" ? [String(r.reason)] : []);
        setViewFailure(failures.length ? { key, message: failures.join(" · ") } : null);
        if (streamResult.status === "rejected") return;
        const stream = streamResult.value;
        const mem = memResult.status === "fulfilled" ? memResult.value : null;
        const nextCommitted = convertStreamToChatItems(stream);
        const committedIds = new Set<string>();
        for (const item of nextCommitted) {
          for (const eid of item.eventIds) committedIds.add(eid);
        }
        setSnapshot({ key, memory: mem, experienceId: stream.experience_id, items: nextCommitted });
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
    [client],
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
  }, [client, refreshGlobal, refreshCharacterView, handleRuntimeEvent]);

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
    if (!selectedCharId || !activeExpId || eventIds.length === 0) return;
    await runWithErrorSurface(async () => {
      await client.revokeEvents(selectedCharId, activeExpId, eventIds, "user_revoked");
      await refreshCharacterView(selectedCharId);
    });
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
    boards: <Boards client={client} characters={characters} locale={appearance.locale} />,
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
    onTriggerDream: async () => {
      if (!selectedCharId) return;
      await runWithErrorSurface(async () => {
        await client.triggerDream(selectedCharId);
        await refreshCharacterView(selectedCharId);
      });
    },
    onOpenActivitySpace: () => setActivityModalOpen(true),
    taskCenter: <TaskCenter client={client} locale={appearance.locale} />,
    onOpenBackup: () => setBackupModalOpen(true),
    onOpenPlugins: handleOpenPlugins,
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

  const navigation = <Navigation {...shellProps} onModels={() => setModelScope("global")} onSettings={() => setSettingsOpen(true)} />;
  const inspector = sections.rightOpen && (
    <RightInspector onModels={openCharacterModels} key={characterKey} {...shellProps} activePlugin={activePlugin} pluginCtx={pluginCtx}
      assignments={selectedChar && (
        <Assignments client={client} locale={appearance.locale} title={t.assignments}
          character={selectedChar.character_id} name={selectedChar.display_name} />
      )}
    />
  );

  return (
    <div className="h-full w-full flex flex-col overflow-hidden bg-[var(--bg)] text-[var(--fg)]">
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {ActiveShell ? (
          <ActiveShell {...shellProps} navigation={navigation} inspector={inspector} />
        ) : (
          <>
            <LeftSidebar
              boards={shellProps.boards}
              t={t}
              characters={characters}
              selectedId={selectedCharId}
              unreadBadge={unreadBadge}
              onSelect={selectCharacter}
              onCreateCharacter={handleCreateCharacter}
              navigation={navigation}
              activePlugin={activePlugin}
              pluginCtx={pluginCtx}
            />

            <ChatPane
              key={characterKey}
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

      {modelScope && (modelScope === "global" || selectedChar) && (
        <Models {...shellProps} key={modelScope === "global" ? "global" : characterKey}
          selectedChar={modelScope === "global" ? null : selectedChar}
          client={client} refresh={refreshGlobal} onClose={() => setModelScope(null)} />
      )}
      {settingsOpen && <Settings {...shellProps} onClose={() => setSettingsOpen(false)} />}
      {activityModalOpen && (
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
          onClose={() => setActivityModalOpen(false)}
          onAddPeer={async (peerId: string, label: string, scopes: PeerScope[]) => {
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

      {backupModalOpen && (
        <BackupModal
          client={client}
          locale={appearance.locale}
          t={t}
          status={syncStatus}
          onClose={() => setBackupModalOpen(false)}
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

      {pluginModalOpen && (
        <PluginManagerModal
          client={client}
          overview={pluginsOverview}
          characters={characters}
          loading={pluginsLoading}
          error={pluginsError}
          appearance={appearance}
          onClose={() => setPluginModalOpen(false)}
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
          onDeletePlugin={async (id: string) => {
            setPluginsError(null);
            try {
              await client.deletePlugin(id);
              await refreshPlugins();
            } catch (err) {
              setPluginsError(err instanceof Error ? err.message : String(err));
            }
          }}
        />
      )}
    </div>
  );
};
