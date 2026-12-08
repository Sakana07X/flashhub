# 微信 4.x 采集方案（Q4 · 组合方案 v1）

- 状态：C0 DB 链路已验证；第一期（`W-0 ~ W-3`）与二期 C3 图片容器解密 / 按需内存抓 Key、C5 富媒体 XML 深度解析均已实现（`crates/collector-wx`）
- 目标版本：Windows 微信 4.2.x（验证基线 4.2.1.11）
- 范围：用户本机只读采集 → 解密 → 增量解码 → 走既有 `POST /api/ingest` 入 FlashHub
- 非目标：不注入、不修改微信、不打包任何腾讯二进制、不做消息发送

---

## 0. 背景与路线演进

### 为什么只能在 Windows 上做

| 事实 | 后果 |
|---|---|
| 微信个人号没有与桌面数据库体系一致的 Linux 原生采集环境 | 服务器端无法直接采集微信群消息 |
| 微信 4.x 本地库使用 WCDB / SQLCipher 4 + zstd 自定义加密，密钥派生绑定进程内存 | 纯离线拷贝库文件无法解密，必须在客户端运行时从进程内存只读提取 |
| 企业微信全量群消息需开「会话内容存档」 | 需企业认证、按人头付费、IP 白名单与官方 SDK，不适合个人部署 |
| 群机器人只能发不能收；自建应用只收 @ 消息 | 无法拿到完整群消息流 |

结论：**采集器跑在用户自己的 Windows 机器上**，与服务端零耦合，只通过 `POST /api/ingest`（见 `docs/api.md`）上报归一化后的 `ChatEvent`。

### 路线对比与取舍

| 路线 | 原理 | 优点 | 代价与取舍 |
|---|---|---|---|
| **A. 本地只读解密（4.x 主线）** | 只读进程内存取密钥 + 增量解 `-wal` 与 SQLite 明文副本 | 无注入、不改客户端、可补全历史、延迟 100–200 ms | 需随大版本适配特征与 schema |
| **B. UI 自动化（UIA 兜底）** | Windows UIAutomation 读当前可见窗口 | 不依赖内存布局 | 秒级延迟、仅限当前活动窗口 |
| **C. 内存 hook（已放弃）** | 注入闭源 DLL 挂钩内部函数 | 实时、可主动发送 | 强绑旧版 3.9.x、闭源风险与封号风险高 |

架构上保留统一采集接口 `WxSource`（配合 `WxMockSource` 用于 CI 回放），默认关闭自动采集，由用户显式开启。

---

## 1. 结论

四条既有实现各取一段，全部移植为 Rust 模块，运行时不依赖任何外部程序：

| 角色 | 来源 | 取什么 |
| --- | --- | --- |
| 骨架与 4.2 规则 | ChatFolio（MPL-2.0，Rust） | `core-key` / `core-crypto` 的扫描器、派生、首页校验、WAL 增量 |
| 4.2 实测细节 | yuerhoo（Apache-2.0） | 静态常量提取、图片容器判定、图片 key 校验 |
| WAL 最小实现 | 328336690/wechat-decrypt（MIT） | 帧解析与 patch 的参考实现 |
| 消息解析 | freanocank/wechat-decrypt（MIT）、ChatFolio `core-db` | 类型分类、Zstd/XML 卡片字段 |

关键判断：

1. **4.1.10 起内存里不再有 `x'<key><salt>'` 字符串**，旧式扫描全部失效；4.2 必须走「静态常量 + 内存 passphrase + 首页 HMAC 验真」。
2. **4.2 的 8 字节图片签名不是新格式**，就是经典 V2 头（`aes_size=1024`），AES 密文从偏移 **15** 开始，不是 31。
3. **实时增量不能每次全量重解**：只解 WAL 中新增的已提交帧，patch 到明文副本。
4. **图片 key 只在用户真正看图时进内存**，采集端必须常驻等待，不能事后补扫。

---

## 2. 目标环境与实测基线

| 项 | 值 |
| --- | --- |
| 微信版本 | 4.2.1.11 |
| 进程 | `Weixin.exe`（多进程，主进程持有密钥与库句柄） |
| 安装路径 | `%ProgramFiles%\Tencent\Weixin\Weixin.exe`（由注册表读取） |
| 数据根 | 可配置，格式 `<数据根>\<wxid>_<suffix>`（常见如 `%USERPROFILE%\Documents\xwechat_files\<wxid>_<suffix>`） |
| 注册表 | `HKCU\Software\Tencent\Weixin` 的 `InstallPath` / `Version` |
| 库目录 | `<数据根>/db_storage/{contact,message,session,favorite,sns,migrate,...}` |
| 媒体目录 | `<数据根>/msg/attach/<md5(account)>/<YYYY-MM>/Img/*.dat` |

数据库参数（WCDB / SQLCipher 4）：

```text
cipher        AES-256-CBC
HMAC          HMAC-SHA512
KDF           PBKDF2-HMAC-SHA512, 256000 轮
page_size     4096
reserve       80  (IV 16 + HMAC 64)
每个库独立    16 字节 salt（文件前 16 字节，明文）+ 32 字节 enc_key
```

派生与校验：

```text
mac_key    = PBKDF2-HMAC-SHA512(enc_key, salt XOR 0x3a, 2 轮, 32 字节)
page1 HMAC = HMAC-SHA512(mac_key, page1[16 .. 4016-16] || pgno LE32)
```

---

## 3. 借鉴映射

| 来源 | 具体文件 | 借什么 | 许可 | 改造点 |
| --- | --- | --- | --- | --- |
| ChatFolio | `crates/core-key/src/scanner.rs` | `PeFeatureRule`、`MemoryMarkerRule`、`ConfigCipherRule::default_wechat42()`、`ReadOnlyMemoryScanner` | MPL-2.0 | 去掉 Tauri 依赖；按目标版本补偏移 |
| ChatFolio | `crates/core-crypto/src/cipher.rs` | `DerivedDbKeys`、`verify_first_page`、`decrypt_page_into`、`DerivedDbKeyCache` | MPL-2.0 | 缓存键改为 `(account, rel_path, salt)` |
| ChatFolio | `crates/core-crypto/src/wal.rs` | `parse_wal_delta_frames`（提交边界 + checksum 连续）、`merge_wal_into_decrypted_file` | MPL-2.0 | 游标改为 `(last_committed_frame, last_csum)` 持久化 |
| ChatFolio | `crates/core-crypto/src/patch.rs` | `.cfpatch` 回滚日志与启动自愈 | MPL-2.0 | 可选；v1 允许丢弃副本重建 |
| ChatFolio | `crates/core-crypto/src/pipeline.rs` | `prepare_account_sync` / `commit_prepared_account_sync` / manifest 增量跳过 | MPL-2.0 | 去掉多账号工作区概念 |
| ChatFolio | `crates/core-db/src/{parser,schema,discovery}.rs` | `Msg_<md5>` 分片发现、列名映射、schema 指纹 | MPL-2.0 | 加 `(exe_version, schema_hash)` 适配器 |
| yuerhoo | `scan.py` | 4× `48 BA <imm64>` + `48 85 C0` 的 32 字节 XOR 常量提取 | Apache-2.0 | Rust 用 `goblin` + `memchr` + rayon |
| yuerhoo | `core/media.py` | `decode_dat_bytes` 判定顺序、`aligned=(aes_size//16+1)*16`、XOR 尾候选 `{0x4A,0x88,0x0E}` | Apache-2.0 | 只保留图片路径 |
| yuerhoo | `core/media_key.py` | 16 字节 alnum 候选、offset 15、PKCS7+magic 双校验、多样本 | Apache-2.0 | 常驻线程 + 候选缓存 |
| 328 | `monitor_web.py` | 页解密、WAL 帧布局、salt 过滤、`seek((pgno-1)*4096)` | MIT | 用 ChatFolio 的提交边界替代全量 patch |
| 328 | `decode_image.py` | V2 魔数、图片 magic 表、XOR 探测 | MIT | 仅作交叉验证 |
| freanocank | `message.py` / `appmsg.py` | 类型分类、引用/合并转发/卡片字段 | MIT | 只借字段映射 |

注意：yuerhoo 公开仓库只包含 `scan.py` 与 `core/media*.py`；README 描述的 `key_v4.py` / `get_key_v42.py` 未公开，且仓库带 `auth/` 授权模块。**只能借算法与格式结论，不能当依赖。**

---

## 4. 目标架构

```text
crates/collector-wx/
├─ discover.rs    注册表 → 版本 → 数据根 → db_storage / msg/attach
├─ key/
│  ├─ pe_scan.rs       静态常量（Weixin.dll .text）
│  ├─ mem_scan.rs      Config.Cipher / 指针桩
│  ├─ derive.rs        passphrase + salt → per-db enc_key
│  └─ verify.rs        首页 HMAC、多库一致性
├─ crypto/
│  ├─ page.rs          单页 AES-256-CBC（reserve=80）
│  ├─ hmac.rs          mac_key 派生与校验
│  └─ cache.rs         (account, rel_path, salt) → keys
├─ wal/
│  ├─ parse.rs         32B 头 + 24B 帧 + commit 标记 + checksum
│  ├─ delta.rs         只取新增已提交帧
│  └─ merge.rs         patch 到明文副本（原子替换）
├─ schema/
│  ├─ registry.rs      (exe_version, schema_hash) → Adapter
│  └─ adapter_41.rs / adapter_42.rs
├─ decode/
│  ├─ content.rs       zstd → protobuf → MessageBody
│  └─ types.rs         1/3/34/43/49/10000 + appmsg 子类型
├─ media/
│  ├─ container.rs     V2/V1/XOR 判定与外壳解密
│  ├─ keycap.rs        常驻抓 16B 图片 key
│  └─ resolve.rs       packed_info MD5 → .dat 路径
├─ poll.rs             notify + debounce + 游标
├─ sink.rs             POST /api/ingest（批量 + 幂等）
└─ state.rs            cursor / capability / 错误计数（本地 SQLite）
```

数据流：

```text
Weixin.exe 内存 ──(一次性)──> key 模块 ──> per-db enc_key
                                                   │
db_storage/*.db + *-wal ──> crypto/wal ──> 明文副本 ──> schema ──> decode
                                                   │
                                                   └──> sink ──> /api/ingest
msg/attach/**/Img/*.dat ──> media/container ──> 图片字节 ──> 媒体上传（可选）
```

运行期只做三件事：读加密库、解增量、发 HTTP。不写微信目录、不注入、不装驱动。

---

## 5. 密钥获取

### 5.1 三段式

1. **静态常量**：读注册表 `InstallPath` → `<版本>\Weixin.dll` → 只扫 `IMAGE_SCN_CNT_CODE` 节 → 匹配「4 条 `mov rdx, imm64` + `test rax,rax`」→ 拼接 4×8 字节 = 32 字节 XOR 常量。
2. **内存 passphrase**：`OpenProcess(PROCESS_VM_READ | QUERY_INFORMATION)` → `VirtualQueryEx` 遍历 `MEM_COMMIT | MEM_PRIVATE` → 候选 32 字节 → `raw XOR 常量` = 账号级 passphrase。
3. **验真**：对 1–2 个库做首页 HMAC；通过后 `PBKDF2(passphrase, salt, 256000)` 派生每个库的 `enc_key`。

### 5.2 降级顺序

```text
静态常量命中 → 内存扫描
静态常量 0 命中 → ChatFolio ConfigCipherRule::default_wechat42() 规则扫描
仍失败 → 允许手动输入 passphrase / enc_key（标记 key_source=manual）
```

### 5.3 约束

- 只读，不改微信内存，不创建远程线程。
- 密钥只驻留内存；跨重启缓存必须经 DPAPI，默认关闭。
- 按账号维度缓存：`(wxid, db salt)`，salt 变化即失效。

---

## 6. 实时增量

### 6.1 触发

- 主路径：`notify` 监听 `db_storage/**` 的 `*-wal` 写入（Windows `ReadDirectoryChangesW`），debounce 50 ms。
- 兜底：100 ms 轮询 `-wal` 的 `mtime`。WAL 预分配 4 MB，**size 永远不变，不能看 size**。
- `-shm` 不监听。

### 6.2 WAL 结构

```text
header 32B:
  magic(4) version(4) page_size(4) checkpoint_seq(4)
  salt1(4) salt2(4) checksum1(4) checksum2(4)

frame:
  pgno(4 BE) | dbsize_after_commit(4 BE) | salt1(4) | salt2(4)
  csum1(4) | csum2(4) | page(4096)
```

- `dbsize_after_commit != 0` 表示该帧是提交边界。
- 帧 salt 必须等于 WAL 头 salt，否则是上一轮遗留帧。
- 从 `last_committed_frame + 1` 起，只接受连续且 checksum 接得上的帧；断链即停，等下一轮。

### 6.3 patch 与游标

- 每个变更页：`decrypt_page(enc_key, frame.page, pgno)` → `seek((pgno-1)*4096)` 写入明文副本。
- 一批应用完再原子替换；崩溃则丢弃副本、从 `db + wal` 重建（v1 不做 journal）。
- 持久化 `(account, rel_path, last_frame, last_csum, db_mtime)`；消息表游标按 `(account, "{rel_path}:{shard_md5}")` 隔离（防止 `message_0.db` 与历史归档 `message_1.db` 同名分片游标碰撞）。
- 取消息：`SELECT local_id, server_id, create_time, type, compress_content, packed_info FROM Msg_<md5> WHERE local_id > ? ORDER BY local_id LIMIT 500`，单批解码后在单事务内批量入队 `wx-outbox.sqlite`（启用 `wal_autocheckpoint=1000` 与 `journal_size_limit=64 MiB`，每 60 秒执行一次线性 `O(N)` 体积淘汰）。
- 幂等键：`wx:{account}:{shard}:{local_id}`（规则一经上线不得变更，防止历史重入）。

### 6.4 延迟预算

| 阶段 | 目标 |
| --- | --- |
| 变更 → 触发 | 50–100 ms |
| WAL 解析 + 解密 1–20 页 | 10–30 ms |
| zstd/protobuf 解码 | 5–15 ms |
| 批量 HTTP + 服务端写入 | 20–50 ms |
| **端到端** | **100–200 ms** |

328 的方案是 30 ms 轮询 + 全量解密 + 全量 patch（约 100 ms），库越大越慢；本方案只解变更页。

---

## 7. 消息解码与 schema 适配

- 适配器注册键：`(exe_version, schema_hash)`；`schema_hash` 取 `message_*.db` 的 `PRAGMA table_info(Msg_<md5>)` 归一化后哈希。
- 列按名称映射，不按位置；缺列给出能力位 `schema_partial`。
- 正文：`compress_content` 先 zstd 解压，失败保留原始字节；对 XML 实体与 CDATA 做健壮容错反转义。
- 类型（`crates/collector-wx/src/decode/mod.rs`，覆盖 `local_type & 0xFFFF_FFFF`）：
  - `1` 文本（保留群聊 `<wxid>:\n` 剥离）；
  - `3` 图片（提取可选 `<img md5="..." />` 线索，`[图片]` / `[图片 md5=...]`）；
  - `34` 语音（`voicelength` 毫秒 → `[语音 Ns]`）；
  - `43` 视频（`playlength` 秒 → `[视频 Ns]`）；
  - `47` 动画表情（`[表情]`）；
  - `48` 位置（`poiname` / `label` → `[位置] <名称>`）；
  - `49` 复合 `appmsg`：`5` 链接文章（`[链接] <title>` 含摘要与精简 URL）、`6` 文件（`[文件] <title> (<大小>)` 与 `Segment::File`）、`19` 合并转发（`[聊天记录] <title>`）、`33/36` 小程序（`[小程序] <title>`）、`57` 引用回复（`[回复 <displayname>: <截断摘要>] <title>`）、其余（`[卡片] <title>` 或 `[应用消息]`）；
  - `10000` 系统消息跳过。
- 解析失败或畸形 XML 不阻塞入库、绝不 panic。

---

## 8. 图片

### 8.1 容器

4.2 的 `07 08 56 32 08 07 00 04` 就是经典 V2 头：

```text
sig(6)        07 08 56 32 08 07
aes_size      u32 LE @6   （实测 1024）
xor_size      u32 LE @10
pad(1)        @14
AES-ECB 密文  @15，长度 aligned = (aes_size // 16 + 1) * 16
raw 段
XOR 尾段
```

判定顺序：

1. 头部是已知图片/文档 magic → 明文，直接返回。
2. 头部命中 V2/V1 签名且 `15 + aligned + xor_size == file_len` → 经典 V2。
3. 否则按单字节 XOR 处理（`0x4A` / `0x88` / `0x0E`，用文件末尾反证选择）。

> 旧实现从偏移 31 起试 key，全部落空；首块密文在 15。

### 8.2 图片 key

- 16 字节 **alnum ASCII**，按账号，不落盘，只在微信渲染图片时短暂进内存。
- 扫描：`MEM_COMMIT | MEM_PRIVATE`，单区 ≤64 MB，候选 `[0-9A-Za-z]{16,}` 按 16 字节切片。
- 校验：≥2 个真实 V2 样本，各解首块 → PKCS7 unpad → 命中 `FF D8 FF / 89 50 4E 47 / GIF8 / RIFF / ftyp`。
- **时序**：先开抓取，再提示用户点开图片；扫描线程常驻，只验新增候选。
- 缓存：内存按账号；跨重启可选 DPAPI，默认关闭。

### 8.3 路径与降级

- `crates/collector-wx/src/media/mod.rs` 已落地 `decode_dat_bytes`、`resolve_dat_path`、`find_sample_v2_dats`、`verify_media_key_against_samples` 与按需只读内存捕获 `capture_media_key`。
- `message_resource.db` 的 `packed_info` 含图片 MD5 → `<md5(account)>/<YYYY-MM>/Img/<file_md5>[_t|_h].dat`。
- key 未抓到或用户未点开：文本照常入库，面板提供「捕获图片密钥」（对应 `WxCollectorHandle::capture_media_key` / 桌面 IPC `capture_wechat_media_key`），捕获成功后点亮 `capabilities.media = true`（密钥仅驻留内存，绝不落盘或写日志）。
- 媒体上传可选；不做图片 OCR。

---

## 9. 与 FlashHub 的集成

- 新增 `crates/collector-wx`（包名 `flash-hub-collector-wx`），内嵌于桌面端采集中心托管，不进入服务端进程。
- 出站只走既有 `POST /api/ingest`（`platform="wechat"`，见 `docs/api.md`）与 `POST /api/collector/heartbeat`（`name="win-wx-native"`），服务端零改动；优先使用独立 `collector_token`（`X-Collector-Token`），留空时可使用内存态会话 `bearer_token`（`Authorization: Bearer`）。
- 幂等键锁定为 `wx:{account}:{shard}:{local_id}`，本地复用 `flash_hub_core::outbox`（`wx-outbox.sqlite`）与游标库（`wx-state.sqlite`）实现断网补投与断点续传。
- 能力位：`key_found` / `schema_ok` / `realtime` / `history` / `media`（捕获 16 字节图片解密密钥后置 `true`）。
- 桌面端负责配置校验、状态展示与「启动/停止/重扫或导入密钥/捕获图片密钥/查看脱敏日志」，密钥与会话令牌仅驻留内存，绝不落盘或写入日志。
- 配置：工作模式（`native` / `wx-bridge`）、数据根、账号、首次回溯窗口（`0..=168` 小时，默认 `24`）、群聊/私聊开关、白名单会话、独立采集令牌（与 OneBot 实例彻底解耦，不再跨实例借用令牌）。

---

## 10. 许可与合规

| 来源 | 许可 | 落地 |
| --- | --- | --- |
| ChatFolio | MPL-2.0 | 复制文件保留 MPL 头与 NOTICE；修改文件继续 MPL；MPL 2.0 §3.3 允许以 AGPL-3.0 分发整体 |
| yuerhoo | Apache-2.0 | 保留 LICENSE / NOTICE 与专利授权 |
| 328 / freanocank | MIT | 保留版权行 |
| chatlog_alpha | 已闭源 | 不引用、不 vendor |
| 腾讯二进制 | — | 不打包、不修改、不注入；仅只读内存 |

仓库根新增 `THIRD_PARTY_NOTICES.md`，列明上述来源、文件与许可。不做的事：不内置微信安装包、不自动登录、不绕过风控、不上传用户微信凭证。

---

## 11. 里程碑与验收

| 阶段 | 工期 | 交付 | 验收 |
| --- | --- | --- | --- |
| C0 探针 | 1–2 天 | 在 4.2.1.11 验证环境跑通 key → 解密 → 图片；导出脱敏 fixture | 库 HMAC 全过；至少 1 张图解出 magic |
| C1 Rust 单库增量（第一期已实现） | 1 周 | `key` + `crypto` + `wal`（`crates/collector-wx`） | 合成加密/WAL 增量 patch 端到端通过；重启不重不漏 |
| C2 schema + ingest（第一期已实现） | 1 周 | 动态 `Msg_<md5>` 适配器、`contact.db` 解析、`ruzstd` 解码、Outbox 批量入库与心跳 | 断网恢复补投无重复，锁定 `wx:{account}:{shard}:{local_id}` |
| C3 图片（已实现） | 3–5 天 | V2/XOR 解密 + 按需内存抓 key + 桌面 IPC 按钮 | 点开图片后捕获 16B key 并验真多样本 |
| C4 面板与降级（第一期已实现） | 2–3 天 | 能力位、手动密钥导入兜底、桌面端托管与受控 IPC | 手动密钥验真与脱敏日志全通 |
| C5 解析覆盖（已实现） | 3–5 天 | 1/3/34/43/47/48/49(5/6/19/33/36/57)/10000 健壮 XML 解析 | 全部类型与畸形 XML 容错单测通过 |

---

## 12. 风险与降级

- 4.2.1.11 无公开实测；yuerhoo 是 4.2.0.13，ChatFolio 是 4.2.x 区间，必须在 C0 验证。
- 小版本可能改 `Weixin.dll` 指令序列或 `Config.Cipher` 偏移；必须保留三级降级，采集器失效时降级为「仅手动导入」并提示。
- 内存扫描可能触发杀软误报；只读、不注入、安装包写明行为。
- 账号风控：仅建议独立备用号，默认关闭采集，不做自动加好友或发送动作。
- WAL 可能被独占；`CreateFile` 用 `FILE_SHARE_READ|WRITE|DELETE`，失败退回复制 `db+wal+shm` 快照。
- 多开/多账号：以 `xwechat_files/<wxid>` 为账号根，key 按账号缓存。
- 上游随时可能因投诉下架；代码在 C1 必须落到本仓库。

---

## 13. 待办

- [x] C0（DB 链路）：4.2.1.11 验证环境下取 key、26 库解密、消息解码已验证
- [x] C1 / C2 / C4 第一期：`crates/collector-wx` 核心增量解密引擎、Schema/联系人解析、断网 Outbox 补投与桌面端托管落地
- [x] C3 / C5 二期：`crates/collector-wx/src/media/mod.rs`（V2/XOR `.dat` 解密 + 按需只读抓图片 Key）与 `decode/mod.rs`（富媒体 XML 深度解析）落地
- [ ] 采集真实环境 WAL 帧样本、V2 图片样本做成脱敏 fixture（当前已内置跨平台合成 SQLCipher 4 + WAL 端到端测试）
- [ ] 确认 `/api/ingest` 的媒体字段是否需要扩展
- [x] 补 `THIRD_PARTY_NOTICES.md`

---

## 14. C0 实测结果（2026-12-05，只读验证）

- 环境：微信 4.2.1.11，数据根 `<数据根>\<wxid>_<suffix>`，`db_storage` 下 14 个子目录。
- 取 key：只读 `PROCESS_VM_READ | PROCESS_QUERY_INFORMATION`，扫描 1.55 GB 已提交可读区，命中 `com.Tencent.WCDB.Config.Cipher` 锚点 1 处；按「指针 + 长度 30」16 字节对找到 226 个 qaddr，解出 25 组 `x'<64hex key><32hex salt>'`，逐库首页 HMAC 全部命中；单次扫描约 8–11 s。
- 解密：26 个库（contact / contact_fts / message_0..6 / message_fts / media_0 / message_resource / session / sns / favorite / head_image / hardlink 等）首页 HMAC 通过，主库与 `-wal` 已提交帧解密为明文 SQLite，`PRAGMA integrity_check` = ok。`migrate/unspportmsg.db` 无匹配 key（旧库，跳过）。
- 消息规模：`Msg_%` 表合计 1,849,829 行（message_1 最多 94.6 万行）。`local_type & 0xFFFFFFFF` 为真实类型；正文 zstd（magic `28 b5 2f fd`）+ `WCDB_CT_message_content=4`，未压缩文本为 UTF-8；文本消息前缀为 `wxid:\n`。
- 图片：`msg/attach/<md5(account)>/<YYYY-MM>/Img/*.dat` 共 227,504 个，抽样全部为 V2 容器（`07 08 56 32 08 07`，aes_size=1024）。XML `<img md5="...">` **不是**本地文件名；正确映射在 `MessageResourceInfo.packed_info`（5000 行里 2639 行能对上磁盘文件名）。
- 图片 key：当前内存中不存在（扫描 4,466,304 个 16 字节 alnum 候选、按 AES-128-ECB 首块验证魔数，0 命中），与「只在渲染图片时进内存」一致；需在用户查看图片时捕获，或用 UI 自动化触发一次渲染。
- 明文产物与探针脚本仅保存在本地临时目录（`.tmp/`，不入库、不上传）；仓库记录不含真实 wxid 与密钥。
