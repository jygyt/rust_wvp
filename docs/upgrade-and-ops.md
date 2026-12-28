# Rust WVP 服务更新、升级与回滚运维文档

本文档规定 Rust WVP 生产环境的标准更新流程、数据库备份与恢复演练 SOP、SQLite 至 PostgreSQL 切换说明、ZLMediaKit 升级注意事项及应急回滚预案，确保每次变更 **可验证、零丢数据、可快速回滚**。

> [!CAUTION]
> 生产环境执行任何升级或数据库变更前，**必须先完成在线备份并通过隔离恢复校验（`--verify-backup`）**，并严禁覆盖 `/home/rust_wvp/data/` 与 `/home/rust_wvp/deploy/.env`。

> [!TIP]
> 仓库 `deploy/scripts/` 已内置与本文档 SOP 对齐的一键运维脚本（均已锁定 LF 换行，兼容默认 Docker 与 `/home/wvp-docker`）：
> - `deploy/scripts/env-init.sh`：生成带高熵随机密钥的 `.env`（权限 `600`）
> - `deploy/scripts/upgrade.sh [tarball]` 会备份并校验 SQLite，给运行中的镜像打回滚标签，构建并替换容器，最后执行巡检。单实例替换期间控制面会短暂中断。
> - `deploy/scripts/healthcheck.sh`：一键检查容器状态、`/healthz`、`wvp-server --doctor`、回环 Hook 与公网 403 隔离
> - `deploy/scripts/rollback.sh <TS> [--with-db <backup.db>]` 使用旧镜像重建容器并巡检。仅显式指定 `--with-db` 时恢复 SQLite，恢复会覆盖备份之后的数据。
> - `deploy/scripts/backup-cron.sh`：每日定时在线备份、隔离演练与过期清理（默认保留 14 天）

首次使用生产模板时，设置 `WVP_ALLOWED_HOSTS` 包含实际访问域名和 `127.0.0.1:18080`，运行 `bash deploy/scripts/env-init.sh`。配置 TLS 和 ZLM 节点后，使用与脚本一致的 Compose 项目名 `rust_wvp`。同一 Compose 网络中的 ZLM 可通过 `http://nginx:18081/hooks/zlm/` 下的对应回调地址访问控制面。

升级包根目录应包含 `Cargo.toml`、`deploy/Dockerfile` 和 `web/src`。脚本在 `releases/build.*` 中独立构建，不覆盖当前源码。再次升级时请传入目标版本包，无参数时会使用项目目录中的源码。验收失败会返回非零状态，需按提示手动回滚。可运行 `bash deploy/tests/healthcheck.sh` 离线验证巡检逻辑。

---

## 1. 升级前检查清单

在开始更新前，先在目标宿主机确认当前运行状态与磁盘空间：

```bash
export HOME=/home/wvp-docker
export DOCKER_CONFIG=/home/wvp-docker/docker-cli-config
export TMPDIR=/home/wvp-docker/tmp
COMPOSE="docker compose -p rust_wvp -f /home/rust_wvp/deploy/docker-compose.prod.yml --env-file /home/rust_wvp/deploy/.env"

# 1. 确认宿主机磁盘余量（建议 /home 可用空间 ≥ 10 GiB）
df -h /home

# 2. 确认当前 5 个容器状态与健康度
$COMPOSE ps

# 3. 检查当前活跃观看会话与录像状态，优先选择业务低峰窗口
curl -fsS http://127.0.0.1:18080/healthz && echo ""
```

---

## 2. 强制前置步骤：在线事务备份与隔离演练

Rust WVP 内置 WAL 安全的在线快照与独立沙箱恢复校验，**无需停服即可完成一致备份**：

```bash
# 1. 创建时间戳快照（SQLite 自动执行 VACUUM INTO 并生成 .manifest.json）
TS=$(date +%F-%H%M%S)
docker exec rust_wvp-wvp-server-1 wvp-server --backup "/app/data/backups/pre-upgrade-${TS}.db"

# 2. 执行隔离恢复演练（校验 SHA-256、PRAGMA integrity_check、foreign_key_check 与独立建表回放）
docker exec rust_wvp-wvp-server-1 wvp-server --verify-backup "/app/data/backups/pre-upgrade-${TS}.db"

# 3. 同步备份关键配置文件与当前正在运行的镜像标签（用于秒级回滚）
mkdir -p "/home/rust_wvp/data/backups/cfg-${TS}"
cp /home/rust_wvp/deploy/.env /home/rust_wvp/deploy/docker-compose.prod.yml \
   /home/rust_wvp/deploy/nginx.prod.conf /home/rust_wvp/data/sip.json \
   /home/rust_wvp/data/zlm.json /home/rust_wvp/data/zlm.config.ini \
   "/home/rust_wvp/data/backups/cfg-${TS}/" 2>/dev/null || true

docker tag rust-wvp:latest "rust-wvp:rollback-${TS}"
```

确认 `--verify-backup` 输出中 `"ok": true`、`"sha256_matched": true`、`"integrity_ok": true`、`"drill_schema_ok": true` 后再继续下一步。

---

## 3. 标准 Docker 滚动更新流程（推荐）

### 3.1 打包并上传新版本源码（仅替换代码，绝不覆盖配置与数据）

在开发机仓库根目录执行打包（**显式排除** `data`、`deploy/.env`、`target`、`web/node_modules`、`web/dist`）：

```bash
tar --exclude='web/node_modules' --exclude='web/dist' --exclude='target' \
    -czf rust_wvp_release.tar.gz Cargo.toml Cargo.lock crates web deploy/Dockerfile
scp rust_wvp_release.tar.gz root@<SERVER_IP>:/home/
```

### 3.2 解压、构建并滚动替换 `wvp-server`

```bash
export HOME=/home/wvp-docker
export DOCKER_CONFIG=/home/wvp-docker/docker-cli-config
export TMPDIR=/home/wvp-docker/tmp
export DOCKER_BUILDKIT=1
COMPOSE="docker compose -p rust_wvp -f /home/rust_wvp/deploy/docker-compose.prod.yml --env-file /home/rust_wvp/deploy/.env"

cd /home/rust_wvp
# 清理旧源码目录避免残留文件，严格保留 data/、records/ 与 deploy/.env
rm -rf /home/rust_wvp/crates /home/rust_wvp/web/src
tar -xzf /home/rust_wvp_release.tar.gz -C /home/rust_wvp
rm -f /home/rust_wvp_release.tar.gz

# 使用 BuildKit 缓存与国内镜像源构建（默认 tuna，若失败可自动回退 ustc / rsproxy）
if ! $COMPOSE build wvp-server; then
  $COMPOSE build --build-arg CARGO_MIRROR=ustc wvp-server
fi

# 仅滚动重建 wvp-server，保持 nginx、zlmediakit、redis、postgres 零中断
$COMPOSE up -d --no-deps wvp-server
```

> [!TIP]
> `deploy/Dockerfile` 已启用 BuildKit `--mount=type=cache`（缓存 `/usr/local/cargo/registry` 与 `/app/target`），首次构建完成后，后续增量代码更新仅需编译改动 Crate，耗时通常在 30～60 秒内。
>
> `wvp-server` 收到 Docker `SIGTERM` 后会执行优雅停机：自动停止隔离厂商子进程、清理 FFmpeg 转码子进程并关闭活跃流，重启后再自动扫描 `active_dialogs` 回收遗留设备会话与 ZLM 端口。

---

## 4. 非 Docker（原生二进制）更新流程

若在宿主机直接通过 `systemd` 运行二进制，升级步骤如下：

```bash
# 1. 在构建机或本机编译前端与发布版二进制
pnpm --dir web install --frozen-lockfile && pnpm --dir web build
cargo build --release --locked \
  --bin wvp-server --bin wvp-vendor-worker \
  --bin wvp-stress --bin wvp-migrate --bin wvp-parity

# 2. 先对线上库执行在线备份与校验
/usr/local/bin/wvp-server --backup /opt/rust_wvp/data/backups/pre-upgrade.db
/usr/local/bin/wvp-server --verify-backup /opt/rust_wvp/data/backups/pre-upgrade.db

# 3. 停止旧服务、原子替换二进制与前端静态资源目录
systemctl stop rust-wvp
install -m 755 target/release/wvp-server /usr/local/bin/wvp-server
install -m 755 target/release/wvp-vendor-worker /usr/local/bin/wvp-vendor-worker
rm -rf /opt/rust_wvp/web/dist && cp -a web/dist /opt/rust_wvp/web/dist

# 4. 启动服务并核对日志
systemctl start rust-wvp
journalctl -u rust-wvp -n 50 --no-pager
```

---

## 5. 数据库升级与 PostgreSQL 主库切换说明

### 5.1 自动幂等建表与字段升级
- 无论是 SQLite 还是 PostgreSQL，新版本 `wvp-server` 启动时均会自动执行幂等建表（`CREATE TABLE IF NOT EXISTS`）与增量加列检查（`init_sqlite_schema` / `init_postgres_schema`），无需手工执行 DDL。
- SQLite 主库会自动在连接池的**每一条连接**上注入 `PRAGMA journal_mode=WAL`、`PRAGMA foreign_keys=ON`、`PRAGMA busy_timeout=5000` 与 `PRAGMA synchronous=NORMAL`。

### 5.2 切换至 PostgreSQL 主库前的验证步骤
1. 先使用内置自检命令验证 PostgreSQL 连通性、45 张表建表与 `PgStore` 会话读写探针（不残留测试数据）：
   ```bash
   docker exec rust_wvp-wvp-server-1 wvp-server --check-pg \
     "postgres://wvp:<POSTGRES_PASSWORD>@127.0.0.1:5432/wvp"
   ```
   预期返回：`{"database":"postgres","sa_storage_probe":"ok","status":"ok","tables":45}`。
2. 在 `/home/rust_wvp/deploy/.env` 中修改：
   ```dotenv
   WVP_DATABASE_URL=postgres://wvp:<POSTGRES_PASSWORD>@127.0.0.1:5432/wvp
   WVP_SESSION_BACKEND=postgres   # 或保持 redis
   ```
3. 重建 `wvp-server` 后检查 `/healthz` 返回 `"database":"postgres"`；若数据库地址错误或不可达，服务会中止启动并输出脱敏错误，**绝不会静默回退到 SQLite**。

---

## 6. ZLMediaKit 与 Nginx 更新注意事项

- **更新 Nginx 配置**（`/home/rust_wvp/deploy/nginx.prod.conf`）：先校验语法再热重载，零中断业务：
  ```bash
  docker exec rust_wvp-nginx-1 nginx -t && docker exec rust_wvp-nginx-1 nginx -s reload
  ```
- **更新 ZLMediaKit 镜像或 `data/zlm.config.ini`**：重启 ZLM 会中断正在播放和录制的流，**务必安排维护窗口**；重启后执行 `docker exec rust_wvp-wvp-server-1 wvp-server --check-zlm` 确认恢复 `online`，再在管理端「媒体节点」核对 RTP 端口余量与 Hook 基线。

---

## 7. 升级后验收脚本

每次更新完成后，逐项执行以下验收命令：

```bash
export HOME=/home/wvp-docker
export DOCKER_CONFIG=/home/wvp-docker/docker-cli-config
export TMPDIR=/home/wvp-docker/tmp
COMPOSE="docker compose -p rust_wvp -f /home/rust_wvp/deploy/docker-compose.prod.yml --env-file /home/rust_wvp/deploy/.env"

# 1. 容器全部 Up / healthy
$COMPOSE ps

# 2. 控制面健康与数据库/会话后端确认
curl -fsS http://127.0.0.1:18080/healthz && echo ""

# 3. ZLM 控制面连通性
docker exec rust_wvp-wvp-server-1 wvp-server --check-zlm

# 4. SIP 5060 UDP/TCP 监听与端口隔离确认
ss -tulnp | grep -E ':(80|5060|5432|6379|9080|18080|18081) '

# 5. 回环 Hook 校验
curl -fsS -X POST -H "Content-Type: application/json" \
  -d '{"mediaServerId":"default-zlm"}' \
  http://127.0.0.1:18081/hooks/zlm/on_stream_none_reader && echo ""

# 6. 公网安全隔离确认（必须全为 403）
for p in /metrics /hooks/zlm/on_stream_none_reader /internal/cluster/forward; do
  echo "$p -> $(curl -sS -o /dev/null -w '%{http_code}' http://<SERVER_IP>$p)"
done

# 7. 查看启动日志无 ERROR
docker logs --tail 30 rust_wvp-wvp-server-1
```

同时打开浏览器强制刷新（`Ctrl+F5`），抽检：登录 → 运行概览 → 实时监控起播首帧 → 录像回放时间轴 → 任务中心「存储与备份」。

---

## 8. 应急回滚 SOP（3 分钟恢复）

若新版本上线后发现异常，按以下顺序回滚：

### 8.1 仅代码/镜像回滚（数据库未发生破坏性变更）
```bash
export HOME=/home/wvp-docker
export DOCKER_CONFIG=/home/wvp-docker/docker-cli-config
export TMPDIR=/home/wvp-docker/tmp
COMPOSE="docker compose -p rust_wvp -f /home/rust_wvp/deploy/docker-compose.prod.yml --env-file /home/rust_wvp/deploy/.env"

# 将升级前打标的旧镜像恢复为 rust-wvp:latest 并重启
docker tag "rust-wvp:rollback-${TS}" rust-wvp:latest
$COMPOSE up -d --no-deps --no-build wvp-server
```

### 8.2 连同 SQLite 数据库一起回滚
```bash
# 1. 先停止 wvp-server 防止写入冲突
$COMPOSE stop wvp-server

# 2. 使用内置 --restore 命令安全恢复（自动先做 SHA-256 与完整性校验、
#    保留当前库的 .pre-restore-*.bak 备份并自动清理旧 -wal/-shm 文件）
docker run --rm -v /home/rust_wvp/data:/app/data rust-wvp:latest \
  wvp-server --restore "/app/data/backups/pre-upgrade-${TS}.db" /app/data/wvp.db

# 3. 拉起旧版镜像并复核 /healthz 与设备上线
$COMPOSE start wvp-server
curl -fsS http://127.0.0.1:18080/healthz && echo ""
```

---

## 9. 生产日常定时维护建议

建议在宿主机 `crontab` 中添加每日凌晨自动备份与 14 天滚动清理任务（同时使用 `rsync` / 对象存储做异机同步）：

```cron
# 每日 03:15 执行在线事务备份 + 隔离恢复校验，并清理 14 天前的历史备份
15 3 * * * HOME=/home/wvp-docker DOCKER_CONFIG=/home/wvp-docker/docker-cli-config TMPDIR=/home/wvp-docker/tmp /bin/bash -c 'TS=$(date +\%F); docker exec rust_wvp-wvp-server-1 wvp-server --backup /app/data/backups/wvp-$TS.db && docker exec rust_wvp-wvp-server-1 wvp-server --verify-backup /app/data/backups/wvp-$TS.db && find /home/rust_wvp/data/backups -name "wvp-*.db*" -mtime +14 -delete' >> /home/rust_wvp/data/backups/cron.log 2>&1
```
