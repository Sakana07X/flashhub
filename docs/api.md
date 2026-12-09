# flashhub 接口文档

版本 0.2.10 · **本文以实现（`crates/server/src`）为准**。发现文档与代码不一致时，以代码为准并回来修正本文件。

最后同步：2026-12-13（初筛策略升级 `filter.mode` / `@所有人` / 附件与卡片放行；判定提示词注入真实群名与本地参考时间；新增判定追踪表 `message_judgements`、瞬态失败退避重试与历史回溯补判接口 `POST /api/important/backfill`）。

---

## 0. 通用约定

- 面板与 API 同源，路径前缀 `/api`；面板静态资源由 nginx 托管，`/api` 反代到 `127.0.0.1:8080`
- 时间戳统一 Unix 毫秒（整数）
- 请求与响应均为 `application/json; charset=utf-8`
- 列表接口 `limit` 默认 50，范围 1-200（越界按 200 截断）

### 0.1 两套鉴权与采集双轨放行

| 用途 | 请求头 | 中间件 |
|---|---|---|
| 面板（浏览器、CLI、脚本、已配对设备） | `Authorization: Bearer <panel-or-device-token>` | `api::require_token` |
| 采集端（`POST /api/ingest`、`POST /api/collector/heartbeat`） | `Authorization: Bearer <panel-or-device-token>` **或** `x-collector-token: <collector-token>` | `api::require_collector` |
| 健康检查、配对码认领 | 无 | 无 |

`panel-token` 来自 `/etc/flashhub/config.toml` 的 `server.token`（文件 640 root:flashhub）；已配对设备通过 `POST /api/pair/claim` 获取形如 `fh_dev_<64位十六进制>` 的设备令牌，两者均可通过 `api::require_token` 鉴权（主令牌持续向下兼容，不会因启用设备管理而失效）。

`api::require_collector` 与 `/onebot/{id}` 支持**双轨鉴权**（设备令牌强制最小权限，默认关闭采集）：
1. **已登录会话 Bearer 鉴权**：当请求携带 `Authorization: Bearer <token>` 时，校验主令牌或未吊销设备令牌：
   - 主令牌与显式授予 `can_collect = true` 的已配对设备令牌直接放行（**即使服务端未配置 `ingest.collector_token_file` 也放行**）；
   - `can_collect = false` 的普通面板设备令牌（如手机 Web / PWA 配对所得）**fail-closed 拒绝为 `403 FORBIDDEN`**（`code: "COLLECTOR_FORBIDDEN"`，绝不降级回退去试 `x-collector-token`）；
   - 令牌无效或已吊销返回 `401 UNAUTHORIZED`（`{"ok":false,"error":{"code":"UNAUTHORIZED","message":"采集鉴权令牌无效"}}`）；
2. **独立采集令牌**：未携带 `Authorization: Bearer` 时，校验 `x-collector-token`（常量时间比对 `ingest.collector_token_file`）；若服务端未配置采集令牌则返回 `503 SERVICE_UNAVAILABLE`（`code: "COLLECTOR_DISABLED"`），否则缺失或不匹配返回 `401 UNAUTHORIZED`。

> 优先级与安全提示：`Authorization: Bearer` 与 `X-Collector-Token` 同时存在时以 `Bearer` 为准。仅主令牌或显式授权 `can_collect = true` 的桌面端设备令牌具备采集上报与 OneBot WS 接入权限；手机/Web 默认配对出的设备仅限面板访问，设备遗失或不再使用时请在管理后台及时吊销。独立的 `collector-token` 仅可用于采集端上报与 OneBot WS 接入，拿 `collector-token` 调用面板读写接口（`require_token`）仍会被拒。

### 0.2 响应形状（写前端必须注意）

项目历史上有两种形状，**必须同时兼容**：

- 带 ok 的：成功 `{"ok":true,"items":[...]}`；失败 `{"ok":false,"error":{"code":"...","message":"..."}}`
- 不带 ok 的（早期接口）：`{"items":[...]}`

| 接口 | 是否带 ok |
|---|---|
| `/api/health` `/api/status` `/api/sources` `/api/messages` `/api/important` `/api/important/backfill` `/api/pushes` `/api/outbound` `/api/rules` `/api/collectors` `/api/collector/heartbeat` `/api/pair/code` `/api/pair/claim` `/api/devices` `/api/devices/{id}` `/api/update/status` `/api/update/config` `/api/update/check` `/api/update/apply` | 带 |
| `/api/personas` `/api/persona-folders` `/api/persona-bindings` `/api/settings` | **不带** |

`web/src/api.ts` 的统一判断是 `if (!res.ok || data?.ok === false)`，新增接口请统一带 ok。

### 0.3 错误码

| code | HTTP | 含义 |
|---|---|---|
| `UNAUTHORIZED` | 401 | 未带 token、token 错误、设备令牌已吊销或不匹配该接口的 token 类型 |
| `COLLECTOR_FORBIDDEN` | 403 | 设备令牌未授权桌面采集权限（`can_collect = false`）或试图自签/自授采集权限 |
| `VALIDATION` | 400 | 字段校验失败或请求体 JSON 非法（含 `POST /api/pair/claim`），`message` 是可展示的中文原因 |
| `OWNER_NOT_CONFIGURED` | 200 | 未配置管理员 / 推送接收 QQ 时 `POST /api/push/test` 的拒绝入队提示（`ok: false`，不写库） |
| `LLM_NOT_CONFIGURED` | 200 | 未配置任何 LLM API Key（面板覆盖与服务端密钥文件都没有，或尚未填写模型名）时 `POST /api/llm/test` / `POST /api/important/backfill` 的拒绝提示（`ok: false`，不发请求） |
| `BACKFILL_IN_PROGRESS` | 200 | `POST /api/important/backfill` 已有历史消息回溯扫描正在进行中（`ok: false`，单飞互斥保护） |
| `LLM_TEST_FAILED` | 200 | `POST /api/llm/test` 探测失败（上游非 2xx、超时、连接失败或响应不可解析），`message` 已脱敏且 ≤ 300 字符 |
| `LLM_MODELS_FAILED` | 200 | `POST /api/llm/models` 拉取模型目录失败（上游非 2xx、响应非 JSON、目录为空等），`message` 已脱敏且不外泄 `api_key` |
| `INVALID_CODE` | 400 | 配对码格式非法、不存在、已使用或已过期 |
| `UNSUPPORTED` | 400 | 当前运行环境未安装更新助手，不支持在线应用更新 |
| `NO_UPDATE` | 400 | 暂无可用更新或缺少对应的平台安装包资产 |
| `NOT_FOUND` | 404 | 资源不存在（如删除不存在的角色卡或设备） |
| `CONFLICT` | 409 | 服务端更新正在下载或应用中，禁止并发触发 |
| `RATE_LIMITED` | 429 | 请求过于频繁（如配对码认领失败次数触发全局限频） |
| `INTERNAL` | 500 | 数据库或上游（LLM / OneBot）失败 |
| `COLLECTOR_DISABLED` | 503 | 未携带 `Authorization: Bearer` 调用采集接口且服务端未配置 `ingest.collector_token_file` |

---

## 1. 公开接口

### GET /api/health

    200 {"ok":true,"version":"0.1.0","llm_enabled":false,"owner_configured":true,"uptime_s":2}

`llm_enabled` 反映**热配置**：`llm.base_url` 与 `llm.api_key` 都非空且能构造客户端才为 true。部署占位符（以 `__` 开头）一律视为未配置。

### POST /api/pair/claim

免认证接口：使用 6 位一次性配对码换取设备令牌，受全局滑动窗口限频保护（5 分钟内最多允许 15 次失败尝试）。

请求：

    Content-Type: application/json

    {"code":"123456","name":"My Phone"}

- `code`：必填，6 位数字配对码（服务端会做 `trim()`）
- `name`：可选，设备名称；控制字符与多余空白折叠为单个空格后截断至 ≤ 64 字符；缺省或为空时回退为创建配对码时指定的预设名，再否则为 `"未命名设备"`
- 请求体必须是合法 JSON 对象且带 `code` 字段；空请求体、非法 JSON 与缺字段统一返回 `400 VALIDATION`，且**不计入**失败尝试次数（连续 15 次无效 `code` 仍会触发 429 限频）

响应：

    200 {"ok":true,"id":"dev_0123456789abcdef","name":"My Phone","token":"fh_dev_<64位十六进制>","created_at":1764899999000,"can_collect":false}

- `token` 为 `fh_dev_` 前缀加 32 字节（64 字符）小写十六进制随机令牌，**明文仅此一次返回**；服务端数据库只存 SHA-256 hex 哈希（`token_hash`）
- `can_collect` 继承自配对码创建时的服务端授权（认领请求即使夹带该字段也会被服务端忽略）
- 配对码为单次消费，事务内原子核销并立即失效

错误响应：

- `400 INVALID_CODE`：`{"ok":false,"error":{"code":"INVALID_CODE","message":"配对码无效或已过期"}}`
- `400 VALIDATION`：`{"ok":false,"error":{"code":"VALIDATION","message":"请求体 JSON 格式非法"}}`（空请求体、非法 JSON 或缺 `code` 字段）
- `429 RATE_LIMITED`：`{"ok":false,"error":{"code":"RATE_LIMITED","message":"尝试过于频繁，请稍后再试"}}`

---

## 2. 入站

### 2.1 OneBot v11（WebSocket，服务端）

本服务是 WS **服务端**，协议端主动连入通用端点 `/onebot/{id}`（`id` 须匹配 `^[a-zA-Z0-9_-]{1,32}$`）：

    ws://127.0.0.1:6199/onebot/small       静态兼容小号（默认 bidirectional）
    ws://127.0.0.1:6199/onebot/big         静态兼容大号（硬锁定 receive_only）
    ws://127.0.0.1:6199/onebot/<id>        通用动态实例（默认 receive_only）

- 鉴权（静态账号与动态实例权限边界，支持双轨鉴权与最小权限）：
  - 静态 `small` / `big`：若在 `config.toml` 配置了 `access_token`，支持以下任一凭据（未带有效凭据返回 `401 UNAUTHORIZED`）：
    - `Authorization: Bearer <access_token>` 或 `?access_token=<access_token>`（匹配该账号的 `onebot.{small,big}.access_token`）；
    - `x-collector-token: <collector-token>`（匹配 `ingest.collector_token_file`，仅在未携带 `Authorization: Bearer` 时生效）；
    - `Authorization: Bearer <panel-or-collector-device-token>`（匹配主令牌或未吊销且 `can_collect = true` 的已配对设备令牌；仅接受请求头，不接受 URL 查询参数；若为 `can_collect = false` 的设备令牌则返回 `403 COLLECTOR_FORBIDDEN`）；
    - 若未配置 `access_token`，默认仅面向本机回环监听（`onebot.ws_bind`），但若显式携带 `Authorization: Bearer <token>` 仍会执行同口径校验（`can_collect = false` 拒绝为 `403`）；**建议生产环境为静态账号显式配置 `access_token`**；
  - 动态实例（非 `small` / `big`）：支持以下任一凭据（未带有效凭据返回 `401 UNAUTHORIZED`）：
    - `x-collector-token: <collector-token>` 或 `Authorization: Bearer <collector-token>`（匹配服务端 `ingest.collector_token_file`）；
    - `Authorization: Bearer <panel-or-collector-device-token>`（匹配主令牌或未吊销且 `can_collect = true` 的已配对设备令牌；**即使服务端未配置 `collector_token` 也可直连**；`can_collect = false` 设备令牌一律返回 `403 COLLECTOR_FORBIDDEN`）；
    - 动态实例默认安全模式为 `receive_only`，仅当显式声明可发送模式且通过鉴权后才可激活发送/推送能力；
  - **只读硬锁定独立于鉴权方式**：`big` 及 `readonly` / `receive_only` 账号即便使用主令牌连入也同样锁定 `receive_only`，绝不提权发送；
- 连接参数（请求头优先，查询参数 `?mode=&push=&bot=&relay_ingested=` 回退）：
  - `x-onebot-mode`：`receive_only`（只收不发，兼容 `readonly`）/ `bidirectional`（可收可发，兼容 `interactive`）/ `send_only`（只发不收）；动态实例缺省 `receive_only`，静态 `small` 缺省 `bidirectional`；
  - `x-onebot-push`：布尔值（默认 `mode.can_send()`），是否参与重要消息推送路由；
  - `x-onebot-bot`：布尔值（默认 `mode.can_send()`），是否启用该实例的机器人触发；
  - `x-onebot-relay-ingested`：布尔值（默认 `false`），设为 `1` / `true` 时表示普通消息已由上游采集器经 `POST /api/ingest` 入库，本连接跳过 `ingest`（仅运行机器人引擎）以避免重复入库；
  - **静态只读锁定**：`big` 及 `config.toml` 中声明为 `readonly` / `receive_only` 的账号在服务端硬锁定 `mode=receive_only`、`use_for_push=false`、`bot_enabled=false`，忽略任何提权请求头或查询参数；
- 接收 `post_type` = message / notice / meta_event；携带 `echo` 的响应自动交付当前实例 `WsSink`；
- 幂等与分流：`message_id` 唯一，重复投递不重复入库；`send_only` 实例硬跳过入库；**被机器人引擎（`bot::route`）命中的指令/问答消息会跳过 `ingest`（避免控制指令或提问污染 `messages` 表并误触重要推送）**，其余消息在 `!relay_ingested && mode.can_ingest()` 时才走 `ingest` → 规则过滤 → 聚合 → LLM 判定；
- 机器人回复统一经由**收到该消息的同一个实例**反向 WS 发送并写入 `outbound` 审计表；推送优先路由至在线且启用推送的可发送实例（`Sender::Registry` 经在线 WS 发送失败且显式配置 `send = "http"` 回退时，记录 warn 后自动回退 HTTP 发送）。

### 2.2 POST /api/ingest（采集端）

请求（支持 `Authorization: Bearer <panel-or-device-token>` 或 `x-collector-token: <collector-token>`）：

    Authorization: Bearer <panel-or-device-token>
    # 或 x-collector-token: <collector-token>
    Content-Type: application/json

    {
      "platform": "wechat",
      "scope": "group",
      "external_id": "12345678@chatroom",
      "name": "实验室群",
      "messages": [
        {
          "message_id": "8812345678",
          "sender_id": "wxid_abc",
          "sender_name": "张三",
          "text": "明天10点实验室集合，带报名表",
          "ts": 1764899999000,
          "segments": [{"type": "text", "data": {"text": "..."}}],
          "self_id": "wxid_owner"
        }
      ]
    }

- `scope` 仅接受 `group` / `private`，其他值返回 `400 VALIDATION`
- `external_id` 不能为空；私聊时会内部改写成 `private:<external_id>` 作为会话键
- `platform` 去空白并转小写后校验：支持 `qq` 与 `wechat`，也接受 `[a-z0-9_-]{1,24}` 形式的自定义采集端标识；缺省 `qq`，非法返回 `400 VALIDATION`
- `messages` 单批条数不得超过 `ingest.max_batch`（配置默认 200，服务端至少按 1 计），超限整批不入库并返回 `400 VALIDATION`
- `self_id` 取第一条消息的，缺省 `collector`
- 新入库消息会继续进入**规则过滤 → 窗口聚合 → LLM 重要性判定与推送**管线（与 OneBot 反向 WS 入站路径一致）；窗口到期（含同会话新消息触发的提前落批）的批次一定会进入判定与推送，不会被丢弃；`pending` / `ignored` 来源、以及因 `message_id` 重复被跳过的消息不会重复触发过滤、聚合与推送

响应：

    200 {"ok":true,"accepted":3,"duplicated":1,"pending_source":false,"ignored":false,"filtered_passed":2,"filtered_rejected":1}

| 字段 | 含义 |
|---|---|
| `accepted` | 真正入库条数 |
| `duplicated` | 因 message_id 已存在被跳过 |
| `pending_source` | 来源未确认，本条只更新预览未入库 |
| `ignored` | 来源被标记 ignored，直接丢弃 |
| `filtered_passed` | 本批新入库消息中通过规则过滤并进入聚合窗口的条数 |
| `filtered_rejected` | 本批新入库消息中被规则过滤拒绝的条数 |

校验失败（`scope` / `platform` / `external_id` / 批量超限）统一返回 `400` 与统一错误信封：

    400 {"ok":false,"error":{"code":"VALIDATION","message":"..."}}

鉴权失败返回 `401 UNAUTHORIZED`；携带无采集权限的设备令牌（`can_collect = false`）返回 `403 COLLECTOR_FORBIDDEN`（即使同时携带有效 `x-collector-token` 亦拒绝）；未携带 `Authorization: Bearer` 且服务端未配置 `ingest.collector_token_file` 时返回 `503 COLLECTOR_DISABLED`。

### 2.3 POST /api/collector/heartbeat（采集端心跳）

上报采集端存活心跳与元信息（按 `name` 幂等 UPSERT），用于面板实时感知各采集端在线状态。

请求（支持 `Authorization: Bearer <panel-or-device-token>` 或 `x-collector-token: <collector-token>`）：

    Authorization: Bearer <panel-or-device-token>
    # 或 x-collector-token: <collector-token>
    Content-Type: application/json

    {
      "name": "win-wechat-01",
      "platform": "wechat",
      "version": "0.2.0",
      "status": "online",
      "meta": { "queue": 0 }
    }

- `name`：必填，trim 后非空、≤ 64 字符、不含控制字符
- `platform`：必填，trim 后非空、≤ 32 字符、不含控制字符
- `version`：可选，trim 后 ≤ 32 字符、不含控制字符
- `status`：可选，默认 `"online"`，仅允许 `"online"` / `"degraded"` / `"offline"`
- `meta`：可选 JSON 值，序列化后 ≤ 16384 字节

响应：

    200 {"ok":true,"name":"win-wechat-01","last_seen":1764899999000}

校验失败或非法 JSON 返回 `400 VALIDATION`。鉴权语义与 `POST /api/ingest` 相同：令牌无效返回 `401 UNAUTHORIZED`；无采集权限设备令牌返回 `403 COLLECTOR_FORBIDDEN`；未携带 `Authorization: Bearer` 且未配置 `ingest.collector_token_file` 时返回 `503 COLLECTOR_DISABLED`。

---

## 3. 面板读接口

全部需要 `Authorization: Bearer <panel-token>`。

### GET /api/status

    200 {"ok":true,"version":"0.2.10",
         "auth":{"kind":"master","device_id":null,"can_collect":true},
         "messages":0,"important":0,"pending_push":0,
         "pending_sources":0,"rules":0,
         "filter":{"passed":0,"rejected":0},
         "aggregate":{"pending_windows":0,"batches":0},
         "llm":{"enabled":false,"judged":0,"important":0,"failed":0,
                "last_error":null,"last_error_at":null},
         "onebot":{"small":"online","big":"offline","instances":[
           {"id":"small","mode":"bidirectional","connected":true,"self_id":"200000000",
            "can_send":true,"use_for_push":true,"bot_enabled":true,"connected_at":1796670000000}
         ]},
         "collectors":[]}

`auth` 反映当前调用方凭证的权限上下文：`kind` 为 `"master"` 或 `"device"`，`device_id` 在设备令牌访问时为 `"dev_..."`（主令牌为 `null`），`can_collect` 表示是否具备桌面采集与 OneBot WS 接入权限；`onebot.small` / `onebot.big` 取值 `online` / `offline`；`onebot.instances` 实时列出全部在线 OneBot v11 实例快照（含 `id`、`mode`、`connected`、`self_id`、`can_send`、`use_for_push`、`bot_enabled`、`connected_at`）；`collectors` 与 `GET /api/collectors` 返回格式一致。

`llm.last_error` / `llm.last_error_at` 透出最近一次 LLM 判定失败的原因与时间戳（Unix 毫秒）：

- 判定失败时写入 `last_error`（已脱敏：抹掉 API Key 与 `Bearer` 令牌、压缩换行、按字符截断到 300 字符以内）并把 `last_error_at` 置为当前毫秒时间；
- **下一次判定成功后两者一起清空为 `null`**，面板据此区分「历史报错」与「当前仍失败」；
- 从未失败过或已恢复时均为 `null`；该字段只描述判定链路，不表示 `POST /api/llm/test` 的结果。

### GET /api/sources

    {"ok":true,"items":[{"id":1,"platform":"qq","scope":"group","external_id":"555001",
      "name":"实验室群","status":"pending","last_seen_at":1764899999000,
      "message_count":0,"preview":"明天10点实验室集合"}]}

`status` = `pending`（新发现待确认）/ `enabled`（入库）/ `ignored`（丢弃）。

### PATCH /api/sources/{id}

    请求 {"status":"enabled"}   或  {"name":"实验室群"}
    200  {"ok":true,"id":1,"status":"enabled"}

`status` 只接受 `enabled` / `ignored` / `pending`。来源从 pending 改 enabled 后，后续消息才入库。

### GET /api/messages

查询参数：`source`（来源 external_id）、`q`（全文，长度 <3 字符自动回退 LIKE）、`before`（游标 ts）、`limit`

    {"ok":true,"items":[{"id":9,"platform":"qq","group_id":"555001","group_name":"实验室群",
      "sender_id":"10001","sender_name":"李四","message_id":"-123",
      "text":"明天10点实验室集合","ts":1764899999000}],"next_before":1764899999000}

### GET /api/important

查询参数（全部可选）：

- `category`：按精确分类筛选
- `source`：按 `group_id` 筛选
- `q`：子串搜索（匹配 `summary`、`action`、`text`）
- `handled`：`"0"` 仅未处理、`"1"` 仅已处理、`"all"` 或省略表示全部
- `has_deadline`：`"1"` 或 `"true"` 时仅返回非空 `deadline` 记录
- `before`：游标（返回 `id < before` 的记录）
- `limit`：默认 50，范围 1–200

按 `created_at DESC, id DESC` 排序。`categories` 为当前配置的分类与历史已入库非空分类的去重并集；`counts.with_deadline` 与 `counts.by_category` 统计未处理（`handled = 0`）记录，`by_category` 保证包含 `categories` 中的每个键。

    {"ok":true,
     "items":[{"id":1,"message_id":9,"score":0.86,"category":"通知",
       "summary":"明天10点实验室集合，需带报名表","action":"带报名表","deadline":"2026-12-05T10:00",
       "notified":false,"handled":false,"handled_at":null,"created_at":1764899999000,
       "text":"...","group_id":"555001","group_name":"实验室群","sender_name":"李四","ts":1764899999000}],
     "next_before":1,
     "categories":["通知","作业","考试","活动","其他"],
     "counts":{"total":1,"unhandled":1,"with_deadline":1,"by_category":{"通知":1,"作业":0,"考试":0,"活动":0,"其他":0}}}

### GET /api/collectors

返回已注册采集端列表及在线态（按 `last_seen DESC, name ASC` 排序）。`online` 在 `status != "offline"` 且距今 `<= 90000` 毫秒时为 `true`，超时自动判为 `false`。

    {"ok":true,"items":[{"id":1,"name":"win-wechat-01","platform":"wechat","version":"0.2.0",
      "status":"online","online":true,"last_seen":1764899999000,"meta":{"queue":0}}]}

### GET /api/pushes

    {"ok":true,"items":[{"id":1,"kind":"push","payload":{"summary":"..."},"status":"pending",
      "retry":0,"created_at":1764899999000,"sent_at":null}]}

`status` = `pending` / `sent` / `failed`；`retry` 最多 3 次后置 failed。

### GET /api/outbound（最近发送审计，Q2）

    {"ok":true,"items":[{"id":5,"kind":"qa","target":"private:10001",
      "text":"回复内容","status":"sent","error":null,"created_at":1764899999000}]}

固定返回最近 50 条。`kind` = `push`（重要推送）/ `qa`（问答回复）；`status` = `sent` / `failed`，失败时 `error` 为 OneBot 返回的原文。

### GET /api/rules

    {"ok":true,"items":[{"id":1,"kind":"keyword","pattern":"实验室","action":"include",
      "priority":10,"enabled":1}]}

### GET /api/personas

    {"items":[{"persona_id":"default","name":"默认","system_prompt":"You are a helpful and friendly assistant.",
      "begin_dialogs":[],"tools":null,"skills":null,"custom_error_message":null,
      "folder_id":null,"sort_order":0,"created_at":1796363298,"updated_at":1796363298}]}

注意：`created_at` / `updated_at` 是 **Unix 秒**（历史遗留），其余接口是毫秒。

### GET /api/persona-folders

    {"items":[{"folder_id":"...","name":"学习","parent_id":null,"description":null,"sort_order":0}]}

### GET /api/persona-bindings

    {"items":[{"id":1,"persona_id":"study","scope":"group","target":"555001","priority":0}]}

### GET /api/settings

    {"ok":true,"owner_qq":"10******00","owner_qq_source":"file","api_key_set":true,
     "api_key_source":"file","api_key_file_set":true,
     "categories":["通知","作业","考试","活动","其他"],
     "editable":{"filter.min_length":"8","push.max_per_minute":"6"},
     "llm":{"base_url":"","text_model":"","vision_model":null,"enabled":false},
     "push":{"max_per_minute":6,"quiet_hours":["23:00-07:00"],"important_threshold":0.6},
     "filter":{"mode":"smart","min_length":8,"keywords":["通知","截止"],"group_allow":[]},
     "bot":{"enabled":true,"builtin_commands":true,"llm_qa":true,"allow_private":true,
            "allow_group":true,"send_only_allow_group":false,"group_require_at_or_prefix":true,
            "owner_only":true,"command_prefix":"/"},
     "qa":{"context_rounds":8}}

- `owner_qq` 脱敏显示（前 2 后 2）；未配置时返回空串 `""`
- `owner_qq_source` 表示管理员 QQ 的来源：`panel`（面板覆盖 `owner.qq`）/ `file`（`config.toml` 的 `[owner] qq`）/ `none`（都未配置）。配置文件允许省略 `[owner]` 或写 `qq = ""`，占位值（`__OWNER_QQ__`、`placeholder` 等）与空串同样按未配置处理
- `api_key_set` 只表示有没有 key，**从不回传明文**
- `api_key_source` 表示当前生效的密钥来源：`panel`（面板覆盖 `llm.api_key`）/ `file`（服务端 `llm.api_key_file`）/ `none`（都未配置）
- `api_key_file_set` 表示服务端密钥文件是否提供了**有效非占位密钥**；面板可据此区分「清除面板密钥后回退到服务端文件」与「清除面板密钥后停用大模型」
- 空串、`__XXX__` 形式的部署占位、`<...>` 包裹的模板值，以及 `placeholder` / `replace_me` / `changeme` / `your_api_key` / `todo` / `none` / `null` / `dummy` / `example` / `sk-xxx` 等常见占位词（忽略大小写、整值比较）一律视为**未配置**，不会计入 `api_key_set` 与 `api_key_source`
- `editable` 是当前生效的面板覆盖项（存 `settings` 表），值为脱敏后的字符串
- `categories` 是当前生效的重要消息分类维度列表（未覆盖时为默认 5 类）
- `push.quiet_hours` 是区间字符串数组，每项 `HH:MM-HH:MM`
- `filter.mode` 取值 `"smart"`（默认，已启用来源达最短字数自动进聚合交由 LLM 语义判定）或 `"strict"`（仅放行显式命中关键词/@/附件等规则的消息）

---

## 4. 面板写接口

### PUT /api/settings

请求体字段全部可选，只提交要改的（`SettingsPatch`）：

    {
      "owner_qq": "10001",
      "llm_base_url": "https://api.example.com/v1",
      "llm_text_model": "gpt-4o-mini",
      "llm_vision_model": "gpt-4o-mini",
      "llm_api_key": "sk-...",
      "llm_categories": ["通知", "作业", "考试", "活动", "其他"],
      "push_max_per_minute": 6,
      "push_quiet_hours": ["23:00-07:00"],
      "push_important_threshold": 0.6,
      "filter_mode": "smart",
      "filter_min_length": 8,
      "filter_keywords": ["通知", "截止"],
      "bot_enabled": true,
      "bot_builtin_commands": true,
      "bot_llm_qa": true,
      "bot_allow_private": true,
      "bot_allow_group": true,
      "bot_send_only_allow_group": false,
      "bot_group_require_at_or_prefix": true,
      "bot_owner_only": true,
      "bot_command_prefix": "/"
    }

校验（失败返回 400 VALIDATION，中文原因）：

| 字段 | 规则 |
|---|---|
| `owner_qq` | 空=清除；否则 5-12 位纯数字 |
| `llm_base_url` | 空=清除；否则必须以 `http://` 或 `https://` 开头（自动去尾部斜杠） |
| `llm_categories` | 最多 20 项；单项 trim 后 ≤ 16 字符且不含控制字符；去空去重后逗号拼接写入；空数组 `[]` 表示清除覆盖、恢复默认 5 类 |
| `push_max_per_minute` | 1-60 |
| `push_quiet_hours` | 每项必须是 `HH:MM-HH:MM`，可多项；空数组=清除 |
| `push_important_threshold` | 0-1 |
| `filter_mode` | 仅接受 `"smart"` 或 `"strict"`（忽略大小写与首尾空白），非法返回 `400 VALIDATION` |
| `filter_min_length` | ≤2000 |
| `filter_keywords` | 去空去重后逗号拼接 |
| `bot_enabled` / `bot_builtin_commands` / `bot_llm_qa` / `bot_allow_private` / `bot_allow_group` / `bot_send_only_allow_group` / `bot_group_require_at_or_prefix` / `bot_owner_only` | 布尔值，写入 `bot.*` 覆盖项并即时热生效；`bot_owner_only = false` 时非管理员仅能进行纯对话与私聊 `/reset`，数据库工具与敏感指令仍强制仅管理员可用 |
| `bot_command_prefix` | 长度 1-4 字符，不能包含任何空白或控制字符 |

响应：

    200 {"ok":true,"saved":["push.max_per_minute","filter.min_length"],
         "warning":null,"editable":{"filter.min_length":"6"},
         "api_key_source":"panel","api_key_file_set":false,"owner_qq_source":"panel"}

- 空字符串表示**删除覆盖项、回落到 config.toml**
- 写库后立即重建热配置并热替换推送服务，**不需要重启进程**
- `warning` 非空表示配置已存但构造 LLM 客户端失败（例如 key 无效），此时 `llm.enabled` 仍为 false
- 响应同时回吐 `api_key_source` / `api_key_file_set` / `owner_qq_source` 三个来源字段（取值与 `GET /api/settings` 完全一致），面板保存后可直接刷新「已配置 / 回退服务端文件 / 未配置」状态，无需再发一次 GET

### POST /api/push/test

入队一条测试推送，走完整出站链路（频控 → 静默时段 → 发送 → 回执）。

请求（可选，缺省用内置测试文案）：

    {"text": "测试推送：看到这条说明整条出站链路是通的"}

成功：

    200 {"ok":true,"id":12}

未配置管理员 / 推送接收 QQ 时**不入队**，直接返回：

    200 {"ok":false,"error":{"code":"OWNER_NOT_CONFIGURED",
         "message":"尚未配置管理员 / 推送接收 QQ，请先在 QQ 机器人页填写并保存后再测试推送"}}

- 该分支不会写入 `pushes` 表，避免前端把空账号的测试推送误显示为「已入队」
- 管理员 QQ 未配置时推送轮询同样整轮跳过（不消耗 retry、不产生失败出站记录），在面板填入有效 QQ 并保存后立刻恢复消费

### POST /api/llm/test

一键测试 LLM 端点连通性：用一条最小探测请求打 `{base_url}/chat/completions`，把延迟与模型回包预览直接回给面板，不必等真实批次判定失败才发现配置有问题。

鉴权：**须携带有效面板或设备 Bearer 令牌**（`Authorization: Bearer <panel-or-device-token>`），缺失或无效一律返回 `401 UNAUTHORIZED`。

请求（三个字段**全部可选**，允许直接发空对象 `{}`）：

    {"base_url": "https://api.example.com/v1", "model": "gpt-4o-mini", "api_key": "sk-..."}

解析顺序：

- `base_url`：入参非空 trim 优先，否则回退当前热配置 `llm.base_url`；必须 `http://` 或 `https://` 且含有效主机名，**且不得内嵌 `user:pass@` 凭据**（`https://user:secret@example.com/v1` 直接判 `VALIDATION`，避免凭据随地址进入日志与错误响应），否则 `VALIDATION`
- `model`：入参非空 trim 优先，否则回退热配置 `llm.text_model`；为空返回 `VALIDATION`
- `api_key`：入参提供且非空时先用与服务端保存一致的占位词清洗，命中占位词（`placeholder` / `<api-key>` / `__LLM_API_KEY__` 等）返回 `VALIDATION`；未提供则回退内存中已生效的密钥；仍无可用密钥返回 `LLM_NOT_CONFIGURED`

探测请求只保留最小必需字段：`{"model": <model>, "messages": [{"role":"user","content":"Reply with OK."}]}`——**刻意既不发送 `temperature` 也不发送 `max_tokens`**：新版推理模型不接受自定义温度，部分模型还会把 `max_tokens` 判为 `Unsupported parameter`，带上会让连通性测试误报失败。客户端超时 `15s`，`User-Agent` 如实声明为 `FlashHub/<版本号>`。

发往 OpenCode（`opencode.ai` 及其子域）的请求会自动附带官方要求的 `x-opencode-session: flashhub-probe`，其它端点绝不发送该头；会话 ID 只由 SHA-256 摘要生成，请求头里不会出现群号、群名或用户名。

成功：

    200 {"ok":true,"model":"gpt-4o-mini","latency_ms":412,"reply_preview":"pong"}

- `reply_preview` 取 `choices[0].message.content` 的修剪后文本，最多 80 字符

失败：

    200 {"ok":false,"model":"gpt-4o-mini","latency_ms":388,
         "error":{"code":"LLM_TEST_FAILED","message":"LLM 返回 400 Bad Request: {\"error\":{\"message\":\"model_not_found\"}}"}}

    200 {"ok":false,"error":{"code":"LLM_NOT_CONFIGURED",
         "message":"尚未配置 LLM API Key，请先填写后再测试"}}

    200 {"ok":false,"error":{"code":"VALIDATION","message":"模型地址不允许内嵌用户名或密码"}}

- **始终 HTTP 200 + `ok` 字段**，与 `POST /api/push/test` 契约一致；上游非 2xx 不会变成 5xx
- 缺少或无效的 Bearer 令牌不套用这条契约，直接按面板接口统一返回 `401 UNAUTHORIZED`
- `error.message` 经统一脱敏：抹掉 API Key 与 `Bearer` 令牌、压缩换行、按字符截断 ≤ 300 字符（UTF-8 安全），**响应体绝不包含明文 `api_key`**
- 该接口只做连通性与鉴权验证，不写库、不改热配置、不影响 `GET /api/status` 的 `llm.last_error`

### POST /api/llm/models

拉取端点的模型目录，并把能解析到的能力、上下限与推荐模型一并回给面板，用于「获取模型」一键填充。

鉴权：**须携带有效面板或设备 Bearer 令牌**（`Authorization: Bearer <panel-or-device-token>`），缺失或无效一律返回 `401 UNAUTHORIZED`。

请求（两个字段**全部可选**，允许直接发空对象 `{}`）：

    {"base_url": "https://api.example.com/v1", "api_key": "sk-..."}

- `base_url`：入参非空 trim 优先，否则回退当前热配置 `llm.base_url`；必须 `http://` 或 `https://` 且含有效主机名，**且不得内嵌 `user:pass@` 凭据**，否则 `VALIDATION`
- `api_key`：入参提供且非空时先经与服务端保存一致的占位词清洗（命中 `placeholder` / `<api-key>` / `__LLM_API_KEY__` 等返回 `VALIDATION`）；未提供则回退内存中已生效的密钥；**仍为空也继续请求**，以支持无需鉴权的公开目录与本地 Ollama

请求为 `GET {base_url}/models`，携带 `User-Agent: FlashHub/<版本号>`；仅当拿到非空 `api_key` 时才附带 `Authorization: Bearer`。超时 `15s`。

成功：

    200 {"ok":true,
         "source_url":"https://api.example.com/v1/models",
         "provider":"openai-compatible",
         "opencode_compat":false,
         "total":3,
         "recommended":{"text_model":"vendor-v4.1-flash","vision_model":"vendor-v4.1-flash"},
         "models":[{"id":"vendor-v4.1-flash","name":"Vendor V4.1 Flash","owned_by":null,
                    "kind":"chat","description":null,"context_limit":1000000,"output_limit":65536,
                    "featured":true,"zdr":false,
                    "capabilities":{"vision":true,"tools":true,"reasoning":true,
                                    "structured_output":true,"audio":false,"video":false,"pdf":false,
                                    "temperature":true,"input_modalities":["text","image"],
                                    "source":"metadata"}}]}

- `provider` 取值 `opencode-go`（`opencode.ai` 且路径含 `go` 段）/ `opencode`（`opencode.ai` 其它路径）/ `openai-compatible`（其余端点）
- `kind` 取值 `chat` / `embedding` / `decision` / `image` / `audio` / `other`；排序为 `chat` 优先 → `featured` 优先 → `id` 字母序
- `capabilities.source` 为 `metadata`（服务端显式元数据）或 `inferred`（端点只给了最小 OpenAI 列表，按模型 ID 保守推断；判断不出的能力一律为 `null`）
- 兼容 `{"data":[...]}`（OpenAI / OpenCode / OpenRouter / OneAPI 等多家 OpenAI 兼容网关）、`{"models":[...]}`（Ollama / 自定义网关）与顶层数组三种形态，按 `id` 去重且最多返回 500 条
- 解析来源包括 OpenCode / models.dev 的 `type` / `modalities.input` / `capabilities.*` / `limit.*` / `go.featured` / `go.zdr`，以及 OpenRouter 的 `architecture.input_modalities` / `supported_parameters` / `context_length` / `top_provider.max_completion_tokens`
- `recommended` 只从 `chat` 中挑选：`text_model` 优先 `featured` 且命中 `flash` / `mini` / `chat` / `haiku` 的轻量模型；`vision_model` 只考虑 `capabilities.vision = true` 的 `chat`

失败：

    200 {"ok":false,"error":{"code":"VALIDATION","message":"模型地址不允许内嵌用户名或密码"}}

    200 {"ok":false,"error":{"code":"LLM_MODELS_FAILED","message":"模型目录返回 500 Internal Server Error: {...}"}}

- 同样**始终 HTTP 200 + `ok` 字段**，`error.message` 统一脱敏（抹 API Key 与 `Bearer` 令牌、压缩换行、按字符截断 ≤ 300 字符），响应体绝不包含明文 `api_key`
- 缺少或无效的 Bearer 令牌不套用这条契约，直接按面板接口统一返回 `401 UNAUTHORIZED`
- OpenCode Go 的 `/zen/go`、`/inference/go` 前缀不保证挂 `/models`：首请求 404 时自动回退请求 `https://opencode.ai/inference/go/v1/models`，`source_url` 回吐实际命中的地址

### PATCH /api/important/{id}

更新单条重要消息的处理状态。

请求：

    {"handled": true}

响应：

    200 {"ok":true,"id":1,"handled":true,"handled_at":1764899999000}

- `handled=false` 时服务端将 `handled_at` 置为 `null`
- 非法 JSON 或缺少 `handled` 字段返回 `400 VALIDATION`
- 记录不存在返回 `404 NOT_FOUND`

### POST /api/important/backfill

扫描近期已入库但尚未经 LLM 判定的历史消息（仅限 `sources.status = 'enabled'`），按当前初筛规则与聚合窗口分批送 LLM 补判，将命中阈值的重要消息写入 `important`（`notified = false`，**不入推送队列**），同时在 `message_judgements` 中记录所有成功判定的消息 ID 以保证幂等。

鉴权：**须携带有效面板或设备 Bearer 令牌**（`Authorization: Bearer <panel-or-device-token>`），缺失或无效返回 `401 UNAUTHORIZED`。

请求（字段全部可选，允许空对象 `{}` 或空请求体）：

    {"hours": 72, "limit": 100}

- `hours`：可选整数，回溯时间窗口（小时），默认 `72`，允许范围 `1..=168`；越界返回 `400 VALIDATION`
- `limit`：可选整数，最多扫描近期未判定消息条数，默认 `100`，允许范围 `1..=200`；越界返回 `400 VALIDATION`
- 非法 JSON 返回 `400 VALIDATION`

成功响应（HTTP 200）：

    200 {
      "ok": true,
      "hours": 72,
      "scanned": 23,
      "filtered_out": 8,
      "batches": 4,
      "judged_batches": 4,
      "failed_batches": 0,
      "important_created": 2,
      "truncated": false,
      "last_error": null
    }

- `scanned`：本次从已启用来源捞取的候选消息总数（已排除 `message_judgements` 与 `important` 中已存在的消息）
- `filtered_out`：被当前初筛规则拦截的条数（**不写入** `message_judgements`，日后放宽规则或切换为 `smart` 模式仍可再次扫描）
- `batches`：按 `(platform, group_id)` 归组并按 `max(merge_window_sec * 1000, 30000)` 间隔或单批 20 条上限切分后待执行的批次数；单次最多执行 `20` 批，超额时置 `truncated = true`
- `judged_batches` / `failed_batches`：本轮判定成功 / 失败的批次数；若命中永久性客户端错误（`400` / `401` / `403` / `404` / 鉴权或模型名错误）将提前中止剩余批次并在 `last_error` 返回脱敏后的错误摘要
- `important_created`：本轮新写入 `important` 的条数（带同批防重检查，且绝不触发手机推送）

前置拒绝响应（HTTP 200）：

- 未配置 LLM API Key 或模型名称：`{"ok":false,"error":{"code":"LLM_NOT_CONFIGURED","message":"..."}}`
- 已有回溯任务正在运行：`{"ok":false,"error":{"code":"BACKFILL_IN_PROGRESS","message":"..."}}`

### 规则 CRUD

    POST   /api/rules            {"kind":"keyword","pattern":"实验室","action":"include","priority":10}
    PATCH  /api/rules/{id}       {"enabled":false}
    DELETE /api/rules/{id}

`kind` = `keyword` / `mention` / `regex` / `min_length`；`action` = `include` / `exclude`；`priority` 越大越先匹配。
`regex` 校验时会编译一次，无法编译返回 400「正则无法编译」。
响应 `{"ok":true,"id":1}` / `{"ok":true,"enabled":false}` / `{"ok":true,"deleted":true}`。

过滤顺序（`crates/core/src/filter.rs`）：① `exclude` 命中即拒 ② `include` 命中即过 ③ 配置关键词包含即过 ④ 文本含 `@{self_id}`（`self_id` 非空）即过 ⑤ `@所有人` / `@全体成员` / 带边界 `@all` 即过 ⑥ 有图片段或 `[图片` 标记即过 ⑦ `[卡片]` / `[文件]` / 常见附件后缀即过 ⑧ 字数 `< min_length` 拒（`too_short`） ⑨ `smart` 模式放行（`smart:length`），`strict` 模式拒（`no_rule_matched`）。

### 角色卡 CRUD

    POST   /api/personas         {"persona_id":"study","name":"学习助手","system_prompt":"...",
                                  "begin_dialogs":[],"tools":null,"skills":null,
                                  "custom_error_message":null,"sort_order":0}
    PATCH  /api/personas/{id}    同 POST 字段，全部可选
    DELETE /api/personas/{id}

- `persona_id` 最长 255；`system_prompt` 必填非空（仅 POST 时）
- `begin_dialogs` 必须是偶数条 user/assistant 交替
- `tools` / `skills` 为 `null` 表示不限，`[]` 表示禁用，数组表示白名单
- `default` 角色**不可删除**，删除返回 400「default 角色不能删除」

### 角色卡文件夹

    POST   /api/persona-folders   {"name":"学习","parent_id":null,"description":null}
    DELETE /api/persona-folders/{id}

### 角色卡绑定

    POST   /api/persona-bindings  {"persona_id":"study","scope":"group","target":"555001","priority":0}
    DELETE /api/persona-bindings/{id}

`scope` ∈ `global` / `platform` / `account` / `conversation`；`global` 时 `target` 固定 `*`。
选择优先级：`conversation` > `account` > `platform` > `global` > 内置 default；同 scope 内 `priority` 大者优先。

### 配对码与设备管理

全部需要 `Authorization: Bearer <panel-or-device-token>`（主令牌与已配对设备令牌均可调用；未认证或令牌已吊销返回 `401 UNAUTHORIZED`）。所有设备令牌均可访问面板 API，但仅显式授予 `can_collect = true` 的设备令牌才可调用采集接口与接入 OneBot WS。

#### POST /api/pair/code

生成一次性 6 位数字配对码（默认有效期 5 分钟，每次调用会清理过期未使用的旧配对码）。

请求体可选（可不传请求体、传 `{}` 或指定默认设备名与是否授权采集）：

    {"name":"iPad","can_collect":false}

- `can_collect`：可选布尔值，默认 `false`（普通面板/手机设备仅限面板访问）；若请求方自身不具备采集权限（`can_collect = false` 的设备令牌）却请求 `"can_collect": true`，服务端返回 `403 COLLECTOR_FORBIDDEN`，防止自签提权

响应：

    200 {"ok":true,"code":"123456","expires_at":1764900299000,"ttl_sec":300,"can_collect":false}

- `code` 明文仅此一次返回，服务端数据库只存 SHA-256 hex 哈希（`code_hash`）
- 若请求体传入非空非法 JSON，返回 `400 VALIDATION`

#### GET /api/devices

按 `created_at` 倒序返回已配对设备列表（绝不返回 `token_hash`）。

    200 {"ok":true,"items":[{"id":"dev_0123456789abcdef","name":"iPad","created_at":1764899999000,"last_seen_at":1764900010000,"revoked_at":null,"active":true,"can_collect":false}]}

`last_seen_at` 由设备令牌鉴权触发刷新，按 60 秒节流：60 秒内的重复请求不再写库，因此该字段实际精度为分钟级。格式不符（不是 `fh_dev_` 前缀加 64 个十六进制字符）的 Bearer 令牌一律按无效处理，不触库。

#### PATCH /api/devices/{id}

更新指定设备的桌面采集权限（`can_collect`）。

请求：

    {"can_collect":true}

- 仅主令牌或已授权采集设备（`can_collect = true`）可将设备 `can_collect` 设为 `true`，否则返回 `403 COLLECTOR_FORBIDDEN`；任何有效会话均可将设备降权为 `"can_collect": false`
- 响应：`200 {"ok":true,"id":"dev_0123456789abcdef","can_collect":true}`
- 非法 JSON 返回 `400 VALIDATION`；设备不存在返回 `404 NOT_FOUND`；已吊销设备返回 `400 VALIDATION`（`"已吊销设备无法修改权限"`）

#### DELETE /api/devices/{id}

吊销指定设备令牌（幂等设置 `revoked_at`），吊销后该设备令牌下次请求立即返回 `401 UNAUTHORIZED`。

    200 {"ok":true,"revoked":true}

设备不存在时返回 `404`：

    404 {"ok":false,"error":{"code":"NOT_FOUND","message":"设备不存在"}}

### 服务端在线更新

全部需要 `Authorization: Bearer <panel-or-device-token>`。服务端进程保持非特权运行，只负责检查版本、流式下载校验并生成 `pending.json`，由独立的 systemd `.path` 助手执行切链与重启。

#### GET /api/update/status

返回当前服务端版本、最新发现版本、更新策略配置与最近执行状态：

    200 {
      "ok": true,
      "current_version": "0.2.1",
      "latest_version": "0.2.2",
      "available": true,
      "mode": "manual",
      "interval_hours": 24,
      "last_checked_at": 1796665000000,
      "notes": "...",
      "pub_date": "2026-12-08T01:00:00Z",
      "release_url": "https://github.com/Sakana07X/flashhub/releases/tag/v0.2.2",
      "state": "idle",
      "can_apply": true,
      "last_error": null,
      "last_result": null
    }

- `mode`：`"manual"`（仅检查不自动下载安装）或 `"auto"`（周期检查发现新版本且 `can_apply=true` 时自动下载校验并触发升级）
- `state`：`"idle"` / `"downloading"` / `"applying"` / `"failed"`
- `can_apply`：仅 Unix 且检测到 `/usr/local/sbin/flashhub-apply-update`（或 `FLASHHUB_UPDATE_HELPER`）存在时为 `true`
- `last_result`：读取更新目录下 `result.json`（`{"ok":true,"version":"0.2.2","finished_at":1796665100000,"error":null}`）

#### PUT /api/update/config

修改更新模式或周期（至少提供一项），写入 `settings` 表并立即唤醒后台调度器重算周期：

    {"mode":"auto","interval_hours":12}

- `mode`：可选，仅允许 `"manual"` / `"auto"`
- `interval_hours`：可选，整数 `1..=720`（默认 `24`）
- 校验失败或空对象返回 `400 VALIDATION`
- 成功返回 `200` 完整 `ServerUpdateStatus`

#### POST /api/update/check

立即向 GitHub Release（或 `FLASHHUB_UPDATE_API_URL`）查询最新版本并返回 `200` 完整 `ServerUpdateStatus`。网络或解析异常安全记入 `last_error` 并将 `state` 置为 `"failed"`，不返回 `500`。

#### POST /api/update/apply

触发后台下载 Linux musl 安装包、校验 `.sha256` 并写入 `pending.json`：

- 正在 `"downloading"` 或 `"applying"` 时返回 `409 CONFLICT`
- `!can_apply` 返回 `400 UNSUPPORTED`
- `!available` 或缺少 Linux musl 资产返回 `400 NO_UPDATE`
- 校验通过后立即返回 `200` 完整 `ServerUpdateStatus`（`state` 为 `"downloading"`，下载验签完成后转为 `"applying"`）

---

## 5. 内部契约（非 HTTP，但影响排障）

| 项 | 说明 |
|---|---|
| 会话键 `conv_key` | `qq:{self_id}:private:{uid}` 或 `qq:{self_id}:group:{gid}` |
| 机器人内置指令与隐私边界 | `help`、`ping`、私聊 `reset`、`ask <内容>`（非管理员禁用全部数据库工具）；**始终仅管理员**：`status`、`important [N]`、`search <关键词>`、`sources`、`persona [名称或ID]`、群内 `reset`；当 `bot.owner_only = false` 时，非管理员发起的普通问答与 `/ask` 强制走纯对话（屏蔽 `search_messages` / `list_important` / `list_sources` 工具），绝不泄露管理员私密或重要消息 |
| 推送文本 | 单条 `🔴 重要 · 群名` + 摘要 + `截止：xxx`；多条带序号 |
| 静默 | `quiet_hours` 支持多区间与跨午夜，`tz_offset_minutes` 默认 480 |
| LLM 判定 | 输出 JSON：`important` / `score` / `category` / `summary` / `action` / `deadline`；解析失败计入 `llm.failed` |

---

## 6. 变更记录

| 日期 | 变更 |
|---|---|
| 2026-12-13 | 升级 `0.2.10`：智能初筛支持 `filter.mode`（`smart` / `strict`）与 `@所有人` / 附件 / 卡片放行；判定提示词注入真实群名与本地参考时间；新增 `message_judgements` 幂等追踪、LLM 瞬态错误退避重试与 `POST /api/important/backfill` 历史回溯补判接口 |
| 2026-12-12 | 加固 `POST /api/llm/test` 与 `POST /api/llm/models`：`base_url` 一律拒绝内嵌 `user:pass@` 凭据（返回 `VALIDATION`，响应不回显凭据）；探测请求改为只发 `model` + `messages`，不再携带 `temperature` 与 `max_tokens`，避免新版推理模型误报 `Unsupported parameter`；两个接口的鉴权口径补全为「缺失或无效 Bearer 返回 `401 UNAUTHORIZED`」 |
| 2026-12-12 | 新增 `POST /api/llm/models` 模型目录接口及 `LLM_MODELS_FAILED` 错误码（多格式解析、能力推断、排序推荐与 OpenCode Go 目录回退）；发往 OpenCode 的 LLM 请求自动附带匿名 `x-opencode-session`，`LlmClient` 仍如实声明 `User-Agent: FlashHub/<版本>` |
| 2026-12-11 | `GET /api/status` 的 `llm` 新增 `last_error` / `last_error_at`（判定失败时透出脱敏原因与时间戳，判定成功一次即清空）；新增 `POST /api/llm/test` 连通性测试接口及 `LLM_NOT_CONFIGURED` / `LLM_TEST_FAILED` 错误码；`LlmClient` 如实声明 `User-Agent: FlashHub/<版本>` |
| 2026-12-08 | 设备令牌引入 `can_collect` 最小权限隔离（默认 `false`）：`GET /api/status` 返回 `auth` 上下文、`POST /api/pair/code` 支持授权 `can_collect` 并防提权、新增 `PATCH /api/devices/{id}`、采集接口与 OneBot WS 对无权限设备 fail-closed 返回 `403 COLLECTOR_FORBIDDEN` |
| 2026-12-08 | 采集接口（`POST /api/ingest`、`POST /api/collector/heartbeat`）与 OneBot WS `/onebot/{id}` 支持双轨鉴权：同时接受 `Authorization: Bearer <panel-or-device-token>` 与独立 `x-collector-token`，明确 `401 UNAUTHORIZED` 与 `503 COLLECTOR_DISABLED` 语义 |
| 2026-12-08 | 升级 `/onebot/{id}` 通用多实例 WS 接入（`AccountMode` 三重收发模式、`big`/`readonly` 硬锁定、`x-onebot-*` 控制头、动态实例 `collector-token` 鉴权）、`GET /api/status` 返回实时 `onebot.instances[]`、`GET/PUT /api/settings` 新增 9 项 `bot.*` 策略热开关 |
| 2026-12-10 | `GET /api/settings` 新增 `api_key_source` / `api_key_file_set` / `owner_qq_source`；`[owner] qq` 允许留空启动；`POST /api/push/test` 在未配置管理员 QQ 时返回 `OWNER_NOT_CONFIGURED` 且不入队；QQ 机器人指令文案由「主人」统一为「管理员」 |
| 2026-12-08 | 新增服务端在线更新接口（`GET /api/update/status`、`PUT /api/update/config`、`POST /api/update/check`、`POST /api/update/apply`） |
| 2026-12-08 | 新增自定义分类配置（`GET/PUT /api/settings`）、`GET /api/important` 筛选与统计计数、`PATCH /api/important/{id}` 已处理标记、`POST /api/collector/heartbeat` 与 `GET /api/collectors`（并回填 `GET /api/status`） |
| 2026-12-07 | 加固：`POST /api/pair/claim` 请求体非法统一返回 `400 VALIDATION` 且不计入限频；设备令牌格式预筛、`last_seen_at` 60 秒写节流；设备名清洗控制字符；`collector-token` 说明更正为 `ingest.collector_token_file` |
| 2026-12-07 | 新增配对码登录与设备管理接口（`/api/pair/code` `/api/pair/claim` `/api/devices` `/api/devices/{id}`）；`require_token` 支持主令牌与设备令牌并存 |
| 2026-12-04 | 新增 `/api/outbound`（Q2 出站审计）；`/api/settings` 支持 PUT 热生效；静默时段改为区间语义 |
| 2026-12-03 | 新增 `/api/rules` CRUD、`/api/personas` 系列、`/api/settings` GET |
