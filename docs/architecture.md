# Rust WVP 系统架构文档

本文档描述 Rust WVP 当前已落地的系统总体架构、12 个 Cargo Workspace 模块边界、双引擎存储与会话模型、媒体调度与信令状态机、多协议接入隔离架构、前端工作台架构、安全与动态撤权闭环以及容量规划基线。

---

## 1. 总体系统拓扑

控制面与媒体面严格解耦：**视频与音频媒体流始终在摄像机/NVR、ZLMediaKit 节点池、浏览器与上级国标平台之间直连传输**，Rust 控制服务（`wvp-server`）只承载信令、鉴权、状态机、调度、Hook 校验与元数据管理。

```mermaid
flowchart LR
  UI["Shadcn Admin 管理端<br/>(React 19 / HTTPS / WSS / SSE)"] -->|"HTTP/API/SSE"| Nginx["Nginx 入口代理<br/>(80/443 + 回环 18081)"]
  Nginx -->|"/api /healthz /"| Server["wvp-server (Rust / Axum / Tokio)"]
  Nginx -->|"/rtp/ (WS-FLV / WS-TS / HLS)"| ZLM["ZLMediaKit 节点池"]
  ZLM -->|"6 类 Hook (经 127.0.0.1:18081 注入 X-WVP-Hook)"| Server
  Server <-->|"REST API (连接池复用 / 4s 超时)"| ZLM

  GB["GB/T 28181-2016/2022 IPC/NVR"] <-->|"SIP (UDP/TCP 5060)"| Server
  GB -->|"RTP/PS (UDP/TCP 30000-30500)"| ZLM
  ONVIF["ONVIF IPC / 跨网段代理"] <-->|"WS-Discovery + SOAP 1.2 (Digest/WSSE)"| Server
  JT808["JT/T 808/1078 车载终端"] <-->|"TCP 808 + 1078 RTP"| Server
  Vendor["海康 ISUP / 大华 SDK"] <-->|"独立隔离进程 IPC"| Worker["wvp-vendor-worker"]
  Worker <-->|"回环 JSON-RPC"| Server

  ZLM <-->|"WebRTC / WS-FLV / HLS / 麦克风对讲"| UI
  ZLM <-->|"按需 H.265→H.264 转码"| FFmpeg["FFmpeg 转码 Worker"]
  ZLM -->|"本地 MP4 录像卷"| StorageVol[("录像磁盘 / S3 MinIO 归档")]

  Server --> DB[("wvp_storage::DbPool<br/>SQLite WAL / PostgreSQL 16")]
  Server --> Redis[("Redis 7 连接池<br/>Sa-Token 共享会话 / 集群租约")]
  Server <-->|"多上级国标级联 SIP"| Parent["上级平台 / 网闸"]
  ZLM <-->|"startSendRtp / 固定端口段"| Parent
```

---

## 2. Cargo Workspace 12-Crate 模块边界

工程采用无环依赖的分层 Workspace 结构，确保协议解析、存储访问、媒体控制与外部厂商适配彼此隔离、独立可测：

```mermaid
flowchart TD
  server["crates/server (wvp-server 主服务)"]
  server --> core["crates/core (领域模型 / 脱敏 tracing / Prometheus)"]
  server --> storage["crates/storage (DbPool / SQLite+PG / Redis池 / 5方言DDL / 集群租约)"]
  server --> sip["crates/sip (GB28181/2022 / GB2312识别 / PTZ / 时间)"]
  server --> media["crates/media (ZLM HTTP客户端 / ICE改写 / 探测)"]
  server --> cascade["crates/cascade (多上级级联分帧 / SDP / 冲突检测)"]
  server --> compat["crates/compat-wvp (旧WVP API独立兼容层)"]
  server --> jt808["crates/adapters/jt808 (车载部标 808/1078)"]
  server --> onvif["crates/adapters/onvif (WS-Discovery / SOAP / Digest / 中继)"]
  server --> vendor["crates/adapters/vendor-sdk (ISUP / SDK隔离进程)"]
  server --> gb35114["crates/adapters/gb35114 (纯Rust SM2/SM3/SM4 / 国网B)"]
  tools["crates/tools (wvp-stress / wvp-migrate / wvp-parity)"] --> storage
```

| Crate | 核心职责 | 关键设计要点 |
| --- | --- | --- |
| `crates/core` | 共享领域类型、`Profile`、`RtpMode`、H.265 三级回退抽象、自动脱敏 `tracing` 订阅器、Prometheus 指标渲染 | 所有日志在订阅器层统一脱敏 `Authorization`/`secret`/`password`/`token`/`api_key` |
| `crates/storage` | 双引擎 `DbPool`、`Store`（SQLite）、`PgStore`（PostgreSQL）、连接池化 `RedisStore`、五方言 DDL 生成器、集群 Fencing 租约 | 45 张业务表在 SQLite/PG/MySQL8/KingbaseES/DM8 五方言 100% 表级对齐 |
| `crates/sip` | GB/T 28181-2016 & 2022 MANSCDP/MANSRTSP/PTZCmd 编解码、`decode_sip_body` 编码识别、SIP 日志脱敏 | 优先遵循 `Content-Type`/`<?xml encoding>` 声明，并自动纠正 GB2312 与合法 2 字节 UTF-8 碰撞（如 `前台` ↔ `ǰ̨`） |
| `crates/media` | ZLMediaKit HTTP 控制面封装、SDP/WebRTC ICE 改写、`MediaTrackInfo` 轨道编解码探测 | 生产环境通过 `OnceLock<reqwest::Client>` 复用连接池并强制 4s/8s 超时与 `Policy::none()` |
| `crates/cascade` | 上级平台 SIP 分帧、SDP 解析与 `(platform_id, mapped_code)` 编号冲突检测 | 支持网闸固定端口段与出口地址改写 |
| `crates/compat-wvp` | 独立旧版 WVP-GB28181-Pro 接口兼容白名单 | 挂载于 `/api/v1` CSRF 之外，采用独立 `access-token` 与解耦 `LeaseRegistry`，内部复用同角色 RBAC |
| `crates/adapters/jt808` | 纯 Rust JT/T 808(2013/2019) 与 JT/T 1078 音视频协议栈 | 终端自动映射为 20 位虚拟国标设备与统一 `channel_id` |
| `crates/adapters/onvif` | WS-Discovery 组播/单播探测、`wvp-onvif-relay` 跨网段代理、SOAP 1.2 客户端 | 自动 `GetSystemDateAndTime` 时钟校偏、纯 Rust RFC 2617 HTTP Digest `401` 协商、完整 `<Fault>` 错误解析 |
| `crates/adapters/vendor-sdk` | 海康 ISUP/EHome 协议帧、大华/海康插件 ABI 探测、`wvp-vendor-worker` 隔离工作进程 | 主进程与子进程通过回环 TCP JSON-RPC 通信，驱动崩溃隔离并自动重启 |
| `crates/adapters/gb35114` | 零外部密码依赖纯 Rust SM2/SM3/SM4、GB 35114 A 级双向鉴权/VKEK、国网 B 接口 | 支持通过 `GmCryptoProvider` 扩展外部 HSM/UKey 硬件密码机 |
| `crates/tools` | 独立运维工具集：`wvp-stress`、`wvp-migrate`、`wvp-parity` | 支持 50/100/300/500 路压测、旧库迁移（含 `legacy_upgrade$` 密码平滑升级）与验收报告生成 |
| `crates/server` | Axum 控制面、SIP UDP/TCP 引擎、SSE 事件总线、在线备份演练、任务中心、AI 助手与前端静态资源服务 | 优雅停机（`SIGINT`/`SIGTERM`）+ 启动期孤儿 Dialog `BYE` 与 RTP 端口回收 |

---

## 3. 双引擎存储、连接池与灾备架构

### 3.1 不可变通道主键与双引擎 `DbPool`
- **不可变内部主键 `channel_id`**：业务层与全部 `/api/v1` 接口统一使用系统生成的不可变 `channel_id`（而非裸 20 位国标编码），并结合 `UNIQUE(device_id, code)`，彻底避免多台 NVR 出厂默认通道编号碰撞导致串流或越权。
- **原生 SQLite + PostgreSQL 双引擎（[db.rs](../crates/storage/src/db.rs)）**：
  - `DbPool` 封装 `Sqlite(SqlitePool)` 与 `Postgres(PgPool)`，`wvp-server` 全部 510 处查询与集群租约均通过 `wvp_storage::db` 执行。
  - **SQLite 生产池配置**：通过 `SqliteConnectOptions` 在建池层对**每一条连接**强制注入 `foreign_keys=ON`、`busy_timeout=5s`、`synchronous=NORMAL`（非只读文件库启用 `journal_mode=WAL`，连接池上限 16），杜绝单连接 PRAGMA 遗漏导致的锁库或外键失效。
  - **PostgreSQL 生产启动守卫**：解析 `WVP_DATABASE_URL=postgres://...` 时在启动期执行 3 秒连接握手与 `SELECT 1` 探针，失败则返回脱敏错误并中止启动，**绝不静默回退至 SQLite**。支持通过 `wvp-server --check-pg <url>` 独立完成 45 张表幂等建表与 `PgStore` 探针校验。
- **连接池化 Redis 会话客户端（[redis.rs](../crates/storage/src/redis.rs)）**：
  - `RedisStore` 内置最多 16 条空闲 TCP 连接的复用池（`TCP_NODELAY`、5s 统一 IO 超时），建连时一次完成 `AUTH` 与 `SELECT`，遇服务端重启/空闲断链透明重连一次。
  - 后台 60 秒维护循环自动执行 `db.purge_expired_sessions()`，持续清理 SQLite/PostgreSQL 中的过期会话记录。

### 3.2 在线事务备份与隔离恢复演练（[backup.rs](../crates/server/src/backup.rs)）
- **WAL 安全在线快照**：SQLite 模式下通过 `VACUUM INTO` 生成单文件事务一致快照（不阻塞并发读写）；PostgreSQL 模式生成结构化逻辑 JSON 快照。
- **流式异步校验**：使用 `tokio::task::spawn_blocking` + 64 KiB 固定缓冲流式计算 SHA-256（O(1) 内存、不阻塞 Tokio 异步线程），同步执行 `PRAGMA integrity_check` 与 `PRAGMA foreign_key_check` 并输出 `.manifest.json`（记录 14 张核心业务表行数）。
- **隔离恢复演练与安全恢复**：`--verify-backup` 与 `POST /api/v1/system/backup/verify` 将快照拷贝至独立临时目录重新执行幂等建表并比对全表行数与 SHA-256，篡改文件将被拦截；`--restore` 先验签、自动留存 `.pre-restore-*.bak` 并清理旧 `-wal`/`-shm` 防止脏日志重放。

---

## 4. 认证、同角色防越权与全链路动态撤权

### 4.1 认证与防越权模型
- **口令与防爆破**：使用 Argon2id 存储口令（兼容旧库 `legacy_upgrade$md5/sha256` 首次登录自动升级），登录内置双维度限速（单账户 5 次/60s、单 IP 30 次/60s 返回 `429`），限速表与公开分享限速表均设 `10,000` key 容量硬上限与过期淘汰，防止扫描 OOM。
- **双通道会话与 CSRF**：Web 管理端使用 `HttpOnly` + `SameSite=Strict`（HTTPS 下追加 `Secure`）Cookie，所有 `POST` 强制校验 `X-WVP: 1` 及 `WVP_ALLOWED_HOSTS` 白名单；旧版 WVP 兼容客户端使用独立 `access-token` Header。
- **同角色动作 + 通道范围联检**：所有接口严格要求调用者在**同一个角色**内同时具备目标动作（如 `live:play` / `ptz:control`）与目标通道/设备范围（`*`、`device:{id}` 或具体 `channel_id`），彻底杜绝跨角色权限叠加放大；列表查询直接将范围条件 SQL 下推。

### 4.2 动态撤权与实时断流闭环
当管理员缩减角色权限/范围、删除角色、禁用账户或执行踢下线（`POST /api/v1/users/{u}/kick`）时，服务端在同一个事务提交后**毫秒级联动四条链路**：

```mermaid
sequenceDiagram
  participant Admin as 管理员
  participant Auth as auth.rs / Sa-Token
  participant Media as live / record / talk
  participant SSE as events.rs (SSE Bus)
  participant ZLM as ZLMediaKit

  Admin->>Auth: 缩权 / 禁用 / 踢下线
  Auth->>Auth: 更新 DB 并同步 SaStorage (SQLite/PG/Redis)
  Auth->>Media: revoke_account / reconcile_account
  Media->>ZLM: POST /index/api/kick_session (仅踢越权 session_id)
  Auth->>SSE: notify_auth_changed(username)
  SSE->>SSE: 实时重算允许通道或推送 event: auth_revoked 并关闭流
```

- **实时预览（`live.rs`）**：仅踢断被撤权通道对应的 ZLM `session_id`，同源流上的其他合法观看者不受影响；无状态 HLS 协议则撤销 30 秒租约与首次来源 IP 绑定，立即拒绝后续 `on_play`。
- **历史回放（`record.rs`）**：停止对应 SIP `Playback` Dialog 并调用 `kick_session` 断开回放流。
- **语音对讲（`talk.rs`）**：立即释放排他占用锁、停止 `startSendRtpTalk` 并向设备发 `BYE`。
- **SSE 长连接（`events.rs`）**：若账户被踢/禁用或失去 `device:list`，立即推送 `auth_revoked` 并主动终止流；若仅缩小通道范围，则原地刷新 `allowed_ch` / `allowed_devs`，不再推送越权事件。

---

## 5. 信令引擎与媒体流状态机

### 5.1 GB/T 28181 SIP 引擎（[sip.rs](../crates/server/src/sip.rs)）
- **厂商与网络兼容**：同时监听 UDP/TCP `5060`，支持无 `@` Request-URI、多 `Via` 头、尾部 NUL 填充、小写 `algorithm=md5`、NAT 临时端口与密码热重载；`challenges`（上限 `8,192`）、`replies`（上限 `8,192`）与 `traces`（上限 `2,048` 设备）均内置过期淘汰与容量封顶。
- **Catalog 分批与增量同步**：支持按 `(device_id, SN)` 合并分批目录、8 秒末包静默超时部分提交（标为「目录不完整」防卡死）、Catalog `SUBSCRIBE`/`NOTIFY` 增量增删改，以及 GB2312/GBK/GB18030/UTF-8 智能字符集解码。

### 5.2 源流共享与生命周期状态机（[live.rs](../crates/server/src/live.rs)）
- **共享键**：按 `(channel_id, profile)`（`main` / `sub`）隔离共享源流；设备传输策略（`udp` / `tcp_passive` / `tcp_active`）由设备级配置决定，避免对同一设备重复拉流触发 `486 Busy`。
- **状态机**：`Idle → Starting → Ready → Draining(10s) → Closing → Idle`：
  - 观看租约、云端录制、上级级联与免登录分享均计入源流引用；最后引用释放后进入 10 秒宽限期，期间新观看加入即原子取消拆流并秒开复用。
  - 所有活跃 Dialog 关键元组持久化至 `active_dialogs`，控制面异常重启后自动向设备补发合法 `BYE` 并调用 ZLM `closeRtpServer` 回收端口。
- **多 ZLM 节点调度、级联冷启动与 H.265 三级回退**：
  - 按网络域亲和与加权负载率（`(active_streams + 1) / (max_streams * weight)`，`f64::total_cmp` 防 `NaN`）自动选择健康节点并动态改写 SDP IP、播放基址与 WebRTC ICE 地址；节点失联自动避让并回收孤立会话。
  - 统一通道模型支持通过 `POST /api/v1/channels/{id}/update` 将任意接入来源（ONVIF / 推拉流 / 车载 808 / 厂商 SDK / 手工 / 国标）编辑为自定义 20 位国标编码、行政区划与业务分组并同步绑定多上级国标平台；收到上级 `INVITE` 时优先复用本地在播源流，本地无人观看时按 `source_type` 自动冷启动对应协议拉流（`proxy`/`push`/`onvif`/`vendor`/`jt808`/`gb28181`）并 `startSendRtp` 推流，上级 `BYE` 或断链时自动按引用计数回收冷启动源流。
  - 浏览器无法硬解 H.265 时按「① H.264 子码流 → ② 独立 FFmpeg 实时转码 Worker（携带每任务独立 `push_token` 鉴权）→ ③ 前端软解」顺序回退。

---

## 6. 前端工作台架构（Shadcn Admin + Dense Dashboard）

前端位于 [web/](../web/)，基于 **React 19 + TypeScript + Vite 8 + Tailwind CSS v4 + shadcn/ui**，严格遵循 [.ui-craft/brief.md](../.ui-craft/brief.md) 与 [.ui-craft/tokens.md](../.ui-craft/tokens.md) 的 Dense Dashboard 规范：

- **按路由懒加载**：实时监控、录像回放（含 `mpegts.js`）、电子地图、权限管理、安全国密、任务中心与 AI 助手均按路由独立分包，保证首屏秒开。
- **大列表、全站统一分页与增量对账**：设备（GB/T 28181 / ONVIF / JT/T 808 / 厂商 SDK）、通道目录、推拉流、国标级联、告警中心、审计日志、云端录像、下载任务、用户账户等全站数据接口统一采用向后兼容的服务端分页（传 `page`/`page_size` 时返回 `{ items, total, page, page_size, counts? }`），前端复用统一 `<PaginationBar>` 组件、固定右侧操作列、无依赖虚拟滚动窗口（`useVirtualSlice`）与 `/api/v1/events` 单调序号 `seq` SSE 增量更新；SSE 断线重连后自动调用 `GET /api/v1/sync/state` 比对摘要并按需全量校准；运行概览、侧栏与监控/回放通道栏严格统一四协议设备在线计数与父设备联动通道在线口径。
- **统一交互与可访问性**：全局命令面板（`Ctrl+K` / `⌘K`）、键盘行导航（`J`/`K`/`Enter`/`Esc`）、原生 Top-Layer `<Select>` 与统一 `ConfirmDialogHost`（零 `window.confirm()`）、页面不可见时自动暂停后台轮询（`useVisibleInterval`）。

### 6.1 国标设备与通道目录

- `GET /api/v1/devices` 与 `GET /api/v1/channels` 不传分页参数时保留数组响应。传入 `page` 或 `page_size` 后，每页最多 200 条。SQLite 和 PostgreSQL 在同一事务快照内按相同权限和筛选条件计算总数并取当前页。超出末页时返回空数组和实际总数，界面据此回到最后一页。
- 国标设备状态来自 SIP 内存。分页查询只为统计读取可见设备的编号，在内存中匹配状态，随后由数据库筛选和分页读取详情。`counts` 反映账号可见范围，`total` 反映筛选结果。
- 目录页用 `GET /api/v1/channels/tree?mode=device&summary=true` 查询分支和计数。另支持 `civil` 和 `group` 两种模式。移除 `summary=true` 可取得完整树。设备或业务分组的子目录通过 `parent` 搭配 `device_id` 或 `business_group` 查询，行政区划使用 `civil_code` 前缀。
- 设备页每 20 秒按当前条件刷新。页面恢复可见时立即刷新。SSE 通知在 400 毫秒窗口内合并，避免逐条重载目录。打开实时监控、批量授权和全局搜索等需要完整候选项的功能时，仍会加载相应的完整列表。

---

## 7. 容量规划与多实例扩展基线

### 7.1 推荐部署形态
- **单机中小规模（≤ 200～300 路、轻录像）**：1 × `wvp-server` + SQLite（WAL 连接池）+ Redis（会话）+ 1 × ZLMediaKit + Nginx。运维最简、零单点复杂度。
- **满载与高可用规模（500 路并发预览 + 连续录像）**：1～2 × `wvp-server` + PostgreSQL 16 + Redis 7（共享会话 + `lease_epoch` 集群租约）+ **2～3 × ZLMediaKit**（独立录像盘阵列 + S3/MinIO 归档）。**扩展原则：先扩媒体节点，再扩信令实例。**

### 7.2 典型场景吞吐与存储参考

| 场景 | 负载假设 | 估算吞吐 / 空间 | 关键工程约束 |
| --- | --- | --- | --- |
| 在线待机 | 500 台设备 / 60s 心跳 | ~8.3 次/秒 | 关注断电集中恢复时的 Catalog 分批入库与限流 |
| 日常预览 | 100 路 4 Mbps 主流 × 2 观众 | 入 400 Mbps / 出 800 Mbps | 按 70% 利用率需 >1 Gbps 出口 |
| 多屏监控墙 | 10 浏览器 × 16 路 512 kbps 子流 | 总出 81.92 Mbps | 多屏强制走 WS-FLV（规避 HTTP/1.1 6 连接限制）与子码流 |
| 满载预览 | 500 路 4 Mbps × 1 观众 | 入/出各 2 Gbps | 万兆网卡 + 多 ZLM 节点分摊网络与 SRTP 加密开销 |
| 连续录像 | 500 路 4 Mbps × 30 天 | 写 250 MB/s；约 648 TB（留 25% 余量约 810 TB） | 建议分节点挂载录像盘并配合 S3/MinIO 归档与分级清理 |

容量估算公式（十进制）：`录像路数 × 平均 Mbps × 0.0108 × 天数 × 录像时间占比`。

### 7.3 7×24 生产代码硬化基线
- **无短连接风暴**：Redis 会话客户端与 ZLM/Cluster/LLM HTTP 客户端均采用连接池复用与显式超时。
- **内存与存储有界**：登录限速、公开分享限速、SIP `challenges` / `replies` / `traces` 均有过期清理与硬容量封顶；过期 `sessions` 每 60 秒自动回收；在线备份流式计算 SHA-256，绝不阻塞异步运行时。
- **可观测与安全隔离**：`/metrics` 暴露 Prometheus 指标（支持 `WVP_METRICS_TOKEN`），Nginx 公网入口对 `/metrics`、`/hooks/` 与 `/internal/` 一律返回 `403`，数据库/Redis/Hook 入口严格仅监听 `127.0.0.1`。
