# im-hub

自托管的群消息中枢：QQ / 微信三源采集 → 规则 + LLM 筛选 → QQ 小号推送 → 私聊问答。

Rust 全栈，Vue 3 单一前端，桌面（Tauri）与手机（PWA）共用同一套 UI。

## 状态

- [x] 架构定稿 v1.1
- [ ] M0 workspace 骨架
- [ ] M1-M10 见 `docs/architecture.md`

## 文档

| 文档 | 内容 |
|---|---|
| [docs/architecture.md](docs/architecture.md) | 完整架构：采集、管线、推送、问答、数据模型、视觉系统、部署 |
| [design/tokens.json](design/tokens.json) | 视觉令牌唯一来源 |

## 技术栈

| 层 | 选型 |
|---|---|
| 服务端 | Rust · axum · tokio · sqlx(sqlite) |
| 桌面 | Tauri 2 |
| 前端 | Vue 3.5 · Vite 6 · Tailwind 4 · shadcn-vue |
| 协议 | OneBot v11（QQ） + 自定义 ingest JSON（微信） |

## 外部依赖

- QQ：SnowLuma（协议侧，输出 OneBot v11）
- 微信：Windows 端 hook + 本地 HTTP 桥（`wx-bridge`）
- LLM：OpenAI 兼容端点（文本 + 视觉）

## 许可

MIT
