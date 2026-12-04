# QQ 采集器：公开合规方案

状态：计划 v2 · 2026-12-04
v1 基于内置 SnowLuma，因其许可限制作废；本篇为公开分发版本。

## 0. 结论

项目要公开，就**不能把 SnowLuma 的 native 组件打进包**。

SnowLuma 的 LICENSE 写得很清楚：源码是 Source-Available Non-Commercial（非 OSI 开源），禁止商业用途、禁止公开发布修改版或衍生版；`snowluma-*.node/.dll/.so` 是**独立专有组件，不在源码许可范围内**。EULA 也限定为个人非商业使用。

结论：**双后端**。代码里同时支持两条通道，发行包只带合规的那条。

## 1. 三条路的许可对比

| 方案 | 能否公开分发 | 许可风险 | 工作量 | 稳定性 |
|---|---|---|---|---|
| 内置 SnowLuma DLL | 否 | 专有组件 + 禁止发布衍生版 | 低 | 高 |
| 自研 QQNT 插件（LiteLoader MIT） | 是 | 干净 | 中 | 高 |
| NapCat 外部依赖（用户自装） | 是 | GPL，进程间协议对接不传染 | 低 | 高 |
| 官方 QQ Bot | 是 | 最干净 | 中 | 高但只能被动回复 |
| 纯协议自研 | 是 | 灰（违反平台条款） | 高 | 低（ricq 已 404） |

## 2. 选定架构

```
公开默认：自研插件
QQ.exe (Electron)
  └─ LiteLoaderQQNT (MIT) → im-hub-plugin (我们自己的 JS，开源)
        ↕ 本地 WS 127.0.0.1:9310（JSON 帧）
im-hub 客户端 (Rust/Tauri)
  └─ qq::bridge → ChatEvent → POST /api/ingest → 服务器

可选后端（用户自备，不分发）：
  snowluma / NapCat → OneBot v11 WS → qq::onebot_ws → 同一条 ingest
```

发行包里只有：插件源码、LiteLoader 下载器、Rust 客户端。**不含任何第三方专有二进制**。

## 3. 插件怎么做（JS，约 600 行）

职责只有四件：

1. **订阅**：`nodeIKernelMsgService` 的收消息与群事件回调
2. **归一化**：把 QQ 的 `msgElement` 转成统一段（text/image/at/reply/file）
3. **发送**：调 `nodeIKernelMsgService.sendMsg`，回执带 message_id
4. **桥接**：本地 WebSocket，JSON 帧 `{op:"event"|"send"|"hello"|"heartbeat", ...}`，断线重连

插件目录结构：

```
im-hub-plugin/
  manifest.json      LiteLoader 清单
  main/index.js      入口（订阅 + 桥接）
  main/convert.js    消息段转换
  main/send.js       发送与回执
```

LiteLoader 安装方式二选一：客户端下载官方 release 自动装；或用户手动装。

## 4. Rust 侧做什么

`crates/core/src/qq/`

| 模块 | 职责 |
|---|---|
| `probe.rs` | 找 QQ 安装路径、版本、是否已注入 LiteLoader |
| `installer.rs` | 下载/解压 LiteLoader，写入插件目录 |
| `bridge.rs` | 本地 WS 服务端（axum），收插件帧、下发发送指令 |
| `normalize.rs` | 插件段 → `ChatEvent` |
| `onebot_ws.rs` | 可选：连 SnowLuma/NapCat 的 OneBot v11 WS |
| `supervisor.rs` | 启动 QQ、健康检查、重连、日志 |

发送链路：`outbound` 队列 → `bridge.send` → 插件 → QQ，回执回写 `outbound.status`。

## 5. 为什么保留 SnowLuma 后端

自用场景下它最稳。做法：

- 代码里有 `snowluma` backend，但**发行包不含 DLL**
- 设置页提供「导入本地 SnowLuma 目录」，用户自己从官方发布页拿
- 未导入时该后端显示为不可用

这样仓库和安装包都不含专有组件，自用的人仍然能一键跑起来。

## 6. 分阶段

| 阶段 | 内容 | 验收 |
|---|---|---|
| Q1 | 插件骨架 + 收消息 + 本地桥 | 群里发一句，客户端收到并入库 |
| Q2 | 发送 + 回执 | 客户端能往指定群/私聊发一条 |
| Q3 | 客户端安装器（LiteLoader + 插件） | 一键装好并连上 |
| Q4 | OneBot WS 后端（SnowLuma/NapCat 通用） | 两条后端可切换 |

## 7. 风险

- **封号**：LiteLoaderQQNT 官方 README 明确写「QQ 安全中心可能判定为外挂并下线设备、封禁账号」。只在小号上用，README 要原样转述。
- **版本绑定**：QQ NT 更新可能改内部 API，插件需要跟版本；用 `compat/qq.json` 记录已验证版本。
- **合规**：项目自身不包含腾讯代码与专有二进制；插件开源、用户自行安装、自行承担账号风险。
- **滥用边界**：插件只做消息收发，不做群发/加好友/自动化营销。

## 8. 与角色卡的关系

两条线互不依赖：角色卡纯服务端（见 `docs/persona.md`），采集端在客户端。服务端接口不变。
