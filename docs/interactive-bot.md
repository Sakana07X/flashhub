# 小号（interactive）收发实现方案

> 状态：设计稿 v0.1 · 对应里程碑 M6
> 目标：让小号能接收私聊/群 @ 并回复，同时把"协议端在哪跑"从代码里彻底解耦。

## 一、先厘清一件事：服务端"登小号"其实登不了

服务端自己要登 QQ 账号，必须有**协议端**（QQ 协议实现）。协议端只有四种形态：

| 形态 | 依赖 | 能否在服务器跑 | 稳定性 | 备注 |
|---|---|---|---|---|
| hook 真实客户端（SnowLuma / LLOneBot） | 同机安装 QQ NT 客户端 + GUI | ❌ 服务器无桌面 | 高（行为等同官方客户端） | 需要 Xvfb 才勉强能跑，内存 1.2–1.5G |
| headless 客户端（NapCat Linux） | Linux QQ + Xvfb | ⚠️ 可以但吃内存 | 中高 | 已决定不用 |
| 纯协议重实现（Lagrange.Core） | 签名服务 qsign | ✅ 可以 | 低（签名稀缺、易掉线、封号风险高） | 仅适合测试 |
| 官方 Bot（QQ 开放平台） | 资质 + 审核 | ✅ 可以 | 高 | 只能被动回复、消息类型受限、不能主动推送 |

**结论**：服务器 2G 内存 + 无桌面，跑不了 SnowLuma。所以：

- 小号的**连接**仍然交给客户端托管（Windows 上第二个 SnowLuma 实例，或同一个实例的第二个账号）
- 服务端只负责**编排**：收到什么 → 想什么 → 说什么，然后通过 Driver 把话发出去

这不是退让，是正确分层：**登录是客户端的事，回复是服务端的事**。

## 二、分层

```
┌────────────── 客户端（Windows） ──────────────┐
│  SnowLuma-A（大号，readonly）  ──WS──┐        │
│  SnowLuma-B（小号，interactive）──WS──┤        │
│  微信桥                        ──HTTP─┤        │
└───────────────────────────────────────┼───────┘
                                        │
                        ┌───────────────▼────────────────┐
                        │  flash-hub-server                 │
                        │  inbound  ─► router ─► agent   │
                        │                    │           │
                        │                outbound 队列    │
                        │                    │           │
                        │              Driver registry   │
                        └────────────────────────────────┘
```

Driver 是服务端眼里唯一的"能发消息的东西"。它可以是：

- `OneBotHttpDriver`：HTTP 调 `{base}/send_private_msg`（当前 M5 已用，直连 SnowLuma 的 HTTP 端口）
- `OneBotWsDriver`：服务端作为 WS **客户端**连协议端（适合协议端在 NAT 后、只能主动连出的场景）
- `OfficialBotDriver`：QQ 开放平台 HTTP API（备用）

## 三、表结构（migrations/0003_chat.sql）

```sql
CREATE TABLE conversations (
  id            TEXT PRIMARY KEY,          -- platform:self_id:peer_kind:peer_id
  platform      TEXT NOT NULL,
  self_id       TEXT NOT NULL,
  peer_kind     TEXT NOT NULL,             -- private | group
  peer_id       TEXT NOT NULL,
  title         TEXT,
  state         TEXT NOT NULL DEFAULT '{}',-- 预留：当前话题、待确认操作
  msg_count     INTEGER NOT NULL DEFAULT 0,
  last_active_at INTEGER NOT NULL,
  created_at    INTEGER NOT NULL
);

CREATE TABLE chat_messages (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  conv_id     TEXT NOT NULL,
  direction   TEXT NOT NULL,               -- in | out
  external_id TEXT,
  sender_id   TEXT,
  sender_name TEXT,
  text        TEXT NOT NULL,
  segments    TEXT,                        -- 原始消息段 JSON
  created_at  INTEGER NOT NULL,
  UNIQUE(conv_id, direction, external_id)  -- 幂等：同一条不重复入档
);
CREATE INDEX idx_chat_conv ON chat_messages(conv_id, id DESC);

CREATE TABLE outbound (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  conv_id       TEXT NOT NULL,
  account       TEXT NOT NULL,             -- 用哪个小号发
  target_kind   TEXT NOT NULL,             -- private | group
  target_id     TEXT NOT NULL,
  text          TEXT NOT NULL,
  status        TEXT NOT NULL DEFAULT 'queued', -- queued|sending|sent|failed|dropped
  attempts      INTEGER NOT NULL DEFAULT 0,
  next_retry_at INTEGER NOT NULL DEFAULT 0,
  external_id   TEXT,
  error         TEXT,
  created_at    INTEGER NOT NULL,
  sent_at       INTEGER
);
CREATE INDEX idx_outbound_due ON outbound(status, next_retry_at);
```

不改动既有 `messages` 表：群消息入库仍然走 `messages`，问答会话独立成 `chat_messages`，互不污染。

## 四、Rust 模块

```
crates/core/src/chat/
  mod.rs        ChatEvent / Reply / 对外入口
  router.rs     该不该回：owner 私聊 / 群内被 @ / 白名单
  agent.rs      上下文装配 + LLM + 工具循环
  tools.rs      工具定义与执行
  outbound.rs   队列、重试、频控
  context.rs    会话窗口裁剪
crates/core/src/driver.rs   Driver trait + registry + 三种实现
```

### Driver trait

```rust
#[derive(Clone, Copy, PartialEq)]
pub enum Role { Readonly, Interactive }

pub enum Target { Private(u64), Group(u64) }

pub struct SendRequest {
    pub target: Target,
    pub text: String,
    pub reply_to: Option<String>,
}

pub struct SendReceipt { pub external_id: String, pub sent_at: i64 }

#[async_trait::async_trait]
pub trait Driver: Send + Sync {
    fn account(&self) -> &str;
    fn role(&self) -> Role;
    fn kind(&self) -> &'static str;     // onebot-http | onebot-ws | official
    fn online(&self) -> bool;
    fn last_seen(&self) -> Option<Instant>;
    async fn send(&self, req: SendRequest) -> anyhow::Result<SendReceipt>;
}

pub struct Drivers(RwLock<HashMap<String, Arc<dyn Driver>>>);
impl Drivers {
    pub fn interactive(&self) -> Option<Arc<dyn Driver>>;  // 推送与问答都从这里取
    pub fn upsert(&self, d: Arc<dyn Driver>);
    pub fn mark_seen(&self, account: &str);
}
```

**职责隔离落地**：`readonly` 的 driver 在 `send()` 里直接返回 `Err("readonly driver")`，同时 `Drivers::interactive()` 只返回 interactive 的实例——双保险。

### 现有代码怎么接

| 现在 | 改成 |
|---|---|
| `push.rs` 里直接 `OneBotHttp::new(cfg.onebot.small.http)` | `PushService` 持有 `Arc<Drivers>`，发送时 `drivers.interactive()` |
| `ingest.rs` 私聊分支 `Ignored("owner_chat")` | 改为交给 `chat::router`：owner 私聊 → 问答；其他私聊 → 忽略 |
| 群消息只入库 | 群消息先入库（照旧），若 `at_self` 再喂给 chat |

## 五、时序：一句话怎么走完全程

```
SnowLuma-B ──(private message from owner)──► /onebot/small
   │
   ├─ 归一化 ChatEvent { conv_id, text, msg_id }
   ├─ INSERT chat_messages(direction=in)   ← 幂等，重复不重复入档
   ├─ router: owner? 是 → 继续；否 → 丢弃
   ├─ context: 取最近 20 条 / 4000 token
   ├─ agent: LLM(tools) ──► tool_calls ──► 执行 ──► 再问 ──► 最多 3 轮 / 20s
   ├─ 产出 Reply，切分（>1500 字按段落）
   ├─ INSERT chat_messages(direction=out) + outbound(queued)
   └─ outbound worker: 频控通过 → driver.send() → sent / 退避重试
```

出站 worker 每 500ms 跑一次，取 `status='queued' AND next_retry_at<=now`，单批 20 条。

失败退避：2s → 8s → 30s，共 3 次，之后 `failed` 并在面板显示。

## 六、频控与风控

| 维度 | 限制 | 理由 |
|---|---|---|
| 单群 | 3 条/分 | 群内刷屏立刻被禁言 |
| 全局 | 10 条/分 | 新号高频发言是封号第一特征 |
| 单用户私聊 | 3 条/分 | 正常对话够用 |
| 养号期 | 前 24h 只读不回 | 新登录设备立即大量发言风险极高 |
| 主动发起 | 禁止 | 只回复，绝不主动私聊/加好友 |

另外：回复文本里做一次裁剪，遇到 `token`、`/etc/`、`api_key` 字样直接替换成 `[已省略]`。

## 七、多小号与账号选择

设置里允许多个 interactive 账号，`Drivers` 里按 `account` 索引：

- 推送：固定用 `push.account` 指定的小号
- 问答：用**收消息的那个**账号回复（避免 A 收到、B 回复造成的混乱）

## 八、落地顺序

| 步骤 | 内容 | 可验证 |
|---|---|---|
| M6.1 | 0003 迁移 + `Driver` trait + `OneBotHttpDriver` + `Drivers` 注册表 | 单测：readonly 拒发；registry 选到 interactive |
| M6.2 | 入站路由（owner 私聊 / 群 @）+ context + outbound 队列 | mock driver 回一条，队列状态 `queued→sent` |
| M6.3 | agent + 工具调用（search_messages / recent_important / toggle_source） | 问"今天有什么重要的"，能查到再回答 |
| M6.4 | 面板新增"对话"页（看会话、手动发一条、看失败原因） | 浏览器可见 |
| M6.5（可选） | `OfficialBotDriver` | 开放平台沙箱 |

## 九、需要你拍板的两件事

1. **小号在哪登**：
   - A. 客户端（Windows）第二个 SnowLuma 实例——稳，但电脑要开
   - B. 服务器装 Linux QQ + Xvfb——免开电脑，但要 1.2G 内存，2G 机器得先看 swap 撑不撑得住
2. **要不要上官方 Bot**：稳定合规，但只能被动回复、不能主动推送、需审核。适合作为"保底通知通道"，不适合做主力。

默认按 A 推进（与现有采集器同一套 supervisor，只是多一个账号配置）。
