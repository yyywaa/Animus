# 通用 OAuth 登录框架与插件权限分级暴露实施计划

> **给执行 Agent 的说明：** 建议使用 `superpowers:subagent-driven-development` 或 `superpowers:executing-plans` 按任务逐步实施。每个步骤使用复选框（`- [ ]`）跟踪进度。

**目标：** 移除硬编码的 `channels` 人工复核面板，建成面向插件与未来模型订阅（如 GPT 订阅）的通用 OAuth 认证框架（支持 PKCE 网页跳转、Device Code 设备码、远程手动回填与并发安全刷新），并在插件中心提供 `read` / `write` / `webhook` 权限开关，按开启的权限直接向模型暴露对应工具。

**架构：** 独立 `OAuthManager`（按 `OAuthOwner::Plugin` / `OAuthOwner::Provider` 隔离）搭配统一 `/api/v1/oauth/*` 路由处理各类 OAuth 授权与自动刷新；`PluginManager` 在注册期严格按用户开启的 `permissions` 过滤暴露给 `PluginRegistry` 的工具；Electron 经安全 IPC 拉起系统浏览器，`PluginManagerModal` 统一渲染权限开关与网页登录控件。

**技术栈：** Rust（Axum、reqwest、serde、sha2、base64、rand）、TypeScript / React / Electron、Python 3（标准库 MCP Server）。

**关联设计文档：** `docs/superpowers/specs/2026-12-14-plugin-oauth-and-channel-permissions-design.md`

## 全局约束
- 遵循 `AGENTS.md`：避免过度工程、直接修根因不留双轨废弃路径、绝不对 Cloudflare 增加高频轮询。
- 任何 API 响应（含 `GET /api/v1/plugins` 与 `/api/v1/oauth/flows/{id}`）绝不可返回 `access_token`、`refresh_token`、`id_token` 或 `secret` 明文。
- Electron `animus:open-external` IPC 必须拒绝所有非 `https:` 协议的 URL。
- OAuth 回调路由必须校验并原子消费一次性 256-bit `state`（10 分钟过期）。
- 同一个 `OAuthOwner` 的 token 刷新必须走异步单飞互斥锁，防止旋转型 `refresh_token` 因并发刷新失效。
- Webhook 路由在插件未启用或 `webhook` 权限关闭时必须返回 `404`，配置 `webhook_secret` 时必须使用常量时间比对。

## 重点审查边界（Review Focus）
- 将 `write` 权限从开启切为关闭后，重载插件必须立刻从 `PluginRegistry` 注销 `write` 对应的工具，无需重启节点。
- 对 `/api/v1/oauth/callback` 重放已使用或已过期的 `state` 必须返回 `400`，且绝不能覆盖已有 token。
- 多个并发请求同时发现 token 过期时，只允许触发一次上游 refresh 请求，且若厂商未返回新 `refresh_token` 必须保留旧 `refresh_token`。
- 远程 VPS 节点场景下，通过 `POST /api/v1/oauth/complete` 粘贴完整回调 URL（含 `code` 和 `state`）必须能与 loopback 回调走完全相同的换票和校验逻辑。
- 未声明 `permissions` 和 `auth` 的既有插件（如 `plugins/search`）必须保持 100% 向后兼容，零配置变更即可照常工作。

---

### Task 1：彻底移除硬编码的 `channels` 路由、注册表拦截与旧弹窗

**涉及文件：**
- 修改：`node/src/runtime/plugin.rs`（约 385-408 行、463-467 行）
- 修改：`node/src/network/routes_plugins.rs`（约 17-102 行）
- 修改：`client/src/client.ts`（删除 `channel()` 方法）
- 删除：`desktop/src/components/Channels.tsx`
- 修改：`desktop/src/components/PluginManagerModal.tsx`（移除 `Channels` 引用与按钮）
- 测试：`node/tests/`（清理或更新断言旧报错的测试）

**接口变更：**
- 移除：`POST /api/v1/channels`、`PluginRegistry::reviewed_channel`、`AnimusClient.channel`、`<Channels />`。

- [ ] **Step 1：全仓搜索所有残留引用**

运行：`rg -n "reviewed_channel|/api/v1/channels|Channels\.tsx|client\.channel\(" node/ client/ desktop/ scripts/`
预期：列出所有需要清理的调用点和测试用例。

- [ ] **Step 2：清理 `node/src/runtime/plugin.rs`**

删除 `reviewed_channel()` 方法及 `if tool_name.starts_with("channels.")` 硬编码拦截，使 `channels.*` 走标准 `invoke_in_experience` 路径。

- [ ] **Step 3：清理 `node/src/network/routes_plugins.rs`、`client/src/client.ts` 与 `desktop/`**

删除 `POST /api/v1/channels` 路由、`Channels.tsx` 文件、`PluginManagerModal.tsx` 中的渲染入口，以及 `AnimusClient.channel()`。

- [ ] **Step 4：更新受影响的测试并验证编译通过**

运行：`cargo test --manifest-path node/Cargo.toml plugin` 与 `npm --prefix desktop run build`
预期：全部通过，无旧引用残留。

- [ ] **Step 5：提交**

```bash
git add -A
git commit -m "refactor: remove hardcoded channels review route and modal"
```

---

### Task 2：插件声明式权限开关（`read` / `write` / `webhook`）与注册期工具过滤

**涉及文件：**
- 修改：`node/src/runtime/plugin_loader/mod.rs`
- 修改：`node/src/network/routes_plugins.rs`
- 修改：`client/src/types.ts`（或插件类型定义所在文件）
- 测试：`node/src/runtime/plugin_loader/mod.rs`

**接口定义：**
- 产出（`node/src/runtime/plugin_loader/mod.rs`）：
  - `pub struct PluginPermissionDecl { pub key: String, pub label: String, pub description: Option<String>, pub default: bool }`
  - `PluginManifest::permissions: Vec<PluginPermissionDecl>`
  - `PluginManifest::tool_permissions: BTreeMap<String, String>`
  - `PersistedPluginConfig::permissions: BTreeMap<String, bool>`
  - `PluginRecord::permissions: BTreeMap<String, bool>`、`PluginRecord::permission_schema: Vec<PluginPermissionDecl>`
  - `PluginPatch::permissions: Option<BTreeMap<String, bool>>`
  - `pub fn is_permission_enabled(&self, plugin_id: &str, permission: &str) -> bool`
  - `fn is_tool_permitted(plugin_id: &str, tool_name: &str, tool_permissions: &BTreeMap<String, String>, effective_permissions: &BTreeMap<String, bool>) -> bool`

- [ ] **Step 1：在 `node/src/runtime/plugin_loader/mod.rs` 编写失败单测**

覆盖三个场景：
1. 未声明 `permissions` / `tool_permissions` 的旧插件工具默认全部放行。
2. `is_tool_permitted` 同时兼容短名（`"send"`）与全名（`"channels.send"`），`write=false` 返回 `false`，`write=true` 返回 `true`。
3. 通过 `patch` 将 `write` 从 `true` 切为 `false` 并重载后，`PluginRegistry` 中 `read` 工具仍在、`write` 工具已被彻底注销。

- [ ] **Step 2：运行测试确认失败**

运行：`cargo test --manifest-path node/Cargo.toml permission_gating`
预期：因类型与函数尚未实现而失败。

- [ ] **Step 3：实现权限声明、持久化、patch 与注册期过滤**

在 `PluginManager::instantiate_and_register` 中计算 `effective_permissions`（`manifest.permissions` 默认值叠加 `cfg.permissions`），按 `is_tool_permitted` 过滤能力列表后再注册到 `PluginRegistry`；同步更新 `client/src/` 中的 TypeScript 类型。

- [ ] **Step 4：运行测试确认通过**

运行：`cargo test --manifest-path node/Cargo.toml permission_gating`
预期：PASS。

- [ ] **Step 5：提交**

```bash
git add node/src/runtime/plugin_loader/mod.rs node/src/network/routes_plugins.rs client/src/
git commit -m "feat(plugins): add declarative permission switches and registration-time tool gating"
```

---

### Task 3：通用节点级 OAuth 核心模块（支持 PKCE、Device Code、远程回填与单飞刷新）

**涉及文件：**
- 新建：`node/src/runtime/oauth.rs`
- 新建：`node/src/network/routes_oauth.rs`
- 修改：`node/src/runtime/mod.rs`（导出 `oauth`）
- 修改：`node/src/network/mod.rs`（挂入 `routes_oauth::router()` 与公开的 `routes_oauth::public_router()`）
- 修改：`node/src/network/state.rs`（在 `ApiState` 中挂载 `Arc<OAuthManager>`）
- 测试：`node/src/runtime/oauth.rs`（单测 + 本地 mock Axum OAuth 服务端集成测试）

**接口定义：**
- 产出（`node/src/runtime/oauth.rs`）：
  - `pub enum OAuthOwner { Plugin(String), Provider(String) }`
  - `pub enum OAuthFlowKind { AuthorizationCode, DeviceCode }`
  - `pub enum TokenRequestFormat { Form, Json }`
  - `pub struct OAuthSpec { ... }`（含 `provider_label`、`flow`、`authorize_url`、`token_url`、`device_authorization_url`、`scopes`、`scope_by_permission`、`client_id`、`client_id_field`、`client_secret_field`、`pkce`、`token_request_format`、`redirect_uri_override`、`extra_auth_params`、`extra_token_params`、`extra_headers`）
  - `pub struct OAuthTokenRecord { pub access_token: String, pub refresh_token: Option<String>, pub id_token: Option<String>, pub token_type: String, pub expires_at: Option<i64>, pub granted_scopes: Vec<String>, pub metadata: BTreeMap<String, String> }`
  - `pub struct OAuthStatus { pub provider_label: String, pub connected: bool, pub account_hint: Option<String>, pub expires_at: Option<i64>, pub granted_scopes: Vec<String> }`
  - `OAuthManager::start_flow(...)`、`complete_callback(state, code)`、`complete_manual(flow_id, pasted_url_or_code)`、`poll_flow_status(flow_id)`、`ensure_fresh_token(&owner, &spec)`、`disconnect(&owner)`、`status(&owner, provider_label)`
- 路由（`node/src/network/routes_oauth.rs`）：
  - 受保护：`POST /api/v1/oauth/start`、`POST /api/v1/oauth/complete`、`GET /api/v1/oauth/flows/{flow_id}`、`POST /api/v1/oauth/disconnect`
  - 公开（`guard_local_api` 之外，靠一次性 `state` 鉴权）：`GET /api/v1/oauth/callback`

- [ ] **Step 1：编写失败测试（`node/src/runtime/oauth.rs`）**

使用本地临时 `axum` mock OAuth 服务端覆盖以下用例：
1. `AuthorizationCode` 模式：生成 S256 PKCE `code_challenge`，正确拼接 `authorize_url`（合并 `scopes` 与启用权限的 `scope_by_permission`），回调换票成功后落盘，重放同一 `state` 返回 `400`。
2. 过期 `state`（超过 10 分钟）返回 `400`。
3. 远程节点兜底：`complete_manual` 传入完整回调 URL 字符串能正常提取 `code` 和 `state` 并完成换票。
4. `DeviceCode` 模式：获取 `user_code` + `verification_uri`，后台轮询处理 `authorization_pending` 直到换票成功。
5. 并发刷新单飞锁：对同一过期 token 并发发起 5 次 `ensure_fresh_token`，上游 mock token 接口仅被调用 1 次，且响应省略 `refresh_token` 时旧 `refresh_token` 被完整保留。
6. `id_token`（模拟 JWT payload）解析出 `email` / `sub` 写入 `metadata` 并在 `OAuthStatus.account_hint` 脱敏展示，绝不泄露 token 原文。

- [ ] **Step 2：运行测试确认失败**

运行：`cargo test --manifest-path node/Cargo.toml oauth::tests`
预期：FAIL。

- [ ] **Step 3：实现 `node/src/runtime/oauth.rs` 与 `node/src/network/routes_oauth.rs`**

- 使用 `0600` 权限 JSON 文件持久化各 `OAuthOwner` 的 token（后续可直接平滑对接密钥库）。
- 每个 `OAuthOwner` 配独立 `Arc<tokio::sync::Mutex<()>>` 做刷新单飞锁。
- 回调成功且 `owner` 为 `OAuthOwner::Plugin(id)` 时自动触发 `PluginManager::reload_all()`（或单插件重载）。
- 在 `node/src/network/mod.rs` 中将 `routes_oauth::router()` 挂入 `guarded`，将 `routes_oauth::public_router()` 与 `routes_webhooks::router()` 一同挂在 `guarded` 之外。

- [ ] **Step 4：运行测试确认通过**

运行：`cargo test --manifest-path node/Cargo.toml oauth`
预期：PASS。

- [ ] **Step 5：提交**

```bash
git add node/src/runtime/oauth.rs node/src/runtime/mod.rs node/src/network/
git commit -m "feat(oauth): add extensible OAuth 2.0 PKCE & device-code manager for plugins and providers"
```

---

### Task 4：将通用 OAuth 接入插件加载器与驱动插值

**涉及文件：**
- 修改：`node/src/runtime/plugin_loader/mod.rs`（`PluginManifest::auth: Option<OAuthSpec>`、`PluginRecord::auth_status: Option<OAuthStatus>`、`PluginRecord::auth_flow: Option<OAuthFlowKind>`）
- 修改：`node/src/runtime/plugin_loader/mcp_driver.rs`（支持 `${auth.access_token}` 与 `${auth.metadata.<key>}` 插值，并在连接/调用前刷新 token）
- 修改：`node/src/runtime/plugin_loader/cmd_driver.rs`（同步支持 `${auth.access_token}`）
- 测试：`node/src/runtime/plugin_loader/mod.rs`

**接口定义：**
- 消费：`OAuthManager::ensure_fresh_token`、`OAuthManager::status`
- 产出：`PluginRecord` 中返回脱敏后的 `auth_status`，MCP/Cmd 环境变量与 HTTP Header 支持 `${auth.access_token}` 自动注入。

- [ ] **Step 1：编写失败测试验证插件 `${auth.access_token}` 注入与脱敏**

验证：
1. `PluginRecord` 序列化结果包含 `auth_status.connected == true`，且绝不包含 `access_token` / `refresh_token` 字符串。
2. MCP/Cmd 环境变量模板 `"Bearer ${auth.access_token}"` 能正确解析为当前有效 token。

- [ ] **Step 2：运行测试确认失败**

运行：`cargo test --manifest-path node/Cargo.toml plugin_auth_injection`
预期：FAIL。

- [ ] **Step 3：实现 `PluginLoader` 与 `mcp_driver` / `cmd_driver` 集成**

在 `PluginManager` 中持有 `Arc<OAuthManager>`，加载插件时组装 `auth_status`，启动 MCP/Cmd 进程或发起 HTTP MCP 请求前自动调用 `ensure_fresh_token` 注入凭据。

- [ ] **Step 4：运行测试确认通过**

运行：`cargo test --manifest-path node/Cargo.toml plugin_auth_injection`
预期：PASS。

- [ ] **Step 5：提交**

```bash
git add node/src/runtime/plugin_loader/
git commit -m "feat(plugins): wire OAuth token injection and status into plugin loader"
```

---

### Task 5：桌面端 Electron 外部浏览器 IPC 与插件中心 UI（权限开关 + 网页/设备码登录）

**涉及文件：**
- 修改：`desktop/electron/main.ts`（新增 `animus:open-external` IPC，仅允许 `https:` 协议调用 `shell.openExternal`）
- 修改：`desktop/electron/preload.ts` 与 `desktop/src/env.d.ts`（暴露 `openExternal(url: string): Promise<void>`）
- 修改：`client/src/client.ts` 与 `client/src/types.ts`（新增 `startOAuth`、`completeOAuthManual`、`getOAuthFlowStatus`、`disconnectOAuth`）
- 修改：`desktop/src/components/PluginManagerModal.tsx`（在插件卡片内渲染「权限开关」与「账号授权」区块）

**接口定义：**
- 消费：`/api/v1/oauth/*`、`PATCH /api/v1/plugins/{id}`（含 `permissions`）
- 产出：`window.animusDesktop.openExternal(url: string): Promise<void>`

- [ ] **Step 1：在 Electron 主进程与 preload 增加 `animus:open-external`**

严格使用 `new URL(rawUrl).protocol === "https:"` 校验，非 `https:` 直接抛错拒绝，通过后调用 `shell.openExternal(rawUrl)`。

- [ ] **Step 2：在 `client/src/` 补充 OAuth 客户端方法与类型**

实现 `startOAuth(owner, extra?)`、`completeOAuthManual(flowId, callbackInput)`、`getOAuthFlowStatus(flowId)`、`disconnectOAuth(owner)`，以及 `PluginRecord` 的 `permission_schema`、`permissions`、`auth_status` 字段。

- [ ] **Step 3：改造 `desktop/src/components/PluginManagerModal.tsx`**

在插件卡片中新增两个简洁区块：
1. **权限设置（Permissions）**：有 `permission_schema` 时渲染每个权限（如 `读取`、`写入 / 发送`、`Webhook`）的开关与说明，勾选即调用 `onPatchPlugin(rec.id, { permissions })` 实时生效。
2. **账号登录（Account / OAuth）**：有 `auth_status` 时显示已连接状态与账号摘要；点击「前往浏览器登录」调用 `startOAuth({ kind: "plugin", id: rec.id })`，如果是 `authorization_code` 则通过 `openExternal` 打开浏览器并短轮询 `getOAuthFlowStatus` 直到完成自动刷新插件列表，同时提供折叠的「远程节点手动粘贴回调链接」输入框；如果是 `device_code` 则展示验证码与打开链接按钮；已连接时提供「重新授权」与「断开登录」。

- [ ] **Step 4：类型检查与打包验证**

运行：`npm --prefix desktop run build`
预期：编译通过，零 TypeScript 报错。

- [ ] **Step 5：提交**

```bash
git add desktop/ client/
git commit -m "feat(desktop): add plugin permission toggles and OAuth browser sign-in UI"
```

---

### Task 6：插件入站 Webhook 端点（由 `webhook` 权限控制）

**涉及文件：**
- 修改：`node/src/network/routes_plugins.rs`（新增 `public_router()`，挂载 `POST /api/v1/plugins/{plugin_id}/webhook`）
- 修改：`node/src/network/mod.rs`（将 `routes_plugins::public_router()` 挂在 `guard_local_api` 之外）
- 修改：`node/src/runtime/plugin_loader/mod.rs`（提供读取插件 `webhook_secret` 的辅助方法）
- 测试：`node/tests/`（集成测试）

**接口定义：**
- 产出：`POST /api/v1/plugins/{plugin_id}/webhook`（插件禁用或未开 `webhook` 权限返回 `404`；密钥不匹配返回 `401`；校验通过后调用 `<plugin_id>.handle_webhook` 并返回 `200`）。

- [ ] **Step 1：编写失败集成测试**

测试三种情况：
1. `webhook` 权限关闭 -> 返回 `404`。
2. `webhook` 权限开启但 `X-Animus-Webhook-Secret` 错误 -> 返回 `401`。
3. `webhook` 权限开启且密钥正确 -> 触发 `<plugin_id>.handle_webhook` 并返回 `200`。

- [ ] **Step 2：运行测试确认失败**

运行：`cargo test --manifest-path node/Cargo.toml plugin_webhook`
预期：FAIL。

- [ ] **Step 3：实现 `POST /api/v1/plugins/{plugin_id}/webhook`**

校验插件已启用且 `is_permission_enabled(&plugin_id, "webhook") == true`，常量时间校验 `webhook_secret`，将 JSON 载荷交给 `state.plugins.invoke(&format!("{plugin_id}.handle_webhook"), ...)`。

- [ ] **Step 4：运行测试确认通过**

运行：`cargo test --manifest-path node/Cargo.toml plugin_webhook`
预期：PASS。

- [ ] **Step 5：提交**

```bash
git add node/src/network/ node/src/runtime/plugin_loader/ node/tests/
git commit -m "feat(plugins): add webhook-permission-gated inbound plugin webhook route"
```

---

### Task 7：升级 `plugins/channels` 为结构化配置 + OAuth + 权限分级工具并全量验证

**涉及文件：**
- 修改：`plugins/channels/manifest.json`
- 修改：`plugins/channels/server.py`
- 修改：`scripts/tests/test_channels.py`
- 修改：`docs/channels.md`

**接口定义：**
- MCP 工具：
  - `channels.read`（归属 `read` 权限）
  - `channels.send`（归属 `write` 权限）
  - `channels.create_event`（归属 `write` 权限）
  - `channels.handle_webhook`（归属 `webhook` 权限）

- [ ] **Step 1：更新 `plugins/channels/manifest.json`**

将单行 JSON `profiles` 替换为结构化 `config_schema`（`provider` 选择框、`target`、`oauth_client_id`、`oauth_client_secret`、`bot_token`、`webhook_secret` 等），添加 Google OAuth 2.0 PKCE `auth` 声明，添加 `permissions`（`read`、`write`、`webhook`）和 `tool_permissions` 映射，并在 `mcp.env` 注入 `ANIMUS_OAUTH_ACCESS_TOKEN: "${auth.access_token}"`。

- [ ] **Step 2：更新 `plugins/channels/server.py` 与 `scripts/tests/test_channels.py`**

支持基于 OAuth Bearer Token 的 Gmail REST API / Google Calendar API，同时保留 Telegram / Discord / 飞书 / IMAP+SMTP / CalDAV 适配，提供清晰的参数 schema 供模型直接调用，并在 `test_channels.py` 中补充全部工具与 OAuth Bearer mock 测试。

- [ ] **Step 3：重写 `docs/channels.md`**

更新为新的中文使用文档：在插件中心导入插件 -> 配置环境或点击网页登录 -> 勾选 `读取 / 写入 / Webhook` 权限 -> 模型直接调用对应工具。

- [ ] **Step 4：运行全量验证**

运行：
- `python3 -B scripts/tests/test_channels.py`
- `cargo test --manifest-path node/Cargo.toml`
- `npm --prefix desktop run build`
预期：全部通过。

- [ ] **Step 5：提交**

```bash
git add plugins/channels/ scripts/tests/test_channels.py docs/channels.md
git commit -m "feat(channels): migrate to structured config, OAuth login, and permission-gated tools"
```
