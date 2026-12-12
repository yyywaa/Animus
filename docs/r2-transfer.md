# R2 文件中转与备份副本

这个功能按需启用。使用 cloud/wrangler.toml 中已有的 BACKUP_BUCKET 绑定，在当前 Worker 的每个用户账本执行 0002_vault.sql 迁移。不要公开 R2 桶。各账号沿用原有同步凭据，R2 对象索引由各自的 D1 管理。没有绑定时，其他同步接口继续工作。新增功能不会自动上传文件。

桌面打开「同步与备份 → R2 文件与备份」。在本机节点的工作区中选择普通文件，或者从备份列表选择 .animus 便携备份，然后点击上传。普通文件按原内容传输，不进行额外的端到端加密，文件名和大小对同一账本的设备可见。涉及隐私的内容请先在本地加密。本机 .auto、backup.key、设备密钥和旧版明文快照不会作为备份导出。

中断后重新选择相同文件可从已确认的分块继续。下载会先写入本机暂存区，分块和完整 SHA-256 校验通过后才发布。普通文件保存到数据目录的 vault 子目录，不覆盖已有同名文件。便携备份保存到 backups，搭配加密备份 PR 的验证与恢复向导使用。请在 Cloudflare 之外保留原始归档与单独保管的口令。

每个文件上限 4 GiB，每块 4 MiB。远端使用 HTTPS，本机回环地址允许 HTTP 测试。Worker 通过 [R2 的 Workers API](https://developers.cloudflare.com/r2/api/workers/workers-api-reference/) 直接流式写入，按分块条件写和 D1 偏移量恢复中断的传输。对象目录中的 received 等于 size 才可下载。分块是独立对象，不能把某一个 R2 对象直接当成完整归档。当前版本不会自动删除远端副本或未完成分块。远端恢复需要保留对应的 D1 索引。

客户端接口为 GET /api/v1/vault?page=0、GET /api/v1/vault/local、POST /api/v1/vault（path）和 POST /api/v1/vault/download（id）。只对个人节点的受保护接口开放。
