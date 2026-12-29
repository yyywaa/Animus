# QQ 扫码登录与跨平台 Yogurt 运行时设计

**日期：** 2026-12-29  
**状态：** 草案待审批

---

## 1. 意图与目标

QQ 内置服务目前要求用户手动放置 Yogurt 可执行文件、编辑 `config.json`、配置签名地址与 `milky.http.accessToken`、配置登录授权，并在 Linux 上安装 `animus-qq.service`。这对普通用户不可接受。

本次把 QQ 的上手流程收敛到桌面端前端：

- 用户在 QQ 服务卡片填写 **QQ 号** 和 **签名 Token**，其余自动完成：下载并校验对应平台的 Yogurt、生成 Milky 令牌、选择本地端口、写配置、启动登录、显示二维码、等待扫码、保存登录状态。
- `qq.*` 工具调用保持按需启停协议端，平时不常驻 Yogurt 进程。
- 支持官方 Yogurt 原生包覆盖的平台：Windows x64、macOS arm64、Linux x64、Linux arm64。其他平台明确报错，并提示使用外部 Milky。
- 复用现有插件 auth/OAuth 流程与前端面板，不另建一套 setup 框架。
- 签名服务默认使用 `https://sign.lagrangecore.org/`，界面不要求用户填写 URL，高级设置可覆盖。

**成功标准：**

1. 新用户在桌面端只填 QQ 号和签名 Token 即可完成扫码登录，不需要打开任何配置文件。
2. 登录后通过角色调用 `qq.*` 工具时，节点能够按需启动 Milky 协议端并在调用结束后停止。
3. 重新扫码复用已保存的 QQ 号和签名 Token；退出登录会清理本地 session 和配置。
4. 登录过程中的二维码展示、刷新、取消、失败和过期都有明确反馈，敏感凭据不出现在接口响应或前端日志中。

**非目标：**

- 不解决系统 Python 3.10+ 依赖（QQ 插件及其他内置插件既有的运行前提）。
- 不实现或托管签名服务；签名 Token 仍按现有 [SignApiGuide](https://github.com/LagrangeDev/SignApiGuide) 白名单流程申请。
- 不支持单节点多 QQ 账号。
- 不覆盖原生包不存在的平台（例如 macOS Intel 原生包、Windows arm64）；这些平台继续使用外部 Milky 模式。
- 不做真实 QQ 账号的自动化登录测试。

---

## 2. 复用的 auth 体系与职责边界

现有插件 auth 体系已经提供 manifest `auth` 声明、登录字段、流程状态轮询、TTL、失败/过期处理、`OAuthTokenRecord` 存储、`auth_status` 和 `PluginOAuthPanel` 轮询界面。缺口是现有 `OAuthFlowKind` 只有 `authorization_code`、`device_code`、`credentials`，其中 `credentials` 的 `verify_command` 是一次性命令（20 秒超时），无法展示和刷新二维码。

方案是**扩展现有 auth flow**，新增由插件登录 command 驱动的交互式 `qr` flow：

- **节点 auth 层**：负责 flow 生命周期、启动/终止插件登录 command、接收事件、保存 token record、取消和超时。
- **QQ 插件**：新增共享运行时 helper 和登录 command，负责 Yogurt 下载、配置生成、进程启停、二维码解析和 session 管理。
- **桌面端**：继续使用 `PluginOAuthPanel` 的轮询框架，增加二维码渲染、申请签名 Token 的帮助链接和重新扫码/退出交互；QQ 卡片增加一层内置/外部模式切换。
- **命令插件认证注入**：节点在调用带 `auth` 的命令插件时动态解析当前 token；登录完成后无需重启插件即可生效。

不采用节点内建 QQ 专用运行时、也不为 QQ 单独新建一套 setup API；本次只扩展通用 auth flow 和命令插件认证注入。

---

## 3. Auth flow 扩展

### 3.1 Manifest auth 声明

QQ 插件声明：

```json
"auth": {
  "kind": "qr",
  "provider_label": "QQ",
  "flow": "qr",
  "fields": [
    {
      "key": "uin",
      "label": "QQ 号",
      "type": "string",
      "required": true,
      "description": "用于绑定签名 Token 并校验扫码账号的 QQ 号"
    },
    {
      "key": "sign_token",
      "label": "签名 Token",
      "type": "secret",
      "required": true,
      "description": "按 SignApiGuide 申请并绑定 QQ 号的 pcLagrangeSignToken"
    }
  ],
  "login_command": ["python3", "login.py"],
  "logout_command": ["python3", "login.py", "logout"],
  "help_url": "https://github.com/LagrangeDev/SignApiGuide"
}
```

- `kind`/`flow` 使用新增的 `qr` 枚举值；`auth_status.fields` 对 `qr` flow 同样返回。
- 签名服务地址和协议版本不进入登录字段；它们是 QQ 插件的配置项，默认值见第 4 节。
- 现有 `PluginOAuthPanel` 的凭据分支与新的 `qr` 分支共存，互不影响其他插件。

### 3.2 节点 API 与 flow 状态

继续使用现有接口：

- `POST /api/v1/oauth/start`
  - 请求体新增可选 `fields: { [key]: string }`，用于 `qr` flow 首次提交 QQ 号和签名 Token。
  - 首次连接时节点校验 `required` 字段；已保存 token record 时，重新扫码可以不带 `fields`，节点从记录的 `metadata.uin` 和 `secrets.sign_token` 复用。
  - 同一插件同一时间只允许一个进行中的 flow；新启动会终止旧 flow 及其子进程。
- `GET /api/v1/oauth/flows/{flow_id}`
  - 在现有 `flow_id`、`owner`、`status`、`error` 基础上新增可选字段：`qr_url`、`stage`、`message`。
  - `status` 仍使用 `pending / completed / failed / expired`；取消按 `failed` 处理并在 `error` 给出取消原因。
  - `qr_url` 只保存在内存 flow 状态中，禁止持久化。
- 新增 `POST /api/v1/oauth/flows/{flow_id}/cancel`：终止登录 command 及其进程树并结束 flow。
- `qr` flow 默认 TTL 为 300 秒；二维码刷新由登录 command 持续上报更新，TTL 以整个 flow 为准。
- `POST /api/v1/oauth/disconnect`：先有界执行 `logout_command`，再删除 token record；清理命令失败时仍需报告错误并确保本地 token 被移除。

### 3.3 插件登录 command 协议

节点以 `login_command` 启动插件进程，cwd 为插件目录，环境和 stdin 如下：

- 环境变量新增 `ANIMUS_PLUGIN_DATA_DIR`，指向节点创建的可写目录 `<data_root>/plugin-data/<plugin_id>/`（0700）。该变量同样提供给 `logout_command` 和后续命令插件调用。
- stdin 写入一行 JSON：

```json
{
  "fields": { "uin": "...", "sign_token": "..." },
  "settings": { "...": "插件当前 settings" }
}
```

stdout 输出 NDJSON 事件，节点只识别白名单事件：

```json
{"type":"stage","stage":"preparing","message":"准备协议端"}
{"type":"qr","url":"https://...","expires_in":180}
{"type":"stage","stage":"waiting_scan"}
{"type":"done","access_token":"<milky token>","metadata":{"endpoint":"http://127.0.0.1:<port>","uin":"<uin>","account_hint":"<uin>"},"secrets":{"sign_token":"...","sign_api_url":"...","protocol_version":"..."}}
{"type":"error","error":"签名 Token 被拒绝"}
```

- 节点限制单行事件和总输出大小；未知事件忽略或按协议错误处理；stderr 只保留截断后的节点日志，不进入 flow 状态。
- `done` 到达后节点校验字段，通过现有 `store_token` 保存 `OAuthTokenRecord`；随后终止登录 command 进程树。
- 进程提前退出且没有 `done` 视为失败；取消、TTL 到期和节点关闭都会终止进程树。
- 错误事件只能包含面向用户的脱敏信息；节点不把子进程原始 stdout/stderr 或 secret 返回给前端。

### 3.4 命令插件认证注入与退出清理

- `cmd_driver::CommandPluginCapability` 新增认证解析：每次调用时从 `OAuthManager` 读取该插件当前 token record，在原有 JSON 载荷中增加 `auth`：
  - `access_token` 为 Milky accessToken；
  - `token_type` 和 `metadata` 一并传入，`metadata.endpoint` 是本地 Milky 地址；
  - `secrets` 不下发给工具调用。
- 登录完成、重新扫码和退出后，命令插件下一次调用使用最新状态，不需要重启节点。
- `logout_command` 由节点在 disconnect 时有界运行，获取相同 `ANIMUS_PLUGIN_DATA_DIR` 环境和 `{ "settings": ... }` stdin；QQ 的清理动作停止 Yogurt、删除 session、配置和二维码文件（保留二进制缓存）。

---

## 4. QQ 插件运行时

### 4.1 平台与自动安装

- 支持官方 `@acidify/yogurt` 的平台包：`win32-x64`、`darwin-arm64`、`linux-x64`、`linux-arm64`。
- 固定并校验一个经测试的 Yogurt 版本；从官方 npm 平台包下载 tarball，校验摘要后解压到 `plugin-data/qq/yogurt/<version>/<platform>/`，Unix 平台设置可执行位。
- 下载校验失败、网络失败或不支持的平台返回可读错误；不会回退到静默失败或运行未知二进制。
- 测试可通过注入 fake 协议端或本地 fake 源覆盖下载环节，不依赖外网和真实 QQ 服务。

### 4.2 数据目录、配置与默认值

节点为 QQ 提供 `plugin-data/qq/`，其中至少包含：

```text
plugin-data/qq/
  config.json
  session-store.json
  qrcode.png
  yogurt/<version>/<platform>/yogurt[.exe]
```

目录权限 0700，配置和 session 文件 0600，配置写入采用同目录临时文件加原子 rename。

首次登录生成并写入：

- `protocol.uin`：用户填写的 QQ 号。
- `protocol.os = "Linux"`、`protocol.version = "46494"`（与默认 SignApiGuide 流程一致，高级配置可覆盖协议版本）。
- `protocol.signApiUrl = "https://sign.lagrangecore.org/"`（高级配置可覆盖）。
- `protocol.pcLagrangeSignToken`：用户填写的签名 Token。
- `protocol.autoRenewSession = true`。
- `milky.http.host = "127.0.0.1"`、`prefix = ""`、`preloadContacts = false`；端口在设置时选一个空闲本地端口并持久化。
- `milky.http.accessToken`：随机生成的 Milky 令牌。
- `milky.reportSelfMessage = true`、`webhook.endpoints = []`、`logging.ansiLevel = "NONE"`。

- 重新扫码或重新登录时保留已有配置中的其他字段、session 文件和用户覆盖项，只更新与本次登录相关的字段。
- 旧的手动 `~/.local/share/animus-qq` 目录不自动迁移；继续通过外部 Milky 模式使用。

### 4.3 登录 helper 与二维码

- `login.py` 使用共享 `milky_runtime.py`：
  - 解析平台/架构并确保 Yogurt 可用；
  - 读取/更新配置；
  - 启动登录模式 Yogurt 子进程，捕获 stdout/stderr；
  - 从 Yogurt 输出的二维码 URL 提取地址并发出 `qr` 事件；二维码刷新时继续发出新 URL；
  - 持续轮询 Milky `get_login_info` 确认登录成功，成功发出 `done` 后停止 Yogurt；
  - 处理进程退出、登录失败、超时和节点发来的终止信号，并在退出时清理子进程。
- 二维码 URL 不写入持久化状态；`qrcode.png` 可由 Yogurt 按自身行为写入运行目录，但在 flow 结束/取消后清理。

### 4.4 工具调用生命周期

- 移除 `server.py` 的 `systemctl --user` / `animus-qq.service` 使用，删除或废弃该 service 文件及相关文档。
- 内置模式下，节点调用 `qq.*` 命令插件时注入 auth（endpoint + Milky token），插件 helper：
  1. 获取数据目录中的运行锁；
  2. 启动 Yogurt 子进程；
  3. 等待 Milky 登录可用；
  4. 执行对应工具；
  5. `finally` 终止进程树并释放锁，保留 session 和配置。
- 所有 Yogurt 操作（登录、退出、工具调用）使用同一把跨平台锁；已有节点内 `QQ_SLOT` 继续防止同进程并发工具调用，锁冲突返回明确的“QQ 正在登录/正忙”错误。
- 登录失效时不用匿名模式启动；返回让用户重新扫码的错误。登录 flow 进行中拒绝工具调用，反之亦然。
- 外部 Milky 模式（`managed = false`）不启动本机 Yogurt，继续使用配置中的 `endpoint` 和 `token`，校验规则不变：本机回环 HTTP 或远程 HTTPS。

### 4.5 插件配置项

QQ manifest 的 `config_schema` 保留并调整：

- `managed`：默认 `true`，语义从“Linux systemd 托管”改为“使用内置 Yogurt 自动管理”。
- `endpoint`、`token`：保留给 `managed = false` 的外部 Milky 模式；内置模式下不在界面主流程中出现。
- `sign_api_url`：默认 `https://sign.lagrangecore.org/`，高级折叠区可覆盖。
- `protocol_version`：默认 `46494`，高级折叠区可覆盖。
- `private_memory`：保持原语义和位置。

---

## 5. 桌面端交互

QQ 服务卡片的连接区域复用 `PluginOAuthPanel`，并增加一层仅针对 QQ 的模式包装（根据 `managed` 切换内置登录与外部 Milky 配置）。

**未连接**

- 显示 QQ 号、签名 Token 两个字段，以及“如何申请签名 Token”说明和跳转 SignApiGuide 的链接。
- 说明明确签名 Token 是白名单流程获得并绑定 QQ 号的 `pcLagrangeSignToken`，不是 Milky token。
- 按钮「登录 QQ」；不要求填写签名服务 URL，签名地址默认值只在高级折叠区展示。
- 高级折叠区提供签名地址/协议版本覆盖和「使用外部 Milky」开关；打开外部模式隐藏扫码登录区并显示 endpoint/token 字段。

**登录中**

- 显示阶段提示（准备中 / 等待扫码 / 已扫码待确认），收到 `qr_url` 后用现有 `QRCodeSVG` 渲染二维码，并显示“用手机 QQ 扫码登录”。
- 复用现有 2 秒轮询 flow 状态；`qr_url` 变化时更新二维码，不重复启动 flow。
- 提供「取消登录」；折叠或关闭面板时也调用 cancel，避免后台残留等待扫码的进程。

**已连接**

- 显示「已连接 · QQ 号」，提供「重新扫码」和「退出登录」；重新扫码复用已保存的 QQ 号和签名 Token。
- 登录成功后刷新插件记录和卡片状态；不自动启用插件，启用和角色 scope 仍由用户决定。

**错误与本地化**

- 签名 Token 被拒、平台不支持、下载失败、二维码过期/取消、QQ 登录失效等错误显示在面板内并可重试；不显示原始日志。
- 新增静态文案补齐中/英/日三种语言；字段说明来自 manifest，帮助链接通过 Electron `openExternal` 打开。

---

## 6. 测试与端到端验证

### 6.1 单元与集成测试

- Rust auth：
  - `qr` flow 首次传入字段、重连复用已保存字段、缺少必填字段失败；
  - `qr/stage/done/error` 事件解析与未知事件处理；
  - 成功保存 `OAuthTokenRecord`、失败不保存；
  - 同一插件仅一个进行中 flow；
  - 取消、TTL 到期、节点关闭终止子进程；
  - flow 状态和错误消息不包含 token/secret；
  - `logout_command` 执行和 `auth` 动态注入。
- Python QQ helper：
  - 平台/架构映射和不支持平台；
  - fake 下载源校验摘要、解包、可执行位；
  - 配置默认值、保留旧字段、原子写和权限；
  - QR URL 解析与刷新；
  - 取消/超时/异常退出清理子进程；
  - 工具调用前后启停、锁并发拒绝、登录失效错误、退出清理。

### 6.2 端到端测试

新增三组端到端测试：

1. **节点 ↔ QQ 插件 ↔ fake Yogurt：登录闭环**
   - 使用真实节点 API、真实 `plugins/qq/login.py` 和 fake Yogurt 可执行文件（测试注入，不访问外网）。
   - fake Yogurt 输出 QR URL 并模拟 Milky 登录接口；测试通过 `POST /api/v1/oauth/start` 提交 QQ 号和签名 Token，轮询 flow，断言 `qr_url` 出现、完成后 token record 写入、`auth_status.connected` 为真、QQ 号正确显示；再调用 disconnect，断言 logout command 清理了 session/config。
2. **节点 ↔ QQ 插件 ↔ fake Milky：工具调用闭环**
   - 登录后使用真实 `plugins/qq/server.py` 和注入的 auth 调用至少一个只读 `qq.*` 工具（如 `qq.contacts`）；断言 fake Yogurt 被启动并最终停止、session 保留；并发调用触发共享锁错误；退出后再次调用返回要求重新登录的错误。
3. **桌面端 Playwright e2e：登录界面**
   - 使用本地 stub 节点 API 服务器启动 Electron，展开 QQ 服务卡片，填写 QQ 号和签名 Token，断言二维码出现、QR 刷新、flow 完成后的已连接状态、重新扫码、退出登录和外部 Milky 模式切换；验证取消按钮会调用 cancel。

真实 QQ 号 + 真实签名 Token 的扫码登录仍需在支持的桌面平台上手动验证，作为验收项报告。

### 6.3 验证命令

- `cargo test --offline --locked --no-fail-fast`（`node` 目录，包含新增 Rust 集成测试）。
- `pnpm --dir client typecheck`、`pnpm --dir desktop typecheck`、`node --test desktop/tests/*.test.ts`。
- `python3 -m unittest plugins/qq/test_qq.py`。
- 新增 Playwright e2e 脚本按现有桌面 e2e 方式在有图形会话的本机运行。

---

## 7. 安全、兼容与风险

- 下载固定版本并校验摘要，只写插件数据目录；子进程使用参数数组，不拼接 shell。
- 签名 Token、Milky token 不进入 flow 状态、二维码响应、错误、前端日志或模型上下文；flow 结束立即清理内存中的 QR。
- 配置、session 文件权限 0600，数据目录 0700；退出登录删除 session/config。
- 使用第三方协议端和签名服务的账号风控风险在 UI 说明和文档中提示。
- 保留外部 Milky 连接路径，接口校验（回环 HTTP 或远程 HTTPS）和旧插件设置不变。
- 移除 systemd 管理路径是行为变化，需同步更新 `plugins/qq/README.md` 和旧文档引用。
- 系统 Python 依赖仍是既有前提；本次不新增替代运行时。

---

## 8. 交付与验收

- 代码涉及：`node/src/runtime/oauth.rs`、`node/src/network/routes_oauth.rs`、`node/src/runtime/plugin_loader/mod.rs`、`node/src/runtime/plugin_loader/cmd_driver.rs`、`client` 类型与客户端方法、`desktop/src/components/PluginManagerModal.tsx`（及新的 QQ 连接包装）、`plugins/qq/`。
- 文档更新：`plugins/qq/README.md`、相关 systemd 说明；移除或标注 `plugins/qq/animus-qq.service`。
- 手动验收需真实 QQ 号和签名 Token，覆盖首次登录、二维码展示/刷新/取消、重新扫码、退出登录、`qq.*` 工具调用、外部 Milky 模式。
