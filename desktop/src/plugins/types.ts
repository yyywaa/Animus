import type React from "react";
import type {
  AnimusClient,
  BackupSyncStatus,
  CharacterConfig,
  CharacterMemorySnapshot,
  CharacterPatch,
  NetworkIdentity,
  NodeConfigPatch,
  PeerRecord,
  PhoneChatSummary,
  PublicNodeConfig,
} from "@animus/client";
import type { ChatTurnItem } from "../components/ChatPane";
import type { Locale, Messages } from "../i18n";
import type { AppearanceSettings, ThemeMode } from "../theme";

export type UiPluginSlotName = "sidebar.footer" | "chat.empty" | "inspector.extra";

export interface UiPluginContext {
  locale: Locale;
  theme: ThemeMode;
  accent: string;
  characterName: string;
  characterModel: string;
  nodeOnline: boolean;
  peerCount: number;
}

export interface InspectorSectionsState {
  rightOpen: boolean;
  instructionsOpen: boolean;
}

/**
 * Full headless state & actions passed to any swappable UI Shell plugin
 * (built-in Minimal SVG, built-in Caffeine Coffeeroom, or user-imported full shells).
 */
export interface AnimusShellProps {
  navigation: React.ReactNode;
  inspector: React.ReactNode;
  t: Messages;
  appearance: AppearanceSettings;
  onChangeAppearance: (next: AppearanceSettings) => void;
  sections: InspectorSectionsState;
  usagePanel: React.ReactNode;
  onChangeSections: (patch: Partial<InspectorSectionsState>) => void;
  nodeOnline: boolean;
  nodeConfig: PublicNodeConfig | null;
  identity: NetworkIdentity | null;
  peers: PeerRecord[];
  syncStatus: BackupSyncStatus | null;
  client: AnimusClient;
  phoneChats: PhoneChatSummary[];
  selectedGroupId: string | null;
  onSelectGroup: (id: string | null) => void;
  onOpenCreateGroup: () => void;
  characters: CharacterConfig[];
  selectedChar: CharacterConfig | null;
  memory: CharacterMemorySnapshot | null;
  chatItems: ChatTurnItem[];
  isStreaming: boolean;
  errorBanner: string | null;
  onDismissError: () => void;
  unreadBadge: (character: CharacterConfig) => React.ReactNode;
  onSelectCharacter: (id: string) => void;
  onCreateCharacter: (id: string, displayName: string) => Promise<void>;
  onDeleteCharacter: (id: string) => Promise<void>;
  onSend: (text: string) => void;
  onStop: () => void;
  search: React.ReactNode;
  onRevoke: (eventIds: string[]) => void;
  hasOlderExperiences?: boolean;
  loadingOlderExperiences?: boolean;
  onLoadOlderExperiences?: () => void;
  draft: string;
  setDraft: (value: string) => void;
  attachedFiles: string[];
  onPickFiles: () => Promise<void>;
  onAddAttachedFiles: (paths: string[]) => void;
  onRemoveAttachedFile: (filePath: string) => void;
  onSaveCharacter: (patch: CharacterPatch) => Promise<void>;
  onSaveConfig: (patch: NodeConfigPatch) => Promise<void>;
  memoryStudio: React.ReactNode;
  skillStudio: React.ReactNode;
  onTriggerCompact: () => Promise<void>;
  onTriggerDream: () => Promise<void>;
  dreaming?: boolean;
  dreamFeedback?: { tone: "info" | "ok" | "error"; text: string } | null;
  onOpenActivitySpace: () => void;
  taskCenter: React.ReactNode;
  onOpenBackup: () => void;
  onOpenPlugins: () => void;
  healthPanel: React.ReactNode;
  uiPlugins: UiPluginDefinition[];
  onImportUiPlugin: () => Promise<void>;
  onRemoveUiPlugin: (id: string) => Promise<void>;
}

export type SlotMountFn = (
  container: HTMLElement,
  slot: UiPluginSlotName,
  ctx: UiPluginContext,
) => void | (() => void);

export interface UiPluginDefinition {
  id: string;
  name: string;
  description?: string;
  author?: string;
  version?: string;
  builtin?: boolean;
  /** When true, the plugin owns its own complete palette and does not inherit the default accent color. */
  ownsPalette?: boolean;
  /** Optional full-window React Shell replacing the default SVG three-pane layout entirely. */
  ShellComponent?: React.FC<AnimusShellProps>;
  /** Optional CSS injected while this plugin is active. */
  styleCss?: string;
  /** Optional built-in slot renderer (for overlay/slot plugins). */
  mountSlot?: SlotMountFn;
  /** Optional user-imported JS widget/shell code. */
  widgetCode?: string;
}
