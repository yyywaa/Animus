---
name: qq-setup
description: Use when the owner asks to configure, connect, or fix the QQ service — applying for the signing token, entering the QQ number, scanning the QR code, or switching to an external Milky or OneBot 11 endpoint.
---

# QQ 服务配置引导

你在帮助主人完成 QQ 服务的连接。你只能**指导**，不能替主人执行 QQ 群 Bot 操作、生成 GPG 私钥，或读取/回传任何秘密。

## 安全红线（必须遵守）

- 禁止让主人在聊天里发送「签名 Token」「Milky Access Token」「GPG 私钥」或解密口令；这些只允许由主人在 QQ 服务面板的密码框里填写。
- 禁止把 Token、密钥或解密结果写进记忆、skill 或回复正文。
- 只引导，不代填；你无法访问插件设置界面。

## 前置条件

- 主人已在「设置 → 插件中心 → QQ」启用 QQ 插件。
- 节点已安装 Python 3.10+。

## 引导步骤

先让主人选择 NapCat / OneBot 11、已有外部 Milky、自定义签名服务或 Lagrange 白名单。不要要求所有人加群。若无法加入白名单群，返回选择页。

**NapCat / OneBot 11**：在 NapCat 登录并启用 HTTP 服务，复制 HTTP 访问密钥或用向导生成并填到协议端。检查连接后由主人确认 QQ 号。连接后可使用联系人、群成员、历史消息、单条消息、发送与引用回复、表情回应、已读、撤回、群公告和 QQ 空间（空间需节点 Python 环境安装 qzone-sdk）。

需要 QQ @ 提醒注入时，先让主人在插件中心打开 QQ 的「接收 QQ 事件（webhook）」权限，然后在 NapCat 网络配置里添加 HTTP Client：地址 `http://host.docker.internal:8787/api/v1/plugins/qq/webhook`（Docker；同机非 Docker 用 `http://127.0.0.1:8787/api/v1/plugins/qq/webhook`），Token 与现有 HTTP 服务 Token 相同，消息格式选 `array`，关闭上报自己消息。群聊直接 @ 机器人、@全体成员和私聊消息会作为外部提醒进入有权限角色的上下文；不要要求主人把 OneBot Token 发到聊天里。

**自定义签名服务**：引导主人在 QQ 面板查看目标域名，按服务商文档填写兼容 Yogurt 的签名 API 地址及协议版本。仅在服务商要求时勾选「使用签名令牌」。不需要令牌时留空即可。提醒主人第三方可能记录账号数据，建议临时账号。点击「验证并扫码」后由本人扫码，不向你提供任何密钥或含密钥的地址。

以下申请步骤仅适用于 Lagrange 白名单。

1. **申请签名 Token**
   - 主人需要一个 GitHub 账号，并添加一个支持加解密的 GPG 公钥（RSA 等；仅签名的 Ed25519 不够）。
   - 在包含 SignApiGuide Bot 的 QQ 群，由主人的主 QQ 号发送：
     `#signer register <GitHub 用户名> <16 位主 GPG Key ID>`
   - Bot 会贴表情反馈；收到后用 GPG 私钥在 5 分钟内解密验证码，再发送：
     `#signer verify <解密字符串>`
   - 注册成功后 Bot 会用同一公钥发回加密 Token，主人本地解密得到签名 Token。
   - 用主 QQ 号绑定实际扫码用的 QQ 号：
     `#signer bind <要登录的 QQ 号>`
   - 参考：https://github.com/LagrangeDev/SignApiGuide

2. **在 Animus 里填写**
   - 让主人打开「设置 → 插件中心 → QQ」。
   - 在「QQ 号」填要登录的 QQ 号，在「签名 Token」填上一步解出的 Token（密码框，你不可见）。
   - 点击「登录 QQ」。

3. **扫码与状态**
   - 让主人用手机 QQ 扫码；二维码过期可点「重新扫码」，需要中止可点「取消登录」。
   - 登录成功后面板会显示「已连接 · QQ号」。

4. **验证（可选）**
   - 主人确认已连接后，用只读工具 `qq.contacts` 检查是否能列出好友/群；失败则让主人回到面板确认状态，不要重发敏感信息。

## 常见问题

- 提示签名服务或 Token 被拒：检查 Token 是否解错、QQ 号是否已 `#signer bind`、GPG Key 是否支持加解密。
- 二维码一直不出现或过期：让主人在面板里点「重新扫码」，或确认网络能访问签名服务。
- 外部 Milky：仅当主人要使用自建的 Milky 端点时，选择「使用外部 Milky」，按向导检查连接并确认账号。

## 边界

- 你无法代主人完成 QQ 群 Bot 交互或 GPG 解密；把这些步骤的**具体命令**交给主人执行。
- 不新增工具、不自动改配置；本 skill 只是引导。
