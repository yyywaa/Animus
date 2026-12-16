import { Inbox } from "./components/Inbox";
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
import { Capture } from "./components/Capture";
import { LeftSidebar } from "./components/LeftSidebar";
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
  const [memory, setMemory] = useState<CharacterMemorySnapshot | null>(null);

  const [activeExpId, setActiveExpId] = useState<string | null>(null);
  const [committedItems, setCommittedItems] = useState<ChatTurnItem[]>([]);
  const [liveTurns, setLiveTurns] = useState<Record<string, LiveTurnState>>({});
  const liveTurnsRef = useRef<Record<string, LiveTurnState>>({});
  liveTurnsRef.current = liveTurns;
  const localPrimaryStreamRef = useRef<Record<string, number>>({});
  const [errorBanner, setErrorBanner] = useState<string | null>(null);
  const [attachedFiles, setAttachedFiles] = useState<string[]>([]);
  const abortRef = useRef<AbortController | null>(null);

  const selectedLiveTurn = selectedCharId ? liveTurns[selectedCharId] : undefined;
  const isStreaming = Boolean(selectedLiveTurn?.active);

  const chatItems = useMemo<ChatTurnItem[]>(() => {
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

  const [sections, setSections] = useState<InspectorSectionsState>({
    rightOpen: true,
    instructionsOpen: false,
    providerOpen: false,
    advancedOpen: false,
  });
  const handleChangeSections = useCallback((patch: Partial<InspectorSectionsState>) => {
    setSections((prev) => ({ ...prev, ...patch }));
  }, []);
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

  const selectedChar = useMemo(
    () => characters.find((c) => c.character_id === selectedCharId) ?? null,
    [characters, selectedCharId],
  );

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

  const refreshGlobal = useCallback(async () => {
    const seq = ++globalRefresh.current.requested;
    try {
      const [cfg, chars, id, peerList, sync, rootId, usersList] = await Promise.all([
        client.getConfig(),
        client.listCharacters(),
        client.getNetworkIdentity(),
        client.listPeers(),
        client.getSyncStatus(),
        client.getRootIdentity().catch(() => null),
        client.listUsers().catch(() => []),
      ]);
      if (seq < globalRefresh.current.applied) return;
      globalRefresh.current.applied = seq;
      setNodeOnline(true);
      setNodeConfig(cfg);
      setCharacters(chars);
      setIdentity(id);
      setRootIdentity(rootId);
      setTrustedUsers(usersList);
      setPeers(peerList);
      setSyncStatus(sync);
      setSelectedCharId((prev) => {
        if (prev && chars.some((c) => c.character_id === prev)) return prev;
        return chars[0]?.character_id ?? null;
      });
    } catch {
      if (seq < globalRefresh.current.applied) return;
      globalRefresh.current.applied = seq;
      setNodeOnline(false);
    }
  }, [client]);

  const refreshCharacterView = useCallback(
    async (cid: string) => {
      const seq = ++viewReqSeqRef.current;
      try {
        const [mem, stream] = await Promise.all([
          client.getMemory(cid),
          client.getActiveStream(cid),
        ]);
        if (viewReqSeqRef.current !== seq || selectedCharRef.current !== cid) {
          return;
        }
        const nextCommitted = convertStreamToChatItems(stream);
        const committedIds = new Set<string>();
        for (const item of nextCommitted) {
          for (const eid of item.eventIds) committedIds.add(eid);
        }
        setMemory(mem);
        setActiveExpId(stream.experience_id);
        setCommittedItems(nextCommitted);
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
      } catch {
        // ignore if character deleted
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
      setMemory(null);
      setCommittedItems([]);
      setActiveExpId(null);
    }
  }, [selectedCharId, refreshCharacterView]);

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
      const remaining = characters.filter((c) => c.character_id !== id);
      setCharacters(remaining);
      if (selectedCharId === id) {
        setSelectedCharId(remaining[0]?.character_id ?? null);
        setCommittedItems([]);
        setMemory(null);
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
  }, []);

  const handleRemoveAttachedFile = useCallback((filePath: string) => {
    setAttachedFiles((prev) => prev.filter((p) => p !== filePath));
  }, []);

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

    setAttachedFiles([]);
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
        setErrorBanner(msg);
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
    inbox: <Inbox client={client} locale={appearance.locale} online={nodeOnline} />,
    onSelectCharacter: setSelectedCharId,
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
    attachedFiles,
    onPickFiles: handlePickFiles,
    onAddAttachedFiles: handleAddAttachedFiles,
    capture: selectedCharId ? (
      <Capture
        key={selectedCharId}
        name={selectedChar?.display_name ?? selectedCharId}
        locale={appearance.locale}
        send={handleSend}
        disabled={isStreaming || attachedFiles.length > 0}
      />
    ) : null,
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
    taskCenter: <TaskCenter client={client} locale={appearance.locale} selected={selectedCharId} />,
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

  return (
    <div className="h-full w-full flex overflow-hidden bg-[var(--bg)] text-[var(--fg)]">
      {ActiveShell ? (
        <ActiveShell {...shellProps} />
      ) : (
        <>
          <LeftSidebar
            boards={shellProps.boards}
            t={t}
            characters={characters}
            selectedId={selectedCharId}
            inbox={shellProps.inbox}
            onSelect={setSelectedCharId}
            onCreateCharacter={handleCreateCharacter}
            identity={identity}
            syncStatus={syncStatus}
            nodeOnline={nodeOnline}
            taskCenter={shellProps.taskCenter}
            onOpenBackup={() => setBackupModalOpen(true)}
            onOpenPlugins={handleOpenPlugins}
            healthPanel={shellProps.healthPanel}
            activePlugin={activePlugin}
            pluginCtx={pluginCtx}
          />

          <ChatPane
            t={t}
            characterName={selectedChar?.display_name ?? ""}
            model={selectedChar?.model ?? ""}
            items={chatItems}
            isStreaming={isStreaming}
            errorBanner={errorBanner}
            onDismissError={() => setErrorBanner(null)}
            rightOpen={sections.rightOpen}
            onToggleRight={() => handleChangeSections({ rightOpen: !sections.rightOpen })}
            onSend={(text) => void handleSend(text)}
            onStop={handleStop}
            search={shellProps.search}
            onRevoke={(ids) => void handleRevoke(ids)}
            attachedFiles={attachedFiles}
            onPickFiles={handlePickFiles}
            onAddAttachedFiles={handleAddAttachedFiles}
            onRemoveAttachedFile={handleRemoveAttachedFile}
            capture={shellProps.capture}
            activePlugin={activePlugin}
            pluginCtx={pluginCtx}
          />

          {sections.rightOpen && (
            <RightInspector
              t={t}
              character={selectedChar}
              nodeConfig={nodeConfig}
              memory={memory}
              peerCount={peers.length}
              appearance={appearance}
              onChangeAppearance={setAppearance}
              sections={sections}
              usagePanel={shellProps.usagePanel}
              onChangeSections={handleChangeSections}
              uiPlugins={uiPlugins}
              activePlugin={activePlugin}
              pluginCtx={pluginCtx}
              onImportUiPlugin={shellProps.onImportUiPlugin}
              onRemoveUiPlugin={shellProps.onRemoveUiPlugin}
              onSaveCharacter={shellProps.onSaveCharacter}
              onDeleteCharacter={handleDeleteCharacter}
              onSaveConfig={shellProps.onSaveConfig}
              memoryStudio={shellProps.memoryStudio}
              skillStudio={shellProps.skillStudio}
              onTriggerCompact={shellProps.onTriggerCompact}
              onTriggerDream={shellProps.onTriggerDream}
              onOpenActivitySpace={() => setActivityModalOpen(true)}
            />
          )}
        </>
      )}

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
          uiPlugins={uiPlugins}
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
          onChangeAppearance={setAppearance}
          onImportUiPlugin={shellProps.onImportUiPlugin}
          onRemoveUiPlugin={shellProps.onRemoveUiPlugin}
        />
      )}
    </div>
  );
};
