# 自动 Compact 与逐 Experience 分层 Dreaming 设计

日期：2026-12-08

## 1. 背景与目标

当前 Animus 节点的两个核心记忆维护机制存在明显缺口：

1. **Compact 目前仅支持手动触发**：虽然 `CompactTrigger::ContextLimit` 已预留，但 `ResponsesClient` 未解析接口返回的 `usage.input_tokens`，`CharacterConfig` 没有自动压缩阈值，`CharacterRuntime::run_step_loop` 也不会在上下文逼近上限时自动触发压缩。
2. **Dreaming 频率与消化方式不合理**：当前后台每 60 分钟触发一次，且将所有未消化的 Stream 事件混成一团、单次调用模型同时输出三层记忆 JSON。这会导致两个问题：一是跨多个 Experience 混杂或只喂增量碎片时上下文前言不搭后语；二是三层揉在同一次输出里，模型容易顺手把临时性的 `UserRecent` 内容塞进 `UserLongTerm` 或污染 `Soul`。

本次改动目标：

- **自动 Compact**：基于真实 `usage.input_tokens`（无 usage 时回退到本地上下文估算）在对话与工具循环中自动触发 `CompactTrigger::ContextLimit`，保持无损压缩并无缝续跑。
- **重做 Dreaming**：改为**一天一次**（基于账本上次 Dreaming 时间满 24 小时），按时间顺序遍历每一个**最近有改动的 Experience**，把该 Experience 的**当前完整上下文**喂给模型，分别独立判断并按需更新 `UserRecent`、`UserLongTerm`、`Soul`，直到所有有改动的 Experience 都被总结一遍。

### 非目标
- 不改变 `AGENTS.md` 中的核心架构边界（不引入 RAG、不改动事件溯源与乐观锁冲突解决协议、不跨设备同步活跃 `LocalContext`）。
- 不为手机端或桌面端新增复杂配置面板（前端只需继续兼容现有接口，并可平滑接收可选的 `compacted` SSE 事件）。

---

## 2. 方案对比与选型

### Dreaming 分层判断方式
- **方案 A（采用）：按 Experience 逐段推进 + 三层独立判断调用**
  - 每个最近有改动的 Experience 依次处理，先带上其当前上下文更新 `UserRecent`，再独立问模型是否存在 `UserLongTerm` 性质的变化（没有则不动），最后独立问模型是否存在 `Soul` 性质的变化（没有则不动）。每消化完一个 Experience 立即落盘该段结果与 `digested_event_ids`。
  - 优点：三层职责彻底解耦，避免模型把近期流水账顺手写入 `UserLongTerm` 或把 `Soul` 写油腻；逐段落盘抗中断（失租约或断网不丢前序进度）。
  - 代价：每个有改动的 Experience 最多 3 次调用；但 Dreaming 一天只跑一次，总开销极低。
- **方案 B（放弃）：按 Experience 逐段推进 + 单次调用内联判断**
  - 虽能省调用次数，但三层共享同一次生成上下文，模型仍容易受惯性影响互相污染，违背“每层独立判断是否出现对应性质改动”的核心诉求。

### 自动 Compact 度量方式
- **唯一合理方案**：优先读取 Responses API 返回的真实 `usage.input_tokens`，在 mock/非标准端点未返回 `usage` 或发请求前预检时回退到 `LocalContext::estimate_tokens()`（基于序列化 UTF-8 字节数的保守估算）。

---

## 3. 详细设计

### 3.1 自动 Compact

1. **真实 Token 用量透传（`node/src/runtime/llm.rs`）**
   - 新增 `TokenUsage { pub input_tokens: u64, pub output_tokens: u64 }` 和 `ModelCompletion { pub items: Vec<ModelOutputItem>, pub usage: Option<TokenUsage> }`。
   - 在 `LlmProvider` 上新增带默认实现的方法 `complete_with_usage` 和 `complete_stream_with_usage`（默认转发到现有 `complete` / `complete_stream` 并返回 `usage: None`），保持现有测试 mock 零破坏兼容。
   - `ResponsesClient` 在非流式 JSON 响应的 `usage` 字段及 SSE `response.completed` 事件的 `response.usage` 字段中提取 `input_tokens` / `output_tokens`。

2. **本地上下文估算（`node/src/core/context.rs`）**
   - 为 `LocalContext` 新增纯函数 `pub fn estimate_tokens(&self) -> u64`，统计当前 `items` 中所有消息、推理摘要、工具调用参数与工具输出文本的 UTF-8 字节数并按 `bytes / 3` 保守估算（图片 `data:` URL 按固定 token 预算估算，避免把 base64 长度误算成几十万 token）。

3. **角色阈值配置（`node/src/runtime/character.rs`）**
   - `CharacterConfig` 新增：
     - `#[serde(default = "default_auto_compact_threshold_tokens")] pub auto_compact_threshold_tokens: u64`（默认 `100_000`；设为 `0` 时关闭自动 Compact）。

4. **运行时自动触发（`node/src/runtime/engine.rs`）**
   - `RuntimeStreamEvent` 新增 `Compacted { experience_id: Uuid, checkpoint_event_id: Uuid, covered_count: usize, trigger: CompactTrigger }`，方便前端感知自动压缩。
   - 在 `run_step_loop` 中：
     - **请求前预检**：若 `auto_compact_threshold_tokens > 0` 且本步尚未预检压缩，且 `self.context.estimate_tokens() >= threshold`，则调用 `self.compact_now(CompactTrigger::ContextLimit, vec![])`。若返回 `Compacted`，向 `event_tx` 发送 `RuntimeStreamEvent::Compacted`。
     - **每步提交后检查**：记录本步 `completion.usage.map(|u| u.input_tokens)`，结合本步新增工具输出估算（或无 usage 时直接用 `self.context.estimate_tokens()`）；若达到阈值，调用 `self.compact_now(CompactTrigger::ContextLimit, vec![])`。
     - 如果当前步包含工具调用且将继续下一 step，压缩重建后的 `LocalContext` 自动生效于下一步；若已结束本轮，压缩完成后下一轮用户消息即使用精简后的上下文。
     - 若 `compact_now` 返回 `SkippedNoUncoveredEvents`，记录不再在当前状态重复触发，防止死循环。

### 3.2 逐 Experience 分层 Dreaming

1. **账本记录上次 Dreaming 时间（`node/src/core/state.rs`）**
   - `CoreState` 新增 `pub last_dreamed_at: Option<i64>`。
   - 在 `apply_in_place` 处理 `EventPayload::MemoryUpdated` 时，若 `source == MemoryUpdateSource::Dreaming` 且乐观锁版本校验通过，将 `last_dreamed_at` 更新为 `max(last_dreamed_at, event.occurred_at)`。

2. **一天一次的调度与租约（`node/src/network/state.rs` & `routes_characters.rs`）**
   - 定义常量 `DREAMING_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000`（24 小时）。
   - 后台服务 Loop 3 改为每 15 分钟唤醒检查一次 `run_scheduled_dreaming_once`：
     - 本地预检该角色是否存在未消化 `SyncChannel::Stream` 事件，**并且** `last_dreamed_at` 为空或 `now_ms - last_dreamed_at >= DREAMING_INTERVAL_MS`。
     - 不满足则直接跳过，不碰云端租约。
   - 手动触发（HTTP `POST /api/v1/characters/{id}/dream` 与 P2P `trigger_dream`）跳过 24 小时冷却检查，立即执行；同时为 P2P `trigger_dream` 补齐与 HTTP 一致的云端排他租约保护（`dream:<character_id>`）。

3. **按 Experience 依次消化完整上下文（`node/src/runtime/dreaming.rs`）**
   - 找出所有包含未消化 `SyncChannel::Stream` 事件的 `experience_id`，按对应 `ExperienceSummary.last_active_at`（升序，tie-break 用 `experience_id`）排序；对不属于任何 Experience 的孤立 Stream 事件（如有）归为独立兜底组处理。
   - 对排好序的每个有改动的 Experience 依次执行：
     - 加载该 Experience 的完整 stream（`store.load_experience_stream`），按 `CoreState` 中该 Experience 的最新 `CompactCheckpoint` 构造其**当前上下文**：
       - 若存在 checkpoint：提供最新 checkpoint 摘要 + 之后所有未被覆盖的 stream 事件；
       - 若不存在 checkpoint：提供该 Experience 的全部 stream 事件。
       - 同时标注哪些事件是本次新增的未消化事件，使模型既有完整前文语境、不会前言不搭后语，又能看清最新进展。
     - 依次执行三次独立的轻量模型判断与更新（均以严格 JSON 返回 `{"should_update": bool, "content": string | null}`）：
       1. **`UserRecent`**：结合当前 `UserRecent` 与这段 Experience 上下文，判断是否更新近期记忆；
       2. **`UserLongTerm`**：结合当前 `UserLongTerm` 与这段 Experience 上下文，独立判断是否出现了值得沉淀为长期稳定事实/偏好的改动（明确要求临时性近期事项返回 `should_update: false`）；
       3. **`Soul`**：结合当前 `Soul` 与这段 Experience 上下文，独立判断是否出现了真正触动角色世界观、品味或自我认知的第一人称变化（无变化返回 `should_update: false`）。
     - 收集本 Experience 需要写入的 `MemoryUpdated` 事件，并将本 Experience 中所有未消化事件的 ID 作为 `digested_event_ids` 随本段批次落盘（若三层均判定不改，则沿用现有约定写入一条内容不变的 `UserRecent` 事件仅用于推进 `digested_event_ids` 与 `last_dreamed_at`），立刻推进内存中的 `CoreState`（或重新 fold），以便下一个 Experience 看到最新记忆。
     - 若处于云端租约下，每个 Experience 开始前检查 `guard.cancelled()`，租约丢失立即中止并返回已完成的部分进度。

4. **返回值扩展（`DreamOutcome`）**
   - `DreamOutcome::Updated` 保留 `digested_count` 和 `updated_layers`（并新增 `experiences_processed: usize`），兼容现有调用方与日志展示。

---

## 4. 验证重点

1. **自动 Compact**：
   - 当 mock LLM 返回超过 `auto_compact_threshold_tokens` 的 `usage.input_tokens` 时，`run_step_loop` 自动触发 `CompactTrigger::ContextLimit`，落盘 `CompactCheckpoint`，重建 `LocalContext`，并在工具循环中无缝完成后续步骤。
   - 当 `usage` 缺失时，基于 `LocalContext::estimate_tokens()` 仍能按阈值触发；`auto_compact_threshold_tokens = 0` 时不自动触发；图片附件 base64 不会导致误报超限。
2. **新版 Dreaming**：
   - 两个不同 Experience 均有新事件时，按时间顺序逐个处理，每个 Experience 传给模型的上下文包含其前文（或最新 Compact 摘要 + 后续事件），不会只传碎片导致前言不搭后语。
   - 模型对 `UserLongTerm` / `Soul` 返回 `should_update: false` 时，对应层 `revision` 与内容完全不变，只有被判定需要改动的层会更新。
   - `CoreState::last_dreamed_at` 正确记录，定时调度在距上次 Dreaming 不满 24 小时时跳过，满 24 小时且有新事件时执行；手动触发不受 24 小时冷却限制。
