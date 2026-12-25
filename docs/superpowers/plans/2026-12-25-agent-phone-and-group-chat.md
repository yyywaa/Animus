# Agent Phone 与群聊白板重构 Implementation Plan（详细执行手册）

> **For agentic workers:** 按 Task 1 → Task 9 的顺序逐个完成。每完成一个 Task 必须先跑通该 Task 的全部验证命令并提交一个独立 commit，再进入下一个 Task。不要跳过测试，不要自行修改本计划中已锁定的字段名、枚举值、路由路径和 JSON 契约。

**Goal:** 彻底移除旧版孤立的 `@boards` 群聊实现，为每个角色构建内置 `core.phone` 工具集、每频道独立 E2EE 加密事件流、防抖推送路由器（`PhoneRouter`）与人类审批门禁，并一次性完成后端（`node` + `cloud` + `client`）、桌面端主界面视图与 Android 端接入。

**Architecture:**
- 每个群聊（`Group`）和每对角色的 1:1 私信（`Direct`）是一个独立的 `channel_uuid` 加密事件流，各自生成 32 字节对称密钥（DEK），复用现有 `SqliteStore`、`Vault` 和 Cloudflare D1 同步协议。
- 每个角色在自己的 `character_uuid` 事件流、人类在专属 `owner_phone_uuid` 事件流中，通过 `EventPayload::Phone` 记录自己的追踪频道列表（内嵌 `channel_dek` 供已配对设备自动解密）、已读游标、推送策略与成员审批请求。
- 节点内 `PhoneRouter` 监听新落盘（本地或同步拉回）的 `MessagePosted`，按四档推送策略做 2 秒防抖合批，云端模式下用 D1 短租约防多节点重复唤醒，再通过 `RuntimeEngine::handle_external_trigger_stream` 推入角色与主人的常规对话活跃 `Experience`。

**Tech Stack:** Rust (`tokio`, `axum`, `rusqlite`/SQLCipher, `iroh`, `uuid`), Cloudflare Workers TypeScript (`vitest`), TypeScript/React/Electron (`vite`, `tailwindcss`), Kotlin/Jetpack Compose (`IrohBridge.nativeClientCall`).

**Spec:** [2026-12-25-agent-phone-and-group-chat-design.md](file:///Users/cloudrayyy/Desktop/Projects/Animus/docs/superpowers/specs/2026-12-25-agent-phone-and-group-chat-design.md)

---

## Global Constraints（全局红线，每一步都必须遵守）

1. **禁止双轨代码**：必须彻底删除 `node/src/core/boards.rs`、`node/src/network/routes_boards.rs`、`desktop/src/components/Boards.tsx` 以及 `EventPayload::Board`、`"board"` 事件类型和 `@boards` 常量。
2. **不要造 `phone.put_away` 工具**：`core.phone` 只有 6 个工具，静默结束回合靠空文本或精确 `[NO_REPLY]` 标记。
3. **禁止角色互聊硬轮数上限（改为温和提醒）**：角色发出的消息（含 `@` 其他角色）正常触发 `PhoneRouter`，只用 2 秒防抖（最大等待 5 秒）合批，不加硬截断；当同一频道尾部连续仅有角色发言 `>= 8` 条时，在推送正文末尾插入提醒：“你们聊了很多轮了，如果想说的已经说完了就道别吧。”（人类发言后归零，仍不阻断）。
4. **禁止对 Cloudflare D1 做定时轮询**：D1 短租约只在防抖到期、真正准备唤醒角色的瞬间调用一次 `acquire_lease_with_watchdog`。
5. **人类聊天列表隔离角色私信**：`GET /api/v1/phone/chats` 和 `phone_list_chats` 只返回人类作为成员的 `Group` 频道，绝不返回两个角色之间的 `Direct` 频道。
6. **添加成员门禁与警告**：
   - Agent 调 `phone.manage_group` 执行 `create` 或 `add_member` 时，**不得直接修改群状态**，必须写 `PhoneAction::MemberApprovalRequested` 并返回 `pending_owner_approval`，等人类在对话流审批卡片点确认后才真正执行。
   - 人类在桌面端或 Android 端主动建群或添加成员时，提交前必须弹出醒目的隐私开放警告确认。
7. **字段校验长度**：群名 `1..=128` 字节（非空白）；消息正文 `1..=12_000` 字节（非空白）。
8. **纯函数与副作用分离**：所有事件归约（`fold_channel`、`fold_phone_state`）和 `@` 解析必须放在 `node/src/core/phone.rs`，禁止在 `core/` 里做数据库或网络 I/O。
9. **Android 复用现有 JNI 通道**：`android/app/src/main/java/dev/animus/android/IrohBridge.kt` 已有通用的 `nativeClientCall(peerEndpointId, directAddr, action, payloadJson)`，Android 端全部 `phone_*` RPC 直接复用它，**不要在 `android/rust-bridge/src/lib.rs` 里重复添加新的 JNI 函数**。

---

## Review Focus（必须用测试钉死的 5 类边界情况）

1. **乱序或重复事件**：早于当前已读游标的 `ReadAdvanced` 不能让已读游标回退；相同 `event_id` 的 `MessagePosted` 或重复提交的 `MemberApprovalResolved` 必须幂等。
2. **管理员退群交接与 0 人解散**：管理员退群时若群内还有其他人但未传 `next_admin`，必须拒绝；传了合法 `next_admin` 时移交管理员；最后一人退群后频道自动变为 `dissolved == true`。
3. **重启与历史同步防风暴**：`occurred_at < router_started_at` 的历史消息绝不触发 `PhoneRouter` 唤醒。
4. **审批卡片并发点击幂等**：同一 `request_id` 的审批被桌面和手机先后提交时，第二次必须返回 `409 Conflict` / 错误，绝不重复建群或重复加人。
5. **邮箱 `@` 防误判**：`"Mail alice@example.com, ping @alice and @所有人"` 只识别出 `character:alice` 且 `mention_all == true`，不把 `example` 当成成员。

---

## Task 1: 纯核心领域模型、UUID 派生与事件归约 (`node/src/core/phone.rs`)

**Files:**
- Create: `node/src/core/phone.rs`
- Delete: `node/src/core/boards.rs`
- Modify: `node/src/core/mod.rs`
- Modify: `node/src/core/event.rs`（原 `Board` 相关行号约 L91-L96、L746-L749、L990、L1010、L1028）
- Modify: `node/src/core/error.rs`（或 `CoreError` 所在文件，将 `InvalidBoard` 替换为 `InvalidChannel` / `InvalidPhoneAction`）
- Modify: `node/src/storage/sqlite.rs`（原 `EventPayload::Board` 行号约 L1419）

**Exact Types & Signatures（直接照此定义，不要改字段名或 serde 标签）:**

```rust
// node/src/core/phone.rs
use std::collections::{BTreeMap, BTreeSet};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use super::{CoreError, EventEnvelope, EventPayload};

/// UUIDv5 命名空间常量，用于确定性派生 owner_phone_uuid 与 direct_channel_uuid
const OWNER_PHONE_NS: Uuid = Uuid::from_u128(0x9f3b_72a1_4c5e_4d8b_a102_3f9c_81e4_0001);
const DIRECT_CHANNEL_NS: Uuid = Uuid::from_u128(0x9f3b_72a1_4c5e_4d8b_a102_3f9c_81e4_0002);

pub fn participant_user(user_id: &str) -> String {
    format!("user:{user_id}")
}

pub fn participant_character(character_id: &str) -> String {
    format!("character:{character_id}")
}

pub fn owner_phone_uuid(owner_user_id: &str) -> Uuid {
    Uuid::new_v5(&OWNER_PHONE_NS, owner_user_id.as_bytes())
}

/// 与参数顺序无关：direct_channel_uuid(a, b) == direct_channel_uuid(b, a)
pub fn direct_channel_uuid(a: &str, b: &str) -> Uuid {
    let (first, second) = if a <= b { (a, b) } else { (b, a) };
    let key = format!("{first}\0{second}");
    Uuid::new_v5(&DIRECT_CHANNEL_NS, key.as_bytes())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Group,
    Direct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyPolicy {
    SpecialCare,
    Normal,
    DoNotDisturb,
    Muted,
}

impl NotifyPolicy {
    pub fn default_for(kind: ChannelKind) -> Self {
        match kind {
            ChannelKind::Group => Self::Normal,
            ChannelKind::Direct => Self::SpecialCare,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberApprovalKind {
    CreateGroup,
    AddMember,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChannelAction {
    Created {
        channel_kind: ChannelKind,
        name: Option<String>,
        creator: String,
        members: Vec<String>,
    },
    MemberAdded {
        actor: String,
        member: String,
    },
    MemberRemoved {
        actor: String,
        member: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_admin: Option<String>,
    },
    AdminTransferred {
        actor: String,
        new_admin: String,
    },
    Renamed {
        actor: String,
        name: String,
    },
    Dissolved {
        actor: String,
    },
    MessagePosted {
        sender: String,
        text: String,
        #[serde(default)]
        mentions: Vec<String>,
        #[serde(default)]
        mention_all: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PhoneAction {
    ChannelTracked {
        channel_id: Uuid,
        channel_kind: ChannelKind,
        dek_version: u32,
        channel_dek: [u8; 32],
    },
    PolicyUpdated {
        channel_id: Uuid,
        policy: NotifyPolicy,
    },
    ReadAdvanced {
        channel_id: Uuid,
        last_read_event_id: Uuid,
        last_read_at: i64,
    },
    ChannelUntracked {
        channel_id: Uuid,
    },
    MemberApprovalRequested {
        request_id: Uuid,
        action: MemberApprovalKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<Uuid>,
        group_name: String,
        target_members: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    MemberApprovalResolved {
        request_id: Uuid,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved_channel_id: Option<Uuid>,
    },
}
```

**State Structs & Pure Functions to Implement:**
- `ChannelMessage { event_id: Uuid, occurred_at: i64, sender: String, text: String, mentions: Vec<String>, mention_all: bool }`
- `ChannelTimelineEntry`: 枚举 `Message(ChannelMessage)` 或 `System { event_id: Uuid, occurred_at: i64, text: String }`（记录加人、退群、改名、转让管理员、解散等系统灰字提示）。
- `ChannelState { id: Uuid, kind: ChannelKind, name: Option<String>, admin: Option<String>, members: Vec<String>, dissolved: bool, messages: Vec<ChannelMessage>, timeline: Vec<ChannelTimelineEntry>, updated_at: i64 }`
- `TrackedChannel { channel_id: Uuid, channel_kind: ChannelKind, policy: NotifyPolicy, last_read_event_id: Option<Uuid>, last_read_at: i64 }`
- `ApprovalStatus { Pending, Approved, Rejected }`
- `FoldedApproval { request_id: Uuid, requester_character_uuid: Uuid, action: MemberApprovalKind, channel_id: Option<Uuid>, group_name: String, target_members: Vec<String>, reason: Option<String>, created_at: i64, status: ApprovalStatus, resolved_channel_id: Option<Uuid> }`
- `PhoneState { tracked: BTreeMap<Uuid, TrackedChannel>, approvals: BTreeMap<Uuid, FoldedApproval> }`
- `pub fn parse_mentions(text: &str, members: &[String], display_names: &BTreeMap<String, String>) -> (Vec<String>, bool)`
  - 扫描 `@`：若 `@` 前一个字符是 ASCII 字母、数字或 `_`，跳过（防 `alice@example.com`）。
  - 提取 `@` 后连续的 token（支持中文“所有人”及 `[a-zA-Z0-9_-]`）：
    - `all`（忽略大小写）或 `所有人` → `mention_all = true`。
    - 若 `character:<token>` 在 `members` 中 → 加入 `mentions`。
    - 若 `display_names` 中唯一匹配某个成员的显示名 → 加入 `mentions`。
  - 返回去重、按 `members` 顺序排列的 `mentions` 和 `mention_all`。
- `pub fn fold_channel(channel_id: Uuid, events: &[EventEnvelope]) -> Option<ChannelState>`
  - 只处理 `event.character_uuid == channel_id` 且 `EventPayload::Channel { action }`，按 `event.event_id` 去重。
  - `Created`：初始化 `ChannelState`（`Group` 时 `admin = Some(creator)`，`Direct` 时 `admin = None`）。
  - `MemberAdded`：仅 `Group && !dissolved && admin == Some(actor)` 且 `member` 未在群内时加入。
  - `MemberRemoved`：仅 `Group && !dissolved && members.contains(member)` 且 `(actor == member || admin == Some(actor))`。
    - 如果被移除者是当前 `admin`：移除后若还有其他成员，则必须满足 `next_admin` 为 `Some(n)` 且 `n` 在剩余成员中，否则忽略该非法事件；若剩余成员为空，则 `admin = None` 且 `dissolved = true`。
  - `AdminTransferred`：仅 `Group && !dissolved && admin == Some(actor)` 且 `members.contains(new_admin)` 时更新 `admin`。
  - `Renamed`：仅 `Group && !dissolved && admin == Some(actor)` 时更新 `name`。
  - `Dissolved`：仅 `Group && !dissolved && admin == Some(actor)` 时设 `dissolved = true`。
  - `MessagePosted`：仅 `!dissolved && members.contains(sender)` 时追加到 `messages` 和 `timeline`。
- `pub fn fold_phone_state(owner_stream_uuid: Uuid, events: &[EventEnvelope]) -> PhoneState`
  - 只处理 `event.character_uuid == owner_stream_uuid` 且 `EventPayload::Phone { action }`，按 `event.event_id` 去重。
  - `ReadAdvanced`：只有当 `(last_read_at, last_read_event_id) > (cur.last_read_at, cur.last_read_event_id)` 时才更新（单调不回退）。
  - `MemberApprovalResolved`：只有当前状态为 `Pending` 时才更新为 `Approved` / `Rejected`（幂等）。

**Steps:**
- [ ] **Step 1:** 创建 `node/src/core/phone.rs`，先写入 4 个单元测试：`direct_channel_uuid_is_order_independent`、`fold_channel_enforces_admin_transfer_leave_and_dissolve`、`parse_mentions_ignores_emails_and_detects_all`、`fold_phone_state_monotonic_read_and_approval_lifecycle`。
- [ ] **Step 2:** 运行 `cargo test --manifest-path node/Cargo.toml core::phone` 确认编译失败（模块尚未接入）。
- [ ] **Step 3:** 实现 `node/src/core/phone.rs` 全部类型和函数；删除 `node/src/core/boards.rs`；修改 `node/src/core/mod.rs`、`node/src/core/event.rs`（替换 `EventPayload::Board` 为 `EventPayload::Channel` 和 `EventPayload::Phone`，删除 L91-L96 旧 `@boards` 校验，在 `validate()` / `sync_channel()` / `experience_id()` 中补齐新分支）和 `node/src/storage/sqlite.rs`（L1419 映射 `"channel"` 与 `"phone"`）。
  - **注意**：此时旧的 `node/src/network/routes_boards.rs` 会因引用 `boards` 编不过，请顺手先在 `node/src/network/mod.rs` 注释掉 `routes_boards` 并删除 `routes_boards.rs`（Task 6 会放入 `routes_phone.rs`），确保整个 `node` crate 保持可编译。
- [ ] **Step 4:** 运行 `cargo test --manifest-path node/Cargo.toml core::phone` 确认全部通过。
- [ ] **Step 5:** 提交：
  ```bash
  git add node/src/core/ node/src/storage/sqlite.rs node/src/network/
  git commit -m "feat(core): replace legacy boards with channel and phone domain models"
  ```

---

## Task 2: 云端 Worker 白名单与从属节点频道鉴权 (`cloud/`)

**Files:**
- Modify: `cloud/src/ledger.ts`（L26-L44 `EVENT_CHANNEL_MAP`）
- Modify: `cloud/src/auth.ts`（L875-L915 `authenticateCloudRequest` 的 unknown character bootstrap 分支，以及已存在 character 的校验分支）
- Modify: `cloud/tests/ledger.test.ts`
- Modify: `cloud/tests/auth.test.ts`

**Implementation Details:**
1. **`cloud/src/ledger.ts`**：
   - 删除 `board: "priority",`
   - 新增：
     ```ts
     channel: "priority",
     phone: "priority",
     ```
2. **`cloud/src/auth.ts`**：
   - 背景：当前 `authenticateCloudRequest` 在 D1 中查不到 `characterUuid` 的策略记录时，强制要求首条事件是主密钥签名的 `CharacterPolicyUpdated(base_revision=0)`。这会导致没有 `user.key` 的从属节点（如 `animus-node join` 加入的 VPS）无法创建新群聊或同步新 `channel_uuid` / `owner_phone_uuid`。
   - 改动：
     - 新增辅助函数 `isChannelOrPhoneOnlySync(bodyBytes: Uint8Array): boolean`：解析 sync 请求 JSON，检查 `pending_events` 非空且每条事件的 `event_type` 都是 `"channel"` 或 `"phone"`（或者 `pending_events` 为空但请求携带了 `X-Animus-Ledger-Scope: channel` / `phone` 声明头）。
     - 在 `authenticateCloudRequest` 中，当 `characterUuid` 尚未在 `character_auth_claims` 登记时：
       - 若原 `verifyOwnerPolicyHeadSync` 成功 → 走原有逻辑不变。
       - 否则，若 `headerDelegationJson` 存在且验签通过、该 `DeviceDelegation` 属于 `full_territory` 权限、且 `isChannelOrPhoneOnlySync` 为真 → 自动在 D1 为该 `characterUuid` 登记一条 `owner_user_id = delegation.owner_user_id`、`scope = "phone_channel"` 的记录并放行本次请求！
     - 当 `characterUuid` 已登记为 `scope = "phone_channel"` 时：只要调用方持有同一个 `owner_user_id` 签发的有效 `full_territory` `DeviceDelegation`，即直接放行读写，**不**要求逐台维护 `sync_device_ids`；若 `owner_user_id` 不同或权限不是 `full_territory`（例如 `client_only`），返回 403 `forbid("channel_scope_forbidden")`。
   - **Pitfall**：如果 D1 `character_auth_claims` 表没有 `scope` 列，检查 `cloud/migrations/` 里的建表语句；优先用最小改动（新增一个轻量迁移 `0006_phone_channel_owners.sql` 建表 `phone_channel_owners(channel_uuid TEXT PRIMARY KEY, owner_user_id TEXT NOT NULL, created_at INTEGER NOT NULL)`），不要破坏现有 `character_auth_claims` 约束！

**Steps:**
- [ ] **Step 1:** 在 `cloud/tests/ledger.test.ts` 添加测试验证 `"channel"` 和 `"phone"` 走 `priority` 通道且 `"board"` 被拒绝；在 `cloud/tests/auth.test.ts` 添加测试验证 `full_territory` 从属节点可 bootstrap 并同步新 `channel_uuid`，而不同主人或 `client_only` 设备被 403 拒绝。
- [ ] **Step 2:** 运行 `pnpm --dir cloud test` 确认新测试失败。
- [ ] **Step 3:** 按上述设计修改 `cloud/src/ledger.ts`、`cloud/src/auth.ts`（及必要迁移 `cloud/migrations/0006_phone_channel_owners.sql`）。
- [ ] **Step 4:** 运行 `pnpm --dir cloud test` 确认全部通过。
- [ ] **Step 5:** 提交：
  ```bash
  git add cloud/
  git commit -m "feat(cloud): support channel/phone events and full_territory delegation sync"
  ```

---

## Task 3: 存储层 `channel_dek` 自动导入与频道/手机状态查询 (`node/src/storage/`)

**Files:**
- Modify: `node/src/storage/vault.rs`（已有 `put_dek` 在 L365，新增幂等 `put_dek_if_missing`）
- Modify: `node/src/storage/sqlite.rs`（事件写入/拉取落盘时扫描 `ChannelTracked` 自动调用 `put_dek_if_missing`）
- Modify: `node/src/storage/mod.rs`（`StoreHandle` 暴露频道与手机状态查询方法）
- Modify: `node/tests/encrypted_storage_and_vault.rs`

**Exact Signatures to Add:**
1. `node/src/storage/vault.rs`:
   ```rust
   pub fn put_dek_if_missing(
       &mut self,
       character_uuid: Uuid,
       dek_version: u32,
       dek: [u8; 32],
   ) -> Result<bool, StorageError>
   ```
   若 `(character_uuid, dek_version)` 已存在则直接返回 `Ok(false)`（不重复写盘）；否则调用 `self.put_dek(...)` 并返回 `Ok(true)`。
2. `node/src/storage/sqlite.rs`：
   - 新增内部辅助 `maybe_import_channel_dek(&self, event: &EventEnvelope) -> Result<(), StorageError>`：匹配 `EventPayload::Phone { action: PhoneAction::ChannelTracked { channel_id, dek_version, channel_dek, .. } }` 时，锁 `self.vault` 调用 `put_dek_if_missing(*channel_id, *dek_version, *channel_dek)`。
   - 在 `append_local` 和 `apply_remote_events`（解密完远端事件后）调用 `maybe_import_channel_dek`。
3. `node/src/storage/mod.rs`（`StoreHandle`）：
   - `pub async fn load_channel_state(&self, channel_id: Uuid) -> Result<Option<ChannelState>, StorageError>`
   - `pub async fn load_phone_state(&self, owner_stream_uuid: Uuid) -> Result<PhoneState, StorageError>`
   - `pub async fn active_phone_channel_uuids(&self, owner_stream_uuids: &[Uuid]) -> Result<Vec<Uuid>, StorageError>`（遍历所有给定 `owner_stream_uuid` 的 `PhoneState.tracked.keys()` 去重返回）
   - `pub fn count_unread(channel: &ChannelState, tracked: &TrackedChannel, self_participant: &str) -> usize`（统计 `channel.messages` 中 `sender != self_participant` 且 `(occurred_at, event_id) > (tracked.last_read_at, tracked.last_read_event_id)` 的消息条数）

**Steps:**
- [ ] **Step 1:** 在 `node/tests/encrypted_storage_and_vault.rs` 添加测试 `channel_tracked_auto_imports_dek_for_paired_device_sync`：模拟设备 A 生成频道 DEK 并写入角色 `alice` 的 `ChannelTracked` 加密事件，设备 B 仅持有 `alice` DEK 而不提前持有频道 DEK；设备 B 应用该加密事件后，验证自动解密频道消息成功，且另一频道密文无法被解密。
- [ ] **Step 2:** 运行 `cargo test --manifest-path node/Cargo.toml --test encrypted_storage_and_vault channel_tracked_auto_imports_dek` 确认失败。
- [ ] **Step 3:** 实现 `put_dek_if_missing`、自动导入钩子与 `StoreHandle` 查询方法。
- [ ] **Step 4:** 运行 `cargo test --manifest-path node/Cargo.toml --test encrypted_storage_and_vault` 确认通过。
- [ ] **Step 5:** 提交：
  ```bash
  git add node/src/storage/ node/tests/encrypted_storage_and_vault.rs
  git commit -m "feat(storage): auto-import channel DEK on ChannelTracked and add phone store queries"
  ```

---

## Task 4: 引擎 `[NO_REPLY]` 静默机制与 `core.phone` 内置工具集 (`node/src/runtime/`)

**Files:**
- Modify: `node/src/runtime/engine.rs`（L1245-L1265 `proactive` 步处理，新增 `ensure_owner_direct_experience_id`）
- Create: `node/src/runtime/tools/phone.rs`
- Modify: `node/src/runtime/tools/mod.rs`（注册 `core.phone`）
- Modify: `node/tests/runtime_loop.rs`

**Exact Behavior Specifications:**
1. **`node/src/runtime/engine.rs`**：
   - 新增辅助函数 `fn is_silent_proactive_text(text: &str) -> bool { let t = text.trim(); t.is_empty() || t == "[NO_REPLY]" }`。
   - 在 `run_step_loop_inner`（约 L1252）：
     ```rust
     let has_visible_text = outputs.iter().any(|item| {
         matches!(item, ModelOutputItem::Message { text } if !is_silent_proactive_text(text))
     });
     if proactive && !has_tool_calls && has_visible_text {
         // 仅在有真实可见文本时生成 InboxReceipt
     ```
   - 新增 `pub async fn ensure_owner_direct_experience_id(&mut self) -> Result<Uuid, String>`：查找当前 `self.state.experiences` 中最近活跃且 `kind == ExperienceKind::Direct { peer_user_id: owner_uid }` 且未被标记为独立后台 Job 的 `experience_id`；若没有则创建一个新的常规对话 `Experience`。
   - 新增 `pub async fn handle_phone_push_stream(&mut self, content: String, event_tx: mpsc::Sender<RuntimeStreamEvent>) -> Result<Option<TurnOutcome>, String>`：与 `handle_external_trigger_stream` 类似，但强制使用 `ensure_owner_direct_experience_id()` 作为目标 `exp_id`。

2. **`node/src/runtime/tools/phone.rs`（6 个内置工具，固定名称与 JSON Schema）**：
   - 插件 ID：`pub const CORE_PHONE_PLUGIN_ID: &str = "core.phone";`
   - 回调 trait/channel：`pub type PhoneEventCallback = Arc<dyn Fn(PhoneRuntimeNotice) + Send + Sync>;`，用于通知 `PhoneRouter` 有新消息或新审批请求落盘。
   - 6 个工具名与参数：
     1. `phone.list_chats`
        - 参数：`{ kind?: "all" | "group" | "direct", unread_only?: boolean, include_muted?: boolean }`
        - 返回：`{ chats: [{ channel_id, kind, name, members, admin, is_admin, policy, unread_count, last_message?: { sender, text, occurred_at } }] }`
     2. `phone.read_messages`
        - 参数：`{ channel_id: string, mode?: "unread" | "recent" | "before", before_event_id?: string, limit?: number (1..50, default 20), mark_read?: boolean (default true) }`
        - 返回：`{ channel_id, kind, name, members, admin, messages: [{ event_id, sender, text, mentions, mention_all, occurred_at }], has_more }`
        - 当 `mark_read == true` 且返回了至少一条消息时，向角色事件流追加 `PhoneAction::ReadAdvanced`。
     3. `phone.send_message`
        - 参数：`{ channel_id: string, text: string, mentions?: string[], mention_all?: boolean }`
        - 校验角色是该频道成员且频道未解散；合并正文解析的 `@` 和显式 `mentions`；向 `channel_id` 写入 `ChannelAction::MessagePosted`；同时为自己推进 `ReadAdvanced`；触发 `PhoneEventCallback` 通知 `PhoneRouter`。
     4. `phone.start_direct`
        - 参数：`{ peer_character_id: string, initial_text?: string }`
        - 校验 `peer_character_id != self.character_id`；用 `direct_channel_uuid` 计算唯一频道 ID；若频道不存在则生成 DEK、写入 `ChannelAction::Created { channel_kind: Direct, name: None, creator: self_p, members: [self_p, peer_p] }`，并为双方写入带 `channel_dek` 的 `ChannelTracked`（默认策略 `SpecialCare`）；若有 `initial_text` 则立即发送首条消息并通知 `PhoneRouter`。
     5. `phone.set_notify_policy`
        - 参数：`{ channel_id: string, policy: "special_care" | "normal" | "dnd" | "muted" }`
        - 向角色事件流写入 `PhoneAction::PolicyUpdated`。
     6. `phone.manage_group`
        - 参数：`{ action: "create" | "add_member" | "remove_member" | "rename" | "transfer_admin" | "leave" | "dissolve", channel_id?: string, name?: string, members?: string[], member?: string, new_admin?: string, next_admin?: string, reason?: string }`
        - **关键审批门禁**：
          - `action == "create"` 或 `action == "add_member"`：**禁止直接写频道事件**！生成 `request_id = Uuid::now_v7()`，向角色事件流写入 `PhoneAction::MemberApprovalRequested`，通知 `PhoneEventCallback`（向前端推送审批卡片），返回：
            ```json
            { "status": "pending_owner_approval", "request_id": "<uuid>", "message": "群聊属于开放上下文环境，已向主人发送确认卡片，等待主人点击确认后生效。" }
            ```
          - 其余动作（`remove_member` / `rename` / `transfer_admin` / `leave` / `dissolve`）：校验权限后直接写入对应 `ChannelAction`（退群同时写入 `ChannelUntracked`）。

**Steps:**
- [ ] **Step 1:** 在 `node/tests/runtime_loop.rs` 编写 2 个测试：`proactive_no_reply_skips_inbox_receipt` 与 `phone_tools_list_read_send_direct_policy_and_approval_gate`。
- [ ] **Step 2:** 运行 `cargo test --manifest-path node/Cargo.toml --test runtime_loop phone_tools` 确认失败。
- [ ] **Step 3:** 修改 `node/src/runtime/engine.rs`，创建 `node/src/runtime/tools/phone.rs`，在 `node/src/runtime/tools/mod.rs` 的 `register_default_toolset` 中注册 `core.phone`。
- [ ] **Step 4:** 运行 `cargo test --manifest-path node/Cargo.toml --test runtime_loop` 确认通过。
- [ ] **Step 5:** 提交：
  ```bash
  git add node/src/runtime/ node/tests/runtime_loop.rs
  git commit -m "feat(runtime): add core.phone toolset, owner approval gate, and [NO_REPLY] silence"
  ```

---

## Task 5: `PhoneRouter` 推送路由、2 秒防抖合批与 D1 短租约防重 (`node/src/runtime/phone_router.rs`)

**Files:**
- Create: `node/src/runtime/phone_router.rs`
- Modify: `node/src/runtime/mod.rs`
- Modify: `node/src/network/state.rs`
- Modify: `node/tests/wake_triggers.rs`

**Exact Architecture of `PhoneRouter`:**
- 定义两个小 trait 方便解耦和单测：
  - `WakeLeaseAcquirer`：`async fn try_acquire(&self, character_uuid: Uuid, lease_key: &str, ttl_secs: u64) -> Result<bool, String>`（单机模式直接返回 `Ok(true)`；云端模式调用 `ApiState` 现有的 `acquire_lease` 抢占 `phone-wake:<character_uuid>:<channel_uuid>`，TTL 30 秒）。
  - `PhoneWakeDispatcher`：`async fn dispatch_push(&self, character_id: &str, push_prompt: String) -> Result<(), String>`（生产环境调用对应角色的 `RuntimeEngine::handle_phone_push_stream`；若角色正忙走 `TurnControl::try_enqueue_if_active`）。
- 防抖逻辑：
  - 记录 `started_at_ms: i64`。任何 `event.occurred_at < started_at_ms` 的历史消息直接忽略，不进队列。
  - 每个 `(character_uuid, channel_uuid)` 维护一个待发缓冲 `PendingBatch { first_enqueued: Instant, messages: Vec<ChannelMessage> }`。
  - 收到新命中消息后：
    - 若是该 key 的第一条，启动后台计时器：等待 `2000ms`（若有新消息到来则重置 2 秒倒计时，但距 `first_enqueued` 超过 `5000ms` 强制触发，防止持续发言饿死）。
  - 到期后：
    1. 从缓冲取出 `messages`；
    2. 调用 `WakeLeaseAcquirer::try_acquire`（未抢到则直接跳过）；
    3. 重新读一次该角色的 `PhoneState` 确认这批消息的最后一条尚未被已读游标覆盖；
    4. 统计该频道尾部连续仅有角色发言（`sender.starts_with("character:")`）的条数 `consecutive_agent_msgs`（遇到人类发言即停止计数，天然跨重启一致）；当 `consecutive_agent_msgs >= self.long_chat_reminder_threshold`（默认常量 `DEFAULT_LONG_CHAT_REMINDER_THRESHOLD = 8`，可在测试中参数化）时，在推送正文末尾追加一行提醒：`提醒：你们聊了很多轮了，如果想说的已经说完了就道别吧。`
    5. 拼装推送文本（固定包含人性化标签与静默指引）：
       ```text
       [手机消息提醒] {频道类型}「{频道名或对方名字}」（你的推送设置：{特别关心/普通}）收到 {N} 条新消息：
       - {发送者1}: {正文1}
       - {发送者2}: {正文2}
       {若达到连续多轮阈值，此处追加：提醒：你们聊了很多轮了，如果想说的已经说完了就道别吧。}

       提示：你可以用 phone 工具回复、翻看上下文或调整推送设置。如果处理完不需要转头向主人私聊汇报，请直接回复 [NO_REPLY] 结束本轮；只有当你确实想跟主人私聊说这件事时，才直接输出对主人说的话。
       ```
    6. 调用 `PhoneWakeDispatcher::dispatch_push`。
- 同时 `PhoneRouter` 持有一个 `tokio::sync::broadcast::Sender<PhoneUiEvent>`，每当有新消息、成员变动、已读变更或新审批请求时广播给 `/api/v1/phone/stream` SSE 和 Android `phone_wait_updates`。

**Steps:**
- [ ] **Step 1:** 在 `node/tests/wake_triggers.rs` 编写测试 `phone_router_respects_policies_debounces_and_ignores_historical_replay`、`phone_router_character_to_character_mention_triggers_peer` 和 `phone_router_inserts_gentle_farewell_reminder_after_long_agent_chat`（使用 mock `WakeLeaseAcquirer` 和 mock `PhoneWakeDispatcher`，防抖窗口参数化为 50ms，长对话阈值参数化为 3：验证角色连聊第 3 条起推送文本包含“你们聊了很多轮了，如果想说的已经说完了就道别吧”，且依然正常唤醒不阻断；人类插话 1 条后计数归零，不再附带该提醒）。
- [ ] **Step 2:** 运行 `cargo test --manifest-path node/Cargo.toml --test wake_triggers phone_router` 确认失败。
- [ ] **Step 3:** 实现 `node/src/runtime/phone_router.rs` 并在 `node/src/network/state.rs` 中初始化并接入本地写入与云端同步回调。
- [ ] **Step 4:** 运行 `cargo test --manifest-path node/Cargo.toml --test wake_triggers` 确认通过。
- [ ] **Step 5:** 提交：
  ```bash
  git add node/src/runtime/phone_router.rs node/src/runtime/mod.rs node/src/network/state.rs node/tests/wake_triggers.rs
  git commit -m "feat(runtime): implement PhoneRouter with 2s debounce batching and D1 wake lease"
  ```

---

## Task 6: 节点 HTTP API、P2P RPC 与 `@animus/client` SDK (`node/src/network/` + `client/`)

**Files:**
- Create: `node/src/network/routes_phone.rs`
- Modify: `node/src/network/mod.rs`（挂载 `routes_phone::router()`）
- Modify: `node/src/network/state.rs`（同步收集 `owner_phone_uuid` + 活跃 `channel_uuid`；`export_deks` 包含 `owner_phone_uuid` 与活跃频道 DEK；P2P RPC 分发处理）
- Modify: `node/src/network/p2p/protocol.rs`（L197-L235 `required_scope` 添加 `phone_*` 映射）
- Modify: `client/src/types.ts`, `client/src/client.ts`
- Modify: `node/tests/api_and_streaming.rs`, `node/tests/p2p_iroh.rs`

**Exact HTTP & JSON Contracts:**
1. `GET /api/v1/phone/chats` → `PhoneChatSummary[]`（**仅返回 `kind == "group"` 且人类在 `members` 中的群聊**）
   ```ts
   export interface PhoneChatSummary {
     channel_id: string;
     kind: "group";
     name: string;
     members: string[];
     admin: string | null;
     is_admin: boolean;
     dissolved: boolean;
     policy: "special_care" | "normal" | "dnd" | "muted";
     unread_count: number;
     last_message?: { event_id: string; sender: string; text: string; occurred_at: number };
     updated_at: number;
   }
   ```
2. `POST /api/v1/phone/groups` 请求 `{ name: string, members: string[] }` → 响应 `{ channel_id: string }`（自动把 `user:<owner_user_id>` 加为创建者与初始管理员，生成 `channel_dek`，为人类写入 `owner_phone_uuid` 的 `ChannelTracked`，为每个本机角色写入各自的 `ChannelTracked`；若某角色只托管在同主人其他在线节点，则通过 Iroh `phone_deliver_invite` 转发）。
3. `GET /api/v1/phone/chats/{channel_id}?before=<uuid>&limit=<n>` → `{ channel_id, name, members, admin, is_admin, dissolved, policy, timeline: PhoneTimelineItem[], has_more: boolean }`
4. `POST /api/v1/phone/chats/{channel_id}/messages` 请求 `{ id: string, text: string, mentions?: string[], mention_all?: boolean }` → `{ event_id: string, accepted: boolean }`（幂等）。
5. `POST /api/v1/phone/chats/{channel_id}/read` 请求 `{ last_read_event_id: string, last_read_at: number }` → `{ ok: true }`
6. `PATCH /api/v1/phone/chats/{channel_id}/policy` 请求 `{ policy: NotifyPolicy }` → `{ ok: true }`
7. `PATCH /api/v1/phone/groups/{channel_id}` 请求 `{ name: string }` → `{ ok: true }`（非管理员返回 403）
8. `POST /api/v1/phone/groups/{channel_id}/members` 请求 `{ member: string }` → `{ ok: true }`（非管理员返回 403；同时给新成员写 `ChannelTracked`）
9. `DELETE /api/v1/phone/groups/{channel_id}/members/{participant_id}` 请求可选 query `?next_admin=<participant_id>` → `{ ok: true }`
10. `POST /api/v1/phone/groups/{channel_id}/admin` 请求 `{ new_admin: string }` → `{ ok: true }`
11. `DELETE /api/v1/phone/groups/{channel_id}` → `{ ok: true }`
12. `GET /api/v1/phone/approvals?character_id=<optional>` → `PhoneApprovalItem[]`
13. `POST /api/v1/phone/approvals/{request_id}` 请求 `{ approved: boolean }` → `{ status: "approved" | "rejected", channel_id?: string }`（若该 `request_id` 已被处理过，返回 `409 Conflict`；若同意则执行建群/加人、分发 `channel_dek`，并向申请角色推送审批结果通知）。
14. `GET /api/v1/phone/stream`：SSE，推送 `event: phone_update` 与 JSON `PhoneUiEvent`。

**Exact P2P `required_scope` Mapping (`node/src/network/p2p/protocol.rs`):**
- `PeerScope::ClientChat`：`"phone_list_chats" | "phone_create_group" | "phone_get_chat" | "phone_send_message" | "phone_mark_read" | "phone_set_policy" | "phone_manage_group" | "phone_list_approvals" | "phone_resolve_approval" | "phone_wait_updates"`
- 另外在 `node/src/network/p2p/node.rs` 对 `"phone_wait_updates"` 同时放行持有 `PeerScope::ClientInbox` 的手机端。
- 节点间内部 RPC：`"phone_deliver_invite"`（仅允许同主人 `FullTerritory` 节点）。

**Steps:**
- [ ] **Step 1:** 在 `node/tests/api_and_streaming.rs` 添加 `phone_group_lifecycle_and_approval_idempotency`；在 `node/tests/p2p_iroh.rs` 添加 `phone_rpc_scope_checks`。
- [ ] **Step 2:** 运行 `cargo test --manifest-path node/Cargo.toml --test api_and_streaming phone_group` 确认失败。
- [ ] **Step 3:** 实现 `node/src/network/routes_phone.rs`、更新 `mod.rs`、`state.rs`、`p2p/protocol.rs`、`p2p/node.rs`，以及 `client/src/types.ts` 和 `client/src/client.ts`（删除旧 `listBoards`/`createBoard`/`readBoard`/`postBoard`）。
- [ ] **Step 4:** 运行：
  ```bash
  cargo test --manifest-path node/Cargo.toml --test api_and_streaming && \
  cargo test --manifest-path node/Cargo.toml --test p2p_iroh && \
  pnpm --dir client build
  ```
  预期全部 PASS。
- [ ] **Step 5:** 提交：
  ```bash
  git add node/src/network/ node/tests/ client/
  git commit -m "feat(network,client): add /api/v1/phone HTTP/SSE, P2P RPCs, and TS client"
  ```

---

## Task 7: 桌面端主界面群聊视图、群管理抽屉与对话流审批卡片 (`desktop/`)

**Files:**
- Delete: `desktop/src/components/Boards.tsx`
- Create: `desktop/src/components/GroupChatPane.tsx`
- Create: `desktop/src/components/GroupSettingsDrawer.tsx`
- Create: `desktop/src/components/MemberApprovalCard.tsx`
- Modify: `desktop/src/App.tsx`, `desktop/src/components/LeftSidebar.tsx`, `desktop/src/components/ChatPane.tsx`, `desktop/src/timeline.ts`, `desktop/src/plugins/types.ts`, `desktop/src/plugins/builtins/CaffeineRoomShell.tsx`, `desktop/src/plugins/builtins/CloudraAcidShell.tsx`, `desktop/src/i18n.ts`
- Modify: `desktop/tests/timeline.test.ts`

**UI & Behavior Checklist:**
1. **`desktop/src/timeline.ts`**：
   - 在将角色事件流转成 `ChatTurnItem[]` 时：
     - 过滤掉 `text.trim() === "" || text.trim() === "[NO_REPLY]"` 的纯占位主动回复，不生成气泡。
     - 将 `PhoneAction::MemberApprovalRequested` 和 `MemberApprovalResolved` 归并成 `kind: "phone_approval"` 的 `ChatTurnItem`（状态：`pending` / `approved` / `rejected`），供 `ChatPane` 内嵌渲染。
2. **`desktop/src/plugins/types.ts` & 三个布局 shell（默认、`CaffeineRoomShell`、`CloudraAcidShell`）**：
   - 将 `ShellProps` 中的 `boards: React.ReactNode` 替换为平级群聊状态与回调（`phoneChats: PhoneChatSummary[]`, `selectedGroupId: string | null`, `onSelectGroup: (id: string) => void`, `onOpenCreateGroup: () => void`），点击角色时清空 `selectedGroupId`，点击群聊时清空或切离私聊主视图。
3. **`LeftSidebar.tsx`**：
   - 在「角色」区块下方平级渲染「群聊」区块（带「+ 新建群聊」按钮、每个群聊的未读数字角标、特别关心/免打扰小图标）。
4. **新建群聊弹窗 & `GroupSettingsDrawer.tsx`**：
   - 新建群聊和向已有群添加成员时，必须显示醒目的黄色/橙色警告栏：
     > **隐私开放提示**：群聊属于开放上下文环境，角色会带着日常记忆与上下文参与对话，群内成员均可看到公开发言。确认将所选成员加入群聊？
   - 勾选/确认后才可点击提交。
   - `GroupSettingsDrawer.tsx` 支持：查看成员与管理员徽章、四档推送策略切换（`特别关心` / `普通` / `免打扰` / `屏蔽`）；若 `is_admin == true`，提供改群名、添加本机角色、踢人、转让管理员、解散群聊；非管理员提供「退出群聊」。
5. **`GroupChatPane.tsx`**：
   - 展示群名、成员数、右上角「群设置」按钮打开抽屉。
   - 订阅 `client.streamPhoneEvents` 实时更新消息与系统提示（如“Alice 加入了群聊”）。
   - 打开群聊或收到新消息且在底部时自动调用 `client.markPhoneRead`。
   - 输入框支持输入 `@` 弹出成员与 `@所有人` 自动补全菜单，回车发送（Shift+Enter 换行）。
6. **`MemberApprovalCard.tsx`（嵌入 `ChatPane.tsx`）**：
   - 渲染醒目的隐私开放警告、发起申请的角色、目标群聊名、拟添加成员列表、申请理由。
   - `pending` 状态显示「确认添加」与「拒绝」按钮，调用 `client.resolvePhoneApproval(requestId, true/false)`，点击后防重复提交并就地更新为「已同意」/「已拒绝」。

**Steps:**
- [ ] **Step 1:** 在 `desktop/tests/timeline.test.ts` 添加 2 个单元测试：验证 `[NO_REPLY]` 被过滤，以及 `MemberApprovalRequested` + `MemberApprovalResolved` 正确合并为单张审批卡片。
- [ ] **Step 2:** 运行 `pnpm --dir desktop test` 确认新测试失败。
- [ ] **Step 3:** 删除 `Boards.tsx`，按上述清单实现 `GroupChatPane.tsx`、`GroupSettingsDrawer.tsx`、`MemberApprovalCard.tsx` 并更新 `App.tsx`、`LeftSidebar.tsx`、`ChatPane.tsx`、`timeline.ts`、`plugins/` 和 `i18n.ts`。
- [ ] **Step 4:** 运行 `pnpm --dir desktop test && pnpm --dir desktop build` 确认测试和编译全部通过。
- [ ] **Step 5:** 提交：
  ```bash
  git add desktop/
  git commit -m "feat(desktop): replace Boards modal with first-class group chat view and approval cards"
  ```

---

## Task 8: Android 端群聊主视图、管理页与审批卡片 (`android/`)

**Files:**
- Modify: `android/app/src/main/java/dev/animus/android/IrohBridge.kt`
- Modify: `android/app/src/main/java/dev/animus/android/AnimusModels.kt`
- Modify: `android/app/src/main/java/dev/animus/android/AnimusViewModel.kt`
- Modify: `android/app/src/main/java/dev/animus/android/ui/Screens.kt`

**Implementation Details:**
- **复用现有 `IrohBridge.nativeClientCall`**：在 `IrohBridge.kt` 新增 suspend 封装方法，统一走现有 `clientCall(peerEndpointId, directAddr, action, payload)`：
  - `phoneListChats`, `phoneCreateGroup`, `phoneGetChat`, `phoneSendMessage`, `phoneMarkRead`, `phoneSetPolicy`, `phoneManageGroup`, `phoneListApprovals`, `phoneResolveApproval`, `phoneWaitUpdates`。
- **`AnimusModels.kt`**：定义 `PhoneChatSummary`, `PhoneTimelineItem`, `PhoneApprovalItem`, `NotifyPolicy` 数据类，字段名与 Task 6 HTTP/RPC JSON 契约保持 100% 一致。
- **`AnimusViewModel.kt`**：
  - 维护 `phoneChats`, `activeGroupChat`, `phoneApprovals` 状态流。
  - 在已连接主机时启动后台协程循环调用 `phoneWaitUpdates`（类似 `wait_inbox` 的退避重试机制），收到更新后刷新群列表、当前打开的群聊消息和待审批卡片。
- **`ui/Screens.kt`**：
  - 主列表页增加「角色 / 群聊」顶部 Tab（或分段栏），群聊项展示群名、最后一条消息摘要、未读数角标；右上角提供「新建群聊」按钮（弹窗内带醒目隐私开放警告确认）。
  - 新增 `GroupChatScreen`：消息气泡（显示发言者名）、系统提示灰字、输入框带 `@` 快捷选择弹窗，进入页面自动调 `phoneMarkRead`。
  - 新增 `GroupDetailScreen`：成员与管理员列表、四档推送策略选择器（`特别关心` / `普通` / `免打扰` / `屏蔽`）、管理员操作（改名、添加成员带隐私警告确认、踢人、转让管理员、解散）与退群。
  - 在现有角色 1:1 聊天页顶部/消息流中渲染该角色的待审批 `PhoneApprovalItem` 卡片（带隐私开放警告与「确认添加 / 拒绝」按钮）。

**Steps:**
- [ ] **Step 1:** 在 `IrohBridge.kt` 和 `AnimusModels.kt` 完成 RPC 封装与数据类定义。
- [ ] **Step 2:** 在 `AnimusViewModel.kt` 接入群聊状态管理、`phoneWaitUpdates` 循环与审批操作方法。
- [ ] **Step 3:** 在 `ui/Screens.kt` 实现群聊列表、新建群聊警告弹窗、`GroupChatScreen`、`GroupDetailScreen` 和角色聊天页审批卡片。
- [ ] **Step 4:** 运行 `cd android && ./gradlew :app:compileDebugKotlin` 确认编译通过（若本机已配 NDK 且修改过 rust 代码再跑 `cargo test --manifest-path android/rust-bridge/Cargo.toml`）。
- [ ] **Step 5:** 提交：
  ```bash
  git add android/
  git commit -m "feat(android): add group chat screens, management, and approval cards"
  ```

---

## Task 9: 文档替换与全仓库端到端验证

**Files:**
- Delete: `docs/boards.md`
- Create: `docs/phone.md`
- Modify: `AGENTS.md`（若正文有提及旧 `@boards` 则同步为新 Phone 独立频道说明）

**Steps:**
- [ ] **Step 1:** 删除 `docs/boards.md`，编写 `docs/phone.md` 说明群聊、角色私信、四档推送策略、添加成员隐私警告/审批机制及 HTTP/P2P 接口。
- [ ] **Step 2:** 全局排查旧 `boards` 残余引用：
  ```bash
  rg -n "routes_boards|Boards\.tsx|@boards|board_read|board_post|EventPayload::Board" node/ cloud/ client/ desktop/ android/ docs/
  ```
  Expected: 0 matches（仅允许历史 spec/plan 文档里作为背景提及）。
- [ ] **Step 3:** 运行全仓库验证：
  ```bash
  cargo test --manifest-path node/Cargo.toml && \
  pnpm --dir cloud test && \
  pnpm --dir client build && \
  pnpm --dir desktop test && pnpm --dir desktop build && \
  (cd android && ./gradlew :app:compileDebugKotlin)
  ```
  Expected: 全部 PASS。
- [ ] **Step 4:** 提交：
  ```bash
  git add docs/ AGENTS.md
  git commit -m "docs: replace legacy boards documentation with agent phone guide"
  ```
