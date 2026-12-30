# 插件中心与跨设备调用 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 主人从任一自有设备按插件管理账户、设备与角色权限，角色按授权跨设备调用，并能看见实际执行位置。

**Architecture:** 沿用 PluginManager、OAuthManager 和 Iroh。设备持有本机配置与凭据，管理端按需汇总只读视图，写入必须由目标设备确认。调用端选择账户和设备，执行端独立鉴权。

**Tech Stack:** Rust、Tokio、Axum、Iroh、Python 3.10+、TypeScript、React、Electron、pnpm。

**Spec:** [插件中心与跨设备调用](../specs/2026-12-29-plugin-center-design.md)

## Global Constraints

- 仅同一主人可管理。角色列表沿用现有范围，工具调用仍受角色身份、领地和插件权限共同约束。
- 离线只读。禁止本地暂存待写配置、重连补写、云端轮询、分布式锁和跨设备原子提交承诺。
- 登录方式由插件决定。凭据只留在启用设备，禁止进入视图缓存、模型、日志和账本。
- 账户不自动切换，指定设备不降级。角色和用户都能看见实际执行设备。保留现有工具加载方式与上下文前缀。
- 节点仍需能在 1 GB 设备独立运行。QQ 不要求常驻客户端，不引入消息触发，按设备引导 OneBot 11 与 Milky，Yogurt 仅为高级选项。

## Review Focus

1. 两个同名账户或扫码登录错号，不能继承已有授权（任务 1、5）。
2. 旧页面与扫码期间发生并发修改，后到请求不得覆盖新配置（任务 2、5）。
3. 新管理端没见过某台离线设备，也不能漏掉撤权对象（任务 4）。
4. 邮件插件默认账户或共享账户列表不能泄露未授权邮箱（任务 6）。
5. 远端已经发送但回执丢失，不得重复发送或伪造成功记录（任务 7、9）。

---

## 文件与执行顺序

从仓库根目录运行命令。以下路径清单同时划分职责，标有「新建」的文件由对应任务创建，其余原地修改。测试断言以场景中的执行结果为输入，复用现有测试夹具。每次运行过滤测试都确认实际执行了同名用例。每项提交只包含该项文件。

|阶段|交付点|依赖|
|---|---|---|
|1–2|单机账户授权与并发保存|按序|
|3–5|同主人管理、多设备授权与远程登录|3 接 2，4 接 3，5 接 4|
|6–9|账户隔离、调用路由、QQ 和执行记录|6 接 5，7 接 6，8、9 接 7，8A–8B 接 8|
|10–11|统一界面和双节点验收|10 接 5、9，10A 接 10 和 8B，11 汇合全部|

以下是实现选择。账户关联清单随授权保存在持有设备上。账户级变更要求相关设备全部在线，单机接入设置只要求目标在线。读取到分歧时暂停有争议的权限，主人重新读取后明确提交。离线节点无法即时感知撤权。

### 任务 1 · 账户与设备的授权单位

**文件** `node/src/runtime/plugin_loader/mod.rs`、`node/src/runtime/plugin.rs`、`node/src/runtime/plugin_loader/access.rs`、`node/tests/plugin_ecosystem.rs`（新建 runtime/plugin_loader/access.rs）

**输入** 读取 PersistedPluginConfig、PluginManifest 和已有 OAuth 账户。

**输出** 在 access.rs 定义 Subject::Account(String) 与 Subject::Device(String)，Grant 保存角色 UUID 和操作集合，Account 保存稳定 ID、显示名、设备 ID 集合和授权。实现 allows(grants: &[Grant], actor: Uuid, operation: &str) -> bool。

- [ ] 在 `node/tests/plugin_ecosystem.rs` 添加 `access_units`，旧配置只有插件级角色范围，同名账户无法独立授权。

```rust
assert_ne!(first.id, second.id);
assert!(!xiaoming_can_read);
assert!(!cloudra_can_send);
```

- [ ] 运行 `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem access_units`，确认上述用例失败。
- [ ] 实现本项输出。在 mod.rs 把本机登录绑定与授权分开保存。按插件声明区分有无账户。旧数据只映射已能确认的身份和原有效权限，不按名称合并，不删除令牌。测试重启再读、不同设备的终端权限以及已有只读账户。
- [ ] 重跑 `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem access_units`，要求全部通过。
- [ ] 仅暂存本项列出的改动，执行 `git commit -m "model plugin grants by account or device"`。

### 任务 2 · 目标设备负责保存

**文件** `node/src/runtime/plugin_loader/mod.rs`、`node/src/network/routes_plugins.rs`、`node/src/network/routes_oauth.rs`、`node/tests/plugin_ecosystem.rs`

**输入** 任务 1 的 Subject、Grant、Account。

**输出** 在 mod.rs 定义 PluginEdit { expected_revision: u64, change: PluginChange }，实现 PluginManager::apply_edit(&self, id: &str, edit: PluginEdit) -> Result<u64, String>。PluginChange 覆盖本机设置、启停、授权与成员替换、解绑、删除。

- [ ] 在 `node/tests/plugin_ecosystem.rs` 添加 `plugin_stale_write`，两个客户端读同一版后依次提交，旧请求仍可覆盖。

```rust
assert_eq!(second.status(), 409);
assert_eq!(reloaded, first_saved);
```

- [ ] 运行 `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem plugin_stale_write`，确认上述用例失败。
- [ ] 实现本项输出。将读版本、校验、原子替换配置文件和递增版本放入同一目标端写锁，成功后再刷新注册表。沿用现有持久化，旧配置版本从 0 起。旧 PATCH、删除和默认账户操作走同一检查，版本冲突返回 409。禁止全局插件同步复制设备登录、授权或设置。
- [ ] 重跑 `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem plugin_stale_write`，要求全部通过。
- [ ] 仅暂存本项列出的改动，执行 `git commit -m "serialize plugin changes on the owning node"`。

### 任务 3 · 同主人设备管理通道

**文件** `node/src/network/p2p/protocol.rs`、`node/src/network/p2p/node.rs`、`node/src/network/routes_plugins.rs`、`node/src/network/plugin_center.rs`、`node/src/network/mod.rs`、`node/tests/p2p_iroh.rs`（新建 network/plugin_center.rs）

**输入** 任务 2 的 PluginEdit 和 apply_edit。

**输出** 在 plugin_center.rs 定义 CenterRequest::Read、Edit { plugin_id: String, edit: PluginEdit }、Reload、Import 和 CenterReply，提供 async fn dispatch(state: &ApiState, device: &str, request: CenterRequest) -> Result<CenterReply, String>。在 protocol.rs 增加对应请求响应。

- [ ] 在 `node/tests/p2p_iroh.rs` 添加 `plugin_owner_management`，配对节点缺少按主人隔离的管理读写。

```rust
assert!(same_owner_saved);
assert!(other_owner_denied);
assert!(!overview.contains(secret));
```

- [ ] 运行 `cargo test --manifest-path node/Cargo.toml --test p2p_iroh plugin_owner_management`，确认上述用例失败。
- [ ] 实现本项输出。在 node.rs 用已认证对端与目标节点主人身份比较，保留设备信任检查。只让管理入口调用，拒绝模型工具转发。routes_plugins.rs 提供 GET /api/v1/plugins/center 和 POST /api/v1/plugins/center/{device}，本机复用相同处理。只返回脱敏设备、插件、账户、能力、版本及状态。导入使用目标端已有的导入路径约束。旧节点标注不支持远程管理。
- [ ] 重跑 `cargo test --manifest-path node/Cargo.toml --test p2p_iroh plugin_owner_management`，要求全部通过。
- [ ] 仅暂存本项列出的改动，执行 `git commit -m "restrict plugin management to same-owner devices"`。

### 任务 4 · 账户授权、多设备保存与恢复

**文件** `node/src/network/plugin_center.rs`、`node/src/network/routes_plugins.rs`、`node/src/runtime/plugin_loader/access.rs`、`node/tests/p2p_iroh.rs`

**输入** 任务 3 的 dispatch、Read、Edit 和任务 1 的 Account。

**输出** 在 plugin_center.rs 实现 async fn save_account(state: &ApiState, account: Account, expected: BTreeMap<String, u64>) -> BTreeMap<String, SaveStatus>。SaveStatus 为 Saved、Rejected、Unknown。通过 POST /api/v1/plugins/center/account/save 提交，固定路径优先于设备参数。

- [ ] 在 `node/tests/p2p_iroh.rs` 添加 `plugin_account_reconcile`，仅汇总在线设备会遗漏 PC，部分成功会被误报为已撤权。

```rust
assert_eq!(writes_when_member_offline, 0);
assert_eq!(unknown, ["pc"]);
assert_eq!(reconnect_writes, 0);
assert!(!disputed_send_allowed);
```

- [ ] 运行 `cargo test --manifest-path node/Cargo.toml --test p2p_iroh plugin_account_reconcile`，确认上述用例失败。
- [ ] 实现本项输出。从持有者读回旧成员，取新旧并集，含停用但保留授权者。缺成员或版本过期时零写入。逐台按版本提交，掉线标待核实，重连只读。分歧时仅允许明确统一授权，禁止新增设备。永久丢失须先核实设备信任已撤销，再允许移除并提示去服务商撤销会话。测试新管理端、单机设置不受他机离线影响及撤销信任后移除。
- [ ] 重跑 `cargo test --manifest-path node/Cargo.toml --test p2p_iroh plugin_account_reconcile`，要求全部通过。
- [ ] 仅暂存本项列出的改动，执行 `git commit -m "report per-device account updates and reconcile grants"`。

### 任务 5 · 由目标设备完成登录

**文件** `node/src/network/routes_oauth.rs`、`node/src/network/plugin_center.rs`、`node/src/runtime/oauth.rs`、`node/src/runtime/plugin_loader/mod.rs`、`plugins/xuexitong/auth_helper.py`

**输入** 任务 3 的 CenterRequest 和任务 4 的 save_account。

**输出** 扩展 CenterRequest::Login(LoginAction)，LoginAction 覆盖开始、凭据提交、查询、完成、取消和断开。目标端将流程 ID 绑定发起设备、插件、预期账户和版本。复用 OAuth 流程状态，新增 verified_identity: Option<String> 供插件返回已核实的外部身份。

- [ ] 在 `node/src/network/routes_oauth.rs` 添加 `plugin_remote_login`，现有登录默认写入发起端，缺少目标账户与版本绑定。

```rust
assert!(target_has_token);
assert!(!controller_has_token);
assert!(!wrong_identity_enabled);
assert!(!stale_flow_committed);
```

- [ ] 运行 `cargo test --manifest-path node/Cargo.toml --lib plugin_remote_login`，确认上述用例失败。
- [ ] 实现本项输出。扫码、表单、浏览器回调或手动授权都回到原目标流程。等待期间释放锁，完成时重验版本与身份，再保存并启用。新账户默认无授权。已有账户先核对身份，再按任务 4 加入，未完成前不提供调用。无法核验时只允许独立账户。仅在插件明确支持且主人启用时复用凭据，否则重新登录。测试取消、扫码错号、期间撤权和回调被另一设备冒用。
- [ ] 重跑 `cargo test --manifest-path node/Cargo.toml --lib plugin_remote_login`，要求全部通过。
- [ ] 仅暂存本项列出的改动，执行 `git commit -m "bind plugin authentication to the target device and account"`。

### 任务 6 · 按角色隔离发现与执行

**文件** `node/src/runtime/plugin.rs`、`node/src/runtime/plugin_loader/mod.rs`、`node/src/runtime/plugin_loader/mcp_driver.rs`、`node/src/runtime/plugin_loader/cmd_driver.rs`、`node/src/network/p2p/router.rs`、`node/src/network/plugin_webhooks.rs`、`plugins/mail/router.py`、`plugins/mail/server.py`、`node/tests/plugin_ecosystem.rs`

**输入** 任务 1 的 allows 和任务 5 的本机账户绑定。

**输出** 在 plugin.rs 增加 CallScope { actor: Uuid, account: Option<String>, operation: String } 和 authorize(&self, scope: &CallScope, tool: &str) -> Result<(), String>。操作由目标端从工具权限声明推导。所有驱动调用前执行同一检查，发现时使用同一规则过滤。

- [ ] 在 `node/tests/plugin_ecosystem.rs` 添加 `plugin_account_isolation`，给邮件进程提供全账户快照时，默认账户与枚举能越过角色授权。

```rust
assert_eq!(visible, ["cloudra"]);
assert!(forged_account_denied);
assert!(send_denied);
assert_eq!(other_mailbox_calls, 0);
```

- [ ] 运行 `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem plugin_account_isolation`，确认上述用例失败。
- [ ] 实现本项输出。给邮件路由器传入宿主核准的本机账户 ID，列表只返回获准项，拒绝冲突参数，禁用跨账户默认回退。不要通过切换进程全局默认值选择账户。学习通和 QQ 按本机绑定取凭据。复查 webhook 原有授权及内置桌面工具权限，避免经旧入口绕过。测试小明同机调用、只读角色发信和两个并发账户。
- [ ] 重跑 `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem plugin_account_isolation`，再运行 `python3 -m unittest discover -s plugins/mail`，要求全部通过。
- [ ] 仅暂存本项列出的改动，执行 `git commit -m "enforce per-role account access before plugin invocation"`。

### 任务 7 · 按操作选择设备

**文件** `node/src/runtime/plugin.rs`、`node/src/network/p2p/router.rs`、`node/src/network/p2p/node.rs`、`node/src/network/p2p/protocol.rs`、`node/src/runtime/plugin_loader/access.rs`、`node/tests/p2p_iroh.rs`

**输入** 任务 6 的 CallScope、authorize 和任务 4 的授权差异。

**输出** 在 access.rs 定义 Candidate { device: String, account: Option<String>, local: bool, ready: bool, operations: BTreeSet<String> } 和 Route { device: String, account: Option<String>, reason: Option<String> }。实现 choose_route(scope: &CallScope, requested: Option<&str>, candidates: &[Candidate]) -> Result<Route, String>。

- [ ] 在 `node/tests/p2p_iroh.rs` 添加 `plugin_device_route`，只有显式设备转发，不能按账户和操作自动选路。

```rust
assert_eq!(history.device, "vps");
assert_eq!(space.device, "mac");
assert!(offline_terminal.is_err());
assert_eq!(send_attempts, 1);
```

- [ ] 运行 `cargo test --manifest-path node/Cargo.toml --test p2p_iroh plugin_device_route`，确认上述用例失败。
- [ ] 实现本项输出。路由器只查已授权的能力摘要，不能借管理接口发现账户。多账户未选时列可选项，单账户自动选。排除已知争议权限、离线、未启用、登录失效和不支持该操作的设备。优先本机，其余按设备 ID 排序。无账户要求明确设备。沿用 Iroh 身份与领地检查，目标端核对账户、授权和能力，禁止多跳。请求交出后不换机重发。测试指定设备、两端旧授权分歧及回执丢失。
- [ ] 重跑 `cargo test --manifest-path node/Cargo.toml --test p2p_iroh plugin_device_route`，要求全部通过。
- [ ] 仅暂存本项列出的改动，执行 `git commit -m "route authorized plugin calls by account and operation"`。

### 任务 8 · QQ 主人私聊跨设备执行

**文件** `node/src/runtime/qq.rs`、`node/src/runtime/engine.rs`、`node/src/runtime/plugin.rs`、`node/src/network/p2p/node.rs`、`node/src/network/p2p/protocol.rs`、`plugins/qq/manifest.json`、`plugins/qq/README.md`、`plugins/qq/skills/qq-setup/SKILL.md`、`node/tests/qq_onboarding_e2e.rs`

**输入** 任务 7 的 Route 与现有 QqTurn。

**输出** 在 qq.rs 定义 QqStep::Read、Deliver 和目标端执行入口 async fn execute_qq_step(scope: &CallScope, step: QqStep, args: Value) -> Result<Value, String>。复用现有运行时依赖作为方法接收者。仅发起节点的主人私聊运行时能构造步骤，通过已认证的同主人领地连接交付，拒绝普通 InvokeTool 直入或模型参数声明私聊。

- [ ] 在 `node/tests/qq_onboarding_e2e.rs` 添加 `plugin_qq_remote`，目前有 device 参数就拒绝，并且远端没有本轮主人私聊上下文。

```rust
assert!(owner_private_ok);
assert!(group_denied);
assert!(forged_context_denied);
assert_eq!(sent_after_revoke, 0);
```

- [ ] 运行 `cargo test --manifest-path node/Cargo.toml --test qq_onboarding_e2e plugin_qq_remote`，确认上述用例失败。
- [ ] 实现本项输出。将生成回复和经历写入留在发起节点，读取与投递固定在选中设备，发送前复查授权。保留按需启停、单设备单会话，拒绝覆盖已有登录。把 Yogurt 收入高级选项，保留已登录会话和外部 Milky，未配置时说明现有选项。用模拟端验证目标不接收私人记忆、只记一次经历。
- [ ] 重跑 `cargo test --manifest-path node/Cargo.toml --test qq_onboarding_e2e plugin_qq_remote`，再运行 `python3 -m unittest discover -s plugins/qq`，要求全部通过。
- [ ] 仅暂存本项列出的改动，执行 `git commit -m "separate QQ owner turns from remote account execution"`。

### 任务 8A · QQ 连接验证与账号绑定

**文件** 修改 `plugins/qq/manifest.json`、`plugins/qq/login.py`、`plugins/qq/milky_runtime.py`、`plugins/qq/test_qq.py`、`node/src/runtime/plugin_loader/catalog.rs`、`node/src/network/plugin_center.rs`，新建 `plugins/qq/connection.py`。

**输入** 任务 5 的目标登录流程与任务 8 的 QQ 执行边界。

**输出** 在 connection.py 定义 `probe(mode: str, endpoint: str, token: str) -> dict`，外部模式为 onebot11、milky，托管 yogurt 继续用 login.py。返回 uin、nickname、implementation、version、operations，凭据另存。旧内置配置映射到 yogurt，旧外部配置映射到 milky，无配置时展示选择页。

- [ ] 写测试 `test_probe_binding`，用两个回环 HTTP 服务分别返回 OneBot 的 user_id 和 Milky 的 uin。断言 `self.assertEqual(one["uin"], milky["uin"])`、`self.assertNotIn(secret, repr(one))`、`self.assertEqual(saved_after_wrong_login, previous)`。
- [ ] 运行 `python3 -m unittest discover -s plugins/qq -k probe_binding`，预期缺少 probe。
- [ ] 复用现有 HTTP 限制。OneBot 请求 /get_login_info 和 /get_version_info，Milky 请求 /api/get_login_info 和 /api/get_impl_info。统一账号为十进制字符串。已有连接不自动试另一协议，版本信息缺失只开放已验证的基础能力。仅在 Lagrange 白名单或自定义服务选择令牌鉴权时要求 sign_token。
- [ ] 在 test_qq.py 增加 `test_probe_binding_custom_signer`。从含旧令牌的配置切换到免令牌服务，断言 `self.assertEqual(protocol["pcLagrangeSignToken"], "")`。覆盖自定义令牌、缺失必需令牌、服务拒绝、切换账号和失败后旧配置不变。使用模拟签名端验证新地址从未收到旧令牌。
- [ ] 在 manifest.json、login.py 和 milky_runtime.py 复用 sign_api_url、protocol_version、sign_token。增加签名来源与鉴权选择，按选择校验并显式覆盖旧值。已有自定义地址保留，不能静默改回 Lagrange。验证使用独立候选配置，按 Yogurt 实际登录结果提示，禁止把地址可达当作签名成功。更新 safe_error 的地址和密钥脱敏。
- [ ] 在任务 5 的登录流程支持生成密钥、只读检测和确认。新 HTTP 密钥由目标端生成，仅向发起管理面板提供一次复制，禁入概览与日志。待确认信息只随在线登录流程存在，不持有配置锁。确认时重新核对账号、权限和版本。取消、超时或失败不覆盖旧连接。将新 Python 文件列入内置打包清单。
- [ ] 重跑上述测试及 `cargo test --manifest-path node/Cargo.toml --test qq_onboarding_e2e`，确认旧登录仍可用、旧账号不会被错号替换。
- [ ] 提交 `git commit -m "verify QQ connection identity before binding"`。

### 任务 8B · OneBot 11 与 Milky 动作适配

**文件** 新建 `plugins/qq/onebot.py`、`plugins/qq/test_onebot.py`，修改 `plugins/qq/server.py`、`plugins/qq/connection.py`、`node/src/runtime/plugin_loader/catalog.rs`、`node/src/runtime/qq.rs`、`node/tests/qq_onboarding_e2e.rs`。

**输入** 8A 的连接模式与 operations，任务 7 的 Candidate。

**输出** `onebot.dispatch(name: str, args: dict, text: str | None) -> dict | list` 返回与现有 QQ 工具一致的结果。沿用单一 QQ 工具集。

- [ ] 在 test_onebot.py 编写 `test_onebot_actions`。断言 `self.assertEqual(actions, ["get_friend_list", "get_group_list", "get_group_member_list", "send_private_msg", "send_group_msg"])`，并断言 `self.assertNotIn("feed", operations)`。以模拟响应覆盖负数消息 ID、文本中的 CQ 标记、只读授权拒绝发信。
- [ ] 运行 `python3 -m unittest discover -s plugins/qq -k onebot_actions`，确认尚未实现。
- [ ] 在 server.py 按连接选择实现，保留权限检查和输出限制。OneBot 发送结构化文本段，不解释用户文本为指令。按账号、会话和来源连接处理消息 ID，避免套用 Milky 正整数序号。先用真实 NapCat 版本核实好友与群历史、引用、分页，再按实现逐项开放，未知实现保守禁用扩展。不可用时明确说明原因。
- [ ] 目标端调用前复核实际登录 QQ 号。按设备、账号、具体操作发布能力，历史后续页与引用固定来源，来源失效要求重新读取。保留 Milky 现有能力，缺空间依赖不发布空间操作。注册新文件并检查打包后可导入。
- [ ] 运行 `python3 -m unittest discover -s plugins/qq` 和 `cargo test --manifest-path node/Cargo.toml --test qq_onboarding_e2e`，覆盖跨协议选路、服务中途换号、写请求超时只投递一次。
- [ ] 提交 `git commit -m "support OneBot 11 actions alongside Milky"`。

### 任务 9 · 执行记录与客户端接口

**文件** `node/src/runtime/engine.rs`、`node/src/runtime/dreaming.rs`、`node/src/runtime/plugin.rs`、`client/src/types.ts`、`client/src/client.ts`、`desktop/src/App.tsx`、`node/tests/plugin_ecosystem.rs`

**输入** 任务 3–5 的管理请求，任务 7 的 Route。

**输出** 在 engine.rs 增加 ExecutionReceipt { attempted_device: String, executed_device: Option<String>, account_label: Option<String>, reason: Option<String> }。给 ToolFinished 加可选 receipt，更新构造和消费点。发起端把回执附在工具结果末尾，角色看见设备和路由原因，用户在 App.tsx 看见操作、账户、设备和结果。

- [ ] 在 `node/tests/plugin_ecosystem.rs` 添加 `plugin_execution_receipt`，现有完成事件无法分辨实际执行与仅尝试。

```rust
assert_eq!(event["executed_device"], "mac");
assert!(lost["executed_device"].is_null());
assert_eq!(lost["attempted_device"], "mac");
```

- [ ] 运行 `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem plugin_execution_receipt`，确认上述用例失败。
- [ ] 实现本项输出。在 client/src/types.ts 对齐 CenterReply、CenterRequest、Account、SaveStatus 和回执。client.ts 新增 pluginCenter(): Promise<CenterReply>、managePlugin(device: string, request: CenterRequest): Promise<CenterReply>、savePluginAccount(account: Account, expected: Record<string, number>): Promise<Record<string, SaveStatus>>。验证旧记录无回执可读，结果未知显示尝试设备。协议只在排障详情按权限查询。
- [ ] 重跑 `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem plugin_execution_receipt`，再运行 `pnpm -C client typecheck && pnpm -C desktop typecheck`，要求全部通过。
- [ ] 仅暂存本项列出的改动，执行 `git commit -m "surface plugin execution receipts and management APIs"`。

### 任务 10 · 图标网格与右侧配置栏

**文件** 修改 `desktop/src/components/PluginManagerModal.tsx`、`desktop/src/components/PluginAccountsPanel.tsx`、`desktop/src/components/PluginOAuthPanel.tsx`、`desktop/src/components/PluginWebhookPanel.tsx`、`desktop/src/App.tsx`、`desktop/src/i18n.ts`、`desktop/tests/qq-login.e2e.cjs`。新建 `desktop/src/pluginCenter.ts`、`desktop/tests/pluginCenter.test.ts`。

**输入** 任务 9 的三个客户端方法和 CenterReply。

**输出** 在 pluginCenter.ts 导出 `groupPlugins(view: CenterReply): PluginCard[]`。PluginCard 按插件 ID 聚合名称、来源、账户、角色操作和设备状态。无账户时直接返回设备行。与现有弹窗共用打开和关闭入口。

- [ ] 写入测试 `groups accounts without merging device states`，用两台设备同一 QQ 账户、一个无账户终端和一个不属于主人的设备构造输入。

```ts
assert.equal(cards.filter(c => c.id === "qq").length, 1)
assert.equal(qq.accounts[0].devices.length, 2)
assert.equal(terminal.accounts.length, 0)
assert.equal(offline.editable, false)
assert.equal(offline.lastKnown, "connected")
```

- [ ] 运行 `pnpm -C desktop test`，确认新测试因缺少聚合逻辑失败。
- [ ] 实现 groupPlugins。只缓存脱敏的最近已确认状态，按主人和设备区分，离线显示「离线 · 上次已连接」或「状态未知」。断线立即禁用保存并丢弃未提交修改，重连只刷新。
- [ ] 替换三组导航，图标选中后右侧展示账户、角色详细权限、设备启用与登录。导入与重载选择目标设备，来源和版本移入技术详情。保留 webhook 和原有操作，更新中英文文案。
- [ ] 复用登录面板，将全部动作绑定目标设备与流程。账户操作缺成员时指出所缺设备，部分保存逐台显示「已保存」「失败」「待核实」。禁止只靠界面勾选推断成功。更新 QQ 端到端测试的入口与高级选项定位。
- [ ] 运行 `pnpm -C desktop typecheck && pnpm -C desktop test && pnpm -C desktop test:qq`，确认测试通过、扫码取消可重试、既有登录仍可见。
- [ ] 仅提交本项文件，执行 `git commit -m "unify plugin settings by account and device"`。

### 任务 10A · 三条 QQ 接入向导

**文件** 新建 `desktop/src/components/QQSetupPanel.tsx`，修改 `desktop/src/components/PluginAccountsPanel.tsx`、`desktop/src/components/PluginOAuthPanel.tsx`、`desktop/src/i18n.ts`、`desktop/tests/qq-login.e2e.cjs`、`plugins/qq/README.md`、`plugins/qq/skills/qq-setup/SKILL.md`。

**输入** 任务 10 的设备与账户选择、8A 的登录动作和 8B 的能力列表。

**输出** `QQSetupPanel({ device, expectedUin, client, onConnected })`，分别传目标设备 ID、可选 QQ 号、AnimusClient 和刷新回调。只在 QQ 账户配置挂载，不改变其他插件的登录方式。

- [ ] 为 Electron 测试添加新用户、已有服务、无白名单三个场景。断言 `assert.equal(await page.getByLabel("签名 Token").count(), 0)` 在首页成立，`assert.equal(await page.getByText("换一种方式").count(), 1)` 在申请受阻页成立。验证返回时清空密钥，错号不能确认。
- [ ] 运行 `pnpm -C desktop test:qq`，确认旧版直达签名表单导致失败。
- [ ] 按设计稿「QQ 多协议与首次连接」逐屏实现。先选目标，已有授权连接可直接使用。NapCat 提供平台安装入口、扫码位置、HTTP 服务逐项复制和保存检查。已有服务按接口展示配置来源与脱敏示例。Yogurt 并列展示白名单和自定义签名入口，按提供方说明引导配置地址、协议版本和可选令牌，先显示目标域名与隐私提示，再进入扫码组件。所有密钥框均含来源、用途、获取路径及验证按钮。
- [ ] 显示检测到的设备、账号、昵称和能力。区分未启动、端口错误、鉴权失败、掉线、错号及协议不匹配，提供对应返回步骤。仅确认后保存。同步更新插件说明和角色引导，禁止在聊天中收集凭据。
- [ ] 在 qq-login.e2e.cjs 覆盖直接选择自定义服务、免令牌时不出现密码框、切换地址清空令牌、点击验证前无外部请求、验证失败返回修改。
- [ ] 重跑 `pnpm -C desktop test:qq` 和 `pnpm -C desktop typecheck`，逐项通过。对照实际验证的版本校正菜单名称和平台链接。
- [ ] 提交 `git commit -m "guide QQ setup for NapCat, existing services and Yogurt"`。

### 任务 11 · 双节点验收与维护说明

**文件** 新建 `node/tests/plugin_center_e2e.rs`，更新 `plugins/qq/README.md`、`AGENTS.md` 中与实际行为冲突的描述。仅记录已经落地的规则。

**输入** 任务 3–10 的管理接口、Iroh 路由、回执和桌面界面。

**输出** 可重复运行的双节点集成用例 `plugin_center_owner_journey` 与维护说明。使用临时数据目录、真实配对和模拟邮件、Milky 与 OneBot 11 服务，不发送真实消息。

- [ ] 先写跨节点验收用例。Mac 给 VPS 登录邮箱，只授予 Cloudra 读取权限。再由 VPS 请求 Mac 上的 QQ，模拟响应丢失。第三个身份用小明测试未授权访问。

```rust
assert_eq!(visible_mailboxes, ["cloudra"]);
assert_eq!(xiaoming_deliveries, 0);
assert_eq!(mac_deliveries, 1);
assert_eq!(vps_retries, 0);
assert_eq!(writes_after_reconnect, 0);
```

- [ ] 运行 `cargo test --manifest-path node/Cargo.toml --test plugin_center_e2e`。首次通过则保留结果，失败时按对应任务修正实际断点并复跑。
- [ ] 运行 `cargo test --manifest-path node/Cargo.toml`、`python3 -m unittest discover -s plugins/xuexitong` 和任务 6、8、10 的回归命令。记录失败用例与原因。
- [ ] 在两个测试节点分别打开插件中心，对照设计稿七个验收场景。额外检查不同设备协议、离线状态与账号脱敏、终端显式选机、旧窗口保存冲突、未知结果显示。检查重启后配置与权限保留，令牌不出现在管理概览、调用记录和模型输入中。
- [ ] 用获授权测试账号完成 NapCat 新接入、已有 Milky 接入和已有 OneBot 11 接入，只读核对账号和能力。记录平台、协议端版本、实际操作路径。Yogurt 无白名单时验证退出路径，未做实机验证的能力不得标成可用。
- [ ] 在 1 GB 测试环境启动完整节点，未使用 QQ 时确认无常驻 QQ 进程，模拟调用结束后确认协议端退出。没有对应环境时明确标记未验证。
- [ ] 更新维护说明并提交 `git commit -m "verify cross-device plugin management and routing"`。交付时分别列出自动化结果、手动验收结果和未验证项。
