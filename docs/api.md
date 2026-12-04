# 接口文档

约定：

- 面板与 API 均走同一个 origin，路径前缀 /api
- 鉴权：`Authorization: Bearer <token>`（面板 token）
- 采集端单独用 collector-token，不复用面板 token
- 请求/响应均为 application/json; charset=utf-8
- 时间戳统一为 Unix 毫秒（整数）
- 错误格式：

    401 {"ok":false,"error":{"code":"UNAUTHORIZED","message":"请先配对"}}
    400 {"ok":false,"error":{"code":"VALIDATION","message":"请求格式不正确"}}
    429 {"ok":false,"error":{"code":"RATE","message":"请求过于频繁"}}

## 一、入站接口

### 1.1 OneBot v11（QQ）

本服务作为 WebSocket 服务端，SnowLuma 主动连入。

    小号：ws://127.0.0.1:6199/onebot/small
    大号：ws://127.0.0.1:6199/onebot/big

- 连接时可带 `Authorization: Bearer <onebot-token>` 或 query `?access_token=`
- 接收事件：post_type = message / notice / meta_event
- 出站调用：各实例 `http` 配置的 OneBot HTTP API

事件处理要点：

| post_type | 处理 |
|---|---|
| message / group | 归一化入库，进入管线 |
| message / private | 仅当 sender_id == owner.qq 且实例 role=interactive 时进入问答 |
| notice | 记录，不推送 |
| meta_event / heartbeat | 更新实例在线状态 |

### 1.2 微信采集端

**POST /api/ingest**

    Authorization: Bearer <collector-token>
    Content-Type: application/json

    {
      "platform": "wechat",
      "self_id": "wxid_owner",
      "events": [
        {
          "kind": "message",
          "group_id": "12345678@chatroom",
          "group_name": "实验室群",
          "sender_id": "wxid_abc",
          "sender_name": "张三",
          "message_id": "8812345678",
          "text": "明天10点实验室集合，带报名表",
          "ts": 1764899999000,
          "media": [
            {"kind": "image", "path": "C:\\wx\\img\\a.jpg", "hash": "sha256:..."}
          ]
        }
      ]
    }

响应：

    200 {"ok":true,"accepted":1,"duplicated":0,"rejected":0}

规则：

- 单批最多 200 条，超过返回 400
- 幂等键 (platform, self_id, message_id)，重复计入 duplicated
- 失败返回 5xx 时采集端保留队列并退避重试

**POST /api/ingest/heartbeat**

    Authorization: Bearer <collector-token>
    {"name":"windows-pc","version":"0.1.0"}

响应：

    200 {"ok":true,"server_time":1764900000000}

## 二、面板 API

### 2.1 健康与状态

    GET /api/health
    200 {"ok":true,"version":"0.1.0","uptime_s":3600}

    GET /api/status
    200 {
      "onebot":{"small":"online","big":"online"},
      "collectors":[{"name":"windows-pc","last_seen":1764899990000,"online":true}],
      "queue":{"pending_push":0,"pending_llm":2}
    }

### 2.2 消息

    GET /api/messages?group=&from=&to=&q=&has_image=&limit=50&cursor=

| 参数 | 说明 |
|---|---|
| group | group_id，可选 |
| from / to | 时间范围（毫秒） |
| q | 全文检索（FTS5 trigram） |
| has_image | true 时只返回带图消息 |
| limit | 默认 50，最大 200 |
| cursor | 上一页返回的 next_cursor |

    200 {
      "items":[
        {"id":123,"platform":"qq","group_id":"...","group_name":"实验室群",
         "sender_name":"张三","text":"明天10点集合","ts":1764899999000,
         "important":true,"media":[{"hash":"...","w":800,"h":600}]}
      ],
      "next_cursor":"1764899999000:123"
    }

### 2.3 群

    GET  /api/groups
    200 {"items":[{"id":1,"platform":"qq","group_id":"...","name":"实验室群","enabled":true,"today_count":47}]}

    PATCH /api/groups/:id
    {"enabled":false}

### 2.4 规则

    GET    /api/rules
    POST   /api/rules          {"kind":"keyword","pattern":"考试","action":"include","priority":100,"enabled":true}
    PUT    /api/rules/:id
    DELETE /api/rules/:id

kind 取值：group_allow / keyword / regex / mention / min_length

### 2.5 重要消息

    GET  /api/important?since=1764800000000&limit=50
    200 {"items":[{"id":9,"message_id":123,"score":0.86,"category":"通知",
                   "summary":"明天10点实验室集合","action":"携带报名表",
                   "deadline":"2026-12-05T10:00","notified":true}]}

    POST /api/important/:id/push      # 手动重推
    200 {"ok":true,"push_id":77}

### 2.6 媒体

    GET /api/media/:hash?w=512&token=<signed>
    200 image/jpeg

w 可选，服务端按需缩放；token 为短期签名（默认 10 分钟）。

### 2.7 推送记录

    GET /api/pushes?limit=50
    200 {"items":[{"id":77,"kind":"important","status":"sent",
                   "created_at":1764899990000,"sent_at":1764899991000}]}

status：pending / sent / failed

### 2.8 统计

    GET /api/stats/daily?days=30
    200 {"items":[{"date":"2026-12-04","total":412,"important":3,"groups":6,"images":28}]}

### 2.9 实时事件（SSE）

    GET /api/events
    Accept: text/event-stream

    event: message
    data: {"id":124,"group_name":"实验室群","text":"...","ts":1764900000000}

    event: push
    data: {"id":78,"kind":"important","status":"sent"}

    event: status
    data: {"onebot":{"small":"online"},"collectors":[{"name":"windows-pc","online":true}]}

心跳注释每 20s 发送一次 `: ping`。

### 2.10 问答（面板内）

    POST /api/qa/ask
    {"q":"昨天实验室群说了什么"}

    200 {"answer":"昨天实验室群有 3 条通知……","tool_calls":["search_messages"]}

与 QQ 私聊共用同一套工具与会话体系，区别只是 conv_key 为 panel:web。

### 2.11 角色卡

    GET    /api/personas
    200 {"items":[{"persona_id":"default","name":"","system_prompt":"You are a helpful and friendly assistant.",
                   "begin_dialogs":[],"tools":null,"skills":null,"custom_error_message":null,
                   "folder_id":null,"sort_order":0,"created_at":1764800000,"updated_at":1764800000}]}

    POST   /api/personas
    {"persona_id":"lab-ta","name":"实验室助教","system_prompt":"你是实验室助教……",
     "begin_dialogs":[{"role":"user","content":"今天有什么安排"},
                      {"role":"assistant","content":"我看看群里"}],
     "tools":["search_messages"],"sort_order":10}

    PATCH  /api/personas/:persona_id      # 全量覆盖，字段同 POST
    DELETE /api/personas/:persona_id      # default 不可删

    GET    /api/persona-folders
    POST   /api/persona-folders           {"name":"实验室","parent_id":null,"description":"..."}
    DELETE /api/persona-folders/:folder_id

    GET    /api/persona-bindings
    POST   /api/persona-bindings          {"persona_id":"lab-ta","scope":"conversation","target":"panel:web","priority":10}
    DELETE /api/persona-bindings/:id

- begin_dialogs 必须偶数条，role 依次为 user / assistant
- tools、skills 三态：字段缺省=全部工具，[]=禁用，列表=白名单
- scope：global / platform / account / conversation，优先级依次递增；同一 (scope,target) 只有一条，重复 POST 即覆盖
- created_at / updated_at 为 Unix 秒

## 三、错误码

| code | HTTP | 含义 |
|---|---|---|
| UNAUTHORIZED | 401 | 未带或 token 错误 |
| FORBIDDEN | 403 | 来源不被允许（如 readonly 实例尝试发送） |
| VALIDATION | 400 | 请求体字段不合法 |
| NOT_FOUND | 404 | 资源不存在 |
| RATE | 429 | 频率限制 |
| UPSTREAM | 502 | LLM 或 OneBot 上游失败 |
| INTERNAL | 500 | 其他 |
