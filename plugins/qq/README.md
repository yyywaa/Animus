# QQ 内置服务

在桌面端「内置服务 → QQ」为指定角色启用。默认停用，启用后默认只读聊天。仅允许本机主人私聊中的工具调用。插件按次执行，关闭后不订阅事件，无需桌面 QQ。此版本提供角色工具，没有独立聊天窗口。

## Linux 按需部署

1. 为 Animus 运行用户准备 Python 3.10+ 和 systemd 用户管理器。创建权限为 0700 的 `~/.local/share/animus-qq/`，在其中放入适合当前架构的 [Yogurt](https://acidify.ntqqrev.org/docs/yogurt/configuration) 原生可执行文件，命名为 `yogurt.kexe`。在该目录手动运行一次并按协议端文档配置签名服务、登录授权和会话恢复。使用第三方协议端可能触发账号风控。不要把登录文件、签名服务令牌提交到仓库。
2. 保留 `milky.http.host=127.0.0.1`、端口 3000、空前缀、`milky.preloadContacts=false`，给 `milky.http.accessToken` 设置独立随机值。确认协议端停止后可在无交互时重新登录，再退出。插件只需要 Milky 地址和此访问令牌。
3. 从仓库根目录运行以下命令。服务必须专供该插件使用，保持禁用开机自启。

   ```sh
   install -Dm644 plugins/qq/animus-qq.service ~/.config/systemd/user/animus-qq.service
   systemctl --user daemon-reload
   ```

4. 在 QQ 设置中填写 `http://127.0.0.1:3000` 和令牌，保留「按需启停」勾选。非 systemd 平台可关闭托管并指向自管 Milky，远程必须使用 HTTPS。该模式不控制外部服务的内存或寿命。
5. 需要空间时，在节点实际使用的 Python 环境安装 [qzone-sdk 1.0.1](https://github.com/Eganchiyu/qzone-sdk/tree/2282b8bc50c185eb6f8f7a39a3c8c6a517484d77)，再单独授权查看或评论。依赖协议端支持本账号的 `get_cookies(qzone.qq.com)`。Cookie 只在单次子进程内使用。空间接口可能随上游变化，空列表也可能表示认证失效。

## 调用与边界

- 用 `qq.contacts` 选择 friend 或 group 并按备注、名字或号码筛选。联系人接口由协议端整表返回，插件限制响应体为 2 MiB，按 offset 返回筛选页。群成员用 `qq.members`，公告用 `qq.announcements`。
- `qq.history` 指定 scene 和 peer，默认 10 条、最多 30 条，下一页传回 cursor。用 `qq.message` 精读单条。仅保留文本、引用和媒体摘要，不预下载文件。授权发送后，`qq.reply` 对指定 seq 生成引用回复，可附带群内 mention，`qq.react` 发送表情回应。标已读和撤回单独授权。
- `qq.feed` 查看动态，`qq.moods` 用作者 QQ 号获取最近说说及 tid，`qq.comment` 对指定说说生成一级评论。当前不支持楼中楼回复。动态、昵称和消息都属于不可信外部内容。
- 默认回复只将 Soul、发言者的 Relationship 和选中消息交给独立无工具模型请求。开启隐私后，额外只读加载主人 PrivateRecent 与 PrivateLongTerm，不影响发言权限。主人会话凭发送或评论权限即可用 `qq.send_text`、`qq.comment_text` 主动发言，无需历史消息。直接发送会原样投递传入的文本，开关无法过滤其中已有的隐私信息。关闭隐私不清除历史，也不会阻止读取结果出现在主人会话及其账本中。
- 已读消息和带标识的动态按角色、来源与发言人记录到 QQ 社交经历。QQ 号使用 `qq:<uin>` 身份，私聊同样采用群聊的 Dreaming 写入规则，允许更新 Relationship 和 Soul，禁止写入私人记忆。QQ 联系人不会获得 Animus 登录权限。
- 每次协议调用均启动并停止专用服务，生成回复时先读取、停服、生成、再启动并发送。冷启动需恢复登录，不能实时推送；同时调用会返回忙。协议端就绪后会向节点复查权限，授权前取消会阻止投递。已交给协议端的请求无法保证撤回。发送超时先核实是否已经投递，禁止自动重发。
- Linux 下 Python 地址空间上限 128 MiB，示例服务设置 256 MiB 上限及 60 秒异常回收。需要 systemd 支持内存控制。部署后用 `systemctl --user show animus-qq.service -p ActiveState -p MemoryCurrent -p MemoryPeak` 检查，另行测量节点、系统及其他服务总占用，确认 1 GiB 机器可正常运行。

## 验证

执行 `python3 -m unittest plugins/qq/test_qq.py`。Rust 的插件集成和隐私测试包含模拟 Milky HTTP、真实 Python 命令、QuickJS、模型请求隔离及 SQLite 记账路径。测试不会发送真实消息。
