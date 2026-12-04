# 微信群采集方案（Q4）

状态：方案稿，未实现。目标是在 **Windows 客户端**里内置采集器，把微信群消息汇聚进 FlashHub 的同一个入站管线。

## 1. 为什么只能在 Windows 上做

| 事实 | 后果 |
|---|---|
| 微信个人号没有 Linux 客户端 | 服务器端无法直接登录微信 |
| 微信 4.x 本地库用 SQLCipher + zstd 自定义加密，密钥派生绑定进程内存 | 离线读库不可行，必须运行时从进程里取 |
| 企业微信要读全量群消息必须开「会话内容存档」 | 需企业认证 + 按账号付费 + IP 白名单 + 官方 SDK，个人用不起 |
| 群机器人只能发不能收；自建应用只收 @ 消息 | 都拿不到全量群消息 |

结论：**采集器跑在用户自己的 Windows 上，随客户端分发**，服务器只接收 `POST /api/ingest`。

## 2. 三条可行路线

| 路线 | 代表 | 原理 | 优点 | 代价 |
|---|---|---|---|---|
| A. 内存 hook | WeChatFerry / wcferry / ntchat 类 wcferry 协议 | 注入 dll，挂钩微信内部函数拿消息回调 | 实时、含图片、能发送 | 强绑定微信版本；闭源 dll；封号风险最高 |
| B. UI 自动化 | wxauto（MIT） | UIAutomation 读窗口控件、模拟点击 | 合法工具链、无注入 | 慢（秒级延迟）、只能拿到屏幕已有内容、切窗口易失效 |
| C. 本地库解密 | 各类解密脚本 | 从内存取 key 后解密 SQLite | 可回溯历史 | 每次微信升级都要重做、只读、仍有封号风险 |

推荐组合：**C1 先做「手动导入」跑通链路 → C2 用 wxauto 做低风险自动轮询 → C3 可选接 WCF 类 hook 提升实时性**。默认关闭自动采集，设置页显式开启。

## 3. 架构

    ┌─────────────── Windows（用户机器） ───────────────┐
    │  微信客户端 3.9.x                                  │
    │      ↑ UIA / hook                                  │
    │  flash-hub-client（Rust + Tauri）                     │
    │    collect::WxSource  ──►  归一化 ChatEvent        │
    │                              │                     │
    │                    HTTPS POST /api/ingest           │
    └──────────────────────────────┼─────────────────────┘
                                   ▼
                       flash-hub-server（服务器）

`WxSource` trait（已在 `docs/plan.md` 第 4 章定型）：

    #[async_trait]
    trait WxSource {
        async fn start(&mut self) -> Result<()>;      // 建立采集（UIA 轮询 / hook 注入）
        async fn poll(&mut self) -> Result<Vec<ChatEvent>>;  // 增量拉取
        async fn health(&self) -> SourceHealth;       // 微信是否在跑、版本是否受支持
    }

实现：`WxUiaSource`（wxauto 等价能力，Rust 侧用 windows crate 的 UIAutomation）、`WxMockSource`（回放录制的样本，CI 与开发用）。

## 4. 数据映射

| FlashHub 字段 | 微信来源 | 备注 |
|---|---|---|
| `platform` | 固定 `wechat` | |
| `scope` | `group` / `private` | 群聊 vs 单聊 |
| `external_id` | 群 `xxx@chatroom` / 单聊 `wxid_xxx` | UIA 下拿不到 chatroom id 时用「群名哈希」兜底并标注 `id_kind: name` |
| `name` | 群名称 | |
| `sender_id` | 发送者 wxid | UIA 下可能只有昵称，需在设置里做昵称→wxid 映射表 |
| `sender_name` | 群昵称 | |
| `message_id` | 本地生成 `wx:{chat}:{ts}:{seq}` | 无官方 id，务必稳定生成否则幂等失效 |
| `text` | 文本内容 | 图片/文件只投 `segments` 占位，媒体后续走上传 |
| `ts` | 消息时间（毫秒） | UIA 只有「今天 10:23」这类相对时间，需按采集时刻换算 |

**幂等是硬要求**：`message_id` 生成规则一旦上线不能改，否则历史消息会重复入库。

## 5. 阶段拆解

| 阶段 | 内容 | 验收 |
|---|---|---|
| C1 手动导入 | 客户端选一个导出的聊天记录 JSON，直接投 `/api/ingest` | 服务器 messages 增加、来源登记为 pending、确认后入库 |
| C2 UIA 轮询 | 定时读当前打开群的可见消息，5s 一轮 | 连续 30 分钟无重复、无漏条（窗内） |
| C3 实时 hook | 可选接 WCF 类 dll，实时回调 | 只在用户显式开启时加载，异常立即卸钩 |

C1 不依赖任何第三方二进制，先把服务端链路和幂等验完，风险最低。

## 6. 许可与分发边界

- **wxauto**：MIT，可作为参考实现或依赖（Python），若用其 Python 进程需随客户端附带解释器，体积不划算 → 建议 Rust 自实现 UIA。
- **WeChatFerry 一类**：仓库根许可未确认，SDK 内含闭源 dll，**不打包进发行包**；用户自行下载放入客户端的 `collector/` 目录，设置页显示「未安装」。
- **不做的事**：不内置微信安装包、不自动登录、不绕过风控、不上传用户微信凭证。

## 7. 风险

| 风险 | 缓解 |
|---|---|
| 账号被限制 | 只建议用独立小号/备用号；采集器默认关闭；不自动加好友/不发消息 |
| 微信升级导致失效 | 采集器独立进程 + 健康检查，失效时降级为「仅手动导入」并提示 |
| UIA 读不到切走的窗口 | 只采集当前会话，文档明示「需保持目标群为活动窗口」 |
| 媒体文件丢失 | 先只投文本，图片留 `[图片]` 占位；媒体上传留到 M11 |

## 8. 与服务端契约的关系

采集器只依赖 `POST /api/ingest`（见 `docs/api.md` 2.2），不引入新接口。服务端**永远不知道**上游是 QQ 还是微信，只按 `platform` + `scope` + `external_id` 登记来源。
