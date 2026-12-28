# Fold Cache & Conservative Log Compaction (Design & Execution Plan)

2026-12-24 · 设计规范与 Superpowers 分阶段执行计划 · 接续 [AGENTS.md](../../../AGENTS.md) §5

> **For the Implementing Agent:** Execute strictly in order: **Stage 1 (Tasks 1–3) → Stage 2 (Tasks 4–6) → Stage 3 (Tasks 7–8)**. Every Task is one self-contained, testable commit. Stage 2 builds the entire read/snapshot/archive/FTS path with **zero data deletion**; only Stage 3 enables batched `DELETE`. Run `ANIMUS_VAULT_KEY_HEX="$(openssl rand -hex 32)" cargo test --offline ...` inside `node/` and `git diff --check` before every commit.

---

## Part A: Design Spec & Invariants

### 1. 热库、冷归档与本地派生缓存分层
Animus 依然坚持**端到端加密的不可变事件溯源**，不引入就地修改历史的覆盖写数据库。为同时保证冷启动性能（$O(\text{增量})$）与热库容量封顶（适配 Cloudflare D1 Free 500 MB 单库上限与小型 VPS 磁盘），明确三层分工：
- **热库（Local SQLite + Cloudflare D1）**：保存 `权威加密快照（cutoff_cloud_seq）` + `cloud_seq > cutoff_cloud_seq` 的剩余热事件 + 本地未同步 `pending` 事件。
- **冷归档（Cloudflare R2 + 本地独立归档目录 `<data_dir>/archives/`）**：保存所有被截断前缀的完整原始加密事件与对应快照，可随时离线校验与完整重建历史，并纳入 `archive.rs` 便携备份与恢复。
- **本地派生缓存（`fold_cache`）**：不参与同步与备份，随时可清空重算，用于加速 `CoreState` 加载。

### 2. 单一全局水位 `cutoff_cloud_seq`
`load_events` 的规范折叠顺序为：
```sql
ORDER BY (sync_state != 'synced') ASC, cloud_seq ASC, local_seq ASC
```
`cloud_seq` 在 D1 中是跨 `priority` / `stream` 通道的**单一全局自增序列**，因此：
1. **绝不按通道拆分 cutoff**：无论 Phase 1 派生缓存还是 Phase 2 权威截断，水位均统一为单一的 `cutoff_cloud_seq: u64`。
2. **快照定义**：某角色的快照 = 该角色所有 `sync_state == 'synced'` 且 `cloud_seq <= cutoff_cloud_seq` 的事件按规范顺序 `fold` 出的 `CoreState`；`pending` 事件永不进入快照，始终在快照之后按 `local_seq` 重放。
3. **前缀完整性校验**：节点构建权威快照前，必须证明已拥有 D1 在 `<= cutoff_cloud_seq` 范围内的完整连续前缀（两通道游标 `>= cutoff_cloud_seq`，且 D1 核对前缀事件数与 `event_id` 摘要一致）。
4. **单调不回退**：本地一旦应用了 `cutoff = C1`，任何 `cutoff < C1` 的快照指令一律拒绝；追平后双通道游标更新为 `max(old_cursor, cutoff)`。
5. **纯单机模式（未配置云同步）**：使用独立的 `local_cutoff_seq: i64` 标识“本地权威已折叠前缀”（`local_seq <= local_cutoff_seq`），同样先完成本地 `<data_dir>/archives/` 冷归档校验；日后首次接入云同步时以 `committed_snapshots` 作为初始权威状态上传。

### 3. 快照加密、R2 存储与去重/墓碑保留
- `CoreState` 增加 `Serialize, Deserialize`，`memories: BTreeMap<MemorySlot, MemoryDoc>` 固定序列化为有序 `Vec<(MemorySlot, MemoryDoc)>`（避免 `serde_json` 不支持结构变体 enum 作为 map key）。
- **快照密文存 R2，不塞进 D1 行**：规避 D1 单行 2 MB 上限并节省 500 MB 库空间。权威快照以角色 `CharacterDek`（`XChaCha20-Poly1305`，AAD 绑定 `character_uuid || schema_version || cutoff_cloud_seq || dek_version`）加密后写入 R2；D1 的 `character_snapshots` 表仅存元数据（`r2_key`, `snapshot_sha256`, `archive_r2_key`, `archive_sha256`, `cutoff_cloud_seq`, `dek_version`, `owner_sig`）。
- **去重集合与隐私墓碑**：
  - `seen_event_ids`：对已归档的经历在 `ExperienceSummary` 上标记 `stream_archived: bool`，同时保留热库中仍活跃经历的 `stream_tip` ID，避免误判缺 stream；
  - `revoked_event_ids`：保留所有仍对应现存 checkpoint 或热库事件的撤销墓碑，并在快照中保留截断前已生效的撤销结果，防 Iroh 直拉绕过过滤；
  - `dream_digested_event_ids`：`<= cutoff_cloud_seq` 且已确认消化的 ID 随水位收口，只保留 `> cutoff_cloud_seq` 或未完全消化经历的 ID。
- **DEK 轮换**：本地 `LocalVault` 保留历史版本 DEK 解密旧冷归档；轮换 DEK 时同步用新 DEK 重加密热库 `committed_snapshots` 并清空 `fold_cache`。

### 4. 四道保守截断门槛、450 MB 水位与 D1 分批状态机
1. **自动水位（450 MB）与手动入口（必带警告）**：
   - 平时低于 **450 MB** 永不自动 `DELETE`（D1 体积通过查询响应 `meta.size_after` 获取，不使用 D1 不支持的 `PRAGMA page_count`）；达到 **450 MB** 时持有租约的主人节点按各角色占用从大到小折叠截断至 **300 MB 以下**。
   - 手动入口 `POST /api/v1/storage/compact-ledger` 支持 `dry_run: bool`、`confirm: true` 与可选高级项 `force_include_stale_active_days: Option<u32>`（默认关闭，显式勾选后允许将超过 N 天的陈年 `Active` 经历先冷归档再截断），桌面端必须弹窗警告。
2. **状态完结门槛**：默认仅截断连续已同步前缀中无未决 `open_conflicts`、所属经历已 `Completed`、非撤销 Stream 已完成 Dreaming 消化、且不关联活跃 `Job`/`WakeRule` 的历史。核心层不禁止老 `Completed` 经历将来再追加事件（新事件排在 `cutoff` 后正常 `fold`）。
3. **备份校验先行 + Owner 签名 Manifest**：先写 R2 + 本地冷归档并校验 SHA-256 与可解密性；云端截断接口必须校验 owner 签名的 `CompactionManifest`，禁止普通从设备删历史。
4. **D1 可恢复四步状态机（遵守 10 万行/天写入配额）**：
   - `Upload`（传 R2 快照与冷归档）→ `Commit Cutoff`（D1 校验前缀摘要与 owner 签名后原子写 `character_snapshots`）→ `Batched Delete`（每批 `LIMIT 5000`，受日写入配额预算限制分批删）→ 读取侧以 `cutoff_cloud_seq` 为准跳过残留行。
5. **全设备同步追平 & 物化目录搜索**：
   - 每次 `POST /api/v1/sync` 响应都带 `latest_cutoff_cloud_seq`：落后设备走 `snapshot_required` 拉 R2 快照重置起点（保留本地 `pending`）；已在线设备也同步应用新 cutoff 并清理本地 `<= cutoff` 的 `synced` 行。
   - 新增不 `JOIN events` 的独立物化表 `experience_directory_fts` 维护标题/摘要/标签搜索；热库删旧 Stream 时仅清 `experience_text` 对应行，标题与摘要依然可搜；`experience.open` 遇到已归档经历返回 `{ archived: true, archive_ref, events }`。

---

## Part B: Execution Plan (8 Commits in 3 Stages)

### Stage 1 (Phase 1): Synced-Prefix Fold Cache & `load_core_state` Consolidation

#### Task 1: Versioned `CoreState` Serialization & `fold_from`
- **Files:** `node/src/core/state.rs`, `node/src/core/mod.rs`, `node/src/core/tests.rs`
- Add `Serialize, Deserialize` to `CoreState` and nested structs; serialize `memories: BTreeMap<MemorySlot, MemoryDoc>` as sorted `Vec<(MemorySlot, MemoryDoc)>`.
- Add `CORE_STATE_SNAPSHOT_VERSION: u32 = 1`, `CoreStateSnapshot { schema_version, character_uuid, cutoff_cloud_seq, local_cutoff_seq, state }`, and `CoreState::fold_from(base: CoreState, events: &[EventEnvelope]) -> CoreState`.
- **Tests:** Round-trip & property test across all `EventPayload` variants proving `fold(prefix ++ suffix) == fold_from(roundtrip(fold(prefix)), suffix)` and rejecting `character_uuid` mismatch.

#### Task 2: SQLite Synced-Prefix `fold_cache` & Centralized Invalidation
- **Files:** `node/src/storage/schema.rs`, `node/src/storage/sqlite.rs`, `node/src/storage/handle.rs`, `node/tests/storage_sqlite.rs`
- Add derived local table `fold_cache (character_uuid TEXT PRIMARY KEY, schema_version INTEGER, cutoff_cloud_seq INTEGER, dek_version INTEGER, state_enc BLOB, updated_at INTEGER)`.
- Cache ONLY the contiguous **synced prefix** (`sync_state == 'synced' AND cloud_seq <= min(priority_cursor, stream_cursor)`). Pending events NEVER enter `fold_cache` and always replay from tail in `(sync_state != 'synced'), cloud_seq, local_seq` order.
- Implement `SqliteStore::load_core_state(character_uuid)`, `StoreHandle::load_core_state`, and `StoreHandle::load_state_and_events`.
- Centralize cache invalidation in one helper `invalidate_fold_cache(tx, character_uuid)` called on DEK rotation, snapshot reset, restore/import, or out-of-order sync insertions before `cutoff_cloud_seq` (normal tail sync does NOT invalidate).
- **Tests:** Normal tail sync cache hit, pending→synced ack, rejected event, out-of-order remote seq insertion, corrupt ciphertext fallback, schema version bump fallback.

#### Task 3: Consolidate All ~40 `CoreState::fold(load_events())` Callers
- **Files:** `node/src/runtime/engine.rs`, `node/src/runtime/dreaming.rs`, `node/src/runtime/compact.rs`, `node/src/runtime/tools/memory.rs`, `node/src/network/state.rs`, `node/src/network/routes_characters.rs`, `node/src/network/p2p/`
- Replace every read-only `CoreState::fold(cid, &store.load_events(cid))` with `store.load_core_state(cid)`; use `store.load_state_and_events(cid)` where raw events are genuinely needed (e.g. Dreaming scanning undigested stream events).
- Verify no production caller outside `storage/` calls `CoreState::fold` on raw `load_events()`.
- **Tests:** Full `cargo test --offline` regression + wall-time benchmark comparing cold vs cached `load_core_state` on 10,000 encrypted events.

---

### Stage 2 (Phase 2A): Read-Side Snapshots, Cold Archive, R2 Storage & Materialized Search (Zero Deletion)

#### Task 4: Owner-Signed `CompactionManifest`, `committed_snapshots` & Watermark Tombstones
- **Files:** `crates/animus-crypto/src/claims.rs`, `node/src/core/state.rs`, `node/src/storage/schema.rs`, `node/src/storage/sqlite.rs`
- Add owner-signed `CompactionManifest` in `animus-crypto` (`character_uuid`, `cutoff_cloud_seq`, `prefix_event_count`, `prefix_digest`, `snapshot_sha256`, `archive_sha256`, `issued_at`).
- Add `ExperienceSummary.stream_archived: bool` and `CoreState::compact_for_cutoff(...)` trimming safe historical `seen_event_ids` / `dream_digested_event_ids` while preserving active `stream_tip` IDs and surviving `revoked_event_ids` tombstones.
- Add persistent table `committed_snapshots` in SQLite; update `load_core_state` / `load_state_and_events` to start from `committed_snapshots` when present and skip residual hot rows with `cloud_seq <= cutoff_cloud_seq`.
- Update `reencrypt_pending_after_dek_rotation` to re-encrypt `committed_snapshots` under the new DEK and invalidate `fold_cache`.
- **Tests:** Snapshot reload equivalence, revoked tombstone preservation across cutoff, DEK rotation re-encryption.

#### Task 5: Materialized Directory Search Table & Archived-Stream Read Semantics
- **Files:** `node/src/storage/sqlite/search.rs`, `node/src/runtime/tools/memory.rs`, `cloud/src/ledger.ts`
- Add materialized `experience_directory_fts` synced from `CoreState.experiences` (no `JOIN events`) so deleting old `experience_created` / `experience_updated` rows from `events` never breaks title/summary/tag search.
- Update `read_experience_open` and Cloud `handlePullExperienceStream`: return explicit `{ archived: true, archive_ref, events }` for experiences with `stream_archived == true`.
- **Tests:** Delete `experience_created` row after snapshotting → `experience.search` still finds title/summary/tags; `experience.open` returns `archived: true`.

#### Task 6: Cold Archive Packing, R2 Snapshot Upload & Portable Backup Integration
- **Files:** `node/src/storage/archive.rs`, `cloud/migrations/0004_snapshots_and_compaction.sql`, `cloud/src/ledger.ts`, `cloud/src/vault.ts`, `cloud/src/index.ts`, `node/src/storage/sync.rs`
- Implement cold archive writer & verifier in `archive.rs` (`<data_dir>/archives/<char_uuid>/compact-<cutoff>.tar.zst.enc` + R2 upload via `vault.ts`, SHA-256 + decrypt verification) and include `<data_dir>/archives/` in portable backup/restore.
- Add D1 migration `0004_snapshots_and_compaction.sql` (`character_snapshots` storing metadata + R2 keys + owner signature only).
- Add `GET /api/v1/ledger/snapshot`, `POST /api/v1/ledger/compact` (verifying owner signature + D1 prefix count/digest + monotonic cutoff, writing metadata only — deletion deferred to Task 7), and include `latest_cutoff_cloud_seq` + `snapshot_required` in `POST /api/v1/sync`.
- Implement client-side `snapshot_required` and online-device cutoff adoption in `sync.rs` (verify owner signature, fetch R2 snapshot, preserve local `pending`, reject cutoff rollback, advance cursors with `max(old, cutoff)`).
- **Tests:** Offline-device catchup preserving local pending, online-device cutoff adoption, forged manifest rejection, cutoff rollback rejection, portable backup & restore with cold archives.

---

### Stage 3 (Phase 2B): Batched Deletion State Machine, 450 MB Guard & Manual Warning UI

#### Task 7: D1 Batched Deletion State Machine & Local SQLite Truncation
- **Files:** `cloud/src/ledger.ts`, `node/src/storage/sqlite.rs`, `node/src/storage/sqlite/search.rs`, `node/src/storage/sync.rs`
- Enable Stage 3 of D1 compaction: after `character_snapshots` commits, delete `WHERE character_uuid = ? AND cloud_seq <= ? LIMIT 5000` in bounded batches respecting daily write-row budget.
- Implement atomic local SQLite truncation (`apply_compaction_snapshot`): write `committed_snapshots`, delete covered `synced` rows from `events`, delete covered stream rows from `experience_text` (preserving `experience_directory_fts`), clear `fold_cache`, and run `PRAGMA incremental_vacuum`.
- Support standalone (no-cloud) local truncation using `local_cutoff_seq` after verifying local `<data_dir>/archives/` cold copy.
- **Tests:** Mid-delete interruption recovery, backup verification failure aborts with 0 rows deleted, Active/undigested/conflict/pending events never deleted, standalone local truncation & disk size reduction.

#### Task 8: 450 MB Watermark Guard, Manual Warning API/UI & `AGENTS.md` Update
- **Files:** `node/src/network/state.rs`, `node/src/network/routes_sync.rs`, `desktop/src/components/BackupModal.tsx`, `desktop/src/components/NodeHealth.tsx`, `client/src/client.ts`, `AGENTS.md`
- Track D1 size via `meta.size_after` and local `ledger.db` size via filesystem metadata.
- In the 24h maintenance watchdog (zero high-frequency polling), trigger automatic compaction ONLY at **450 MB**, compacting largest characters first down below 300 MB under exclusive lease.
- Expose `POST /api/v1/storage/compact-ledger` with `{ dry_run, confirm, force_include_stale_active_days? }`; wire desktop UI in `BackupModal.tsx` with dry-run preview, irreversible hot-removal warning dialog, optional stale-Active checkbox, and single-node local-only archive warning.
- Update `AGENTS.md` §5.1 / §5.4 to document the hot-ledger snapshot + cold-archive lifecycle.
- **Tests:** Full `cargo test --offline`, `pnpm --dir desktop typecheck`, Cloud Worker tests, and full E2E acceptance test (seed → dry-run → archive + compact → verify D1 & local row drop + FTS directory hits + `archived: true` on `open` + offline peer catchup).
