# 部署手册

## 一、服务器（Linux）

### 1.1 前置

| 项 | 要求 |
|---|---|
| 系统 | 任意带 systemd 的 Linux（Debian 12 / Ubuntu 22.04+ / Alibaba Cloud Linux 3 均可） |
| 内存 | ≥ 1GB（FlashHub 常驻约 40–80MB） |
| 二进制 | `flash-hub-server`（x86_64-unknown-linux-gnu，静态链接或带 glibc） |
| 反向代理 | nginx 或 caddy |
| 外部依赖 | 能出网访问你的 LLM 端点 |

**不需要** Node.js / Python / 数据库服务——SQLite 内嵌。

### 1.2 目录与用户

    sudo useradd --system --home-dir /var/lib/flashhub --shell /usr/sbin/nologin flashhub
    sudo mkdir -p /opt/flashhub/releases /var/lib/flashhub/data /var/lib/flashhub/media
    sudo chown -R flashhub:flashhub /var/lib/flashhub
    sudo chmod 700 /var/lib/flashhub

### 1.3 安装

    V=0.1.0
    sudo mkdir -p /opt/flashhub/releases/$V
    sudo cp flash-hub-server /opt/flashhub/releases/$V/
    sudo cp -r web/dist /opt/flashhub/releases/$V/web
    sudo ln -sfn /opt/flashhub/releases/$V /opt/flashhub/current
    sudo chown -R root:root /opt/flashhub/releases/$V
    sudo chmod -R u=rwX,go=rX /opt/flashhub/releases/$V

### 1.4 配置

    sudo mkdir -p /etc/flashhub
    sudo cp config.example.toml /etc/flashhub/config.toml
    sudo chmod 600 /etc/flashhub/config.toml

    # LLM 密钥
    printf '%s' 'sk-...' | sudo tee /etc/flashhub/llm.key >/dev/null
    sudo chmod 600 /etc/flashhub/llm.key

    # 采集端令牌（随机 32 字节）
    head -c 32 /dev/urandom | base64 | sudo tee /etc/flashhub/collector.token >/dev/null
    sudo chmod 600 /etc/flashhub/collector.token

### 1.5 systemd

/etc/systemd/system/flashhub.service：

    [Unit]
    Description=FlashHub message hub
    After=network-online.target
    Wants=network-online.target

    [Service]
    Type=simple
    User=flashhub
    Group=flashhub
    WorkingDirectory=/opt/flashhub/current
    Environment=RUST_LOG=info
    ExecStart=/opt/flashhub/current/flash-hub-server --config /etc/flashhub/config.toml
    Restart=on-failure
    RestartSec=5
    TimeoutStopSec=30
    UMask=0077
    StateDirectory=flashhub
    StateDirectoryMode=0700
    ReadWritePaths=/var/lib/flashhub
    NoNewPrivileges=true
    PrivateTmp=true
    ProtectSystem=strict
    ProtectHome=true
    MemoryHigh=384M
    MemoryMax=512M

    [Install]
    WantedBy=multi-user.target

    sudo systemctl daemon-reload
    sudo systemctl enable --now flashhub

### 1.6 反向代理（nginx 片段）

    server {
        listen 8443 ssl http2;
        server_name hub.example.org;

        # 证书路径按本机实际证书替换，示例复用既有证书
        ssl_certificate     /etc/nginx/ssl/flashhub.crt;
        ssl_certificate_key /etc/nginx/ssl/flashhub.key;

        client_max_body_size 20m;
        proxy_buffering off;
        proxy_request_buffering off;
        proxy_read_timeout 120s;

        location / {
            proxy_pass http://127.0.0.1:8080;
            proxy_http_version 1.1;
            proxy_set_header Host $http_host;
            proxy_set_header X-Real-IP $remote_addr;
            proxy_set_header Connection "";
        }

        # SSE 必须关闭缓冲
        location /api/events {
            proxy_pass http://127.0.0.1:8080;
            proxy_http_version 1.1;
            proxy_buffering off;
            proxy_cache off;
            proxy_set_header Connection "";
            proxy_read_timeout 3600s;
        }
    }

### 1.7 验收

    curl -fsS http://127.0.0.1:8080/api/health
    curl -fsS -H "Authorization: Bearer <token>" https://hub.example.org/api/status

## 二、QQ 接入（SnowLuma）

1. 在服务器上部署 SnowLuma（协议侧二进制或 Docker），锁版本
2. 配置反向 WS 地址指向本服务：

    小号 ws://127.0.0.1:6199/onebot/small
    大号 ws://127.0.0.1:6199/onebot/big

3. 各实例配置 HTTP API 端口（5700 / 5701），对应 config.toml 的 http 字段
4. 扫码登录，小号加入需要监控的群
5. 面板看板（Dashboard）确认消息入库与推送计数；`/api/status` 的 `onebot` 字段当前固定返回 `unknown`，实时在线态展示待实现

注意：大号实例 role=readonly，代码层会拒绝其所有发送调用。

## 三、Windows 采集端

### 3.1 安装

1. 安装 `flash-hub-desktop-setup-x.y.z.exe`（Tauri 打包）
2. 首次启动填写：服务器地址、collector-token、微信进程路径
3. 选择要采集的群（白名单）
4. 勾选「开机自启」「关闭窗口时最小化到托盘」

### 3.2 wx-bridge

采集端通过 `http://127.0.0.1:9000` 访问本地桥。两种部署方式：

| 方式 | 做法 |
|---|---|
| 内置 | 采集端启动时拉起自带的桥进程 |
| 独立 | 手动运行桥，采集端只连端口 |

桥返回格式（由采集端归一化）：

    {"ok":true,"msgs":[
      {"msg_id":"8812345678","group_id":"123@chatroom","group_name":"实验室群",
       "sender_id":"wxid_abc","sender_name":"张三","type":"text",
       "text":"明天10点集合","ts":1764899999000,
       "media":[{"kind":"image","path":"C:\\wx\\img\\a.jpg"}]}
    ]}

### 3.3 队列与重试

- 本地队列：`%LOCALAPPDATA%\flashhub\queue.sqlite`，保留 3 天
- 上报失败：1s / 4s / 16s / 60s 退避
- 心跳：采集端心跳上报与面板在线/离线展示均为待实现项（`/api/status` 的 `collectors` 目前为空数组占位）

## 四、升级与备份

升级：

    V=0.1.1
    # 解包到新版本目录 → 停止服务 → 备份 → 切换软链 → 启动
    sudo systemctl stop flashhub
    sudo mkdir -p /var/lib/flashhub/backups
    sudo tar -czf /var/lib/flashhub/backups/flashhub-$(date +%F-%H%M%S).tar.gz -C /var/lib/flashhub data media
    sudo ln -sfn /opt/flashhub/releases/$V /opt/flashhub/current
    sudo systemctl start flashhub

备份内容：`data`（SQLite 主库）与 `media`（媒体文件）两个目录，停服后打包即为一致快照；需要逐份留档时也可用 `cp -a` 复制目录。命令行 `backup` 子命令尚未实现，待后续补齐。

恢复：使用全新数据目录，不要直接覆盖运行库。

### 4.1 服务端在线自动/手动更新（systemd `.path` 特权分离）

为保持 `flash-hub-server` 以非特权 `User=flashhub` 运行而不使用 `sudo`，服务端更新采用 **特权分离** 架构：

- `flash-hub-server` 仅负责向 GitHub Release 查询新版、流式下载 `flash-hub-<ver>-linux-musl-x86_64.tar.gz`（上限 100 MiB）与 `.sha256` 校验，并通过后落盘至 `/var/lib/flashhub/update/pending.json`；
- 独立的 root `systemd .path` 监听 `pending.json` 出现，触发 `flashhub-updater.service` 执行 `/usr/local/sbin/flashhub-apply-update` 完成解包、冷备、切换 `/opt/flashhub/current` 软链与健康验收。

#### 安装步骤

```bash
# 1. 创建更新目录并授权给 flashhub 用户
sudo mkdir -p /var/lib/flashhub/update
sudo chown flashhub:flashhub /var/lib/flashhub/update
sudo chmod 700 /var/lib/flashhub/update

# 2. 安装特权助手脚本与 systemd 单元
sudo install -m 0755 deploy/flashhub-apply-update.sh /usr/local/sbin/flashhub-apply-update
sudo cp deploy/flashhub-updater.path deploy/flashhub-updater.service /etc/systemd/system/

# 3. 启用监听单元（需确保 nginx root 指向 /opt/flashhub/current/web）
sudo systemctl daemon-reload
sudo systemctl enable --now flashhub-updater.path
```

#### 自动回滚说明

`flashhub-apply-update` 在切换 `/opt/flashhub/current` 软链并启动 `flashhub.service` 后，会持续执行最长约 30 秒 `/api/health` 健康探测（`http://127.0.0.1:8080/api/health`，单次超时 2 秒）：

- 若在 30 秒内健康检查通过：将 `{"ok":true,...}` 写入 `/var/lib/flashhub/update/result.json`（属主 `flashhub:flashhub`），并清理临时安装包与 `applying.json`；
- 若启动失败或 30 秒内健康检查超时：**自动将 `/opt/flashhub/current` 回滚到更新前的旧版本目录**并重启 `flashhub.service`，同时把失败原因写入 `result.json`（`ok: false`）供管理面板展示。

## 五、与现有业务隔离

| 项 | 本服务 | 说明 |
|---|---|---|
| 端口 | 8080 / 6199 / 8443 | 不与其他服务冲突 |
| 目录 | /opt/flashhub、/var/lib/flashhub | 独立 |
| 用户 | flashhub | 无登录 shell |
| nginx | 只新增一个 conf.d 文件 | 不修改现有 vhost |

卸载：停服务 → 删 unit → 删 /opt/flashhub 与 /var/lib/flashhub → 删 nginx 片段，零残留。
