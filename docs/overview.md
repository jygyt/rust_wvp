# Rust WVP 项目说明文档

Rust WVP 是一套基于 **纯 Rust 后端（Tokio + Axum + SQLx）** 与 **React 19 + TypeScript + Shadcn Admin 前端** 构建的现代化视频联网与综合管理平台，面向数十至数百路规模的视频监控值守、多协议设备接入、多节点流媒体调度、国标级联互联及安全合规运维场景。

---

## 1. 文档体系导航

| 编号 | 文档名称 | 目标读者 | 路径 |
| --- | --- | --- | --- |
| 1 | **部署文档** | 运维工程师、实施人员 | [docs/deployment.md](deployment.md) |
| 2 | **项目说明文档**（本文） | 研发、产品、评估人员 | [docs/overview.md](overview.md) / [README.md](../README.md) |
| 3 | **系统使用说明（含截图）** | 值守操作员、排障工程师、权限管理员 | [docs/user-guide.md](user-guide.md) |
| 4 | **服务更新与回滚文档** | 运维工程师、值班人员 | [docs/upgrade-and-ops.md](upgrade-and-ops.md) |
| 5 | **系统架构文档** | 架构师、后端/前端开发者 | [docs/architecture.md](architecture.md) |
| — | 功能对照清单 & 发布差异报告 | 项目经理、验收测试 | [docs/parity.md](parity.md) / [docs/release-parity-report.md](release-parity-report.md) |
| — | 多节点调度与跨网段 ONVIF | 网络/现场实施人员 | [docs/media-and-discovery.md](media-and-discovery.md) |

---

## 2. 核心功能矩阵

| 能力域 | 已落地能力 |
| --- | --- |
| **国标 GB/T 28181-2016/2022** | UDP/TCP 注册鉴权（无 qop / `qop="auth"` / 平台校时 `Date` / 密码热重载与可选自动接入）、Catalog 分批目录与 `SUBSCRIBE`/`NOTIFY` 增量同步（支持 GB2312/GBK/GB18030/UTF-8 碰撞识别）、DeviceInfo/DeviceStatus、云台八方向/变焦/预置位/巡航组/看守位/聚焦光圈雨刷、2022 精准 PTZ/编码/OSD/遮挡/翻转/智能跟踪/存储卡/远程升级 |
| **实时预览与监控墙** | 1/4/9/16 分屏、智能分屏码流与协议策略（单屏自动主码流/WebRTC、多屏自动子码流/WS-FLV，双击放大联动切换）、H.264/H.265 播放与「H.264 子流 → 内置 FFmpeg 实时转码 → 客户端软解」三级回退、多画面互斥单路声音、按账户持久化预案（恢复时逐槽位复核权限）、7 阶段一键视频诊断与脱敏报告导出 |
| **语音广播与双向对讲** | 标准 GB/T 28181 `Broadcast` 与 `sendrecv` 双向模式、浏览器 WebRTC 麦克风推流（单次 `talk_token`）、通道排他占用锁与撤权/登出自动释放 |
| **录像回放与云端归档** | 设备录像跨日检索与独立回放/下载（SIP `INFO` MANSRTSP 暂停/播放/0.5x~4x 倍速/倒放/关键帧抽帧/拖动）、云端录像计划与 MP4 HTTP Range 点播、最多 4 路同步多路时间轴对比、S3/MinIO AWS SigV4 异步归档与本地/远端双层生命周期清理 |
| **多协议设备接入** | 统一统计四类协议（国标 / ONVIF / 车载 808 / 厂商 SDK）在线数与总数，全部协议列表均支持关键字搜索、状态筛选与服务端分页；RTSP/RTMP 拉流代理与推流鉴权（支持转 20 位国标）、车载部标 JT/T 808(2013/2019) & JT/T 1078 网关、ONVIF WS-Discovery 发现（含跨网段代理）与 SOAP 1.2 全栈控制（自动时钟偏斜校准 + HTTP Digest 401 协商）、海康 ISUP/EHome 与大华 SDK 隔离进程工作器（`wvp-vendor-worker` 崩溃隔离自动拉起） |
| **告警、离线地图与任务中心** | 告警去重入库、状态计数与服务端分页检索、联动 ZLM 抓图与云端录像定位回放（时间轴标红锚点）、MobilePosition GPS 轨迹（WGS-84 ↔ GCJ-02，本地时区窗口）、离线瓦片电子地图、批量运维执行器（目录同步/刷新信息/告警订阅/批量配置/S3 归档）与带搜索/分页的统一「任务中心」 |
| **多节点与国标级联** | 多 ZLMediaKit 节点池容量/权重/故障切换、多网域路由（LAN/WAN/VPN/网闸）与一键基线下发；多上级国标级联（支持在「通道目录」直接将 ONVIF/推拉流/808/厂商 SDK 通道编辑为自定义 20 位国标编码并一键向上注册推送目录，支持冷启动按需起流与 `BYE` 自动回收、实时复用源流、回放 `INFO` 透传、PTZ/对讲转发与网闸固定端口段） |
| **认证、权限与国密合规** | Argon2id 密码哈希 + 登录限速（防暴力破解）、Sa-Token 持久化会话（SQLite / PostgreSQL / 连接池化 Redis）、严格**同角色动作 + 通道范围联检**、缩权/禁用/踢下线即时断开实时流+回放+对讲+SSE 长连接、可撤销免登录分享链接、全量敏感审计日志、纯 Rust GB 35114 SM2/SM3/SM4 A 级国密安全与国网 B 接口 |
| **双引擎存储、备份与生态** | `wvp_storage::DbPool` 原生双引擎支持 SQLite（连接级 WAL + `foreign_keys` + `busy_timeout`）与 PostgreSQL 16 主库（拒绝静默回退）、五方言 DDL（SQLite/PG/MySQL8/KingbaseES/DM8）、在线 `VACUUM INTO` 事务快照 + SHA-256 清单 + 隔离恢复演练与安全恢复、旧 WVP API 兼容层（`/api/*`）、AI 智能值守助手（二次确认 + 继承 RBAC）、Prometheus `/metrics` |

---

## 3. 仓库目录结构

```text
rust_wvp/
├── Cargo.toml                  # 12-Crate Rust 2024 Workspace 根清单
├── Cargo.lock                  # 锁定依赖版本（支持 --locked 离线/可复现构建）
├── crates/
│   ├── core/                   # 领域类型、H.265 回退策略、脱敏 tracing、Prometheus 指标
│   ├── storage/                # DbPool 双引擎、SQLite/PG Schema 与五方言 DDL、连接池化 RedisStore、集群租约
│   ├── sip/                    # GB/T 28181/2022 编解码、GB2312/UTF-8 识别、PTZCmd、时间转换、日志脱敏
│   ├── media/                  # ZLMediaKit HTTP 控制客户端（复用连接池）、WebRTC ICE 改写、流探测
│   ├── cascade/                # 上级国标级联协议帧解析、SDP 解析、映射冲突检测
│   ├── compat-wvp/             # 旧 WVP-GB28181-Pro 兼容 REST 路由层（独立 access-token）
│   ├── adapters/
│   │   ├── jt808/              # JT/T 808 (2013/2019) & JT/T 1078 车载音视频协议栈
│   │   ├── onvif/              # ONVIF WS-Discovery + SOAP 1.2 + 时钟校偏 + HTTP Digest + 跨网段中继
│   │   ├── vendor-sdk/         # 海康 ISUP/EHome 与大华 SDK 隔离进程 IPC 适配器（wvp-vendor-worker）
│   │   └── gb35114/            # 纯 Rust SM2/SM3/SM4、GB 35114 双向鉴权/VKEK 与国网 B 接口
│   ├── tools/                  # 运维工具链：wvp-stress（压测）、wvp-migrate（旧库迁移）、wvp-parity（差异报告）
│   └── server/                 # Axum 主控制服务（wvp-server）：HTTP API、SSE、SIP 引擎、在线备份与业务编排
├── web/                        # React 19 + TypeScript + Vite + Tailwind v4 + Shadcn Admin 前端工程
├── deploy/                     # 生产 Dockerfile（含 BuildKit 缓存）、docker-compose.yml、Nginx 代理模板、.env.example
├── docs/                       # 完整系统文档与实机截图（docs/images/）
└── .ui-craft/                  # Dense Dashboard 界面设计规范与设计令牌（brief.md / tokens.md）
```

---

## 4. 技术栈与运行环境要求

### 开发 / 编译环境
- **Rust**：Rust 2024 Edition（推荐 1.85+，项目验证基线为 1.100）
- **Node.js / pnpm**：Node.js 22+ / pnpm 10+
- **流媒体**：ZLMediaKit（推荐官方最新 `zlmediakit/zlmediakit:master`）
- **可选组件**：FFmpeg（H.265→H.264 服务端实时转码）、Redis 7+（共享会话）、PostgreSQL 16+（扩展主库）

### 产出二进制一览

| 二进制名称 | 用途 |
| --- | --- |
| `wvp-server` | 核心管理与信令主服务（内置 `--check-zlm`、`--backup`、`--verify-backup`、`--restore`、`--check-pg`） |
| `wvp-vendor-worker` | 厂商 SDK / ISUP 隔离工作子进程（崩溃不影响主进程并自动拉起） |
| `wvp-onvif-relay` | 跨网段远端局域网 ONVIF 发现轻量转发代理 |
| `wvp-stress` | 50/100/300/500 路并发 SIP 信令与点播零泄漏模拟压测工具 |
| `wvp-migrate` | 旧版 WVP-GB28181-Pro 设备/通道/用户/录像索引平滑迁移工具 |
| `wvp-parity` | 全量功能验收与发布差异报告生成工具 |

---

## 5. 核心环境变量速查表

> 所有密钥/密码均应使用高熵随机字符串并保存在受限权限的 `deploy/.env` 中，严禁提交到版本库。

| 变量名 | 默认值 | 说明 |
| --- | --- | --- |
| `WVP_ENV` | `development` | 运行模式；设为 `production` 时强制拒绝纯内存会话与内存 SQLite |
| `WVP_HTTP_LISTEN` | `127.0.0.1:18080` | HTTP 服务监听地址（Docker host 网络通常设为 `0.0.0.0:18080`） |
| `WVP_ALLOWED_HOSTS` | 监听地址 + localhost | `Host` 白名单（逗号分隔，防 DNS Rebinding；公网部署必填域名/IP） |
| `WVP_COOKIE_SECURE` | `0` | 启用 HTTPS 后务必设为 `1`，为会话 Cookie 添加 `Secure` 标志 |
| `WVP_DATABASE_URL` | `sqlite://data/wvp.db?mode=rwc` | 主数据库地址，支持 `sqlite://...` 或 `postgres://user:pass@host:5432/db`（启动失败绝不静默回退） |
| `WVP_SESSION_BACKEND` | `database` | Sa-Token 会话后端：`database`（随主库）、`sqlite`、`postgres`、`redis` 或完整 `redis://...` |
| `WVP_REDIS_URL` | `redis://127.0.0.1:6379/0` | 当 `WVP_SESSION_BACKEND=redis` 时的 Redis 连接串（启动期执行 AUTH/SELECT/PING 强校验） |
| `WVP_HOOK_KEY` | 未启用 | ZLM Hook 独立共享密钥（≥ 32 字节），由本机回环 Nginx 注入 `X-WVP-Hook` |
| `WVP_HOOK_NODE` | 未启用 | 默认媒体节点标识（与 ZLM `mediaServerId` 一致，如 `default-zlm`） |
| `WVP_METRICS_TOKEN` | 未启用 | 可选 `/metrics` 采集令牌（支持 `Authorization: Bearer <token>` 或 `?token=`） |
| `WVP_BACKUP_DIR` | `data/backups` | 在线备份快照与 `.manifest.json` 存放目录 |
| `WVP_FFMPEG_BIN` | `ffmpeg` | FFmpeg 可执行路径（用于 H.265 兼容转码 Worker） |
| `WVP_VENDOR_WORKER_BIN` | 同目录自动探测 | `wvp-vendor-worker` 隔离进程二进制路径 |
| `WVP_CLUSTER_INSTANCE_ID` | 自动生成 | 多实例集群场景下的当前节点 ID |
| `WVP_CLUSTER_KEY` | 未启用 | 集群内部转发 `/internal/cluster/forward` 常量时间共享密钥 |
| `WVP_JT808_LISTEN` / `WVP_JT1078_LISTEN` | 未启用 | 可选启用车载 JT/T 808 TCP 信令与 JT/T 1078 音视频接收监听地址 |

---

## 6. 本机快速启动与验证

```powershell
# 1. 安装依赖并构建前端
pnpm --dir web install --frozen-lockfile
pnpm --dir web build

# 2. 静态检查与全量测试（12 个 Crate）
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked

# 3. 启动本地服务（默认 http://127.0.0.1:18080/）
cargo run --locked --bin wvp-server
```

生产环境完整 Docker Compose 部署步骤请继续阅读 [部署文档](deployment.md)，日常功能操作请阅读 [系统使用说明（附带系统截图）](user-guide.md)。
