# Agent 权限边界审计候选问题架构判断与收敛计划

> **给执行 Agent 的说明：** 建议使用 `superpowers:subagent-driven-development` 或 `superpowers:executing-plans` 按任务逐步实施。每个步骤使用复选框（`- [ ]`）跟踪进度。

> **重要声明：** 本文列出的都是**候选问题**，来自一次只读静态审计，**不是已确认的错误，也不是漏洞公告**。维护者尚未对这些现象做架构判断；其中一些可能是刻意设计取舍、文档尚未写明的边界，或审计误报。在维护者逐项给出判断前，不应据此修改行为、收紧默认权限、发布安全结论或直接合并修复。

**目标：** 先让维护者逐项判断这些候选问题是否真的是缺陷，再只对确认项按优先级做最小修复和回归测试。

**架构：** 分两阶段。Phase 0 由维护者填写架构判断并关闭非缺陷项；Phase 1 只执行被标记为 `confirmed` 的条目，按“工具执行边界、身份与同步、插件与客户端”分组，每组先写复现测试再改代码。未获判断前不进入实现。

**技术栈：** Rust（Axum、serde、SQLCipher）、TypeScript / Electron / React、Cloudflare Workers + D1、Python 3、Kotlin / Jetpack Compose。

**审计基线：** `29bcaa6`（2026-12-14 `main`）。本次审计为静态阅读，没有修改代码，也没有运行测试；下列结论可能随基线之后的变化而过时。

**Spec:** 无单独设计 spec；本文件的“候选问题清单”即待判断输入。

## 全局约束

- **架构判断先行**：所有条目先由维护者标记 `confirmed` / `design-intent` / `needs-discussion` / `duplicate`；未确认的条目不得改代码。
- **保持 copyleft 与开放联邦**：不得借收紧权限引入中心化准入、限制 fork / 自托管/协议互操作，或用代码混淆代替信任边界。
- **遵循 `AGENTS.md`**：保持角色与五层记忆严格隔离、节点平权、避免过度工程、直接修根因、纯核心与副作用分离、不增加高频 Cloudflare 轮询。
- **保护现有数据**：任何默认值、密钥、信任根、同步协议或插件权限变化都必须考虑现有用户数据与已授权设备，必要时明确迁移与回退方式。
- **测试只覆盖真实问题**：每个确认项都要有能复现原问题的测试，不写形式主义测试或只复述实现的 mock。
- **修复可独立评审**：每组修复单独提交/PR，便于维护者逐条接收或拒绝。

## Review Focus

- 如果维护者认为“开放联邦 / 被允许的联系人可以驱动角色工具”是有意的架构选择，相关任务必须关闭或只做文档化风险说明，不能擅自加 owner 白名单。
- 如果在 guardrail 中放开 `~/.ssh` 是刻意为了远程部署便利，修复任务必须改为讨论显式配置或风险提示，而不是简单加回黑名单。
- 如果“冲突 Fix 未闭环”被判定为尚未完成的功能而不是漏洞，应按功能缺口和产品语义处理，而不是紧急安全修复。
- 任何收紧都必须验证不会破坏现有朋友私聊、群聊、远端工具节点和未声明权限的既有插件（如 `plugins/search`、`plugins/channels`）的兼容性。
- 修复后不能把安全性寄托在隐藏实现或中心服务器上；必须能由自托管用户审计、配置和撤销。

---

## 候选问题清单（均待架构判断）

下表的严重度和后果均为审计员视角的初步评估，不是维护者结论。代码线索只用于定位，不代表已经复现。

| ID | 候选问题（疑似） | 代码线索 | 若确为错误，可能后果 | 需要维护者判断 |
| --- | --- | --- | --- | --- |
| K-01 | `wake` 的 `bash_condition` 只做首 token 黑名单校验，却用未沙箱、继承环境的 shell 执行；`wake.create`/`wake.delete` 不检查 owner/direct 上下文；`wake.list` 序列化包含 webhook secret 的完整 `kind` | `node/src/core/event.rs`（`validate_readonly_bash_command`）；`node/src/runtime/tools/wake.rs`（`execute_readonly_poll_command`、`WakeListTool`、`WakeCreateTool`、`WakeDeleteTool`）；`node/src/network/state.rs`（wake 轮询注入） | 被允许聊天的用户或提示注入可能创建持久规则、触发任意本地命令或泄露 webhook token | wake 是否应当只允许 owner-direct 上下文？后台只读轮询的安全边界应由谁、在哪个架构层保证？ |
| K-02 | 非 owner 的 Direct/Group 发言进入同一工具循环，可以调用角色注册的全部工具（bash/read/write/wake 等） | `node/src/runtime/engine.rs`（`handle_experience_input_inner` 发言授权与 `run_step_loop_inner`）；`node/src/runtime/llm.rs`（`run_js_tool_definition`）；`node/src/runtime/tools/mod.rs`（默认工具注册） | 外部联系人通过角色间接获得 owner 本机工具能力 | “允许和角色说话”是否在架构上意味着“允许驱动角色使用全部工具”？是否需要把工具能力与发言者/会话类型绑定？ |
| K-03 | guardrail 数据目录列表不含 `oauth_tokens.json`、`users.json`、`territory_policy.json`、`device_delegation.json`、`vault.key`；home 列表不含 `~/.ssh` | `node/src/runtime/tools/guardrails.rs`（`default_for_data_dir`、`default_home_crown_jewels`）；`node/src/runtime/oauth.rs`（token 文件路径） | prompt injection 可能读取 SSH/OAuth 凭据，或改写本地信任根 | 哪些文件应被视为不可被 agent 读取/写入的 crown jewels？`~/.ssh` 的开放是否是正式产品决策？ |
| K-04 | 当 `sandbox-exec` / `bwrap` 缺失或平台为 Windows 时，bash 在 `sandbox_enabled=true` 下静默退回裸 shell | `node/src/runtime/tools/guardrails.rs`（各平台 `build_platform_command`）；`node/src/runtime/config.rs`（`sandbox_enabled` 默认值） | 用户以为沙箱已启用，实际 denied_paths 不生效 | 沙箱不可用时是否应 fail-closed？各平台支持边界如何定义？ |
| K-05 | Electron 主窗口未注册 `setWindowOpenHandler` / `will-navigate`，Markdown 链接以 `target="_blank"` 打开，子窗口可能继承含 preload 的 webPreferences；IPC 路径白名单只做字符串前缀检查 | `desktop/electron/main.ts`（`createWindow`、`assertAllowedApiPath`）；`desktop/electron/preload.ts`；`desktop/src/components/MarkdownContent.tsx` | 消息中的外链可能让远端页面获得本地 API 桥与主进程注入的 token | 桌面壳的外部导航策略是否已隐含在 Electron 默认行为中，还是需要显式拒绝？ |
| K-06 | 角色 `owner_public_key` 初始为 `None` 且未见从 `CharacterPolicyUpdated` 初始化；首次 `OwnerKeyRotated` 在 `None` 分支跳过旧 owner 签名验证 | `node/src/core/state.rs`（`owner_public_key` 初始化与 `OwnerKeyRotated` 分支） | 持有角色 DEK 的同步设备可能转移角色所有权 | 初始 owner key 的信任锚应来自哪里？首次轮换的验签是否必须 fail-closed？ |
| K-07 | owned-device bundle 导入用 bundle 自带的验签公钥验证 bundle 签名，未与本地已有 owner 公钥比对，并直接覆盖根密钥与 DEK | `node/src/storage/vault.rs`（`import_owned_device_bundle`）；`node/src/network/routes_p2p.rs`（`import_device_bundle`） | 获得本地 API 访问权的进程可能替换 owner 根密钥/DEK，使旧数据不可解 | bundle 导入的威胁模型是什么？是否只信任首次导入，还是必须绑定已信任的 owner？ |
| K-08 | Cloud 乐观锁冲突只返回临时 `conflicts` 元数据，从未落成 `conflict_recorded` 事件；客户端响应结构未解析 `conflicts`，被拒事件直接标为 `rejected`；生产代码未见构造 `ConflictRecorded`；`job_changed` 冲突无元数据 | `cloud/src/ledger.ts`（`memory_updated` / `job_changed` 冲突分支、`resolved_conflicts`）；`node/src/storage/sync.rs`（`SyncResponseWire`）；`node/src/storage/sqlite.rs`（`apply_sync_batch`）；`node/src/runtime/fix.rs` | 多设备并发修改可能静默丢弃本地修改，冲突 Fix 不会触发 | 冲突事件应由哪一侧生成？`ConflictRecorded` 与 `resolves_conflict_id` 的完整语义是否已经规划？ |
| K-09 | `experience.open` / `experience.expand_compact` 返回流时未过滤 `revoked_event_ids`；`refresh_from_ledger` 不检测撤销集合变化 | `node/src/runtime/tools/memory.rs`（`ExperienceOpenTool`、`expand_compact`）；`node/src/runtime/engine.rs`（`refresh_from_ledger`）；`node/src/storage/sqlite.rs`（`load_experience_stream`） | 用户撤回敏感消息后，模型仍可能读到原文或继续从缓存 Context 发送 | 撤回事件的可见性规则是否应统一在核心层，而不是各工具自行过滤？ |
| K-10 | Cloud 认证与同步边界的若干候选：新角色 bootstrap 为 first-come TOFU；签名请求 5 分钟内可重放；`resolves_conflict_id` 未校验归属 character/slot；非 policy 事件 `dek_version` 无上界；未认证 bootstrap 前执行 ML-DSA 验证且请求体/批大小无上限 | `cloud/src/auth.ts`（bootstrap、时间窗、`verifyOwnerPolicyHeadSync`、delegation 缓存）；`cloud/src/ledger.ts`（`validateEncryptedWireHeader`、`resolved_conflicts`） | 角色 UUID 可被抢占；请求可重放；冲突解决可被跨角色消费；异常 DEK 版本可能卡住同步；未认证请求放大 D1/CPU 消耗 | 这些是否属于当前威胁模型下可接受的风险？bootstrap 的所有权绑定是否另有设计？ |
| K-11 | bash 高风险 guard 将账本中最新一条任意会话/发言者的 `UserClient` 消息视为“可信用户意图”；高风险命令分类只检查顶层命令词，shell 包装器可能绕过 | `node/src/runtime/tools/bash_guard.rs`（`load_latest_user_message`、`match_high_risk_command`） | 非 owner 消息可能成为审批依据；被包装的破坏性命令可能跳过 LLM 审核 | 审批上下文是否应严格限定为当前 owner 会话？高风险分类的覆盖边界是什么？ |
| K-12 | `memory.update_relationship` 不检查当前 experience/speaker，接受任意 `user_id` | `node/src/runtime/tools/memory.rs`（`MemoryUpdateRelationshipTool`） | 当前会话内容可能被写入另一用户的 Relationship 槽位，并在其会话中被加载 | 写 Relationship 是否应受当前语境和目标参与者限制？ |
| K-13 | CalDAV provider 的 `target` 可由模型参数覆盖，且请求会向该目标发送配置的 Basic 凭据 | `plugins/channels/server.py`（`caldav`、`handle`）；`plugins/channels/manifest.json`（允许模型传入 target） | 提示注入可能把 Basic 凭据泄露到任意 URL | 插件是否应允许模型覆盖服务 origin/target？ |
| K-14 | 插件边界候选：外部插件可声明 `core.*` id 并触发内置能力注销；JS 插件 `callTool` 无调用者权限过滤；MCP HTTP 可配置任意 URL；manifest 未声明权限的 tool 默认放行；reload 早期错误分支保留旧能力 | `node/src/runtime/plugin_loader/mod.rs`；`node/src/runtime/plugin_loader/js_driver.rs`；`node/src/runtime/plugin_loader/mcp_driver.rs` | 插件可能冒充/停用内置工具、越过权限声明或访问内网 | 插件信任边界、`core.*` 命名空间和 manifest 权限语义如何定义？ |
| K-15 | 客户端数据与状态候选：Android 流缓存 key 不含 experience_id 且使用 characterId；待发送消息明文存 SharedPreferences；Iroh RPC 响应内容写 logcat；客户端丢弃 `speaker_user_id`；Desktop 切换角色不清空旧 chat/memory 与 draft；SSE 打开阶段 abort 可能挂起 | `android/app/src/main/java/dev/animus/android/AnimusViewModel.kt`、`AnimusModels.kt`、`IrohBridge.kt`；`desktop/src/App.tsx`、`desktop/src/ipcFetch.ts` | 不同经历/角色的私密内容可能串显、泄露到日志或明文存储，UI 归属错误 | 客户端隔离要求是否已纳入威胁模型？是否要求跨角色切换即时清空？ |
| K-16 | 加密/身份细节候选：`DeviceDelegation`/`CharacterAuthClaim` 缺 not-before 校验且允许永远不过期；CLI `sign_delegation` 生成 X-Wing 密钥后只输出公钥 | `crates/animus-crypto/src/claims.rs`（`check_not_expired`）；`crates/animus-crypto-wasm/src/bin/animus-crypto-cli.rs`（`SignDelegation`） | 授权窗口可能失效；CLI 生成的 delegation 可能对应一把无人持有的 KEM 私钥 | 凭证时效是否由上层策略保证？CLI 是否只用于测试？ |
| K-17 | 秘密文件权限与流程候选：API token/OAuth token/插件设置先默认权限写入再 chmod（且忽略 chmod 失败）；手动 OAuth 完成在输入无 `state` 时跳过校验；流量计费确认提示是单一全局槽位 | `node/src/main.rs`、`node/src/runtime/oauth.rs`、`node/src/runtime/plugin_loader/mod.rs`、`node/src/runtime/scheduler.rs` | 本地其他进程可能读取 secret；OAuth 流程可能绕过 state；用户批准的范围可能被覆盖 | 本地多用户/同用户进程是否在当前威胁模型内？这些属于 bug 还是已知限制？ |
| K-18 | 同步成本与健壮性候选：`pull_experience_stream` 每次从 `after_seq=0` 重拉；`apply_sync_batch` 的 ack/upsert 只按 `event_id`；FTS 的 `search_revoked` 不随 rejected 回滚；每次认证请求都重写 delegation 缓存 | `node/src/storage/sync.rs`、`node/src/storage/sqlite.rs`、`node/src/storage/sqlite/search.rs`、`cloud/src/auth.ts` | 可能产生不必要的 Cloudflare 读取/写入成本，或在异常响应下出现本地状态不一致 | 这些是性能/成本问题还是正确性问题？是否属于当前阶段要处理的范围？ |

### 已核对但**不作为候选**的点

- 多角色同步游标已在 `29bcaa6` 中按 `(character_uuid, channel)` 分桶（含 `new_cursor: (cid, next_cursor)`），审计中途看到过的“共享游标跳事件”不成立。
- PQC 模式下空 pending 的 stream/backup 同步已返回空 batch，不再构造 nil character 请求。
- 加密原语的主体（双签同时验证、握手 transcript 绑定、AAD 绑定、DEK wrap AAD、X-Wing 非贡献性拒绝）在静态阅读中未发现问题。
- Cloud 的 SQL 均使用绑定参数，vault/R2 查询有 owner 隔离；Context 层对 `Private*` 记忆有物理隔离。

---

## Phase 0：维护者架构判断（先于任何代码修改）

### Task 1：逐项登记架构判断

**Files:**
- Modify: `docs/superpowers/plans/2026-12-14-permission-boundary-audit-triage.md`（本文件）

**Interfaces:**
- 每个候选项最终获得一个 `verdict`：`confirmed`（确认是错误）/ `design-intent`（有意设计）/ `needs-discussion`（需更多讨论）/ `duplicate`（重复或已解决）。
- `confirmed` 条目需附一句修复边界；`design-intent` 条目需附一句理由或链接到后续设计文档。
- 只有 `confirmed` 的条目才成为 Phase 1 的输入。

- [ ] **Step 1: 为每个候选问题填写判断列**

在清单上方新增“架构判断”表（或在表格追加列），逐项填写 `ID`、`verdict`、`判断人`、`理由/修复边界`，不要修改候选问题的原始描述。

- [ ] **Step 2: 关闭非缺陷项**

对 `design-intent`、`duplicate`、`needs-discussion` 分别写明后续动作：前者记录架构理由，后者链接到讨论 issue/设计文档，`duplicate` 指向对应条目。

- [ ] **Step 3: 生成 Phase 1 执行范围**

只保留 `verdict == confirmed` 的条目，按下面的任务映射决定执行哪几个任务；如果某个任务的全部条目都未确认，跳过该任务。

- [ ] **Step 4: 提交判断结果**

```bash
git add docs/superpowers/plans/2026-12-14-permission-boundary-audit-triage.md
git commit -m "docs: record architecture verdicts for permission audit candidates"
```

**验收：** 清单中的每个 ID 都有 verdict 和至少一句理由；未确认条目没有被当作已确认缺陷进入实现。

---

## Phase 1：仅对 `confirmed` 条目实施最小修复

> 以下任务都是**条件任务**。只有对应 K 条目在 Phase 0 被判定为 `confirmed` 时才执行；每个任务先写能复现原问题的测试，再改代码。修复范围以 Phase 0 写明的边界为准，不夹带未确认条目。

### Task 2：wake 授权与后台命令执行边界（对应 K-01）

**Files:**
- Modify: `node/src/runtime/tools/wake.rs`
- Modify: `node/src/core/event.rs`
- Modify: `node/src/network/state.rs`
- Test: `node/tests/wake_triggers.rs`
- Test: `node/tests/security_boundaries.rs`

**验收：**
- 规则的创建、删除和查看在非 owner-direct 上下文中被拒绝（具体上下文定义以维护者判断为准）。
- 后台 bash 条件命令无法通过 `$()`、反引号、`sh -c`、`env`、`xargs` 等方式绕过只读约束，并经过沙箱/最小环境执行。
- `wake.list` 不返回 webhook `secret_token` 明文。

- [ ] **Step 1: 写复现测试**

在 `node/tests/wake_triggers.rs` / `node/tests/security_boundaries.rs` 覆盖至少：命令替换、shell 包装器被执行前置拒绝；非 owner 上下文调用 `wake.create`/`wake.delete`/`wake.list` 被拒绝；`wake.list` 输出不含 secret token。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --manifest-path node/Cargo.toml --test wake_triggers --test security_boundaries`
Expected: 新增断言失败。

- [ ] **Step 3: 实现授权与安全执行**

复用现有 owner-direct 上下文判断（参照 Skill 工具的上下文检查方式），并让 bash 条件走 `build_guarded_shell_command` 或等价的受限执行路径；将校验改为拒绝 shell 元字符/解释器包装或严格解析后执行（以 Phase 0 确认的方案为准）。

- [ ] **Step 4: 重跑测试**

Run: `cargo test --manifest-path node/Cargo.toml --test wake_triggers --test security_boundaries`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add node/src/runtime/tools/wake.rs node/src/core/event.rs node/src/network/state.rs node/tests/wake_triggers.rs node/tests/security_boundaries.rs
git commit -m "fix(wake): enforce owner context and safe poll execution"
```

### Task 3：guardrail 覆盖与沙箱 fail-closed（对应 K-03、K-04）

**Files:**
- Modify: `node/src/runtime/tools/guardrails.rs`
- Modify: `node/src/runtime/config.rs`（如需要）
- Test: `node/tests/security_boundaries.rs`
- Test: `node/tests/tools_pi_and_background.rs`

**验收：**
- 若维护者确认这些是敏感文件：`~/.ssh` 与 Animus 数据目录中的 OAuth token、users、territory policy、device delegation、vault key 被拒绝读写。
- 若 `sandbox_enabled=true` 但当前平台没有可用沙箱后端，bash 返回明确错误，而不是执行未沙箱 shell（除非维护者判定平台降级是正式行为）。

- [ ] **Step 1: 写测试**

覆盖敏感路径拒绝读取/写入，以及模拟无 `sandbox-exec`/`bwrap` 时 `sandbox_enabled=true` 的 fail-closed 行为。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test --manifest-path node/Cargo.toml --test security_boundaries --test tools_pi_and_background`

- [ ] **Step 3: 实现**

补齐 `default_for_data_dir` / `default_home_crown_jewels` 列表（按确认范围），并在平台命令构建前检查沙箱可用性，返回错误而不是静默 `sh -c` / `cmd /C`。

- [ ] **Step 4: 重跑测试**

Run: `cargo test --manifest-path node/Cargo.toml --test security_boundaries --test tools_pi_and_background`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add node/src/runtime/tools/guardrails.rs node/src/runtime/config.rs node/tests/security_boundaries.rs node/tests/tools_pi_and_background.rs
git commit -m "fix(guardrails): protect credential roots and fail closed without sandbox"
```

### Task 4：会话发言者与工具能力绑定（对应 K-02、K-11、K-12）

**Files:**
- Modify: `node/src/runtime/engine.rs`
- Modify: `node/src/runtime/tools/bash_guard.rs`
- Modify: `node/src/runtime/tools/memory.rs`
- Modify: `node/src/runtime/plugin.rs`（如需把 principal 传入工具执行）
- Test: `node/tests/runtime_loop.rs`
- Test: `node/tests/security_boundaries.rs`
- Test: `node/tests/memory_and_dreaming.rs`

**验收：**
- 若维护者确认“非 owner 不应获得 owner 工具”，非 owner turn 无法调用 bash/fs/wake 等 owner 级工具，且工具调用处拿到的是当前 turn 的已认证 principal，而不只是 character/experience。
- bash 高风险审批只采信当前 owner-direct 会话的意图；包装器不会绕过风险分类。
- `memory.update_relationship` 的写入目标受当前 experience/speaker 约束（按 Phase 0 确认的规则）。

- [ ] **Step 1: 写测试**

覆盖：群聊/非 owner Direct turn 调用 bash/fs/wake 被拒绝；非 owner 的最近消息不会成为 bash guard 的“可信用户意图”；包装过的破坏性命令触发审核；越权 `memory.update_relationship(user_id=...)` 被拒绝。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test --manifest-path node/Cargo.toml --test runtime_loop --test security_boundaries --test memory_and_dreaming`

- [ ] **Step 3: 实现**

把已认证 speaker/上下文传入 step loop 与工具执行（避免只检查“能发言”），按确认范围限制工具可见/可执行；修正 bash guard 的意图来源与命令解析；为 Relationship 目标增加校验。

- [ ] **Step 4: 重跑测试**

Run: `cargo test --manifest-path node/Cargo.toml --test runtime_loop --test security_boundaries --test memory_and_dreaming`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add node/src/runtime/engine.rs node/src/runtime/tools/bash_guard.rs node/src/runtime/tools/memory.rs node/src/runtime/plugin.rs node/tests/runtime_loop.rs node/tests/security_boundaries.rs node/tests/memory_and_dreaming.rs
git commit -m "fix(runtime): bind tool capabilities to the authenticated turn principal"
```

### Task 5：撤回事件可见性与缓存失效（对应 K-09）

**Files:**
- Modify: `node/src/runtime/tools/memory.rs`
- Modify: `node/src/runtime/engine.rs`
- Modify: `node/src/storage/sqlite.rs`（如把过滤下沉到存储层）
- Test: `node/tests/core_fold_and_context.rs`
- Test: `node/tests/memory_and_dreaming.rs`
- Test: `node/tests/privacy_dreaming_and_compact.rs`

**验收：**
- 被撤销的事件不会通过 `experience.open` / `experience.expand_compact` 返回给模型。
- 本地 Context 在撤销集合变化后被淘汰/重建，不再发送已撤销消息。
- 若维护者决定在核心层统一处理，则存储层的读取接口也应过滤，避免其他调用点旁路。

- [ ] **Step 1: 写测试**

构造“事件已写入且被 `EventRevoked` 撤回”的 fold，断言 open/expand_compact 不返回该事件，且刷新后 Context 不再包含原文。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test --manifest-path node/Cargo.toml --test core_fold_and_context --test memory_and_dreaming --test privacy_dreaming_and_compact`

- [ ] **Step 3: 实现**

按 Phase 0 确认的层级（核心层或工具层）统一过滤 `revoked_event_ids`，并让 `refresh_from_ledger` 在撤销集合变化时使相关 Context 失效。

- [ ] **Step 4: 重跑测试**

Run: `cargo test --manifest-path node/Cargo.toml --test core_fold_and_context --test memory_and_dreaming --test privacy_dreaming_and_compact`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add node/src/runtime/tools/memory.rs node/src/runtime/engine.rs node/src/storage/sqlite.rs node/tests/core_fold_and_context.rs node/tests/memory_and_dreaming.rs node/tests/privacy_dreaming_and_compact.rs
git commit -m "fix(runtime): hide revoked events from experience tools and stale contexts"
```

### Task 6：所有权轮换与 bundle 导入信任锚（对应 K-06、K-07）

**Files:**
- Modify: `node/src/core/state.rs`
- Modify: `node/src/core/event.rs`
- Modify: `node/src/storage/vault.rs`
- Modify: `node/src/network/routes_p2p.rs`
- Test: `node/tests/core_fold_and_context.rs`
- Test: `node/tests/encrypted_storage_and_vault.rs`

**验收：**
- 若首次轮换被确认是错误：没有可验证的当前 owner 公钥时，`OwnerKeyRotated` fail-closed，不再跳过验签。
- 若 bundle 导入被确认需要信任锚：导入必须匹配已信任的 owner 身份/公钥，且不得用不同密钥覆盖已有 `(character_uuid, dek_version)`。

- [ ] **Step 1: 写测试**

覆盖：无任何 owner 公钥时的 rotation 被拒绝；用不同 owner 签名的 bundle 导入被拒绝；已有 DEK 版本被不同内容覆盖时返回错误且旧密钥不变。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test --manifest-path node/Cargo.toml --test core_fold_and_context --test encrypted_storage_and_vault`

- [ ] **Step 3: 实现**

在 fold 中从受信任的初始 policy/claim 建立 `owner_public_key`，轮换必须有可验证旧签名；bundle 导入校验当前信任锚，只插入缺失且一致的 DEK 条目。

- [ ] **Step 4: 重跑测试**

Run: `cargo test --manifest-path node/Cargo.toml --test core_fold_and_context --test encrypted_storage_and_vault`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add node/src/core/state.rs node/src/core/event.rs node/src/storage/vault.rs node/src/network/routes_p2p.rs node/tests/core_fold_and_context.rs node/tests/encrypted_storage_and_vault.rs
git commit -m "fix(identity): verify owner rotation and anchor bundle imports"
```

### Task 7：乐观锁冲突落盘与 Fix 闭环（对应 K-08）

**Files:**
- Modify: `node/src/storage/sync.rs`
- Modify: `node/src/storage/sqlite.rs`
- Modify: `node/src/runtime/fix.rs`（或调用侧）
- Modify: `cloud/src/ledger.ts`
- Modify: `cloud/src/types.ts`
- Test: `node/tests/cloud_sync_and_fix.rs`
- Test: `cloud/tests/ledger.test.ts`

**验收：**
- 客户端解析 `conflicts`；被拒的 `memory_updated` / `job_changed` 在本地保留为可归并的冲突信息，并生成待同步的 `ConflictRecorded`（具体生成方以 Phase 0 判断为准）。
- Fix 引擎能看到 open conflicts 并提交带 `resolves_conflict_id` 的解决写入；冲突解决只允许一次且归属正确的 character/slot。
- 并发更新不再静默丢失本地内容。

- [ ] **Step 1: 写测试**

扩展真实同步集成测试：两个设备基于同一 revision 并发修改同一 slot，断言败方冲突被记录、Fix 被触发，最终冲突解决且内容符合合并策略；Cloud 侧断言 `resolves_conflict_id` 只能解析同一 character/slot 的冲突。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test --manifest-path node/Cargo.toml --test cloud_sync_and_fix`
Run: `cd cloud && npm test`

- [ ] **Step 3: 实现**

按 AGENTS.md §5.3 补齐冲突事件生成、传输、落盘与原子解决链路，并修正 Cloud 的 `resolved_conflicts` 归属校验；`job_changed` 冲突按维护者确认的方案支持或明确拒绝。

- [ ] **Step 4: 重跑测试**

Run: `cargo test --manifest-path node/Cargo.toml --test cloud_sync_and_fix`
Run: `cd cloud && npm test`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add node/src/storage/sync.rs node/src/storage/sqlite.rs node/src/runtime/fix.rs cloud/src/ledger.ts cloud/src/types.ts node/tests/cloud_sync_and_fix.rs cloud/tests/ledger.test.ts
git commit -m "fix(sync): persist optimistic-lock conflicts for isolated fix merging"
```

### Task 8：Cloud 认证与请求边界（对应 K-10）

**Files:**
- Modify: `cloud/src/auth.ts`
- Modify: `cloud/src/ledger.ts`
- Modify: `cloud/src/index.ts`
- Modify: `cloud/migrations/`（如需要）
- Test: `cloud/tests/auth.test.ts`
- Test: `cloud/tests/ledger.test.ts`

**验收：**
- 仅执行 Phase 0 确认的子项（bootstrap 所有权绑定、replay 防护、`resolves_conflict_id` 归属、`dek_version` 上界、请求大小/批大小限制与限流）。
- 未确认的威胁模型选择（如 TOFU 是否可接受）不得擅自改变。

- [ ] **Step 1: 写测试**

针对每个确认子项分别写测试：例如重放同一签名请求被拒绝、跨 character/slot 的 `resolves_conflict_id` 被拒绝、超限 `dek_version` 被拒绝、超大请求体/批次被拒绝。

- [ ] **Step 2: 确认测试失败**

Run: `cd cloud && npm test`

- [ ] **Step 3: 实现**

在签名消息中引入并验证 nonce/请求 id（如确认需要），增加短生命周期重放记录；校验冲突引用归属；按 active DEK 版本限制事件；在任何解析/昂贵验证前做大小与业务上限检查。

- [ ] **Step 4: 重跑测试与类型检查**

Run: `cd cloud && npm test && npm run typecheck`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add cloud/src/auth.ts cloud/src/ledger.ts cloud/src/index.ts cloud/migrations cloud/tests/auth.test.ts cloud/tests/ledger.test.ts
git commit -m "fix(cloud): harden request authentication and sync bounds"
```

### Task 9：插件信任边界与 CalDAV 目标校验（对应 K-13、K-14）

**Files:**
- Modify: `node/src/runtime/plugin_loader/mod.rs`
- Modify: `node/src/runtime/plugin_loader/js_driver.rs`
- Modify: `node/src/runtime/plugin_loader/mcp_driver.rs`
- Modify: `plugins/channels/server.py`
- Test: `node/tests/plugin_ecosystem.rs`
- Test: `plugins/channels/`（现有 Python 测试或新增最小测试）

**验收：**
- 外部插件不能注册保留的 `core.*` 命名空间或注销内置能力（如维护者确认保留该命名空间）。
- JS 插件 `callTool` 受 manifest 权限/调用者策略约束（按确认范围）。
- MCP HTTP 拒绝非预期协议/内网地址或重定向（按确认范围）。
- manifest 未声明权限的能力默认拒绝或至少不静默暴露（按确认范围）；reload 失败路径清理旧注册。
- CalDAV Credential 只发送到配置且验证过的 origin，模型 target 不能改写目标主机。

- [ ] **Step 1: 写测试**

覆盖：声明 `core.memory` 的外部插件加载被拒或不能注销内置能力；无权限 JS 插件调用 host tool 失败；MCP URL 校验失败；CalDAV target 指向其他 host 时拒绝发送 Basic 凭据。

- [ ] **Step 2: 确认测试失败**

Run: `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem`

- [ ] **Step 3: 实现**

按确认范围补齐命名空间保留、权限检查、SSRF 防护、reload 清理与 CalDAV origin 固定。

- [ ] **Step 4: 重跑测试**

Run: `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add node/src/runtime/plugin_loader plugins/channels node/tests/plugin_ecosystem.rs
git commit -m "fix(plugins): enforce plugin capability boundaries"
```

### Task 10：客户端隔离、Electron 导航与秘密文件（对应 K-05、K-15、K-17）

**Files:**
- Modify: `desktop/electron/main.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/ipcFetch.ts`
- Modify: `android/app/src/main/java/dev/animus/android/AnimusViewModel.kt`
- Modify: `android/app/src/main/java/dev/animus/android/AnimusModels.kt`
- Modify: `android/app/src/main/java/dev/animus/android/IrohBridge.kt`
- Modify: `node/src/main.rs`
- Modify: `node/src/runtime/oauth.rs`
- Modify: `node/src/runtime/plugin_loader/mod.rs`
- Modify: `node/src/runtime/scheduler.rs`
- Test: `desktop/tests/`、Android 单测及现有 `node/tests/*`（仅针对确认子项）

**验收：**
- Electron 拦截所有新窗口/外部导航，外链只通过经验证的 `shell.openExternal` 打开；IPC 路径按解析后的 URL 校验。
- 角色/经历切换时清空或隔离缓存与草稿，不串显或跨角色发送。
- Android 待发送内容使用加密存储，日志不输出私密响应，缓存按 `(host, characterUuid, experienceId)` 隔离。
- 确认的文件权限/OAuth state/metered prompt 子项按要求修复。

- [ ] **Step 1: 写测试/复现步骤**

桌面测试覆盖外链 window.open 被拒和 IPC 路径规范化；Android 测试覆盖缓存 key 隔离与 speaker 解析；Node 测试覆盖文件权限与 OAuth/计量确认（按确认子项）。

- [ ] **Step 2: 运行对应测试确认失败**

Run: `pnpm --dir desktop build:electron && node desktop/tests/capture.cjs`（桌面 IPC 测试先构建再运行）；Android 单测用仓库现有的 Gradle/Android 测试任务；Node 侧用 `cargo test --manifest-path node/Cargo.toml <对应 test>`。

- [ ] **Step 3: 实现**

按确认子项实施，保持旧数据兼容。

- [ ] **Step 4: 重跑测试**

Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop android node
git commit -m "fix(clients): isolate character state and harden desktop navigation"
```

### Task 11：加密凭据时效与 CLI 密钥处理（对应 K-16）

**Files:**
- Modify: `crates/animus-crypto/src/claims.rs`
- Modify: `crates/animus-crypto-wasm/src/bin/animus-crypto-cli.rs`
- Test: `crates/animus-crypto/tests/`、`crates/animus-crypto/src/` 内测试

**验收：**
- 若确认：verifier 校验 `issued_at <= now + skew`，并限制/拒绝永不过期的 delegation/claim（或明确由调用方保证 TTL）。
- CLI 不再生成并丢弃与 delegation 绑定的 KEM 私钥；调用方提供真实 `device_kem_pk` 或安全返回/保存对应私钥。

- [ ] **Step 1: 写测试**

覆盖未来 `issued_at` 被拒、`expires_at=null` 按确认策略处理；CLI sign_delegation 输出的公钥与调用方私有密钥可用性一致。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --manifest-path crates/animus-crypto/Cargo.toml`

- [ ] **Step 3: 实现**

- [ ] **Step 4: 重跑测试**

Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add crates/animus-crypto crates/animus-crypto-wasm
git commit -m "fix(crypto): validate claim validity windows and stop discarding delegation KEM keys"
```

### Task 12：同步成本与本地索引健壮性（对应 K-18）

**Files:**
- Modify: `node/src/storage/sync.rs`
- Modify: `node/src/storage/sqlite.rs`
- Modify: `node/src/storage/sqlite/search.rs`
- Modify: `cloud/src/auth.ts`
- Test: `node/tests/storage_sqlite.rs`
- Test: `node/tests/cloud_sync_and_fix.rs`

**验收：**
- 若确认：`pull_experience_stream` 从本地缓存的最高 `cloud_seq` 继续拉取，而不是每次从 0 开始。
- ack/upsert 校验批次与事件内容一致性；被拒撤回事件不会永久留在 `search_revoked`。
- delegation 缓存只在真正变化时写入 D1（如确认需要）。

- [ ] **Step 1: 写测试**

覆盖增量拉取从本地最高序号开始、同 event_id 不同密文报错/不覆盖、撤回事件被拒绝后搜索索引恢复、delegation 未变化时不产生更新。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --manifest-path node/Cargo.toml --test storage_sqlite --test cloud_sync_and_fix`
Run: `cd cloud && npm test`

- [ ] **Step 3: 实现**

- [ ] **Step 4: 重跑测试**

Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add node/src/storage cloud/src/auth.ts node/tests/storage_sqlite.rs node/tests/cloud_sync_and_fix.rs
git commit -m "fix(sync): avoid redundant pulls and reconcile local indexes"
```

---

## 执行顺序

1. **先完成 Task 1**：维护者逐项判断；没有这一步，任何 Phase 1 任务都不应开始。
2. 对 `confirmed` 的条目，优先处理与“工具授权 / 凭据访问 / 跨主体数据可见性”相关的任务（Task 2、3、4、5、6、10），再处理同步与插件边界。
3. 每个任务单独提交；若某个确认项超出本计划范围，另起子计划，不把未确认的相邻问题一起修掉。
4. 全部完成后，在本文档的清单中把对应条目标记为 `fixed`，并记录测试与提交链接。
