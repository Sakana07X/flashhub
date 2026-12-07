# 桌面端（Windows / Tauri 2）

## 定位

桌面端不是第二个前端，而是一个**常驻壳**：窗口里跑的就是服务器上的同一份面板（同源、同 token、同缓存语义），额外承担本机才能做的事——托盘、开机自启、离线健康探测与本地快照桥接，以及后续的采集进程编排。

当前阶段（M9b 离线兜底壳能力已实现，见 `crates/desktop/src/main.rs` 与 `crates/desktop/src/offline.rs`）：

- Tauri 2 + WebView2，窗口 1120×760（最小 900×600），深色主题；
- 已实现单实例（`tauri-plugin-single-instance`）、窗口位置与尺寸记忆（`tauri-plugin-window-state`）、系统托盘（显示窗口 / 重载 / 浏览器打开 / 开机启动 / 退出，关窗默认收进托盘）与开机自启（`tauri-plugin-autostart`）；
- **启动健康探测**：启动时先对 `{server_url}/api/health` 发起 `HEAD` 请求（3 秒超时；若后端返回 `405` 则在剩余超时内回落一次 `GET`）：
  - **在线**：窗口通过 `WebviewUrl::External(server_url)` 直连远程面板，**不依赖本地静态拷贝**；
  - **离线**：窗口回落加载内置 `web/dist` 的 `WebviewUrl::App("index.html?offline=1")`，避免白屏；
- **托盘「重新加载面板」**：点击后不再无条件刷新当前页，而是先异步探测 `/api/health`（3 秒超时）——服务器恢复可达时自动导航回 `server_url`（或原地刷新）；仍不可达时切至/刷新 `index.html?offline=1`；
- 面板地址可由 `%APPDATA%\flashhub\desktop.json` 覆盖，字段 `server`：

```json
{ "server": "https://flashhub.example.com:8443" }
```

未配置时回落到编译期默认地址（`crates/desktop/src/main.rs` 的 `DEFAULT_SERVER`）。

## 为什么加载远程地址而不是只打包 dist

1. **证书与同源**：面板走既有域名与 Let's Encrypt 证书，WebView2 直接信任，不需要为桌面端单独开 CORS 或做本地代理；
2. **免更新**：前端改动部署即生效，桌面端只在壳能力变化时才需要重新发版；
3. **token 复用**：登录态存在 WebView2 的 origin 存储里，和浏览器一致的「一次输入、长期有效」。

## M9b 离线快照桥接与 Tauri IPC 契约

由于 WebView2 对远程源（`https://<domain>:8443`）与内置离线页源（Windows 下为 `http://tauri.localhost`）执行跨源存储隔离，离线页无法直接读取在线页的 IndexedDB。桌面壳为此提供本地只读快照文件桥接，路径固定由壳侧决定（禁止前端传参指定路径）：

- Windows：`%LOCALAPPDATA%\flashhub\offline-cache.json`
- Linux / macOS：`$XDG_DATA_HOME/flashhub/offline-cache.json`（回落 `$HOME/.local/share/flashhub/offline-cache.json`）

### 约束与安全边界

- **写入限制**：`important` 与 `pushes` 各自截断保留最多 **200** 条；序列化后总大小严格限制 **≤ 2 MiB**（超出直接拒绝写入）；写入时先落 `.tmp` 临时文件并 `sync_all`，再原子 `rename` 替换。
- **读取容错**：缓存文件不存在或 JSON 损坏时返回 `Ok(None)`，不崩溃。
- **最小权限模型**：
  - `crates/desktop/capabilities/default.json` 仅对 `local: true` 的 `main` 窗口开放 `core:default` 与 4 个离线桥接命令；
  - 远程面板（`local: false`）在启动时由 Rust 端通过 `app.add_capability(CapabilityBuilder::...)` 动态注册，**仅对配置出的精确 `server_url` origin** 开放 `allow-save-offline-cache`（不使用 `https://*` 等静态通配权限）。
- `crates/desktop/tauri.conf.json` 已开启 `"withGlobalTauri": true`，前端可通过 `window.__TAURI__.core.invoke(...)` 或 `window.__TAURI_INTERNALS__.invoke(...)` 调用下列命令。

### IPC 命令清单

#### 1. `save_offline_cache`

- **调用方**：在线远程面板（或本地页）
- **入参**：`{ snapshot: OfflineSnapshot }`
  ```json
  {
    "snapshot": {
      "synced_at": 1760000000,
      "important": [ ... ],
      "pushes": [ ... ]
    }
  }
  ```
  - `synced_at`: `number`（Unix 秒或毫秒时间戳，由前端约定并回显）
  - `important`: `Array<object>`（最多保留 200 条）
  - `pushes`: `Array<object>`（最多保留 200 条）
- **返回**：`Promise<void>`（失败时 reject 错误字符串）

#### 2. `load_offline_cache`

- **调用方**：内置离线页（`index.html?offline=1`）
- **入参**：无
- **返回**：`Promise<OfflineSnapshot | null>`（无缓存或缓存损坏时返回 `null`）

#### 3. `reconnect_server`

- **调用方**：内置离线页「重试连接」按钮
- **入参**：无
- **行为**：立即探测 `HEAD {server_url}/api/health`（3 秒超时）；若可达则将 `main` 窗口导航回 `server_url` 并返回 `true`，否则返回 `false`
- **返回**：`Promise<boolean>`

#### 4. `get_server_url`

- **调用方**：内置离线页
- **入参**：无
- **返回**：`Promise<string>`（当前生效的服务器根地址，已去除末尾 `/`）

## 构建与分发

`tauri.conf.json` 中的 `frontendDist` 指向 `../../web/dist`（`devUrl` 为 `http://localhost:5173`）。发布构建或启用 `custom-protocol` 特性前，需先构建前端产物以便嵌入离线回落页：

```bash
# 先生成前端静态资源（离线页载体）
cd web && npm run build && cd ..

# 开发运行（debug）
cargo run -p flash-hub-desktop

# 发布版可执行文件
cargo build --release -p flash-hub-desktop
# 产物：target/release/flash-hub-desktop.exe
```

打 NSIS 安装包需要 Tauri CLI（`npm i -D @tauri-apps/cli` 或 `cargo install tauri-cli --version "^2"`），`.github/workflows/release.yml` 已配置 Windows NSIS 安装包构建（`@tauri-apps/cli@2 build --bundles nsis`）。

## 后续（按依赖顺序）

1. **M9b 前端离线页适配**：在 `web/src/offline.ts` 与视图层接入 `save_offline_cache` / `load_offline_cache` / `reconnect_server` / `get_server_url`，离线模式下展示「离线 · 最后同步 xx:xx」及缓存条数；
2. **NSIS 安装包实测**：基于 Release 流水线产出的安装程序做本机安装与升级验证；
3. **采集 supervisor（Q3）**：桌面端按配置拉起 QQ 采集后端（OneBot 客户端）与微信采集器，监控健康、失败重启，状态通过 `POST /api/ingest` 与 `/api/status` 的 `collectors` 字段回传；
4. **通知**：面板的 Web Push 之外，桌面端可用系统 toast（`tauri-plugin-notification`），把「重要消息」推到 Windows 通知中心。

## 许可边界（复述）

桌面端**只做进程编排**：不打包、不修改任何第三方采集二进制。SnowLuma 的 native 组件是独立专有组件（其 LICENSE v1.0 第 5 条），发行包内一律不含；用户自备目录时，桌面端只负责启动与传参。
