# 架构与实施路线

## 部署和容量

按 500 个可寻址通道规划，分别统计设备、通道、活跃源流、观看连接、转码路数和录像路数。一台 64 路 NVR 可能只有一个 SIP 注册，但承载 64 个通道。

- **起步形态（≤ 200~300 路、轻录像）**：1 个 Rust 控制实例 + PostgreSQL（轻量单机版用 SQLite）+ 1 台独立 ZLM + 专用录像卷；单实例无需 Redis。
- **满载形态（500 路并发预览 + 全量连续录像）**：1 个 Rust 控制实例（或按需双活）+ PostgreSQL + **2~3 台 ZLM 媒体节点**（各挂独立录像阵列或分布式存储），避免单台 ZLM 承担 250 MB/s 并发写盘、500 路 WebRTC SRTP/音频转码 CPU 与回放读 IO 争抢，同时消除媒体单点故障。**先扩媒体节点，再扩信令实例。**

| 测试场景 | 负载假设 | 纯视频吞吐或事件量 | 关键工程约束 |
|---|---|---|---|
| 在线待机 | 500 台设备每 60 秒一次心跳 | 平均 8.3 次/秒 | 另测断电恢复后的集中重连 + Catalog 分包写入风暴及限流背压 |
| 日常预览 | 100 路不同主流，每路 4 Mbps，各 2 人 | ZLM 入 400 Mbps，出 800 Mbps | 按 70% 链路利用率，出口需超过千兆 |
| 监控墙 | 10 台浏览器各看 16 路 512 kbps 子流 | 总出 81.92 Mbps（看相同 16 路入 8.19 Mbps；不同 16 路入 81.92 Mbps） | **多屏禁止走 HTTP/1.1 HTTP-FLV**（规避同域 6 连接上限），优先 WS-FLV 或受控路数 WebRTC；另测浏览器硬解上限与服务端 SRTP CPU |
| 满载预览 | 500 路各 4 Mbps，各 1 人观看 | 入、出各 2 Gbps | 万兆链路，按多 ZLM 节点分摊网络与加密开销 |
| 连续录像 | 500 路主流保存 30 天 | 写 250 MB/s，21.6 TB/天，648 TB/30 天（约 589 TiB） | 预留 25% 为 810 TB（约 737 TiB）可用空间，RAID 冗余另算；需评估 500 路并发 MP4 写盘、`moov` 写入、过期 `unlink` 抖动与回放读 IO 争抢 |

十进制容量公式为：`录像路数 × 平均 Mbps × 0.0108 × 天数 × 录像时间占比`。录像与预览复用源流时入流只计一次。跨节点复制、音频转码、协议开销、码率峰值和 H.265 转码另测。以上均为规划值，采购前应采集现场昼夜码率、关键帧间隔与保留策略。

~~~mermaid
flowchart LR
  UI["Shadcn Admin (HTTPS/WSS)"] -->|HTTPS / WS| R["Rust 控制服务"]
  R <-->|"SIP (UDP/TCP)"| D["IPC / NVR"]
  D -->|"RTP (PS/H.264/H.265/G.711)"| Z["ZLM 节点池"]
  R <-->|"API / 签名 Hook"| Z
  Z <-->|"WebRTC / WS-FLV / HLS & 对讲上行"| UI
  Z <-->|"按需转码"| T["独立 FFmpeg 转码池 (可选)"]
  Z --> V["分节点录像卷 / 阵列"]
  R --> P[("PostgreSQL / SQLite")]
  R <-->|SIP| U["上级平台 / 网闸"]
  Z <-->|RTP| U
~~~

- **多网段与出口路由**：按设备、浏览器和上级平台所属网络域（内网、公网、专网、网闸）配置并动态下发 SDP 收流地址、浏览器可达域名、WebRTC `externIP` / ICE 候选地址及级联出口，不依赖单一全局静态外网地址。
- **接口与 Hook 安全**：ZLM 管理接口与 Hook 走内网，Hook 通过 **共享密钥/签名 + IP 白名单（或 mTLS）** 校验来源，不强制增加额外代理跳数；浏览器访问与麦克风对讲强制 HTTPS/WSS，仅持有短期播放凭证。视频流直接在设备、ZLM、浏览器与上级平台间传输。

## Cargo Workspace 模块边界与状态持久化

遵循“先收敛核心、稳定再外拆”的模块化单体原则，避免早期切分过多 crate 产生循环依赖与过度抽象。

### 核心模块（M0~M2）

| 目录 | 职责 |
|---|---|
| `crates/core` | 领域模型、内部主键定义、配置、统一错误、事件总线与 Prometheus 指标 |
| `crates/storage` | SQLx 数据访问、分库迁移与一致性测试（**P0 锁定 PostgreSQL + SQLite**） |
| `crates/sip` | SIP 传输/事务/Dialog 及 GB/T 28181（MANSCDP/MANSRTSP/SDP/编码识别）；M0 用脱敏真机报文评估 `rsip` / `rsipstack` 后确定自研范围 |
| `crates/media` | 媒体节点调度、ZLM HTTP API/Hook 封装、收流/回放/对讲/录制/推拉流/转码抽象与会话状态机 |
| `crates/server` | Tokio、Axum、tracing、REST `/api/v1`、WebSocket、`auth` 认证授权模块、在线诊断与静态资源嵌入 |
| `web`、`tests`、`deploy` | Shadcn Admin 前端、真机报文回放与集成测试、部署模板 |

### 按需扩展模块（M3+ 独立隔离）

| 目录 | 职责 |
|---|---|
| `crates/cascade` | 多上级级联、虚拟目录映射、上级回放/对讲转发与网闸适配 |
| `crates/compat-wvp` | 独立旧 WVP API 兼容适配层（仅覆盖 M0 盘点确认在用的接口白名单，与 `/api/v1` 状态解耦） |
| `crates/adapters/*` | JT/T 808/1078、ONVIF、海康/大华 SDK（独立隔离进程）等按需启用的协议适配器 |

### 状态持久化与恢复

- **通道主键与唯一键**：业务层与所有 `/api/v1` 接口统一使用系统生成的不可变内部主键 `channel_id`（UUID/Snowflake），不直接用 20 位国标号做全局主键。逻辑唯一约束为 `(source_type, source_instance_id, external_channel_id)`（GB28181 下包含父设备唯一 ID），彻底规避不同 NVR 出厂默认通道号冲突。级联映射以 `(platform_id, mapped_code)` 联合唯一。
- **持久化对象**：设备、通道、目录、用户与角色范围授权、媒体节点、平台映射、录像计划与片段索引、告警、审计日志、**用户会话**以及**活跃 SIP Dialog 关键五元组**（`call_id`、`from_tag`、`to_tag`、`remote_target`、`cseq`、`ssrc`、`zlm_node`、`rtp_port`、`session_kind`）。
- **内存态与重启恢复**：`DashMap` 保存本实例瞬时 SIP 事务、设备心跳租约和观看租约映射。服务重启后，读取持久化的活跃 SIP Dialog 与录制/级联任务并向 ZLM 查流核对：有效任务继续接管；孤立资源既关闭 ZLM 端口，也使用持久化的 Dialog 发送合法 `BYE` 释放设备侧会话，且只清理带本服务命名空间的资源。
- **多实例信令集群（M4）**：用 Redis 租约与单调递增 `lease_epoch`（Fencing Token）标识设备归属。不仅 TCP 请求需转发到入向连接持有者，**NAT 后的 UDP 设备也必须保持发包亲和性**（通过前端 L4 一致性哈希或无状态 SIP Proxy 保证回包出自收到心跳的同一 IP:Port）。数据库写操作携带 `WHERE lease_epoch = ?` 条件防脑裂，ZLM 流标识绑定会话代际号，防止旧实例在途清理误杀新实例建流。

## 第一条可运行链路（M1 闭环）

1. **注册、NAT 保持与 Catalog 容错合并**
   - `REGISTER` 完成 Digest 鉴权，记录真实来源 IP:Port（UDP `received`/`rport`）并复用入向 TCP 连接用于后续反向信令；心跳续期，超时标离线。
   - 按 `(device_id, SN)` 合并分批 Catalog 并去重，自动识别 GBK/GB18030/UTF-8 编码。正常收齐 `SumNum` 立即提交；针对真机 `SumNum` 不准或 UDP 偶发丢包，**设置末包静默超时（如 5~10 秒）**：已收到有效数据时按部分更新策略合并提交并触发“目录不完整”告警，避免目录永久卡死在旧状态或空白状态。
2. **通道查询与观看租约申请**
   - `GET /api/v1/channels` 按内部 `channel_id` 与当前用户的通道范围分页查询。
   - `POST /api/v1/live-sessions` 提交内部 `channel_id` 与码流档位（主/子流），后端执行“同角色动作 + 通道范围”联合校验，返回独立观看租约 `lease_id` 与状态。
3. **源流共享与建流状态机**
   - **共享键**：同一 `(channel_id, stream_profile)` 共用一路源流；传输模式（UDP / TCP 被动 / TCP 主动）由设备接入配置决定，不纳入共享键，避免对同一设备重复拉流触发 `486 Busy`。
   - **生命周期状态机**：`Idle → Starting → Ready → Draining(10s) → Closing → Idle`：
     - `Draining` 宽限期内若有新引用加入，原子取消拆流任务并直接复用现成流。
     - `Closing` 阶段若有新请求进入，串行排队等待 `BYE` 完成与端口释放后再触发新 `INVITE`，避免并发 `BYE` + `INVITE` 导致设备拒接。
   - **收流与 SSRC 兼容**：选健康 ZLM 节点，按规范分配 10 位十进制 SSRC（实时点播 `0` 开头，历史回放/下载 `1` 开头）。UDP/TCP 被动模式先调用 `openRtpServer` 获取单流独立端口再发 `INVITE`；TCP 主动模式按设备 200 OK 返回地址配合 `connectRtpServer` 建连。单流独立端口天然隔离串流，默认允许按 200 OK 修正或按设备配置关闭严格 SSRC 过滤以兼容杂牌真机。
   - **就绪判定与 ZLM 参数基线**：按节点和流 ID 匹配 `on_stream_changed` 注册回调，允许回调先于 SIP 200 OK 到达，两者均成功后发布 `ready`。M0 固化 ZLM 关键参数（`wait_track_ready_ms`、`wait_add_track_ms`、`gop_cache`、`modify_stamp`），防止无音频流或晚到轨道拖慢首帧。
4. **多协议播放、音频兼容与 H.265 策略**
   - WS 推送 `ready` 后，前端凭 `lease_id` 换取短期签名播放凭证（`play_token`）。
   - **协议选择**：单屏低延迟预览优先 **WebRTC**；4/9/16 分屏监控墙优先 **WS-FLV（`mpegts.js` over WebSocket）** 或受控路数的 WebRTC（严禁多屏使用 HTTP/1.1 HTTP-FLV）；移动端或弱网回退 **HLS**。
   - **音频兼容（G.711A）**：国标摄像机主流音频为 G.711A (PCMA)。WebRTC 原生透传 PCMA/Opus；WS-FLV / HLS / MP4 录制由 ZLM 按策略转码为 AAC 或按配置静音/去音频，避免浏览器 MSE 解码报错或静音。
   - **H.265 处理基线**：明确浏览器基线为支持 HEVC 硬解的现代 Chrome/Edge；当终端无法解码 H.265 时，按顺序回退：**① 请求 H.264 子流 → ② 进入独立 FFmpeg 转码 Worker（独立配额与硬件加速预算）→ ③ 可选评估前端 WebCodecs/WASM 软解兜底**。切换封装无法解决解码问题。
5. **引用计数、断网兜底与优雅拆流**
   - `DELETE /api/v1/live-sessions/{id}` 幂等释放观看租约。断网或浏览器异常崩溃通过 **WS 租约绑定（断连宽限 15~30 秒超时释放）或 HTTP 心跳续租** 兜底，同时以 ZLM `on_stream_none_reader` / `on_flow_report` 核对并清理孤立连接。
   - 录像、级联、可撤销分享均计入引用；最后一个引用释放后进入 `Draining(10s)`，到期无新引用则转 `Closing`，按事务状态发 `CANCEL` 或 `BYE`，关闭端口并回收 SSRC。迟到的 200 OK 需先 `ACK` 后 `BYE`，所有回调校验会话代际号，旧回调不能关闭新会话。
6. **故障注入与可观测性**
   - 注入重复 Hook、无媒体超时、Catalog 丢包、设备掉线与 ZLM 重启，验证超时补偿与资源零泄漏。
   - 日志以 `request_id`、`call_id`、`stream_id`、`lease_id` 串联并自动过滤敏感凭据；暴露 Prometheus 指标（设备在线率、SIP 事务成功率/P95 耗时、RTP 端口余量、ZLM 带宽与磁盘水位、录像写入异常），管理端支持按设备实时查看 SIP 信令交互日志。

## 核心扩展媒体链路（M2~M3）

- **设备录像回放 vs 云端录像回放**：云端录像直接走 MP4 HTTP Range 点播；设备录像回放通过独立 GB28181 `Playback` 会话拉实时流，暂停、倍速与进度拖动通过 **SIP `INFO`（MANSRTSP：`PLAY`/`PAUSE`/`Scale`/`Range`）** 下发给设备，前端拖动时同步 flush/重建播放器缓冲。
- **语音广播与双向对讲**：强制浏览器 HTTPS 环境，上行路径为“浏览器 WebRTC 麦克风推流 → ZLM（Opus/PCM 转 G.711A）→ `startSendRtpTalk` 推送设备”。同时兼容标准 GB28181 `Broadcast`（平台发 `MESSAGE`、设备反发 `INVITE`）及厂商双向 `sendrecv` `INVITE`，同一通道对讲加排他占用锁并向界面展示占用者。
- **多上级级联与网闸**：上级点播实时流复用本地源流；上级点播设备录像单独建回放流并透传 `INFO` 控制；上级对讲经本地 ZLM 转发给下级设备。网闸互联场景通过独立出口配置约束固定端口区间、单向/协议白名单及 SIP/SDP 地址改写。

## Shadcn Admin 管理端

所有页面、弹窗、播放器控件与异常状态均按 ui-craft Dense Dashboard 设计。开发和评审前读取[设计规范](../.ui-craft/brief.md)和[主题与组件参数](../.ui-craft/tokens.md)。模板提供组件和工程基础，页面布局按值守任务组织。

以 [satnaing/shadcn-admin 固定提交](https://github.com/satnaing/shadcn-admin/tree/de00d9aecf83d50a2aba9770fdf25c4811b39281) 为起点，保留侧栏、顶部导航、深浅主题、布局设置与许可说明，移除演示业务。采用 React、TypeScript、Vite、Tailwind CSS、shadcn/ui、TanStack Router、Query 和 Table。中文默认，播放器独立懒加载。

| 路由 | 页面与交互 |
|---|---|
| `/overview` | 在线通道、活跃源流、观看数、节点带宽、录像剩余天数与写入健康告警，指标可下钻 |
| `/live` | 左侧可搜索虚拟目录树，中间 1/4/9/16 分屏，右侧可收起云台、预置位、对讲。双击放大，恢复时保留原布局 |
| `/records` | 设备（SIP INFO 流控）与云端（MP4 点播）来源切换，日期、时间轴、片段缺口、倍速、下载任务和录像计划 |
| `/devices`、`/streams` | 分页表格、列筛选、批量分组，Sheet 展示详情与**实时 SIP 信令诊断日志**，管理国标、推拉流及已启用适配器 |
| `/cascade`、`/media` | 平台授权树、编号冲突提示、节点容量、端口、转码队列和活跃会话诊断 |
| `/alarms`、`/map` | 告警列表联动快照与录像，支持**内网离线瓦片地图**、WGS-84/GCJ-02 坐标转换与轨迹回看 |
| `/system` | 用户、角色、通道范围权限、审计日志、配置和版本信息 |

`web/src/features` 按业务拆分，Query 管理服务端缓存，Zustand 管理分屏、焦点与音量。WS 重连后拉取快照校准状态。播放器统一封装 **WebRTC、WS-FLV（mpegts.js over WS）、HLS（hls.js）** 的挂载、播放、重连换票、停止与销毁。多屏默认子流、优先 WS-FLV 且只开一路声音，切页自动释放租约与连接。危险操作用 `AlertDialog` 明示影响，后端二次鉴权。生产可嵌入前端构建产物，独立部署时 SPA 回退排除 API 与媒体路径。

## 认证与权限设计

管理端统一使用 [Sa-Token Rust](https://github.com/sa-tokens/sa-token-rust/tree/dadb84319f05dc757d290ab1edf2c99ccd37e001)。本次核对的源码工作区版本为 0.2.1，M0 编译验证后锁定依赖。

- **认证与授权分工**。参考 [Axum 示例](https://github.com/sa-tokens/sa-token-rust/blob/dadb84319f05dc757d290ab1edf2c99ccd37e001/examples/axum-full-example/src/main.rs)，在 crates/server 的 auth 模块接入 sa-token-plugin-axum 的 axum-08 功能和 SaTokenLayer。业务库管理账号与角色授权，Sa-Token 处理登录态、角色与动作检查、注销和踢下线。Authorizer 对具体资源做同角色联检，禁止仅凭合并后的权限列表放行。旧客户端由 compat-wvp 解析独立 Header 凭据，迁移后重新登录。
- **单实例持久化**。显式选择存储，生产启动发现仅配置内存时拒绝启动。PostgreSQL 接入前须补齐列表与原子操作并通过同一套会话测试。0.2.1 的 list_push 等方法返回 Unsupported，SQLite 登录测试已确认登录流程需要列表操作。候选适配器为 [DatabaseStorage](https://github.com/sa-tokens/sa-token-rust/blob/dadb84319f05dc757d290ab1edf2c99ccd37e001/sa-token-storage-database/src/lib.rs)，复用兼容连接池时通过 from_pool 创建并单独执行 migrate。该提交仅实现 PostgreSQL。SQLite 版在 storage 模块实现 [SaStorage](https://github.com/sa-tokens/sa-token-rust/blob/dadb84319f05dc757d290ab1edf2c99ccd37e001/sa-token-adapter/src/storage.rs)，验证过期、续期、删除、并发和命名空间隔离。多实例使用 Redis 共享会话。
- **M0 验证**。两种单机库分别测试登录、Cookie 与 Header、重启续用、过期拒绝、单端踢出和全账号退出。构造角色甲可控通道 A、角色乙仅可看通道 B，断言控制 B 返回 403。M1 验证踢出后撤销对应观看租约，登录态持久化与播放恢复分别验收。
- **同角色动作 + 通道范围联检**：数据库维护 `users`、`roles`、`permissions`、`user_roles`、`role_permissions`、`role_channel_scopes`。角色授予动作权限及对应的通道范围，**必须在同一角色下同时满足动作与目标通道范围才能放行**，防止多角色权限交叉放大。默认拒绝；列表查询直接下推数据范围过滤，单条操作二次校验目标通道归属。
- **双通道凭证与 CSRF**：Shadcn Admin 登录后请求 `/api/v1/me` 获取菜单、动作和用户信息。未登录返回 `401`，权限不足返回 `403`。浏览器优先采用同站 `HttpOnly`、`Secure` Cookie，写操作校验 CSRF，WS 握手校验 `Origin` 与会话；OpenAPI / 旧客户端使用独立 Header Token 鉴权（免 CSRF）。SIP Digest、ZLM Hook 和设备推流均使用独立凭据，禁止将管理端会话 Token 传给摄像机或拼入媒体 URL。
- **撤权断流与 ZLM 会话绑定闭环**：
  - 后端签发短期 `play_token`（绑定 `lease_id`、`user_id`、`channel_id`、`stream_id` 及短过期时间）；播放器连接 ZLM 触发 `on_play` Hook 时，后端核验 `play_token` 并建立 `(lease_id, user_id) ↔ (zlm_node, zlm_session_id, protocol)` 映射，同时通过 `on_flow_report` 清理已断开连接。
  - **票据防重用**：`play_token` 采用短有效期 + 租约绑定（长连接可按需启用单次消费，前端断线重连凭有效登录态向控制面重新换票）；租约撤销或过期后原播放 URL 立即不可再用。免登录分享使用独立可撤销 `share_token`，与用户会话隔离。
  - **按协议区分撤权 SLA**：角色变更或踢下线时立即失效权限缓存、撤销观看租约与 WS 订阅，保留同流的其他合法观看者：
    - **长连接协议（WS-FLV / RTSP / RTMP / WebRTC）**：通过 ZLM `/index/api/kick_session` 立即断开该用户连接；**M0 必须专项实测验证 WebRTC 媒体 `WebRtcSession` 的实际 `session_id` 获取与实时踢断能力**。
    - **无状态分片协议（HLS）**：撤销租约与 `ZL_COOKIE` 鉴权状态并拒绝后续 `on_play`，在有限分片/Cookie 窗口内停止续播（受协议无状态特性限制，不作为毫秒级即时断流阻塞项，但须记录窗口上限）。

## 里程碑、压测与迁移

| 阶段 | 范围定位 | 退出条件 |
|---|---|---|
| M0 基线 | 技术验证与边界冻结 | 固定上游提交、ZLM 版本与 **2~3 家主流品牌**测试设备（如海康 + 大华/宇视）；验证 `rsip`/`rsipstack`、ZLM WebRTC/WS-FLV `kick_session`、G.711A→AAC 与 `wait_track_ready_ms` 参数；盘点旧 API 实际在用白名单；搭建核心 crate、PG/SQLite 迁移、CI 与报文回放 |
| M1 实时视频 | P0 最小闭环 | 主流品牌真机 IPC 与 NVR 跑通第一条链路六步；两个浏览器共用一路，踢掉或关闭其一不影响另一方；重启控制服务后孤立流可 `BYE` 回收 |
| M2 值守核心 | P0 值守能力 | 云台、语音对讲、设备回放（INFO 控制）、云端录像与清理、告警、离线地图和同角色范围权限联调，验证跨日检索、G.711 音频播放与越权拒绝 |
| M3 互联与集群 | P0 高可用与级联 | 推拉流代理、多上级级联、多 ZLM 节点调度与故障切换，验证上级实时/回放点播与本地观看互不干扰 |
| M4 扩展与信创 | P1/P2 按需交付 | 信令集群（含 UDP NAT 亲和与 Fencing）；按业务裁剪落地旧 API 兼容层、JT/T 808/1078、S3 录像、28181-2022、ONVIF、达梦/金仓或厂商 SDK 隔离进程，未立项/缺硬件项明确标注范围状态 |
| M5 切换上线 | 容量与平滑迁移 | 完成迁移演练、故障注入、多节点容量压测、灰度与回滚，按对照清单出具差异报告 |

- **容量与性能验收**：M0 完成后再依据接口数、硬件到位与协议验证结果估算人周。分 50、100、300、500 路递增压测，分别报告模拟器与真机结果，记录首帧 P95、成功率、丢包、CPU、内存、端口、磁盘队列深度、MP4 过期清理抖动与网卡吞吐。基准条件为局域网 H.264、关键帧间隔 1 秒下冷启动首帧 P95 ≤ 3 秒，1000 次点播成功率 ≥ 99.5%，多 ZLM 节点满载运行 72 小时，停止后无遗留端口与设备会话；另增测现场典型 **2 秒 GOP** 与 **H.265 混合场景**基线。
- **平滑迁移与回滚**：先备份旧库与配置，在副本上演练导入设备、通道、权限、平台映射与录像索引，核对数量、关联及抽样播放。针对旧 WVP 的 **历史录像目录与 `streamId` 命名差异**，提供历史索引路径映射适配器而非强制搬迁存量录像文件；旧密码哈希不兼容时支持兼容升级或分批重置。按设备分批切换 SIP 目标，避免双控制冲突；保留旧服务与原录像卷，异常时停止新控制面、核对增量变更并切回旧注册目标。
