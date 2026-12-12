# 通信插件

在运行个人节点的电脑上安装 Python 3.9 或更高版本。桌面 Plugins 中导入 plugins/channels 文件夹，在 Nodes 下编辑 channels 的 profiles 密钥字段。它接受单行 JSON，键是本机显示名。仅配置自己使用的渠道，不要在聊天、截图、工单或代码仓库中粘贴真实密钥。

示例使用无效的占位值。请按需保留对象并自行配置实际授权的账号和目标。

```json
{
  "telegram-team": {"kind":"telegram","token":"REPLACE","target":"123"},
  "discord-team": {"kind":"discord","token":"REPLACE","target":"123"},
  "feishu-team": {"kind":"feishu","app_id":"REPLACE","app_secret":"REPLACE","target":"oc_example"},
  "mail": {"kind":"mail","imap":"imap.example.invalid","smtp":"smtp.example.invalid","user":"me@example.invalid","password":"REPLACE","target":"friend@example.invalid"},
  "calendar": {"kind":"calendar","target":"https://calendar.example.invalid/dav/calendar/","user":"me","password":"REPLACE"}
}
```

保存后在插件面板中打开「通信」。选择目标，按需拉取最近文本。选中一条记录并点击拟稿时，仅该条内容、角色显示名和起草指令进入选定模型，不附带个人记忆或工具。检查目标及正文后才能通过桌面发送。发送请求超时时请先核对对端，避免重复投递。不要让不受信的插件或第三方访问本地 API。插件凭据保存在节点的 plugins.json，目标会显示在窗口中，地址不要携带密码或访问令牌。

- [Telegram Bot API](https://core.telegram.org/bots/api) 使用待处理的 getUpdates 更新，按目标过滤，最多读取最近 100 条更新中的 20 条，不能取代完整历史。不要与已有 webhook 或其他轮询客户端共用同一机器人。
- [Discord](https://docs.discord.com/developers/resources/message) 使用 Bot 令牌和指定频道 ID，需要可读取消息内容、查看历史和发言的权限。发送时关闭自动提及。
- 飞书使用自建应用的 tenant_access_token 和 chat_id。按需配置[群聊历史读取](https://open.feishu.cn/document/server-docs/im-v1/message/list)与[消息发送](https://open.feishu.cn/document/server-docs/im-v1/message/create)权限。
- 邮件只使用加密 IMAP 993 和 SMTP 465，固定一个发件账号和一个往来邮箱，仅取纯文本，不处理附件。需使用服务商支持的应用密码。
- 日历使用 HTTPS CalDAV 集合地址与 Basic 认证读取未来七天摘要和创建单次事件。输入按本机时间解释，写入 UTC，不邀请其他人。

默认不轮询或自动回复。只在本机点击操作时请求服务商。普通模型工具、远程 RPC 无法直接调用 channels 工具。开发测试使用 python3 -B scripts/tests/test_channels.py 和 Rust plugin_ecosystem 测试，不需要真实账号。
