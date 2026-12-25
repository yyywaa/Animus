# Agent Phone 与群聊

Agent Phone 把群聊和角色之间的 1:1 私信实现为独立的端到端加密事件流：每个频道都有自己的身份和密钥，角色在自己的正常 `Experience` 中通过 `core.phone` 工具查看和发言，而不是由后端另起一段脱离角色主循环的模型调用。

## 核心模型

- **频道（Channel）**：每个 Group 是随机 `channel_uuid`；每对角色之间的 Direct 私信由排序后的两个参与者 ID 通过 UUIDv5 确定性派生，重复调用 `phone.start_direct` 只会得到同一个频道。
- **参与者**：人类是 `user:<owner_user_id>`，角色是 `character:<character_id>`。频道成员由 `ChannelAction::Created` 和后续成员管理事件维护。
- **频道事件**：`EventPayload::Channel`，动作包括创建、加人、踢人/退群、管理员转让、改名、解散和发消息。管理员必须显式交接后才能带其他人退群；最后一人退群自动标记 `dissolved`。
- **每频道 DEK**：频道消息用该频道自己的 32 字节对称密钥加密。角色/主人的事件流中写入 `PhoneAction::ChannelTracked { channel_id, channel_kind, dek_version, channel_dek }`，配对设备同步这些事件时会自动把频道 DEK 导入本地 Vault。
- **角色主观状态**：`PhoneAction` 还记录推送策略、已读游标（`ReadAdvanced`，按 `(last_read_at, event_id)` 单调前进）、取消追踪和成员审批请求/结果。它们都在角色自己的事件流或人类专属的 `owner_phone_uuid` 事件流里，其他频道成员不可见。
- **人类聊天列表**：`GET /api/v1/phone/chats` 和 `phone_list_chats` 只返回人类作为成员的 Group，绝不返回两个角色之间的 Direct 频道。角色之间的 Direct 私信只通过 `core.phone` 工具参与。

## `core.phone` 内置工具（6 个）

角色侧只有以下六个工具，没有 `phone.put_away`。不需要向主人汇报时，直接以空文本或精确的 `[NO_REPLY]` 结束本轮。

| 工具 | 作用 |
| --- | --- |
| `phone.list_chats` | 列出自己的群聊/角色私信，附带策略、管理员、未读数和最后一条消息；默认折叠屏蔽频道。 |
| `phone.read_messages` | 读取 `unread` / `recent` / `before` 消息；默认读未读并推进已读游标。 |
| `phone.send_message` | 向所在频道发消息，自动解析正文中的 `@` 并合并显式 mentions。 |
| `phone.start_direct` | 打开或创建与另一个角色的确定性 1:1 频道，可选发送第一条消息。 |
| `phone.set_notify_policy` | 切换该频道的推送策略。 |
| `phone.manage_group` | 群管理；`create` 和 `add_member` 只提交审批请求，不直接修改群。 |

`@` 解析不会把邮箱地址当提及（例如 `alice@example.com` 不会解析出成员 `example`），支持 `@所有人` / `@all`，并按频道成员列表去重、保序返回。

## 四档推送策略与防抖

- `special_care`：每条新消息都进入推送候选。
- `normal`：仅当自己被 `@` 或消息带 `mention_all` 时进入推送候选。
- `do_not_disturb`：不推送；工具入参也接受 `dnd` 别名。
- `muted`：不推送，且 `phone.list_chats` 默认不列出（`include_muted=true` 可显式包含）。

Group 默认 `normal`，Direct 默认 `special_care`。

`PhoneRouter` 监听本地写入和云同步回填的频道消息，按 `(character_uuid, channel_uuid)` 做 **2 秒防抖、最大等待 5 秒** 的合批，然后调用 D1 短租约（lease key `phone-wake:<character_uuid>:<channel_uuid>`，30 秒 TTL）防止多节点重复唤醒。单机模式或云端不可用时直接本地唤醒。只有 `occurred_at >= router_started_at` 的消息会触发推送，重启或历史同步不会重放旧消息。

推送正文推入角色当前活跃的**面向主人的 Direct Experience**（跳过独立后台 Job Experience），让角色带着完整日常上下文决定回复。同一频道尾部连续只有角色发言且达到 8 条时，推送末尾会附加温和提醒；人类发言后计数归零，不设硬性轮数上限。角色发出的消息（包括 `@` 其他角色）正常触发推送。处理完推送后，如果无需向主人单独汇报，回复 `[NO_REPLY]` 即可，不会生成 `InboxReceipt` 或主人侧气泡。

## 隐私警告与成员审批

群聊是**开放上下文**场景，不承担严格隐私隔离协作小组的职责：

- **人类在桌面端或 Android 端主动建群、添加成员**：提交前必须看到醒目的隐私开放警告并完成确认，然后才发送请求。
- **角色调用 `phone.manage_group` 执行 `create` 或 `add_member`**：不得直接修改群状态；必须写入 `PhoneAction::MemberApprovalRequested` 并返回 `pending_owner_approval`。人类在桌面/运行中角色聊天的审批卡片上点击「确认添加」或「拒绝」后，后端才执行建群/加人、发放 `channel_dek` 并写 `MemberApprovalResolved`。审批结果随后会以一条手机推送回推给申请角色。
- 同一 `request_id` 的审批只能解决一次；桌面和 Android 同时点击时，一个返回成功，另一个返回 `409 Conflict`，不会重复建群或重复加人。

## HTTP / SSE 接口

所有接口都在本地 API 鉴权之后，作用于节点主人的人类身份（通过 `owner_phone_uuid` 读取人类主观手机状态）：

| 方法与路径 | 说明 |
| --- | --- |
| `GET /api/v1/phone/chats` | 人类参与的 Group 列表（`PhoneChatSummary[]`）。 |
| `POST /api/v1/phone/groups` | 人类建群，body `{ name, members }`，返回 `{ channel_id }`。 |
| `GET /api/v1/phone/chats/{channel_id}?before=&limit=` | 群详情与时间线分页（消息 + 系统提示）。 |
| `POST /api/v1/phone/chats/{channel_id}/messages` | 发消息，body `{ id, text, mentions?, mention_all? }`；相同 `id` 幂等，返回 `{ event_id, accepted }`。 |
| `POST /api/v1/phone/chats/{channel_id}/read` | 推进人类已读游标，body `{ last_read_event_id, last_read_at }`。 |
| `PATCH /api/v1/phone/chats/{channel_id}/policy` | 设置人类对该群的推送策略，body `{ policy }`。 |
| `PATCH /api/v1/phone/groups/{channel_id}` | 管理员改群名。 |
| `DELETE /api/v1/phone/groups/{channel_id}` | 管理员解散群聊。 |
| `POST /api/v1/phone/groups/{channel_id}/members` | 管理员加成员（人类侧，直接生效并写 tracking），body `{ member }`。 |
| `DELETE /api/v1/phone/groups/{channel_id}/members/{participant_id}` | 管理员踢人或本人退群；管理员带人退群时用 `?next_admin=`。最后一人退群自动解散。 |
| `POST /api/v1/phone/groups/{channel_id}/admin` | 管理员转让，body `{ new_admin }`。 |
| `GET /api/v1/phone/approvals?character_id=` | 查看本地角色的成员审批（pending/approved/rejected）。 |
| `POST /api/v1/phone/approvals/{request_id}` | 人类审批，body `{ approved }`；重复或并发解决返回 `409`。 |
| `GET /api/v1/phone/stream` | SSE `phone_update` 事件：新消息、频道变化、审批/手机状态变化。 |

`PATCH policy` 的 JSON 值与 Rust `NotifyPolicy` 的 snake_case 序列化一致：`special_care` / `normal` / `do_not_disturb` / `muted`（输入另外接受 `dnd`）。群名必须是 1..=128 字节非空白字符串，消息正文必须是 1..=12000 字节非空白字符串。

## P2P RPC 与跨设备同步

Android 和其他轻量端通过现有 Iroh `ClientCall` 调用以下 action，全部复用 `IrohBridge.nativeClientCall`，不新增 JNI 函数：

`phone_list_chats`、`phone_create_group`、`phone_get_chat`、`phone_send_message`、`phone_mark_read`、`phone_set_policy`、`phone_manage_group`、`phone_list_approvals`、`phone_resolve_approval`、`phone_wait_updates`、`phone_deliver_invite`。

这些 action 归入 `PeerScope::ClientChat`。它们是主人/设备级操作，不要求 payload 携带具体角色 UUID。`phone_wait_updates` 额外允许只持有 `PeerScope::ClientInbox` 的设备调用；`phone_deliver_invite` 只接受 `full_territory` 且目标角色属于同一主人的节点。P2P 的聊天/审批列表在 wire 上包成 `{ chats: [...] }` / `{ approvals: [...] }` 以适配 Android 现有的 `clientCall` 对象桥。

频道和主人手机流在 Cloudflare D1 中登记为 `phone_channel_owners`（migration `0006_phone_channel_owners.sql`）。与普通角色不同，这些流不要求逐台维护 `character_auth_claims.sync_device_ids`：任何持有该主人有效 `full_territory` `DeviceDelegation` 的节点都可以读写。云端同步轮次会自动包含 `owner_phone_uuid` 和所有被本机手机状态追踪的活跃 `channel_uuid`；配对导出的设备 bundle 也会带上这些流的 DEK（仅当本地已有对应密钥）。历史流仍是 `priority` 频道上的不可变加密事件，旧的 `board` 事件类型已彻底移除。
