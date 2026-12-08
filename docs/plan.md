# FlashHub 完整计划与架构（v2）

状态：2026-12-08 · 决策更新：**只做 OneBot v11 适配，不为任何具体协议端写专属代码**
配套文档：`architecture.md`（14 章设计）· `api.md`（接口）· `deployment.md`（部署）· `qq-collector.md`（采集）· `persona.md`（角色卡）

## 0. 一页看完

一句话：**把散在多个 IM 里的消息收拢到一处，重要的自动筛出来推给你，你想问的时候它答你。**

| 项 | 定案 |
|---|---|
| 服务端 | Rust（axum + sqlx/SQLite），Linux 2C2G，systemd + nginx |
| 桌面客户端 | Tauri 2（复用同一份 Vue 构建产物），负责 QQ 采集与本地桥 |
| 手机 | PWA，同域 HTTPS，可添加到主屏 |
| 采集后端 | **只认 OneBot v11**：任何实现（NapCat / LLOneBot / Lagrange / SnowLuma…）走同一条反向 WS，服务端不认具体实现 |
| 身份 | 小号做推送与问答入口，大号只读 |
| 分发 | AGPL-3.0；**发行包不含任何第三方专有二进制** |

## 1. 系统架构

```
┌─────────────────────── 桌面客户端 (Tauri / Rust) ───────────────────────┐
│                                                                        │
│  协议端(OneBot v11) ──反向 WS──> /onebot/{small|big} ──> ingest      │
│                                    ↑ 事件与发送共用这一条连接   │
│                                                       │                │
│                                        normalize → ChatEvent           │
│                                                       │                │
│  supervisor（启动/健康检查/重连/日志）                  │                │
│  tunnel（可选，SSH/CF）                                ▼                │
└───────────────────────────────────────────────┬────────────────────────┘
                                                │ HTTPS POST /api/ingest
                                                │ Bearer <panel_token>
┌───────────────────────────────────────────────▼────────────────────────┐
│                          服务器 (Rust / axum)                          │
│                                                                        │
│  /api/ingest ──> ingest::accept ──> sources::touch                     │
│                       │ pending → 只存 preview，不入库                  │
│                       │ ignored → 丢弃                                  │
│                       ▼ enabled                                        │
│                   messages + media + FTS                               │
│                       │                                                │
│                  filter（规则/关键词）                                  │
│                       ▼                                                │
│                  llm::judge（score / important / deadline / summary）   │
│                       ▼                                                │
│                  important ──> push::enqueue ──> OneBotHTTP            │
│                                                  send_private_msg      │
│                                                        │               │
│  /api/ask ──> agent（persona + tools + history）─────────┘              │
│                                                                        │
│  /api/* 面板 API ──> Vue 面板（服务端托管 web/dist）                    │
└────────────────────────────────────────────────────────────────────────┘
```

## 2. 三个角色分工

| 角色 | 职责 | 不做什么 |
|---|---|---|
| 服务器 | 存储、筛选、LLM、推送、问答、面板 | 不直接碰 QQ 进程 |
| 客户端 | 采集、本地桥、隧道、托盘、开机自启 | 不做 LLM 推理 |
| 手机 | 看板、搜索、问答 | 不采集 |

这条边界是硬约束：**服务端永远不知道 QQ 是怎么接进来的**。它只认 `ChatEvent`。

## 3. 采集层：后端抽象（预留点）

```rust
// crates/core/src/collect/mod.rs
#[async_trait]
pub trait Collector: Send + Sync {
    async fn start(&self, tx: mpsc::Sender<ChatEvent>) -> Result<()>;
    async fn send(&self, req: Outbound) -> Result<Receipt>;
    async fn health(&self) -> Health;
}
```

| 后端 | 状态 | 说明 |
|---|---|---|
| `onebot` | **唯一实现** | 连 OneBot v11 反向 WS（也支持正向），事件进 ChatEvent；协议端由使用者自选 |
| `wechat` | 规划中 | Windows 本地桥，与服务端同一条 `/api/ingest`（见 `docs/wechat-collector.md`） |
| ~~`plugin`~~ | 已删 | 自研 QQNT 插件路线不再计划：多维护一个与 QQ 版本强绑定的注入点 |

协议端不是我们的依赖：换实现不改 FlashHub 一行代码，也不需要 FlashHub 认识它。

**这就是「以后再改」的落点：改的是协议端的选型，不是我们的代码。**

## 4. 服务端流水线

1. **ingest**：批量收事件，幂等（`INSERT OR IGNORE`），原始报文存 `raw`
2. **来源登记**：未知群/人 → `sources.status=pending`，面板里点"启用"才入库
3. **过滤**：规则表（包含词/排除词/群白名单/发送者白名单）
4. **LLM 判定**：返回 `{score 0-100, important, deadline, summary, reason}`，失败降级为规则分
5. **推送**：`pushes` 队列，按 group 合并，频控（每分钟上限）、静默时段（支持跨午夜）、失败三次转 failed
6. **问答**：指令触发 → 装配 persona → 工具调用（查消息/查日程/发消息）→ 回复

## 5. 数据模型

已建（`crates/core/migrations/` 当前实际包含 `0001_init`、`0002_sources`、`0006_persona`、`0007_outbound`、`0008_outbound_msg_id`、`0009_devices`、`0010_important_handled_and_collectors`）：
- 基础与消息：`messages` `media` `message_media` `sources` `rules` `important`（含 `handled` / `handled_at`）`pushes` `conversations` `collectors` `settings` + `messages_fts`（trigram）
- 角色卡与出站审计：`personas` `persona_folders` `persona_bindings` `outbound`（含 `msg_id`）
- 配对与设备：`pair_codes` `devices`（M8f，SHA-256 哈希存储与单设备吊销）

> 注：M6b 问答只读工具调用直接基于 `messages` / `sources` / `important` 表与 `persona.tools` 三态过滤实现，无需额外引入 `agents` 表。

## 6. 接口契约

| 方向 | 接口 | 鉴权 |
|---|---|---|
| 客户端 → 服务器 | `POST /api/ingest`（批量 ChatEvent） | 双轨：`Bearer <panel/device_token>` 或 `x-collector-token` |
| 客户端 → 服务器 | `POST /api/collector/heartbeat` | 双轨：`Bearer <panel/device_token>` 或 `x-collector-token` |
| 服务器 → QQ | OneBot HTTP `{base}/send_private_msg` / 反向 WS | 本机回环 / 双轨鉴权 |
| 面板 → 服务器 | `/api/*` | `Authorization: Bearer <panel/device_token>` |
| 插件/协议端 → 客户端 | 本地 WS（默认 `127.0.0.1:6198`） | 回环 + 可选 `access_token` |

## 7. 里程碑

最近完成（2026-12-08）：

- **M6b** ✅ 问答只读工具调用（`crates/core/src/qa/tools.rs`：`search_messages` / `list_sources` / `list_important` + `max_tool_rounds` + `persona.tools` 三态过滤；非主人提问强制屏蔽数据库工具）
- **M8f** ✅ 配对码与设备管理（`0009_devices`、`/api/pair/code`、`/api/pair/claim`、`/api/devices`、`/api/devices/{id}`、前端配对码登录与设备吊销）
- **M9b** ✅ 桌面端离线兜底（1.5s `/api/health` 探测 + `index.html?offline=1` + IndexedDB 最近重要消息与推送队列缓存）
- **Q3** ✅ 客户端采集中心与安装引导（首次服务器引导 `index.html?setup=1`、多实例通用 OneBot v11 托管、系统托盘与开机自启、NSIS 安装包 CI 构建、桌面端/服务端在线更新）
- **Q4（第一、二期）** ✅ 微信 4.x 原生只读采集核心与全自动接入落地：`docs/wechat-collector.md` + C0 DB 验证 + C1/C2/C4 第一期（`crates/collector-wx` 增量解密、`Msg_<md5>`/`contact.db` 解析、Outbox 补投与桌面端托管）及第二期（4.2.1.11 全自动目录/密钥发现、采集控制台交互）完成；C3 图片与 C5 富媒体深度解析待续
- **Q5** ✅ 采集端通用 OneBot v11 中继与本地队列（`crates/core/src/outbox.rs` + `crates/relay` 双传输 `reverse_ws`/`forward_ws` 与三模式隔离 + 桌面端托管）
- **CLI `backup`** ✅ `flash-hub-cli backup [--out <dir>]`（SQLite `VACUUM INTO` 在线一致性热备份，UTC 时间戳命名与同秒防覆盖）
- **M7** ✅ `docs/api.md` 已按实现同步（采集双轨鉴权、两套响应形状、全部字段与校验）
- **M8c** ✅ 面板设置页可写 + 热生效（提交 7a080b9 / 2283bc9），静默时段改为区间语义，支持 `bot.*` 与自定义分类
- **Q2** ✅ 出站审计：`outbound` 表 + `GET /api/outbound` + 推送页「最近发送」区块
- **Q2b** ✅ 发送回执：`outbound.msg_id`（迁移 0008）+ OneBot 返回的 message_id 落库并在面板展示
- **Q2c** ✅ `POST /api/push/test` 测试推送；真机演练验证「入队 → tick → 发送 → 失败 → 回执 → 重试上限 → failed」全链路
- **M8b** ✅ 规则页 + rules CRUD，`/api/rules` 已完成
- **M8d** ✅ PWA：三档图标 + `manifest.webmanifest`（Web Install API 语义，稳定 `id`）+ `sw.js`（外壳离线，`/api/` 永不缓存）；nginx 为 `sw.js`/`manifest` 单设 no-store 与正确 MIME，配置文件见 `deploy/nginx-flashhub.conf`

已完成：

| 阶段 | 内容 | commit |
|---|---|---|
| M0 | workspace、配置、模型、SQLite 迁移 | 4e1eb1b |
| M1 | OneBot 事件 → 幂等入库，双端口 | 9051e77 |
| M2 | 来源登记 pending/enabled/ignored + 面板 API + CLI | c547249 |
| M5 | 推送服务（合并/频控/静默/重试）+ 端到端验证 | 0ab233d |
| M6 | 问答链路（角色卡选择/渲染、上下文、/reset、主人接管） | 117e0be |
| CI | GitHub Actions 交叉编译 Linux musl 静态二进制 | 117e0be |
| M8e | 面板动效层（极光漂移 / stagger / lift / View Transitions / CountUp） | 8cd356e |
| M8g | WebGL2 全屏背景渲染器（域扭曲 fbm 极光，CSS 极光作降级，见 `docs/gpu-backdrop.md`） | 26d2e2e |
| M9 | Tauri 2 桌面壳（窗口加载面板地址，%APPDATA% 可覆盖） | a2c4d4b |

待做：

| 阶段 | 内容 | 依赖 |
|---|---|---|
| ~~P1~~ | 角色卡迁移 + CRUD + default 初始化（✅ 7ada858，19 测试通过） | — |
| ~~M6b~~ | 问答只读工具调用 + `max_tool_rounds` + 非主人工具隔离（✅ 已完成） | — |
| ~~Q1a~~ | OneBot v11 接收：`/onebot/{account}` 反向 WS + access_token / 双轨鉴权 + 来源登记（✅ 已上线） | — |
| **Q1b** | 协议端实测：任一 OneBot v11 实现连入 → 群消息入库 → 推送回执 | 真机联调 |
| ~~Q2~~ | 发送链路 + 回执（✅ Q2b / Q2c） | — |
| ~~Q3~~ | 客户端采集中心托管 + 首次引导 + 在线更新 + NSIS 安装包构建（✅ 已完成） | — |
| ~~M7~~ | 接口文档对齐（✅ 210c031，持续同步） | — |
| ~~M8h~~ | 面板视觉收尾：lucide 图标库、自有品牌标识、移动端排版与滚动修复（✅ 64afff6） | — |
| ~~M8a~~ | 面板：看板 + 角色卡 + 反代缓存调优（✅ 已完成） | — |
| ~~M8b~~ | 面板：规则页 + rules CRUD API（✅ 已完成） | — |
| ~~M8c~~ | 面板：设置页可写（LLM/主人 QQ/推送/过滤/机器人策略）+ 敏感字段脱敏（✅ 已上线，7a080b9 / 2283bc9） | — |
| **Q4** | 微信 4.x 群采集：C0 实测 + C1/C2/C4 第一/二期（增量解密、全自动发现/取 Key、桌面端控制台）✅ 已落地；待 **C3**（图片 V2 解密）与 **C5**（富媒体深度解析），见 `docs/wechat-collector.md` | 微信样本与真机 |
| ~~M9~~ | 桌面端（壳+托盘+单实例+窗口记忆+开机自启+多实例采集中心+NSIS CI 产物 ✅，见 `docs/desktop.md`） | — |
| ~~Q5~~ | 采集端本地队列与通用 OneBot 中继（✅ `crates/core/src/outbox.rs` + `crates/relay` + 桌面端托管，见 `docs/relay.md`） | — |
| ~~M9b~~ | 桌面端离线兜底（✅ `/api/health` 探测 + 内置离线页 + IndexedDB 缓存） | — |
| ~~M8f~~ | 配对码流程（✅ 一次性码换长期 token、设备列表与吊销） | — |
| **M10** | 端到端联调 + 压测 | Q1b + Q4 C3/C5 |

## 7.1 离线与配对改造（2026-12-04 定案）

背景：当前架构是「服务器为唯一真相」——面板 / PWA / 桌面壳都只读 `/api/*`，`sw.js` 明确不缓存 API；QQ 采集端 ingest 失败即丢消息。以下三项按此方案一并实施。

### Q5 采集端本地队列（优先级最高）

- 目标：`/api/ingest` 打不通时不丢消息。
- 实现：客户端侧 SQLite outbox（`pending_ingest` 表：`external_id` / `payload_json` / `attempts` / `next_at`）；失败按指数退避（1s → 5s → 30s → 5min，10 次后进死信并在客户端提示）；恢复后按 `external_id` 批量重放。
- 幂等：服务端已有 `INSERT OR IGNORE` + `message_id` 唯一约束，重放不会重复入库。
- 边界：outbox 只存原始事件，不存任何 token；超过 50MB 或 7 天自动淘汰最旧。
- 验收：断网投 10 条 → 恢复后 `messages` 增 10、无重复；人为重复投递仍是 10。

### M9b 桌面端离线兜底

- 目标：服务器不可达时桌面壳不白屏。
- 实现：启动时 `HEAD /api/health`（3s 超时）探测；可达 → 加载 `DEFAULT_SERVER`；不可达 → 加载内置 `web/dist` 的离线页（`?offline=1`），页面从 IndexedDB 读缓存的重要消息与推送队列，顶部标注「离线 · 最后同步 xx:xx」。
- 缓存策略：面板每次成功拉取 `/api/important`、`/api/pushes` 后写 IndexedDB（保留最近 200 条）。
- 验收：停掉 FlashHub 进程后启动桌面端 → 5 秒内出现离线页与缓存条数；恢复后重启回到在线。
- 依赖：M9（a2c4d4b）。

### M8f 配对码流程

- 目标：一次性码换长期 token，可吊销单设备。
- 服务端：新表 `devices(id, name, token_hash, created_at, last_seen_at, revoked_at)`；`POST /api/pair/code`（需面板令牌）生成 6 位码，5 分钟有效、单次使用、只存哈希；`POST /api/pair/claim`（免认证）凭码换新 token；`GET /api/devices` / `DELETE /api/devices/{id}` 列出与吊销。
- 客户端：Login.vue 增加「用配对码登录」标签页；吊销后该设备下一次请求即 401，并清空本地 token。
- 兼容：现有 `server.token` 继续作为主令牌可用，避免把已登录的手机/桌面踢下线。
- 验收：新设备用码登录成功；`DELETE` 该设备后请求返回 401；同一码重复使用返回 400。
- 依赖：M8c / M8a。

### 实施顺序

Q5 → M9b → M8f：先堵丢消息，再做离线可读，最后换配对体验。
## 8. 部署形态

服务端（已跑起来）：

```
/opt/flashhub/current          → releases/0.1.0
  flash-hub-server / flash-hub-cli  静态 musl（static-pie，零 glibc 依赖）
  web/                        Vue dist，由 nginx 托管
/var/lib/flashhub/{data,media}  数据与媒体
/etc/flashhub/config.toml       (640 root:flashhub)
systemd: flashhub.service       (8080 api / 6199 ws，均 127.0.0.1)
nginx:   conf.d/flashhub-panel.conf  listen 8443 ssl，静态 + /api/ 反代

构建与发布：本机与服务器都不编译，一律走 GitHub Actions
  .github/workflows/release.yml（ubuntu-22.04 + musl-tools 静态构建服务端/CLI/relay；windows-latest 构建桌面端与 NSIS 安装包）
  发布步骤：从 GitHub Actions / Release 下载产物 → 上传服务器解包至 /opt/flashhub/releases/<ver> → 备份数据并切 current 软链 → 重启 flashhub.service → 校验 /api/health
```

客户端：

```
flashhub-setup.exe            发行包不含任何第三方协议端
首次运行 → 填服务器地址与面板令牌 → 打开面板；QQ 由你自选的 OneBot v11 实现提供
```

## 9. License 与分发边界

| 组件 | 许可 | 我们的处理 |
|---|---|---|
| FlashHub 自身 | AGPL-3.0 | — |
| SnowLuma（举例，非依赖） | Source-Available 非商业 + native 专有 | 与 FlashHub 零耦合：只认 OneBot v11，用户自备、自行部署、自担风险 |
| AstrBot | AGPL-3.0 | 只对齐字段与语义，不抄代码 |
| NapCat | 未确认 | 只做协议对接，不打包 |
| LiteLoaderQQNT | MIT | 未来插件路线时才用 |
| WeChatFerry (WCF) | 仓库许可待核对，SDK 含闭源 dll | 只对接本地 RPC 协议，dll 由用户自备，发行包不打包 |
| wxauto / uiautomation | MIT（UI 自动化） | 备选：只读当前窗口，不做实时群轮询 |

README 必须写清：FlashHub 只实现 OneBot v11 协议，不捆绑也不适配任何具体协议端；协议端由使用者自选并自行承担账号与许可风险。

## 10. 风险

| 风险 | 影响 | 对策 |
|---|---|---|
| QQ 封号 | 小号被封 | 只用小号；不做群发/加好友；README 明示 |
| 微信封号 | 主号被风控 | 只用独立小号 + 旧版客户端；采集器默认关闭，需手动开启并确认风险；群消息只读 |
| 协议端随 QQ 更新失效 | 收不到消息 | 与 FlashHub 解耦：换一个 OneBot v11 实现即可；`/api/status` 的 onebot 字段给出连接状态 |
| 内存（2G 机器） | OOM | 服务端限 512M 堆；客户端在本地跑 |
| LLM 成本 | 账单 | 批量判定 + 缓存 + 每日上限 |
| 协议端许可变更 | 被动 | 无耦合：本项目不含任何协议端代码或二进制，替换成本为零 |

## 11. 本周要动的四件事

1. **补齐运行配置**：将小号 QQ 号与 LLM 的 base_url/model/api_key 填入 `/etc/flashhub/config.toml` 后重启
2. ~~**P1 角色卡**~~ ✅ 迁移 0006 + store + CRUD API 已完成，default 角色启动自建
3. **Q1b 协议端实测**：任一 OneBot v11 实现 → 反向 WS 连 `wss://flashhub.example.com:8443/onebot/small?access_token=…` → 群里发一句看是否入库
4. ~~**修 `docs/api.md`**~~ ✅ 已按现实现全量重写（见 M7）

## 12. 不做的事

- 不做微信群全量采集（企业微信会话存档要企业认证 + 按人头付费 + IP 白名单，个人号无 Linux 方案）
- 不做多用户/SaaS（单 owner，单实例）
- 不做移动端原生 App（PWA 够用）
- 不自研 QQ 协议（ricq 已 404，维护不起）
