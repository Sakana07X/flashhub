# 桌面端（Windows / Tauri 2）

## 定位

桌面端不是第二个前端，而是一个**常驻壳**：窗口里跑的就是服务器上的同一份面板（同源、同 token、同缓存语义），额外承担本机才能做的事——托盘、开机自启、QQ／微信采集进程的启停与状态上报。

当前阶段（M9，见 `crates/desktop/src/main.rs`）：

- Tauri 2 + WebView2，窗口 1120×760（最小 900×600），深色主题；
- 已实现单实例（`tauri-plugin-single-instance`）、窗口位置与尺寸记忆（`tauri-plugin-window-state`）、系统托盘（显示窗口 / 重载 / 浏览器打开 / 开机启动 / 退出，关窗默认收进托盘）与开机自启（`tauri-plugin-autostart`）；
- 窗口直接加载远程面板地址，**正常在线时不依赖本地静态拷贝**，不会出现「桌面端版本落后于服务器」的漂移；
- 面板地址可由 `%APPDATA%\flashhub\desktop.json` 覆盖，字段 `server`：

```json
{ "server": "https://flashhub.example.com:8443" }
```

未配置时回落到编译期默认地址（`crates/desktop/src/main.rs` 的 `DEFAULT_SERVER`）。

## 为什么加载远程地址而不是打包 dist

1. **证书与同源**：面板走既有域名与 Let's Encrypt 证书，WebView2 直接信任，不需要为桌面端单独开 CORS 或做本地代理；
2. **免更新**：前端改动部署即生效，桌面端只在壳能力变化时才需要重新发版；
3. **token 复用**：登录态存在 WebView2 的 origin 存储里，和浏览器一致的「一次输入、长期有效」。

当前阶段仍以在线直连为主；按 2026-12-04 定案的 **M9b 离线兜底** 规划，后续将在启动时增加 `HEAD /api/health`（3s 超时）探测：服务器可达时直连远程面板，不可达时回退加载内置 `web/dist` 离线页并从 IndexedDB 读取最近 200 条缓存的重要消息与推送记录（见 `docs/plan.md` §7.1）。

## 验收（本机已做）

- `cargo build -p flash-hub-desktop` 通过（tauri 2.13 / tao 0.38 / webview2-com 0.39）；
- 启动后窗口标题「FlashHub 消息中枢」，正确渲染面板登录卡与极光背景，说明远程地址与 TLS 均通。

## 构建与分发

```bash
# 开发运行（debug）
cargo run -p flash-hub-desktop

# 发布版可执行文件
cargo build --release -p flash-hub-desktop
# 产物：target/release/flash-hub-desktop.exe
```

打 NSIS 安装包需要 Tauri CLI（`npm i -D @tauri-apps/cli` 或 `cargo install tauri-cli --version "^2"`），本机尚未安装；一阶段先分发免安装 exe。

## 后续（按依赖顺序）

> 注：托盘收进、单实例、窗口状态记忆与开机自启已在 `crates/desktop/src/main.rs` 实现；`.github/workflows/release.yml` 已配置 Windows NSIS 安装包构建（`@tauri-apps/cli@2 build --bundles nsis`）。

1. **M9b 离线兜底**：启动时 `HEAD /api/health`（3s 超时）探测，不可达时加载内置离线页 + IndexedDB 只读缓存（最近 200 条）；
2. **NSIS 安装包实测**：基于 Release 流水线产出的安装程序做本机安装与升级验证；
3. **采集 supervisor（Q3）**：桌面端按配置拉起 QQ 采集后端（OneBot 客户端）与微信采集器，监控健康、失败重启，状态通过 `POST /api/ingest` 与 `/api/status` 的 `collectors` 字段回传；
4. **通知**：面板的 Web Push 之外，桌面端可用系统 toast（`tauri-plugin-notification`），把「重要消息」推到 Windows 通知中心。

## 许可边界（复述）

桌面端**只做进程编排**：不打包、不修改任何第三方采集二进制。SnowLuma 的 native 组件是独立专有组件（其 LICENSE v1.0 第 5 条），发行包内一律不含；用户自备目录时，桌面端只负责启动与传参。
