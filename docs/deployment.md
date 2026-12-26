# Rust WVP 生产环境 Docker 部署指南

本文档记录在 Linux 服务器（以 openEuler 22.03 / Debian / Ubuntu / CentOS 等常见发行版为例）通过 Docker Compose 从零部署 **Rust WVP + ZLMediaKit + Redis + PostgreSQL + Nginx** 全栈的完整流程、只读根分区等异常环境修复方案、配置模板与全链路验收步骤。

> [!IMPORTANT]
> 本文所有配置中的 `<SERVER_IP>`、`<ZLM_SECRET>`、`<WVP_HOOK_KEY>`、`<WVP_CLUSTER_KEY>`、`<POSTGRES_PASSWORD>`、`<HARBOR_HOST>`、`<HARBOR_USER>`、`<HARBOR_PASSWORD>` 均为占位符，部署时请替换为实际环境值或高熵随机密钥，严禁将真实凭据提交到 Git 仓库。
>
> 日常版本升级、备份恢复演练与回滚 SOP 请另见 [服务更新与回滚文档](upgrade-and-ops.md)；部署完成后的功能操作请参见 [系统使用说明（含截图）](user-guide.md)。

---

## 1. 部署架构与端口规划

为避免 GB/T 28181 SIP 信令、动态 RTP 收流端口段（`30000-30500`）与 WebRTC UDP 媒体经过容器 NAT 导致 SDP 地址错位或端口映射膨胀，**信令与流媒体服务采用 `network_mode: host`，数据库与内部 Hook 入口严格绑定回环地址 `127.0.0.1`**：

```mermaid
flowchart LR
  Browser["浏览器 / 第三方调用方"] -->|"HTTP 80 (Web UI / API / SSE / /rtp/)"| Nginx["Nginx (host:80)"]
  Camera["国标 IPC / NVR"] -->|"SIP 5060 (UDP/TCP)"| Wvp["wvp-server (host:18080/5060)"]
  Camera -->|"RTP 30000-30500 (UDP/TCP)"| Zlm["ZLMediaKit (host:9080)"]
  Browser -.->|"WebRTC 8000 (UDP/TCP)"| Zlm
  Nginx -->|"/api /healthz /"| Wvp
  Nginx -->|"/rtp/ (WS-FLV/WS-TS/HLS)"| Zlm
  Zlm -->|"Hook -> 127.0.0.1:18081"| NginxHook["Nginx Hook Ingress (127.0.0.1:18081)"]
  NginxHook -->|"注入 x-wvp-hook 头"| Wvp
  Wvp -->|"API 127.0.0.1:9080"| Zlm
  Wvp -->|"会话 127.0.0.1:6379"| Redis["Redis (127.0.0.1:6379)"]
  Wvp -->|"SQLite data/wvp.db / 可选 PG"| Pg["PostgreSQL (127.0.0.1:5432)"]
```

### 端口规划表

| 服务 | 端口 / 协议 | 监听地址 | 用途说明 | 暴露范围 |
| --- | --- | --- | --- | --- |
| Nginx | `80/tcp`（可选 `443/tcp`） | `0.0.0.0` | 管理端页面、API、SSE 事件流、`/rtp/` 媒体反代 | 外部业务网 |
| Nginx Hook 入口 | `18081/tcp` | `127.0.0.1` | 专供本机 ZLM 回调并自动注入 `x-wvp-hook` 密钥头 | 仅本机回环 |
| wvp-server | `18080/tcp` | `0.0.0.0`（或 `127.0.0.1`） | Rust WVP HTTP API 与 `/healthz` | 内部 / 可选直连 |
| wvp-server SIP | `5060/udp`, `5060/tcp` | `<SERVER_IP>` | GB/T 28181 信令监听（配置首个设备密码后自动启动） | 设备接入网 |
| ZLMediaKit HTTP | `9080/tcp`（TLS `5443/tcp`） | `0.0.0.0` | ZLM REST API 与媒体直出（避让 80 端口） | 内网 / 可选外网 |
| ZLMediaKit 媒体 | `1935/tcp`, `554/tcp`, `9000/udp` | `0.0.0.0` | RTMP / RTSP / SRT 推拉流 | 媒体接入网 |
| ZLMediaKit WebRTC | `8000/udp`, `8000/tcp` | `0.0.0.0` | WebRTC 媒体与 ICE 通信 | 浏览器可达网 |
| ZLMediaKit RTP | `10000/tcp+udp`, `30000-30500/tcp+udp` | `0.0.0.0` | 国标单端口与动态 RTP/PS 收流端口段 | 设备接入网 |
| Redis | `6379/tcp` | `127.0.0.1` | 共享会话后端（Sa-Token RedisStore） | 仅本机回环 |
| PostgreSQL | `5432/tcp` | `127.0.0.1` | 生产扩展数据库 / 迁移目标库 | 仅本机回环 |

> [!NOTE]
> 公网 `80` 端口的 Nginx 配置会显式对 `/hooks/` 与 `/internal/` 返回 `403`，防止外部伪造 ZLM 回调或集群转发请求。

---

## 2. 前置检查与防火墙

登录目标服务器后先检查系统资源、磁盘挂载状态、Docker 版本及端口占用：

```bash
uname -a
df -hT
free -h
mount | grep ' / '
docker --version && docker compose version
ss -tulnp | grep -E ':(80|443|554|1935|5060|5432|6379|8000|9000|9080|10000|18080|18081) ' || true
```

若启用了 `firewalld` / `ufw` / 云安全组，请放行业务网与设备网所需端口（切勿放行 `5432`、`6379`、`18081`）：

```bash
# firewalld 示例（仅在 firewalld 运行时执行）
firewall-cmd --permanent --add-port=80/tcp
firewall-cmd --permanent --add-port=443/tcp
firewall-cmd --permanent --add-port=5060/udp
firewall-cmd --permanent --add-port=5060/tcp
firewall-cmd --permanent --add-port=1935/tcp
firewall-cmd --permanent --add-port=554/tcp
firewall-cmd --permanent --add-port=8000/udp
firewall-cmd --permanent --add-port=8000/tcp
firewall-cmd --permanent --add-port=9080/tcp
firewall-cmd --permanent --add-port=10000/udp
firewall-cmd --permanent --add-port=10000/tcp
firewall-cmd --permanent --add-port=30000-30500/udp
firewall-cmd --permanent --add-port=30000-30500/tcp
firewall-cmd --reload
```

---

## 3. 异常环境排障：根分区只读（EXT4 错误）时的 Docker 无损修复

部分长期运行的生产宿主机可能因根分区 `/` 出现 EXT4 文件系统错误被内核自动降级为只读（`mount | grep ' / '` 含 `ro`，`dmesg` 可见 `ext4_get_inode_loc` / `Remounting filesystem read-only`），此时直接启动系统 `docker.service` 会报错：

- `chmod /var/lib/docker: read-only file system`
- 无法写入 `/etc/docker/daemon.json`、`/tmp`、`/root/.docker`

> [!CAUTION]
> **切勿对已报 EXT4 错误的根分区强行执行 `mount -o remount,rw /`**，否则可能导致严重数据损坏；若原系统 `/usr/bin/containerd` 仍在托管存量业务容器，也**严禁杀掉原有 `containerd` 进程**。

### 3.1 免重启无损恢复方案（将 Docker 迁移至健康 `/home` 分区）

确认 `/home` 为可读写健康分区且有足够空间（建议 ≥ 20 GiB），`/run` 为可写 `tmpfs`：

```bash
mkdir -p /home/wvp-docker/{data,containerd,tmp,docker-cli-config} /run/wvp-containerd /run/wvp-docker
```

1. 写入独立的 `containerd` 配置 `/home/wvp-docker/containerd.toml`（与原有系统 `containerd` 彻底隔离）：

```toml
version = 2
root = "/home/wvp-docker/containerd"
state = "/run/wvp-containerd"

[grpc]
  address = "/run/wvp-containerd/containerd.sock"
```

2. 写入独立的 `dockerd` 配置 `/home/wvp-docker/daemon.json`（避开默认网段冲突并配置镜像加速与私有仓库）：

```json
{
  "data-root": "/home/wvp-docker/data",
  "exec-root": "/run/wvp-docker",
  "bip": "172.30.0.1/24",
  "default-address-pools": [
    { "base": "172.31.0.0/16", "size": 24 }
  ],
  "insecure-registries": ["<HARBOR_HOST>:10000"],
  "registry-mirrors": ["https://docker.m.daocloud.io"],
  "log-driver": "json-file",
  "log-opts": {
    "max-size": "20m",
    "max-file": "5"
  }
}
```

3. 在可写的内存 systemd 运行时目录 `/run/systemd/system/` 创建独立 `wvp-containerd.service` 与 `docker.service` 覆盖单元：

```bash
cat > /run/systemd/system/wvp-containerd.service <<'EOF'
[Unit]
Description=Isolated containerd for Rust WVP on healthy /home partition
After=network.target local-fs.target

[Service]
ExecStart=/usr/bin/containerd -c /home/wvp-docker/containerd.toml
Restart=always
RestartSec=5
Delegate=yes
KillMode=process
LimitNOFILE=1048576

[Install]
WantedBy=multi-user.target
EOF

mkdir -p /run/systemd/system/docker.service.d
cat > /run/systemd/system/docker.service.d/override.conf <<'EOF'
[Unit]
Requires=wvp-containerd.service
After=wvp-containerd.service

[Service]
Environment="TMPDIR=/home/wvp-docker/tmp"
ExecStart=
ExecStart=/usr/bin/dockerd -H fd:// --containerd=/run/wvp-containerd/containerd.sock --config-file=/home/wvp-docker/daemon.json
EOF

systemctl daemon-reload
systemctl start wvp-containerd docker
systemctl is-active wvp-containerd docker
docker info | grep -E 'Docker Root Dir|Server Version'
```

4. 后续在该主机执行 `docker` / `docker compose` 命令时，统一导出以下环境变量，避免写入只读 `/root` 或 `/tmp`：

```bash
export HOME=/home/wvp-docker
export DOCKER_CONFIG=/home/wvp-docker/docker-cli-config
export TMPDIR=/home/wvp-docker/tmp
```

> [!WARNING]
> `/run/systemd/system/` 位于内存 `tmpfs`，宿主机重启后会失效。请在后续业务低峰期安排维护窗口重启进入救援模式对根分区执行 `fsck`，待 `/` 恢复健康读写后，将上述配置持久化到 `/etc/docker/daemon.json` 与 `/etc/systemd/system/`。

---

## 4. 镜像源配置、私有仓库登录与基础镜像拉取

### 4.1 登录私有 Harbor（可选）

```bash
export HOME=/home/wvp-docker
export DOCKER_CONFIG=/home/wvp-docker/docker-cli-config
export TMPDIR=/home/wvp-docker/tmp

echo '<HARBOR_PASSWORD>' | docker login <HARBOR_HOST>:10000 -u '<HARBOR_USER>' --password-stdin
```

> [!TIP]
> 若使用私有仓库中的自定义流媒体镜像，启动前务必用 `docker inspect` 核对 `Entrypoint`/`Cmd` 与二进制路径，避免因仓库误打标签（例如误推送其他应用镜像到 ZLM 仓库名）导致容器反复重启。

### 4.2 通过国内高速镜像源预拉取官方基础镜像

若服务器直连 Docker Hub 超时，可通过国内镜像站拉取并重新 `tag` 为标准镜像名（`Dockerfile` 与 `docker-compose.prod.yml` 会直接命中本地缓存）：

```bash
for img in \
  node:22-alpine \
  rust:bookworm \
  debian:bookworm-slim \
  postgres:16-alpine \
  redis:7-alpine \
  nginx:1.27-alpine; do
  docker pull "m.daocloud.io/docker.io/library/${img}"
  docker tag "m.daocloud.io/docker.io/library/${img}" "${img}"
done

# 官方 ZLMediaKit 镜像（华为云 SWR 镜像加速）
docker pull swr.cn-north-4.myhuaweicloud.com/ddn-k8s/docker.io/zlmediakit/zlmediakit:master
docker tag swr.cn-north-4.myhuaweicloud.com/ddn-k8s/docker.io/zlmediakit/zlmediakit:master zlmediakit/zlmediakit:master
```

> [!NOTE]
> `deploy/Dockerfile` 已默认内置国内构建镜像加速参数与 BuildKit 缓存挂载（`/usr/local/cargo/registry` 与 `/app/target`，增量构建通常仅需数十秒）：
> - `NPM_REGISTRY=https://registry.npmmirror.com`（安装 `pnpm@10` 并构建 Shadcn Admin 前端）
> - `CARGO_MIRROR=tuna`（默认清华 TUNA 稀疏索引，亦可通过 `--build-arg CARGO_MIRROR=ustc` 或 `rsproxy` 切换，基于 `rust:bookworm` 编译 Rust 2024 全部 5 个二进制）
> - `APT_MIRROR=mirrors.tuna.tsinghua.edu.cn`（在 `debian:bookworm-slim` 运行镜像中安装 `ca-certificates`、`curl` 与 `ffmpeg`，开箱支持 H.265→H.264 服务端转码）

---

## 5. 上传源码与生成生产配置

### 5.1 打包并上传源码到 `/home/rust_wvp`

在开发机仓库根目录打包（排除本地编译产物与敏感数据目录）：

```bash
tar --exclude='web/node_modules' --exclude='web/dist' --exclude='target' --exclude='data' \
    -czf rust_wvp_src.tar.gz Cargo.toml Cargo.lock crates deploy web
scp rust_wvp_src.tar.gz root@<SERVER_IP>:/home/
```

在目标服务器解压并创建持久化目录：

```bash
mkdir -p /home/rust_wvp/{data,records,pgdata,redisdata}
tar -xzf /home/rust_wvp_src.tar.gz -C /home/rust_wvp
rm -f /home/rust_wvp_src.tar.gz
cd /home/rust_wvp
```

### 5.2 生成生产环境变量 `/home/rust_wvp/deploy/.env`

使用强随机密钥生成 `.env` 并限制权限为 `600`：

```bash
cat > /home/rust_wvp/deploy/.env <<EOF
WVP_ENV=production
WVP_HTTP_LISTEN=0.0.0.0:18080
WVP_ALLOWED_HOSTS=<SERVER_IP>,<SERVER_IP>:80,<SERVER_IP>:18080,127.0.0.1:18080,localhost:18080,127.0.0.1,localhost
WVP_COOKIE_SECURE=0
WVP_DATABASE_URL=sqlite://data/wvp.db?mode=rwc
WVP_SESSION_BACKEND=redis
WVP_REDIS_URL=redis://127.0.0.1:6379/0
WVP_HOOK_KEY=$(openssl rand -hex 24)
WVP_HOOK_NODE=default-zlm
WVP_CLUSTER_KEY=$(openssl rand -hex 24)
ZLM_SECRET=$(openssl rand -hex 16)
POSTGRES_DB=wvp
POSTGRES_USER=wvp
POSTGRES_PASSWORD=$(openssl rand -hex 16)
EOF
chmod 600 /home/rust_wvp/deploy/.env
```

关键变量说明：
- `WVP_ALLOWED_HOSTS`：须包含用户浏览器实际访问的 `Host`（含 IP、域名及端口号），否则会被 Host 白名单拦截返回 `403`。
- `WVP_COOKIE_SECURE`：纯 HTTP 访问阶段设为 `0`；接入域名与 HTTPS 证书后务必改为 `1`。
- `WVP_HOOK_KEY`：长度必须 ≥ 32 字符，用于校验来自本机 Nginx 回环入口注入的 `x-wvp-hook` 头。

### 5.3 生成 ZLMediaKit 配置与 WVP 媒体节点引导文件

1. 从官方镜像提取默认配置模板并覆写关键参数（端口 `9080`、外网 WebRTC `externIP`、RTP 端口段 `30000-30500` 与回环 Hook 回调）：

```bash
set -a; source /home/rust_wvp/deploy/.env; set +a
PUBLIC_IP="<SERVER_IP>"

docker run --rm --entrypoint cat zlmediakit/zlmediakit:master /opt/media/conf/config.ini \
  > /home/rust_wvp/data/zlm.config.ini.orig

python3 - <<PYEOF
import re

with open("/home/rust_wvp/data/zlm.config.ini.orig", "r", encoding="utf-8") as f:
    lines = f.read().replace("\r\n", "\n").splitlines()

updates = {
    ("api", "secret"): "${ZLM_SECRET}",
    ("general", "mediaServerId"): "default-zlm",
    ("http", "port"): "9080",
    ("http", "sslport"): "5443",
    ("http", "allow_cross_domains"): "1",
    ("rtmp", "port"): "1935",
    ("rtmp", "sslport"): "0",
    ("rtsp", "port"): "554",
    ("rtsp", "sslport"): "0",
    ("rtp_proxy", "port"): "10000",
    ("rtp_proxy", "port_range"): "30000-30500",
    ("rtc", "port"): "8000",
    ("rtc", "externIP"): "${PUBLIC_IP}",
    ("rtc", "port_range"): "49152-65535",
    ("srt", "port"): "9000",
    ("shell", "port"): "0",
    ("hook", "enable"): "1",
    ("hook", "on_play"): "http://127.0.0.1:18081/hooks/zlm/on_play",
    ("hook", "on_publish"): "http://127.0.0.1:18081/hooks/zlm/on_publish",
    ("hook", "on_stream_changed"): "http://127.0.0.1:18081/hooks/zlm/on_stream_changed",
    ("hook", "on_stream_none_reader"): "http://127.0.0.1:18081/hooks/zlm/on_stream_none_reader",
    ("hook", "on_flow_report"): "http://127.0.0.1:18081/hooks/zlm/on_flow_report",
    ("hook", "on_record_mp4"): "http://127.0.0.1:18081/hooks/zlm/on_record_mp4",
    ("hook", "on_stream_not_found"): "",
    ("hook", "on_server_started"): "",
    ("hook", "on_server_keepalive"): "",
    ("hook", "on_http_access"): "",
    ("hook", "retry"): "1",
    ("hook", "timeoutSec"): "10",
}

section, out = None, []
for line in lines:
    stripped = line.strip()
    m = re.match(r"^\[([^\]]+)\]$", stripped)
    if m:
        section = m.group(1).strip()
        out.append(line)
        continue
    if section and "=" in line and not stripped.startswith(("#", ";")):
        k = line.split("=", 1)[0].strip()
        if (section, k) in updates:
            out.append(f"{k}={updates[(section, k)]}")
            continue
    out.append(line)

with open("/home/rust_wvp/data/zlm.config.ini", "w", encoding="utf-8") as f:
    f.write("\n".join(out) + "\n")
PYEOF
```

2. 写入 `/home/rust_wvp/data/zlm.json`（首次启动时 `wvp-server` 会将其自动导入 `media_nodes` 表并保留 `--check-zlm` 兼容）：

```bash
cat > /home/rust_wvp/data/zlm.json <<EOF
{
  "url": "http://127.0.0.1:9080/",
  "secret": "${ZLM_SECRET}",
  "allow_plain_http": true,
  "rtp_ip": "${PUBLIC_IP}",
  "rtp_mode": "udp",
  "strict_ssrc": true
}
EOF
chmod 600 /home/rust_wvp/data/zlm.json
```

3. 预置 `/home/rust_wvp/data/sip.json`（填入宿主机实际网卡 IPv4 地址，不可填 `0.0.0.0`）：

```bash
cat > /home/rust_wvp/data/sip.json <<EOF
{
  "listen": "${PUBLIC_IP}:5060",
  "platform_id": "34020000002000000001",
  "realm": "3402000000",
  "tcp": true,
  "auto_sync_info": true,
  "passwords": {}
}
EOF
chmod 600 /home/rust_wvp/data/sip.json
```

### 5.4 生成生产 Nginx 配置 `/home/rust_wvp/deploy/nginx.prod.conf`

包含公网 `80` 端口业务入口（含 SSE 零缓冲、`/rtp/` WebSocket 媒体流反代、屏蔽外部 `/hooks/` 与 `/internal/`）以及仅监听 `127.0.0.1:18081` 的 ZLM Hook 可信注入入口：

```bash
cat > /home/rust_wvp/deploy/nginx.prod.conf <<EOF
server {
    listen 80;
    server_name _;

    client_max_body_size 32m;

    # SSE 实时事件流（必须关闭缓冲）
    location = /api/v1/events {
        proxy_pass http://127.0.0.1:18080;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host \$http_host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_buffering off;
        proxy_cache off;
        proxy_read_timeout 3600s;
    }

    location /api/ {
        proxy_pass http://127.0.0.1:18080;
        proxy_http_version 1.1;
        proxy_set_header Host \$http_host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
    }

    location = /healthz {
        proxy_pass http://127.0.0.1:18080;
        proxy_set_header Host \$http_host;
    }

    # 严禁公网直接访问内部回调、集群转发与 Prometheus 指标接口
    location /hooks/ { return 403; }
    location /internal/ { return 403; }
    location = /metrics { return 403; }

    # ZLM WS-FLV / WS-TS / HLS / fMP4-HLS 播放反代
    location /rtp/ {
        proxy_pass http://127.0.0.1:9080;
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host \$http_host;
        proxy_read_timeout 3600s;
    }

    location / {
        proxy_pass http://127.0.0.1:18080;
        proxy_set_header Host \$http_host;
        proxy_set_header X-Real-IP \$remote_addr;
    }
}

# 仅限回环访问的 ZLM Hook 注入入口
server {
    listen 127.0.0.1:18081;
    server_name 127.0.0.1 localhost;

    location /hooks/zlm/ {
        proxy_pass http://127.0.0.1:18080;
        proxy_http_version 1.1;
        proxy_set_header Host 127.0.0.1:18080;
        proxy_set_header x-wvp-hook "${WVP_HOOK_KEY}";
    }
}
EOF
```

### 5.5 生成生产编排文件 `/home/rust_wvp/deploy/docker-compose.prod.yml`

```yaml
services:
  postgres:
    image: postgres:16-alpine
    restart: unless-stopped
    environment:
      POSTGRES_DB: ${POSTGRES_DB:-wvp}
      POSTGRES_USER: ${POSTGRES_USER:-wvp}
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD}
      TZ: Asia/Shanghai
    ports:
      - "127.0.0.1:5432:5432"
    volumes:
      - /home/rust_wvp/pgdata:/var/lib/postgresql/data
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U ${POSTGRES_USER:-wvp}"]
      interval: 10s
      timeout: 5s
      retries: 5

  redis:
    image: redis:7-alpine
    restart: unless-stopped
    command: ["redis-server", "--appendonly", "yes"]
    environment:
      TZ: Asia/Shanghai
    ports:
      - "127.0.0.1:6379:6379"
    volumes:
      - /home/rust_wvp/redisdata:/data
    healthcheck:
      test: ["CMD", "redis-cli", "ping"]
      interval: 10s
      timeout: 3s
      retries: 5

  zlmediakit:
    image: zlmediakit/zlmediakit:master
    restart: unless-stopped
    network_mode: host
    environment:
      TZ: Asia/Shanghai
    volumes:
      - /home/rust_wvp/data/zlm.config.ini:/opt/media/conf/config.ini
      - /home/rust_wvp/records:/opt/media/bin/www/record
    logging:
      driver: json-file
      options:
        max-size: "20m"
        max-file: "5"

  wvp-server:
    image: rust-wvp:latest
    build:
      context: /home/rust_wvp
      dockerfile: deploy/Dockerfile
      args:
        CARGO_MIRROR: rsproxy
        NPM_REGISTRY: https://registry.npmmirror.com
        APT_MIRROR: mirrors.tuna.tsinghua.edu.cn
    restart: unless-stopped
    network_mode: host
    depends_on:
      postgres:
        condition: service_healthy
      redis:
        condition: service_healthy
      zlmediakit:
        condition: service_started
    environment:
      WVP_ENV: ${WVP_ENV:-production}
      WVP_HTTP_LISTEN: ${WVP_HTTP_LISTEN:-0.0.0.0:18080}
      WVP_ALLOWED_HOSTS: ${WVP_ALLOWED_HOSTS}
      WVP_COOKIE_SECURE: ${WVP_COOKIE_SECURE:-0}
      WVP_DATABASE_URL: ${WVP_DATABASE_URL:-sqlite://data/wvp.db?mode=rwc}
      WVP_SESSION_BACKEND: ${WVP_SESSION_BACKEND:-redis}
      WVP_REDIS_URL: ${WVP_REDIS_URL:-redis://127.0.0.1:6379/0}
      WVP_HOOK_KEY: ${WVP_HOOK_KEY}
      WVP_HOOK_NODE: ${WVP_HOOK_NODE:-default-zlm}
      WVP_CLUSTER_KEY: ${WVP_CLUSTER_KEY}
      WVP_FFMPEG_BIN: /usr/bin/ffmpeg
      WVP_RECORD_ROOT: /app/records
      WVP_ZLM_RECORD_PREFIX: /opt/media/bin/www/record
      WVP_TZ_OFFSET_MIN: "480"
      WVP_VENDOR_WORKER_BIN: /usr/local/bin/wvp-vendor-worker
      TZ: Asia/Shanghai
    volumes:
      - /home/rust_wvp/data:/app/data
      - /home/rust_wvp/records:/app/records
    healthcheck:
      test: ["CMD-SHELL", "curl -fsS http://127.0.0.1:18080/healthz || exit 1"]
      interval: 15s
      timeout: 3s
      retries: 5
    logging:
      driver: json-file
      options:
        max-size: "20m"
        max-file: "5"

  nginx:
    image: nginx:1.27-alpine
    restart: unless-stopped
    network_mode: host
    depends_on:
      wvp-server:
        condition: service_healthy
    volumes:
      - /home/rust_wvp/deploy/nginx.prod.conf:/etc/nginx/conf.d/default.conf:ro
    logging:
      driver: json-file
      options:
        max-size: "20m"
        max-file: "5"
```

---

## 6. 启动基础服务、构建镜像并拉起全栈

1. 先启动 `postgres`、`redis`、`zlmediakit` 并确认 ZLM API 正常响应：

```bash
export HOME=/home/wvp-docker
export DOCKER_CONFIG=/home/wvp-docker/docker-cli-config
export TMPDIR=/home/wvp-docker/tmp

docker compose -p rust_wvp -f /home/rust_wvp/deploy/docker-compose.prod.yml \
  --env-file /home/rust_wvp/deploy/.env up -d postgres redis zlmediakit

source /home/rust_wvp/deploy/.env
curl -fsS "http://127.0.0.1:9080/index/api/getServerConfig?secret=${ZLM_SECRET}" | head -c 300
```

2. 构建 `rust-wvp:latest` 生产镜像并启动 `wvp-server` 与 `nginx`（8 核主机冷编译约 3–5 分钟）：

```bash
docker compose -p rust_wvp -f /home/rust_wvp/deploy/docker-compose.prod.yml \
  --env-file /home/rust_wvp/deploy/.env up -d --build wvp-server nginx
```

3. 为自动导入的 `default-zlm` 媒体节点补充公网播放基址（走 Nginx 80 端口 `/rtp/`，免跨域且免额外开端口）与 WebRTC ICE 外网地址：

```bash
python3 - <<'PYEOF'
import sqlite3
con = sqlite3.connect("/home/rust_wvp/data/wvp.db")
con.execute("""
    UPDATE media_nodes
    SET play_domain='http://<SERVER_IP>',
        webrtc_ice_ip='<SERVER_IP>',
        hook_base_url='http://127.0.0.1:18081',
        zlm_node_id='default-zlm'
    WHERE id='default-zlm'
""")
con.commit()
con.close()
PYEOF
```

（也可在登录管理端后，进入「媒体节点 → 编辑 default-zlm」直接配置以上字段。）

---

## 7. 全链路部署验收清单

```bash
# 1. 所有容器均为 Up / healthy
docker compose -p rust_wvp -f /home/rust_wvp/deploy/docker-compose.prod.yml ps

# 2. wvp-server 到 ZLM 连通性与节点 ID 校验（应返回 "status":"online","node_id":"default-zlm"）
docker exec rust_wvp-wvp-server-1 wvp-server --check-zlm

# 3. 核对全部 5 个 Rust 二进制与 FFmpeg 转码运行时
docker exec rust_wvp-wvp-server-1 sh -c 'ls -lh /usr/local/bin/wvp-* && ffmpeg -version | head -n 2'

# 4. 健康检查与页面访问（外部或本机）
curl -fsS http://<SERVER_IP>/healthz
curl -fsS -o /dev/null -w "%{http_code}\n" http://<SERVER_IP>/         # 200
curl -fsS -o /dev/null -w "%{http_code}\n" http://<SERVER_IP>/api/v1/me # 200

# 5. 安全隔离校验（公网 /hooks/、/internal/ 与 /metrics 必须返回 403）
curl -sS -o /dev/null -w "%{http_code}\n" -X POST http://<SERVER_IP>/hooks/zlm/on_stream_none_reader # 403
curl -sS -o /dev/null -w "%{http_code}\n" http://<SERVER_IP>/internal/cluster/forward                # 403
curl -sS -o /dev/null -w "%{http_code}\n" http://<SERVER_IP>/metrics                                 # 403

# 5.1 核对 SQLite 已开启 WAL 并发模式
python3 -c 'import sqlite3; c=sqlite3.connect("/home/rust_wvp/data/wvp.db"); print(c.execute("PRAGMA journal_mode").fetchone()[0])' # wal

# 6. 回环 ZLM Hook 注入验证（必须返回 {"close":false,"code":0}）
curl -fsS -X POST -H "Content-Type: application/json" \
  -d '{"mediaServerId":"default-zlm"}' \
  http://127.0.0.1:18081/hooks/zlm/on_stream_none_reader

# 7. 端口隔离核对（确认 5432 / 6379 / 18081 仅绑定 127.0.0.1）
ss -tulnp | grep -E ':(80|554|1935|5060|5432|6379|8000|9000|9080|10000|18080|18081) '
```

---

## 8. 首次初始化与设备接入

1. **初始化管理员账户**：浏览器打开 `http://<SERVER_IP>/`，系统无预置密码，首次访问时按引导为内置 `admin` 设置强密码。
2. **接入首台 GB/T 28181 设备并启用 SIP 5060**：
   - 出于安全基线设计，当 `data/sip.json` 中尚未配置任何设备凭据时，`wvp-server` 日志会提示 `SIP disabled: Invalid SIP platform_id, realm, port or device credentials`，不会提前空开 5060 端口。
   - 登录后前往「国标设备 → 新增设备」登记 20 位设备编号，再打开「SIP 设置」确认监听地址 `<SERVER_IP>:5060`（启用 TCP 可同时兼容 UDP/TCP）、平台编号与域，为该设备填入独立 SIP 密码并保存；保存成功后服务立即动态绑定 `5060/udp` 与 `5060/tcp`，无需重启容器。
3. **H.264 / H.265 预览与转码**：
   - 浏览器支持原生播放的 H.264（WebRTC / WS-FLV / HLS）与支持 HEVC 硬解浏览器的 H.265（WS-FLV / fMP4-HLS）会直接起播；遇到不支持 H.265 的浏览器时，后端会自动按「H.264 子码流 → 内置 FFmpeg 实时转码（`WVP_FFMPEG_BIN=/usr/bin/ffmpeg`）」完成无缝回退播放。
4. **生产 HTTPS 加固建议**：
   - 为 Nginx 绑定域名与 TLS 证书（443 端口），并将 `deploy/.env` 中的 `WVP_COOKIE_SECURE=1`、`WVP_ALLOWED_HOSTS` 更新为正式域名，同时把 `media_nodes.play_domain` 更新为 `https://<YOUR_DOMAIN>`，以确保浏览器 Secure Cookie 与 WebRTC 双向语音对讲麦克风权限正常启用。

---

## 9. 日常运维、更新与备份

### 常用运维命令

```bash
export HOME=/home/wvp-docker
export DOCKER_CONFIG=/home/wvp-docker/docker-cli-config
export TMPDIR=/home/wvp-docker/tmp
COMPOSE="docker compose -p rust_wvp -f /home/rust_wvp/deploy/docker-compose.prod.yml --env-file /home/rust_wvp/deploy/.env"

# 查看实时日志
$COMPOSE logs -f --tail 100 wvp-server
$COMPOSE logs -f --tail 100 zlmediakit

# 代码更新后重建并滚动替换 wvp-server
$COMPOSE up -d --build --no-deps wvp-server

# 在线事务一致备份、隔离恢复演练与恢复（WAL 模式安全）
docker exec rust_wvp-wvp-server-1 wvp-server --backup /app/data/backups/wvp-$(date +%F-%H%M).db
docker exec rust_wvp-wvp-server-1 wvp-server --verify-backup /app/data/backups/wvp-<ts>.db
# 灾备恢复（自动先校验 SHA-256 与完整性、保留 .pre-restore-*.bak 并清理旧 -wal/-shm）
# 停止 wvp-server 后执行：
# docker run --rm -v /home/rust_wvp/data:/app/data rust_wvp-wvp-server wvp-server --restore /app/data/backups/wvp-<ts>.db /app/data/wvp.db
cp /home/rust_wvp/deploy/.env /home/rust_wvp/data/{zlm.json,sip.json,zlm.config.ini} /home/rust_wvp/data/backups/

# PostgreSQL 主服务连通性与建表自检（不留测试脏数据）
docker exec rust_wvp-wvp-server-1 wvp-server --check-pg "postgres://wvp:<POSTGRES_PASSWORD>@127.0.0.1:5432/wvp"
# 若切换主库至 PostgreSQL，在 deploy/.env 中配置：
# WVP_DATABASE_URL=postgres://wvp:<POSTGRES_PASSWORD>@127.0.0.1:5432/wvp
# WVP_SESSION_BACKEND=postgres   # 或 redis（绝不静默回退 SQLite）
```

### 常见问题排查

| 现象 | 原因 | 解决方法 |
| --- | --- | --- |
| 访问页面或 API 返回 `403 Forbidden` | 请求 `Host` 头不在 `WVP_ALLOWED_HOSTS` 白名单，或外部误访问 `/hooks/`、`/internal/` | 在 `deploy/.env` 的 `WVP_ALLOWED_HOSTS` 补充访问域名/IP（含非 80 端口）并重建 `wvp-server` |
| 日志出现 `SIP disabled: Invalid SIP ...` 且 5060 未监听 | 安全基线要求至少配置 1 台设备的 20 位编号与非空 SIP 密码 | 在 Web 端先新增国标设备，再在「SIP 设置」配置其密码并保存即可自动绑定 5060 |
| `wvp-server` 提示 `Unsupported WVP_SESSION_BACKEND` | 旧版配置解析未兼容 `redis`/`sqlite` 短名 | 使用最新版本源码（已同时支持 `redis`、`sqlite`、`database` 与 `redis://...`） |
| 浏览器实时预览黑屏或跨域失败 | `media_nodes.play_domain` 仍为 `127.0.0.1:9080` | 将 `play_domain` 改为 `http://<SERVER_IP>`（经 Nginx `/rtp/` 反代）并确认 `webrtc_ice_ip=<SERVER_IP>` |
| Docker 构建卡在 `corepack` 或 `crates.io` | 服务器直连海外 npm/crates.io 较慢 | 使用仓库最新 `deploy/Dockerfile`（已内置 `npmmirror` 安装 `pnpm@10`、`rsproxy.cn` 与清华 Debian 源） |
| `dockerd` 报 `Read-only file system` | 根分区 `/` 因磁盘/EXT4 错误进入只读模式 | 按本文第 3 节迁移至健康分区，并在维护窗口对 `/` 执行 `fsck` 修复 |
