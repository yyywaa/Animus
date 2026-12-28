import type { MeteredStreamPolicy, PeerScope } from "@animus/client";

export type Locale = "zh" | "ja" | "en";

export interface Messages {
  // LeftSidebar
  newCharacterTitle: string;
  characterNamePlaceholder: string;
  createShort: string;
  charactersHeading: string;
  noCharactersHint: string;
  localNode: string;
  copyHashTitle: string;
  nodeOffline: string;
  meteredNetwork: string;
  p2pOnline: string;
  localOnline: string;
  pendingCount: (n: number) => string;
  syncLabel: string;
  phoneGroupsHeading: string;
  phoneNewGroup: string;
  phoneNoGroups: string;
  phoneGroupBack: string;
  phoneGroupSettings: string;
  phonePrivacyWarning: string;

  // ChatPane
  noCharacterSelected: string;
  toggleRightCollapse: string;
  toggleRightExpand: string;
  emptyChatHint: string;
  revokedMarker: string;
  reasoningSummary: string;
  revokeTooltip: string;
  revokeAction: string;
  loadOlderExperiences: string;
  loadingOlderExperiences: string;
  composerPlaceholder: string;
  attachFileAction: string;
  attachFileTooltip: string;
  dropFilesHint: string;
  removeAttachmentTooltip: string;
  expandInput: string;
  collapseInput: string;
  stopAction: string;
  sendAction: string;
  dismiss: string;

  // RightInspector
  inspectorHeader: string;
  save: string;
  savedHint: string;
  characterNameLabel: string;
  modelLabel: string;
  selectCharacterFirst: string;
  globalInstructions: string;
  charCount: (n: number) => string;
  globalInstructionsPlaceholder: string;
  providerSection: string;
  configured: string;
  notSet: string;
  baseUrlLabel: string;
  apiKeyLabel: string;
  apiKeyKeepPlaceholder: string;
  settings: string;
  closeSettings: string;
  devices: string;
  services: string;
  appearance: string;
  limits: string;
  maintenance: string;
  saveCharacter: string;
  assignments: string;
  backup: string;
  maxStepsLabel: string;
  maxExpsLabel: string;
  sandboxMemLabel: string;
  bashWaitLabel: string;
  sandboxTimeoutLabel: string;
  memoryLayersLabel: string;
  compactAction: string;
  dreamAction: string;
  themeLabel: string;
  themeLight: string;
  themeDark: string;
  themeAuto: string;
  accentLabel: string;
  customAccentTitle: string;
  languageLabel: string;
  uiPluginsLabel: string;
  defaultSvgSkin: string;
  builtinTag: string;
  importUiPlugin: string;
  saving: string;
  saveConfig: string;
  activitySpaceOf: (name: string) => string;
  activitySpaceDefault: string;
  pairedDevicesCount: (n: number) => string;

  // ActivitySpaceModal
  activitySpaceModalTitle: (name: string) => string;
  thisDeviceTag: string;
  noPeersHint: string;
  nodeDetailsHeading: string;
  localPrefix: string;
  p2pReady: string;
  localOnlyMode: string;
  p2pNotEnabled: string;
  removeDeviceTitle: string;
  pairNewDeviceHeading: string;
  deviceAliasPlaceholder: string;
  deviceCodePlaceholder: string;
  permissionsLabel: string;
  scopePresetsLabel: string;
  scopePresetWork: string;
  scopePresetMobile: string;
  scopePresetOwn: string;
  trustedUsersHeading: string;
  userPublicKeyPlaceholder: string;
  userLabelPlaceholder: string;
  verifyFingerprint: string;
  verifiedBadge: string;
  unverifiedBadge: string;
  addTrustedUser: string;
  rootUserIdLabel: string;
  noInboundScopes: string;
  pairing: string;
  addDevice: string;
  scopeLabels: Record<PeerScope, string>;

  // BackupModal
  backupModalTitle: string;
  meteredPromptBanner: (count: number, kb: number) => string;
  dontRemindAgain: string;
  allowUpload: string;
  skipThisTime: string;
  manualUploadHeading: string;
  pendingProjectsCount: (n: number) => string;
  noPendingStreams: string;
  itemsCount: (n: number) => string;
  uploadSelected: (n: number) => string;
  fullBackupNow: string;
  lastFullBackup: string;
  never: string;
  meteredPolicyLabel: string;
  meteredPolicyNames: Record<MeteredStreamPolicy, string>;
}

export const MESSAGES: Record<Locale, Messages> = {
  zh: {
    newCharacterTitle: "新建角色",
    characterNamePlaceholder: "角色名称…",
    createShort: "建",
    charactersHeading: "角色",
    noCharactersHint: "暂无角色，点右上角 + 新建。",
    localNode: "本机节点",
    copyHashTitle: "复制设备连接码",
    nodeOffline: "节点未连接",
    meteredNetwork: "流量网络",
    p2pOnline: "P2P 在线",
    localOnline: "本机在线",
    pendingCount: (n) => `${n} 待传`,
    syncLabel: "同步",
    phoneGroupsHeading: "群聊",
    phoneNewGroup: "+ 新建群聊",
    phoneNoGroups: "暂无群聊",
    phoneGroupBack: "返回",
    phoneGroupSettings: "群设置",
    phonePrivacyWarning:
      "隐私开放提示：群聊属于开放上下文环境，角色会带着日常记忆与上下文参与对话，群内成员均可看到公开发言。确认将所选成员加入群聊？",

    noCharacterSelected: "未选择角色",
    toggleRightCollapse: "收起右侧栏",
    toggleRightExpand: "展开右侧栏",
    emptyChatHint: "直接开始对话，无需新建会话。",
    revokedMarker: "— 已撤回 —",
    reasoningSummary: "思考摘要",
    revokeTooltip: "撤回此条（不可变标记，模型将不再看到）",
    revokeAction: "撤回",
    loadOlderExperiences: "加载更早的经历",
    loadingOlderExperiences: "正在加载…",
    composerPlaceholder: "发消息… (Enter 发送，Shift+Enter 换行，支持拖入文件)",
    attachFileAction: "文件",
    attachFileTooltip: "附上本地文件路径（也可直接拖入窗口）",
    dropFilesHint: "松开即可附上文件路径",
    removeAttachmentTooltip: "移除该文件",
    expandInput: "长文",
    collapseInput: "收起",
    stopAction: "停止",
    sendAction: "发送",
    dismiss: "关闭",

    inspectorHeader: "角色详情",
    save: "保存",
    savedHint: "已保存",
    characterNameLabel: "角色名",
    modelLabel: "模型",
    selectCharacterFirst: "请先在左侧选择或新建角色。",
    globalInstructions: "全局指令",
    charCount: (n) => `${n} 字`,
    globalInstructionsPlaceholder: "角色的底层行为规则与风格…",
    providerSection: "服务商与密钥",
    configured: "已配置",
    notSet: "未设置",
    baseUrlLabel: "接口地址",
    apiKeyLabel: "API 密钥",
    apiKeyKeepPlaceholder: "留空保持原密钥",
    settings: "设置",
    closeSettings: "关闭设置",
    devices: "设备与托管",
    services: "插件中心",
    appearance: "语言与外观",
    limits: "推理与上下文限制",
    maintenance: "角色维护",
    saveCharacter: "保存角色",
    assignments: "角色委托",
    backup: "同步与备份",
    maxStepsLabel: "最大步数（0 表示不限）",
    maxExpsLabel: "最近经历数",
    sandboxMemLabel: "沙箱内存(MB)",
    bashWaitLabel: "命令等待(ms)",
    sandboxTimeoutLabel: "沙箱超时 (ms)",
    memoryLayersLabel: "三层记忆",
    compactAction: "无损压缩",
    dreamAction: "整理记忆",
    themeLabel: "主题",
    themeLight: "浅",
    themeDark: "深",
    themeAuto: "自动",
    accentLabel: "强调色",
    customAccentTitle: "自定义强调色",
    languageLabel: "语言",
    uiPluginsLabel: "界面组件 / 皮肤",
    defaultSvgSkin: "默认",
    builtinTag: "内置彩蛋",
    importUiPlugin: "导入本地组件包…",
    saving: "保存中…",
    saveConfig: "保存配置",
    activitySpaceOf: (name) => `${name} 的活动空间`,
    activitySpaceDefault: "活动空间",
    pairedDevicesCount: (n) => `本机 + ${n} 台已连设备`,

    activitySpaceModalTitle: (name) => `${name} 的设备与托管`,
    thisDeviceTag: "本机",
    noPeersHint: "暂无已连接设备，可在下方添加 VPS / PC / Mac",
    nodeDetailsHeading: "节点详情",
    localPrefix: "本机",
    p2pReady: "P2P 直连已就绪",
    localOnlyMode: "仅本机模式",
    p2pNotEnabled: "P2P 网络未启用",
    removeDeviceTitle: "断开并移除该设备",
    pairNewDeviceHeading: "连接新设备",
    deviceAliasPlaceholder: "设备名称（如 VPS / 办公室电脑）",
    deviceCodePlaceholder: "粘贴对方的设备连接码",
    permissionsLabel: "授权范围（对方可对本机执行）",
    scopePresetsLabel: "快捷预设",
    scopePresetWork: "工作设备（无入站权限）",
    scopePresetMobile: "手机轻量端",
    scopePresetOwn: "我的完整设备",
    trustedUsersHeading: "信任用户（公钥互信）",
    userPublicKeyPlaceholder: "粘贴对方的混合公钥 JSON（Ed25519 + ML-DSA-65）",
    userLabelPlaceholder: "对方称呼（如 Alice）",
    verifyFingerprint: "核验指纹",
    verifiedBadge: "已核验",
    unverifiedBadge: "待核验",
    addTrustedUser: "添加信任用户",
    rootUserIdLabel: "我的用户指纹",
    noInboundScopes: "无入站权限（仅单向寻址）",
    pairing: "连接中…",
    addDevice: "添加设备",
    scopeLabels: {
      capabilities: "查看设备能力",
      client_inbox: "查看主动消息与标记已读",
      client_chat: "发消息与看聊天",
      client_admin: "管理角色与记忆",
      experience_pull: "拉取近期经历",
      notify: "发送状态通知",
      file_collect: "领取定向文件",
      file_receive: "发送文件",
      rpc_tool: "远程只读工具",
      rpc_shell: "远程写入与 Shell",
    },

    backupModalTitle: "同步与备份",
    meteredPromptBanner: (count, kb) =>
      `当前为流量网络：待上传 ${count} 条记录（约 ${kb} KB）`,
    dontRemindAgain: "不再提醒（记住此次流量上传选择）",
    allowUpload: "允许上传",
    skipThisTime: "本次跳过",
    manualUploadHeading: "按项目手动上传记录",
    pendingProjectsCount: (n) => `${n} 个待传`,
    noPendingStreams: "当前没有待上传的本地记录。",
    itemsCount: (n) => `${n} 条`,
    uploadSelected: (n) => `上传选中项目 (${n})`,
    fullBackupNow: "立即全量备份",
    lastFullBackup: "上次全量：",
    never: "从未",
    meteredPolicyLabel: "流量策略：",
    meteredPolicyNames: {
      ask: "每次询问",
      allow: "始终允许",
      block: "流量跳过",
    },
  },

  ja: {
    newCharacterTitle: "新しいキャラクター",
    characterNamePlaceholder: "キャラクター名…",
    createShort: "作成",
    charactersHeading: "キャラクター",
    noCharactersHint: "キャラクターがありません。右上の + から作成してください。",
    localNode: "ローカルノード",
    copyHashTitle: "デバイス接続コードをコピー",
    nodeOffline: "未接続",
    meteredNetwork: "従量制回線",
    p2pOnline: "P2P オンライン",
    localOnline: "ローカル稼働中",
    pendingCount: (n) => `${n} 件未送信`,
    syncLabel: "同期",
    phoneGroupsHeading: "グループ",
    phoneNewGroup: "+ 新しいグループ",
    phoneNoGroups: "グループなし",
    phoneGroupBack: "戻る",
    phoneGroupSettings: "グループ設定",
    phonePrivacyWarning:
      "プライバシー注意：グループはオープンな文脈で、キャラクターは日常の記憶と文脈を持って会話に参加し、公開された発言はメンバー全員に見えます。選択したメンバーをグループに追加しますか？",

    noCharacterSelected: "キャラクター未選択",
    toggleRightCollapse: "右パネルを閉じる",
    toggleRightExpand: "右パネルを開く",
    emptyChatHint: "セッションを作らずにそのまま会話できます。",
    revokedMarker: "— 取り消し済み —",
    reasoningSummary: "思考サマリー",
    revokeTooltip: "この発言を取り消す（履歴は保持しモデルには非表示）",
    revokeAction: "取り消す",
    loadOlderExperiences: "以前の履歴を読み込む",
    loadingOlderExperiences: "読み込み中…",
    composerPlaceholder: "メッセージを入力… (Enter で送信、Shift+Enter で改行、ファイル投下可)",
    attachFileAction: "ファイル",
    attachFileTooltip: "ローカルファイルのパスを添付（ドラッグ＆ドロップ可）",
    dropFilesHint: "ドロップしてファイルパスを添付",
    removeAttachmentTooltip: "添付を削除",
    expandInput: "長文",
    collapseInput: "戻す",
    stopAction: "停止",
    sendAction: "送信",
    dismiss: "閉じる",

    inspectorHeader: "キャラクター情報",
    save: "保存",
    savedHint: "保存済み",
    characterNameLabel: "名前",
    modelLabel: "モデル",
    selectCharacterFirst: "左側からキャラクターを選択または作成してください。",
    globalInstructions: "グローバル指示",
    charCount: (n) => `${n} 文字`,
    globalInstructionsPlaceholder: "キャラクターの基本ルールや口調…",
    providerSection: "プロバイダーと鍵",
    configured: "設定済み",
    notSet: "未設定",
    baseUrlLabel: "接続先 URL",
    apiKeyLabel: "API キー",
    apiKeyKeepPlaceholder: "空欄のまま現在のキーを維持",
    settings: "設定",
    closeSettings: "設定を閉じる",
    devices: "端末とホスト",
    services: "サービスとアカウント",
    appearance: "言語と外観",
    limits: "推論と履歴の制限",
    maintenance: "メンテナンス",
    saveCharacter: "キャラクターを保存",
    assignments: "依頼",
    backup: "同期とバックアップ",
    maxStepsLabel: "最大ステップ数（0 で無制限）",
    maxExpsLabel: "履歴参照数",
    sandboxMemLabel: "サンドボックス(MB)",
    bashWaitLabel: "待機時間(ms)",
    sandboxTimeoutLabel: "タイムアウト (ms)",
    memoryLayersLabel: "三層メモリ",
    compactAction: "無損失圧縮",
    dreamAction: "記憶整理",
    themeLabel: "テーマ",
    themeLight: "明",
    themeDark: "暗",
    themeAuto: "自動",
    accentLabel: "アクセント",
    customAccentTitle: "カスタムアクセント色",
    languageLabel: "言語",
    uiPluginsLabel: "UI コンポーネント / スキン",
    defaultSvgSkin: "標準",
    builtinTag: "内蔵",
    importUiPlugin: "プラグインをインポート…",
    saving: "保存中…",
    saveConfig: "設定を保存",
    activitySpaceOf: (name) => `${name} の活動空間`,
    activitySpaceDefault: "活動空間",
    pairedDevicesCount: (n) => `この端末 + ${n} 台接続済み`,

    activitySpaceModalTitle: (name) => `${name} の端末とホスト`,
    thisDeviceTag: "この端末",
    noPeersHint: "接続済みデバイスがありません。下から VPS / PC / Mac を追加できます",
    nodeDetailsHeading: "ノード詳細",
    localPrefix: "この端末",
    p2pReady: "P2P 接続準備完了",
    localOnlyMode: "ローカル専用モード",
    p2pNotEnabled: "P2P ネットワーク無効",
    removeDeviceTitle: "このデバイスを削除",
    pairNewDeviceHeading: "新しいデバイスを接続",
    deviceAliasPlaceholder: "デバイス名（例: VPS / 自宅PC）",
    deviceCodePlaceholder: "相手のデバイス接続コードを貼り付け",
    permissionsLabel: "許可する操作（相手から本機へ）",
    scopePresetsLabel: "プリセット",
    scopePresetWork: "仕事用PC（受信権限なし）",
    scopePresetMobile: "スマホ軽量端末",
    scopePresetOwn: "自分のフル端末",
    trustedUsersHeading: "信頼済みユーザー（公開鍵）",
    userPublicKeyPlaceholder: "相手のハイブリッド公開鍵 JSON（Ed25519 + ML-DSA-65）",
    userLabelPlaceholder: "表示名（例: Alice）",
    verifyFingerprint: "指紋を確認",
    verifiedBadge: "確認済み",
    unverifiedBadge: "未確認",
    addTrustedUser: "ユーザーを追加",
    rootUserIdLabel: "自分のユーザー指紋",
    noInboundScopes: "受信権限なし（片方向アドレスのみ）",
    pairing: "接続中…",
    addDevice: "デバイスを追加",
    scopeLabels: {
      capabilities: "デバイス能力の参照",
      client_inbox: "受信箱の閲覧と既読",
      client_chat: "チャット送受信",
      client_admin: "キャラ・記憶の管理",
      experience_pull: "最近の履歴を取得",
      notify: "通知を送信",
      file_collect: "指定ファイルを取得",
      file_receive: "ファイルを送信",
      rpc_tool: "リモート参照ツール",
      rpc_shell: "リモート書込・Shell",
    },

    backupModalTitle: "同期とバックアップ",
    meteredPromptBanner: (count, kb) =>
      `従量制ネットワークです：未送信 ${count} 件（約 ${kb} KB）`,
    dontRemindAgain: "今後は確認しない（今回の選択を記憶）",
    allowUpload: "アップロード許可",
    skipThisTime: "今回はスキップ",
    manualUploadHeading: "プロジェクト別に手動アップロード",
    pendingProjectsCount: (n) => `${n} 件待機中`,
    noPendingStreams: "未送信のローカル履歴はありません。",
    itemsCount: (n) => `${n} 件`,
    uploadSelected: (n) => `選択した項目を送信 (${n})`,
    fullBackupNow: "今すぐ全件バックアップ",
    lastFullBackup: "前回全件：",
    never: "未実行",
    meteredPolicyLabel: "従量制設定：",
    meteredPolicyNames: {
      ask: "毎回確認",
      allow: "常に許可",
      block: "スキップ",
    },
  },

  en: {
    newCharacterTitle: "New character",
    characterNamePlaceholder: "Character name…",
    createShort: "Add",
    charactersHeading: "Characters",
    noCharactersHint: "No characters yet. Click + above to create one.",
    localNode: "Local Node",
    copyHashTitle: "Copy device connection code",
    nodeOffline: "Disconnected",
    meteredNetwork: "Metered network",
    p2pOnline: "P2P online",
    localOnline: "Local online",
    pendingCount: (n) => `${n} pending`,
    syncLabel: "Sync",
    phoneGroupsHeading: "Groups",
    phoneNewGroup: "+ New group",
    phoneNoGroups: "No groups yet",
    phoneGroupBack: "Back",
    phoneGroupSettings: "Group settings",
    phonePrivacyWarning:
      "Privacy notice: group chats are open-context environments. Characters participate with their everyday memory and context, and all members can see public messages. Add the selected members to this group?",

    noCharacterSelected: "No character selected",
    toggleRightCollapse: "Hide inspector",
    toggleRightExpand: "Show inspector",
    emptyChatHint: "Start talking directly — no manual sessions needed.",
    revokedMarker: "— Revoked —",
    reasoningSummary: "Reasoning summary",
    revokeTooltip: "Revoke this item (immutable marker, hidden from future model turns)",
    revokeAction: "Revoke",
    loadOlderExperiences: "Load older experiences",
    loadingOlderExperiences: "Loading…",
    composerPlaceholder: "Message… (Enter to send, Shift+Enter for newline, drop files to attach)",
    attachFileAction: "File",
    attachFileTooltip: "Attach local file paths (or drag & drop files here)",
    dropFilesHint: "Drop to attach file paths",
    removeAttachmentTooltip: "Remove attachment",
    expandInput: "Expand",
    collapseInput: "Compact",
    stopAction: "Stop",
    sendAction: "Send",
    dismiss: "Close",

    inspectorHeader: "Character details",
    save: "Save",
    savedHint: "Saved",
    characterNameLabel: "Name",
    modelLabel: "Model",
    selectCharacterFirst: "Select or create a character on the left.",
    globalInstructions: "Global instructions",
    charCount: (n) => `${n} chars`,
    globalInstructionsPlaceholder: "Core rules and personality for this character…",
    providerSection: "Provider & API Key",
    configured: "Configured",
    notSet: "Not set",
    baseUrlLabel: "Endpoint URL",
    apiKeyLabel: "API Key",
    apiKeyKeepPlaceholder: "Leave empty to keep existing key",
    settings: "Settings",
    closeSettings: "Close settings",
    devices: "Devices & hosting",
    services: "Services & accounts",
    appearance: "Language & appearance",
    limits: "Reasoning & history limits",
    maintenance: "Maintenance",
    saveCharacter: "Save character",
    assignments: "Assignments",
    backup: "Sync & backup",
    maxStepsLabel: "Max steps (0 for unlimited)",
    maxExpsLabel: "Recent history",
    sandboxMemLabel: "Sandbox (MB)",
    bashWaitLabel: "Shell wait (ms)",
    sandboxTimeoutLabel: "Sandbox timeout (ms)",
    memoryLayersLabel: "Memory layers",
    compactAction: "Compact",
    dreamAction: "Dreaming",
    themeLabel: "Theme",
    themeLight: "Light",
    themeDark: "Dark",
    themeAuto: "Auto",
    accentLabel: "Accent",
    customAccentTitle: "Custom accent color",
    languageLabel: "Language",
    uiPluginsLabel: "UI Components / Skins",
    defaultSvgSkin: "Default",
    builtinTag: "Built-in",
    importUiPlugin: "Import UI pack…",
    saving: "Saving…",
    saveConfig: "Save settings",
    activitySpaceOf: (name) => `${name}'s Activity Space`,
    activitySpaceDefault: "Activity Space",
    pairedDevicesCount: (n) => `This device + ${n} linked`,

    activitySpaceModalTitle: (name) => `${name}'s Devices & hosting`,
    thisDeviceTag: "This device",
    noPeersHint: "No linked devices yet. Add a VPS, PC, or Mac below.",
    nodeDetailsHeading: "Node details",
    localPrefix: "Local",
    p2pReady: "P2P direct link ready",
    localOnlyMode: "Local-only mode",
    p2pNotEnabled: "P2P networking disabled",
    removeDeviceTitle: "Unlink this device",
    pairNewDeviceHeading: "Link new device",
    deviceAliasPlaceholder: "Device name (e.g. VPS / Office PC)",
    deviceCodePlaceholder: "Paste the other device's connection code",
    permissionsLabel: "Inbound permissions (peer -> this device)",
    scopePresetsLabel: "Presets",
    scopePresetWork: "Work PC (no inbound)",
    scopePresetMobile: "Phone client",
    scopePresetOwn: "My full device",
    trustedUsersHeading: "Trusted Users (Public Keys)",
    userPublicKeyPlaceholder: "Paste hybrid public key JSON (Ed25519 + ML-DSA-65)",
    userLabelPlaceholder: "Display name (e.g. Alice)",
    verifyFingerprint: "Verify fingerprint",
    verifiedBadge: "Verified",
    unverifiedBadge: "Unverified",
    addTrustedUser: "Add trusted user",
    rootUserIdLabel: "My User ID",
    noInboundScopes: "No inbound permissions (outbound only)",
    pairing: "Linking…",
    addDevice: "Link device",
    scopeLabels: {
      capabilities: "Inspect device capabilities",
      client_inbox: "Read inbox & mark read",
      client_chat: "Chat & read stream",
      client_admin: "Manage characters & memory",
      experience_pull: "Pull recent history",
      notify: "Send notifications",
      file_collect: "Collect assigned files",
      file_receive: "Send files",
      rpc_tool: "Run remote read tools",
      rpc_shell: "Run remote write & shell",
    },

    backupModalTitle: "Sync & Backup",
    meteredPromptBanner: (count, kb) =>
      `Metered network active: ${count} pending records (~${kb} KB)`,
    dontRemindAgain: "Don't ask again (remember this choice on metered networks)",
    allowUpload: "Allow upload",
    skipThisTime: "Skip for now",
    manualUploadHeading: "Manual upload by project",
    pendingProjectsCount: (n) => `${n} pending`,
    noPendingStreams: "No pending local records to upload.",
    itemsCount: (n) => `${n} items`,
    uploadSelected: (n) => `Upload selected (${n})`,
    fullBackupNow: "Full backup now",
    lastFullBackup: "Last full: ",
    never: "Never",
    meteredPolicyLabel: "Metered: ",
    meteredPolicyNames: {
      ask: "Ask every time",
      allow: "Always allow",
      block: "Skip on metered",
    },
  },
};

export function detectDefaultLocale(): Locale {
  if (typeof navigator !== "undefined") {
    const lang = navigator.language.toLowerCase();
    if (lang.startsWith("ja")) return "ja";
    if (lang.startsWith("en")) return "en";
  }
  return "zh";
}
