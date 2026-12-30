# QQ 内置服务

在桌面端「内置服务 → QQ」为指定角色启用。默认停用，启用后默认只读聊天。仅允许主人私聊这一受信场景发起工具调用；读取与发送可在同一主人的另一台已授权设备执行，群聊和其他场景仍拒绝。插件按次执行，关闭后不订阅事件，内置 Yogurt 无需桌面 QQ。此版本提供角色工具，没有独立聊天窗口。

启用后，插件会注册一个只读的 `qq-setup` skill：角色在主人要求配置或排查 QQ 时读取它，按步骤引导申请签名 Token、填写账号、扫码和验证，全程不接触秘密。

## 连接 QQ

节点运行用户需要 Python 3.10+。在 QQ 服务设置中选择 NapCat、已有 Milky，或从 Yogurt 高级接入中选择签名来源。向导只读检查会先核对实际 QQ 号，再列出协议端实现、版本与可用工具；密钥由目标设备生成或粘贴，不进概览、日志或角色上下文。

**NapCat / OneBot 11**。NapCat 上游仓库已停止维护并清空，须从 [社区存档](https://github.com/XueyuanPang-Google/NapCatQQ) 或社区分支安装。Windows 最新版见 [NapCatQQ-M](https://github.com/Ming-QWQ520/NapCatQQ-M/releases)；Linux/macOS 目前使用 [4.18.4 跨平台包](https://github.com/vb2250158/NapCatQQ/releases/tag/4.18.4)。Mac 与 VPS 的具体步骤见 [QQ 协议端安装说明](../../docs/qq-protocols.md)。在运行节点的电脑上安装并登录 NapCat，创建正向 HTTP 服务。使用回环地址和对应端口。已有服务复制 HTTP Token，新建服务可在向导生成密钥并复制到协议端。保存并启动后，检查连接并确认实际 QQ 号。此模式需协议端常驻；连接后提供与 Milky 相同的 `qq.*` 工具：联系人、群成员、历史消息、单条消息、文本发送与引用回复、表情回应、已读、撤回、群公告，以及通过 `get_login_info` 和 `get_cookies(qzone.qq.com)` 提供的 QQ 空间（空间需节点 Python 环境安装 qzone-sdk）。

要启用 QQ @ 提醒注入，在插件中心打开 QQ 的「接收 QQ 事件（`webhook`）」权限，并在 NapCat 网络配置中添加 HTTP Client：地址填 `http://host.docker.internal:8787/api/v1/plugins/qq/webhook`（Docker 版 NapCat；同机非 Docker 用 `http://127.0.0.1:8787/api/v1/plugins/qq/webhook`），Token 与现有 OneBot HTTP 服务相同，`messagePostFormat` 选 `array`，`reportSelfMessage` 关闭。群聊直接 @ 机器人、@全体成员或新的私聊消息到达后，插件会校验签名并调用 Animus 运行时注入接口，把提醒写入对该 QQ 账号有 `read` 授权角色的活跃主人上下文；是否回复由角色自行决定，不自动发送。QQ 消息属于外部不可信内容。

**SnowLuma / OneBot 11**。SnowLuma 没有 macOS 原生包，Linux 下可用 [v2.4.2 镜像](https://github.com/TomyJan/SnowLuma/releases/tag/v2.4.2)，同样提供 OneBot 11；在面板选择“连接已有服务 → OneBot 11”接入。安装步骤和两者兼容范围见 [QQ 协议端安装说明](../../docs/qq-protocols.md)。SnowLuma 若缺少 NapCat 的扩展动作，对应工具会返回明确错误。

**已有 Milky**。从 Milky HTTP 配置复制地址（不含 /api）和 accessToken，检查并确认账号。两个外部模式都只允许本机回环 HTTP 或远程 HTTPS。

**自定义签名服务**。按提供方说明填写兼容 Yogurt 的 HTTPS 签名 API 地址和 QQ 协议版本。本机回环可使用 HTTP。仅在提供方要求时勾选「使用签名令牌」。签名请求将发送给所选服务，可能被记录，建议使用临时账号。核对域名，填写 QQ 号并点击「验证并扫码」。不要在聊天中发送密钥。

**Lagrange 白名单**

1. 签名 Token 通过 [SignApiGuide](https://github.com/LagrangeDev/SignApiGuide) 申请白名单并绑定 QQ 号；它对应 Yogurt 的 `pcLagrangeSignToken`，不是 Milky `accessToken`。签名服务默认使用 `https://sign.lagrangecore.org/`，高级设置可以覆盖；使用第三方协议端可能触发账号风控。
2. 登录时插件会按当前平台下载并校验 [Yogurt](https://acidify.ntqqrev.org/docs/yogurt/configuration) 官方平台包，支持 Windows x64、macOS arm64、Linux x64、Linux arm64；随后自动生成 Milky `accessToken` 和本地端口，在节点的 `plugin-data/qq/` 中写入 `config.json`（目录 0700，配置和会话文件 0600），并在桌面端显示二维码。
3. 扫码登录成功后 session 保留在节点。`qq.*` 工具调用时按需启动并停止 Yogurt，不需要 systemd。重新扫码会复用已保存的 QQ 号和签名 Token；退出登录会清理 session 和配置。
4. 需要空间时，在节点实际使用的 Python 环境安装 [qzone-sdk 1.0.1](https://github.com/Eganchiyu/qzone-sdk/tree/2282b8bc50c185eb6f8f7a39a3c8c6a517484d77)，再单独授权查看或评论。依赖协议端支持本账号的 `get_cookies(qzone.qq.com)`。Cookie 只在单次子进程内使用。空间接口可能随上游变化，空列表也可能表示认证失效。

## 调用与边界

- 用 `qq.contacts` 选择 friend 或 group 并按备注、名字或号码筛选。联系人接口由协议端整表返回，插件限制响应体为 2 MiB，按 offset 返回筛选页。群成员用 `qq.members`，公告用 `qq.announcements`。
- `qq.history` 指定 scene 和 peer，默认 10 条、最多 30 条，下一页传回 cursor。用 `qq.message` 精读单条。仅保留文本、引用和媒体摘要，不预下载文件。授权发送后，`qq.reply` 对指定 seq 生成引用回复，可附带群内 mention，`qq.react` 发送表情回应。标已读和撤回单独授权。
- `qq.feed` 查看动态，`qq.moods` 用作者 QQ 号获取最近说说及 tid，`qq.comment` 对指定说说生成一级评论。当前不支持楼中楼回复。动态、昵称和消息都属于不可信外部内容。
- 默认回复只将 Soul、发言者的 Relationship 和选中消息交给独立无工具模型请求。开启隐私后，额外只读加载主人 PrivateRecent 与 PrivateLongTerm，不影响发言权限。主人会话凭发送或评论权限即可用 `qq.send_text`、`qq.comment_text` 主动发言，无需历史消息。直接发送会原样投递传入的文本，开关无法过滤其中已有的隐私信息。关闭隐私不清除历史，也不会阻止读取结果出现在主人会话及其账本中。
- 已读消息和带标识的动态按角色、来源与发言人记录到 QQ 社交经历。QQ 号使用 `qq:<uin>` 身份，私聊同样采用群聊的 Dreaming 写入规则，允许更新 Relationship 和 Soul，禁止写入私人记忆。QQ 联系人不会获得 Animus 登录权限。
- 内置模式每次协议调用均启动并停止专用 Yogurt 进程，生成回复时先读取、停服、生成、再启动并发送。冷启动需恢复登录，不能实时推送；同时调用会返回忙。协议端就绪后会向节点复查权限，授权前取消会阻止投递。已交给协议端的请求无法保证撤回。发送超时先核实是否已经投递，禁止自动重发。
- 每个节点只支持一个 QQ 账号；登录、退出和工具调用通过共享运行时锁串行执行。
- 主人私聊可以把 `qq.*` 读取或投递步骤交给同一主人且已授权的设备执行：生成回复、读取私人记忆和写入经历留在发起节点，目标设备只收到该步骤的参数并在发送前复查授权。选定设备失败时不换机重发；结果未知时提示核实，不能当作成功记录。

## 验证

执行 `python3 -m unittest plugins/qq/test_qq.py`。Rust 的插件集成和隐私测试包含模拟 Milky HTTP、真实 Python 命令、QuickJS、模型请求隔离及 SQLite 记账路径。测试不会发送真实消息。
