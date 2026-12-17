# 通用插件 Auth 框架扩展与纯标准库学习通插件设计

**日期：** 2026-12-14
**状态：** 草案待确认

---

## 1. 背景与目标

Animus 当前的认证基础设施（`node/src/runtime/oauth.rs`、`node/src/network/routes_oauth.rs`、`desktop/src/components/PluginManagerModal.tsx`）已经实现了干净的节点级 OAuth 2.0 管理器（PKCE 授权码与 Device Code 流程、单飞刷新锁、`0600` 凭据存储、`${auth.access_token}` 模板插值）。但现实中大量外部服务（尤其是国内校园系统如超星学习通、教务系统、以及各类私有或非 OAuth 网站）并不提供 OAuth 2.0，而是采用账号密码登录换取 HTTP Session Cookie 或私有令牌。

如果我们直接让这些插件把账号密码放进 `config_schema`：
1. 无法在插件中心获得统一的“账号登录 → 展示已连接账号摘要 → 一键断开”体验；
2. 输错密码时无法在登录阶段即时校验，只能等到模型调工具时才报错；
3. 凭据会落入普通插件配置体系，而非受控的节点 Auth 凭据存储。

同时，我们在评估社区仓库 `DanMo661/xuexitong-cli`（MIT）后，决定**不直接将其作为运行依赖或整包引入**：该仓库存在默认权限明文落盘 `session_cookies.json`、静默吞异常、按 `marker in resp.text` 误判登录失效、全局无锁可变单例客户端、下载目录无边界校验以及较重的第三方依赖（`mcp` / `requests` / `pycryptodome`）等问题。它真正有价值的是经过实测验证的超星 Web 端只读接口协议。

**核心目标：**
- **OAuth 作为兼容层，升级为通用节点 Auth 层**：保持现有 `kind: "oauth2"` 和全部 `/api/v1/oauth/*` 路由 100% 向后兼容，在其上扩展 `kind: "credentials"` 表单登录 + 插件自驱动校验钩子，使 Rust 核心彻底解耦第三方私有登录协议。
- **纯 Python 标准库重写 `plugins/xuexitong/`**：与 `plugins/channels/server.py` 保持同等工程水准，零第三方依赖，仅借鉴 `xuexitong-cli` 验证过的超星只读接口协议，全面接入 Animus 的通用 Auth 托管与权限分级暴露（`read` / `download`）。

**非目标与反目标：**
- 不做签到、刷课、自动答题等任何写入/作弊能力，严格保持只读查询与受控本地下载。
- 不做反爬验证码自动 OCR 或绕过逻辑（遇到 9010 拦截直接如实报错返回）。
- 不把超星或任何第三方网站的私有加密/登录协议硬编码进 Rust 节点核心。
- 不向 Cloudflare Workers/D1 增加任何轮询流量，所有凭据与会话态均留在用户自己的节点本地。

---

## 2. 方案对比与选型

我们在设计阶段比较了三条路线：

1. **方案 A（已选定）：通用 Auth 扩展 + 插件自驱动 `credentials` 校验钩子 + 纯标准库重写学习通插件**
   - 节点只负责渲染登录表单、以受控子进程调用插件声明的 `verify_command` 完成登录校验与账号摘要提取、将返回的受保护凭据/会话态落盘至 `0600` 的 Auth 存储，并在启动 MCP 进程时通过 `${auth.secret.<key>}` 注入。
   - **取舍**：需扩展少量 Rust Auth 类型、一条表单提交路由与前端登录表单组件，但换来完全通用的非 OAuth 插件认证能力，且 Rust 核心保持零业务耦合。
2. **方案 B：纯静态表单托管（无校验钩子）**
   - 只把表单字段存入 `0600` 文件并直接标记 `connected = true`。
   - **放弃原因**：输错密码也会显示已连接，无法拉取姓名/学校等账号摘要，体验退化为换皮 `config_schema`。
3. **方案 C：在 Rust 核心中内置声明式 HTTP/加密登录引擎**
   - 尝试用 JSON 描述任意网站的密码加密与 Cookie 提取流程。
   - **放弃原因**：国内网站登录协议碎片化严重（自定义 AES/RSA、CAS 跳转、签名参数），声明式规则很快会演变成 Rust 核心里的特例补丁堆砌，违背避免过度工程原则。

对于学习通插件本身，选择**只借协议、纯标准库重写**而非包装 `xuexitong-cli`，消除所有外部 Python 包依赖、明文 Cookie 落盘和路径穿越隐患。

---

## 3. 通用 Auth 模块扩展设计

### 3.1 Manifest 声明扩展（向后兼容 `oauth2`）

在 `node/src/runtime/oauth.rs` 中扩展 `OAuthSpec`（保留类型名或对外导出兼容别名，避免大面积无意义重命名，同时语义上覆盖通用认证）：

- `kind: String`：默认 `"oauth2"`，新增 `"credentials"`。
- `token_url: Option<String>`：由必填改为可选（`#[serde(default, skip_serializing_if = "Option::is_none")]`），`oauth2` 流程启动时校验必填，`credentials` 流程不要求。
- `fields: Vec<AuthFieldDecl>`（`credentials` 专用）：声明登录表单字段，每项包含 `key`、`label`、`type`（`"string" | "secret"`）、`required`、`placeholder`、`description`。
- `verify_command: Vec<String>`（`credentials` 可选）：插件目录内执行的校验命令，例如 `["python3", "auth_helper.py"]`。

`OAuthFlowKind` 保持 `AuthorizationCode`、`DeviceCode`，新增 `Credentials`（当 `spec.kind == "credentials"` 时自动视为 `Credentials`）。

### 3.2 凭据存储与脱敏（`OAuthTokenRecord` & `OAuthStatus`）

- `OAuthTokenRecord` 新增：
  - `secrets: BTreeMap<String, String>`（`#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]`）：保存受保护的敏感凭据或会话数据（如 `phone`、`password`、`cookies_json`）。
  - `access_token` 保持 `String`（`#[serde(default)]`），在 `credentials` 模式下可为空字符串或存主会话令牌。
  - `account_hint()` 优先读取 `metadata["account_hint"]`，再依次回退 `email`、`preferred_username`、`name`、`account_id`、`sub`。
- `OAuthStatus`（对外 API 脱敏视图，**绝不暴露 `access_token` 或 `secrets`**）新增：
  - `auth_kind: String`（`"oauth2"` 或 `"credentials"`，默认 `"oauth2"`）。
  - `fields: Vec<AuthFieldDecl>`（仅在 `credentials` 模式下透出，供插件中心动态渲染登录表单）。
- **持久化与刷新**：
  - 复用现有 `data_root/oauth_tokens.json`（Unix 强制 `0600` 权限，原子临时文件替换写入），现有 OAuth 记录 100% 兼容。
  - `OAuthManager::ensure_fresh_token` 检测到 `spec.kind == "credentials"` 时直接返回已存记录，不触发 OAuth `refresh_token` 请求。

### 3.3 插件自驱动校验协议（`verify_command`）

当用户通过前端表单提交登录时，节点调用 `POST /api/v1/oauth/credentials`（位于 `guard_local_api` 之内）：

```json
{
  "owner": { "kind": "plugin", "id": "xuexitong" },
  "fields": { "phone": "13800000000", "password": "..." }
}
```

处理流程：
1. 读取目标插件 `manifest.json`，校验 `auth.kind == "credentials"`，校验所有 `required: true` 的表单字段非空。
2. 若声明了 `verify_command`：
   - 以插件目录为工作目录启动子进程（超时 20 秒，禁用无关敏感环境变量继承或仅传基础 `PATH`/插件 settings 环境变量）。
   - 向子进程 `stdin` 写入单行 JSON：`{"fields": {...}}` 并关闭 `stdin`。
   - 解析 `stdout` 最后一行有效 JSON（最大输出上限 256 KiB）：
     ```json
     {
       "ok": true,
       "account_hint": "张三 · 长沙理工大学",
       "access_token": "",
       "secrets": {
         "phone": "13800000000",
         "password": "...",
         "cookies_json": "[...]"
       },
       "metadata": {
         "name": "张三",
         "school": "长沙理工大学",
         "uid": "...",
         "fid": "..."
       }
     }
     ```
   - 若 `ok == false` 或退出码非 0，返回 `400 Bad Request` 及 `error` 文案（绝不回显用户提交的 `secret` 字段值）。
3. 若未声明 `verify_command`，则直接将表单 `fields` 存入 `secrets`（可把首个非 `secret` 字段写入 `metadata["account_hint"]`）。
4. 将生成的 `OAuthTokenRecord` 原子落盘至 `oauth_tokens.json`，随后触发 `plugin_manager.reload_all()` 使 MCP 插件立即拿到新凭据，并返回最新脱敏 `OAuthStatus`。
5. 断开登录直接复用现有 `POST /api/v1/oauth/disconnect`，清除记录并重载插件。

### 3.4 模板插值扩展

在 `node/src/runtime/plugin_loader/mcp_driver.rs` 的 `interpolate_template` 中新增：
- `${auth.secret.<key>}` → 从 `auth_token.secrets.get(key)` 取值。
- 保留现有 `${auth.access_token}`、`${auth.token_type}`、`${auth.metadata.<key>}` 不变。

> **实现决策（克劳德拉拍板）：** 经核对代码，`cmd_driver.rs` 目前并不共享 `interpolate_template`、也没有 `env` 映射（仅通过 stdin 传 `settings`），且将密钥插值进命令行 `argv` 会暴露在进程列表中。因此本次仅在 `mcp_driver.rs` 扩展 `${auth.secret.<key>}`，不动 `cmd_driver.rs`；后续若 `command` 类插件确实需要消费 Auth 凭据，再通过 stdin JSON 结构化注入。

### 3.5 客户端 SDK 与桌面端插件中心 UI

- `client/src/client.ts`：
  - `OAuthStatus` 类型补充 `auth_kind?: "oauth2" | "credentials"` 与 `fields?: AuthFieldDecl[]`。
  - 新增 `submitAuthCredentials(owner: OAuthOwner, fields: Record<string, string>): Promise<OAuthStatus>`，调用 `POST /api/v1/oauth/credentials`。
- `desktop/src/components/PluginManagerModal.tsx`：
  - 将 `PluginOAuthPanel` 升级为通用账号登录面板（组件内部按 `status.auth_kind` 分支）：
    - `oauth2`：保持现有浏览器跳转登录、设备码提示、手动粘贴回调 URL 与断开登录逻辑不变。
    - `credentials`：未连接时按 `status.fields` 渲染表单（`type === "secret"` 使用 `type="password"` 输入框）与“登录”按钮，提交后清空内存中的密码 state 并刷新列表；已连接时隐藏表单，展示已连接状态徽标、`account_hint` 与“断开登录”按钮。

---

## 4. 纯标准库学习通插件设计（`plugins/xuexitong/`）

### 4.1 目录与模块分层

```text
plugins/xuexitong/
├── manifest.json       # 插件声明：credentials auth、read/download 权限、config_schema、MCP 环境变量映射
├── aes_cbc.py          # 纯 Python 标准库 AES-128-CBC + PKCS7（~90 行，专用于超星登录加密）
├── chaoxing.py         # 纯 urllib + CookieJar 超星只读客户端与纯 HTML/JSON 解析函数
├── auth_helper.py      # Animus Auth verify_command 钩子：校验登录并拉取姓名/学校与初始 Cookie
└── server.py           # 纯标准库 stdio JSON-RPC 2.0 MCP Server（15 个只读/下载工具）
```

零第三方 Python 依赖，仅需系统自带 `python3`（>= 3.10）。

### 4.2 凭据流与安全边界

- **绝不触碰本地 `config.json` 或明文 Cookie 文件**：所有凭据仅通过环境变量从 Animus Auth 注入：
  - `ANIMUS_XXT_PHONE=${auth.secret.phone}`
  - `ANIMUS_XXT_PASSWORD=${auth.secret.password}`
  - `ANIMUS_XXT_COOKIES=${auth.secret.cookies_json}`
  - `ANIMUS_XXT_DOWNLOAD_DIR=${settings.download_dir}`
- **内存态 CookieJar**：启动时将 `ANIMUS_XXT_COOKIES`（保留 `name`、`value`、`domain`、`path`）载入内存 `http.cookiejar.CookieJar`，请求过程中所有更新仅留内存；若服务端返回 302 跳转到 `passport2.chaoxing.com/login` 或最终 URL 落在登录页，则自动使用内存中的 `phone`/`password` 重登一次并重试原请求。**严禁通过搜索响应正文子串（如 `"用户登录"`）判断掉登录**。
- **不暴露 `login` 工具**：登录完全在桌面端插件中心的 Auth 面板完成，模型看不到用户的手机号和密码，凭据绝不进入 LLM 对话历史。
- **下载目录沙箱**：`download_material` 和 `export_schedule_ics` 默认落盘到 `ANIMUS_XXT_DOWNLOAD_DIR`（默认 `~/Downloads/animus-xuexitong`）。若调用方传入 `sub_dir` 或 `filename`，必须先做文件名消毒与 `os.path.realpath` 前缀校验，严禁写出 `download_dir` 之外。
- **响应大小与超时保护**：常规 HTTP 请求限时 20s 且限制单次响应体上限（如 8 MiB），文件流式下载限时 120s 且支持上限保护。

### 4.3 权限与工具清单

在 `manifest.json` 中声明两档权限：
- `read`（默认开启）：
  - `get_profile`：个人资料（姓名、学校、uid、fid、当前学年学期）
  - `get_schedule`：课表（传 `week` 查指定周含真实日期，不传查全学期汇总）
  - `list_courses`：已选课程列表（含教师、courseid/clazzid/cpi）
  - `list_materials`：课程资料区文件/文件夹列表（支持下钻）
  - `find_materials`：课程资料区递归关键词搜索（防环、深度与条数上限）
  - `list_homework`：课程作业列表（名称、提交状态、进度）
  - `get_homework_detail`：单份作业详情（起止时间、题量、得分）
  - `get_homework_deadlines`：全课程未交作业截止看板（按截止时间排序）
  - `list_exams`：考试安排列表（时间、时长、状态、分数）
  - `list_chapters`：课程章节树与任务点完成进度
  - `get_progress_overview`：全课程任务点完成进度总览
  - `list_notices`：通知中心（支持未读/关键词过滤）
  - `list_pan_files`：个人云盘文件列表（支持下钻）
- `download`（默认关闭）：
  - `download_material`：流式下载课程资料到受控 `download_dir`（若遇 9010 反爬拦截直接返回明确提示，不绕过）
  - `export_schedule_ics`：将全学期课表导出为标准 `.ics` 日历文件到受控 `download_dir`

---

## 5. 验证与测试策略

只写能拦截真实 bug 的测试：
- **Rust 单元与路由集成测试**（`node/src/runtime/oauth.rs`、`node/src/network/routes_oauth.rs`、`node/src/runtime/plugin_loader/`）：
  - `OAuthSpec` 反序列化同时兼容旧版 `oauth2`（含 `token_url`）与新版 `credentials`（无 `token_url`、含 `fields` 和 `verify_command`）。
  - `POST /api/v1/oauth/credentials` 执行真实临时校验脚本：覆盖成功落盘 `0600`、失败报错不回显密码、`OAuthStatus` 脱敏不含 `secrets`、`ensure_fresh_token` 跳过 OAuth refresh。
  - `interpolate_template` 正确替换 `${auth.secret.<key>}` 且缺失时不崩溃。
- **Python 单元测试**（`plugins/xuexitong/test_xuexitong.py`，纯 `unittest` 零依赖）：
  - `aes_cbc.py` 与 NIST FIPS-197 标准向量及已知超星明文/密文向量比对。
  - `chaoxing.py` 纯解析函数测试（课程列表、资料区、作业/详情、考试、章节、通知、ICS 生成）。
  - 重定向掉登录判定测试：确认正文包含“用户登录”的 200 页面**不会**误触发重登，302 指向 `passport2.chaoxing.com/login` **会**触发重登。
  - 下载路径穿越拦截测试（`../`、绝对路径逃逸均拒绝）。
  - `auth_helper.py` stdin/stdout 协议与 `server.py` MCP JSON-RPC `initialize` / `tools/list` / `tools/call` 闭环测试。
- **前端类型与构建验证**：`client` 与 `desktop` TypeScript 编译通过。

---

## 6. 留给实现阶段确认的细节

- `chaoxing.py` 中每个超星具体接口的 HTML/JSON 解析细节在实现时逐一对照 `xuexitong-cli` 的已实测字段核验并配套单测样例。
- `PluginManagerModal.tsx` 中 `credentials` 表单的样式与现有暗色主题保持一致。
