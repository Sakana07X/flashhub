# 采集端转存（Q5）：relay

协议端（SnowLuma）直连服务端的反向 WS 有一个真实的丢消息窗口：服务端重启、网络抖动、
WSS 断线的那几秒里，OneBot 事件只推一次，错过就没了。`flash-hub-relay` 把这层接住：
事件先落本地 SQLite，再由后台任务带退避重发到 `POST /api/ingest`（服务端按
`external_id` + `message_id` 幂等，重发不会重复入库）。

## 拓扑

```
SnowLuma ──ws://127.0.0.1:6198/onebot/small──▶ relay ──outbox(SQLite)──▶ HTTPS /api/ingest ──▶ 服务端
                                              ▲                                  │
                                              └──wss://<server>/onebot/small──────┘  （动作/推送下行）
```

- **事件**：协议端 → relay → 本地队列 → 服务端，断网期间留队，恢复后按序补齐。
- **动作**：服务端推送 / 问答仍走反向 WS，只是中间多跳 relay；relay 原样透传
  `action` 帧与带 `echo` 的回执。
- 协议端发起的本地 action（如 `get_login_info`）由 relay 直接应答，不占上游连接。

## 配置（`relay.toml`）

| 键 | 说明 |
| --- | --- |
| `listen` | 本地监听，默认 `127.0.0.1:6198`（只绑本机，不对外） |
| `db` | 队列文件，相对路径按配置文件目录解析，例如 `relay.sqlite` |
| `server` | 服务端根地址，例如 `https://flashhub.example.com:18447` |
| `token` | 服务端 `x-collector-token`，内容等于服务端 `ingest.collector_token_file` 指向文件里的值 |
| `account` | 只接受这个账号路径，默认 `small` |
| `batch` | 单批转发条数，默认 20 |
| `poll_secs` | 空闲轮询间隔，默认 2 秒 |
| `upstream` | 服务端反向 WS 地址；**不填就只有入库、没有推送**。建议填 `wss://<server>/onebot/small` |

模板见 `crates/relay/relay.example.toml`。

## 运行

```powershell
cargo build --release -p flash-hub-relay
# 产物 target/release/flash-hub-relay.exe，配置放同目录或显式传参：
.\flash-hub-relay.exe D:\flashhub-relay\relay.toml
```

开机自启：把下面写进 `.cmd` 放进 `shell:startup`，或用任务计划程序（触发器=登录时，
「不管用户是否登录」不需要，relay 要跟 SnowLuma 同会话）：

```bat
@echo off
cd /d D:\flashhub-relay
start "" /min flash-hub-relay.exe relay.toml >> relay.log 2>&1
```

## 切流步骤

1. 服务端确认 `ingest.collector_token_file` 存在且非空；把值抄进 `relay.toml` 的 `token`。
2. 本机起 relay，确认 `GET http://127.0.0.1:6198/healthz` 返回 `{"ok":true,...}`。
3. SnowLuma 的反向 WS 地址改成 `ws://127.0.0.1:6198/onebot/small`（若客户端要求 access token，随便填，
   relay 只校验路径；本机回环不额外鉴权）。
4. 面板看来源是否还在更新；服务端 `/api/status` 的 `onebot.small` 应显示已连接（来自 relay 的上游连接）。
5. 回滚：把 SnowLuma 地址改回 `wss://<server>/onebot/small`，停掉 relay 即可。

## 验收（断网补投）

1. `/healthz` 记下 `forwarded`。
2. 断网（关 Wi-Fi 或防火墙拦 18447）后在群里发 10 条。
3. `/healthz`：`pending` 应为 10，`failed` 增长。
4. 恢复网络，等一个 `poll_secs` + 退避阶梯：`pending` 归零，`forwarded` +10。
5. 面板只看得到这 10 条各一次；SQL 校验：
   ```sql
   SELECT COUNT(*) FROM messages WHERE created_at > strftime('%s','now') - 600;
   ```

## 死信

重试 10 次（1s/5s/30s/5min 阶梯）仍失败的事件进 `state='dead'`，不再自动重发。
排查后手动重投：

```sql
UPDATE pending_ingest SET state='pending', attempts=0, next_at=0 WHERE state='dead';
```

队列上限 50MB / 7 天，超限从最旧开始淘汰（`outbox::evict`）。

## 限制

- relay 必须与协议端同机（回环 WS），单账号；多账号需要起多个实例、各用一份 db。
- 上游 WS 断开期间，服务端下发的动作会失败：推送侧 `retry+1>=3` 后置 `failed`，
  问答直接无响应。事件不受影响。
- 本地队列只存已归一化的 ingest 请求，不含媒体文件本体。
