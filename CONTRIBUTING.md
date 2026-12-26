# 参与 Animus 开发

先读[模块地图](docs/architecture.md)，再对照 [AGENTS.md](AGENTS.md) 确认状态、权限和存储边界。提交问题时附上系统、版本、最短复现步骤和预期结果。请用样例数据，移除令牌、连接码、聊天记录和本机路径。

## 分支与评审

先核对目标仓库的远程分支、PR 基线与实际推送地址。沿用已有的 `codex/<topic>` 风格，例如 `codex/chat-reconnect`。一次 PR 聚焦一个可独立验证的行为，列出动机、变更范围、验证结果和未覆盖的平台。界面变化附前后截图，涉及存储格式时说明旧数据如何读取和回滚。

建议小团队先保留 `main` 作为稳定基线，按版本打标签。多人同时联调桌面、节点与 Android 时，可约定一个 `dev` 集成分支，功能 PR 先合入它，联调通过后再发 PR 到 `main`。仅需并行维护旧版本时再开维护分支。这里描述的是建议流程，实际合并目标以维护者确认为准。

## Commit 示例

标题用 `type(scope): summary`，沿用英文。正文说明原来的问题、关键取舍和复验方法。以下为示例，提交时替换为实际结果。

```text
fix(android): preserve pending messages across reconnects

A dropped connection could clear a draft before the node acknowledged it.
Keep the draft until acknowledgement and reuse the original request ID.

Verified by disconnecting after send, reconnecting and checking that
the conversation contains one copy of the message.
```

## 按改动选择验证

从仓库根目录运行，先按对应模块的锁文件安装依赖。

| 范围 | 检查 |
| --- | --- |
| 节点 | `cargo test --locked --manifest-path node/Cargo.toml`，涉及持久化时覆盖重启重放和重复投递 |
| 桌面 | `pnpm --dir desktop typecheck` 和 `pnpm --dir desktop build`，再实测相关交互 |
| 云端 | `pnpm --dir cloud typecheck` 和 `pnpm --dir cloud test`，使用隔离数据 |
| Android | 按 [README](README.md#构建-apk) 构建，并在测试设备上验证配对、断线重连和权限拒绝 |

## 准备可下载版本

1. 选定通过联调的提交。预览用 `vX.Y.Z-rc.1`，稳定版用 `vX.Y.Z`。只有实际验证过的版本才发布，保留上一稳定版供回退。
2. 按平台列出附件、处理器架构和最低系统要求。桌面包应包含 Electron、前端资源与对应平台的 `animus-node`。Android 需要另一个在线节点。单独标明源码包、调试包与签名安装包。
3. 在未安装开发工具的干净环境验证下载、解压或安装、首次启动、配置模型和重启。升级前先备份并验证恢复。检查包内没有开发者配置、数据库、密钥或配对记录。
4. 核对签名、第三方许可、对应源码及 SHA-256。发布说明应包含用户可见变化、已知问题、兼容性和回退办法。由维护者确认目标仓库、标签和公开范围后发布。
