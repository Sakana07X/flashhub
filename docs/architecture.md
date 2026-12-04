# FlashHub 架构 · v1.1

> 自托管群消息中枢：QQ / 微信三源采集 → 规则 + LLM 筛选 → QQ 小号推送 → 私聊问答。
> Rust 全栈，Vue 3 单一前端，桌面（Tauri）与手机（PWA）共用同一套 UI。

## 一、定位与边界

| 做 | 不做 |
|---|---|
| 聚合 QQ 群 / 微信群消息与图片 | 日历 / 课表 / 记账 |
| 规则预过滤 + LLM 判定重要性 | 语音、视频分析 |
| QQ 小号私聊推送 | 多用户 / 权限体系 |
| 私聊问答（可查历史、可看图） | 自动发言、社交操作 |

## 二、总体架构

    Windows 电脑（常开）
    ┌──────────────────────────────────┐
    │ flash-hub-desktop（Tauri，托盘常驻）│
    │  ├ 主窗口 Vue                    │
    │  └ Rust 采集任务                 │
    └───────────────┬──────────────────┘
                    │ ① HTTP 127.0.0.1:9000
              ┌─────▼─────┐
              │ wx-bridge │── hook ──► 微信 PC 客户端
              └───────────┘
                    │ ② HTTPS POST /api/ingest
                    ▼
    ┌──────────────────────────────────┐
    │ flash-hub-server（Linux, Rust）     │
    │                                  │
    │  OneBot WS ─┐                    │
    │  /api/ingest┼─► ingest           │
    │             ▼                    │
    │  filter → aggregate → llm        │
    │    │                    │        │
    │  store(SQLite)        push ──────┼──► QQ 小号 ──► 你
    │    │                             │
    │  qa ◄──────── 小号私聊           │
    │    │                             │
    │  api（REST + SSE）               │
    └────────────────┬─────────────────┘
                     │ HTTPS
          ┌──────────┴──────────┐
       手机 PWA              桌面 Tauri

两条解耦线：

1. 服务端只依赖 OneBot v11 + 自定义 ingest JSON → 换协议实现零改动
2. 桌面与手机共用同一份 web/dist → 视觉天然一致

## 三、技术栈

| 层 | 选型 |
|---|---|
| 服务端 | Rust · axum 0.8 · tokio · sqlx 0.8(sqlite) |
| 协议 | tokio-tungstenite 0.24 · reqwest 0.12(rustls) |
| 桌面 | Tauri 2 · tray-icon · autostart · notification |
| 前端 | Vue 3.5 · Vite 6 · TypeScript · Tailwind 4 · shadcn-vue |
| 状态/数据 | Pinia · @tanstack/vue-query · @tanstack/vue-virtual |
| 动效 | motion-v · View Transitions API |
| 图表 | ECharts 5 |
| 基础 | tracing · thiserror · serde · figment |

产物：服务端单二进制约 25MB；桌面约 10MB（WebView2 由系统提供）。

## 四、Rust Workspace

    FlashHub/
    ├─ Cargo.toml                  # workspace
    ├─ crates/
    │  ├─ core/                    # 领域核心（无框架依赖）
    │  │  └─ src/
    │  │     ├─ model.rs           # Message/Segment/Media/Judgement
    │  │     ├─ config.rs          # TOML + 校验
    │  │     ├─ onebot/{event,ws,api}.rs
    │  │     ├─ ingest.rs          # 归一化 + 幂等 + 入库
    │  │     ├─ filter.rs          # 规则链
    │  │     ├─ aggregate.rs       # 时间窗合并
    │  │     ├─ llm/{client,prompt,tools}.rs
    │  │     ├─ media/{download,hash,ocr,vision}.rs
    │  │     ├─ push.rs
    │  │     ├─ qa.rs
    │  │     ├─ wx/source.rs       # trait WxSource + Http/Mock
    │  │     └─ store/{mod,queries,migrations}
    │  ├─ server/                  # axum：routes / sse / static
    │  ├─ desktop/                 # Tauri：main / tray / collector / wx_http
    │  └─ cli/                     # 运维：search / export / replay
    ├─ web/                        # Vue（桌面 + PWA 同一份）
    ├─ bridge-wx/                  # 微信薄桥（非 Rust，可替换）
    ├─ design/tokens.json          # 视觉唯一来源
    └─ docs/

core 同时被 server 与 desktop 依赖——采集、去重、上报、模型只有一份实现。

## 五、三条采集链路

### 5.1 QQ（OneBot v11 反向 WS）

| 路径 | 账号 | role |
|---|---|---|
| ws://127.0.0.1:6199/onebot/small | QQ 小号 | interactive |
| ws://127.0.0.1:6199/onebot/big | QQ 大号 | readonly |

- 本服务作为 WS 服务端，SnowLuma 主动连入，断线自动重连
- 事件：message（群/私聊）、notice、meta_event（心跳）
- 出站调用走各实例的 HTTP API（send_private_msg 等）

职责隔离：只有 role=interactive 的实例允许发送消息；readonly 实例的所有发送调用在代码层被拒绝。

### 5.2 微信（Windows 采集 + HTTP 上报）

    微信 PC 4.x ──hook──► wx-bridge（HTTP 127.0.0.1:9000）
                              ▲
                      Rust 采集任务（trait WxSource）
                              │ 去重 → 本地队列 → 批量上报
                              ▼
                  HTTPS POST /api/ingest（collector-token）

| 层 | 语言 | 职责 |
|---|---|---|
| wx-bridge | 任意（WCF HTTP 模式或薄封装） | 连微信，返回原始 JSON |
| core::wx::source | Rust | trait + HTTP 实现 |
| desktop::collector | Rust | 去重、队列、重试、心跳 |

trait 定义：

    pub trait WxSource: Send + Sync {
        async fn connect(&self) -> Result<()>;
        async fn fetch(&self, max: usize) -> Result<Vec<RawWxMsg>>;
        async fn healthy(&self) -> bool;
    }

采集行为：每 2s 或攒够 20 条上报一次；失败按 1s/4s/16s/60s 退避；本地队列保留 3 天；每 60s 心跳。

### 5.3 图片（OCR 优先，视觉兜底）

    图片段 → 规则前置（白名单 / 体积 / hash 去重）
           → 下载 + sha256 → media 表
           → 缩放（长边 1024）+ JPEG q80 + ≤500KB
           → OCR（本地 PaddleOCR，0 成本）
                ├ 提取 ≥8 字 → 文本并入消息（结束）
                └ 无文字 → VLM（可选，同 LLM 端点）
           → 结果写 media.ocr_text / vision_summary

| 来源 | 取图方式 |
|---|---|
| QQ | OneBot 消息段的 url，立即下载（链接有时效） |
| 微信 | 桥在 Windows 端解密 .dat 后提供本地路径 |

视觉模式：off / fallback（默认）/ always。同一 hash 只分析一次。

## 六、处理管线

    ingest → filter → aggregate → llm → push

| 阶段 | 行为 | 成本 |
|---|---|---|
| ingest | 来源登记（新群/新私聊先 pending）→ 幂等键 (platform, self_id, message_id) → 段解析 | 0 |
| filter | 群白名单、关键词、@我、长度、图片体积 | 0 |
| aggregate | 同群 3 分钟窗口合并 | 0 |
| llm | 文本 + 图片摘要 → 结构化判定（JSON Schema 校验） | token |
| push | 30s 合并、6 条/分、静默时段、失败重试 | 0 |

判定输出：

    {"important": true, "score": 0.86,
     "category": "通知",
     "summary": "明天 10 点实验室集合，带报名表",
     "action": "携带报名表", "deadline": "2026-12-05T10:00"}

score ≥ 0.6（可配）入 important 表并进入推送队列；解析失败降级为「按关键词通过」。

推送格式：

    🔴 重要 · 实验室群
    明天 10 点实验室集合，带报名表
    截止：12-05 10:00
    —— 张三 12:04

每日 22:00 汇总一条。

## 七、问答链路

    小号私聊 → 鉴权(sender == owner) → 取最近 10 轮
            → messages + tools → LLM
            → tool_calls 循环（≤3 轮，5s 超时）
            → 分片发送（>4000 字按段落切）
            → 落库 conversations

| 工具 | 参数 | 用途 |
|---|---|---|
| search_messages | keyword, platform?, group?, since?, until?, limit | 查历史 |
| group_digest | group, date | 某群某日摘要 |
| recent_important | hours | 近期重要 |
| stats | group?, days | 活跃度统计 |
| list_groups | — | 群清单 |
| describe_image | media_hash | 让模型再看一次某张图 |

约束：群消息永不触发回复；工具结果截断 2000 字；单次问答超 60s 中止。

## 八、数据模型

    messages(id, platform, self_id, group_id, group_name, sender_id,
             sender_name, message_id, text, ts, raw,
             UNIQUE(platform, self_id, message_id))
    messages_fts(text) USING fts5(tokenize='trigram')
    media(id, hash UNIQUE, mime, bytes, width, height, path,
          ocr_text, vision_summary, created_at)
    message_media(message_id, media_id, ordinal, PRIMARY KEY(message_id, media_id))
    sources(id, platform, scope, external_id, name, status,
            last_seen_at, message_count, preview)   -- scope: group|private, status: pending|enabled|ignored
    rules(id, kind, pattern, action, priority, enabled)
    important(id, message_id, score, category, summary, action,
              deadline, notified, created_at)
    pushes(id, kind, payload, status, retry, created_at, sent_at)
    conversations(id, conv_key, role, content, ts)
    collectors(id, name, platform, last_seen, version)
    settings(key, value)

写入统一走单写者队列 + WAL，杜绝 SQLITE_BUSY。

## 九、配置

    [server]
    bind  = "127.0.0.1:8080"
    token = "面板 Bearer Token"

    [onebot]
    ws_bind = "127.0.0.1:6199"

    [onebot.small]
    ws_path = "/onebot/small"
    http    = "http://127.0.0.1:5700"
    role    = "interactive"

    [onebot.big]
    ws_path = "/onebot/big"
    http    = "http://127.0.0.1:5701"
    role    = "readonly"

    [owner]
    qq = "你的QQ"

    [ingest]
    collector_token_file = "/etc/flashhub/collector.token"
    max_batch = 200

    [filter]
    group_allow = []
    keywords = ["通知", "截止", "考试", "作业", "开会", "集合", "报名", "补交"]
    min_length = 8
    min_image_bytes = 20480

    [llm]
    base_url     = "http://your-llm/v1"
    api_key_file = "/etc/flashhub/llm.key"
    text_model   = "your-text-model"
    vision_model = "your-vision-model"
    timeout_ms   = 60000

    [vision]
    mode         = "fallback"
    max_edge_px  = 1024
    jpeg_quality = 80
    max_bytes    = 512000
    groups_allow = []

    [push]
    merge_window_sec    = 30
    max_per_minute      = 6
    quiet_hours         = ["23:00", "07:00"]
    daily_digest_at     = "22:00"
    important_threshold = 0.6

    [qa]
    context_rounds  = 10
    max_tool_rounds = 3
    tool_timeout_ms = 5000

## 十、接口

入站：

| 端点 | 来源 | 鉴权 |
|---|---|---|
| ws://…/onebot/small | QQ 小号 | OneBot token |
| ws://…/onebot/big | QQ 大号 | OneBot token |
| POST /api/ingest | Windows 采集端 | collector-token |
| POST /api/ingest/heartbeat | Windows 采集端 | collector-token |

面板 API：

    GET    /api/messages?group=&from=&to=&q=&has_image=&limit=&cursor=
    GET    /api/groups              PATCH /api/groups/:id
    GET    /api/rules               POST|PUT|DELETE /api/rules/:id
    GET    /api/important           POST /api/important/:id/push
    GET    /api/media/:hash         (缩略图/原图，签名参数)
    GET    /api/pushes
    GET    /api/stats/daily?days=30
    GET    /api/events              (SSE)
    POST   /api/qa/ask
    GET    /api/health

## 十一、视觉系统

### 11.1 基调

| 维度 | 定义 |
|---|---|
| 风格 | Glassmorphism |
| 模式 | 深色默认，浅色可选 |
| 底色 | #0A0B0F + 三团极光渐变（紫/青/粉，低透明度，60s 漂移） |
| 层次 | 半透明玻璃 + blur(18px) saturate(140%) + 1px 细边 |

### 11.2 令牌

见 design/tokens.json。摘要：

| 类别 | 值 |
|---|---|
| fg | #F5F7FA，次要 rgba(245,247,250,.60) |
| accent | #7C6CFF / #22D3EE |
| glass.bg | rgba(255,255,255,.06)，悬停 .10 |
| glass.border | rgba(255,255,255,.12) |
| radius | 10 / 16 / 24 / pill |
| type | display 32/38 -0.02em；title 20/28；body 14/22；caption 12/18 |
| space | 0 4 8 12 16 24 32 48 64 |
| motion | fast 120ms / base 200ms / slow 320ms；spring cubic-bezier(.22,1,.36,1)；stagger 30ms |

字体：Inter + Noto Sans SC，等宽 JetBrains Mono。

### 11.3 布局

    桌面 ≥1024                      移动 <640
    ┌──────┬──────────────────┐      ┌──────────────┐
    │ 侧栏 │ 吸顶玻璃工具栏    │      │ 大标题+操作   │
    │ 260  ├──────────────────┤      ├──────────────┤
    │ 可折叠│ 卡片流           │      │ 卡片流       │
    │ 状态●│                  │      ├──────────────┤
    └──────┴──────────────────┘      │ 底部 Tab ×5  │

桌面窗口无边框 + 自绘标题栏；移动端处理 safe-area-inset。

### 11.4 动效

极光漂移 / 路由转场（View Transitions）/ 列表 stagger / 卡片悬停上浮 / 按钮 scale(.97) 回弹 / 新消息滑入脉冲 / 弹层模糊淡入 / 数字滚动 / 侧栏折叠 / 骨架 shimmer。

### 11.5 三条硬约束

1. blur 只在容器层，列表项不加；长列表用虚拟滚动
2. 对比度 ≥ 4.5:1：玻璃下垫 rgba(0,0,0,.35)，正文 #F5F7FA
3. reduced-motion 全关 + 设置里「关闭特效」开关

## 十二、部署

| 资源 | 位置 |
|---|---|
| 服务端 | /opt/flashhub/releases/<ver> + current |
| 数据 | /var/lib/flashhub/data/hub.sqlite |
| 媒体 | /var/lib/flashhub/media/<hash>.jpg |
| 配置 | /etc/flashhub/{config.toml, llm.key, collector.token}（0600） |
| 内部端口 | 8080（API+前端）、6199（OneBot WS） |
| 对外 | nginx → hub.example.com:18445 |
| 系统服务 | flashhub.service（独立用户 flashhub） |
| 现有业务 | 零影响（不碰 15555/15556/18443/7000/18790） |

Windows 端：托盘常驻 + 开机自启 + 关窗不退。

## 十三、里程碑

| 阶段 | 内容 | 估时 |
|---|---|---|
| M0 | workspace / 配置 / tracing / 迁移 | 0.5d |
| M1 | OneBot 反向 WS + 归一化 + 入库 | 1d |
| M2 | 存储 + FTS5 + CLI 检索 | 0.5d |
| M3 | 规则链 + 聚合窗口 | 0.5d |
| M3.5 | 段模型 + media 表 + 图片下载/哈希 | 0.5d |
| M3.6 | OCR 接入 | 0.5d |
| M4 | LLM 文本判定 + important | 1d |
| M4.5 | VLM 视觉判定（同端点，默认 fallback） | 0.5d |
| M5 | 推送（合并/频控/静默/汇总） | 0.5d |
| M6 | 问答 + 工具调用 | 1d |
| M7 | /api/ingest + collector + 状态 | 0.5d |
| M8 | Vue 面板（7 页，玻璃风格） | 3d |
| M9 | Tauri 壳 + 托盘 + Windows 采集 | 1.5d |
| M10 | 部署 + 三源联调 | 1d |
| — | 合计 | ≈ 13 天 |

## 十四、风险

| 风险 | 影响 | 缓解 |
|---|---|---|
| 大号挂协议被封 | 采集中断 | 只读 role、异常即停、备用号 |
| SnowLuma 无上游 | 无法升级 | 锁 v2.4.2、本地留档、OneBot 层可替换 |
| 微信 hook 失效 | 微信链路断 | 桥独立，换实现不动 Rust 主程序 |
| LLM 成本 | 费用上升 | 规则砍 90%、OCR 优先、hash 缓存、flash 模型 |
| 毛玻璃性能 | 低端设备掉帧 | 容器级 blur、虚拟滚动、特效开关 |
| 中文检索 | 命中率低 | trigram 分词 + 实测调优 |
