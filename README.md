<div align="center">

<img src="docs/logo/flashhub.svg" width="128" height="128" alt="flashhub" />

# FlashHub

**Instant Messaging Hub · 即时消息中枢**

把散在 QQ、微信里的群消息收进一处，规则先砍噪音，LLM 再判「值不值得打扰你」，
最后经一个 QQ 小号私聊推到手边；也能直接在私聊里问它「昨天实验室群说了什么」。

[![CI](https://github.com/Sakana07X/flashhub/actions/workflows/ci.yml/badge.svg)](https://github.com/Sakana07X/flashhub/actions/workflows/ci.yml)
[![Release](https://github.com/Sakana07X/flashhub/actions/workflows/release.yml/badge.svg)](https://github.com/Sakana07X/flashhub/actions/workflows/release.yml)
[![License](https://img.shields.io/badge/license-MIT-2ea043.svg)](LICENSE)
[![Version](https://img.shields.io/badge/version-0.1.0-7C6CFF.svg)](#)

![Rust](https://img.shields.io/badge/Rust-2024-000000?logo=rust&logoColor=white)
![axum](https://img.shields.io/badge/axum-0.8-1f425f)
![SQLite](https://img.shields.io/badge/SQLite-FTS5-003B57?logo=sqlite&logoColor=white)
![Vue](https://img.shields.io/badge/Vue-3.5-41B883?logo=vue.js&logoColor=white)
![Tauri](https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&logoColor=white)
![PWA](https://img.shields.io/badge/PWA-installable-5A0FC8?logo=pwa&logoColor=white)

![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20Windows%20%7C%20Web-6e7681)
![Backend](https://img.shields.io/badge/backend-2C2G%20VPS%20friendly-4c8bf5)
![Runtime](https://img.shields.io/badge/binary-musl%20static--pie-8B7CFF)

</div>

---

## 它解决什么

群里的通知、作业、考试、活动，总被闲聊淹掉。市面上的方案要么只能收一家（一个 bot 框架接一个平台），
要么要求采集时电脑一直开着、提醒只在网页里躺着。FlashHub 的做法是：

- **多源入，一处看** —— QQ（OneBot v11）与微信（Windows 端采集器）归一到同一个 `ChatEvent`，落进同一张消息表
- **先过滤，再打扰** —— 关键词 / 正则 / @我 / 含图，七步规则链先砍掉九成，剩下的才进 LLM 判定
- **推到手边，不推网页** —— 命中的消息经推送队列（合并、限频、静默时段、失败重试）发到 QQ 私聊
- **能问，不只是能看** —— 私聊直接提问，角色卡决定人设，对话历史落库
- **一处数据，三种壳** —— 服务器 REST、手机 PWA、桌面 Tauri 读的是同一份 `web/dist`

## 已完成

| 里程碑 | 内容 |
|---|---|
| M0 | workspace 骨架、配置校验、迁移、WAL |
| M1 | OneBot 反向 WS 接入、事件归一化、幂等入库 |
| M2 | 来源登记（pending / enabled / ignored）、FTS5 trigram 检索 |
| M5 | 推送队列：合并、每分钟限频、跨午夜静默、三次重试 |
| M6 | 问答链路：角色卡选择、上下文装配、`/reset`、主人接管 |
| M7 | 接口文档对齐实现（`docs/api.md`，17 条面板路由 + 采集与 WS 契约） |
| M8 | 面板：看板 / 消息 / 来源 / 角色卡 / 规则 / 推送 / 设置，可写并热生效 |
| Q2 | 出站审计（`outbound` 表，含 `message_id` 回执）、一键测试推送 |
| M9 | 桌面壳：托盘常驻、单实例、窗口记忆、开机自启 |
| CI | Linux musl 静态二进制 + Windows NSIS 安装包，双流水线 |

## 架构

```text
   Windows 电脑                              Linux 服务器（2C2G 够用）
  ┌───────────────┐                          ┌──────────────────────────┐
  │ flash-hub-desktop│  ① HTTPS /api/ingest     │  flash-hub-server (Rust)    │
  │  Tauri 托盘    │ ───────────────────────► │  ├ axum: REST + WS       │
  │  ├ 微信采集    │                          │  ├ ingest → 来源登记      │
  │  └ 本地队列    │                          │  ├ filter: 七步规则链     │
  └───────────────┘                          │  ├ llm: 文本 / 视觉判定   │
                                             │  ├ store: SQLite + FTS5  │
  QQ 大号 ─OneBot v11─► WS /onebot/big ────► │  ├ push: 队列+频控+重试   │
  QQ 小号 ─OneBot v11─► WS /onebot/small ──► │  └ qa: 角色卡对话        │
                                             └───────────┬──────────────┘
                                                         │ HTTPS
                                    ┌────────────────────┴───────────────┐
                                    │  手机 PWA  ·  桌面 Tauri  ·  浏览器  │
                                    │  共用同一份 web/dist               │
                                    └────────────────────────────────────┘
```

两条解耦线决定了它能换零件：

1. 服务端只认 **OneBot v11** 与 **ingest JSON**，换协议实现不动内核
2. 桌面与手机共用同一份构建产物，视觉天然一致

## 技术栈

| 层 | 选型 |
|---|---|
| 服务端 | Rust · axum 0.8 · tokio · sqlx 0.8（SQLite，WAL + FTS5 trigram） |
| 桌面 | Tauri 2（tray / single-instance / window-state / autostart） |
| 前端 | Vue 3.5 · Vite 6 · Tailwind 4 · vue-router |
| 视觉 | Liquid Glass 材质（移植 glisse 模型）+ WebGL2 极光背景，深浅双主题 |
| 图标 | 界面走 [lucide](https://lucide.dev)（ISC），应用标识自绘 |

## 快速开始

```bash
# 1. 构建
cargo build --release -p flash-hub-server -p flash-hub-cli

# 2. 面板
cd web && npm ci && npm run build

# 3. 起服务
./target/release/flash-hub-server --config ./config.toml

# 4. 检索
./target/release/flash-hub-cli search 实验室
```

面板 REST 默认 `8080`，OneBot 反向 WS 默认 `6199`（路径 `/onebot/{small|big}`）。
首次进入用 `config.toml` 里的 `server.token` 换会话。

生产部署（systemd + nginx 反代 + 证书 + 缓存头）见 [docs/deployment.md](docs/deployment.md)，
仓库里带了两份现成配置：`deploy/server-mobile/ultimate-calendar.service` 同款 unit 写法，
以及 `deploy/nginx-flashhub.conf`（含 `/sw.js`、`manifest.webmanifest` 的 MIME 与不缓存头）。

## 目录结构

```text
FlashHub/
├─ crates/
│  ├─ core/     领域核心：onebot · ingest · sources · filter · llm · push · qa · persona · store
│  ├─ server/   axum：REST + OneBot WS + 静态资源，热配置
│  ├─ cli/      运维命令（search / sources / enable / ignore）
│  └─ desktop/  Tauri 壳：托盘、单实例、窗口记忆、自启
├─ web/         Vue 面板（桌面 + PWA 共用）
├─ deploy/      systemd unit、nginx 配置
├─ design/      视觉令牌
└─ docs/        架构、接口、部署、采集方案
```

## 文档

| 文档 | 内容 |
|---|---|
| [docs/plan.md](docs/plan.md) | 总体计划、里程碑与依赖图 |
| [docs/architecture.md](docs/architecture.md) | 完整架构（14 章） |
| [docs/api.md](docs/api.md) | 接口契约：入站、面板读 / 写、内部约定 |
| [docs/deployment.md](docs/deployment.md) | 服务器与采集端部署 |
| [docs/qq-collector.md](docs/qq-collector.md) | QQ 采集：协议后端与许可边界 |
| [docs/wechat-collector.md](docs/wechat-collector.md) | 微信采集三条路线与取舍 |
| [docs/persona.md](docs/persona.md) | 角色卡：表结构、选择优先级、装配顺序 |
| [docs/gpu-backdrop.md](docs/gpu-backdrop.md) | WebGL2 背景渲染与移动端精度修复 |

## 设计取舍

- **不打包第三方协议端**。QQ 走 OneBot v11 对接，SnowLuma 之类由使用者自行部署，发行包不含其专有二进制。
- **服务端不知道消息从哪来**。采集器只负责把 `ChatEvent` 推到 `/api/ingest`，换实现不影响内核。
- **配置热生效**。面板里改 LLM / 主人 QQ / 推送 / 过滤，写 `settings` 表并重建运行时快照，不重启进程。
- **静态二进制**。发布产物是 musl `static-pie`，换发行版不用重编。

## 路线图

| 阶段 | 内容 | 状态 |
|---|---|---|
| Q1 | SnowLuma 后端 adapter（注入 + 管道 + 解析） | 待做 |
| Q3 | 客户端 supervisor + 安装引导 | 待做 |
| Q4 | 微信采集落地（手动导入 → UIA 轮询 → 可选 hook） | 待做 |
| Q5 | 采集端本地队列（outbox：退避 1s→5s→30s→5m、10 次进死信、50MB / 7 天淘汰） | 已实现，待联调 |
| M6b | 问答工具调用 | 待做 |
| M9b | 桌面端离线兜底（健康探测 + 内置离线页） | 待做 |

## 参与贡献

- [CONTRIBUTING.md](CONTRIBUTING.md)：环境、本地命令、分支与 PR 规则、代码风格。
- [SECURITY.md](SECURITY.md)：漏洞报告走私密通道，附支持版本与处理节奏。
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)：贡献者行为准则。

`main` 受保护：所有改动走 PR，CI（rustfmt / clippy 双平台 / test 双平台 / web build）全绿才能合并。

## 许可

[MIT](LICENSE)。界面图标来自 [lucide](https://lucide.dev)（ISC）；Liquid Glass 材质模型参考
[glisse](https://github.com/0kzh/glisse)（MIT）的公开规范移植为 CSS。仓库不包含任何第三方协议端二进制。
