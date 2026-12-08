# Animus 认知模型重构：后量子密码学身份、加密账本、隐私分层记忆与领地信任模型

## 1. 背景、核心哲学与目标

> Animus 没有“本地”的概念，我们要建立的是游离于设备之上的幽灵——绝对不可能出现通过设备辨识 Character 身份的情况，只可能出现哪些设备属于 Character 的领地的情况。

旧版 Animus 建立在“单人 + 明文存储 + 单一用户记忆”的假设之上。当系统演进为**去中心化（安那其）多用户多设备协作社区**——多台各自保有私有信息的设备通过 Iroh P2P 互联、多名用户在集群上协作与互动、且需要抵御未来量子计算对椭圆曲线的破解与云端/硬盘静态窃密——必须从底层重构认知模型与密码学底座。

### 核心架构边界（与 `README.md` 设备权限模型一致）
1. **三元平权本体**：
   - **User（人）**：全局唯一身份是一对混合后量子签名密钥的公钥指纹 `user_id`。没有“本地用户”与“远端用户”之分，人与人通过当面扫码或可信外带渠道交换并核对公钥建立信任，无中心账号服务器。
   - **Character（幽灵）**：游离于一切设备之上的独立主体，拥有不可变的永久标识 `character_uuid`（不将根公钥焊死在主键中，支持未来安全轮换根密钥），归属由当前主人签名的策略确立。
   - **Device（领地）**：物理计算节点，持有独立的 Iroh 传输身份与混合后量子设备密钥。设备绝不决定 User 或 Character 的身份，只是幽灵获准落脚、读取/同步状态、或远程执行工具的领地。没有“本地设备免检特权”。
2. **不存在“在朋友 VPS 内存里托管角色”**：
   - 借用他人设备干活（如工作电脑、算力节点或朋友提供的模型/工具节点）全部通过既有 **RPC + 设备权限隔离** 完成（参见 `README.md`）：对方设备仅按需开放 `capabilities` / `rpc_tool` / `rpc_shell`，不配置云端同步、不持有角色解密密钥 `CharacterDek`、本地不存任何聊天记录与记忆。
   - 只有主人自己完全信任、拥有角色 `CharacterDek` 的自有设备（如自己的 Mac、PC、VPS）才是幽灵的状态驻留与运行领地。
   - 所谓“外人借角色之口调用设备工具”的风险，归属**设备权限层**治理（设备机主与角色主人各自通过设备/领地权限开关决定某台设备允许哪些角色执行哪些工具），不在用户身份层叠设复杂的场合权限套娃。
3. **私聊（`Chat`）与群聊（协作 `Experience`）明确分离**：
   - 开放 `Chat` 权限代表信任对方可以与角色 1:1 私聊；群聊是一种独立的多人协作 `Experience` 场域。暴露某个群聊协作经历与开放角色 1:1 私聊是两个独立权限问题。
4. **信任边界哲学**：
   - Animus 的核心理念是“我信任你，于是把信息开放给你；除了受信任主体主动泄密外，其他人做不到从模型后端以外的渠道（本地数据库、云端账本、网络流量、越权接口）窃取数据”。
   - 系统通过物理上下文隔离保证 `PrivateMemory` 绝不进入群聊、Compact 绝不读取系统前缀；同时保留角色从私聊中自主沉淀 `Soul` 与非隐私 `Relationship` 的生命力（该分流依赖模型自身判断，属于受信任幽灵的行为边界，不以切碎角色认知来换取银行式零信任）。

### 目标
- **全链路抗量子混合密码学**：明确区分凭证防伪（`Ed25519 + ML-DSA-65`）、在线身份认证（握手挑战签名）与实时流量保密（临时 `X-Wing` 协商会话密钥 + `XChaCha20-Poly1305`），并采用标准化 `X-Wing` 封装角色对称密钥。
- **端到端加密数据库与云端账本**：本地 SQLite（SQLCipher 整库加密 + 载荷 AEAD）、Cloudflare D1（全字段 AAD 绑定密文 + 无需解密即可验签的策略信封 + 按角色/用户鉴权）与 Android 缓存全面加密。
- **按隐私属性正交拆分的记忆层**：彻底区分非隐私与强隐私记忆——`Soul`（纯粹自我，不含任何个人隐私）、`Relationship(user_id)`（非隐私社交印象，严禁写入隐私）、`PrivateMemory(user_id)`（强隐私长期/近期记忆，物理上仅限 1:1 独处私聊加载），从根源杜绝“Alice 私聊泄给 Bob”的漏洞。
- **防泄密 Compact 与零污染 Dreaming**：Compact 严格仅以单段经历的消息流为输入（绝不喂入系统前缀）；Dreaming 按经历形态（1:1 私聊 vs 多人群聊）与 `speaker_user_id` 精确分流，群聊绝不触碰任何人的 `PrivateMemory`。
- **全端（含 Android）同步重构**：抽取共享纯 Rust crate，将 `node`、`cloud`、`desktop` 与 `android`（`rust-bridge` + Kotlin/Compose App + 硬件密钥加密缓存）一次性升级至 `animus/rpc/2`。

### Non-goals
- 不引入中心认证服务、全局 CA、OAuth/JWT 或复杂分层 RBAC。
- 不实现“三方权限交集”或在用户身份层叠加设备工具使用场合限制（设备操作隔离统一由双边设备权限完成）。
- 不私自魔改 Iroh 底层 QUIC TLS 实现（保持 Iroh 负责 NAT 穿透与传输，在 `animus/rpc/2` 应用层独立实现后量子认证与会话加密）。

### Anti-goals
- 绝不通过宿主设备辨识或推断 Character 身份，绝不在鉴权路径写 `if is_local_device` 特例。
- 绝不将个人隐私事实写入 `Soul` 或非隐私 `Relationship` 槽位。
- 绝不将任何人的 `PrivateMemory` 加载进多人/群聊上下文（主人显式勾选外带自己私密记忆的例外除外，且只读不写）。
- 绝不把系统前缀喂给 Compact 模型，绝不依赖 prompt 叮嘱防泄密。
- 绝不向 Cloudflare D1 或本地持久化存储写入明文对话与记忆。

---

## 2. 方案对比与选型

- **方案一（放弃）：保留旧三层 `MemoryLayer`、明文数据库与单人本地模型，仅外挂用户鉴权与社交记忆补丁**
  - 放弃原因：属于过渡工程，违背“Animus 没有本地概念”，无法防量子椭圆曲线破解与云端/硬盘泄密，且按人单槽位混存会在群聊中直接将 Alice 的私聊记忆泄露给 Bob。
- **方案二（采用）：彻底重构为“混合后量子身份与会话加密 + 端到端加密账本 + 隐私正交三层记忆（Soul / 非隐私 Relationship / 1:1 强隐私 PrivateMemory）+ 双边设备权限 + Android 全量重构”**
  - 优点：认知模型、隐私边界与密码学承诺完全自洽；共享 `crates/animus-crypto` 与 `crates/animus-protocol` 让桌面/VPS 节点与 Android 端共用一套经过验证的密码学与协议实现。
  - 代价：穿透 `core`、`storage`、`cloud`、`network/p2p`、`runtime`、`desktop` 与 `android` 的完整重构。

---

## 3. 核心设计

### 3.1 混合后量子密码学底座与身份委派

抽取共享纯 Rust crate `crates/animus-crypto`（支持 macOS / Linux / Windows / Android NDK `arm64-v8a`），明确区分三项独立安全性质：

1. **密码学原语与标准化构造**
   - **混合数字签名（凭证防伪 + 在线认证）**：`Ed25519` + `ML-DSA-65`（FIPS 204），双签名同时通过才算合法。
   - **标准化混合 KEM（密钥封装 + 会话密钥交换）**：采用公开分析并具备标准测试向量的 **`X-Wing`**（`X25519 + ML-KEM-768` 规范组合，含确定性 SHA3-256 combiner 与域分离标签），拒绝自造 ad-hoc HKDF 拼接。
   - **对称认证加密（AEAD）**：`XChaCha20-Poly1305`（256-bit 密钥、192-bit 随机 nonce，抗量子 128-bit 等效强度）。
   - **本地口令 KDF**：`Argon2id`。

2. **用户根身份、首次信任与根密钥轮换**
   - 每位用户生成混合签名密钥对 `user.key`，其公钥指纹为 `user_id = "u1:" + hex(BLAKE3(canonical(ed25519_pk || mldsa65_pk)))`，其中 `BLAKE3` 输出完整 32 字节（64 个十六进制字符）。
   - **首次信任（TOFU / 核验）**：名片中的 `BLAKE3(pk) == user_id` 仅证明名片自洽；首次确认“此公钥确属 Alice”必须通过当面扫码或既有可信渠道核对指纹后写入 `users.json`（标记 `verified_at`）。
   - **根密钥轮换**：角色主键使用不可变 `character_uuid`，而非直接拼接 `user_id`。主人轮换根密钥时，使用旧根私钥签署 `OwnerKeyRotated { old_user_id, new_user_id, new_public_key, effective_at }` 写入 `Priority` 通道并更新策略，无缝延续所有角色归属。

3. **设备混合密钥与 `DeviceDelegation`**
   - 每台设备持有三套本地密钥：Iroh `device.key`（用于传输连接 `EndpointId`）、设备混合签名密钥 `device_sig.key`（`Ed25519 + ML-DSA-65`，用于在线后量子握手认证）、设备静态 `X-Wing` 密钥 `device_kem.key`（用于接收角色 DEK 封装包，支持定期轮换以限制静态私钥泄露的追溯窗口）。
   - 用户根私钥签发 `DeviceDelegation` 绑定设备身份与权限等级：
     ```rust
     pub enum DeviceTrustTier {
         /// 仅限日常聊天与同步（如不存 user.key 的手机轻量端），无权签发高危策略变更
         StandardDevice,
         /// 持有或受托代表主人签发完整领地动作的完整设备
         FullTerritory,
     }

     pub struct DeviceDelegation {
         pub version: u8,                     // 2
         pub user_id: String,
         pub device_id: String,               // Iroh EndpointId
         pub device_sig_pk: HybridVerifyKey,  // 设备在线后量子认证公钥
         pub device_kem_pk: XWingPublicKey,   // 设备 X-Wing 封装公钥
         pub tier: DeviceTrustTier,
         pub issued_at: i64,
         pub expires_at: Option<i64>,
         pub signature: HybridSignature,      // 域分离前缀 "animus-device-delegation-v2:"
     }
     ```
   - 明确高危操作边界：**修改角色成员权限、修改 `participants`、轮换 DEK、更新 `CharacterPolicy` 等高危策略变更，必须携带由主人根私钥 `user.key` 直接签署的策略事件**，绝不只凭 `caller.user_id == owner_user_id` 就放行仅持 `StandardDevice` 委派的手机端越权改策略。

4. **`animus/rpc/2` 在线后量子认证与双向会话加密（3-message / 1.5-RTT 握手）**
   - ALPN 硬切至 `animus/rpc/2`（`node` 与 `android/rust-bridge` 同步升级，无旧双轨防降级）。
   - 每条新建 QUIC 连接首轮执行确定的 **3-message 双向后量子认证密钥交换与密钥确认**：
     1. **ClientHello（C → S）**：发送客户端 `DeviceDelegation`、临时生成的 `X-Wing` 握手公钥 `epk_c` 与 32 字节随机数 `nonce_c`。
     2. **ServerHello（S → C）**：服务端校验客户端 `DeviceDelegation`（绑定 `conn.remote_id()`、用户受信任、未吊销且混合签名有效），随后执行 `X-Wing.Encaps(epk_c) -> (ct_s, ss_1)`，生成自身临时 `X-Wing` 公钥 `epk_s` 与 `nonce_s`，用 `device_sig.key` 签署绑定 `(ClientHello, S.delegation, ct_s, epk_s, nonce_s)` 的 `transcript_1` 并连同上述字段发回。
     3. **ClientFinish（C → S）**：客户端验签服务端 `DeviceDelegation` 与 `transcript_1`，解封装 `ct_s` 得 `ss_1`，再执行 `X-Wing.Encaps(epk_s) -> (ct_c, ss_2)`；将 `(ss_1 || ss_2)` 经 `HKDF-SHA-256`（绑定完整握手上下文）派生双向 `XChaCha20-Poly1305` 会话密钥与密钥确认标签 `mac_c`，用自身 `device_sig.key` 签署绑定 `ct_c` 与完整 `transcript_2` 的签名，发回 `(ct_c, sig_c, mac_c)`。服务端验签并校验 `mac_c` 通过后，连接正式进入加密 RPC 阶段（具备后量子双向认证、实时流量保密与前向保密）。

---

### 3.2 端到端加密账本、可独立验签授权声明与云端鉴权

1. **角色对称加密密钥（`CharacterDek`）的 `X-Wing` 包装与分发**
   - 每个角色由主人生成 256-bit `CharacterDek`（带单调递增 `dek_version: u32`），仅分发给主人授权驻留状态的自有领地设备（**绝不发给只提供 RPC 工具的工作设备或朋友设备**）。
   - **确定性包装格式（`WrappedDek`）**：对目标设备的 `device_kem_pk` 执行 `X-Wing.Encaps(device_kem_pk) -> (xwing_ct, ss)`，派生 `wrap_key = HKDF-SHA-256(ss, info = "animus-dek-wrap-v2")`，用 `XChaCha20-Poly1305` 加密 `CharacterDek`（AAD 强绑定 `character_uuid || target_device_id || dek_version`），产出的 `(xwing_ct, nonce, encrypted_dek_tag)` 仅目标设备可解开。
   - **精确的撤销与离线边界**：
     - 撤销设备或移出成员无法物理抹除对方已缓存的旧明文，也无法追回已解开的旧 `dek_version`；
     - 系统以主人签名的新 `policy_revision` 与轮换后的新 `dek_version` 为精确生效边界：新事件全部以新 `dek_version` 加密，已切到新版本的领地对新内容保密，并在收到新版本后对已打开的实时流立即重鉴权并断开失权连接；
     - **离线重加密规则**：离线自有设备重连后，若本地存在以旧 `dek_version` 加密的**普通业务/对话 pending 事件**，先拉取最新策略与新 `CharacterDek`，确认自身仍在合法领地列表中后用新 `CharacterDek` 重新加密上传；若自身已被吊销，云端拒绝上传并保留本地待人工处理。**策略/授权变更事件绝不由其他设备代为重加密**（见下文独立明文授权声明），若离线撞上策略版本冲突，由主人基于最新 `policy_revision` 重新签发。

2. **规范化事件头、全字段 AAD 与可独立验签的明文授权声明（`CharacterAuthClaim`）**
   - 定义确定性规范编码的 `EventHeader`（所有由发送方决定且影响路由、归属或乐观锁的字段全部进入明文头，**并 100% 绑定为 `XChaCha20-Poly1305` 的 AAD**）：
     - `event_id`、`character_uuid`、`channel`、`event_type`、`experience_id`、`slot_key`、`base_revision`、`resolves_conflict_id`、`occurred_at`、`source_device_id`、`dek_version`。
   - 密文体 `payload_enc = AEAD_Encrypt(CharacterDek[dek_version], nonce, plaintext_payload_json, AAD = canonical_bytes(EventHeader))`。`cloud_seq` 由云端事后分配，不进 AAD。
   - **独立的明文授权声明（`CharacterAuthClaim`）**：为解决 Cloudflare Worker 与朋友工具节点在不持有 `CharacterDek` 的前提下仍需验证角色权限的问题，将角色授权元数据抽为一份由主人根私钥直接混合签名的明文声明（不含任何聊天内容、记忆或 DEK）：
     ```rust
     pub struct CharacterAuthClaim {
         pub version: u8,                     // 2
         pub character_uuid: Uuid,
         pub owner_user_id: String,
         pub policy_revision: u64,
         pub active_dek_version: u32,
         /// 获准为该角色同步账本、拉流、抢租约的自有领地设备集合
         pub sync_device_ids: BTreeSet<String>,
         /// 主人授予该角色对各目标设备允许调用的工具能力上限
         pub territory_grants: BTreeMap<String, BTreeSet<PeerScope>>,
         pub issued_at: i64,
         pub expires_at: Option<i64>,
         pub owner_signature: HybridSignature, // 域分离前缀 "animus-character-auth-claim-v2:"
     }
     ```
   - `CharacterPolicyUpdated` 提交时附带最新明文 `CharacterAuthClaim`（及主人对完整策略事件头 + 密文摘要的签名）：
     - **Cloudflare Worker** 无需解密即可验签 `CharacterAuthClaim`，原子推进 `character_policy_revisions` 并落表更新 `sync_device_ids` 与 `active_dek_version`；
     - **朋友的工具节点** 在收到 `InvokeTool` 时，结合握手验出的对端设备身份与对端出示的 `CharacterAuthClaim`（核验主人混合签名、未过期、`sender_device_id ∈ sync_device_ids`、且 `territory_grants[this_device_id]` 包含目标 `scope`），再与本机地主策略求交集，全程不接触 `CharacterDek`、不同步账本。

3. **Cloudflare Worker 鉴权重构与本地 SQLCipher 整库加密**
   - 废除全库共享的单一明文 `SYNC_TOKEN`：Cloudflare Worker 的同步、拉流与抢租约接口改为基于设备混合签名认证头（签名覆盖请求方法、路径、短时间戳窗口、角色 `character_uuid` 与请求体哈希），按 `character_uuid` 核对调用方设备是否在最新 `CharacterAuthClaim.sync_device_ids` 中。事件写入依靠 `event_id` 天然幂等，租约接口显式幂等（同一设备在有效期内续租同一 `lease_key`），避免时间窗口内重放引发副作用。
   - 桌面/VPS 节点本地 SQLite 在事件载荷 AEAD 加密基础上启用 SQLCipher（AES-256-CBC + HMAC-SHA512），主包装密钥 KEK 优先存 OS Keychain（无头 VPS 支持 Argon2id 主口令或受限权限密钥文件）。

---

### 3.3 按隐私属性正交拆分的记忆模型（`MemorySlot`）

将“这条记忆**关于谁**”与“这条记忆**能不能在人前说**”彻底正交拆分，废除旧版单一 `UserLongTerm`/`UserRecent`，重构为三类边界极其清晰的 `MemorySlot`：

```rust
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemorySlot {
    /// 1. 纯粹自我：角色自身的性格、立场、品味与世界观。严禁写入任何具体人的隐私事实。
    Soul,
    /// 2. 非隐私社交印象：对某位用户的公开认知、称呼、相处风格、擅长领域。严禁写入任何私密事件或私房话。
    Relationship { user_id: String },
    /// 3. 强隐私长期记忆：仅属于角色与该用户在 1:1 私聊中沉淀的私密认知、秘密与个人背景。
    PrivateLongTerm { user_id: String },
    /// 4. 强隐私近期记忆：仅属于角色与该用户在 1:1 私聊中沉淀的私密近况与情绪状态。
    PrivateRecent { user_id: String },
}
```

- **单一事件与乐观锁**：全部记忆更新统一走 `MemoryUpdated { slot: MemorySlot, ... }` 与 `ConflictRecorded { slot: MemorySlot, ... }`（`SyncChannel::Priority`），在 D1 中以 `(character_uuid, slot_key)` 统一做原子条件写乐观锁（`slot_key` 规范编码为 `"soul"`、`"rel:<user_id>"`、`"priv_lt:<user_id>"`、`"priv_rc:<user_id>"`），复用独立 Fix 合并 Agent。
- **角色自主写入工具**：
  - `memory.update_soul({ content })`：只写自我；
  - `memory.update_relationship({ user_id, content })`：只写非隐私社交印象；
  - `memory.update_private({ user_id, layer, content })`（`long_term | recent`）：写 1:1 强隐私记忆，**工具层硬约束：仅允许在对应 `user_id` 的 1:1 私聊上下文中写入该 `user_id` 自己的私密槽位**（多人/群聊中硬禁止写入任何人的私密槽位）。

---

### 3.4 经历模型、上下文硬隔离、Compact 与分层 Dreaming

1. **私聊与群聊明确区分（`Experience`）**
   - 每段 `Experience` 统一携带 `participants: BTreeSet<String>` 与明确的经历形态 `kind: ExperienceKind`：
     - `ExperienceKind::Direct { peer_user_id: String }`：1:1 私聊经历（`participants = { peer_user_id }`，当 `peer_user_id == owner_user_id` 时即主人独处私聊）；
     - `ExperienceKind::Group`：多人协作/群聊经历（`participants` 包含被拉入该群聊的成员集合）。
   - **角色访问权限矩阵（`CharacterPolicy`）**：
     - `direct_chat_users: BTreeSet<String>`：获准与该角色 1:1 私聊的用户（开放私聊即明确信任）；
     - `group_members: BTreeMap<String, GroupAccessRole>`（`Chat` / `Observe`）：获准在主人指定的群聊协作经历中发言或只读旁观的用户（暴露群聊与暴露 1:1 私聊彻底解耦）；
     - 陌生人（既非主人也不在上述名单）在 `list_characters` 中完全过滤不可见，任何 RPC 返回 `forbidden`。
   - **安全不变量**：禁止 `Direct` 经历事后转为 `Group`；禁止角色通过 LLM 工具修改 `participants`；仅主人持根密钥签名可增删 `Group` 经历的 `participants`，变更后立即失效重建该经历的 `LocalContext`。
   - **不可伪造说话人**：`InputRecorded` 携带验签后的 `speaker_user_id: Option<String>`（新客户端输入必填；渲染进上下文明确标注 `[Owner]` / `[Peer]`；旧数据迁移缺失时诚实保留为 `None` 表示“历史身份未知”，绝不强行伪造为主人）。

2. **物理防泄密的上下文视野（彻底根治“Alice 私聊泄给 Bob”）**
   - 按 `(character_uuid, experience_id)` 维护 append-only `LocalContext`：
     - **当 `kind == ExperienceKind::Direct { peer_user_id }`（1:1 私聊）**：
       - Prefix：`base_instructions` → `# Soul` → `# Relationship(peer_user_id)` → `# PrivateLongTerm(peer_user_id)` → `# PrivateRecent(peer_user_id)`；
       - 若 `peer_user_id == owner_user_id`（主人独处），额外附带角色社交圈中其他人的非隐私 `Relationship` 摘要，经历目录覆盖全部经历；
       - 若 `peer_user_id != owner_user_id`（与朋友 1:1 私聊），仅当主人显式勾选 `share_owner_private_memory_externally == true` 时附带主人私密记忆（只读），目录仅列出该朋友可见的经历，物理上绝不加载主人或其他人的 `PrivateMemory`。
     - **当 `kind == ExperienceKind::Group`（多人/群聊）**：
       - Prefix：`base_instructions` → `# Soul` → 仅加载当前 `participants` 中所有人的**非隐私 `Relationship`**（以及仅当主人勾选外带开关时的只读主人记忆）；
       - **物理铁律**：群聊上下文**绝对不加载任何参与者的 `PrivateLongTerm` / `PrivateRecent`**！Alice 私聊时说的秘密只存在 `Private*(Alice)` 中，进入 Alice + Bob 群聊时压根不在模型上下文中，从物理上彻底杜绝说漏嘴；
       - 目录与 `experience.list` / `experience.open` / `experience.expand_compact` 工具严格只暴露对当前 `participants` 中**全体在场者共同可见**的经历。

3. **自动 Compact（沿用纯经历流输入，物理防泄密）**
   - 保留基于 Responses API 真实 `usage.input_tokens`（回退 `LocalContext::estimate_tokens()`）与 `auto_compact_threshold_tokens`（默认 `100_000`，`0` 禁用）的自动触发机制。
   - **沿用并固化 `compact.rs` 现有安全边界**：Compact 严格仅以当前 `experience_id` 自身的未覆盖 stream 消息（带 `speaker_user_id` 标注）与上一个 checkpoint 为输入，**绝不把 System Prefix（`Soul`、`Relationship`、`PrivateMemory`）喂给 Compact 模型**，从物理上保证私密记忆永远不会泄漏进任何协作经历的 `CompactCheckpoint`。

4. **逐 Experience 分层 Dreaming（按私聊/群聊与说话人精确分流）**
   - 保留一天一次（24h 冷却，后台每 15 分钟检查；手动触发跳过冷却）与云端排他租约（`dream:<character_uuid>`）机制；按 `last_active_at` 升序逐段处理有未消化事件的 `Experience` 完整当前上下文（最新 checkpoint + 后续 stream），每段立刻加密落盘抗中断。
   - **精确分流规则**：
     - **对 `ExperienceKind::Direct { peer_user_id }`（1:1 私聊）**：
       1. 独立判断是否更新 `PrivateRecent { user_id: peer_user_id }`（仅提炼私密近况与私聊互动）；
       2. 独立判断是否更新 `PrivateLongTerm { user_id: peer_user_id }`（仅提炼值得沉淀的长期私密认知）；
       3. 独立判断是否更新非隐私 `Relationship { user_id: peer_user_id }`（严格约束仅提炼可公开的称呼、风格、擅长领域，严禁写入私密事件）；
       4. 独立判断是否更新 `Soul`（严格约束仅写角色自我变化，不含个人隐私）。
     - **对 `ExperienceKind::Group`（多人/群聊）**：
       1. 提取本段未消化发言的去重 `active_speakers` 集合；
       2. 对每个 `uid ∈ active_speakers`，**仅**独立判断是否更新非隐私 `Relationship { user_id: uid }`（**绝不触碰任何人的 `PrivateRecent` / `PrivateLongTerm`**）；
       3. 独立判断是否更新 `Soul`。
     - **干净的进度推进**：若本段经历所有被检槽位均返回 `should_update: false`，写入轻量 `EventPayload::DreamCheckpointRecorded { experience_id, digested_event_ids }`（`SyncChannel::Priority`），仅推进 `digested_event_ids` 与 `last_dreamed_at`，不无意义递增任何记忆版本号。

---

### 3.5 双边设备权限（沿用并扩展 `README.md` 模型）

- 严格遵守 `README.md` 的单向设备权限与零多跳转发原则，并将入站授权从纯 `device_id` 细化为按 `(user_id / device_id, character_uuid)` 控制：
  - **设备机主侧（`territory_policy.json`）**：分离设备寻址记录与入站授权规则，机主可精确配置“我这台机器最多允许哪位用户的哪些角色（`AnyOfOwner(user_id)` 或精确 `character_uuid`）调用哪些 `PeerScope`”。工作设备/朋友设备按 `README.md` 实践仅开放 `capabilities` + `rpc_tool`（及按需 `rpc_shell`），不拿 `CharacterDek`、不同步任何记录。
  - **角色主人侧（`CharacterPolicy.territory_grants`）**：主人配置该角色被允许使用哪些设备的哪些能力上限。
  - **统一交集（零本地特例）**：任何工具调用无论目标设备是本机还是远端，统一校验 `角色主人授予该设备的权限` ∩ `目标设备机主授予该角色的权限`；单人开箱体验通过初始化与迁移自动写入显式规则保证，鉴权代码里绝不出现 `if is_local_device` 分支。

---

### 3.6 存储迁移与避免多机裂脑

1. **Cloudflare D1（`cloud/migrations/0002_pqc_encrypted_ghost_ledger.sql`）**
   - 事件表主键维度改用不可变 `character_uuid`，明文 `payload_json` 替换为密文 `payload_enc` + 规范明文头字段（`event_type`、`experience_id`、`slot_key`、`base_revision`、`resolves_conflict_id`、`dek_version`）；
   - `memory_revisions` 升级为 `(character_uuid, slot_key, current_revision)`；
   - 新增 `character_policy_revisions (character_uuid PRIMARY KEY, current_revision INTEGER NOT NULL)` 与 `character_owners (character_uuid PRIMARY KEY, owner_user_id TEXT NOT NULL, owner_public_key_json TEXT NOT NULL)` 供 Worker 无需解密直接验签与鉴权。
2. **无裂脑的一次性旧数据迁移**
   - 针对已有 Mac + VPS 多机部署，禁止每台设备各自独立生成新身份与新 `CharacterDek`：
     - 由一台**主迁移设备**执行显式迁移命令（或引导流程）：生成唯一混合 `user.key`、为既有角色分配固定 `character_uuid` 与 `CharacterDek`、将旧 `UserLongTerm`/`UserRecent` 无损迁移为 `PrivateLongTerm`/`PrivateRecent { user_id: owner_user_id }`、旧缺失说话人的消息诚实保留 `speaker_user_id: None`（历史身份未知），并导出加密迁移包（含 `user.key`、`character_uuid` 映射与 `CharacterDek`）；
     - 其余自有设备（如 VPS）导入同一份迁移包并签发各自 `DeviceDelegation`，确保所有自有领地共享同一根身份与同一套密钥，绝不裂脑。

---

### 3.7 Android 端全量同步重构

Android 端（`android/rust-bridge` + Kotlin/Compose App）同步彻底重构：
1. **`android/rust-bridge/src/lib.rs`**：直接依赖共享 `crates/animus-crypto` 与 `crates/animus-protocol`，生成手机本地 `device.key`、`device_sig.key`、`device_kem.key`；硬切 `animus/rpc/2`（完整支持 1-RTT 混合后量子握手与会话加密）；默认推荐导入电脑离线签发的 `StandardDevice` 级别 `DeviceDelegation`（丢手机不泄主私钥，亦支持按需导入完整 `user.key`）。
2. **本地加密缓存（`ChatCache.kt`）**：彻底替换明文缓存为 Android Keystore 硬件主密钥保护的加密存储（SQLCipher for Android / AEAD），缓存主键升级为 `(character_uuid, experience_id)`。
3. **模型、后台投递与 UI（`AnimusModels.kt`、`AnimusViewModel.kt`、`ChatDeliveryWorker.kt`、`MainActivity.kt`）**：
   - 全面改用 `character_uuid`、`ExperienceKind`（`Direct` / `Group`）、`participants`、`speaker_user_id`（含“历史身份未知”展示）与隐私正交的 `MemorySlot`；
   - `ChatDeliveryWorker.kt` 断线补发携带 `character_uuid`、`experience_id` 与后量子握手认证；
   - UI 新增身份与公钥指纹核验/扫码页；区分“我的角色 / 私聊好友角色 / 群聊协作角色”；`Observe` 态自动隐藏输入框；仅当手机持有主私钥（或发起待主设备签名的请求）时开放高危策略管理，明确展示 `Soul` / 非隐私 `Relationship` / 仅限 1:1 的 `PrivateMemory` 视图。

---

## 4. 留给实现阶段的细节

- 桌面端（Electron）与 Android 端的具体视觉布局、二维码名片格式与三语 i18n 文案。
- Rust 依赖选型与 Android NDK 交叉编译验证（`ml-dsa`、`ml-kem`/`x-wing`、`ed25519-dalek`、`chacha20poly1305`、`blake3`、`argon2`、`rusqlite` bundled-sqlcipher）。
- `memory.update_relationship` / `memory.update_private` 的 JSON schema 细节与 `Dreaming` 针对 `Direct` / `Group` 的严格防隐私泄露提示词模板。
- 本地 HTTP 管理接口路径命名、错误码细分文案，以及覆盖 PQ-AKE 握手、全字段 AAD 防篡改、Worker 无需解密验签、Alice 私聊不泄入 Bob 群聊、Compact 不碰系统前缀与无裂脑迁移的端到端集成测试组织。
- 同步更新 `AGENTS.md` 第 4、5、6 节中关于加密账本、隐私分层记忆与运行循环的配套表述。
