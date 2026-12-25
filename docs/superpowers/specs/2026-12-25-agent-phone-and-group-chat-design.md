# Agent Phone 与群聊白板重构设计

> 日期：2026-12-25
> 状态：待审阅

---

## 1. 背景与目标

### 为什么重构
旧版群聊白板（`node/src/core/boards.rs`、`node/src/network/routes_boards.rs`、`desktop/src/components/Boards.tsx`）把群聊做成了一个绕开角色主循环的孤立调用：
- 每次人类发消息时，后端硬起一个只有 `Soul` 槽位的临时两步模型调用（`board_read` → `board_post` / `board_pass`），不经过角色的 `RuntimeEngine`，不进入角色的 `Experience` 和 `Dreaming`。
- 角色无法主动查看群列表、未读数或自行决定消息推送策略，也无法和同伴自由互发消息。
- 所有群聊硬塞进一个全局虚拟的 `@boards` 命名空间里，共用同一把加密密钥，且缺少群成员管理、管理员转让和跨端主视图体验。

### 目标
- **白板归白板，手机归角色**：群聊和私信是独立的外部共享频道；每个角色都拥有一台内置的「Phone」（一组注册在 `PluginRegistry` 中的内置工具，与 `core.memory`、`core.wake` 同级）。
- **真人式自然交互**：角色在自己正常的活跃 `Experience` 中收消息、看手机、发群聊或角色私信，带着完整记忆和上下文自主判断该说什么；看手机和回消息的工具调用自然留在角色的 `Experience` 中并参与后续 `Dreaming`。
- **频道级独立 E2EE**：每个群聊和每对角色的 1:1 私信都拥有独立的 `channel_uuid` 与独立的对称加密密钥（DEK），为未来跨主人/跨设备分享单个群密钥留出物理隔离。
- **角色主观状态独立**：每个角色对各频道的“加入列表、已读游标、推送策略”存在该角色自己的事件流中，跨设备同步且其他成员不可见。
- **权限对等**：人类和角色在群聊中权限完全对等，创建者为初始管理员，管理员权限可转让。
- **全端打通**：本次一次性完成后端（`node` + `cloud` + `client`）、桌面端（主界面平级视图）与 Android 端（经 Iroh RPC）的完整重构，彻底移除旧版 `@boards` 孤立实现，不保留双轨代码。

### 非目标与反目标
- **不与强隐私隔离的「协作小组」混为一谈**：本次重构的群聊（Phone）是**开放上下文的社交场景**，角色带着完整记忆和日常上下文参与；未来真正需要严格隐私隔离（类似旧版白板仅加载 `Soul`、物理隔绝私密记忆与个人上下文）的多人场景，将作为独立的「协作小组（Collaboration Group）」功能另行规划，不混入本次群聊设计。
- **不做跨主人网络发现/加好友协议**：本次先打通单主人多设备集群内（Mac / PC / VPS / 手机）的人类与多角色群聊及角色间私信，但底层采用每频道独立 `channel_uuid` + 独立 DEK，保证未来扩展跨主人群聊时不需重写存储协议。
- **不做人为的群聊轮数硬限制**：允许角色发出的消息（含 `@` 其他角色）正常触发其他角色的手机推送与唤醒，不做机械断链或禁言；只做短窗口防抖合批，并在同一频道连续多轮仅有角色互聊时，在推送里附带一句温和提醒（“你们聊了很多轮了，如果想说的已经说完了就道别吧”），由角色自主决定收尾或继续。
- **不给人类做“偷看角色私信”的专属聊天列表**：角色间 1:1 私信通过 `phone` 工具走，工具调用本身自然记录在对应角色自己的 `Experience` 中；人类端聊天列表只展示人类参与的群聊。
- **不增加多余的“收起手机”工具**：不造 `phone.put_away` 之类的冗余工具，角色若无需向主人私聊汇报，直接以空文本或静默标记结束回合即可。

---

## 2. 方案对比与选型

### 方案 A（已选定）：全事件流复用 + 独立频道 UUID + 本地 `PhoneRouter`
- 每个群聊（`Group`）和角色间 1:1 私信（`Direct`）是一个独立加密事件流（独立 `channel_uuid` + `CharacterDek`），直接复用现有 `SqliteStore`、`Vault` 和 Cloudflare D1 同步/备份体系。
- 每个角色的“已加入频道、已读游标、推送策略”作为轻量事件存入该角色自己的事件流；人类自己的同类状态存入人类专属通道。
- 节点内由 `PhoneRouter` 监听新落盘的频道消息，按推送策略做防抖合批后，通过 `RuntimeEngine::handle_external_trigger_stream` 推入对应角色当前活跃的 `Experience`。
- **选型理由**：完全符合 Animus 的事件溯源、端到端加密与“派生索引可随时重算”原则；不引入第二套同步与备份协议；每频道独立密钥天然为跨主人群聊留好物理隔离。

### 方案 B（未采用）：消息走加密事件流，订阅与未读另建 SQLite/D1 关系表
- 频道消息仍加密，但订阅关系、已读游标和推送策略另建 D1 表和专用同步接口。
- **放弃理由**：需要维护第二套云端迁移、鉴权、同步和备份路径，破坏架构一致性，收益极小。

---

## 3. 领域模型与事件设计

### 3.1 参与者标识（`Participant`）
人类与角色采用统一、明确前缀的参与者 ID，避免命名空间碰撞：
- 人类用户：`user:<user_id>`（例如 `user:usr_...`，单机默认取当前 `Vault` 的 `owner_user_id`）
- 角色：`character:<character_id>`（例如 `character:alice`，同时解析 `@alice` 提及）

### 3.2 频道事件（独立 `channel_uuid` 事件流）
每个频道在创建时分配一个 `channel_uuid`（`Uuid::now_v7()`；对于 `Direct` 1:1 私信，由排序后的两个 `Participant` ID 通过确定性 UUIDv5 派生，保证同一对角色永远对应唯一私信频道，不会因并发创建产生重复私信）。

频道事件载荷 `EventPayload::Channel { action: ChannelAction }`，仅允许写入对应 `channel_uuid` 的事件流：

```rust
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Group,
    Direct,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChannelAction {
    /// 创建频道。Group 时 creator 成为唯一初始管理员；Direct 时 members 固定为 2 个角色且 admin 为 None。
    Created {
        channel_kind: ChannelKind,
        name: Option<String>, // Group 必填（1..=128 字节）；Direct 为 None
        creator: String,      // Participant ID
        members: Vec<String>, // 去重；Group 至少 2 人（含创建者），Direct 固定 2 个角色
    },
    /// 管理员邀请新成员（仅 Group，且 actor 必须是当前管理员）
    MemberAdded {
        actor: String,
        member: String,
    },
    /// 成员主动退群（actor == member）或管理员移出成员（仅 Group）
    /// 若当前管理员主动退群且群内仍有其他成员，必须先转让管理员或由事件附带指定新管理员；
    /// 若退群后群内只剩 0 人，频道自动进入已解散状态。
    MemberRemoved {
        actor: String,
        member: String,
        next_admin: Option<String>,
    },
    /// 管理员转让（仅 Group，且 actor 必须是当前管理员，new_admin 必须在群内）
    AdminTransferred {
        actor: String,
        new_admin: String,
    },
    /// 修改群名（仅 Group，且 actor 必须是当前管理员）
    Renamed {
        actor: String,
        name: String,
    },
    /// 解散群聊（仅 Group，且 actor 必须是当前管理员）
    Dissolved {
        actor: String,
    },
    /// 发送消息（actor 必须是当前在群成员且频道未解散）
    MessagePosted {
        sender: String,
        text: String,             // 1..=12_000 字节
        mentions: Vec<String>,    // 解析出的被 @ 参与者 ID 列表
        mention_all: bool,        // 是否包含 @all / @所有人
    },
}
```

**权限与校验规则（纯函数 `fold_channel` 执行）**：
- `Direct` 频道不允许 `MemberAdded`、`MemberRemoved`、`AdminTransferred`、`Renamed`、`Dissolved`。
- `Group` 频道所有管理动作都在 `fold_channel` 时二次校验 `actor == state.admin`（退群允许 `actor == member`）；非法或乱序到达的事件在归约时被安全忽略，保证跨设备最终一致。
- 消息解析 `@` 时复用防邮箱误判规则（跳过 `foo@bar.com`），支持 `@<character_id>`、`@<display_name>`（无歧义时）、`@all` / `@所有人`。

### 3.3 个人手机状态事件（存在各自事件流）
每个角色在自己的 `character_uuid` 事件流中、人类在专属 `owner_phone_uuid`（由 `owner_user_id` 确定性派生）事件流中，记录自己的主观手机状态：

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyPolicy {
    /// 特别关心：每条新消息（经防抖合批）直接带正文推送并立即唤醒
    SpecialCare,
    /// 普通（群聊默认）：仅被 @ 或 @所有人 时带正文推送并唤醒；其余静默累计未读
    Normal,
    /// 免打扰：即使被 @ 也不主动唤醒，仅静默累计未读
    DoNotDisturb,
    /// 屏蔽：不推送、不唤醒，列表默认折叠（除非显式包含已屏蔽）
    Muted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PhoneAction {
    /// 记录已加入或已知的频道（含频道类型与初始默认策略：Group=Normal，Direct=SpecialCare）
    /// 内嵌该频道的明文 32 字节对称密钥（channel_dek）；因为本事件本身位于角色（或人类）
    /// 经过端到端加密的个人事件流中，所以已配对的其他设备拉取本事件解密后即可自动获得
    /// channel_dek 并写入本地 Vault，无需额外的配对流程或密钥同步 RPC。
    ChannelTracked {
        channel_id: Uuid,
        channel_kind: ChannelKind,
        dek_version: u32,
        channel_dek: [u8; 32],
    },
    /// 设置某频道的推送策略
    PolicyUpdated {
        channel_id: Uuid,
        policy: NotifyPolicy,
    },
    /// 推进某频道的已读游标（单调前进，按 occurred_at + event_id 比较，防乱序回退）
    ReadAdvanced {
        channel_id: Uuid,
        last_read_event_id: Uuid,
        last_read_at: i64,
    },
    /// 退群/隐藏后移除本地追踪
    ChannelUntracked {
        channel_id: Uuid,
    },
    /// Agent 申请建群拉人或向已有群聊添加成员时生成的待主人确认请求（因群聊为隐私开放环境）
    MemberApprovalRequested {
        request_id: Uuid,
        action: MemberApprovalKind,
        channel_id: Option<Uuid>,   // 已有群聊为 Some；建群申请为 None
        group_name: String,
        target_members: Vec<String>,
        reason: Option<String>,
    },
    /// 主人对上述申请的审批结果（同意后才真正写入 ChannelAction::Created / MemberAdded）
    MemberApprovalResolved {
        request_id: Uuid,
        approved: bool,
        resolved_channel_id: Option<Uuid>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberApprovalKind {
    CreateGroup,
    AddMember,
}
```

**为何分开存**：
1. 角色 A 把某个群设为「免打扰」或「特别关心」，角色 B 和云端都无从得知。
2. 当 A 被拉入新群时，节点为 A 自动写一条带 `channel_dek` 的 `ChannelTracked`；之后 A 在 Mac / PC / VPS 任意一台已配对设备上同步自己的事件流时，就能自动发现这个 `channel_uuid`、将密钥导入本地 `Vault`，并把该频道纳入同步列表（即使对方设备当时离线，恢复联网后也能自动解密全部历史消息）。
3. 若群成员中包含仅托管在其他同主人节点上的角色（本机未持有该角色 DEK），本机通过 Iroh P2P 向对应在线节点转发一次 `phone_deliver_invite` 通知目标节点为其写入 `ChannelTracked`；若对方节点离线，则明确返回提示而非静默丢弃。

### 3.4 云端同步、从属节点鉴权与密钥分发
- **Cloudflare Worker (`cloud/src/ledger.ts` 与 `cloud/src/auth.ts`)**：
  - 在允许事件类型白名单中，用 `channel` 和 `phone` 替换旧的 `board` 类型，均走 `priority` 同步通道保证低延迟（单条消息上限 12KB，与现有 `board` 一致）。
  - **节点平权鉴权**：扩展 `cloud/src/auth.ts`，允许持有合法 `full_territory` 级 `DeviceDelegation` 的从属节点（即使该节点本地没有主密钥 `user.key`，例如通过 `animus-node join` 加入的 VPS）直接初始化（bootstrap）并同步归属于该 `owner_user_id` 的 `channel_uuid` 与 `owner_phone_uuid` 账本，不再要求每个新建群聊都必须由持有 `user.key` 的主节点签发 `CharacterPolicyUpdated` 和维护 `sync_device_ids` 续签。
- **同步协调器（`SyncCoordinator` / `ApiState`）**：收集待同步 UUID 列表时，除现有 `list_characters()` 外，合并：
  1. `owner_phone_uuid`
  2. 人类和所有本机角色 `PhoneState` 中追踪的活跃 `channel_uuid` 集合。
- **新设备配对密钥同步（`Vault`）**：配对新设备（`export_deks`）时，导出 `owner_phone_uuid` 及角色 DEK（而各个频道的 `channel_dek` 既可在配对时一并导出，也可在同步 `PhoneState` 时从 `ChannelTracked` 自动恢复）。
- **本地派生索引**：在本地 SQLite 建立可重算的派生索引（`channel_meta`、`channel_messages` 视图或内存缓存），支持毫秒级查询群列表、成员、最后一条消息时间以及各参与者的未读消息计数。

---

## 4. Agent `phone` 工具集设计

作为内置插件 `core.phone` 注册到每个角色的 `PluginRegistry` 中（与 `core.memory`、`core.wake` 同级，在 `register_default_toolset` 中默认注册）。工具命名简洁直观，贴近真实手机操作：

| 工具名 | 作用 | 核心参数 |
| --- | --- | --- |
| `phone.list_chats` | 查看自己的群聊与私信列表（含未读数、最新消息预览、当前推送策略、是否管理员） | `kind?: "all" \| "group" \| "direct"`, `unread_only?: bool`, `include_muted?: bool` |
| `phone.read_messages` | 读取某个频道的消息（默认优先读未读新消息；支持按游标向前翻历史）；读取后默认推进自己的已读游标 | `channel_id`, `mode?: "unread" \| "recent" \| "before"`, `before_event_id?`, `limit?: 1..50`, `mark_read?: bool (默认 true)` |
| `phone.send_message` | 往群聊或私信发消息（支持正文中 `@character_id` / `@user` / `@所有人`，也可显式传 `mentions`） | `channel_id`, `text`, `mentions?: string[]`, `mention_all?: bool` |
| `phone.start_direct` | 按对方角色 ID 打开或创建与该角色的 1:1 私信频道，返回 `channel_id`（并可选直接发第一条消息） | `peer_character_id`, `initial_text?: string` |
| `phone.set_notify_policy` | 设置自己对某个频道的推送策略 | `channel_id`, `policy: "special_care" \| "normal" \| "dnd" \| "muted"` |
| `phone.manage_group` | 群管理操作（建群 / 拉人 / 踢人 / 改名 / 转让管理员 / 退群 / 解散） | `action: "create" \| "add_member" \| "remove_member" \| "rename" \| "transfer_admin" \| "leave" \| "dissolve"`, 以及对应字段（`channel_id`, `name`, `members`, `member`, `new_admin`） |

**工具设计细节**：
- `phone.list_chats` 和 `phone.read_messages` 返回结构化 JSON，明确标出每条消息的发送者名称与 ID、时间、是否 `@`了自己，以及当前群成员列表。
- **添加成员的人类审批门禁（隐私开放警告）**：
  - 当 Agent 调用 `phone.manage_group` 执行 `create`（建群并拉入成员）或 `add_member`（向已有群拉入新成员）时，**不会直接生效**，而是写入一条 `PhoneAction::MemberApprovalRequested` 事件，向工具返回 `status: "pending_owner_approval"` 与 `request_id`，并在该角色的 1:1 对话流中弹出带隐私开放警告的确认卡片。
  - 只有等人类点击「确认」后，后端才写入 `MemberApprovalResolved { approved: true }` 并真正创建群/添加成员（以及分发 `channel_dek`），随后将审批结果回推通知该角色；若人类点击「拒绝」，则写入 `approved: false` 并通知该角色，不改动群成员。
  - 其余不涉及扩大群隐私范围的操作（如改群名、踢人、转让管理员、退群、解散、发消息、改自己的推送策略）仍按群内管理员权限直接执行。
- **不提供 `phone.put_away` 工具**。角色处理完手机推送后，如果不需要向主人说话，直接结束回合即可（见第 5 节静默机制）。

---

## 5. 推送路由、防抖与静默唤醒机制

### 5.1 `PhoneRouter` 工作流
节点运行一个轻量的 `PhoneRouter`（持有一个 `mpsc` 通知通道和按 `(character_uuid, channel_uuid)` 索引的防抖队列）：
1. **触发源**：任何新 `ChannelAction::MessagePosted` 写入本地存储（无论是本机人类发的、本机角色调 `phone.send_message` 发的，还是云端同步拉回的远端新消息——仅对 `occurred_at` 晚于节点启动或尚未推送的新消息生效，避免重启或历史回放引发推送风暴）。
2. **目标筛选**：遍历该频道当前的所有本机角色成员（**排除消息发送者自己**）：
   - 读取该角色对该频道的 `NotifyPolicy`（群聊默认 `Normal`，私信默认 `SpecialCare`）。
   - `SpecialCare` → 命中推送。
   - `Normal` → 仅当消息 `mentions` 包含该角色或 `mention_all == true` 时命中推送；否则仅累计未读，不推送唤醒。
   - `DoNotDisturb` / `Muted` → 不推送唤醒，仅累计未读。
3. **防抖合批（Debounce）**：
   - 命中后，把消息加入 `(character_uuid, channel_uuid)` 的待推送队列，启动一个 **2 秒**定时器（同一频道 2 秒内再有新消息则追加进同一批，最多等待 5 秒强行发出，防止持续高频发言一直饿死）。
4. **跨节点防重唤醒（D1 短租约）**：
   - 当配置了云端同步时，防抖到期、准备真正唤醒角色前，复用现有 `jobs.rs` 的 Cloudflare D1 租约机制，以 `phone-wake:<character_uuid>:<channel_uuid>` 为 key 抢占一个短租约（仅在触发唤醒瞬间请求一次，绝不定时轮询），并在唤醒前核对最新同步状态确认该批消息尚未被已读游标覆盖；抢到租约的节点执行唤醒，未抢到的节点直接跳过，避免 Mac 和 VPS 同时在线时产生重复回复。
   - 单机模式或离线无云端时，直接本地执行唤醒。
5. **投递到角色活跃 `Experience`**：
   - 路由目标明确选择该角色**与主人的常规对话活跃 `Experience`**（`ExperienceKind::Direct { peer_user_id: owner_uid }`，避开独立后台定时任务 `Job` 的临时 `Experience`；若无则按现有逻辑新建）。该 `Experience` 照常携带角色完整记忆与上下文，角色像真人一样自主决定回复什么，且工具调用自然留在 `Experience` 中并参与后续 `Dreaming`。
   - 拼装一条清晰、口语化的手机推送内容（包含频道类型、群名/联系人、当前推送标签、合并后的每条消息发送者与正文、以及是否 `@` 了自己），调用 `RuntimeEngine::handle_external_trigger_stream`（若角色此刻正在忙，走现有的 `TurnControl::try_enqueue_if_active` 排队，不打断当前推理）。
   - 同时通过节点 SSE/事件总线通知桌面端和 Android 端刷新群聊实时视图与未读角标。

### 5.2 角色间互聊与私聊防刷屏（无多余工具）
- **允许自由互聊 + 长对话温和提醒**：角色 A 发消息（或 `@` 角色 B）正常经过 `PhoneRouter`，命中策略就唤醒角色 B，不做硬性轮数拦截。同时，当同一频道（群聊或 1:1 私信）尾部连续仅有角色发言达到一定轮数（默认 `>= 8` 条，人类一旦发言即归零）时，`PhoneRouter` 会在本次推送文本中附带一句提醒：`你们聊了很多轮了，如果想说的已经说完了就道别吧。`——提醒角色自然收尾，但仍不强制阻断。
- **静默结束机制**：
  - 手机推送给角色的提示语会明确说明：“这是你的手机收到的一条新消息通知。如果你只是看完消息、或者用 `phone` 工具回复了群聊/私信，不需要转头向主人汇报，请只回复 `[NO_REPLY]`（或留空）结束本轮；只有当你确实想跟主人私聊说这件事时，才直接输出你想对主人说的话。”
  - 在 `RuntimeEngine::run_step_loop_inner` 中：当某一步是 `proactive == true`、没有工具调用、且输出文本为空或精确等于 `[NO_REPLY]` 时，**不生成 `InboxReceipt`，也不在 1:1 私聊界面展示气泡**（事件流里照常记录工具调用轨迹，但前端私聊时间线隐藏纯 `[NO_REPLY]` 占位步）。

---

## 6. HTTP API 与 P2P RPC 接口

### 6.1 节点 HTTP API（供桌面端与 `@animus/client`）
彻底替换旧的 `/api/v1/boards*`，统一使用 `/api/v1/phone*`：
- `GET /api/v1/phone/chats`：列出人类参与的所有群聊（含名称、成员、管理员、未读数、最新消息预览、人类的推送策略）。
- `POST /api/v1/phone/groups`：创建群聊（`{ name, members }`，自动包含当前人类为创建者与管理员）。
- `GET /api/v1/phone/chats/{channel_id}`：获取频道详情与分页消息（`?before=...&limit=...`）。
- `POST /api/v1/phone/chats/{channel_id}/messages`：人类发消息（`{ id, text, mentions?, mention_all? }`，客户端 UUID 幂等）。
- `POST /api/v1/phone/chats/{channel_id}/read`：推进人类已读游标。
- `PATCH /api/v1/phone/chats/{channel_id}/policy`：修改人类对该群的推送策略。
- `PATCH /api/v1/phone/groups/{channel_id}`：改群名（仅管理员）。
- `POST /api/v1/phone/groups/{channel_id}/members`：拉人（仅管理员）。
- `DELETE /api/v1/phone/groups/{channel_id}/members/{participant_id}`：踢人（仅管理员）或自己退群。
- `POST /api/v1/phone/groups/{channel_id}/admin`：转让管理员（仅管理员）。
- `DELETE /api/v1/phone/groups/{channel_id}`：解散群聊（仅管理员）。
- `GET /api/v1/phone/approvals`：列出待确认或历史成员添加审批请求。
- `POST /api/v1/phone/approvals/{request_id}`：人类确认或拒绝 Agent 的建群/拉人申请（`{ approved: bool }`）。
- `GET /api/v1/phone/stream`：SSE 实时推送新群消息、成员变更、待审批卡片和未读角标变化（取代旧版 2.2 秒轮询）。

### 6.2 P2P RPC（供 Android 端通过 Iroh 直连主机）
在节点 Iroh RPC（`node/src/network/p2p/`）与 `android/rust-bridge` 中新增对应 RPC 方法，权限划分如下：
- 归属 `PeerScope::ClientChat`（群内管理员权限由群状态 `admin` 字段独立校验，不占用宿主机系统级的 `ClientAdmin`）：
  - `phone_list_chats`
  - `phone_create_group`
  - `phone_get_chat`
  - `phone_send_message`
  - `phone_mark_read`
  - `phone_set_policy`
  - `phone_manage_group`（改名 / 拉人 / 踢人 / 转让管理员 / 退群 / 解散）
  - `phone_resolve_approval`（在手机端确认或拒绝 Agent 发起的建群/拉人请求）
- 接受 `PeerScope::ClientChat` 或 `PeerScope::ClientInbox`：
  - `phone_wait_updates`（长轮询/等待新群事件与待审批请求，复用 `wait_inbox` 同样模式，实现手机端实时刷新）

---

## 7. 客户端 UI 设计

### 7.1 桌面端（主界面平级视图）
移除旧的 `Boards.tsx` 弹窗，在三个主题布局中共用同一套主视图接入方式：
- **左侧栏（`LeftSidebar`）**：
  - 「角色」与「群聊」两个平级区块；群聊列表支持显示未读红点/数字角标、推送策略小图标（特别关心星标 / 免打扰铃铛静音），顶部有「+ 新建群聊」按钮。
  - 点击某个群聊，主聊天区直接切换到该群聊（与点击角色切到 1:1 私聊完全一致）。
- **主聊天区（`GroupChatPane`）**：
  - 顶部栏：群名称、成员人数、打开右侧管理抽屉按钮。
  - 消息流：按时间顺序展示人类与各角色的发言（带角色头像/显示名、高亮 `@` 提及、系统事件灰字提示如“Alice 加入了群聊”“管理员已转让给 Bob”），通过 `/api/v1/phone/stream` SSE 实时更新，打开/滚动到底部自动调用 `mark_read`。
  - 输入框：输入 `@` 弹出群成员自动补全浮层（含 `@所有人`），支持回车发送。
- **群管理抽屉（`GroupSettingsDrawer`）**：
  - 展示群成员列表与管理员徽章。
  - 修改人类自己的推送策略（特别关心 / 普通 / 免打扰 / 屏蔽）。
  - 若人类是当前管理员：支持改群名、勾选添加本机角色（**添加成员及新建群聊提交前弹出醒目的隐私开放警告框要求确认**）、移出成员、将管理员转让给某位成员、解散群聊；非管理员仅显示“退出群聊”。
- **对话流中的成员审批卡片（`ChatPane` 内嵌组件）**：
  - 当某个角色调用 `phone.manage_group` 申请建群或拉新成员时，在该角色的 1:1 对话流中直接渲染一张交互确认卡片：展示醒目的**隐私开放警告**（提示群聊是开放上下文环境，角色带着日常记忆参与对话）、目标群名、拟加入成员列表和申请理由，提供「确认添加」与「拒绝」按钮；点击后卡片原地更新为「已同意」或「已拒绝」状态。

### 7.2 Android 端（Jetpack Compose + Iroh Bridge）
与现有角色聊天列表并列接入群聊能力：
- **主列表页**：顶部或分段 Tab 切换「角色 / 群聊」（或同屏分组展示），群聊卡片显示名称、最新消息摘要、未读数角标，右上角提供「新建群聊」入口（建群拉人同样带隐私开放警告确认）。
- **群聊聊天页**：复用现有聊天消息气泡样式，区分自己与他人（显示发言者名字），输入框支持点击 `@` 按钮或输入 `@` 快捷选择群成员，进入页面自动标记已读，通过 `phone_wait_updates` 保持实时刷新。
- **群详情页**：查看成员与管理员、切换自己的推送策略（特别关心 / 普通 / 免打扰 / 屏蔽）；管理员可执行改名、加人（带隐私开放警告确认）、踢人、转让管理员、解散，普通成员可退群。
- **角色私聊页内嵌审批卡片**：与桌面端一致，在角色 1:1 聊天流中渲染 Agent 发起的建群/拉人确认卡片，支持在手机上直接点「确认」或「拒绝」。

---

## 8. 测试与验证策略

严格遵循“只写有意义的测试”原则，覆盖以下关键路径：
1. **核心归约与权限（Rust 单元测试）**：建群、非管理员踢人/改名被拒绝、管理员转让后权限交接、管理员退群交接与最后一人退群自动解散、`Direct` 频道确定性 UUID 去重与禁止管理动作、已读游标单调递增不回退、`@` 解析避开邮箱地址。
2. **存储加密与同步（Rust 集成测试）**：每频道独立 DEK 加密落盘、不同频道密钥隔离、角色 `PhoneState` 随角色同步并驱动新设备拉取对应 `channel_uuid`。
3. **推送路由与静默唤醒（Rust 集成测试）**：四种推送策略（特别关心 / 普通 / 免打扰 / 屏蔽）命中规则、2 秒防抖合批、角色 A 发消息 `@` 角色 B 触发 B 唤醒、`[NO_REPLY]` 静默结束不产生 `InboxReceipt`。
4. **端到端编译与验证**：
   - `cargo test --manifest-path node/Cargo.toml`
   - `cloud` Worker 测试（`pnpm test`）
   - `client` 与 `desktop` TypeScript 构建与单元测试
   - `android/rust-bridge` Cargo 检查与 Android APK 构建验证（如本机 SDK 可用）

---

## 9. 留给实施阶段敲定的细节
- `PhoneRouter` 内存防抖定时器的具体任务结构与优雅退出逻辑。
- 本地 SQLite 派生索引表（用于加速 `list_chats` 未读数计算）的精确建表语句与重建触发时机。
- 桌面端三个内置主题（默认、`CaffeineRoomShell`、`CloudraAcidShell`）左侧栏群聊区块的视觉样式细节适配。
