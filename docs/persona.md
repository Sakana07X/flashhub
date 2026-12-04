# 角色卡（AstrBot Persona）移植计划

状态：计划 v1 · 2026-12-04
原则：对齐 AstrBot 的字段与语义，代码独立实现，不逐行翻译。

## 0. License 边界（先看）

- AstrBot 是 **AGPL-3.0**。
- 自己部署、自己使用、不对公众提供服务：AGPL 义务不触发。
- 一旦对外提供网络服务或分发修改版：整个衍生作品须以 AGPL 开源。
- 因此：只对齐字段名、数据结构与交互语义（这些不受版权保护），Python 代码一行不抄。将来要开源，就直接以 AGPL 发布 FlashHub，或另行取得授权。

## 1. 上游事实（已核对源码）

源码：astrbot/core/db/po.py、astrbot/core/persona_mgr.py

Persona 表：
- persona_id：唯一，≤255
- system_prompt：Text，非空
- begin_dialogs：JSON 数组，偶数条，user/assistant 交替
- tools：JSON；None=全部工具，[]=禁用全部，列表=白名单
- skills：同 tools 三态
- custom_error_message：LLM 失败时回给用户
- folder_id：归属文件夹，可空
- sort_order：排序
- 时间戳

PersonaFolder：folder_id(uuid)、name、parent_id（递归）、description、sort_order

PersonaManager：
- SYSTEM_DEFAULT_PERSONA_ID = "default"，initialize() 时缺就插入
- DEFAULT_PERSONALITY.prompt = "You are a helpful and friendly assistant."
- get_default_persona_v3(umo)：按会话配置取，未指定或不存在则回退默认

v3 兼容层只服务旧代码，不搬。

## 2. 表结构 migrations/0006_persona.sql

~~~sql
CREATE TABLE persona_folders (
  folder_id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  parent_id TEXT,
  description TEXT,
  sort_order INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE personas (
  persona_id TEXT PRIMARY KEY,
  system_prompt TEXT NOT NULL,
  begin_dialogs TEXT NOT NULL DEFAULT '[]',
  tools TEXT,
  skills TEXT,
  custom_error_message TEXT,
  folder_id TEXT REFERENCES persona_folders(folder_id) ON DELETE SET NULL,
  sort_order INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE persona_bindings (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  persona_id TEXT NOT NULL REFERENCES personas(persona_id) ON DELETE CASCADE,
  scope TEXT NOT NULL,
  target TEXT,
  priority INTEGER NOT NULL DEFAULT 0,
  UNIQUE(scope, target)
);
~~~

scope ∈ global | platform | account | conversation。

## 3. 选择与装配

优先级：conversation > account > platform > global > default。

装配顺序：
1. system_prompt，做变量插值：{bot_name} {user_name} {group_name} {date} {time}
2. begin_dialogs 按下标转 user/assistant（偶数=user），作为历史前缀
3. 真实历史，按 token 预算截断
4. 当前消息

tools 三态在调用前转成允许集合；未知名忽略并记 warn。
失败文案：custom_error_message 非空用它，否则内置默认。

## 4. Rust 模块与接口

crates/core/src/persona/
- mod.rs：导出类型
- store.rs：CRUD、default 初始化、文件夹
- select.rs：resolve(conv_id, account, platform)
- render.rs：拼 messages、插值、过滤工具

API：
- GET/POST /api/personas
- PATCH/DELETE /api/personas/{id}
- GET/POST /api/persona-folders
- GET/PUT /api/persona-bindings
- POST /api/personas/{id}/test

## 5. 面板

角色卡页：卡片墙（名称、描述、绑定数）→ 编辑器（系统提示、开场对话成对增删、工具多选、绑定范围、试跑）。
试跑走同一 render 逻辑，不落库、不推送。

## 6. 分阶段

| 阶段 | 内容 |
|---|---|
| P1 | 迁移 + CRUD + default 初始化 |
| P2 | select/render 接入 agent |
| P3 | 面板角色卡页 |
| P4 | 导入导出 YAML（对齐 AstrBot 格式） |

## 7. 不搬

v3 兼容层、SQLModel、mood_imitation_dialogs、skills 维度（先用 tools 一维）。
