# QQ 协议端：NapCat 与 SnowLuma

Animus 的 QQ 内置服务通过 OneBot 11 或 Milky 接入第三方协议端。NapCat 和 SnowLuma 都是第三方 NTQQ 协议端，不是腾讯官方产品，使用前应了解账号风控风险。

## 上游现状（2026-12-30 核对）

- **NapCat**：原仓库 [NapNeko/NapCatQQ](https://github.com/NapNeko/NapCatQQ) 于 2026-11 停止维护，源码、标签和 Release 已清空，现在只剩 README 的 `Ending`。社区可用来源：
  - [Ming-QWQ520/NapCatQQ-M](https://github.com/Ming-QWQ520/NapCatQQ-M/releases)：社区延续分支，最新 `v4.18.45`，Release 提供 Windows 包
  - [XueyuanPang-Google/NapCatQQ](https://github.com/XueyuanPang-Google/NapCatQQ)：完整源码历史与 Release 存档
  - [vb2250158/NapCatQQ 4.18.4](https://github.com/vb2250158/NapCatQQ/releases/tag/4.18.4)：`NapCat.Shell.Linux-macOS.zip`，当前可用的 Linux/macOS 跨平台包
- **SnowLuma**：原仓库 `SnowLuma/SnowLuma` 已下线（访问返回 404），社区镜像 [TomyJan/SnowLuma](https://github.com/TomyJan/SnowLuma/releases/tag/v2.4.2) 保留了 `v2.4.2` 的 Windows x64、Linux x64/arm64 产物；[XingYunStar/snowluma](https://github.com/XingYunStar/snowluma/releases/tag/v2.4.2) 还保存了 Docker 镜像 tar。**没有 macOS 原生包**。SnowLuma 使用源码可见非商业许可，不是 OSI 开源许可。

## 协议兼容

NapCat 和 SnowLuma 都提供 **OneBot 11**（HTTP/WebSocket）。Animus 的连接检查只依赖 `get_login_info`，QQ 工具依赖联系人、群成员、文本发送等基础 OneBot 动作，因此两者都可以接入：

- NapCat：面板“用 NapCat 接入”，或“连接已有服务 → OneBot 11”
- SnowLuma：面板“连接已有服务 → OneBot 11”

它们不是可以直接互换的二进制或配置：WebUI 端口不同（NapCat 默认 `6099`，SnowLuma 默认 `5099`）、配置格式不同；NapCat 的扩展 API 和事件不保证在 SnowLuma 中完全一致。Animus 目前只使用基础动作，所以兼容范围足够。两者都需要本机运行 QQNT 客户端并由协议端接管。

## Mac（Apple Silicon）

Mac 上只能原生使用 NapCat；SnowLuma 没有 macOS 产物。

1. 下载 [NapCat 4.18.4 Linux/macOS 包](https://github.com/vb2250158/NapCatQQ/releases/tag/4.18.4) 并解压。该包在 Windows 上构建，官方说明提到尚未在真实 Linux/macOS 上验证；本机也尚未实际替换 QQ.app。
2. 完全退出 QQ，备份 `/Applications/QQ.app/Contents/Resources/app/package.json`。
3. 把解压出的 `napcat/` 目录复制到 `/Applications/QQ.app/Contents/Resources/app/`。
4. 将 `package.json` 的 `main` 改为 `./napcat/napcat.mjs`。
5. 重新签名，否则 QQ 拒绝启动：
   ```bash
   sudo codesign --force --deep --sign - /Applications/QQ.app
   ```
6. 启动 QQ，在控制台查看 WebUI 地址（默认 `http://127.0.0.1:6099`）和初始 token，打开 WebUI 扫码登录。
7. 在 NapCat 网络配置中添加 OneBot 11 **HTTP 服务端**，监听 `127.0.0.1:3000`，设置访问 token；保持 QQ 运行。
8. 回到 Animus“用 NapCat 接入”：填写 `http://127.0.0.1:3000`，粘贴 token 或先在 Animus 生成 token 再填到 NapCat，检查连接并确认 QQ 号。

注意：QQ 自动更新后需要重做替换和签名；NapCat 的 WebUI 终端面板在 macOS 不可用，但不影响消息收发。NapCat 数据目录是 `~/Library/Application Support/QQ`。

## VPS（Debian x86_64，无桌面环境）

NapCat 和 SnowLuma 都需要本机 QQNT 进程；无桌面环境通常要先准备 Xvfb/虚拟显示，**本机 VPS 尚未实际安装和验证 QQNT，以下为操作步骤，不要在生产环境中未经验证直接替换**。安装前备份 Animus 数据和现有 QQ 配置；QQ 和协议端以哪个系统用户运行，Animus 节点就要能通过 `127.0.0.1` 访问它。

### NapCat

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
