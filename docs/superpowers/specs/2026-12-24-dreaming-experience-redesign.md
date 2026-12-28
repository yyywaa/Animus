# Dreaming 重构设计：Experience 化、按隐私作用域聚合与分类管理

2026-12-24 · 设计规范 · 取代 [2026-12-23-dreaming-design.md](2026-12-23-dreaming-design.md) 中的逐经历多轮 JSON 流水线

> **核心思想**：做梦不是藏在后台的黑盒批处理脚本，也不是对每段源经历机械重复 6 次独立 JSON 问答的流水线；**做梦本身就是角色的一段连续 `Experience`**。按隐私权限把有变动的新经历归组，每组只开一个连续上下文，让角色带着自己的身份和受限工具通盘思考、统一更新各个分区，用长任务的连续性消除过度记录。

---

## 1. 为什么要重构

2026-12-23 版 Dreaming 存在三处结构性冗余与体验问题：

1. **按源经历切碎，破坏长任务连续性并诱发过度记录**：如果当天有 3 段主人私聊经历变动，旧设计会拆成 3 场互不知情的梦，每段各自执行「探索 → 短记 → 4 页独立 JSON 反思 → 留信 → 技能整理」（约 18 次模型调用）。不仅浪费 Prefix Cache，而且每次都被迫单独回答“这一页要不要改、要不要留信”，天然诱导重复记录和反复覆写。
2. **人为造出双轨交互协议**：白天聊天已经有一套成熟的工具调用循环和记忆写入工具（`memory.update_*`、`skill.*`、`experience.*`），而旧 Dreaming 为了强行无工具化，额外维护了 4 套专用 JSON 提示词、裸换行容错解析器、短记桥接和单独的留信重试逻辑。
3. **黑盒不可观测与目录混杂**：旧梦境过程全在内存里跑，用户无法实时看到它在翻什么、想什么；留信借用普通 `Experience` 加 `dream` 标签，既违反“标签只做查找不承载系统语义”，又容易在梦境化后把日常经历栏撑爆。

---

## 2. 一等公民分类：`ExperienceCategory`

在 [event.rs](../../../node/src/core/event.rs) 与 [state.rs](../../../node/src/core/state.rs) 为 `Experience` 引入显式分类字段，替代靠 `tags: ["dream"]` 推断系统行为的做法：

```rust
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperienceCategory {
    #[default]
    Conversation,
    Dream,
}
```

- **向后兼容**：`EventPayload::ExperienceCreated` 增加 `#[serde(default, skip_serializing_if = "ExperienceCategory::is_default")] pub category: ExperienceCategory`。所有历史事件默认反序列化为 `Conversation`，零迁移成本。
- **按分类确立系统不变量**：
  - **活跃聊天选择（`resolve_active_experience_for_device`）**：仅考虑 `category == Conversation`，梦境永远不会抢占当前活跃对话。
  - **连续聊天时间线**：桌面端主聊天区仅拼接 `category == Conversation`，梦境思考轨迹绝不混入日常聊天记录。
  - **防递归做梦**：Dreaming 待消化扫描器仅扫描 `category == Conversation` 的未消化 Stream 事件，从类型层面彻底杜绝梦境递归触发做梦。
  - **白天 `LocalContext` 目录隔离**：新建聊天上下文时，日常对话目录（`Conversation`）与最近梦境摘要（`Dream`，独立配额如最多最近 1–3 条有 `summary` 的梦境）分开注入，梦境绝不挤占日常对话的目录名额。
  - **检索与翻阅**：`experience.list` 与 `experience.search` 支持可选 `category` 过滤（默认返回对话与带摘要的梦境目录；日常聊天中角色可按需查看或打开允许范围内的旧梦）。

---

## 3. 按隐私权限聚合：每个隐私作用域一个连续上下文

单次 Dreaming 调度收集该角色所有 `category == Conversation` 且含未消化、非撤销 Stream 事件的源经历，按**隐私作用域（`DreamPrivacyScope`）**分组，**每个有变动的作用域只创建 1 条 `category == Dream` 的做梦 `Experience`**，在该上下文内统一消化本组全部变动经历：

```rust
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum DreamPrivacyScope {
    /// 已确认主人的 1:1 私聊（要求 !owner_user_id.is_empty() && peer == owner_user_id）
    OwnerDirect { owner_user_id: String },
    /// 其他人的 1:1 私聊（物理隔离，绝不加载主人私密记忆）
    PeerDirect { peer_user_id: String },
    /// 群聊（按精确参与者集合分组，物理隔离所有 Private* 记忆）
    Group { participants: BTreeSet<String> },
}
```

| 隐私作用域 | 聚合的源经历 | 梦境上下文加载的记忆 | 只读经历工具范围 | 开放的写入工具（全部受作用域硬绑定） |
|---|---|---|---|---|
| `OwnerDirect` | 本次全部有变动的主人 Direct 经历 | `Soul`、`Relationship(owner)`、`PrivateLongTerm(owner)`、`PrivateRecent(owner)` | 仅限同一角色的主人 Direct 经历（含历史 `OwnerDirect` 梦境） | `memory.update_private(owner)`（Recent / LongTerm）、`memory.update_relationship(owner)`、`memory.update_soul`、可复用技能写入（严格排除 `habitat` 巢穴笔记）、更新本条梦境 `summary`（即留给醒来的自己的念头） |
| `PeerDirect(peer)` | 本次全部有变动的与 `peer` 的 Direct 经历 | `Soul`、`Relationship(peer)`、`PrivateLongTerm(peer)`、`PrivateRecent(peer)`（**关闭主人私密外带**） | 仅限同一角色与 `peer` 的 Direct 经历（与 `is_visible_to(peer)` 取交集） | `memory.update_private(peer)`、`memory.update_relationship(peer)`、`memory.update_soul`、更新本条梦境 `summary` |
| `Group(P)` | 本次全部有变动的参与者集合为 `P` 的群聊 | `P` 中各参与者的 `Relationship`、`Soul`（**物理不加载任何 `Private*`**） | 仅限对 `P` 全体共同可见的 `Group` 经历 | 仅限本次群聊中**实际有新发言者**的 `Relationship(speaker)`、`memory.update_soul`、更新本条梦境 `summary` |

- **来源不明 / 孤儿事件**：沿用 fail-closed 保守策略，不开放探索，不进私聊或群聊梦境作用域。
- **工具集合硬隔离**：梦境绝不经过全量 `PluginRegistry`、绝不开放 `run_js`、`bash`、文件读写、发消息、设备路由或 `WakeRule`；只向模型暴露当前作用域白名单内的**只读经历工具**（`experience_list` / `experience_search` / `experience_open` / `experience_expand_compact`）与**受限记忆/技能/摘要写入工具**，且在宿主执行层强制校验目标槽位、锁状态（`locked` 页拒绝自动修改）与隐私边界，绝不只靠提示词约束。
- **为什么 `OwnerDirect` 允许同时改 `Soul` 与 `Relationship(owner)`**：这与白天 1:1 主人私聊的模型完全一致（白天主人私聊上下文同样加载 `Private*` 并开放 `memory.update_soul` / `memory.update_relationship`）。相比强行拆出额外无记忆上下文，在长任务内统筹思考更自然，且通过提示词明确守住 `Soul` / `Relationship` 不写隐私细节的规范；而 `Group` 与 `PeerDirect` 仍然维持 100% 的物理隔离。

---

## 4. 一场梦的执行流、实时观测与提交语义

```mermaid
flowchart TD
    A[扫描本角色未消化 Conversation 事件] --> B[按 DreamPrivacyScope 分组]
    B --> C[为该作用域创建 category=Dream 的 Experience]
    C --> D[组装稳定前缀：身份 + 本作用域允许看的记忆 + 变动经历清单]
    D --> E[运行连续工具循环，实时落盘并推送流式思考与工具轨迹]
    E --> F{模型自行结束 / 触达轮数上限 / 取消?}
    F -->|正常结束| G[原子提交：将本条 Dream Experience 置为 Completed + 写入覆盖全部源事件的 DreamCheckpointRecorded]
    F -->|取消或失租约| H[保留已执行轨迹，本条 Dream 置为 Completed/Cancelled 标记，不标记源事件已消化]
```

### 4.1 变动经历清单（取代全量硬塞）
梦境开场不再把多段源经历的原始 JSON 全坨塞进第一条消息，而是只给一份紧凑的**变动经历清单（Changed Experiences Manifest）**：
- 列出本作用域下自上次做梦以来有新事件的每段 `Experience`：`experience_id`、标题、时间范围、新事件条数、是否有最近 `CompactCheckpoint`（附 `checkpoint_id`）及简短预览；
- 如果本组只有少量新消息（如总计小于某个小阈值，比如 20 条），可直接附在清单下方省去一次 `open`；否则由 Agent 自主调用 `experience_open` / `experience_expand_compact` / `experience_search` 深入翻阅。
- 全程保持 **append-only 上下文**，吃满模型供应商的 Prefix Cache（HTTP Responses/Chat 与短生命周期 ACP 会话均复用现有 `ToolTurnSession`）。

### 4.2 统一分区写入与“留信”自然合一
- **记忆更新**：模型在思考清楚后，直接按需调用 `memory_update_private` / `memory_update_relationship` / `memory_update_soul`（内部复用 `commit_memory` 的版本与锁校验，遇并发冲突返回清晰错误让模型可决定跳过或重读）。不需要改的页完全不调工具，彻底消灭“每页强问一遍”引起的过度记录。
- **技能整理（仅 `OwnerDirect`）**：同一上下文里若发现有跨任务复用价值的排错或工作流经验，可直接调受限技能工具（依然在展示和写入两端严格排除 `is_habitat_notebook_slug` 巢穴笔记）；没有则不调。
- **给醒来的自己留念头**：不再需要单独开第 6 轮再建一条空壳 Experience！如果角色想给醒来的自己留几句话，直接调 `dream_leave_note(summary)`（复用 `normalize_experience_summary` 的 1000 字符校验）写入**本条 Dream Experience 自己的 `summary`**；想留白就不调（`summary = None`）。醒来时目录里只展示有 `summary` 的梦境，留白的梦照常推进消化进度但安静退场。

### 4.3 实时观测与原子消化收尾
- **实时观测**：因为做梦本身就是一条 `Experience`，它的每一步 `AgentStepCompleted`（思考摘要、工具调用、最终结语）实时广播到 SSE，桌面端可在专门的「梦境」视图实时观看角色正在翻什么、想什么、改了哪页记忆，彻底告别黑盒干等。
- **消化进度与防半成品**：
  - 只有当这场梦正常结束（且未被取消/未失租约），宿主才将本条梦境 `Experience` 标记为 `Completed`，并在同一事务里为本组全部源经历的 `digested_event_ids` 写入 `DreamCheckpointRecorded`；
  - 若中途取消、失租约或遇到致命错误，**不写入 `DreamCheckpointRecorded`**（下次调度仍会重新看到未消化的源事件），而已通过工具提交的合法记忆更新照常保留在最新版本号上（因为记忆本身是幂等覆盖且基于最新版本校验）。

---

## 5. 梦境 Experience 的独立管理与旧轨迹顶出机制

把做梦 Experience 化后，必须防止梦境轨迹污染日常经历栏或撑爆热库，做到**经历目录保持干净 + 「最近做梦」直达入口 + 热库优先顶出**：

### 5.1 界面独立管理（保持经历目录干净）
- **「经历目录」保持干净**：默认只列出日常的 `Conversation` 经历，不把梦境记录混进日常目录刷屏。
- **「最近做梦」直达入口**：在桌面端（右侧栏及顶部「正在整理记忆中…」提示条）提供「最近做梦」入口，点击直接以一条独立 `Experience` 视图打开最新一场 `category == Dream` 的梦境：
  - 若当前正在做梦，实时流式观看思考摘要、工具调用与记忆更新；
  - 若已结束，可查看该次梦境的完整记录与留给醒来的自己的 `summary`，并在视图内切换更早的梦境或勾选旧梦进行手动清理。

### 5.2 旧整理轨迹的优先顶出与手动选中清理（复用 450 MB 截断底座）
不设固定条数上限 `K`，一切热库清理统一复用已落地的 `sqlite/ledger.rs` 与 `routes_sync/ledger.rs` 维护底座：

1. **450 MB 自动截断优先级**：当热库达到 450 MB 自动截断水位时，已完成的 `category == Dream` 经历的 Stream 轨迹排在普通 `Conversation` 聊天流之前**优先冷归档并从热库顶出**（保留目录与 `summary` 摘要，标记 `stream_archived = true`）。
2. **手动选中清理**：在「最近做梦」历史切换面板（或备份维护界面）允许用户手动勾选任意旧的已完成 `Dream` 经历，先冷归档校验再顶出其 Stream 过程流（或仅保留 `summary`），点开已顶出的旧梦时明确提示「详细整理轨迹已归档，仅保留摘要」。

---

## 6. 架构减法：将被删除的旧冗余路径

本次重构完成后，可整块删除 2026-12-23 版中以下复杂代码：
- 逐页独立反思循环 `reflect_layers`、`build_reflection_prompt`、`layer_rules`、`slot_prompt_parts`；
- 易出错的严格 JSON 决策解析 `LayerDreamDecision`、`parse_layer_decision` 及裸换行转义补丁；
- 单独的留信阶段 `draft_letter`、1000 字符重试循环与“建双事件空壳信件”事务逻辑；
- 独立的二次 `reflect_skills_for_experience` JSON 调用与解析；
- `DreamCommitRequest` 中为信件特设的双事件拼装分支（回归常规 `Experience` + `DreamCheckpointRecorded`）。

---

## 7. 验收标准

1. **连续性与防过度记录**：同一晚有 3 段主人私聊变动时，只创建 1 条 `OwnerDirect` 梦境 Experience、在一个连续上下文内完成查阅与分区更新，不再产生 3 封重复信件或重复覆写同一页。
2. **物理隐私隔离**：同时存在主人私聊、朋友私聊、群聊变动时，严格拆为 3 条独立梦境 Experience；`Group` 梦境上下文中零私密记忆、零私密写入工具；`PeerDirect` 梦境零主人私密记忆且不可写技能。
3. **分类隔离**：`category == Dream` 永不出现在主聊天连续时间线、永不抢占 `resolve_active_experience_for_device`、永不递归触发下一次 Dreaming；白天聊天目录中日常对话与梦境摘要各自独立配额。
4. **可观测与可顶出**：做梦期间桌面端可实时观看思考与工具轨迹；超过保留上限 `K` 时旧梦 Stream 轨迹能被安全顶出（摘要与目录保留），日常 `Conversation` 经历栏和热库体积均受控。
5. **取消与并发安全**：保留每角色并发防重入锁与云端租约监听；中途取消或失租约时，源事件不被标为已消化，下次调度可干净重试。
