# 采集端通用 OneBot v11 中继（Q5）：relay

任意标准 OneBot v11 协议端（如 NapCat、LLOneBot、Lagrange 等任意实现）直连服务端的 WS 存在丢消息窗口：服务端重启、网络抖动、WSS 断线的几秒里，OneBot 事件只推一次，错过就没了。`flash-hub-relay` 在采集端本地接住这层：事件先落本地 SQLite `outbox`，再由后台任务带退避重发到 `POST /api/ingest`（服务端按 `external_id` + `message_id` 幂等，重发不会重复入库）。

## 双传输模式

- **反向 WS（`reverse_ws`，默认）**：`relay` 监听本机回环地址（`listen`），同时开放 `/onebot/{account}` 与 `/` 两个接入路径（另保留 `/healthz`），等待协议端连入。
- **正向 WS（`forward_ws`）**：`relay` 主动以 `tokio_tungstenite` 连接协议端暴露的 `forward_url`（`ws://` 或 `wss://`，无路径时自动规范化补 `/` 如 `ws://host:port/?access_token=...`，10 秒握手超时，断线按 `1s → 30s` 指数退避重连）。
- **标准 `access_token` 鉴权**：若配置非空 `access_token`，`reverse_ws` 在 WS 升级前校验 `Authorization: Bearer <tok>` 请求头或 `?access_token=<tok>` 查询参数（不匹配返回 HTTP `401`）；`forward_ws` 主动连接时携带 `Authorization: Bearer <tok>` 请求头。日志会自动脱敏查询参数中的 `access_token=...`。

## 三模式严格边界

| 模式 | 入库队列（`outbox` → `/api/ingest`） | 上游 WS（推送 / 动作 / 机器人） | 关键防线 |
| --- | --- | --- | --- |
| `receive_only`（只收不发） | **开启** | **绝不连接** | 强行置 `use_for_push=false`、`bot_enabled=false`；拦截一切下行动作帧并累计 `blocked_sends` 与审计日志 |
| `bidirectional`（可收可发） | **开启** | **开启** | 握手附带 `x-onebot-relay-ingested: 1` 防服务端重复入库；支持下行动作、`echo` 回执与可选上行消息透传 |
| `send_only`（只发不收） | **绝不写入** | **开启** | 绝不写本地 `outbox` 或 `POST /api/ingest`；转发下行动作与 `echo`，`bot_enabled=true` 时实时透传消息事件触发机器人回复 |

### 拓扑示例

```text
标准 OneBot v11 协议端 ◀══(reverse_ws / forward_ws, 可选 access_token)══▶ relay
   │                                                                        │
   │  [receive_only / bidirectional]                                        ├──▶ outbox (SQLite) ──▶ HTTPS /api/ingest
   │  [bidirectional / send_only]                                           └──▶ wss://<server>/onebot/{account}
                                                                                 (附带 x-collector-token / x-onebot-*)
```

- **上游握手请求头（`bidirectional` / `send_only`）**：
  - `x-collector-token`：独立采集令牌（若有）；若 `token` 为空且 `bearer_token` 非空，则改发 `Authorization: Bearer <bearer_token>`
  - `x-onebot-mode`：`bidirectional` 或 `send_only`
  - `x-onebot-push`：`1` 或 `0`（由 `use_for_push` 决定）
  - `x-onebot-bot`：`1` 或 `0`（由 `bot_enabled` 决定）
  - `x-onebot-relay-ingested`：`1`（仅 `bidirectional` 附带）
- **本地动作应答**：协议端发起的本地 `action`（如 `get_login_info`）由 `relay` 直接应答，不占用上游连接。

## 配置（`relay.toml`）

| 键 | 说明 |
| --- | --- |
| `listen` | `reverse_ws` 本地监听地址，默认 `127.0.0.1:6198`（只绑本机，不对外）；`forward_ws` 模式下默认省略或设 `"none"` 时跳过本地 `/healthz` 端口绑定（多实例不撞端口），CLI 用户如需 `/healthz` 监控可显式设 `"127.0.0.1:0"` 或回环端口 |
| `db` | 本地队列文件，相对路径按配置文件目录解析，例如 `relay.sqlite` |
| `server` | 服务端根地址，例如 `https://flashhub.example.com:8443` |
| `token` | 服务端 `x-collector-token`，内容等于服务端 `ingest.collector_token_file` 指向文件里的值 |
| `bearer_token` | 可选用户会话令牌（内存传入或配置，默认 `None`）；当 `token` 为空时用于 `POST /api/ingest`、`POST /api/collector/heartbeat` 与上游 WS `/onebot/{account}` 的 `Authorization: Bearer <bearer_token>` 鉴权，日志与 `Debug` 输出严格脱敏 |
| `account` | 实例 / 账号路径标识，默认 `small`（兼容旧版：`big` 缺省映射为 `receive_only`，其余映射为 `bidirectional`） |
| `mode` | `receive_only` \| `bidirectional` \| `send_only`（兼容旧值 `readonly` / `interactive`） |
| `transport` | `reverse_ws`（默认）\| `forward_ws` |
| `forward_url` | `transport = "forward_ws"` 时必填，协议端 `ws://` 或 `wss://` 地址 |
| `access_token` | 标准 OneBot v11 鉴权令牌（可选） |
| `use_for_push` | 是否允许作为服务端主动推送通道（默认 `mode != receive_only`；`receive_only` 强制 `false`） |
| `bot_enabled` | 是否将收到消息实时透传服务端触发机器人回复（默认 `mode != receive_only`；`receive_only` 强制 `false`） |
| `batch` | 单批转发条数，默认 `20` |
| `poll_secs` | 空闲轮询间隔，默认 `2` 秒 |
| `upstream` | 可选服务端上游 WS 地址；`bidirectional` / `send_only` 未填时自动按 `server` 推导为 `ws(s)://<server>/onebot/{account}` |
| `heartbeat_name` | 可选采集器心跳名；非空且 `token` 或 `bearer_token` 非空时每 30 秒向 `/api/collector/heartbeat` 上报遥测（含 `mode`、`transport`、`client_connected`、`upstream_connected`、`self_id`、`blocked_sends`、`use_for_push`、`bot_enabled`） |

模板见 `crates/relay/relay.example.toml`。

## 运行

```powershell
cargo build --release -p flash-hub-relay
# 产物 target/release/flash-hub-relay.exe，配置放同目录或显式传参：
.\flash-hub-relay.exe .\relay.toml
```

## 验收（断网补投）

1. `/healthz` 记下 `forwarded`。
2. 断网（关 Wi-Fi 或防火墙拦 8443）后在群里发 10 条。
3. `/healthz`：`pending` 应为 10，`failed` 增长。
4. 恢复网络，等一个 `poll_secs` + 退避阶梯：`pending` 归零，`forwarded` +10。
5. 面板只看得到这 10 条各一次；SQL 校验：
   ```sql
   SELECT COUNT(*) FROM messages WHERE created_at > strftime('%s','now') - 600;
   ```

## 死信

重试 10 次（1s/5s/30s/5min 阶梯）仍失败的事件进 `state='dead'`，不再自动重发。排查后手动重投：

```sql
UPDATE pending_ingest SET state='pending', attempts=0, next_at=0 WHERE state='dead';
```

队列上限 50MB / 7 天，超限从最旧开始淘汰（`outbox::evict`）。

## 限制

- `reverse_ws` 建议与协议端同机（本机回环 WS）；多账号/多协议端可通过多实例（桌面端多实例托管或独立 `relay.toml` + 独立 `db`）并行接入。
- 上游 WS 断开期间，服务端下发的动作会失败：推送侧 `retry+1>=3` 后置 `failed`，问答直接无响应；`receive_only` 与 `bidirectional` 的本地事件入库不受影响。
- 本地队列只存已归一化的 ingest 请求，不含媒体文件本体。
