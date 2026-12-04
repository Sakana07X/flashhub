# QQ 接入：只做 OneBot v11

> 决策 m02938：QQ 消息接入只适配 OneBot v11，不为任何具体协议端写专属代码。
> 本文是该决定的唯一说明：服务端认什么、你怎么接、边界在哪。

## 0. 结论

- FlashHub **只实现 OneBot v11 这一个协议**，不认任何具体实现（NapCat / LLOneBot / Lagrange / SnowLuma / 任何兼容实现都行）。
- **一条连接双向用**：事件上行 + 发送下行，都走同一条反向 WebSocket，协议端不需要开任何端口。
- 发行包不含任何协议端代码或二进制；协议端由使用者自选、自备、自行承担账号与许可风险。
- 代价要写清楚：**没有协议端就没有 QQ 消息**。FlashHub 自己不登录 QQ、不注入 QQ 进程、不解析 QQ 私有协议。

## 1. 为什么只做 OneBot v11

| 理由 | 说明 |
|---|---|
| 协议是事实标准 | QQ 生态里几乎所有协议端都输出 OneBot v11。只绑协议＝不绑实现，选型自由留给使用者 |
| 许可与账号风险外移 | 协议端各有许可（非商业 / 闭源 native / 未声明），不打包就不继承其义务 |
| 生命周期解耦 | QQ 客户端一升级，失效的是协议端；换一个实现，FlashHub 零改动、零重新编译 |
| 代码量小 | 事件解析 + 4 个 action，`crates/core/src/onebot/` 一共两个文件 |

反面：我们放弃了对「QQ 内部数据」的直接能力（撤回感知、已读、历史回溯），只能拿到协议端转出来的东西。这是明确的取舍。

## 2. 数据流

```
┌─────────────┐  QQ 协议   ┌──────────────┐  OneBot v11   ┌──────────────────┐
│  QQ 客户端  │ ─────────> │  协议端      │ ──反向 WS──>  │  flash-hub-server   │
│  (你的小号) │ <───────── │ (自选实现)   │ <──action──── │  :6199           │
└─────────────┘            └──────────────┘               └──────────────────┘
                                                                  │
                                                    ingest → rules → LLM
                                                                  │
                                                          pushes → 私聊回 QQ
```

三条路径：

1. **上行**：协议端把事件 JSON 推到 `/onebot/{small|big}`，服务端按 `post_type` 解析成 `ChatEvent`，进 `ingest`。
2. **下行**：推送与问答要发消息时，`Sender::Ws` 在**同一 socket** 上写一个 action 帧，等带 `echo` 的回应。
3. **只读大号**：`role = "readonly"` 的账号只入库、不发送（大号只接收，避免误发）。

## 3. 服务端认什么（契约）

### 3.1 端点与鉴权

| 项 | 值 |
|---|---|
| 路径 | `/onebot/small`（互动小号）、`/onebot/big`（只读大号）；其他 account 一律拒绝 |
| 令牌 | `?access_token=xxx` 或 `Authorization: Bearer xxx`，与 `config.toml` 里该账号的 `access_token` 比对 |
| 未配令牌 | 直接 401 `该账号未配置 access_token`——**公网暴露必须配**，否则任何人都能注入伪造消息 |
| 令牌不符 | 401 `访问令牌无效` |
| 公网入口 | `wss://flashhub.example.com:18447/onebot/small?access_token=…`（nginx 已反代 WebSocket 到 127.0.0.1:6199） |

### 3.2 认的事件

| post_type | 处理 |
|---|---|
| `message` | 唯一进业务的事件：`message_type` 为 `private` / `group`，取 `message_id`、`group_id`、`user_id`、`self_id`、`sender.nickname` / `sender.card`、`message`（段数组） |
| `notice` / `meta_event` | 只更新时间戳与在线状态，不入库 |
| 其他 | 忽略（`unknown`） |

文本用 `flatten_message` 压平：`text` 段取 `data.text`，图片段压成 `[图片]` 占位；**纯图片消息**（压平后没有真实文字）不算有效文本，不进问答。

### 3.3 认的 action

| action | 参数 | 用途 |
|---|---|---|
| `send_private_msg` | `user_id`、`message` | 推送给主人、问答私聊回复 |
| `send_group_msg` | `group_id`、`message` | 群里回复（`@` 触发的问答） |
| `get_login_info` | — | 启动时探活与账号自检 |

回应必须带 `echo`（服务端生成 `h1`、`h2`…），并含 `data.message_id`；15 秒无回应判超时。

### 3.4 来源登记（防止脏数据）

新出现的群 / 陌生人私聊**先登记为 `pending`，不入库**。你在面板「来源」页点确认后才变 `enabled`，之后的消息才进 `messages`。`ignored` 的来源直接丢弃（不进 FTS、不进规则、不进 LLM）。

## 4. 接入步骤

1. **起一个 OneBot v11 实现**（自己挑，按它的文档装；FlashHub 不提供安装指导）。
2. **配反向 WS 上报**：
   ```
   wss://flashhub.example.com:18447/onebot/small?access_token=<小号令牌>
   wss://flashhub.example.com:18447/onebot/big?access_token=<大号令牌>
   ```
   两个令牌在 `/etc/flashhub/config.toml` 的 `[onebot.small]` / `[onebot.big]` 里，改完 `systemctl restart FlashHub`。
3. **验证**：`curl /api/status` 看 `onebot.small` 是否从 `unknown` 变 `online`；在群里发一句 → 面板「来源」出现待确认 → 确认 → 「消息」里能看到 → 点设置页「测试推送」看是否收到私聊。

## 5. 为什么发送也走这条 WS

| 方案 | 需要协议端开端口 | 需要公网可达 | 回执 | 掉线感知 |
|---|---|---|---|---|
| 反向 WS 上的 action（默认） | 否 | 否 | `echo` + `message_id` | 立即（socket 断） |
| 直连 HTTP API（兼容） | 是 | 视部署 | HTTP 响应 | 只能靠请求失败 |

默认走 WS。要退回 HTTP 就把该账号的 `send = "http"` 写上，并把 `http` 指向协议端的 API 地址（这是给「协议端和后端在同一台机器、习惯 HTTP」的场景留的开关，不是主路径）。

## 6. 可选实现（都不是依赖）

| 实现 | 语言 | 许可状态 | 备注 |
|---|---|---|---|
| NapCat | TypeScript | 仓库根未见 LICENSE，未确认 | 目前最常见的 QQNT 协议端 |
| LLOneBot | TypeScript | 未核对 | LiteLoaderQQNT 插件形态 |
| Lagrange.OneBot | C# | 未核对 | 独立登录，不依赖 QQ 客户端 |
| SnowLuma | TypeScript | Source-Available 非商业 + native 专有 | 与本项目无耦合，仅是「也能连」 |
| go-cqhttp | Go | AGPL-3.0 | 已停更，仅作历史参考 |

本表只是回答「能用什么」，**不是推荐、不含背书、不含安装指导**。它们的许可与稳定性由各自维护者决定，与本项目无关。

## 7. 客户端与 QQ 无关

Windows 桌面客户端**不做 QQ 采集**：不注入 QQ 进程、不加载 native、不碰命名管道。它只做两件事：

1. 把面板装成桌面应用（WebView2 + 托盘 + 开机自启 + 单实例）。
2. 承载微信采集（规划中，见 `docs/wechat-collector.md`）。

这样发行包里没有一个会因 QQ 更新而失效的二进制。

## 8. 分阶段

| 阶段 | 内容 | 状态 |
|---|---|---|
| Q1a | 接收链路：反向 WS + `access_token` 校验 + 来源登记 + 下行 action 通道 | ✅ 已上线 |
| Q1b | 协议端实测：任一实现连入 → 群消息入库 → 推送回执 | 待你起一个协议端 |
| Q1c | 断线重连与状态呈现：`/api/status` 的 `onebot` 字段已有，面板补在线/离线徽章与最后心跳时间 | 待做 |

## 9. 风险

| 风险 | 影响 | 对策 |
|---|---|---|
| 账号被风控 | 小号被封 | 只用独立小号；不做群发、不加好友；本文与 README 明示 |
| 协议端许可 | 分发即继承其义务 | 本项目不含协议端代码或二进制，替换成本为零 |
| 协议端随 QQ 更新失效 | 收不到消息 | 换一个 OneBot v11 实现即可，FlashHub 不用改 |
| 令牌泄漏 | 任何人可注入伪造消息 | 强制配 `access_token`，未配置直接 401；令牌只走 query 或 Bearer 头，不落日志 |

## 10. 不做的事

- 不为任何具体实现写 adapter、不做版本探测、不做自动更新。
- 不打包、不分发、不托管任何协议端。
- 不提供协议端安装器或图形化引导。
- 不做 QQ 号自动登录、不碰密码与验证码。
- 不做 QQ 内部数据能力（撤回感知、已读、历史回溯）——协议端给什么就要什么。

## 11. 与角色卡的关系

角色卡挂在 `conversation > account > platform > global > default` 五级作用域上，与协议端无关：同一个 QQ 号换协议端，角色卡、会话历史、绑定关系全部不变（数据在主库，不在协议端）。
