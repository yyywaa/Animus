# 通用插件 Webhook 触发引擎、多账号 Auth 与多邮箱路由插件设计

**日期：** 2026-12-15  
**状态：** 草案待审批  

---

## 1. 意图与目标

Animus 当前已经具备基础的插件权限分级（`permissions` / `tool_permissions`）、节点级 Auth（`oauth2` 与 `credentials`）以及两套彼此割裂的 Webhook 入口：

1. `POST /api/v1/plugins/{plugin_id}/webhook` 仅校验单一固定头 `x-animus-webhook-secret`，调用 `{plugin_id}.handle_webhook` 后把结果直接作为 HTTP 响应丢弃，**无法触发唤醒角色、没有路由过滤、没有去重冷却、没有投递日志**。
2. `POST /api/v1/webhooks/{character_id}/{rule_id}` 能唤醒单个角色，但只接收裸文本，**无法经过插件做第三方平台验签、握手挑战响应与结构化解析**，也无法把同一外部事件按规则分发给多个角色。

同时，现有 `OAuthManager` 每个插件仅支持绑定单一账号（`OAuthOwner::Plugin(plugin_id)`），无法支撑“一个邮件插件同时挂载多个不同类型邮箱”的真实场景；现有 `plugins/channels/` 中内置的 `mail` / `google_gmail` 仅支持单账号基础读写，缺少多账号路由、完整邮件管理能力与多格式入站 Webhook 解析。

**核心目标：**
- **把插件 Webhook 触发做透（全插件通用）**：建立统一的“节点接收原始 HTTP 请求 → 插件验签与标准化解析 → 节点去重/冷却/投递审计 → 统一 `WakeRule` 匹配并唤醒角色”闭环，彻底消除双轨触发体系，任何未来插件（邮件、GitHub、飞书、日历、监控等）均可直接复用。
- **升级 Auth 底座支持单插件多账号与多认证配置**：允许单个插件挂载多个账号，并允许同一插件内不同账号分别使用 `credentials`（如 IMAP/SMTP）或 `oauth2`（如 Gmail / Outlook OAuth），同时保持现有单账号插件 100% 向后兼容。
- **构建纯 Python 标准库的多邮箱路由插件（`plugins/mail/`）**：零第三方依赖，支持多账号统一路由（IMAP/SMTP、Gmail OAuth、Outlook OAuth、纯 Webhook 通道），全套操作按细粒度权限（`read` / `draft` / `send` / `manage` / `download` / `webhook`）交由用户在插件中心自主开放，入站 Webhook 原生兼容主流邮件转发与服务商格式。
- **补齐 Desktop 插件中心 UI**：为所有支持 Webhook 的插件提供统一的触发规则配置、URL 复制、投递历史查看与测试发送面板；为多账号插件提供多账号增删、默认账号切换与连接测试界面。

**非目标与反目标：**
- **不在 Cloudflare Workers / D1 上增加任何轮询流量**：所有 Webhook 接收、投递日志、去重状态与邮箱凭据均留在用户自己的节点本地；同步只发生在角色 `WakeRule` 事件变更时。
- **不在本迭代内置后台常驻 IMAP 轮询 / IDLE 守护进程**：无原生 Webhook 的传统 IMAP 邮箱现阶段通过转发至 Cloudflare Email Routing / Webhook 网关或主动工具查询使用；但本设计保证未来可无缝挂载本地 IMAP IDLE 转发器到同一 Webhook 入口，无需改动触发底座。
- **不将明文密码或 OAuth Token 暴露给模型 Prompt 或通过大量环境变量泄漏**：多账号敏感凭据通过 `0600` 受控本地文件或按需刷新提供给插件进程，绝不注入模型上下文。
- **不在 `plugins/mail/` 中引入任何第三方 Python 包**：严格使用 Python 标准库，与 `plugins/xuexitong/` 保持一致的零依赖交付水准。
- **不保留双轨 Webhook 触发配置**：绝不在插件层另建一套与 `WakeRule` 平行的规则存储，所有角色唤醒订阅统一收口到核心 `WakeRule`。

---

## 2. 方案对比与选型

在设计阶段我们评估了三条路线：

1. **方案 A：插件层独立维护节点本地 Webhook 规则（`plugin_webhooks.json`）**
   - 节点在插件层单独存储路由规则，不改动 `core/event.rs` 的 `WakeTriggerKind`。
   - **放弃原因**：与现有 `CoreState.wake_rules` 形成双轨触发系统；规则无法跟随角色跨设备同步，也无法被角色通过 `wake.*` 工具统一查看或管理。
2. **方案 B（已选定）：统一 `WakeRule`（新增 `PluginEvent`）+ 节点级通用插件 Webhook 总线 + 多账号 Auth + 纯标准库 `plugins/mail/`**
   - 物理入口、原始请求透传、插件验签解析、投递审计与去重放在节点插件层；角色的事件订阅规则直接升格为 `WakeTriggerKind::PluginEvent`，复用现有 `WakeRule` 账本、冷却与 `spawn_external_wake` 管线；Auth 底座同步升级支持单插件多账号与多认证配置。
   - **取舍**：需要改动核心 `WakeTriggerKind` schema、扩展 `OAuthManager` 并在插件中心增加两个通用面板；但项目处于初期没有历史包袱，这是架构最干净、无双轨、且彻底把 Webhook 与多账号底座做透的方案。
3. **方案 C：仅在 `plugins/mail/` 内部硬编码回调 `/api/v1/webhooks/{character_id}/{rule_id}`**
   - 节点核心几乎零改动，由邮件插件自己转发唤醒请求。
   - **放弃原因**：每个需要 Webhook 的插件都得重复实现路由、去重、冷却与日志，插件中心无法统一管理，违背“把 Webhook 做透、不仅服务邮箱”的核心诉求。

---

## 3. 第一部分：通用插件 Webhook 触发引擎

### 3.1 公开入站路由（`node/src/network/routes_plugins.rs`）

扩展现有 `public_router()`（位于 `guard_local_api` 之外，允许公网/隧道/第三方服务直连）：

- `POST /api/v1/plugins/{plugin_id}/webhook`
- `POST /api/v1/plugins/{plugin_id}/webhook/{channel}`
- `GET /api/v1/plugins/{plugin_id}/webhook` 与 `GET /api/v1/plugins/{plugin_id}/webhook/{channel}`（仅用于支持第三方平台 Webhook URL 验证握手，如 Slack/飞书/Meta/Cloudflare 回调校验；不产生唤醒事件除非插件显式返回）

**请求处理流程：**
1. 检查目标插件是否存在、已启用且 `webhook` 权限已开启；否则返回 `404 Not Found`。同时读取插件的 `character_scope`：若该插件绑定了特定角色（`Some(char_id)`），调用 `{plugin_id}.handle_webhook` 时必须传入该 `character_scope`（以命中 `PluginRegistry` 中作用域隔离的工具条目），且后续事件分发严格限定只匹配该角色的 `PluginEvent` 规则，绝不跨角色触发。
2. 请求体大小硬限制 **2 MiB**（超出直接返回 `413 Payload Too Large`）。
3. 读取原始字节 `raw_body`、HTTP `method`、全部小写规范化的 `headers`（跳过 hop-by-hop 头）、`query` 参数字典以及可选 `channel`（路径段，仅允许 `[a-zA-Z0-9._-]`）。
4. **向后兼容的快速 secret 检查与 fail-closed 约束**：
   - 若插件 `manifest.json` 未声明 `"webhook_auth_mode": "plugin"`：当插件 settings 中配置了非空 `webhook_secret` 时，节点用 `constant_time_eq` 校验 `x-animus-webhook-secret`；若未配置 `webhook_secret`，公网入口**默认 fail-closed 拒绝（401）**，避免裸奔唤醒模型。
   - 若插件声明 `"webhook_auth_mode": "plugin"`（如 `plugins/mail/`）：节点跳过单一头校验，把 `headers` + `raw_body` 完整交给插件自行做多协议验签（HMAC-SHA256 / Svix / Mailgun / Bearer / 自定义头），并将 `webhook_secret` 注入插件运行环境供其比对；插件内部同样遵守 **fail-closed**（账号级与全局密钥均缺失时返回 `accepted: false, http_status: 401`）。
5. 构造统一入参调用 `{plugin_id}.handle_webhook`（公网入口始终强制 `"is_test": false`）：
   ```json
   {
     "method": "POST",
     "channel": "work",
     "is_test": false,
     "headers": { "content-type": "application/json", "svix-signature": "..." },
     "query": { "token": "..." },
     "raw_body_utf8": "...",
     "raw_body_base64": "...",
     "json_body": { "...": "..." }
   }
   ```
   （当 `raw_body` 为合法 UTF-8 时填充 `raw_body_utf8`，始终提供 `raw_body_base64` 以免二进制或非 UTF-8 原始 MIME 邮件损坏；`json_body` 仅在可解析为 JSON 时填充。）

### 3.2 插件 Webhook 标准返回契约

`{plugin_id}.handle_webhook` 返回的 JSON 遵循统一契约（兼容老插件仅返回任意 JSON 的情况：若未包含 `events` 字段且未报错，视为 `accepted: true, events: []`）：

```json
{
  "accepted": true,
  "reject_reason": null,
  "http_status": 200,
  "http_headers": { "content-type": "application/json" },
  "http_body": { "ok": true },
  "events": [
    {
      "event_type": "mail.received",
      "source": "work",
      "dedup_key": "<20261215.abc@example.com>",
      "summary": "New email from alice@lab.edu: Re: DFT barrier results",
      "occurred_at_ms": 1765808000000,
      "data": {
        "account": "work",
        "from": "alice@lab.edu",
        "to": "me@example.com",
        "subject": "Re: DFT barrier results",
        "snippet": "Hi, attached is the updated table...",
        "message_id": "<20261215.abc@example.com>",
        "has_attachments": true
      }
    }
  ]
}
```

- 若 `accepted == false`：节点记录 `rejected` 投递日志，返回 `http_status.unwrap_or(401)` 与 `http_body`（不触发任何角色）。
- 若 `accepted == true` 且 `events` 为空（例如平台 challenge 握手响应）：记录 `ignored` 日志，直接按 `http_status` / `http_headers` / `http_body` 返回。
- 若 `accepted == true` 且 `events` 非空：进入节点通用事件分发器，HTTP 响应立即返回 `http_status.unwrap_or(202)`（唤醒异步执行，不阻塞第三方 Webhook 回调超时）。

### 3.3 统一角色唤醒规则：`WakeTriggerKind::PluginEvent`

在 `node/src/core/event.rs` 的 `WakeTriggerKind` 中新增一等公民变体（与 `Once`、`Interval`、`Webhook`、`BashCondition` 并列）：

```rust
PluginEvent {
    plugin_id: String,
    /// Optional event type filter (e.g. "mail.received" or "mail.*"). Empty/None matches all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    event_type: Option<String>,
    /// Optional source/account filter (e.g. "work" or "*"). Empty/None matches all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    /// Optional channel filter matching `/webhook/{channel}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    /// Key-value field filters against `event.data` (dot-path -> case-insensitive glob/substring).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    filters: BTreeMap<String, String>,
}
```

**匹配、去重、冷却与路由语义：**
1. **角色规则索引**：`ApiState` 维护本地字符集的 `PluginEvent` 规则索引（启动时及每次 `WakeRuleCreated` / `WakeRuleDeleted` / `WakeRuleToggled` 或同步拉取变更时刷新），避免每次 Webhook 到达都全盘重放所有角色 SQLite 事件。
2. **节点归属检查**：遵循现有 `target_device` 平权语义——若规则设置了 `target_device` 且不等于当前节点 `device_id`，则跳过；未设置则由收到 Webhook 的节点就近触发。
3. **条件匹配**：
   - `plugin_id` 精确匹配；
   - `event_type`、`source`、`channel` 若配置则支持不区分大小写 glob 匹配（复用 `wake.rs` 已有 glob 语义）；
   - `filters` 中每一项 `path -> pattern` 必须全部满足（AND 语义）：从 `event.data` 按点分路径取值（字符串直接匹配，数组任一元素匹配即通过，布尔/数字转字符串），若 `pattern` 含 `*` 或 `?` 则走不区分大小写 glob，否则走不区分大小写子串包含。
4. **去重（Deduplication）**：若事件携带非空 `dedup_key`，以 `(character_id, rule_id, dedup_key)` 为键在节点本地去重表（TTL 默认 24 小时，持久化到 `data_root/plugin_webhook_state.json`，上限 5000 条 LRU 淘汰）中查重，命中则标记 `deduped` 不重复唤醒。
5. **冷却（Cooldown）**：复用现有 `state.try_acquire_wake_cooldown(rule_id, rule.cooldown_secs, now_ms)`，处于冷却期则标记 `cooled_down`。
6. **触发唤醒**：拼装结构化上下文并调用 `state.spawn_external_wake(character_id, trigger_text)`：
   ```text
   [wake:plugin_event] plugin="mail" event="mail.received" source="work" rule="导师重要邮件" id=<rule_id> device=<device_id>
   prompt: <rule.prompt>
   summary: <event.summary>
   data:
   <pretty JSON truncated to MAX_WAKE_STDOUT_BYTES>
   ```
7. **`wake.*` 工具同步支持**：`wake.create` 新增 `kind: "plugin_event"` 参数支持；`wake.list` 正常返回包含 `plugin_id`、`event_type`、`source`、`channel`、`filters` 的规则摘要。

### 3.4 节点级 Webhook 管理、审计日志与测试 API

在 `routes_plugins.rs` 的受保护路由（`guard_local_api` 之内）中新增通用管理接口，适用于**任何**插件：

- `GET /api/v1/plugins/{plugin_id}/webhooks/rules`：汇总本机所有角色中 `plugin_id == {plugin_id}` 的 `PluginEvent` 规则（若插件设置了 `character_scope`，仅返回该角色的规则；返回 `character_id`、`character_name` 及完整 `WakeRule`）。
- `POST /api/v1/plugins/{plugin_id}/webhooks/rules`：为指定 `character_id` 写入一条 `WakeRuleCreated` 事件（若插件设置了 `character_scope` 且与目标 `character_id` 不一致则返回 `403 Forbidden`；`wake.create` 同步执行同等隔离校验；内部直接复用角色事件流追加与同步通知，单一事实来源）。
- `PATCH /api/v1/plugins/{plugin_id}/webhooks/rules/{character_id}/{rule_id}`：启用/停用或更新规则（追加对应事件）。
- `DELETE /api/v1/plugins/{plugin_id}/webhooks/rules/{character_id}/{rule_id}`：删除规则（追加 `WakeRuleDeleted` 事件）。
- `GET /api/v1/plugins/{plugin_id}/webhooks/deliveries?limit=50`：读取最近投递审计记录（环形缓冲上限 200 条，持久化至 `data_root/plugin_webhook_deliveries.json`，自动脱敏 `authorization` / `secret` / `signature` 头并截断过长 body）。
- `POST /api/v1/plugins/{plugin_id}/webhooks/test`：受 `guard_local_api` 保护的本地调试入口，接受 `{ channel?, headers?, payload, dry_run?: bool }`，由节点注入 `"is_test": true` 调用 `{plugin_id}.handle_webhook`（插件在 `is_test == true` 且请求头未自带签名时跳过验签直接走完整解析，若调用方主动传了签名头则仍可真实测试验签），再走规则匹配流程；`dry_run: true` 时仅返回解析出的标准事件与将命中的规则列表而不真正唤醒角色，`dry_run: false` 时执行完整唤醒并写入投递日志。

---

## 4. 第二部分：通用多账号 Auth 底座升级

### 4.1 多账号 Owner 与多认证配置（`node/src/runtime/oauth.rs`）

1. **扩展 `OAuthOwner`**：
   ```rust
   #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
   #[serde(tag = "kind", rename_all = "snake_case")]
   pub enum OAuthOwner {
       Plugin(String),
       PluginAccount { plugin_id: String, account_id: String },
       Provider(String),
   }
   ```
   - `PluginAccount` 的存储键为 `plugin:{plugin_id}:account:{account_id}`（`account_id` 仅允许 `[a-zA-Z0-9._-]`，长度 1..=64）。
   - 原有 `Plugin(id)` 与 `Provider(id)` 的序列化和存储键完全保持不变，已有 `oauth_tokens.json` 零迁移成本。

2. **扩展 `OAuthSpec` 支持多账号与多认证 Profile**：
   - `multi_account: bool`（默认 `false`）：声明该插件支持同时绑定多个账号。
   - `profiles: Vec<AuthProfileSpec>`（默认空）：当 `multi_account == true` 且同一插件支持多种认证协议（例如 `mail` 同时支持 `imap_smtp` 表单登录、`gmail_oauth` Google OAuth、`outlook_oauth` Microsoft OAuth、`webhook_only` 入站通道）时，每个 profile 独立声明自己的 `id`、`label`、`kind`（`"oauth2"` | `"credentials"`）、`fields`、`verify_command` 或 OAuth endpoints/scopes。
   - `OAuthTokenRecord` 新增可选元字段：`profile_id: Option<String>`、`is_default: bool`（同一插件内至多一个默认账号，删除默认账号时自动将剩余首个账号提升为默认）。

3. **多账号受控注入机制（避免敏感凭据塞进环境变量）**：
   - 单账号插件继续使用 `${auth.access_token}`、`${auth.secret.<key>}` 等模板插值。
   - 多账号插件在启动 MCP 进程前，节点将属于该插件的所有账号记录（并在需要时自动对 OAuth 账号执行 `ensure_fresh_token`）写入节点数据目录下的受控快照文件：`data_root/runtime_auth/{plugin_id}_accounts.json`（Unix 强制 `0600` 权限，原子临时文件替换写入），并通过新模板变量 `${auth.accounts_file}` 注入给插件进程（如 `ANIMUS_MAIL_ACCOUNTS_FILE`）。
   - 同时为避免长驻 MCP 进程中 OAuth access token 过期后读到旧快照：节点在收到 MCP 工具调用前（或每当该插件下有 OAuth token 接近过期时）自动刷新并原子更新该 `{plugin_id}_accounts.json`，插件每次按需读取最新文件（带 mtime 缓存）即可无感拿到最新 token，无需频繁重启子进程。

4. **多账号 Auth HTTP API（`node/src/network/routes_oauth.rs`）**：
   - 保持全部现有 `/api/v1/oauth/*` 路由兼容；`POST /api/v1/oauth/start`、`POST /api/v1/oauth/credentials`、`POST /api/v1/oauth/disconnect` 均可接受 `owner: { kind: "plugin_account", plugin_id, account_id }` 与可选 `profile_id`。
   - 新增 `GET /api/v1/oauth/accounts/{plugin_id}`：返回该插件的全部已绑定账号脱敏摘要列表（`account_id`、`profile_id`、`account_hint`、`connected`、`is_default`、`expires_at`、`metadata`，**绝不返回 secrets 或 token**）以及可选 `profiles` schema。
   - 新增 `PATCH /api/v1/oauth/accounts/{plugin_id}/{account_id}/default`：切换默认账号并触发快照更新与插件重载。

---

## 5. 第三部分：纯标准库多邮箱路由插件（`plugins/mail/`）

### 5.1 目录结构与零依赖原则

```text
plugins/mail/
├── manifest.json          # 插件声明：多账号 Auth profiles、6 档权限、webhook_auth_mode: "plugin"
├── server.py              # 纯标准库 MCP stdio 服务器 + 工具路由入口
├── router.py              # 多账号加载器（读取 accounts_file）与驱动分发路由器
├── auth_helper.py         # credentials 模式的 verify_command（IMAP/SMTP 真实连通性校验 & webhook_only 校验）
├── drivers/
│   ├── imap_smtp.py       # 通用 IMAP4_SSL / SMTP_SSL / STARTTLS 驱动 + 常见邮箱预设（QQ/163/Gmail/Outlook/Fastmail/iCloud）
│   ├── gmail_oauth.py     # Gmail REST API v1 驱动（OAuth2 Bearer）
│   ├── outlook_oauth.py   # Microsoft Graph Mail API 驱动（OAuth2 Bearer）
│   └── webhook_only.py    # 纯入站 Webhook 账号驱动（本地环形收件缓存，支持 list/get/search 只读查阅）
├── webhook_parsers.py     # 多协议入站 Webhook 验签与 MIME/JSON 解析器
└── test_mail.py           # 单元测试（路由、MIME 解析、各家 Webhook 验签、路径安全边界、权限映射）
```

全部代码仅依赖 Python 3 标准库（`imaplib`、`smtplib`、`email`、`ssl`、`urllib.request`、`hmac`、`hashlib`、`base64`、`json`、`pathlib`）。

### 5.2 多认证 Profile 配置

`plugins/mail/manifest.json` 声明 `multi_account: true`，包含四个 Auth Profile：

1. **`imap_smtp`**（`kind: "credentials"`）：
   - 表单字段：`account_id`（账号别名如 `qq` / `school`）、`preset`（`custom` / `qq` / `163` / `126` / `gmail_app` / `outlook_app` / `icloud` / `fastmail`）、`email`、`password`（授权码/应用密码，`secret`）、`imap_host`、`imap_port`（默认 993）、`smtp_host`、`smtp_port`（默认 465）、`smtp_security`（`ssl` | `starttls`）。
   - `verify_command: ["python3", "auth_helper.py"]`：按 preset 补全未填主机/端口，真实建立 TLS 连接验证 IMAP 登录与 SMTP 认证（超时 15 秒），失败返回清晰错误原因（绝不回显密码），成功返回 `account_hint`（如 `user@qq.com (IMAP/SMTP)`）。
2. **`gmail_oauth`**（`kind: "oauth2"`）：
   - Google Authorization Code + PKCE，按已开启权限动态请求 scope（`read` → `gmail.readonly`，`send`/`draft` → `gmail.compose` + `gmail.send`，`manage` → `gmail.modify`）。
   - 复用插件设置中的 `google_oauth_client_id` / `google_oauth_client_secret`。
3. **`outlook_oauth`**（`kind: "oauth2"`）：
   - Microsoft Identity Platform v2 Authorization Code + PKCE（`common` 租户），按权限动态请求 `Mail.Read` / `Mail.Send` / `Mail.ReadWrite` + `offline_access`。
   - 复用插件设置中的 `microsoft_oauth_client_id` / `microsoft_oauth_client_secret`。
4. **`webhook_only`**（`kind: "credentials"`）：
   - 用于 Cloudflare Email Routing、Resend、Mailgun、Postmark 等纯入站通道，字段：`email`（绑定的收件地址或域名）、`provider`（`auto` / `cloudflare` / `resend` / `mailgun` / `postmark` / `generic`）、`signing_secret`（`secret`，用于该账号/通道独立验签，可选，留空时回退插件全局 `webhook_secret`）。
   - **本地收件缓存与只读范围（实现定案）**：`webhook_only` 账号在收到入站邮件时，将解析后的邮件元数据与纯文本正文（单封正文上限 64 KiB）追加写入节点本地 `0600` 环形文件缓存（每个账号最多保留最近 200 封），从而支持 `list_messages`、`get_message` 与 `search_messages` 查阅长邮件全文；`send_email` / `manage` / `download_attachment` 对纯入站 `webhook_only` 账号返回明确的不支持提示（如需发信可另配对应的 SMTP / OAuth 账号）。

### 5.3 细粒度权限与工具矩阵（用户自主开放）

在 `manifest.json` 中声明 6 个独立权限开关，全部由用户在插件中心自由勾选：

| 权限 Key | 默认值 | 暴露工具 | 说明 |
| --- | --- | --- | --- |
| `read` | `true` | `list_accounts`, `list_folders`, `list_messages`, `get_message`, `search_messages` | 只读查询邮箱列表、目录、邮件列表、全文与搜索 |
| `draft` | `false` | `create_draft`, `update_draft` | 创建与修改草稿（不发送） |
| `send` | `false` | `send_email`, `reply_email`, `forward_email` | 发送、回复与转发邮件 |
| `manage` | `false` | `mark_read`, `mark_unread`, `flag_message`, `move_message`, `archive_message`, `delete_message` | 变更邮件状态、移动文件夹、归档与删除 |
| `download` | `false` | `download_attachment` | 下载附件至受控 `download_dir`（严格防路径穿越） |
| `webhook` | `false` | `handle_webhook` | 开启 `/api/v1/plugins/mail/webhook` 入站接收与事件触发 |

所有业务工具均接受可选参数 `account`（账号别名或邮箱地址）；不传时路由至默认账号，传错别名时返回已配置账号列表提示。

### 5.4 入站 Webhook 路由器（`webhook_parsers.py`）

`mail.handle_webhook` 接收节点透传的原始请求，按以下路由策略定位账号、验签并解析：

1. **账号/通道定位与密钥回退（Fail-Closed）**：优先按 URL 路径中的 `channel` 匹配对应 `account_id`；若该账号配置了独立 `signing_secret` 则优先使用，若目标账号是未配独立密钥的 `imap_smtp` / `gmail_oauth` / `outlook_oauth` / `webhook_only` 账号（或未传 `channel`），统一回退至插件全局 `webhook_secret`。**当且仅当 `is_test == true` 且请求头未携带签名时允许跳过验签**；公网请求若账号级与全局密钥均为空，必须 fail-closed 返回 `accepted: false, http_status: 401`。未传 `channel` 时根据解析出的 `to` 地址反查匹配的已配置邮箱账号作为 `source`。
2. **协议识别与验签**：
   - **Resend**：检测到 `svix-id` + `svix-timestamp` + `svix-signature` 时，按 Svix 规范校验 `HMAC-SHA256(secret, "{svix-id}.{svix-timestamp}.{raw_body}")` 与 5 分钟时间戳窗口。
   - **Mailgun**：校验 `signature.timestamp`、`signature.token`、`signature.signature` 的 `HMAC-SHA256`。
   - **Postmark**：校验自定义 `X-Animus-Webhook-Secret` 或 Basic Auth，解析 Postmark Inbound JSON（`FromFull`、`ToFull`、`Subject`、`TextBody`、`HtmlBody`、`MessageID`、`Attachments`）。
   - **Cloudflare Email Routing / 通用 JSON / Raw RFC822 MIME**：校验 `X-Animus-Webhook-Secret` 或 `X-Hub-Signature-256`（`sha256=<hex>`）；当 `Content-Type` 为 `message/rfc822` 或 JSON 中含 `raw_mime` / `raw` 字段时，直接用 Python 标准库 `email.message_from_bytes(..., policy=email.policy.default)` 完整解析 MIME 头、纯文本正文（HTML 剥离回退）与附件元数据列表。
3. **标准事件输出**：统一产出 `event_type: "mail.received"`，将 `Message-ID`（无则回退 `sha256(from + to + subject + date + raw_body[:256])`）作为 `dedup_key`，`summary` 为简洁可读的一行摘要，`data` 包含 `account`、`provider`、`from`、`to`、`cc`、`subject`、`date`、`message_id`、`snippet`（最多 1000 字符）、`attachments`（仅文件名、MIME 类型与字节数）。

---

## 6. 第四部分：Desktop 插件中心 UI

在 `desktop/src/components/PluginManagerModal.tsx`（必要时拆出独立子组件 `PluginAccountsPanel.tsx` 与 `PluginWebhookPanel.tsx` 以保持可读性）新增两块通用能力：

1. **多账号管理区（当插件 `auth.multi_account === true` 时展示）**：
   - 展示已连接账号列表：别名、邮箱/账号摘要、认证方式标签、默认标记、“设为默认”按钮、“移除”按钮。
   - 点击“添加账号”弹出/展开选择认证 Profile（如 IMAP/SMTP、Gmail OAuth、Outlook OAuth、Webhook 通道）：`credentials` 走动态表单（IMAP/SMTP 选择预设时自动填入默认主机与端口）并调用 `verify_command` 实时反馈校验结果；`oauth2` 复用现有 PKCE 弹窗/手动回调粘贴流程。
2. **通用 Webhook 触发区（对所有在 `permission_schema` 中声明了 `webhook` 权限的插件展示）**：
   - 顶部显示当前节点的 Webhook 基础地址（支持一键复制 `.../api/v1/plugins/{id}/webhook` 及按账号生成的 `.../webhook/{account_id}`）和开启状态提示。
   - **触发规则列表**：展示绑定到本插件的全部角色规则（目标角色、事件类型、来源/账号、过滤条件、冷却时间、开关、删除），支持新建规则表单（选角色、填条件与唤醒 prompt）。
   - **投递历史与测试**：展示最近投递记录（时间、通道、状态徽章 `dispatched` / `deduped` / `cooled_down` / `rejected` / `ignored`、命中规则数、可展开查看详情），以及“发送测试事件”按钮（默认先 `dry_run` 预览解析结果与命中规则，可切换真实触发）。

---

## 7. 安全与一致性约束

- **零凭据泄漏**：`OAuthStatus`、多账号列表 API、Webhook 投递日志与错误回显严禁包含任何 `password`、`access_token`、`refresh_token`、`signing_secret` 或完整 `Authorization` 头。
- **文件权限与路径边界**：`oauth_tokens.json` 与 `runtime_auth/{plugin_id}_accounts.json` 强制 Unix `0600` 权限与原子写；`download_attachment` 严格校验解析后的规范路径位于 `download_dir` 内并过滤危险文件名。
- **向后兼容**：老插件（`xuexitong`、`channels`、`search`）与已有单账号 `oauth_tokens.json`、已有裸 `/api/v1/webhooks/{character_id}/{rule_id}` 全部无需修改即可继续工作。
- **不破坏 Prefix Cache**：Webhook 触发通过现有 `spawn_external_wake` 追加到角色上下文末尾，不修改系统前缀，也不将 `dedup_key` 以外的内部同步元数据塞入稳定前缀。

---

## 8. 留给实现者的空间

- `PluginAccountsPanel` / `PluginWebhookPanel` 的具体视觉布局与样式细节（遵循现有 `PluginManagerModal.tsx` 的 Tailwind/设计语言即可）。
- `ApiState` 中 `PluginEvent` 规则索引与去重表（`plugin_webhook_state.json`）的内部数据结构与并发锁选型。
- `plugins/channels/` 中旧的 `mail` / `google_gmail` 分支保持不动以避免破坏已有用户配置，新邮件能力全部独立落在 `plugins/mail/` 中。
- `plugins/mail/` 各驱动分页游标与 HTML 转纯文本的具体实现细节。
