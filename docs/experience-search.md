# 经历目录与检索

桌面端的「经历」面板默认展示当前角色的**经历目录**（按最后活跃时间倒序排列），每张卡片展示标题、状态、时间、来源设备、标签和摘要，不再默认平铺原始对话上下文。输入关键词时才会执行本地全文检索，并按经历聚合展示命中片段。

进入单段经历后，可以维护该经历的标题、状态、标签和摘要，也可以点击「AI 总结」主动调用当前角色的模型为该段经历生成摘要；需要核对细节时可按时间正序展开原始对话记录。所有维护操作都会落盘为 `ExperienceUpdated` 事件并参与跨设备同步。

接口：
- `GET /api/v1/characters/{id}/experiences`：返回经历目录（含 `summary`、`tags`、`status`）。
- `PATCH /api/v1/characters/{id}/experiences/{exp_id}`：维护 `title`、`summary`、`tags`、`status`（`summary` 最多 1000 字符，传空串可清空）。
- `POST /api/v1/characters/{id}/experiences/{exp_id}/summarize`：读取该经历本机可见对话记录与最近 checkpoint，调用当前角色模型生成简洁摘要并写回 `ExperienceUpdated`。
- `POST /api/v1/characters/{id}/experiences/search`：支持 `query`、`tags`、`source_device_id`、`experience_id`、`since`、`until`、`before` 和 `limit`。时间为 Unix 毫秒，包含边界；三个字符以上走 SQLite FTS5 trigram，一两个字符走子串查找。

本地派生索引首次查询时从账本构建，后续按本地入库顺序增量补齐。索引覆盖标题、摘要、标签、用户消息和可见回复，排除已撤回和被拒绝的事件。

Agent 侧的新建上下文 `[experience_directory]`、`experience.list` 会直接带上各段经历的 `summary`；角色可主动调用 `experience.update` 维护标题、摘要、标签与状态，并通过 `experience.search` / `experience.open` 查阅自己本机可见的记录。通用远程工具 RPC 不开放 `experience.search`。
