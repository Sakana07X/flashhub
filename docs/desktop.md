# 桌面端（Windows / Tauri 2）

## 定位

桌面端不是第二个前端，而是一个**常驻壳**：窗口里跑的就是服务器上的同一份面板（同源、同 token、同缓存语义），额外承担本机才能做的事——首次服务器引导、系统托盘、开机自启、离线健康探测与本地快照桥接、多实例通用 OneBot v11 采集中心托管，以及原生自动更新。

当前已实现的核心能力（见 `crates/desktop/src/` 与 `crates/relay/src/lib.rs`）：

- **Tauri 2 + WebView2**：窗口 1120×760（最小 900×600），**无边框 + 自绘顶栏**（`decorations(false)`、`shadow(true)`、`resizable(true)`），WebGL2 极光与 Liquid Glass 直接铺到窗口顶边，不再出现 Windows 原生黑色标题栏；
- **常驻与系统能力**：单实例（`tauri-plugin-single-instance`）、窗口位置与尺寸记忆（`tauri-plugin-window-state`，剥离 `VISIBLE` 位以保证 `--minimized` 静默进托盘，并剥离 `DECORATIONS` 位以防止旧版保存的 `decorations: true` 在升级后被恢复、把原生黑框拉回来）、开机自启（`tauri-plugin-autostart`，默认携带 `--minimized`）、原生系统 Toast 通知（`tauri-plugin-notification`，通过受控命令转发）与系统托盘；
- **系统托盘菜单**：`显示主窗口`、`切换服务器…`、`重新加载面板`、`在浏览器中打开`、`检查更新…`、`开机启动`、`退出 FlashHub`（关窗默认收进托盘；退出时先优雅停掉全部运行中的 OneBot 实例以释放端口与 SQLite WAL）。

## 首次引导与启动三态

桌面端配置文件位于 `%APPDATA%\flashhub\desktop.json`（Linux / macOS 回落 `$XDG_CONFIG_HOME/flashhub/desktop.json` 或 `$HOME/.config/flashhub/desktop.json`），结构向后兼容旧版 `{"server": "..."}` 与单 `relay` 配置：

```json
{
  "server": "https://hub.example.org:8443",
  "onebot_instances": [
    {
      "id": "bot-main",
      "name": "主接收实例",
      "enabled": true,
      "auto_start": true,
      "mode": "receive_only",
      "transport": "reverse_ws",
      "listen": "127.0.0.1:6198",
      "forward_url": "",
      "access_token": "",
      "collector_token": "",
      "upstream": "",
      "use_for_push": false,
      "bot_enabled": false
    }
  ],
  "wechat": {
    "mode": "native",
    "enabled": false,
    "auto_start": false,
    "data_dir": "",
    "account": "",
    "backfill_hours": 24,
    "include_groups": true,
    "include_private": false,
    "allowed_chats": [],
    "collector_token": "",
    "bridge_url": "http://127.0.0.1:9000"
  },
  "update": {
    "mode": "manual",
    "interval_hours": 24
  },
  "notifications": {
    "enabled": true
  }
}
```

> **平滑迁移**：读取旧版 `desktop.json` 时，若 `onebot_instances` 为空且旧 `relay` 存在非默认配置（如已启用、配置了 `collector_token` 或开启了 `auto_start`），桌面端会在内存中自动迁移为 1 条 `OneBotInstanceConfig`（旧 `account == "big"` 映射为 `receive_only`，其余映射为 `bidirectional`）。

启动按配置状态分三态决策：

1. **未配置状态**：`server` 为空、非法或仍为示例占位域名 `flashhub.example.com` 时，**不做网络阻塞等待**，直接打开内置 `index.html?setup=1` 引导页（携带 `--minimized` 时保持隐藏在托盘）；
2. **已配置且服务器可达**：先以隐藏窗口构建并异步探测 `GET / HEAD {server}/api/health`（1.5 秒超时），可达时注册精确源远程权限并导航至远程面板，非 `--minimized` 启动时随即显示主窗口；
3. **已配置但服务器离线**：回落内置 `index.html?offline=1` 离线页，支持读取本地最近快照并在服务端恢复后一键重连至 `{server}/app/feed`。

用户可通过引导页 `test_server_url` 校验服务端健康检查 JSON（返回 `version`、`llm_enabled`、`owner_configured` 与中文错误提示），通过 `save_server_url` 规范化并原子写入 `desktop.json` 后直接进入 `{server}/login`；也可随时从托盘菜单「切换服务器…」返回 `index.html?setup=1`。

### 网络代理、原生证书库与 TLS 探测区分

- 桌面端及工作区 `reqwest` 默认启用 `system-proxy` 与 `rustls-tls-native-roots`（同时保留 `rustls-tls` 内置 webpki 兜底），自动继承 Windows / macOS / Linux 系统代理与企业/本机根证书；
- 健康探测错误翻译优先识别远端或中间网络导致的握手/连接重置（`handshake eof`、`unexpected eof`、`connection reset`、`10054`、`broken pipe`、`强迫关闭`），准确提示检查域名/端口策略或代理设置，避免被宽泛误判为「TLS 证书校验失败」。

## 本机数据目录分离与旧版本无损迁移

Windows 上桌面端的**运行时数据目录**与**程序安装目录**彻底分离：

| 用途 | 路径 | 内容 |
| --- | --- | --- |
| 程序安装目录（NSIS `$INSTDIR`） | `%LOCALAPPDATA%\flashhub` | `flash-hub-desktop.exe`、`uninstall.exe` 与卸载信息等安装产物 |
| 运行时数据目录 | `%LOCALAPPDATA%\flashhub-data` | `wx-state.sqlite`、`wx-outbox.sqlite`、`relay*.sqlite`、`wx-work\`、`offline-cache.json` |
| 用户配置 | `%APPDATA%\flashhub\desktop.json` | 服务器地址、采集器与更新策略 |

`0.2.9` 起 `app_local_data_dir()` 在 Windows 返回 `%LOCALAPPDATA%\flashhub-data`（Linux / macOS 仍为 `$XDG_DATA_HOME/flashhub` 与 `~/.local/share/flashhub`）。此前两者同为 `%LOCALAPPDATA%\flashhub`，数据库与 `flash-hub-desktop.exe` 混放，既弄脏卸载与升级，也让注册表 `EstimatedSize` 被数据库撑大。

升级后**首次启动**会在任何采集器启动与离线缓存读写之前执行一次自动迁移（`offline::migrate_legacy_local_data_dir()`）：

- 严格白名单，只搬 FlashHub 运行时数据：`offline-cache.json`、`wx-work\`，以及 `wx-state.sqlite`、`wx-outbox.sqlite` 与旧目录顶层的 `relay*.sqlite`；
- 每个 SQLite 主库都与它存在的 `-wal` / `-shm` 伴随文件整组判断、整组迁移，绝不把主库和 WAL 拆开；
- 仅当新目录里没有同名文件时才迁移，重复启动零副作用、绝不覆盖新数据；`flash-hub-desktop.exe`、`uninstall.exe` 与其他未知文件原封不动留在安装目录；
- 单项迁移失败只打印警告并继续启动，不阻断可用性；
- 旧安装目录里若仍留有同名数据库，说明新数据目录已有更新的一份而被保留，确认新目录数据正常后可手动清理。

### 升级建议

- 优先在应用内「我的 → 检查更新」升级：安装器走 `/P /UPDATE` 静默覆盖，保留全部运行时数据、配置与开机自启，无需手动清理旧目录；
- 手动运行 `*-setup.exe` 时，**不要**直接从带 Windows `Low Mandatory Level`（低完整性标签）的沙箱目录双击运行，应先复制到普通中完整性目录（如「下载」/ 桌面）再运行，否则安装器可能因完整性级别限制而无法读写；
- 覆盖安装前请从托盘菜单彻底退出 FlashHub，安装器会在覆盖写入主程序前让出 300ms 等待文件句柄释放（`crates/desktop/nsis/hooks.nsh` 的 `NSIS_HOOK_PREINSTALL` 钩子），但不会强杀任何进程。

## 本机采集中心（多实例通用 OneBot v11 + 微信 4.2.x 原生只读采集）

桌面端同时托管多实例通用 OneBot v11 运行态（`crates/desktop/src/collectors.rs` + `crates/relay/src/lib.rs`）与微信 4.2.x 原生只读增量采集运行态（`crates/collector-wx`）：

- **独立队列库**：OneBot 实例使用 `%LOCALAPPDATA%\flashhub-data\relay-<id>.sqlite`（单实例迁移且旧 `relay.sqlite` 已存在时可复用旧文件）；微信采集使用 `%LOCALAPPDATA%\flashhub-data\wx-state.sqlite`、`wx-outbox.sqlite` 与私有明文工作副本目录 `wx-work\`；
- **校验与安全边界**：
  - `id` 必须匹配 `^[a-zA-Z0-9_-]{1,32}$`，`name` 长度为 `1..=40` 字符；
  - `mode` 仅允许 `receive_only` / `bidirectional` / `send_only`；其中 `receive_only` 强制归一化 `use_for_push = false` 与 `bot_enabled = false`，且绝不连上游发送 WS、拦截一切下行动作帧；
  - `transport` 仅允许 `reverse_ws`（`listen` 强制本机回环 `SocketAddr` 且不可与其它已启用反向 WS 实例撞端口）或 `forward_ws`（`forward_url` 仅允许 `ws://` / `wss://`）；
  - `access_token`、`collector_token` 仅保存在本机配置，对外公开视图（`DesktopPublicConfig`）仅返回 `has_*` 与脱敏掩码；会话令牌 `session_token`、手动微信 DB 密钥与 16 字节图片解密密钥仅驻留内存，绝不写入 `desktop.json` 或日志；最近 80 条日志自动脱敏 `access_token=...`、`collector_token=...`、`bearer_token=...`、`Bearer ...` 及十六进制密钥；
- **零配置会话鉴权与微信/QQ 彻底解耦**：
  - 微信与每个 OneBot 实例各自独立鉴权，微信不再借用 OneBot 的 `collector_token`；
  - 若实例/微信填写了独立 `collector_token`，则 `auth_mode = "custom_token"`（发送 `X-Collector-Token`）；否则若前端通过 `sync_session_token` 同步了有效内存会话令牌，则 `auth_mode = "session"`（发送 `Authorization: Bearer`）；否则 `auth_mode = "none"`；
  - `has_session_token` 在 `DesktopCollectorsStatus` 中暴露，退出登录调用 `sync_session_token(null)` 后立即清空内存令牌并停止依赖会话鉴权的运行中实例。
- **心跳上报**：OneBot 实例以 `heartbeat_name = "onebot-{id}"`、微信原生采集以 `"win-wx-native"` 每 30 秒向 `{server}/api/collector/heartbeat` 上报队列、连接态、能力位与计数；
- **自动拉起**：满足 `is_server_configured()` 且实例 `enabled && auto_start`、独立令牌非空时，桌面端启动后自动拉起；仅依赖会话鉴权的 `auto_start` 实例在首次同步有效 `session_token` 时非阻塞拉起（失败绝不阻断登录）；
- **微信采集模式**：`native` 模式执行本机只读探测、内存/静态/手动取 Key、首页 HMAC 验真、SQLCipher 4 页解密、WAL 增量解码与 C5 富媒体解析并入本地 Outbox，支持通过 `capture_wechat_media_key` 按需捕获内存图片密钥（点亮 `capabilities.media`）；`wx-bridge` 模式保留对第三方桥接地址的健康探测（3 秒超时）。

> **许可边界**：桌面端与发行包绝不打包任何第三方 QQ / 微信专有协议端二进制。

## 原生自动更新（Tauri Updater + Minisign）

- `crates/desktop/tauri.conf.json` 已开启 `bundle.createUpdaterArtifacts = true`，并配置 `plugins.updater` 的 Minisign 公钥与更新端点 `https://github.com/Sakana07X/flashhub/releases/latest/download/latest.json`（Windows 安装模式 `passive`）；
- **更新策略配置（`desktop.json` 的 `update` 段）**：
  - `mode`：`"manual"`（默认，手动提示）或 `"auto"`（周期自动更新）；
  - `interval_hours`：检查周期（`1..=720` 小时，默认 `24`）；旧版无 `update` 字段的配置自动兼容回落为 `manual` + `24`。
- **后台周期检查与通知**：
  - 桌面端启动后延迟 8 秒执行首次检查，之后按 `interval_hours` 定时周期执行；用户通过 `save_update_config` 修改策略或周期后立即唤醒调度器生效；
  - 发现新版本时统一更新托盘 tooltip 为 `FlashHub 消息中枢（发现新版本 v{ver}）`；
  - `"manual"` 模式下通过 `desktop-update-available` 事件通知界面弹出提示横幅，绝不擅自下载重启；
  - `"auto"` 模式下若当前版本未曾自动尝试失败，则自动下载（推送 `updater-progress` 事件）、验签安装并重启；若自动安装失败，回写 `state = "failed"` 与 `error` 并发出 `desktop-update-available` 供人工知情或手动重试，同一版本不重复死循环重试。
- 前端通过受控命令 `get_app_version`、`get_update_status`、`save_update_config`、`check_update`、`install_update` 触发查询、配置与安装；
- `.github/workflows/release.yml` 在 `windows` 构建中传入 `TAURI_SIGNING_PRIVATE_KEY` 与 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` secrets：配置密钥时自动生成 `.sig` 与 `dist/latest.json` 并上传至 GitHub Release；未配置密钥的普通测试构建仍可正常产出 zip 与 NSIS 安装包。

## 为什么加载远程地址而不是只打包 dist

1. **证书与同源**：面板走既有域名与 HTTPS 证书，WebView2 直接信任，不需要为桌面端单独开 CORS 或做本地代理；
2. **免更新**：前端改动部署即生效，桌面端只在壳能力变化时才需要重新发版；
3. **token 复用**：登录态存在 WebView2 的 origin 存储里，和浏览器一致的「一次输入、长期有效」。

## 无边框窗口与自绘顶栏

Windows 原生标题栏与面板自绘顶栏会叠出「黑色顶栏 + 重复标题」的双层观感，因此 `0.2.8` 起主窗口改为**无边框 + 前端自绘顶栏**：

- 构建参数：`WebviewWindowBuilder` 使用 `.decorations(false)`、`.shadow(true)`、`.resizable(true)`，**不再设置 `.theme(...)`**。窗口主题改由前端在拿到用户偏好后调用 `set_window_theme` 同步（`light` / `dark` / `system`），这样浅色主题下不会残留黑色原生框架；
- 升级兼容：`tauri-plugin-window-state` 的状态位同时剥离 `VISIBLE` 与 `DECORATIONS`，从 `0.2.7` 升级时即使 `window-state` 文件里存着 `decorated: true` 也不会被回写，避免原生黑框复活；
- **能力探测字段**：`get_desktop_config()` 返回的 `DesktopPublicConfig` 新增 `custom_titlebar: bool`，当前桌面壳固定为 `true`。前端**只在 `custom_titlebar === true` 时**才渲染自绘顶栏，这样旧版（`0.2.7`）桌面端访问新版服务端时不会出现「原生标题栏 + 自绘顶栏」双顶栏；
- **受控窗口命令**：拖动、最小化、最大化/还原、最大化状态读取、收起到托盘与主题同步全部经 Rust 封装命令，且**只操作 `"main"` 窗口**，生产路径零 `unwrap()`（缺窗口、系统调用失败均返回中文 `Err`）；这些命令同样计入 `REMOTE_DESKTOP_PERMISSIONS`，对已配置的精确 `server` origin 动态授权；
- 关闭语义不变：`window_close` 执行 `win.hide()` 收进托盘，与 `WindowEvent::CloseRequested` 的拦截行为一致，不会结束进程。

## 精确源动态权限与安全边界

- **精确源动态授权**：`crates/desktop/capabilities/default.json` 仅对 `local: true` 的 `main` 窗口开放权限；远程页面在 `ensure_remote_capability` 中通过 `CapabilityBuilder` **仅对已配置的精确 `server` origin** 动态授予受控桌面命令（含 `REMOTE_DESKTOP_PERMISSIONS` 中的多实例 OneBot IPC）与 `core:event:allow-listen` / `allow-unlisten`，绝不使用 `https://*` 静态通配符；
- **零裸露底层插件**：`tauri-plugin-updater`、`tauri-plugin-process` 与 `tauri-plugin-notification` 均不向前端开放原始插件权限（绝不授出 `notification:*`），所有更新检查/安装与系统 Toast 通知均经过 Rust 封装命令（通知命令做开关校验、控制字符剥离与长度限制）；
- **外部链接白名单**：`open_external_url` 仅放行 `https://github.com/Sakana07X/flashhub/` 前缀或已配置的精确 `server` origin，并拒绝内嵌凭据 URL；
- **原子落盘**：`desktop.json` 与 `offline-cache.json` 均采用 `.tmp` + `sync_all` + `rename` 原子写入；离线缓存上限为每类 200 条、总大小 ≤ 2 MiB。

## IPC 命令清单

`tauri.conf.json` 已开启 `"withGlobalTauri": true`，所有命令均在 `crates/desktop/permissions/offline.toml` 与 `crates/desktop/permissions/desktop.toml` 中声明，并同步授权至本地与精确远端源。

### 引导与配置

| 命令 | 入参 | 返回值 | 说明 |
| --- | --- | --- | --- |
| `get_desktop_config` | 无 | `DesktopPublicConfig` | 读取服务器与采集器公开配置（含脱敏的 `onebot_instances`，以及恒为 `true` 的 `custom_titlebar` 自绘顶栏探测位） |
| `test_server_url` | `{ url }` | `ServerProbeResult` | 规范化 URL 并请求 `GET /api/health`（5s 超时），返回服务端元数据或中文错误 |
| `save_server_url` | `{ url }` | `Promise<string>` | 校验、原子保存 `desktop.json`、注册精确源权限并导航至 `{server}/login` |
| `open_server_setup` | 无 | `Promise<void>` | 切回 `index.html?setup=1` 并显示主窗口 |
| `get_server_url` | 无 | `Promise<string>` | 返回已配置的有效服务器根地址（未配置返回空串） |
| `open_external_url` | `{ url }` | `Promise<void>` | 白名单校验后用系统默认浏览器打开链接 |

### 离线缓存与重连

| 命令 | 入参 | 返回值 | 说明 |
| --- | --- | --- | --- |
| `save_offline_cache` | `{ snapshot }` | `Promise<void>` | 写入本机离线快照（`important` / `pushes` 各 ≤ 200 条、总大小 ≤ 2 MiB） |
| `load_offline_cache` | 无 | `Promise<OfflineSnapshot \| null>` | 读取本地离线快照；不存在或损坏返回 `null` |
| `reconnect_server` | 无 | `Promise<boolean>` | 探测 `/api/health`（3s 超时），可达时导航至 `{server}/app/feed` |

### 自动更新

| 命令 | 入参 | 返回值 | 说明 |
| --- | --- | --- | --- |
| `get_app_version` | 无 | `Promise<string>` | 返回当前桌面端版本号 |
| `get_update_status` | 无 | `Promise<DesktopUpdateStatus>` | 返回当前更新状态（`state`、`last_checked_at`、策略 `mode` / `interval_hours`、新版本元信息与错误） |
| `save_update_config` | `{ config: { mode, interval_hours } }` | `Promise<DesktopUpdateStatus>` | 校验 `manual`/`auto` 与 `1..=720` 周期，原子写入 `desktop.json` 并立即唤醒调度器 |
| `check_update` | 无 | `Promise<DesktopUpdateStatus>` | 手动检查 GitHub Release 更新，更新缓存态并在 `manual` 发现新版时更新托盘与发送事件 |
| `install_update` | 无 | `Promise<void>` | 下载校验并安装更新，推送 `updater-progress` 事件后重启 |

### 窗口与自绘顶栏

| 命令 | 入参 | 返回值 | 说明 |
| --- | --- | --- | --- |
| `window_start_dragging` | 无 | `Promise<void>` | 在自绘顶栏按下时调用，走系统原生窗口拖动（无边框窗口唯一的拖动方式） |
| `window_minimize` | 无 | `Promise<void>` | 最小化主窗口 |
| `window_toggle_maximize` | 无 | `Promise<boolean>` | 已最大化则还原并返回 `false`，否则最大化并返回 `true` |
| `window_is_maximized` | 无 | `Promise<boolean>` | 读取主窗口当前是否最大化（用于刷新顶栏按钮图标） |
| `window_close` | 无 | `Promise<void>` | 收起到系统托盘（`win.hide()`），与关闭按钮的既有行为一致，不退出进程 |
| `set_window_theme` | `{ theme }` | `Promise<void>` | `theme` 仅接受 `light` / `dark` / `system`（大小写不敏感、自动 trim），`system` 表示跟随系统；非法值返回 `Err` |

### 本机采集中心（多实例 OneBot v11 + 微信）

| 命令 | 入参 | 返回值 | 说明 |
| --- | --- | --- | --- |
| `get_collectors_status` | 无 | `Promise<DesktopCollectorsStatus>` | 返回 `has_session_token`、`onebot_instances` 列表状态（含 `auth_mode`、连接态、`self_id`、`blocked_sends`、队列统计）、兼容字段 `qq_relay` 与 `wechat` 状态 |
| `sync_session_token` | `{ token }` | `Promise<DesktopCollectorsStatus>` | 同步当前登录会话令牌到采集管理器内存（绝不落盘或写日志）；首次同步时非阻塞拉起依赖会话的 `auto_start` 实例 |
| `save_onebot_instance` | `{ instance: OneBotInstanceInput }` | `Promise<DesktopPublicConfig>` | 新增或按 `id` 更新 OneBot 实例；空 `collector_token`/`access_token` 保留原值（`clear_access_token: true` 显式清空）；运行中实例安全重启生效 |
| `delete_onebot_instance` | `{ id }` | `Promise<DesktopPublicConfig>` | 先优雅停机再删除指定 OneBot 实例配置 |
| `start_onebot_instance` | `{ id }` | `Promise<DesktopCollectorsStatus>` | 启动指定 ID 的 OneBot v11 实例 |
| `stop_onebot_instance` | `{ id }` | `Promise<DesktopCollectorsStatus>` | 优雅停止指定 ID 的 OneBot v11 实例并释放端口与 SQLite WAL |
| `get_onebot_logs` | `{ id }` | `Promise<string[]>` | 返回指定实例最近 80 条已脱敏的运行日志 |
| `save_wechat_config` | `{ config: WechatConfigInput }` | `Promise<DesktopPublicConfig>` | 校验并保存微信采集配置（`enabled` 可省略以保留当前启用状态，开启 `auto_start` 自动置 `enabled=true`；空 `collector_token` 保留原值，`clear_collector_token: true` 清空，返回脱敏配置；运行中默认热重启，仅切到 `wx-bridge`、显式 `enabled=false` 或鉴权失效时停机） |
| `start_wechat_collector` | 无 | `Promise<DesktopCollectorsStatus>` | 启动微信 4.2.x 原生只读增量采集器 |
| `stop_wechat_collector` | 无 | `Promise<DesktopCollectorsStatus>` | 优雅停止微信原生采集器（有界 ≤3 秒停机并释放本地 SQLite 连接池） |
| `rescan_wechat_keys` | `{ payload: { manual_key } }` | `Promise<DesktopCollectorsStatus>` | 重扫微信进程内存/静态常量，或导入仅驻留内存的 `manual_key` 立即验真 |
| `capture_wechat_media_key` | 无 | `Promise<DesktopCollectorsStatus>` | 按需从只读内存捕获微信 16 字节图片解密密钥（运行中或未启动态均可调用，仅驻留内存） |
| `get_wechat_logs` | 无 | `Promise<string[]>` | 返回最近 80 条已脱敏的微信采集运行日志 |
| `save_collector_config` | `{ relay, wechat }` | `Promise<DesktopPublicConfig>` | 旧版单实例保存接口（向后兼容，同步更新对应 `onebot_instances` 条目） |
| `start_qq_relay` | 无 | `Promise<DesktopCollectorsStatus>` | 旧版单实例启动接口（启动首条 OneBot 实例） |
| `stop_qq_relay` | 无 | `Promise<DesktopCollectorsStatus>` | 旧版单实例停止接口（停止全部运行中实例） |
| `probe_wx_bridge` | 无 | `Promise<DesktopCollectorsStatus>` | 探测微信 `wx-bridge`（3s 超时）并更新可达性 |
| `get_collector_logs` | 无 | `Promise<string[]>` | 旧版日志接口（读取首条实例最近 80 条已脱敏日志） |

### 系统通知

| 命令 | 入参 | 返回值 | 说明 |
| --- | --- | --- | --- |
| `save_notification_config` | `{ config: { enabled } }` | `Promise<DesktopPublicConfig>` | 校验并原子保存桌面端原生系统 Toast 通知开关配置 |
| `send_desktop_notification` | `{ title, body }` | `Promise<boolean>` | 受控弹出系统 Toast（校验 `notifications.enabled`，剥离控制字符并限制 `title <= 120`、`body <= 400` 字符） |

## 构建与分发

`tauri.conf.json` 中的 `frontendDist` 指向 `../../web/dist`（`devUrl` 为 `http://localhost:5173`）。编译或打包桌面端前，需先构建前端产物以便嵌入内置引导与离线页：

```bash
cd web && npm run build && cd ..

# 开发运行（debug）
cargo run -p flash-hub-desktop

# 发布版可执行文件
cargo build --release -p flash-hub-desktop
```

打 NSIS 安装包需要 Tauri CLI（`@tauri-apps/cli@2 build --bundles nsis`），详见 `.github/workflows/release.yml`。

`tauri.conf.json` 的 `bundle.windows.nsis.installerHooks` 指向 `nsis/hooks.nsh`（相对 `crates/desktop/tauri.conf.json` 所在目录），其中只定义 `NSIS_HOOK_PREINSTALL`：若 `$INSTDIR\flash-hub-desktop.exe` 已存在，覆盖写入前先 `Sleep 300` 让出 300ms 等系统释放文件句柄。该钩子不结束任何进程、不按进程名匹配，也不读写安装目录以外的文件。
