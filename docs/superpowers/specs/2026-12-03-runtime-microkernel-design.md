# Animus Runtime：事件中心微内核、角色定义与热插拔 QuickJS 沙箱设计

本文定义 `node/src/runtime/` 第一阶段的最小可运行微内核设计，涵盖角色定义、热插拔插件能力注册表、受限 QuickJS 沙箱执行器（Code Mode）、无状态 OpenAI Responses API 客户端，以及以事件账本为中心的单角色思考循环。

---

## 1. 核心架构原则

- **事件中心与原子推进**：禁止任何代码绕过 `StoreHandle` 直接修改内存中的 `CoreState` 或 `LocalContext`。每次状态变更必须先经 `append_local_batch` 原子写入 SQLite，仅在事务提交成功后同步推进内存状态与本地上下文；重启重放只还原状态，绝不重放历史副作用。
- **Rust 微内核 + QuickJS Code Mode**：发往 Responses API 的顶层 `tools` 列表保持绝对稳定（仅暴露唯一的受限 `run_js` 工具），热插拔插件注册或卸载新能力时，只向当前 `LocalContext` 末尾追加轻量 `RuntimeNotice` 告知新增或移除的宿主能力签名，不改写前缀、不击穿 Prefix Cache。
- **能力即权限（Capability-based Sandbox）**：QuickJS 沙箱默认零文件系统与网络权限，并施加硬内存上限（默认 32 MB）与超时中断回调（防止死循环卡死节点）；脚本仅能通过受控的宿主异步桥接 `callTool(name, args)` 调用 `PluginRegistry` 中已注册且授权的能力。
- **小文件高内聚**：严格按职责拆分模块，不把模型调用、沙箱、插件管理与主循环堆进单个大文件。

---

## 2. 模块拆分（`node/src/runtime/`）

1. **`character.rs`（角色定义）**
   - `CharacterConfig`：`character_id`、`display_name`、`base_instructions`、`model`、`max_recent_experiences`。
   - 支持从数据目录 `characters/<id>.json` 读取与保存，为多角色独立配置与热更新打底。
2. **`plugin.rs`（热插拔插件与能力注册表）**
   - `HostCapability` 异步 Trait：单个宿主工具能力的执行接口（`name`、`description`、`signature`、`invoke(args: Value)`）。
   - `PluginManifest` + `PluginRegistry`（基于 `Arc<RwLock<...>>`，读多写少、运行期可动态热插拔）：
     - `register_plugin(plugin_id, capabilities)`：动态挂载插件名下的一组能力；
     - `unregister_plugin(plugin_id)`：热卸载插件并自动清理其注册的全部能力（Cordis 风格的生命周期回收）；
     - `invoke(tool_name, args)`：路由并执行对应能力；
     - `describe_capabilities()`：生成面向模型上下文的极简 JS API 列表说明。
   - 内建核心能力插件（如 `experience.list`、`experience.open`）直接复用到同一注册表中。
3. **`sandbox.rs`（受限 QuickJS 执行器）**
   - 基于 `rquickjs`（`AsyncRuntime` + `AsyncContext`）：每次执行创建隔离上下文，配置 `memory_limit`（默认 32 MB）与基于 `Instant` 的中断处理器（默认超时 5s，立即中止死循环）。
   - 向沙箱注入极简的 `console.log` 与异步宿主桥接 `callTool(name, args)`，支持脚本使用 `async/await` 组合调用多个宿主能力并返回最终结果。
4. **`llm.rs`（无状态 OpenAI Responses API 客户端）**
   - `LlmProvider` 异步 Trait（便于测试替换与后续扩展多厂商）及 `ResponsesClient` 实现（基于 `reqwest`）。
   - 强制 `store: false`，携带 `include: ["reasoning.encrypted_content"]`、可选 `prompt_cache_key` 与唯一稳定的 `run_js` 工具 schema；解析返回 `output` 还原为有序 `Vec<ModelOutputItem>`。
5. **`engine.rs`（事件中心单角色思考循环）**
   - `CharacterRuntime::load(...)`：从 `StoreHandle` 按 `character_id` 重放 `CoreState::fold` 并构建 `LocalContext`（注入初始可用能力清单）。
   - `handle_user_input(text)`：若无活跃 Experience，则将 `ExperienceCreated` 与 `InputRecorded` 打包走 `append_local_batch` 单事务原子提交；随后进入 Step Loop（调模型 → 沙箱执行 `run_js` 并配对收集 `ToolCallResult` → 构造合法 `AgentStepCompleted` → 原子落盘并推进内存状态 → 直至产出最终文本）。
   - `notify_plugin_change(summary)`：热插拔插件后以 `InputOrigin::RuntimeNotice` 落盘并追加到 `LocalContext` 末尾。

---

## 3. 存储层配合改动

在 `node/src/storage/`（`sqlite.rs` 与 `handle.rs`）新增 `append_local_batch(&mut self, events: &[EventEnvelope])`：先校验整批事件，再在同一个 `BEGIN IMMEDIATE` 事务中原子写入，保证“自动建 Experience + 写入首条输入”等联动事件绝不留下半截孤儿记录。

---

## 4. 验收测试（`node/tests/runtime_loop.rs`）

1. **QuickJS 沙箱超时与热插拔能力**：验证 `while(true){}` 被超时中断安全拦截；验证热注册插件能力后脚本可通过 `await callTool(...)` 拿到结果；验证热卸载插件后自动回收且调用报错。
2. **无状态 Responses API 真实 HTTP 交互**：在本地启动真实 `axum` 模拟 `/v1/responses` 服务，验证 `ResponsesClient` 发送 `store: false`、`include: ["reasoning.encrypted_content"]` 与稳定 `run_js` 工具 schema，并无损解析 `reasoning` + `function_call` / `message`。
3. **事件中心完整循环与重启恢复**：真跑“用户输入 → 原子建经历+输入 → 模型调 `run_js` 触发热插拔工具 → 原子落 `AgentStepCompleted` → 模型输出最终回复”，随后销毁内存中的 `CharacterRuntime` 并从真实 SQLite 重放恢复，验证 `CoreState` 与 `LocalContext` 完全一致，且追加热插拔通知不改写既有 Prefix。
