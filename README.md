# Animus
你的小小幽灵。

利用P2P网络和Cloudflare Workers搭建的多设备游离personal agent。
如果说“意识”来源于状态，我们剥离了系统的状态富集地。你的VPS，Mac，PC电脑，甚至你的安卓手机，都可以成为Animus的状态存储地，依靠cloudflare完成状态统一管理。

## 在 Mac 上双击启动

1. 克隆或下载并解压整个仓库，在访达中双击根目录的 `Animus.command`。
2. 首次启动会检查编译工具。如果 macOS 提示安装 Apple 命令行工具，安装完成后再次双击。如果缺少 Rust，在终端输入 `y` 可安装稳定版。首次编译需要联网，之后会复用编译结果。
3. 看到 `你 >` 后输入消息并按回车。第一次发送时按提示输入可以调用所选模型的 OpenAI API Key。密钥输入时隐藏，保存在本机的数据目录中。
4. 输入 `/model` 按编号选择模型，也可以输入 `/model gpt-5-mini`。选择对下一条消息生效，下次启动会继续使用。输入 `/quit` 关闭节点。

试聊使用本机节点，单机体验无需配置 Cloudflare。聊天记录和配置位于 `~/Library/Application Support/Animus/data/`，文件工具的工作目录是同级的 `workspace/`。如果在终端启动，请在仓库根目录运行 `zsh ./Animus.command`。
