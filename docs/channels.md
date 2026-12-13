# 通信插件（Channels）与权限暴露说明

本插件支持在桌面端**插件中心（Plugin Manager）**中配置外部通信/邮件/日历账号（支持 Google OAuth 2.0 网页跳转登录，也支持 Telegram、Discord、飞书、IMAP/SMTP 邮件与 CalDAV），并通过权限开关直接控制向模型暴露哪些工具。

## 使用步骤

1. 确保运行本机节点的电脑已安装 Python 3.9+。
2. 在桌面端打开 **Plugin Manager → Nodes**，导入仓库中的 `plugins/channels` 目录。
3. 展开 `channels` 卡片，按需配置：
   - **Provider**：选择 `google_gmail`、`google_calendar`、`telegram`、`discord`、`feishu`、`mail` 或 `caldav`。
   - **Google OAuth 登录**：填入你自己的 `OAuth Client ID`（以及可选的 `Client Secret`），保存后点击 **Sign in with Google**，在系统浏览器中完成授权即可自动回写并刷新 Token。如果节点运行在远程 VPS 上、浏览器无法直连 `127.0.0.1`，可展开卡片内的手动回填框粘贴回调链接完成授权。
   - **其他平台凭据**：直接填写对应的 Bot Token / App ID / App Secret / 邮箱应用密码即可，无需再手拼单行 JSON。
4. 在卡片中的 **Permissions (Exposed Model Tools)** 区域勾选需要开放给模型的权限：
   - 开启 **Read (`read`)**：向模型暴露 `channels.read`。
   - 开启 **Write / Send (`write`)**：向模型暴露 `channels.send` 与 `channels.create_event`。
   - 开启 **Webhook (`webhook`)**：启用入站端点 `POST /api/v1/plugins/channels/webhook`（若配置了 `webhook_secret`，需在请求头携带 `X-Animus-Webhook-Secret`），并向模型暴露 `channels.handle_webhook`。

权限开关保存后即刻热重载生效：开启的权限对应的工具直接暴露给模型自主调用，关闭的权限不会向模型注册对应工具。

## 测试

```bash
python3 -B scripts/tests/test_channels.py
cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem
```
