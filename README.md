# Rust WVP 视频接入与管理平台

目标为数百路规模的视频接入与管理平台。当前版本已完成 [长期开发台账](docs/long-term-task.md) 中 **T01–T24 全部功能闭环**及全部代码可落地稳定性迭代（详见 [发布验收与差异报告](docs/release-parity-report.md)）：涵盖双引擎 SQLite WAL / PostgreSQL 16 主库、连接池化 Redis + Sa-Token 全链路动态撤权（实时流/回放/对讲/SSE）、同角色通道范围联检、在线备份与隔离恢复演练、GB/T 28181-2016/2022 信令（含 GB2312/UTF-8 碰撞识别、云台/预置位/巡航/对讲/录像回放与倒放）、云端录像与 S3/MinIO 归档、多 ZLM 节点池与多上级国标级联、JT/T 808/1078、ONVIF（含时钟校偏与 HTTP Digest 401）、海康 ISUP/EHome 与大华 SDK 隔离进程、纯 Rust GB 35114 国密与国网 B 接口、旧 WVP API 兼容层、AI 值守助手、五方言信创 DDL 与压测/迁移工具链。

## 核心文档导航

| 文档 | 内容说明 |
| --- | --- |
| 1. [部署文档](docs/deployment.md) | 生产环境 Docker Compose 全栈部署、端口规划、异常排障与全链路验收 |
| 2. [说明文档](docs/overview.md) | 项目总览、核心功能矩阵、目录结构、产出二进制与环境变量速查表 |
| 3. [使用说明（附带系统截图）](docs/user-guide.md) | 全模块图文操作手册（含 15 张实机高清界面截图与排障指引） |
| 4. [更新服务文档](docs/upgrade-and-ops.md) | 生产滚动升级、在线备份演练、PostgreSQL 切换与 3 分钟应急回滚 SOP |
| 5. [架构文档](docs/architecture.md) | 总体拓扑、12-Crate 边界、双引擎存储、动态撤权闭环、状态机与容量规划 |
| — [功能对照清单](docs/parity.md) / [多节点与跨网段 ONVIF](docs/media-and-discovery.md) | 验收矩阵与复杂网络部署补充指南 |

首个交付目标（M1）是用主流品牌真实 IPC 和 NVR 跑通注册、目录同步、浏览器多协议播放、多人复用、单连接撤权与停止回收。

管理端采用 [Sa-Token Rust 与 Axum](docs/architecture.md#认证与权限设计)，由业务层补充同角色通道范围联检。

所有页面基于 Shadcn Admin，统一执行 ui-craft 的[设计规范](.ui-craft/brief.md)和[主题与组件参数](.ui-craft/tokens.md)。

## 运行本机版本

在仓库根目录执行以下命令。开发环境使用 Rust 1.100、Node.js 24 和 pnpm 11。

~~~powershell
pnpm --dir web install --frozen-lockfile
pnpm --dir web build
cargo test --locked
cargo run --locked
~~~

打开 [本地管理端](http://127.0.0.1:18080/)，首次访问为 admin 设置密码。没有预置密码。数据库位于 data/wvp.db，测试使用临时目录。前端修改后重新构建即可刷新。开发时也可以另开终端运行 pnpm --dir web dev。

管理端默认监听 `127.0.0.1:18080`，生产部署可通过环境变量 `WVP_HTTP_LISTEN`、`WVP_ALLOWED_HOSTS`、`WVP_COOKIE_SECURE=1`、`WVP_SESSION_BACKEND=redis` / `WVP_REDIS_URL` 配置，详见 [生产环境 Docker 部署指南](docs/deployment.md) 与 [deploy/](deploy/docker-compose.yml)（含多阶段 `Dockerfile`、`docker-compose.yml`、Nginx SSE/WSS 代理与 `.env.example`）。登录内置单账户 60 秒 5 次失败限速（返回 `429`）。页面组件取自 Shadcn Admin，许可见 [LICENSE](web/LICENSE-shadcn-admin)。

多台 ZLM 的容量与权重设置、跨网段摄像机发现及代理启动命令见[多节点调度与跨网段 ONVIF 接入](docs/media-and-discovery.md)。

## 主服务存储配置与备份演练

`wvp-server` 基于 `wvp_storage::DbPool` 原生支持 **SQLite**（`sqlite://...`）与 **PostgreSQL**（`postgres://...` / `postgresql://...`）作为主业务数据库，启动前严格校验连通性与表结构（失败时返回脱敏错误并中止启动，**绝不静默回退**至其他库；指定未实现运行时的其他数据库协议亦会中止启动）。`/healthz` 返回当前生效的 `database` 与 `session_backend`。

Sa-Token 会话支持随主库持久化（SQLite `Store` 或 PostgreSQL `PgStore`）或独立部署 Redis（`WVP_SESSION_BACKEND=redis` + `WVP_REDIS_URL`，缺省 `redis://127.0.0.1:6379/0`）。Redis 启动检查会按配置执行认证、选库与 PING，失败或超过 5 秒即中止启动。

- **在线备份与隔离恢复演练**：管理员（`user:manage` + `*`）可在「任务中心 → 存储与备份」或通过 `GET /api/v1/system/storage`、`POST /api/v1/system/backup`、`POST /api/v1/system/backup/verify` 创建在线一致快照（SQLite 使用 WAL 安全 `VACUUM INTO`、PostgreSQL 生成结构化逻辑快照）并执行 SHA-256、`PRAGMA integrity_check`、`foreign_key_check` 与独立临时库建表回放校验（篡改快照将被拒绝恢复）；命令行支持 `wvp-server --backup <path>`、`--verify-backup <path>`、`--restore <backup> <target>`（恢复前自动校验、保留 `.pre-restore-*.bak` 并清理旧 `-wal`/`-shm`）及 `wvp-server --check-pg <postgres_url>`。

## SIP UDP 与 TCP 联调

管理端固定监听本机 18080。SIP 独立配置，缺少 data/sip.json 时不启动 SIP 监听。以下步骤适用于隔离测试网内的直连设备。

推荐先在「国标设备」添加设备，打开「SIP 设置」，选择本机网卡的 IPv4 地址、端口、平台编号、域和设备密码。首次保存会尝试绑定地址，成功后启动监听。密码修改或清除对后续注册即时生效，监听和平台参数变更需重启。页面不回显密码，留空保留已保存的设备密码。删除设备会撤销独立密码。若仍启用全局默认密码，设备可使用该密码重新自动注册。也可按以下步骤手工配置。

1. 在管理端登记设备名称与 20 位设备编号。将下方示例保存到仓库根目录下的 data/sip.json，替换设备编号和密码。实际摄像机接入时把 127.0.0.1 改为本机在设备网段上的 IPv4 地址。该文件含明文设备密钥，请限制本机访问权限，勿提交到 Git。

~~~json
{
  "listen": "127.0.0.1:5060",
  "tcp": false,
  "platform_id": "34020000002000000001",
  "realm": "3402000000",
  "passwords": {
    "34020000001320000001": ""
  }
}
~~~

2. 每台设备填入独立、非空的 SIP 密码。空密码、无效配置或端口冲突会使 SIP 监听启动失败，管理端仍可使用。手动修改后需要重启。
3. 摄像机填入同一平台编号、域、服务器地址和端口，认证用户名使用设备编号，默认使用 UDP。设置 `tcp` 为 `true` 后同一地址和端口同时接收 UDP 与 TCP，TCP 模式由设备发起并保持连接。心跳周期建议 60 秒。当前仅支持直连单 Contact、Digest MD5 无 qop、UTF-8 文本及无法按 UTF-8 解码时的 GB18030 回退。注册挑战有效期 60 秒。
4. 设备列表前台每 10 秒刷新。未配置表示未提供该设备凭据，等待注册表示已配置但尚未注册。注册最长 3600 秒，心跳不延长注册有效期。180 秒无心跳、注册到期或鉴权注销后显示离线。设备源地址或端口变化、服务重启后需要重新注册。

运行 `cargo test --locked sip::tests` 可在回环网卡和临时数据库验证报文往返，无需真实设备。此测试不覆盖厂商固件、跨网 NAT 和 ZLM。

## 目录同步与通道查询

- 设备首次注册、离线后重新注册或切换连接时自动请求 Catalog。普通续注册不触发重复同步。管理端可在设备列表点击「同步目录」，或在「通道目录」中展开设备后重试。TCP 复用设备入向连接，断线即标记离线。
- 按设备和 SN 去重。每个设备最多 10000 个 20 位编号的目录条目。以设备上报的 SumNum 为准，累计数量相等时在事务中替换该设备目录，完整的空目录会移除旧通道。设备少报 SumNum 可能导致提前完成，需要在真机联调时核对。
- 8 秒没有新条目或查询持续 60 秒后结束。部分结果仅更新已收到的条目，保留旧通道并标为「目录不完整」。无响应时标为「同步失败」，可手动重试。暂未实现查询事务重传和目录订阅。同步进度保存在内存中，通道保存在 SQLite 中。
- 通道目录支持 `按设备 / 行政区划 / 业务分组` 多级树切换（`GET /api/v1/channels/tree?mode=device|civil|group`），支持名称、编号、区划与分组搜索、服务端分页、手工补充通道（`POST /api/v1/channels`）及**编辑通道国标属性与一键向上注册**（`POST /api/v1/channels/{id}/update`、`GET /api/v1/channels/{id}/cascade-bindings`）：可将 ONVIF、拉流代理、推流通道、车载 808 或厂商 SDK 通道直接编辑为自定义 20 位国标编码、行政区划与业务分组并绑定至上级国标平台自动推送目录；上级平台 `INVITE` 支持本地复用源流与全协议冷启动按需起流。多个设备使用相同国标编号的通道时，按所属设备区分。
- SIP `REGISTER` 200 OK 响应附带 ISO-8601 `Date` 平台校时头；设备上线（可配置 `auto_sync_info`）或手动触发（`POST /api/v1/devices/{id}/info`）会查询 `DeviceInfo` 与 `DeviceStatus` 并入库展示厂商/型号/固件版本/通道数/状态。支持发起 Catalog `SUBSCRIBE`（`POST /api/v1/devices/{id}/subscribe`）与接收增量 `NOTIFY`（`ADD`/`UPDATE`/`ON`/`OFF`/`DEL` 及 `CivilCode`/`BusinessGroupID` 同步）。
- `GET /api/v1/devices`、`GET /api/v1/channels`、`GET /api/v1/onvif/devices`、`GET /api/v1/jt808/terminals`、`GET /api/v1/vendor/devices`、`GET /api/v1/streams/proxies`、`GET /api/v1/streams/push`、`GET /api/v1/cascade/platforms`、`GET /api/v1/alarms`、`GET /api/v1/audit-logs`、`GET /api/v1/cloud-records`、`GET /api/v1/downloads` 与 `GET /api/v1/users` 均按当前登录账户权限下推过滤，并统一支持向后兼容的服务端分页、关键字检索与精准状态/多协议计数；`/api/v1/overview` 与侧栏同步汇总四协议在线总数及联动父设备 SIP 状态后的精确通道在线数；`/api/v1/events` SSE 推送带单调递增序号 `seq` 的 `device_changed` / `channels_changed` / `resync` 增量事件，前端设备与通道列表采用虚拟滚动窗口并在 SSE 断线重连后通过 `GET /api/v1/sync/state` 校验摘要自动对账。`POST /api/v1/devices/{id}/catalog`、`/info`、`/subscribe` 同时检查目标设备的同角色查看与 `device:add` 权限，排队成功返回 202，未连接返回 409。沿用现有登录 Cookie 和 X-WVP 请求头。

## 多用户与同角色通道范围联检

首次访问为内置 `admin` 设置密码，自动绑定不可删除的 `administrator` 角色（拥有 `device:list`、`device:add`、`live:play`、`ptz:control`、`sip:configure`、`user:manage` 全部动作与全局 `*` 范围）。升级存量 `data/wvp.db` 时会自动将既有管理员迁移到新 RBAC 表。

- 管理端「访问权限」页支持创建自定义角色与平台用户：按角色并列配置动作权限与设备/通道范围，保存前展示权限增减与受影响账户。
- 严格执行**同角色动作 + 通道范围联检**：同一用户拥有多个角色时，必须在**同一个角色**内同时具备请求动作和目标通道/设备范围才会放行，防止跨角色权限交叉放大（例如甲角色可控通道 A、乙角色仅可看通道 B，控制通道 B 会返回 403）。
- 角色缩减范围、移除 `live:play`/`ptz:control`、禁用账户或点击「踢下线」（POST /api/v1/users/{username}/kick）时，服务端立即同步更新 Sa-Token 权限/会话（兼容 SQLite / PostgreSQL / Redis 全会话后端及 Cookie/兼容层多会话），即时调用 ZLM `kick_session` 断开越权或全部活跃实时预览、录像回放与语音对讲会话，并实时刷新或通过 `auth_revoked` 终止已建立的 `/api/v1/events` SSE 长连接，同流其他合法观看者不受影响。
- **审计日志、运行概览、首帧向导与一键视频诊断**：所有敏感操作（登录/退出、角色与用户变更、踢下线、设备登记、SIP 配置、云台控制、会话断开与分享创建/撤销）均落库至 `audit_logs`，拥有 `user:manage` 权限的管理员可在「审计日志」页按账户与动作检索；「运行概览」（GET /api/v1/overview）内置 5 步首帧接入向导（跟踪媒体节点、设备登记、SIP 监听、目录同步直至浏览器首帧解码，首帧进度按账号保存在当前浏览器），优先列出待处置的离线设备与目录同步异常并支持一键发起 7 阶段全链路「视频诊断」（串联注册 → 目录 → 调度 → RTP 分配 → SIP INVITE → 媒体收流 → 浏览器首帧并支持导出含脱敏 SIP 摘要的诊断报告）；设备列表每行提供「视频诊断」弹窗与「信令日志」右侧抽屉（GET /api/v1/devices/{id}/sip-logs），支持方向筛选、自动刷新与复制最近 64 条经脱敏（隐藏 Authorization/Cookie/nonce 及 XML 密码/密钥/令牌）的 SIP 收发报文。
- **可撤销免登录通道分享**：拥有通道 `live:play` 权限的用户可在顶部「分享管理」弹窗（或通道目录行「分享」）创建带有效期的独立分享链接（`POST /api/v1/shares`，完整链接仅生成时展示一次）。访客打开 `/?share=<token>` 无需登录即可通过 `/api/v1/public/share/*` 观看 WebRTC / WS-FLV（计入源流引用、走单次 `play_token` 与 ZLM `on_play` 校验，完全隔离后台接口与云台权限）；撤销分享（`POST /api/v1/shares/{id}/revoke`）立即调用 ZLM `kick_session` 踢断该链接的全部活跃连接且原链接不可复用。

## 多 ZLMediaKit 节点池与多网段路由

平台通过 SQLite `media_nodes` 与 `network_routes` 表统一管理多台 ZLM 节点；若数据库尚无节点且本机存在历史 `data/zlm.json`，服务启动时会自动迁移导入为 `default-zlm`（保留 `cargo run --locked -- --check-zlm` 与 `POST /api/v1/media/check` 兼容）。

- **节点管理与健康探测**：管理端「媒体节点」页（`GET/POST /api/v1/media/nodes`、`/{id}/update`、`/{id}/delete`、`/{id}/probe`、`/probe`）展示各节点在线状态、活跃流数/容量上限、RTP 端口余量、汇总带宽与告警，并每 15 秒自动健康探测（调用 ZLM `getServerConfig`/`getMediaList`/`listRtpServer`）。列表接口对 `secret` 掩码脱敏，编辑留空保留原密钥。
- **一键下发基线与 Hook 配置**：`POST /api/v1/media/nodes/{id}/apply-config` 通过 `setServerConfig` 安全下发首帧等待（`wait_track_ready_ms`/`wait_add_track_ms`/`modify_stamp`）、RTP 端口段、WebRTC `externIP` 与 6 类 `/hooks/zlm/*` 回调基线并落审计日志；Hook 鉴权兼容通过共享 `WVP_HOOK_KEY` 识别任意已登记的启用节点。
- **按网域动态路由与故障自动切换**：设备可配置所属网络域（`lan`/`wan`/`vpn`/`gatekeeper`），点播调度时按网络域亲和与加权负载率选择最低负载健康节点，并按 `network_routes` 覆写 SDP 收流 IP、浏览器播放基址（WS-FLV/HLS）及 WebRTC SDP Answer ICE 地址（支持 `GET /api/v1/media/resolve?zone=...` 试算）。探测到节点失联时自动清理该节点上的活跃会话与孤立 `active_dialogs`（下发 `BYE`），新点播自动避让故障节点切换至健康节点。
- **多上级国标级联与网闸出口适配**：管理端新增「国标级联」页，后端 `cascade_platforms` 与 `cascade_channels` 表支持配置多台独立凭据的上级国标平台（UDP/TCP、401 Digest MD5 注册/续期/注销、Keepalive 心跳与掉线自动重连），并通过 `(platform_id, mapped_code)` 唯一约束为同一本地通道向不同上级分配独立 20 位映射编号（冲突返回 `409`）。支持响应上级 `Catalog`/`DeviceInfo`/`DeviceStatus`/`RecordInfo` 查询与 `SUBSCRIBE`，实时 `INVITE` 复用本地源流经 ZLM `startSendRtp` 推流（按 `pin` 引用保活，单上级 `BYE` 不影响本地观看与其他上级），回放 `INVITE` 建独立下级回放会话并透传 MANSRTSP SIP `INFO` 流控，同时支持上级 PTZ 与语音广播转发；开启网闸模式时自动分配固定端口段并改写 SIP/SDP 出口地址。
- **Workspace 六模块拆分与 Prometheus 可观测性**：工程按无环依赖边界拆分为 `crates/core`（领域类型、H.265 回退抽象、`tracing` 自动脱敏订阅器与 Prometheus 指标注册表）、`crates/storage`（SQLite Schema/迁移、Sa-Token `Store` 与审计仓储）、`crates/sip`（SIP 脱敏、PTZCmd 编解码与时间工具）、`crates/media`（ZLM HTTP 客户端与 ICE 改写）、`crates/cascade`（级联报文分帧、SDP 解析与编号冲突检测）及 `crates/server`（Axum 服务与业务编排）。HTTP 中间件为所有 `/api/v1/*` 响应注入/透传 `x-request-id` 并记录脱敏 `tracing` 日志；`GET /metrics` 暴露 Prometheus `text/plain; version=0.0.4` 指标（设备在线率、SIP 事务成功率与累计耗时、RTP 端口余量、活跃源流/观看数、云端录像写入异常及级联/告警数）。
- **PostgreSQL 生产存储与双库一致性**：`crates/storage` 提供与 SQLite 全表对齐的 PostgreSQL DDL（[schema_pg.sql](crates/storage/src/schema_pg.sql)）、全功能 PostgreSQL 版 `PgStore`（实现 `SaStorage` 全部方法，含基于 `JSONB` 的 `list_push`/`list_remove`/`list_range`/`list_len`、原子 `compare_and_swap`/`set_if_absent`/`get_del`、`scan` 分页与 `purge_expired`）及抽象业务仓储 `Repository`（`SqliteRepo` / `PgRepo`）。服务启动读取 `WVP_ENV`、`WVP_DATABASE_URL`、`WVP_SESSION_BACKEND`，当 `WVP_ENV=production` 时显式拒绝纯内存会话或内存 SQLite 配置；将 `WVP_TEST_PG_URL` 指向独立的 PostgreSQL 测试库后，运行 `cargo test -p wvp-storage --locked` 和 `cargo test -p wvp-server --locked postgres_` 可验证存储、Sa-Token、服务启动、目录分页和权限范围。存储一致性测试和目录测试各自创建并清理独立 schema。
- **S3 / MinIO 云端录像归档**：后端新增纯 Rust AWS SigV4 客户端与归档调度器（[s3_archive.rs](crates/server/src/s3_archive.rs)），支持通过 `GET/POST /api/v1/cloud-records/s3/config`、`GET /s3/jobs`、`POST /s3/sync` 管理 S3/MinIO 凭据（响应脱敏、编辑留空保留）、异步上传队列与指数退避重试；云端 MP4 完成回调自动入队归档，可选上传后清理本地副本并由 `GET /api/v1/cloud-records/{id}/file` 透明代理 S3 `Range` `206` 点播/下载（遵循同角色 `live:play` 通道范围联检），并按远端保留天数自动执行 SigV4 `DELETE` 双层生命周期清理；前端在「录像回放」页新增「存储与归档」标签页并在录像列表标识本地/对象存储来源与归档状态。
- **JT/T 808 & 1078 车载视频网关与转国标**：新增独立适配器 crate [crates/adapters/jt808](crates/adapters/jt808/src/lib.rs) 纯 Rust 实现 JT/T 808（2013/2019）`0x7E` 转义编解码、终端注册（`0x0100`/`0x8100`）、鉴权（`0x0102`）、心跳（`0x0002`）、位置报警（`0x0200`，自动入库 `mobile_positions` 与 `alarms`）、实时音视频指令（`0x9101`/`0x9102`）、历史检索与回放上传（`0x9205`/`0x1205`/`0x9201`/`0x9202`/`0x9206`）以及 JT/T 1078 RTP（`0x30 0x31 0x63 0x64`）解析入流；支持通过 `WVP_JT808_LISTEN` / `WVP_JT1078_LISTEN` 启动网关并将车载终端自动映射为 20 位虚拟国标设备与统一 `channel_id`（直接复用实时监控、电子地图轨迹、告警中心与国标上级级联）；管理端「设备列表」页支持在「国标 GB/T 28181 / 车载部标 JT/T 808」间一键切换与参数配置。
- **旧 WVP-GB28181-Pro API 独立兼容层**：新增独立 crate [crates/compat-wvp](crates/compat-wvp/src/lib.rs) 与 [compat.rs](crates/server/src/compat.rs) 适配器，挂载于 `/api/v1` CSRF 中间件之外，采用独立 `access-token` Header Token 鉴权、`{ code, msg, data }` WVP 响应包、`PageInfo` 分页结构与独立解耦的 `LeaseRegistry` 租约映射表；覆盖登录/登出、设备/通道分页、实时点播/停流、云台控制（强制校验活跃观看租约）、设备录像检索/回放启停/下载、推拉流代理列表、上级平台分页（`/api/platform/query/{count}/{page}`）与媒体节点列表，内部统一复用 `App` 同角色动作+通道范围联检，并保持全部密码/推流密钥/代理 URL 凭据脱敏。
- **多实例信令集群与信创多方言适配**：`crates/storage` 新增 [cluster.rs](crates/storage/src/cluster.rs)（`device_leases` 表、单调递增 `lease_epoch` Fencing Token、`WHERE id=? AND lease_epoch=?` 防脑裂更新与 `stream_gen` 流代际防旧清理误杀）、[redis.rs](crates/storage/src/redis.rs)（纯 Rust RESP2 共享会话 `SaStorage` 与单调递增 `epoch` 租约客户端）及 [dialects.rs](crates/storage/src/dialects.rs)（由单一 PostgreSQL Schema 确定性生成并验证 SQLite、PostgreSQL、MySQL 8.0 `InnoDB/utf8mb4`、人大金仓 KingbaseES 与达梦 DM8 五方言全表一致 DDL 与占位符改写）；`crates/server` 新增 [cluster.rs](crates/server/src/cluster.rs) 提供 `/internal/cluster/forward`（`X-WVP-Cluster-Key` 常量时间校验与 `lease_epoch` 冲突返回 `409`）、`GET /api/v1/cluster/leases` 与 `POST /api/v1/cluster/dispatch` 跨实例反向信令转发。
- **GB/T 28181-2022 扩展与精准控制/图像配置**：`crates/sip` 新增 [gb2022.rs](crates/sip/src/gb2022.rs)（2016/2022 双版本协商、`CatalogExt2022` 扩展字段、绝对/相对精准 PTZ 与位置解析、抓拍上传 `SnapShotConfig`、OSD 叠加、视频遮挡区域、画面翻转与主/子码流 `VideoParamOpt` 编码参数 XML 编解码），`crates/cascade` 提供 `attach_gb_ver_header` 支持级联 `X-GB-Ver: 3.0` 协商；`crates/server` 在 `REGISTER`/Catalog 入库中同步版本与扩展属性，新增 [sip/gb2022.rs](crates/server/src/sip/gb2022.rs) 与 [gb2022.rs](crates/server/src/gb2022.rs) REST 接口（`/api/v1/channels/{id}/gb2022*`，全链路同角色通道联检与审计日志），并在 [channel_gb2022_configs](crates/storage/src/schema.sql) 持久化回读与配置；前端设备详情抽屉新增可折叠「国标 2022 高级配置」面板（[gb2022-panel.tsx](web/src/gb2022-panel.tsx)）。
- **GB/T 28181-2022 智能运维、存储卡管理与倒放回放**：在 [gb2022.rs](crates/sip/src/gb2022.rs) 扩展智能跟踪 `SmartTrack`、存储卡状态与管理 `SDCardStatus`/`SDCardCmd`、远程固件升级 `DeviceUpgrade`、设备端录像计划 `RecordPlanOpt` 与报警参数 `AlarmParamOpt` 编解码，在 [device_gb2022_ops](crates/storage/src/schema.sql) 持久化运维状态与升级进度通知；`MANSRTSP` 流控支持负倍速倒放（`Scale: -1.0`~`-4.0`、`reverse`）与关键帧抽帧回放（`keyframe` / `X-Keyframe-Only: 1`）；前端在「录像回放」页增加倒放/抽帧控制（[records.tsx](web/src/records.tsx)），在设备详情抽屉新增「国标 2022 智能运维、存储卡与升级」面板（[gb2022-ops-panel.tsx](web/src/gb2022-ops-panel.tsx)）。
- **ONVIF 全栈协议发现与控制适配器**：新增独立 crate [crates/adapters/onvif](crates/adapters/onvif/src/lib.rs)，纯 Rust 实现 FIPS 180-4 SHA-1 / Base64 与 WS-Security PasswordDigest、WS-Discovery UDP 组播/单播探测及完整 SOAP 1.2 客户端（Device 信息/能力/UTC 校时/重启/复位、Media/Media2 Profile 与 RTSP 取流、PTZ 连续/绝对/相对/预置位、Imaging 聚焦/光圈、Recording/Replay 回放）；后端新增 [onvif_gw.rs](crates/server/src/onvif_gw.rs) 与 `onvif_devices`/`onvif_profiles` 表，自动映射 20 位虚拟国标号与统一 `channel_id`（无缝复用实时拉流、通道目录 `ONVIF` 标签与国标上级级联，响应全程脱敏密码与 RTSP 凭据）；前端在设备页新增「ONVIF 发现与接入」弹窗与「ONVIF 摄像机」面板（[onvif-dialog.tsx](web/src/onvif-dialog.tsx)）。
- **海康 ISUP/EHome 与大华 SDK 隔离进程适配器**：新增独立 crate [crates/adapters/vendor-sdk](crates/adapters/vendor-sdk/src/lib.rs) 与隔离工作进程 `wvp-vendor-worker`（[worker.rs](crates/adapters/vendor-sdk/src/bin/worker.rs)），主服务与厂商驱动间通过回环 TCP JSON-RPC 通信（[ipc.rs](crates/adapters/vendor-sdk/src/ipc.rs)），子进程崩溃不影响主进程并自动拉起累计重启计数；纯 Rust 实现海康 ISUP/EHome CMS 帧编解码与 TCP 服务（[isup.rs](crates/adapters/vendor-sdk/src/isup.rs)，支持 `ehome_key` 常量时间校验、注册、保活、目录、告警与反向推送实时/回放/云台指令）；提供原生动态库按需探测插件 ABI 与完整模拟驱动（[ffi.rs](crates/adapters/vendor-sdk/src/ffi.rs)）；后端新增 [vendor_gw.rs](crates/server/src/vendor_gw.rs) 与 `vendor_gateways`/`vendor_devices`/`vendor_channels` 表（SQLite/PG 等五方言对齐，密钥仅存储不回显，虚拟国标号前缀 `8300000000` 并复用统一 `live-sessions` 与 RBAC 通道范围联检）；前端在设备页新增「厂商 SDK / ISUP」管理面板（[vendor.tsx](web/src/vendor.tsx)），支持查看 PID/重启次数/驱动模式与触发隔离演练。部署原生服务时需同时构建 `wvp-vendor-worker`（可由 `WVP_VENDOR_WORKER_BIN` 指定路径）。
- **GB 35114 A 级国密安全与国网 B 接口**：新增纯 Rust、零外部密码依赖的独立 crate [crates/adapters/gb35114](crates/adapters/gb35114/src/lib.rs)，实现标准 SM3（[sm3.rs](crates/adapters/gb35114/src/sm3.rs)）、SM4（[sm4.rs](crates/adapters/gb35114/src/sm4.rs)，S 盒基于 `GF(2^8)` 仿射变换现场构造，支持 ECB/CBC/CTR）、SM2 椭圆曲线密钥对/签名/验签（[sm2.rs](crates/adapters/gb35114/src/sm2.rs)）及可插拔 `GmCryptoProvider` 与外部 HSM/UKey 动态库探测接口（[crypto.rs](crates/adapters/gb35114/src/crypto.rs)）；实现 GB 35114 A 级证书链签发校验、双向挑战签名握手（拒绝过期/伪造/篡改证书）、SM4-CBC 封装+SM2 签名的 VKEK 协商及 SM4-CTR 加密码流帧（[gb35114.rs](crates/adapters/gb35114/src/gb35114.rs)）；实现国网 B 接口 XML 资源推送/应答/云台编解码（[sgcc_b.rs](crates/adapters/gb35114/src/sgcc_b.rs)）；后端新增 [security.rs](crates/server/src/security.rs) 与 `gm_certificates`/`gm_vkek_keys`/`sgcc_b_resources` 表及设备级 `gb35114_enabled`/`sgcc_b_enabled` 字段（五方言对齐，状态接口绝不回显私钥）；前端新增「安全与国密」页（[security.tsx](web/src/security.tsx)）。
- **AI 智能值守助手**：后端新增 [ai_assistant.rs](crates/server/src/ai_assistant.rs) 与 `ai_settings`/`ai_proposals` 表（五方言对齐），支持 `local_rule` 离线规则、`openai_compat` 与 `gemini` HTTP API（API 密钥仅存储不回显，外发前自动脱敏 `Bearer`/`sk-*`/`password`/`token`/`ehome_key`/`api_key` 等敏感凭据）；只读检索工具（设备/通道/告警/录像）与受控动作工具（预览/云台/预置位/断开会话）**全部强制继承调用者同角色通道范围联检**（越权返回 `403` 并落 `ai.tool.denied` 审计），控制类工具仅生成待确认提案经本人二次确认后才执行并完整写入 `ai.proposal.*` / `ai.tool.execute` 审计日志；前端顶栏新增可折叠「AI 助手」抽屉（[ai-drawer.tsx](web/src/ai-drawer.tsx)），展示二次确认操作卡片与一键跳转。
- **规模压测、旧 WVP 平滑迁移与发布差异报告**：新增工具箱 crate [crates/tools](crates/tools/src/lib.rs) 与三个 CLI 二进制：`wvp-stress`（50/100/300/500 路并发 SIP 注册/心跳/Catalog 风暴与点播停止零泄漏压测，[stress.rs](crates/tools/src/stress.rs)）、`wvp-migrate`（旧 WVP 设备/通道/角色用户/录像索引迁移与路径前缀重映射，旧密码哈希标记 `legacy_upgrade$` 以便平滑升级，[migrate.rs](crates/tools/src/migrate.rs)）及 `wvp-parity`（生成覆盖 A01–A14 与 B01–B06 全项的自动化发布验收报告 [release-parity-report.md](docs/release-parity-report.md)）；同步修复 [crates/compat-wvp](crates/compat-wvp/src/lib.rs) 中斜向/变焦 PTZ 方向字符串与 `wvp_sip::ptz::encode` 的映射不一致缺陷，以及 `ai_assistant.rs` 中 `query_alarms`/`query_records` 的表列名对齐问题。

## ZLMediaKit 只读检测

配置保存在本机 data/zlm.json，已由 Git 忽略。请限制文件访问权限。示例中的空密钥需替换为节点实际密钥。

~~~json
{
  "url": "https://media.example.com:5443",
  "secret": "",
  "allow_plain_http": false
}
~~~

从项目根目录执行 `cargo run --locked -- --check-zlm`，或登录后打开「国标设备 → 媒体节点」。每次检测重新读取配置，通过 POST 表单调用 getServerConfig，不跟随重定向，也不使用系统代理。HTTP 会明文传送密钥和配置，只有显式设置 allow_plain_http 为 true 才会发送。优先使用证书有效的 HTTPS。

POST /api/v1/media/check 沿用管理员全局设备查看与添加权限，响应仅包含状态、服务地址和媒体节点编号。检测成功只代表控制接口可达且鉴权通过，不代表设备能向 RTP 端口发流或浏览器可播放。不会修改 Hook 或其他节点配置。

## 实时监控开发版

先完成 SIP 注册和目录同步，在「通道目录」点击预览，或在「实时监控」选中画面后点通道。支持 1/4/9/16 分屏、智能分屏主/子码流与协议策略（单屏自动主码流/WebRTC、多屏自动子码流/WS-FLV，双击单画面放大与还原联动切换）、多画面互斥单路声音开关、按账户持久化至服务端 `wall_presets` 的多预案管理（恢复时逐槽位实时复核同角色 `live:play` 权限并自动剔除撤权或失效通道）、切换通道、全屏、重试和停止。缩小分屏数会停止未保留的画面。当前以支持 MSE 和 H.264/H.265 的桌面浏览器为基线，默认静音起播。

- 直连设备使用注册的 SIP UDP 地址或 TCP 连接，媒体默认使用 UDP RTP/PS；可在 `data/zlm.json` 中全局设置 `"rtp_mode": "udp" | "tcp_passive" | "tcp_active"` 与 `"strict_ssrc": true | false`，亦可在「设备列表 → 详情/信令」或 `POST /api/v1/devices/{id}/config` 按单台设备独立覆写传输模式与 SSRC 校验策略。TCP 主动收流模式（`tcp_active`）会以 `tcp_mode=2` 申请端口并下发 `a=setup:active`，收到设备 `200 OK` 后解析对端 SDP 地址与端口并调用 ZLM `connectRtpServer` 主动建连。data/zlm.json 的 url 同时决定管理 API 和浏览器播放地址。若设备需要不同的收流地址或 url 使用域名，增加 rtp_ip 字段，填写设备可达的 ZLM IPv4。SIP listen 须使用实际可达的网卡地址。
- 点击预览会在配置的节点申请动态端口，按 `(channel_id, profile)` 共享源流（同通道的主码流与子码流各自独立建流与复用）。需要 ZLM 开启 RTP 代理、RTMP 和 WS-FLV，允许对应端口入站。Rust 通过 isMediaOnline 查询 rtp 应用中的 RTMP 源，并在续租就绪时为每个观看租约同时返回短期单次 WS-FLV 地址（`/rtp/{stream}.live.flv?token=...`）与有限窗口 HLS 播放地址（`/rtp/{stream}/hls.m3u8?token=...`）。监控墙支持 `WebRTC 优先 / WS-FLV / HLS 回退` 协议切换，多屏自动切回 WS-FLV 并默认子码流以遵循流控策略。此版本不会自动修改远端节点配置。
- H.265 转码与回退策略抽象位于 `crates/server/src/transcode.rs`（`GET /api/v1/media/transcode-policy`），按「H.264 子码流 → 独立 FFmpeg 转码 Worker → 客户端软解」顺序决策。
- POST /api/v1/live-sessions 接收 `channel_id` 与可选 `profile`（`"main"` 或 `"sub"`，默认 `"main"`），返回 `lease`；GET /api/v1/live-sessions 按调用者权限返回活跃源流与观看租约，POST /api/v1/live-sessions/{channel_id}/revoke 可按 viewer ID 单独断开指定观看者而不影响同通道其他观看者（对应顶部「活跃会话」弹窗）。POST /api/v1/live-sessions/{channel_id}/renew 和 /stop 都以 JSON 提交 lease。前端在建流期轮询，就绪后约 8 秒续租一次。每个租约绑定登录会话，40 秒失效，最后一个租约释放后宽限 10 秒再拆流。
- 活跃 SIP Dialog 关键元组持久化保存在 SQLite 的 `active_dialogs` 表中；控制服务异常退出并重启后，启动阶段（以及首次通过「SIP 设置」启动监听时）会自动扫描遗留的 `wvp_` 命名空间记录，向设备发送合法 `BYE`（UDP 支持短时重传）并调用 ZLM `closeRtpServer` 回收端口。
- **限制**：逐连接播放鉴权与即时踢流需要启用下方 ZLM Hook（`on_play` / `on_flow_report`）；对于无状态 `hls` 协议，`on_play` 执行 30 秒有限窗口 + 首次来源 IP 绑定鉴权，租约停止、过期或撤权后立即拒绝后续分片/播放列表请求。WS-FLV 音频播放需要摄像机或 ZLM 输出浏览器兼容的 AAC 音轨（WebRTC 原生支持 G.711A/Opus）。

## 设备录像检索、回放与下载

管理端「录像回放」页支持跨日检索设备录像、可视化时间轴（区分有录像与缺口、点击定位）、播放/暂停/0.5x–4.0x 倍速/拖动定位以及下载任务管理：

- `POST /api/v1/channels/{id}/records/query`：下发 GB/T 28181 `RecordInfo` 查询并按 `(device_id, SN)` 合并分批响应（支持跨日、空片段、`SumNum` 去重与 8 秒静默超时部分返回）。
- `POST /api/v1/channels/{id}/playback/start`、`/renew`、`/control`、`/stop`：独立 `Playback` 会话（`1` 开头 10 位 SSRC、`s=Playback`、`t=start end`），持久化至 `active_dialogs`（`session_kind='playback'`）；通过 SIP `INFO` 发送 `MANSRTSP/1.0` `PAUSE` / `PLAY` / `Scale`（0.5x–4.0x）/ `Range: npt=...-` 流控指令，结束时发送 `BYE` 并调用 ZLM `closeRtpServer`。
- `POST /api/v1/channels/{id}/downloads`、`GET /api/v1/downloads`、`POST /api/v1/downloads/{task_id}/cancel`：独立 `Download` 会话（`s=Download`、`a=downloadspeed:{speed}`），任务状态落库至 `download_tasks`，取消即发送 `BYE` 并回收 RTP 端口。
- **云端录像计划、MP4 索引与分级清理**：管理端「录像回放」页支持在「设备录像 / 云端录像 / 录像计划」间切换。后端维护 `record_plans` 与 `cloud_records` 表，每分钟及调用 `POST /api/v1/record-plans/reconcile` 时检查计划。无人预览时自动申请源流，已有预览时复用并独立保活。流就绪后在所属 ZLM 启停录制，检查录制中断并重试，返回的 `failed` 为本轮需重试的任务数；通过 `/hooks/zlm/on_record_mp4` 回调自动入库 MP4 索引，按通道保留天数、通道空间上限与全局高水位执行非阻塞过期文件清理并在「运行概览」上报磁盘告警；`GET /api/v1/cloud-records/{id}/file` 提供 HTTP Range `206` 点播与 `?download=1` 下载，严格遵循同角色 `live:play` 通道范围联检并限制访问目录防止路径穿越。
- **RTSP/RTMP 推拉流代理、推流鉴权与转国标**：管理端新增「推拉流管理」页，支持拉流代理（`GET/POST /api/v1/streams/proxies`、`/update`、`/delete`、`/start`、`/stop` 与 `/api/v1/streams/reconcile`）与推流通道（`GET/POST /api/v1/streams/push`、`/update`、`/reveal`、`/rotate`、`/delete`）。拉流代理调用 ZLM `addStreamProxy`/`delStreamProxy`，支持常驻断源重连（每 15 秒巡检）、按需拉流（首个观看租约触发建流，无人观看宽限到期停拉）与脱敏审计；推流通道为每路分配独立 `publish_key`（列表接口仅返回掩码，支持审计化查看与轮换），`/hooks/zlm/on_publish` 对 `wvp_push_*` 执行常量时间密钥校验并对未授权 `wvp_proxy_*`/`live`/非法 `wvp_*` 推流一律返回 `401` 拒绝；拉流代理与推流通道均通过虚拟宿主机（不污染「设备列表」）映射为不可变内部 `channel_id`，并支持绑定唯一 20 位国标编码纳入统一通道模型，直接复用实时预览、可撤销分享与云端录像能力。
- **全业务统一 ZLM 节点调度、容错降级与维护模式**：实时点播、设备录像回放/下载、语音对讲、推拉流代理、云端录像、告警抓图与 ONVIF/JT808/厂商接入均统一经 `MediaPool` 按健康状态、网络区域（支持内置及自定义区域名如 `zone-a`）与权重负载调度，支持启动容量预占与候选节点故障自动重试；健康探测支持连续失败阈值（默认 3 次）降级保护现有会话与自动恢复，提供 `POST /api/v1/media/nodes/{id}/maintenance` 维护排水模式与 `GET /api/v1/media/nodes/{id}/sessions` 单节点实时业务会话视图。
- **ONVIF 多网络区域接入、发现代理管理与四段式诊断**：ONVIF 设备与发现代理（`/api/v1/onvif/relays`）支持绑定所属网络区域并按同区域优先调度 ZLM 节点；支持重复设备识别、批量接入（`POST /api/v1/onvif/devices/batch-enroll`）与四段式连通性诊断（`POST /api/v1/onvif/diagnose`：发现可达 → SOAP 登录取流 → 区域 ZLM 路由 → 临时 RTSP 拉流检测并自动清理）。
- **真实 SIP（UDP/TCP）设备模拟器与 RTP/PS 容量长稳压测**：`wvp-stress` 支持回环自检（`--tiers` / `--devices`）与直连生产环境（`--sip-target <ip:port>` + `--api-base <url>` + `--soak-secs <S>`），完成真实 401/Digest MD5 注册、RFC 3261 UDP 重传、Catalog 分批上报、Keepalive、INVITE/200/ACK/BYE 及 RFC 3550 PT=96 MPEG-PS UDP 推流与 SSRC 校验，自动统计首帧 P50/P95、RTP 到达数与端口/对话零泄漏验收报告（`--report-out`）。
- **多协议真 SQL 分页与值守交互优化**：国标设备、通道目录、ONVIF、JT808 与厂商 SDK 列表全部下推双引擎 SQL 分页、同角色范围联检与页内批量子项查询并补齐索引；运行概览直接展示计划录像缺口、媒体节点异常与待处理告警并兼容纯 ONVIF 部署首帧引导；设备批量选择跨页/变更筛选时明确提示不可见数量并支持一键收敛至本页；实时监控墙支持分屏画面拖拽交换与实时码率显示。
- **浏览器端到端自动化回归（Playwright + CI）**：仓库内置 [playwright.config.ts](web/playwright.config.ts) 与 [e2e/regression.spec.ts](web/e2e/regression.spec.ts)，执行 `pnpm --dir web test:e2e` 自动启动隔离 SQLite 库下的真实 `wvp-server`、双模拟 ZLM 与模拟 ONVIF 摄像机，验证明暗主题与 1440/1024/390px 响应式布局、多节点维护模式/连续失败降级恢复/节点会话弹窗、ONVIF 代理/四段诊断/即时刷新/纯 ONVIF 引导、跨页批量选择范围警告及跨账号 RBAC 权限隔离，已接入 `.github/workflows/ci.yml`。
- **生产部署、自检与运维脚本**：新增 `wvp-server --doctor` CLI 与管理员 `GET /api/v1/ops/doctor` 全栈自检（检查占位密钥/生产安全配置、数据库完整性与 WAL、Redis 会话探活、多 ZLM 节点连通性、录像目录可写性与计划缺口、FFmpeg 可用性）；[deploy/Dockerfile](deploy/Dockerfile) 同步打包 `wvp-onvif-relay`；`deploy/scripts/` 提供 `env-init.sh`、`healthcheck.sh`、`upgrade.sh`、`rollback.sh`、`backup-cron.sh` 标准运维脚本。
- **告警订阅、联动抓图录像、多路时间轴、批量运维与任务中心**：管理端新增「告警中心」、「电子地图」与「任务中心」页。后端支持 `POST /api/v1/devices/{id}/subscribe-alarm` 与 `/subscribe-position` 下发 GB/T 28181 `SUBSCRIBE`，接收 `NOTIFY`/`MESSAGE` `Alarm`（按 `(device_id, channel_code, alarm_time, alarm_method, alarm_type)` 去重入库）与 `MobilePosition` GPS 轨迹（自动计算 WGS-84 ↔ GCJ-02）；新告警自动联动 ZLM `getSnap` 抓图落盘（`/api/v1/alarms/{id}/snapshot`，带同角色范围联检与防路径穿越）并关联时间重叠的 `cloud_records`，告警列表与详情支持携带通道、时间与录像 ID 直接定位回放并在时间轴标记告警锚点；「录像回放」支持最多 4 路同步多路时间轴对比（`GET /api/v1/cloud-records/timeline`，严格按同角色 `live:play` 范围过滤）；后端提供 `GET /api/v1/tasks` 与 `POST /api/v1/tasks/batch-ops` 持久化批量目录同步、刷新信息、告警/位置订阅、批量配置与 S3 同步任务，并在「任务中心」集中追踪批量运维、录像下载与 S3 归档进度；支持批量确认/解决（`POST /api/v1/alarms/confirm`）、坐标转换（`GET /api/v1/map/convert`）、离线瓦片地图配置（`GET/POST /api/v1/map/config`）与设备定位/历史轨迹时间范围查询（`GET /api/v1/map/positions`、`/map/tracks`），前端内置无外部依赖的离线瓦片渲染与 SVG 轨迹回放控件。
- 验证：`cargo test --locked` 在回环地址覆盖 SIP、ZLM 管理与回调接口、同角色防越权联检、主子码流隔离及崩溃恢复，无需访问真实设备。真机验收应另行确认首帧、跨网 RTP、摄像机 SSRC/子码流兼容性、双浏览器观看撤权与重启后的端口和对话回收。

## 低延迟播放与云台

单画面优先使用 WebRTC，多画面默认 WS-FLV，工具栏可切换。浏览器通过 POST /api/v1/live-sessions/{id}/webrtc 提交租约与视频 SDP，服务端为该次协商签发独立单次 `play_token` 并固定使用当前流和 play 模式向 ZLM 协商（若 ZLM 返回会话 `id` 也会同步绑定到当前租约以便撤权踢断），媒体由浏览器直连。初次协商或出图超过 6.5 秒会尝试 WS-FLV。需要 ZLM 开启 WebRTC，ICE 地址及端口须对浏览器可达。运行中的 WebRTC 断开后可手动重试。

选中正在播放的画面，展开「云台」。八方向、变焦及停止使用 SIP DeviceControl。前端在窗口失焦和切换控制对象时尝试停转，后端每次点动 350 ms 后排队发送停止，UDP 额外重发一次。返回 202 仅代表入队，无法保证物理设备已执行。请先在测试设备上确认停止行为。云台面板同时按折叠分区提供**预置位管理**（`GET/POST /api/v1/channels/{id}/presets`、`POST /api/v1/channels/{id}/presets/query` 对应 `PresetQuery` 与 `PTZCmd` `0x81`/`0x82`/`0x83`，支持备注重命名与删除确认）、**巡航组**（`POST /api/v1/channels/{id}/ptz/cruise` 对应 `0x84`–`0x88`）、**看守位**（`POST /api/v1/channels/{id}/ptz/home` 对应 `<HomePosition>` XML）及**光圈/聚焦/雨刷**（`POST /api/v1/channels/{id}/ptz/aux` 对应 `0x41`/`0x42`/`0x44`/`0x48`/`0x40`/`0x8C`/`0x8D`），所有扩展控制均复用同角色 `ptz:control` 通道联检并写入审计日志。升级时为内置管理员一次性补充 sip:configure、ptz:control，云台点动同时校验 live:play、目标通道及当前观看租约。

- **语音广播与双向对讲**：监控墙右侧支持展开「语音对讲」（`GET /api/v1/channels/{id}/talk`、`POST /talk/start`、`/talk/webrtc`、`/talk/renew`、`/talk/stop`），兼容标准 GB/T 28181 `Broadcast`（平台发 `MESSAGE` 广播通知、接收设备反发 `INVITE` 并调用 ZLM `startSendRtpTalk`）与厂商 `sendrecv` 模式。浏览器上行采用 WebRTC `type=push`（独立单次 `talk_token`，由 `/hooks/zlm/on_publish` 校验防重用），同通道加排他占用锁（冲突返回 `409` 并标明占用者），支持 60 秒续租自动超时释放、静音/挂断及退出登录/踢下线立即释放并调用 `stopSendRtp`/`kick_session`。

## 可选的 ZLM 回调与逐连接撤权

支持 `on_stream_changed`、`on_play`、`on_flow_report` 与 `on_stream_none_reader` 四个回调。默认禁用。Rust 启动前设置 WVP_HOOK_NODE 为媒体节点 ID，WVP_HOOK_KEY 为独立的高熵随机密钥（至少 32 字节）。通过可信反向代理验证 ZLM 来源，覆盖外部传入的 X-WVP-Hook 头并写入该密钥，仅将 `/hooks/zlm/*` 转给回环管理端。禁止使用管理端会话或 ZLM API 密钥代替。没有部署该代理时保持禁用。

- `POST /hooks/zlm/on_stream_changed`：仅处理当前流名、rtp 应用、__defaultVhost__ 和 rtmp 协议的通知。正向事件仍需 SIP 成功应答，注销通知触发查流复核。无回调时沿用轮询。
- `POST /hooks/zlm/on_play`：针对 `rtp/__defaultVhost__/wvp_*` 流校验并单次消费 `params` 中的 `token`，成功返回 `{"code":0}` 并把 ZLM 会话 `id` 绑定到对应观看租约，失败或重复使用返回 `{"code":401}`。当该观看者停止、退出登录、租约过期、权限被撤或被「活跃会话」单独断开时，服务端调用 ZLM `kick_session` 仅踢断其对应连接，同流其他观看者不受影响。
- `POST /hooks/zlm/on_flow_report`：播放器断开时解除对应 ZLM 会话 `id` 绑定。
- `POST /hooks/zlm/on_stream_none_reader`：返回 `{"code":0,"close":false}`，由 WVP 统一在 10 秒宽限后通过 SIP `BYE` 与 `closeRtpServer` 优雅拆流。
