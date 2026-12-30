# QQ 协议端：NapCat 与 SnowLuma

Animus 的 QQ 内置服务通过 OneBot 11 或 Milky 接入第三方协议端。NapCat 和 SnowLuma 都是第三方 NTQQ 协议端，不是腾讯官方产品，使用前应了解账号风控风险。

## 上游现状（2026-12-30 核对）

- **NapCat**：原仓库 [NapNeko/NapCatQQ](https://github.com/NapNeko/NapCatQQ) 于 2026-11 停止维护，源码、标签和 Release 已清空，现在只剩 README 的 `Ending`。社区可用来源：
  - [Ming-QWQ520/NapCatQQ-M](https://github.com/Ming-QWQ520/NapCatQQ-M/releases)：社区延续分支，最新 `v4.18.45`，Release 提供 Windows 包
  - [XueyuanPang-Google/NapCatQQ](https://github.com/XueyuanPang-Google/NapCatQQ)：完整源码历史与 Release 存档
  - [vb2250158/NapCatQQ 4.18.4](https://github.com/vb2250158/NapCatQQ/releases/tag/4.18.4)：`NapCat.Shell.Linux-macOS.zip`，当前可用的 Linux/macOS 跨平台包
- **SnowLuma**：原仓库 `SnowLuma/SnowLuma` 已下线（访问返回 404），社区镜像 [TomyJan/SnowLuma](https://github.com/TomyJan/SnowLuma/releases/tag/v2.4.2) 保留了 `v2.4.2` 的 Windows x64、Linux x64/arm64 产物；[XingYunStar/snowluma](https://github.com/XingYunStar/snowluma/releases/tag/v2.4.2) 还保存了 Docker 镜像 tar。**没有 macOS 原生包**。SnowLuma 使用源码可见非商业许可，不是 OSI 开源许可。

## 协议兼容

NapCat 和 SnowLuma 都提供 **OneBot 11**（HTTP/WebSocket）。Animus 的连接检查只依赖 `get_login_info`，因此两者都可以接入：

- NapCat：面板“用 NapCat 接入”，或“连接已有服务 → OneBot 11”
- SnowLuma：面板“连接已有服务 → OneBot 11”

连接后同一套 `qq.*` 工具会使用 OneBot 11 的联系人/群列表、群成员、历史消息（`get_group_msg_history` / `get_friend_msg_history`）、单条消息（`get_msg`）、发送与引用回复（消息段 `reply` / `at`）、表情回应（`set_msg_emoji_like`）、已读（`mark_group_msg_as_read` / `mark_private_msg_as_read`）、撤回（`delete_msg`）和群公告（`_get_group_notice`）等动作。QQ 空间直接向协议端取 `get_login_info` 和 `get_cookies(qzone.qq.com)`，节点 Python 环境安装 qzone-sdk 后即可查看动态和发评论，不依赖 Milky。

它们不是可以直接互换的二进制或配置：WebUI 端口不同（NapCat 默认 `6099`，SnowLuma 默认 `5099`）、配置格式不同；NapCat 的扩展 API 和事件不保证在 SnowLuma 中完全一致。NapCat 4.18.x 已按上述动作适配；其他 OneBot 11 实现若缺少某个动作，对应工具会返回明确错误。两者都需要本机运行 QQNT 客户端并由协议端接管。

### OneBot 11 事件推送（QQ @ 提醒）

如需角色被 @ 时自动收到上下文，先启用 QQ 插件的 `webhook` 权限，再在 NapCat 的 OneBot 11 网络配置添加 HTTP Client：

- URL：Docker 版填 `http://host.docker.internal:8787/api/v1/plugins/qq/webhook`，同机非 Docker 填 `http://127.0.0.1:8787/api/v1/plugins/qq/webhook`
- Token：与当前 OneBot HTTP 服务一致；插件会用 `x-signature`（兼容 `sha1(token + body)` 与 HMAC-SHA1）或 Bearer 校验
- `messagePostFormat`: `array`；`reportSelfMessage`: `false`

插件解析群聊直接 @ 机器人、群聊 @全体成员和新的私聊消息，调用 Animus 运行时注入接口；运行时会按该 QQ 账号的 `read` 授权找到角色，并写入其活跃主人上下文。回复仍由角色用 `qq.reply` / `qq.send_text` 显式发起，不会自动发送。消息属于外部不可信内容。

## Mac（Apple Silicon，macOS 26）

本机实际安装采用 **Docker 版 NapCat**，不修改 `/Applications/QQ.app`。原因是本机 QQ 已是 `7.0.1-52892`，而 4.18.4 跨平台包基于旧版 QQ 9.9.22；另外 macOS 26 arm64 的原生 hook 在部分版本会被代码签名校验杀掉（社区已有反馈）。Docker 里运行 Linux QQ + NapCat 4.18.42 arm64，对 Animus 仍然暴露同一个 OneBot 11 接口。

已配置的 Docker 方案：

```bash
docker pull ghcr.io/xueyuanpang-google/napcat:v4.18.42
docker run -d --name napcat --restart unless-stopped \
  -p 127.0.0.1:3000:3000 -p 127.0.0.1:3001:3001 -p 127.0.0.1:6099:6099 \
  -e NAPCAT_UID=$(id -u) -e NAPCAT_GID=$(id -g) -e TZ=Asia/Shanghai \
  -e WEBUI_TOKEN=<WebUI登录token> -e WEBUI_PREFIX=/webui \
  -v ~/.local/share/napcat-docker/config:/app/napcat/config \
  -v ~/.local/share/napcat-docker/qq:/app/.config/QQ \
  ghcr.io/xueyuanpang-google/napcat:v4.18.42
```

- 容器名 `napcat`，端口只绑定回环：OneBot 11 HTTP `127.0.0.1:3000`、WebSocket `127.0.0.1:3001`、WebUI `127.0.0.1:6099`
- 数据持久化在 `~/.local/share/napcat-docker/`；`config/onebot11.json` 已预置 HTTP 服务端（3000），token 存在 `onebot-token.txt`，WebUI token 在 `webui-token.txt`
- WebUI：`http://127.0.0.1:6099/webui?token=<webui-token>`。扫码二维码也会打印在 `docker logs napcat` 中
- 登录后，在 WebUI 点击一次“保存/应用”网络配置即可让 HTTP 服务生效；Animus 里选择“用 NapCat 接入”，地址填 `http://127.0.0.1:3000`，粘贴 `onebot-token.txt` 的内容，检查连接并确认 QQ 号
- 如需 @ 提醒注入，在 Animus 插件中心启用 QQ 的 `webhook` 权限，再在同一网络配置添加 HTTP Client，地址填 `http://host.docker.internal:8787/api/v1/plugins/qq/webhook`，Token 填 `onebot-token.txt` 的内容，消息格式选 `array`，关闭上报自己消息

如果只想在旧版 QQ 9.x 上原生安装 NapCat 4.18.4，旧步骤仍可从 [vb2250158/NapCatQQ](https://github.com/vb2250158/NapCatQQ) 的 `INSTALL-Linux-macOS.md` 查看，但本机当前 QQ 版本不适合该方式。

## VPS（Debian x86_64，无桌面环境）

NapCat 和 SnowLuma 都需要本机 QQNT 进程；无桌面环境通常要先准备 Xvfb/虚拟显示，**本机 VPS 尚未实际安装和验证 QQNT，以下为操作步骤，不要在生产环境中未经验证直接替换**。安装前备份 Animus 数据和现有 QQ 配置；QQ 和协议端以哪个系统用户运行，Animus 节点就要能通过 `127.0.0.1` 访问它。

### NapCat

VPS 若已有 Docker，也可以直接用上面的 `ghcr.io/xueyuanpang-google/napcat:v4.18.42` arm64/amd64 镜像，步骤相同。下面是原生安装步骤。

1. 安装官方 QQNT Linux 版本并先正常登录一次，确认 QQNT 能在当前显示环境启动。
2. 退出 QQ，备份 `/opt/QQ/resources/app/package.json`（AppImage 则对应 `squashfs-root/resources/app/package.json`）。
3. 把 4.18.4 包里的 `napcat/` 复制到 QQ 的 `resources/app/`，将 `package.json` 的 `main` 改为 `./napcat/napcat.mjs`。
4. 启动 QQ（无桌面可用 Xvfb 包装启动），从日志取得 WebUI `http://127.0.0.1:6099` 的初始 token，登录并扫码。
5. 在 NapCat 网络配置添加 OneBot 11 HTTP 服务端，监听 `127.0.0.1:3000`；QQ 数据目录为 `~/.config/QQ`。
6. Animus 的 QQ 面板选中 VPS 作为目标设备，填写 `http://127.0.0.1:3000` 和 token 后检查连接。

### SnowLuma

1. 下载 `SnowLuma-v2.4.2-linux-x64.tar.gz`（[镜像](https://github.com/TomyJan/SnowLuma/releases/tag/v2.4.2)，校验 `checksums.sha256`）。
2. 解压后进入目录运行 `./launcher.sh`。完整包自带 Node；Lite 包需要 Node.js 24+，启动命令 `./launcher.sh`。
3. 打开日志中的 WebUI（默认 `http://127.0.0.1:5099`），用初始密码登录，按引导接入本机 QQ。
4. 在 SnowLuma 添加 OneBot 11 HTTP 服务端，监听 `127.0.0.1:3000` 并设置 token。
5. Animus 选择“连接已有服务 → OneBot 11”，目标设备选 VPS，地址 `http://127.0.0.1:3000`，填入同一 token。

SnowLuma 没有 macOS 原生包；如果一定要在 Mac 上跑，只能自行准备 Linux 容器/虚拟机，这不在 Animus 的默认支持范围内。

## 校验下载

已下载到本机的版本（`~/Downloads/qq-protocols/`）及 SHA-256：

- `napcat-v4.18.45/NapCat.Shell.zip`：`ce174aab180e66f90a4b229ce6c561ed308c89c38cb4cdfc75bfc067aa2d97f1`（Windows）
- `napcat-v4.18.4-linux-macos/NapCat.Shell.Linux-macOS.zip`：`52dee48c0601e2d02ae01145090ba4009bb98daeb47c5d4e3f02e9198d7134bf`
- `snowluma-v2.4.2/SnowLuma-v2.4.2-linux-x64.tar.gz`：`2ed2cbcf826657fcbaf9c58c48718a44bb0e432bac7387e3b53be96803b1f6a3`（与包内 `checksums.sha256` 一致）

OneBot 11 连通性可以用 `curl -H "Authorization: Bearer <token>" http://127.0.0.1:3000/get_login_info` 检查；不要在聊天或日志里泄露 token。
