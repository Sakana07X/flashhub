# im-hub 完整计划与架构（v2）

状态：2026-12-04 · 对应决策 m01178（默认 SnowLuma，预留可替换）
配套文档：`architecture.md`（14 章设计）· `api.md`（接口）· `deployment.md`（部署）· `qq-collector.md`（采集）· `persona.md`（角色卡）

## 0. 一页看完

一句话：**把散在多个 IM 里的消息收拢到一处，重要的自动筛出来推给你，你想问的时候它答你。**

| 项 | 定案 |
|---|---|
| 服务端 | Rust（axum + sqlx/SQLite），阿里云 2C2G，systemd + nginx |
| 桌面客户端 | Tauri 2（复用同一份 Vue 构建产物），负责 QQ 采集与本地桥 |
| 手机 | PWA，同域 HTTPS，可添加到主屏 |
| 采集后端 | **默认 SnowLuma**（注入 QQ.exe + QHP1 管道），架构留 OneBot / 自研插件槽位 |
| 身份 | 小号做推送与问答入口，大号只读 |
| 分发 | MIT；**发行包不含任何第三方专有二进制** |

## 1. 系统架构

```
┌─────────────────────── 桌面客户端 (Tauri / Rust) ───────────────────────┐
│                                                                        │
│  QQ.exe ──注入──> SnowLuma runtime ──QHP1 命名管道──> qq::snowluma      │
│                                    （或）OneBot v11 WS ──> qq::onebot   │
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
| `snowluma` | **默认，本期实现** | 定位 QQ.exe → 加载 native → 连 QHP1 管道 → 解析 proto → ChatEvent |
| `onebot` | 兼容，低成本 | 连 OneBot v11 正向/反向 WS，SnowLuma 与 NapCat 都适用 |
| `plugin` | **预留，不实现** | 将来换成自研 QQNT 插件（LiteLoader），只需实现同一 trait |

工厂：`collect::build(config.collect.backend)`。换后端不改上层一行代码。

**这就是"以后再改"的落点。**

## 4. 服务端流水线

1. **ingest**：批量收事件，幂等（`INSERT OR IGNORE`），原始报文存 `raw`
2. **来源登记**：未知群/人 → `sources.status=pending`，面板里点"启用"才入库
3. **过滤**：规则表（包含词/排除词/群白名单/发送者白名单）
4. **LLM 判定**：返回 `{score 0-100, important, deadline, summary, reason}`，失败降级为规则分
5. **推送**：`pushes` 队列，按 group 合并，频控（每分钟上限）、静默时段（支持跨午夜）、失败三次转 failed
6. **问答**：指令触发 → 装配 persona → 工具调用（查消息/查日程/发消息）→ 回复

## 5. 数据模型

已建（migration 0001–0005）：
`messages` `media` `message_media` `sources` `rules` `important` `pushes` `conversations` `collectors` `settings` + `messages_fts`(trigram)

待建：

| 表 | 阶段 | 用途 |
|---|---|---|
| `personas` `persona_folders` `persona_bindings` | P1 | 角色卡 |
| `outbound` | Q2 | 发送队列与回执 |
| `agents` | M6 | 会话状态、工具授权 |

## 6. 接口契约

| 方向 | 接口 | 鉴权 |
|---|---|---|
| 客户端 → 服务器 | `POST /api/ingest`（批量 ChatEvent） | Bearer token |
| 客户端 → 服务器 | `POST /api/collector/heartbeat` | Bearer token |
| 服务器 → QQ | OneBot HTTP `{base}/send_private_msg` | 本机回环 |
| 面板 → 服务器 | `/api/*` | Cookie 会话 |
| 插件/协议端 → 客户端 | 本地 WS `127.0.0.1:9310` | 回环 + 随机 token |

## 7. 里程碑

最近完成（2026-12-04）：

- **M7** ✅ `docs/api.md` 已按实现全量重写（两套鉴权、两种响应形状、全部字段与校验）
- **M8c** ✅ 面板设置页可写 + 热生效（提交 7a080b9 / 2283bc9），静默时段改为区间语义
- **Q2** ✅ 出站审计：`outbound` 表 + `GET /api/outbound` + 推送页「最近发送」区块
- **Q2b** ✅ 发送回执：`outbound.msg_id`（迁移 0008）+ OneBot 返回的 message_id 落库并在面板展示
- **Q2c** ✅ `POST /api/push/test` 测试推送；真机演练验证「入队 → tick → 发送 → 失败 → 回执 → 重试上限 → failed」全链路
- **Q4（文档）** ✅ `docs/wechat-collector.md`：三条路线对比、`WxSource` trait、C1–C3 分期、许可边界
- **M8b** ✅ 规则页 + rules CRUD，`/api/rules` 已上线 18447
- **M8d** ✅ PWA：三档图标 + `manifest.webmanifest`（Web Install API 语义，稳定 `id`）+ `sw.js`（外壳离线，`/api/` 永不缓存）；nginx 为 `sw.js`/`manifest` 单设 no-store 与正确 MIME，配置文件见 `deploy/nginx-imhub.conf`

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
| M9 | Tauri 2 桌面壳（窗口加载面板地址，%APPDATA% 可覆盖） | a2c4d4b |

待做：

| 阶段 | 内容 | 依赖 |
|---|---|---|
| ~~P1~~ | 角色卡迁移 + CRUD + default 初始化（✅ 7ada858，19 测试通过） | — |
| **M6b** | 问答工具调用（`max_tool_rounds` 配置项已留） | M6 |
| **Q1** | SnowLuma 后端 adapter（注入 + 管道 + 解析） | 无 |
| ~~Q2~~ | 发送链路 + 回执（✅ Q2b / Q2c） | — |
| **Q3** | 客户端 supervisor + 安装引导 | Q2 |
| ~~M7~~ | 接口文档对齐（✅ 210c031） | — |
| **M8a** | 面板：看板 + 角色卡 + 反代缓存调优（✅ 已上线 18447） | M6 |
| **M8b** | 面板：规则页 + rules CRUD API（✅ 已上线 18447） | M8a |
| **M8c** | 面板：设置页可写（LLM/主人 QQ/推送/过滤）+ 敏感字段脱敏 | M8b |
| **Q4** | 微信群采集实现（方案文档 ✅ 3f7cd41，见 `docs/wechat-collector.md`；WCF 路线，用户自备微信 3.9.x + SDK） | Q3 |
| **M9** | 桌面端（基础壳 ✅ a2c4d4b；待托盘、NSIS 安装包、采集 supervisor，见 `docs/desktop.md`） | Q3 + M8 |
| **M10** | 端到端联调 + 压测 | 全部 |

## 8. 部署形态

服务端（已跑起来）：

```
/opt/im-hub/current          → releases/0.1.0
  im-hub-server / im-hub-cli  静态 musl（static-pie，零 glibc 依赖）
  web/                        Vue dist，由 nginx 托管
/var/lib/im-hub/{data,media}  数据与媒体
/etc/im-hub/config.toml       (640 root:im-hub)
systemd: im-hub.service       (8080 api / 6199 ws，均 127.0.0.1)
nginx:   conf.d/imhub-panel.conf  listen 18447 ssl，静态 + /api/ 反代

构建与发布：本机与服务器都不编译，一律走 GitHub Actions
  .github/workflows/build-linux.yml（ubuntu-22.04 + musl-tools，3m30s）
  cargo build --release --target x86_64-unknown-linux-musl -p im-hub-server -p im-hub-cli
  bash .tmp/deploy-linux.sh   # gh run download → scp → 解包 → 重启 → health
```

客户端：

```
im-hub-setup.exe            不含 SnowLuma 二进制
首次运行 → 引导导入 SnowLuma 目录 → 校验 → 启动
```

## 9. License 与分发边界

| 组件 | 许可 | 我们的处理 |
|---|---|---|
| im-hub 自身 | MIT | — |
| SnowLuma | Source-Available 非商业 + native 专有 | 只调用，不分发；用户自备；文档明确标注 |
| AstrBot | AGPL-3.0 | 只对齐字段与语义，不抄代码 |
| NapCat | 未确认 | 只做协议对接，不打包 |
| LiteLoaderQQNT | MIT | 未来插件路线时才用 |
| WeChatFerry (WCF) | 仓库许可待核对，SDK 含闭源 dll | 只对接本地 RPC 协议，dll 由用户自备，发行包不打包 |
| wxauto / uiautomation | MIT（UI 自动化） | 备选：只读当前窗口，不做实时群轮询 |

README 必须写清：本项目的 `snowluma` 后端需要用户自行获取 SnowLuma，本项目不提供其二进制；使用风险自负。

## 10. 风险

| 风险 | 影响 | 对策 |
|---|---|---|
| QQ 封号 | 小号被封 | 只用小号；不做群发/加好友；README 明示 |
| 微信封号 | 主号被风控 | 只用独立小号 + 旧版客户端；采集器默认关闭，需手动开启并确认风险；群消息只读 |
| SnowLuma 版本绑定 | QQ 更新后失效 | `compat/qq.json` 记录已验证版本；失败给明确提示 |
| 内存（2G 机器） | OOM | 服务端限 512M 堆；客户端在本地跑 |
| LLM 成本 | 账单 | 批量判定 + 缓存 + 每日上限 |
| License 变更 | 被动 | 后端抽象已留 slot，可切 onebot / plugin |

## 11. 本周要动的四件事

1. **等你给两个值**：小号 QQ 号、LLM 的 base_url/model/api_key —— 填进 `/etc/im-hub/config.toml` 后重启
2. ~~**P1 角色卡**~~ ✅ 迁移 0006 + store + CRUD API 已完成，default 角色启动自建
3. **Q1 SnowLuma adapter**：先在 Windows 本机跑通"注入 → 收到一条群消息 → ChatEvent"，再接 ingest
4. **修 `docs/api.md`**：ingest 契约按现实现改写

## 12. 不做的事

- 不做微信群全量采集（企业微信会话存档要企业认证 + 按人头付费 + IP 白名单，个人号无 Linux 方案）
- 不做多用户/SaaS（单 owner，单实例）
- 不做移动端原生 App（PWA 够用）
- 不自研 QQ 协议（ricq 已 404，维护不起）
