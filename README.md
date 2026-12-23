<p align="center">
  <img src="desktop/assets/icon.svg" width="128" height="128" alt="Animus" />
</p>

<h1 align="center">Animus</h1>
<p align="center">你的小小幽灵。</p>

利用 P2P 网络和 Cloudflare Workers 搭建的多设备游离 Personal Agent。
如果说“意识”来源于状态，我们剥离了系统的状态富集地。你的 VPS、Mac、PC 电脑，甚至你的安卓手机，都可以成为 Animus 的状态存储地，依靠 Cloudflare 完成状态统一管理。

---

## 1. 快速上手（单机运行）

单机体验不需要配置 Cloudflare 或任何远程服务器。

### 启动桌面端

```bash
cargo build --locked --manifest-path node/Cargo.toml --target-dir node/target
pnpm --dir desktop install
pnpm --dir desktop start
```

在 macOS 上也可以直接安装为原生应用入口（默认装到 `~/Applications/Animus.app`，也可传入 `/Applications/Animus.app`，安装后可从 Spotlight 启动或固定到 Dock）：

```bash
./scripts/install_mac_app.sh /Applications/Animus.app
```

桌面端启动时会自动检查并拉起本机 `animus-node`。在左下角「全局模型」添加模型连接（支持 OpenAI Responses API、Chat Completions、ChatGPT OAuth 与 Antigravity ACP）并选定默认模型后，即可开始对话。桌面端支持多角色严格隔离、连续对话时间线、经历目录与 AI 摘要、拖拽/点选附带本地文件路径、插件与内置服务管理、主题换肤（内置默认、`Cloudra`、`Caffeine Ink` 以及本地自定义组件包导入），以及多设备节点图与备份同步。

### 启用内置服务

打开桌面端「服务与账号 → 内置服务」，展开邮箱管理、网络搜索、学习通或消息渠道，配置账号、权限和适用角色，再点击「启用」。四项服务随节点分发，首次默认停用，运行时需要节点能执行 `python3`。

已手动导入的同名服务优先使用本机版本，目录会标注「本机导入版」。第三方插件仍可通过「导入服务」添加。

#### 连接邮箱

在「邮箱管理 → 添加邮箱」中先选服务商，再选登录方式。配置账号不会自动启用服务。可先在「权限与配置」中选择读取、发信等权限，再发起 OAuth 授权。扩大权限时可能需要重新授权。

| 邮箱 | 浏览器授权 | IMAP / SMTP |
| --- | --- | --- |
| QQ 邮箱 | 腾讯 MCP，尝试以 Animus 身份动态注册。若服务商拒绝，可填写获准的 Client ID 或改用授权码 | 客户端授权码 |
| Gmail、Outlook | 在「权限与配置」中提供 Google 或 Microsoft 应用的 Client ID 和所需密钥 | 仅适用于服务商允许密码认证的账号 |
| Fastmail | JMAP，尝试动态注册。可查阅、搜索、标记邮件 | 用应用专用密码收发 |
| 163、126、iCloud、自定义 | 暂无 | 按服务商要求提供授权码或应用专用密码 |

桌面节点默认回调地址为 `http://127.0.0.1:8787/api/v1/oauth/callback`。注册应用时请以实际节点地址和端口为准。QQ 的草稿、归档和移动操作请使用 IMAP。腾讯 MCP 可用的工具取决于账号授权及服务端返回的工具列表。

### 仅启动无界面节点（如 VPS 或工作电脑）

```bash
cargo run --release --locked --manifest-path node/Cargo.toml --target-dir node/target
```

首次启动会在数据目录下自动生成 `config.json`、`device.key`、`peers.json` 与 `api.token`。

桌面端左下角「全局模型」设置当前节点的默认模型。先添加服务商，再点选模型。点击聊天标题的模型名或右栏的模型卡片可单独设置当前角色，选「跟随全局」恢复继承。连接凭据只保留在当前节点，同一服务商可添加多个不同名称的 API Key 连接。修改连接凭据会影响引用它的所有角色。

无桌面环境可在 `config.json` 的 `llm` 对象中配置以下字段，保留原有预算等其他字段。模型连接 ID 应在节点内唯一，`global` 保留给角色继承。

```json
{
  "connections": {
    "work": {
      "name": "OpenAI",
      "backend": "responses",
      "base_url": "https://api.openai.com/v1",
      "api_key": "YOUR_API_KEY"
    }
  },
  "connection_id": "work",
  "default_model": "gpt-5"
}
```


---

## 2. 核心机制：记忆、经历、做梦与巢穴

- **四层隐私正交 Memory（不使用 RAG）**：每个角色按 `character_id` 独立维护 `Soul`（纯粹自我，全场合加载）、`Relationship`（公开社交印象，私聊与群聊均可安全加载）、以及 `PrivateLongTerm` / `PrivateRecent`（强隐私记忆，物理上仅限 1:1 独处私聊加载，绝不进入群聊）。
- **Experience 连续时间线与经历目录**：无需手动新建或切换 Session。桌面端将私聊经历拼接为连续时间线（支持窗口懒加载与滚动锚定），并提供「经历目录」面板，支持 FTS5 全文与标签检索、编辑标题/状态/标签/摘要，以及按需调用当前角色模型生成摘要。
- **Dreaming（后台做梦沉淀）**：按角色与有新内容的经历逐段运行。角色带着自身身份（`letter.md`、基础设定与 `Soul`）先在严格受限的只读范围内自主查阅旧经历或展开 Compact 摘要，再逐页独立判断记忆更新（公开页不接触私密记忆与私聊探索笔记），主人私聊中还可在目录里留下一条状态为 `Completed` 的「给醒来的自己」短信，最后独立执行可复用技能整理。
- **巢穴笔记与自建插件（Habitat）**：内置 `animus-habitat` 指南，角色在主人私聊中可维护按设备隔离的私密巢穴工作笔记，按需编写并热重载本地插件。

---

## 3. 多设备互联与权限隔离

Animus 内嵌 Iroh P2P 网络，设备配对后即可通过 QUIC 加密直连（支持局域网、ZeroTier 或自托管 Relay）。

理解权限配置只需记住一条规则：**每台设备自己的 `peers.json`（即桌面端「活动空间 / 连接新设备」里勾选的权限），只控制“对方连过来能对本机做什么”，不影响本机单向连出去。**

### 权限域说明

| 权限标识 | 说明 |
| :--- | :--- |
| `capabilities` | 查看本机设备名、已加载工具/插件列表与基础节点信息（只读元信息） |
| `client_chat` | 作为轻量客户端列角色、拉取当前聊天流、发送消息并接收流式回复 |
| `client_admin` | 作为轻量客户端读写四层 Memory、增删改角色、手动触发 Compact 与 Dreaming |
| `experience_pull` | 跨设备热拉取本机尚未同步上云的近期经历尾段 |
| `notify` | 向本机发送轻量状态通知 |
| `rpc_tool` | 远程调用本机的只读工具及外部插件工具 |
| `rpc_shell` | 高危叠加权限；与 `rpc_tool` 同时授予时，额外允许远程调用 `bash`、`write`、`edit`、`task_kill` |

### 常见设备角色与权限组合

| 场景组合 | 我方主节点给对方的权限 | 对方设备给我方的权限 | Agent 实际能做的事与隔离边界 |
| :--- | :--- | :--- | :--- |
| **工作设备（只读查资料）** | `[]`（全空） | `capabilities`, `rpc_tool` | 我方 Agent 能发现工作电脑上的工具、远程读文件或调只读插件，但调 `bash`/`write`/`edit`/`task_kill` 会被拒；工作电脑端连回来任何请求全被拦截，完全看不到聊天记录和记忆 |
| **工作设备（完整操作电脑）** | `[]`（全空） | `capabilities`, `rpc_tool`, `rpc_shell` | 我方 Agent 能在工作电脑上完整干活（跑 `bash`、读写改文件、管后台任务、调插件）；工作电脑端依然拿不到任何入站权限，既看不到我方聊天记录、记忆，也不能借我方发消息 |
| **手机 / 自有轻量端（只聊天）** | `capabilities`, `client_chat` | 无（轻量端不对外提供工具） | 手机可以列角色、看当前聊天流、给角色发消息并收流式回复，但不能读写 Memory、不能增删改角色、也不能手动触发 Compact / Dreaming |
| **手机 / 自有轻量端（完整控制）** | `capabilities`, `client_chat`, `client_admin` | 无（轻量端不对外提供工具） | 手机拥有完整客户端控制权，除了聊天和看流之外，还能直接改四层 Memory、增删改角色、手动 Compact 和 Dreaming，但不能远程在主节点上直接调 `rpc_tool` / `bash` |
| **自有完整设备互通（Mac / PC / VPS）** | `capabilities`, `experience_pull`, `notify`, `rpc_tool`, `rpc_shell`（按需加 `client_chat`, `client_admin`） | 双向对称同上 | 两边完全平权协作：Agent 能互相发现插件、跨机热拉还没来得及上云的近期经历、发轻量通知，也能直接带着 `device` 参数互相跑命令和改文件 |

> **硬性安全边界**：无论如何授权，记忆与经历写入工具（`memory.update_soul`、`memory.update_relationship`、`memory.update_private`、`experience.create`、`experience.update`）永远禁止通过 `rpc_tool` 远程调用；同时协议层禁止多跳转发，已配对设备无法借道主节点再去遥控第三台设备。

### 实操示例：接入一台工作电脑且不暴露聊天记录

1. 在工作电脑上启动 `animus-node`，**不要**配置 `cloud.sync_url` 和 LLM `api_key`，工作电脑本地不会同步任何聊天记录与 Memory。
2. 在工作电脑上把你自己的主节点（Mac / VPS）加入已配对设备，按需勾选 `capabilities` + `rpc_tool`（需要让 Agent 跑命令和改文件时再勾选 `rpc_shell`）。
3. 在你自己的主节点桌面端打开「活动空间 → 连接新设备」，粘贴工作电脑的设备连接码，点选 **「工作设备（无入站权限）」** 预设（权限保持全空 `[]`）并添加。
4. 之后在自己的设备上直接和 Animus 对话，让它去工作电脑查文件、跑脚本或改代码即可；对话内容、上下文与记忆全程只保留在你自己的设备和云端账本中。

---

## 4. 安卓客户端（内嵌 Iroh P2P 节点）

安卓端位于 `android/`，使用原生 Kotlin + Jetpack Compose 编写，内嵌交叉编译的 Rust Iroh 动态库（`libanimus_iroh.so`）。手机安装 APK 后即拥有独立持久身份，直接通过 P2P 连接你的主节点。

### 构建 APK

准备好 Android SDK / NDK 与 Rust `aarch64-linux-android` target 后，运行一键构建脚本：

```bash
./scripts/build_android_apk.sh
```

构建产物位于 `android/app/build/outputs/apk/debug/app-debug.apk`，传到手机直接安装即可。

### 固定主机端口并配对连接

在电脑或 VPS 节点上运行端口固定脚本（默认固定 UDP 端口 `54259`，也可自行指定端口号），脚本会自动写入 `config.json` 并打印可供手机直接粘贴的 `Endpoint ID` 与 `Direct IP:Port`：

```bash
./scripts/pin_p2p_port.sh 54259
```

> 若此前未固定过端口，运行脚本后请重启一次桌面端或 `animus-node` 使固定端口生效。

随后完成配对即可直连：

1. 打开手机上的 Animus，复制手机自己的 **Endpoint ID**，在桌面端右侧「活动空间 / 连接新设备」中粘贴手机连接码，选择 **「手机轻量端」** 预设（自动勾选 `capabilities`、`client_chat`、`client_admin`；若只希望手机聊天不修改记忆，可取消 `client_admin`）并添加。
2. 在手机右上角打开「节点配对」面板，填入上一步脚本输出的 **Host Endpoint ID** 与 **Direct IP:Port**（同局域网 Wi-Fi 或 ZeroTier 下均可毫秒级 QUIC 直连；若节点已配置公网自托管 Relay，也可填写自定义 Relay URL），点击 **Pair & Connect** 即可进入角色列表并开始流式对话。

> **过渡说明**：目前手动固定端口并复制 `Endpoint ID` / `IP:Port` 为早期过渡方案，后续会在桌面端与安卓端加入扫码一键配对。

### 发完消息后锁屏与断线补发

请保持 Android 客户端与主机节点版本同步。手机会先把消息和唯一 ID 存在本机，主机写入 SQLite 后手机显示 `Received by host`，此时即可锁屏，在线主机会继续完成生成，重新打开该角色即可看到已保存的回复。若锁屏时主机尚未收到消息，WorkManager 会在网络恢复后自动重试，同一个 ID 只会触发一次模型执行。

---

## 共享电脑登录（macOS / Linux 节点）

多人可以通过浏览器登录同一个共享节点。每个 Animus 账号有独立的 SQLite、角色目录、模型配置、工具注册表和对话上下文。相同的角色 ID（例如初始角色 `assistant`）在不同账号下对应不同的数据。共享模式提供聊天、聊天记录和个人 Memory API。P2P、云同步、Shell、文件和外部插件仍由个人节点模式提供。

**部署**　在独立的系统服务账号或受信的远程主机上运行节点。数据目录及其父目录由管理员控制。无论大家共用一个系统账号还是分别登录系统，都从浏览器进入同一个 HTTPS 地址，各用自己的 Animus 登录密钥。共用操作系统账号时，使用受信的临时浏览器配置并关闭密码保存；能控制浏览器、键盘或服务进程的人仍能看到正在使用的凭据和明文。

1. 以服务账号运行 `animus-node shared add-user alice`，然后为 Bob 重复一次。命令只输出一次个人随机密钥，通过私密渠道交给本人。数据保存在节点数据目录下的 `shared-users/<用户名>/`，首次创建的账号是空账本。服务端只保存登录密钥的 SHA-256 摘要。
2. 在各账号目录的 `config.json` 中配置 `llm.connections`，将 `llm.connection_id` 指向对应连接并设置 `llm.default_model`。使用同一个 `ANIMUS_DATA_DIR` 启动 `animus-node shared`。本机开发默认监听 `127.0.0.1:8788`。
3. 在共享主机上给浏览器提供独立的 HTTPS 域名。反向代理转发到由 `ANIMUS_SHARED_SOCKET` 指定的 Unix socket。将 socket 放在只有服务账号可写、代理账号有遍历权限的目录，并让代理所在组可访问该 socket（模式为 `0660`）。这样其他本地用户无法接管代理的后端地址。进程异常退出后若 socket 残留，管理员需先确认原进程已停止，再清理它。
4. 浏览器输入用户名和个人密钥即可聊天。点击「退出账号」、切走标签页或刷新页面会清除页面内容和内存中的会话。服务端会话最多有效 30 分钟，同账号再次登录会撤销旧会话。节点启动时加载账号；新增账号或运行 `animus-node shared rotate-key alice` 后重启共享节点生效。禁用账号可移走其 `credential.sha256` 后重启，账本仍保留。

---

## 5. 云端同步与备份（可选）

如果你有多台自有电脑（如 Mac + PC + VPS），希望跨设备共享长期 Memory 与过往经历，可以部署 `cloud/` 目录下的 Cloudflare Worker + D1 账本：

1. 在 `cloud/` 下配置 `wrangler.toml` 与 D1 数据库，执行迁移并部署 Worker。
2. 在每台**自有设备**的桌面端「配置与角色」或 `config.json` 中填入 `cloud.sync_url` 与 `cloud.sync_token`。
3. 打开桌面端「同步与备份」可随时触发手动同步/备份，节点也会在距离上次成功备份满 24 小时后自动执行本地快照备份。

> 工作电脑若不希望接触个人聊天记录，请勿在工作电脑上填写 `cloud.sync_url` 与 `cloud.sync_token`。

---

如果你关心底层事件模型、同步协议与整体设计原则，请参阅 [AGENTS.md](AGENTS.md) 与 `docs/superpowers/specs/` 目录下的设计文档。
