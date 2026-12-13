# 通用 OAuth 登录框架与插件权限分级暴露设计文档

**日期：** 2026-12-14
**状态：** 草案待确认

## 1. 背景与设计原则

当前 `channels` 实现（`POST /api/v1/channels`、`PluginRegistry::reviewed_channel`、`node/src/runtime/plugin.rs` 里硬编码的 `tool_name.starts_with("channels.")` 拦截，以及独立的 `Channels.tsx` 人工复核弹窗）存在两个根本问题：

1. **配置反人类：** 用户被迫在 `secret` 框里手写单行 JSON 和静态密钥，无法通过标准的浏览器跳转登录（“使用 ... 登录”）完成授权。
2. **保姆式免责拦截：** 通信工具被强行藏在模型之外，每次发消息都要在专属弹窗里手动点击并弹 `window.confirm`。

Animus 是用户自托管的 copyleft 开源个人 Agent，控制权完全归用户本人，不需要大厂式的免责拒绝与二次弹窗。同时，后续节点不仅要给外部插件做 OAuth 登录，还要支持**模型供应商订阅登录**（例如 GPT/ChatGPT 订阅、Claude 订阅、GitHub Copilot 等），因此 OAuth 必须做成**独立、宽口径的通用认证基础设施**，而不是绑死在插件路由里的特例。

**核心原则：**
- **权限即暴露：** 插件在 `manifest.json` 中声明清晰的能力开关（如 `read`、`write`、`webhook`）与工具映射。用户在插件中心勾选开启哪项权限，节点就直接把对应工具注册并暴露给模型自主调用；未开启的权限压根不注册工具，不做运行时免责弹窗。
- **OAuth 与业务解耦：** 抽象出节点级通用 `OAuthManager`，按归属方（`OAuthOwner::Plugin(id)` / `OAuthOwner::Provider(id)` 等）统一管理网页跳转（PKCE）、设备码（Device Flow）、远程节点手动回填、Token 加密持久化与带并发锁的自动刷新。

---

## 2. 整体架构

### 2.1 移除硬编码的 `channels` 特例与手工弹窗
- 删除 `node/src/network/routes_plugins.rs` 中的 `POST /api/v1/channels` 路由与 `channel` 处理函数。
- 删除 `node/src/runtime/plugin.rs` 中的 `reviewed_channel()` 方法以及 `if tool_name.starts_with("channels.")` 硬编码拦截。
- 删除 `desktop/src/components/Channels.tsx`，移除 `PluginManagerModal.tsx` 中的按钮引用以及 `client/src/client.ts` 中的 `channel()` 方法。

### 2.2 通用 OAuth 认证基础设施（面向插件与未来模型订阅）

新增独立模块 `node/src/runtime/oauth.rs` 与统一路由 `node/src/network/routes_oauth.rs`，不与插件强绑定。

#### 2.2.1 归属方模型（`OAuthOwner`）
```rust
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum OAuthOwner {
    Plugin(String),
    Provider(String), // 预留给后续 GPT/Claude/Copilot 等模型订阅登录
}
```
所有流程发起、回调路由、Token 持久化、刷新与断开均以 `OAuthOwner` 为键，后续接入 GPT 订阅登录时只需提供对应的 `OAuthProviderConfig`，无需重写任何回调或刷新逻辑。

#### 2.2.2 宽口径 OAuth 规格（`OAuthSpec`）
支持主流厂商（Google、OpenAI/ChatGPT 订阅、GitHub、Discord、飞书等）的协议差异：
- `flow`:
  - `authorization_code`（默认）：浏览器跳转 + PKCE S256 + 本地 loopback 回调（`http://127.0.0.1:<port>/api/v1/oauth/callback`，也支持通过 `redirect_uri_override` 或临时端口兼容对回调地址有固定要求的厂商）。
  - `device_code`（RFC 8628）：向 `device_authorization_url` 申请 `user_code` 与 `verification_uri`，展示给用户在浏览器打开并确认，节点按 `interval` 轮询换票（天然适合无头 VPS 与 Copilot 类登录）。
- `token_request_format`: `form`（默认 `application/x-www-form-urlencoded`）或 `json`（`application/json`，兼容部分吃 JSON 的厂商）。
- `pkce`: 布尔值（默认 `true`，S256）。
- `scopes` 与 `scope_by_permission`：基础 scopes + 按当前已开启权限动态合并的 scopes。
- `client_id` / `client_secret`：既支持直接内嵌公开 Client ID（PKCE 公开客户端，如桌面端/订阅客户端），也支持指向插件设置字段（`client_id_field` / `client_secret_field`）由用户自填。
- `extra_auth_params` / `extra_token_params` / `extra_headers`：透传各厂商特有参数（如 Google 的 `access_type=offline&prompt=consent`，OpenAI/OIDC 的 `audience` / `originator` 等）。

#### 2.2.3 凭据存储与并发安全刷新（`OAuthTokenRecord`）
```rust
pub struct OAuthTokenRecord {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,       // OIDC/订阅登录常需从中提取 account_id / email / plan
    pub token_type: String,             // 默认 "Bearer"
    pub expires_at: Option<i64>,        // Unix 秒级时间戳
    pub granted_scopes: Vec<String>,
    pub metadata: BTreeMap<String, String>, // 如 email、account_id、plan_type
}
```
- **持久化：** 独立存放在节点数据目录下的受保护文件（`0600` 权限，后续可无缝接入本地密钥库），对外 API 仅返回脱敏后的 `OAuthStatus`（`connected`、`provider_label`、`account_hint`、`expires_at`、`granted_scopes`），绝不泄露任何 token 原文。
- **单飞刷新锁（Single-flight Refresh）：** 许多厂商（含 OpenAI 等订阅 OAuth）使用**一次性旋转 `refresh_token`**，若多个并发请求同时触发刷新会导致第二次刷新失效。`OAuthManager` 为每个 `OAuthOwner` 维护独立的异步互斥锁，进入锁后二次检查 `expires_at`，避免重复刷新；且刷新响应未返回新 `refresh_token` 时自动保留旧值。
- **远程/无头节点兜底（手动回填）：** 提供 `POST /api/v1/oauth/complete`，支持用户把浏览器跳转后的完整回调 URL 或 `code` 直接粘贴回桌面端完成换票，解决节点跑在远程 VPS、浏览器开在本机无法直连 `127.0.0.1` 的问题。

#### 2.2.4 统一 HTTP 路由（`routes_oauth.rs`）
- `POST /api/v1/oauth/start`（受本地鉴权保护）：发起授权，返回 `{ flow_id, flow, authorize_url?, verification_uri?, user_code?, expires_in }`。
- `GET /api/v1/oauth/callback`（挂载在 `guard_local_api` 之外，仅靠一次性 256-bit `state` + 10 分钟 TTL 鉴权）：消费 `state`，换取并落盘 token，若归属为 `Plugin(id)` 则触发该插件热重载，返回简洁中文/多语言 HTML 成功页。
- `POST /api/v1/oauth/complete`（受本地鉴权保护）：手动粘贴回调 URL 或 `code` 完成授权（用于远程 VPS 场景）。
- `GET /api/v1/oauth/flows/{flow_id}`（受本地鉴权保护）：前端查询授权进度（`pending` / `completed` / `failed` / `expired`）。
- `POST /api/v1/oauth/disconnect`（受本地鉴权保护）：清除指定 `owner` 的 token，若为插件则触发重载。

### 2.3 插件声明式权限开关（`read` / `write` / `webhook`）

在 `PluginManifest`（`node/src/runtime/plugin_loader/mod.rs`）新增：
- `permissions: Vec<PluginPermissionDecl>`：声明插件中心展示的权限开关（`key`、`label`、`description`、`default`）。
- `tool_permissions: BTreeMap<String, String>`：将工具名（兼容短名如 `"send"` 与完整名如 `"channels.send"`）映射到权限键（如 `"read"`、`"write"`、`"webhook"`）。未配置映射的工具在插件启用时默认可用，保证现有旧插件 100% 兼容。
- `auth: Option<OAuthSpec>`：可选的网页 OAuth 声明。

在 `PersistedPluginConfig` 与 `PluginPatch` 中新增 `permissions: BTreeMap<String, bool>`，随 `plugins.json` 持久化。

**注册期直接过滤（无运行时拦截）：**
- `PluginManager::instantiate_and_register` 加载插件工具后，按用户开启的 `effective_permissions` 过滤工具列表再注册进 `PluginRegistry`。
- 开了 `read` 就把读工具暴露给模型，开了 `write` 就把写/发工具暴露给模型，开了 `webhook` 就激活入站 webhook 并注册对应工具；没开就不注册。用户在插件中心切换开关后调用 `PATCH /api/v1/plugins/{id}`，自动重载即时生效。
- MCP/Command 驱动的模板插值新增 `${auth.access_token}` 与 `${auth.metadata.<key>}`，启动或调用前经 `OAuthManager::ensure_fresh_token` 自动保证 token 有效。

### 2.4 插件入站 Webhook（`webhook` 权限控制）
- 在 `node/src/network/routes_plugins.rs` 挂载公开路由 `POST /api/v1/plugins/{plugin_id}/webhook`（位于 `guard_local_api` 之外，与 `routes_webhooks` 并列）。
- 仅当插件已启用且用户开启了 `webhook` 权限时放行，否则返回 `404`。
- 若插件配置了 `webhook_secret`，对请求头 `X-Animus-Webhook-Secret` 执行常量时间比对，不匹配返回 `401`。
- 校验通过后调用该插件注册的 `<plugin_id>.handle_webhook` 工具处理载荷。

### 2.5 桌面端插件中心与 Electron 外部浏览器拉起
- Electron 主进程 `desktop/electron/main.ts` 新增 `animus:open-external` IPC（严格校验仅允许 `https:` 协议后调用 `shell.openExternal`），并经 `preload.ts` 暴露。
- `PluginManagerModal.tsx` 在插件卡片中新增两个通用区块：
  - **权限开关区**：根据 `permission_schema` 渲染 `读 / 写 / Webhook` 等开关，勾选即保存重载。
  - **账号登录区**：当插件声明了 `auth` 时，显示连接状态与账号摘要、提供「前往浏览器登录」按钮（自动打开系统浏览器并轮询进度）、提供「粘贴回调链接完成授权」折叠兜底入口（方便远程节点），以及「断开登录」按钮。

### 2.6 升级 `plugins/channels` 示例插件
- 去掉单行 JSON `profiles` 写法，改为结构化 `config_schema` 字段 + Google OAuth 2.0 `auth` 声明 + `read` / `write` / `webhook` 权限开关及 `tool_permissions` 映射。
- 暴露 `channels.read`、`channels.send`、`channels.create_event`、`channels.handle_webhook` 标准 MCP 工具，由模型按开启的权限自主调用，并同步更新 `docs/channels.md` 与测试。

---

## 3. 非目标
- 不做运行时二次弹窗确认或免责式拒绝层。
- 不搭建中心化 OAuth 中转服务器，所有授权与 token 均留在用户自己的节点上。
- 不向 Cloudflare Workers/D1 增加任何轮询流量。
