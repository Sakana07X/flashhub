# 部署手册

## 一、服务器（Linux）

### 1.1 前置

| 项 | 要求 |
|---|---|
| 系统 | 任意带 systemd 的 Linux（Debian 12 / Ubuntu 22.04+ / Alibaba Cloud Linux 3 均可） |
| 内存 | ≥ 1GB（im-hub 常驻约 40–80MB） |
| 二进制 | `im-hub-server`（x86_64-unknown-linux-gnu，静态链接或带 glibc） |
| 反向代理 | nginx 或 caddy |
| 外部依赖 | 能出网访问你的 LLM 端点 |

**不需要** Node.js / Python / 数据库服务——SQLite 内嵌。

### 1.2 目录与用户

    sudo useradd --system --home-dir /var/lib/im-hub --shell /usr/sbin/nologin im-hub
    sudo mkdir -p /opt/im-hub/releases /var/lib/im-hub/data /var/lib/im-hub/media
    sudo chown -R im-hub:im-hub /var/lib/im-hub
    sudo chmod 700 /var/lib/im-hub

### 1.3 安装

    V=0.1.0
    sudo mkdir -p /opt/im-hub/releases/$V
    sudo cp im-hub-server /opt/im-hub/releases/$V/
    sudo cp -r web/dist /opt/im-hub/releases/$V/web
    sudo ln -sfn /opt/im-hub/releases/$V /opt/im-hub/current
    sudo chown -R root:root /opt/im-hub/releases/$V
    sudo chmod -R u=rwX,go=rX /opt/im-hub/releases/$V

### 1.4 配置

    sudo mkdir -p /etc/im-hub
    sudo cp config.example.toml /etc/im-hub/config.toml
    sudo chmod 600 /etc/im-hub/config.toml

    # LLM 密钥
    printf '%s' 'sk-...' | sudo tee /etc/im-hub/llm.key >/dev/null
    sudo chmod 600 /etc/im-hub/llm.key

    # 采集端令牌（随机 32 字节）
    head -c 32 /dev/urandom | base64 | sudo tee /etc/im-hub/collector.token >/dev/null
    sudo chmod 600 /etc/im-hub/collector.token

### 1.5 systemd

/etc/systemd/system/im-hub.service：

    [Unit]
    Description=im-hub message hub
    After=network-online.target
    Wants=network-online.target

    [Service]
    Type=simple
    User=im-hub
    Group=im-hub
    WorkingDirectory=/opt/im-hub/current
    Environment=RUST_LOG=info
    ExecStart=/opt/im-hub/current/im-hub-server --config /etc/im-hub/config.toml
    Restart=on-failure
    RestartSec=5
    TimeoutStopSec=30
    UMask=0077
    StateDirectory=im-hub
    StateDirectoryMode=0700
    ReadWritePaths=/var/lib/im-hub
    NoNewPrivileges=true
    PrivateTmp=true
    ProtectSystem=strict
    ProtectHome=true
    MemoryHigh=384M
    MemoryMax=512M

    [Install]
    WantedBy=multi-user.target

    sudo systemctl daemon-reload
    sudo systemctl enable --now im-hub

### 1.6 反向代理（nginx 片段）

    server {
        listen 18445 ssl http2;
        server_name hub.example.org;

        ssl_certificate     /etc/nginx/ssl/hub.crt;
        ssl_certificate_key /etc/nginx/ssl/hub.key;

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
5. 面板「状态」页确认两个实例均 online

注意：大号实例 role=readonly，代码层会拒绝其所有发送调用。

## 三、Windows 采集端

### 3.1 安装

1. 安装 `im-hub-desktop-setup-x.y.z.exe`（Tauri 打包）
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

- 本地队列：`%LOCALAPPDATA%\im-hub\queue.sqlite`，保留 3 天
- 上报失败：1s / 4s / 16s / 60s 退避
- 心跳：每 60s，面板显示在线/离线

## 四、升级与备份

升级：

    V=0.1.1
    # 解包到新版本目录 → 停止服务 → 备份 → 切换软链 → 启动
    sudo systemctl stop im-hub
    sudo -u im-hub /opt/im-hub/current/im-hub-server backup \
      --data /var/lib/im-hub/data --out /var/lib/im-hub/backups
    sudo ln -sfn /opt/im-hub/releases/$V /opt/im-hub/current
    sudo systemctl start im-hub

备份内容：SQLite 全量 + media 索引（不含媒体原图时可加 `--no-media`）。

恢复：使用全新数据目录，不要直接覆盖运行库。

## 五、与现有业务隔离

| 项 | 本服务 | 说明 |
|---|---|---|
| 端口 | 8080 / 6199 / 18445 | 不与其他服务冲突 |
| 目录 | /opt/im-hub、/var/lib/im-hub | 独立 |
| 用户 | im-hub | 无登录 shell |
| nginx | 只新增一个 conf.d 文件 | 不修改现有 vhost |

卸载：停服务 → 删 unit → 删 /opt/im-hub 与 /var/lib/im-hub → 删 nginx 片段，零残留。
