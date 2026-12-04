# im-hub

自托管的群消息中枢：**QQ / 微信三源采集 → 规则 + LLM 筛选 → QQ 小号推送 → 私聊问答**。

Rust 全栈，Vue 3 单一前端，桌面（Tauri）与手机（PWA）共用同一套 UI。

## 为什么

群里的通知、作业、考试、活动，总被闲聊淹没。im-hub 把三处消息汇到一起，
本地规则先砍掉九成噪音，剩下的交给 LLM 判断「值不值得打扰你」，
再通过一个 QQ 小号私聊推给你。你还能直接在私聊里问它「昨天实验室群说了什么」。

## 状态

| 阶段 | 状态 |
|---|---|
| 架构定稿 v1.1 | ✅ |
| M0 workspace 骨架 | ⬜ |
| M1–M10 | ⬜ 见路线图 |

## 架构一览

    Windows 电脑                        Linux 服务器
    ┌──────────────────────┐          ┌──────────────────────────┐
    │ im-hub-desktop       │  ①HTTP   │                          │
    │（Tauri 托盘常驻）    │─────────►│  wx-bridge（微信 hook）   │
    │  Vue 窗口 + Rust 采集│          │                          │
    └──────────┬───────────┘          │  im-hub-server（Rust）   │
               │ ②HTTPS /api/ingest   │   ├ OneBot WS（QQ）      │
               └─────────────────────►│   ├ ingest/filter/llm    │
                                      │   ├ store（SQLite+FTS5） │
    QQ 大号/小号 ──OneBot v11────────►│   ├ push → QQ 小号       │
                                      │   └ api（REST+SSE）      │
                                      └───────────┬──────────────┘
                                                  │ HTTPS
                                        ┌─────────┴─────────┐
                                      手机 PWA          桌面 Tauri

两条解耦线：

1. 服务端只依赖 **OneBot v11** 与 **ingest JSON**，换协议实现零改动
2. 桌面与手机共用同一份 `web/dist`，视觉天然一致

## 技术栈

| 层 | 选型 |
|---|---|
| 服务端 | Rust · axum · tokio · sqlx(sqlite) |
| 桌面 | Tauri 2 |
| 前端 | Vue 3.5 · Vite 6 · Tailwind 4 · shadcn-vue |
| 视觉 | Glassmorphism（见 design/tokens.json） |

## 目录结构

    im-hub/
    ├─ crates/
    │  ├─ core/      领域核心：接入、管线、存储、LLM、推送、问答
    │  ├─ server/    axum：REST + SSE + 静态托管
    │  ├─ desktop/   Tauri：托盘 + 微信采集
    │  └─ cli/       运维命令
    ├─ web/          Vue（桌面 + PWA 同一份）
    ├─ bridge-wx/    微信薄桥（可替换）
    ├─ design/       视觉令牌
    └─ docs/         架构、接口、部署

## 文档

| 文档 | 内容 |
|---|---|
| [docs/architecture.md](docs/architecture.md) | 完整架构 v1.1（14 章） |
| [docs/api.md](docs/api.md) | 入站接口与面板 API |
| [docs/deployment.md](docs/deployment.md) | 服务器与 Windows 采集端部署 |
| [design/tokens.json](design/tokens.json) | 视觉令牌唯一来源 |

## 路线图

| 阶段 | 内容 | 估时 |
|---|---|---|
| M0 | workspace / 配置 / tracing / 迁移 | 0.5d |
| M1 | OneBot 反向 WS + 归一化 + 入库 | 1d |
| M2 | 存储 + FTS5 + CLI 检索 | 0.5d |
| M3 | 规则链 + 聚合窗口 | 0.5d |
| M3.5 | 段模型 + media + 图片下载 | 0.5d |
| M3.6 | OCR 接入 | 0.5d |
| M4 | LLM 文本判定 | 1d |
| M4.5 | VLM 视觉判定 | 0.5d |
| M5 | 推送 | 0.5d |
| M6 | 问答 + 工具调用 | 1d |
| M7 | /api/ingest + collector | 0.5d |
| M8 | Vue 面板 | 3d |
| M9 | Tauri + 微信采集 | 1.5d |
| M10 | 部署联调 | 1d |

## 外部依赖

- **QQ**：SnowLuma（协议侧，输出 OneBot v11）
- **微信**：Windows 端 hook + 本地 HTTP 桥
- **LLM**：OpenAI 兼容端点（文本 + 视觉）

## 许可

[MIT](LICENSE)
