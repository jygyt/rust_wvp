# 自改 ZLMediaKit 直传 S3 与 Rust WVP 多存储节点联动设计

## 1. 背景与意图

用户已在自改 [ZLMediaKit](file:///C:/Users/yunzai/CLionProjects/ZLMediaKit) 中实现 S3/MinIO 直传录制与 `on_record_mp4` 存储元数据上报，希望省去在每台远端 ZLM 节点额外部署和维护 `wvp-archive-agent` 进程，直接采用「**自改 ZLM 直传 S3 → Hook 同步元数据至 Rust WVP → Rust WVP 鉴权并签发预签名直连回放**」的极简架构，支撑几百路视频 7×24 生产录像。

同时，当前仓库核查暴露出两类必须同步解决的问题：
1. **ZLM 侧生产隐患**：`S3MultipartWriter` 在 EventPoller 媒体线程中同步调用 `_slots.wait()` 阻塞，存在卡死直播流甚至死锁风险；`MP4RecorderS3Stream` 与 `FlvRecorderS3` 未填写 `info.file_size` 与 `info.time_len`，会导致 `rust_wvp` 断录检测全量误报；`S3Uploader` 仅支持 Path-Style 且在 Debug 日志打印鉴权头。
2. **`rust_wvp` 侧缺口与瓶颈**：工作区残留未提交的 `wvp-archive-agent` 代码；`on_record_mp4` 尚未解析 ZLM 上报的 S3 元数据；`s3_targets` 缺少对外直连 `public_endpoint`；管理端 [s3-storage.tsx](file:///c:/Users/yunzai/gitSpace/rust_wvp/web/src/s3-storage.tsx) 未同步多存储节点与直连回放 UI；面对 500 路 / 30 天（约 216 万条录像索引），存在内存分页 OOM、本地 MP4 整文件读入内存、索引缺失、远端清理速度不足以及 DDL 方言兼容隐患。

---

## 2. 目标、非目标与反目标

### 目标（Goals）
- **ZLM 侧硬化与 MP4 秒开**：
  - 彻底消除 `S3MultipartWriter` 对 EventPoller 线程的阻塞，并为分片重试增加非阻塞指数退避；
  - 解决 MP4 在 S3 预览必须等下载完的问题：`MP4RecorderS3Stream` 改用 **GOP 级分片 + 累计偏移 `mfra/tfra/mfro` 尾索引** 的单文件 fMP4（主力面向桌面 Chrome/Edge，支持两次几十 KB Range 请求秒开与任意秒拖）；`MP4MuxerMemoryFull` 默认启用 `MOV_FLAG_FASTSTART` 使短片标准 MP4 同样 `moov` 前置；
  - 补齐 `stream` / `flv` 两种模式的 `file_size`、`time_len` 与过短切片过滤；
  - 增加 `s3.path_style` 支持（同步覆盖 `makeUrl()` 与 `public_endpoint`）与鉴权日志脱敏。
- **去除 Agent 并保留本地兜底**：清理 `rust_wvp` 中未提交的 `wvp-archive-agent` 及其 `/internal/archive/*` 接口；支持通过节点级 `auto_upload_local` 开关控制是否对 `storage_type="local"` 录像启用本机异步归档（向后兼容单机部署及现有测试）。
- **安全认领 ZLM 直传录像**：`on_record_mp4` 解析 ZLM 新增字段（含浮点 `time_len`），按规范化后的 `(s3_endpoint, s3_bucket)` 严格匹配 `rust_wvp` 已登记的 `s3_targets`，匹配成功直接入库为 `storage_kind='s3', archive_status='archived'` 并跳过上传队列；未登记目标拒绝入库并记录告警与指标。
- **多存储节点与内外网分离直连**：支持多 S3 存储节点增删改查、服务级 `public_endpoint` 独立配置（沿用节点 `path_style` 规则）、预签名 307 直连播放与直连下载（`response-content-disposition`），`.flv` 历史录像支持正确 `Content-Type` 与下载（不做前端 `mpegts.js` 点播），并按 `.ui-craft` Dense Dashboard 规范补齐前端管理与展示。
- **百万级索引与高并发性能收口**：`list_records` 分页与筛选下推 SQL；本地 `serve_file` 改为流式 `ReaderStream`；补齐 `cloud_records` / `s3_upload_jobs` 复合索引；远端到期清理并发化；清理 `schema_pg.sql` 中影响 MySQL/DM8 翻译的 `ON CONFLICT` 语句。

### 非目标（Non-Goals）
- 不在单个 ZLM 进程内实现按通道动态切换多套 S3 凭据（多桶直传通过部署多个 ZLM 节点对应不同 `[s3]` 配置，或使用 `rust_wvp` 本地路由实现）。
- 不为 ZLM 直传模式做“本地保留 3 天 + S3 保留 30 天”的双副本分层缓存。
- 不在 `rust_wvp` 前端为历史 `.flv` 云端录像实现 `mpegts.js` 在线点播（仅保留下载与准确 `Content-Type`）。
- 不针对绑定单个桶的自定义 CNAME 域名单独增加第二套 `public_path_style` 选项（`public_endpoint` 约定为服务级 S3 入口并继承节点 `path_style`）。
- 不实现 S3 目标间历史录像跨桶迁移任务，也不做主备 S3 自动故障切换。
- 不在当前 Windows 宿主机交叉编译 Linux 版 ZLM 可执行文件（ZLM 改动在代码级、格式级和静态自审级验证，并给出 Linux 实机编译与联调清单）。

### 反目标（Anti-Goals）
- 绝不在 ZLM `EventPoller` 线程执行任何阻塞等待（`semaphore::wait`、同步 I/O 或 sleep）。
- 绝不信任未在 `rust_wvp` 登记的 Hook 外部 S3 地址，也绝不把 S3 AccessKey/SecretKey 下发给浏览器或回传于未脱敏日志。
- 绝不在 `wvp-server` 内存加载全量 `cloud_records` 或将整个 MP4 读入 `Vec<u8>`。
- 绝不破坏现有 SQLite/PostgreSQL 双引擎与五方言 DDL 测试，以及已有 `t07`/`t14` 回归测试。

---

## 3. 架构方案对比与选型

| 方案 | 说明 | 权衡 | 结论 |
|---|---|---|---|
| **方案 1：双仓联动（已选定）** | 同时修复自改 ZLM 的流式阻塞与元数据缺失，并在 `rust_wvp` 去 Agent、对接 ZLM S3 Hook、补齐多节点 UI 与百万级性能修复 | 需要重新编译部署 ZLM，但消除几百路直播卡死/死锁与全站误报断录风险，一次联调闭环 | **采用** |
| 方案 2：仅改 `rust_wvp` | 不动 ZLM，只做 `rust_wvp` 侧去 Agent 与 Hook 接收 | ZLM 端 `stream`/`flv` 模式仍存在死锁风险和 `file_size=0` 误报断录，几百路无法直接上线 | 放弃 |
| 方案 3：放弃 ZLM 直传、保留 `wvp-archive-agent` | ZLM 退回写本地盘，每个边缘节点部署 Rust Sidecar Agent | 运维需多管理一套边缘进程，用户已自建并维护含 S3 能力的 ZLM，明确选择不要 Agent | 放弃 |

### 最终数据流拓扑

```mermaid
flowchart LR
    Cam[摄像机 / NVR] -->|RTP/RTSP| ZLM[自改 ZLMediaKit 节点]
    ZLM -->|fMP4/FLV 非阻塞分片直传| S3[(S3 / MinIO / RustFS)]
    ZLM -->|on_record_mp4 Hook\n含 storage_type/s3_endpoint/s3_bucket/s3_object_key/record_tag| WVP[Rust WVP 控制面]
    WVP -->|校验已登记 s3_targets\n直接写入 cloud_records| DB[(SQLite / PostgreSQL)]
    UI[React 管理端] -->|1. 鉴权请求 /cloud-records/{id}/file| WVP
    WVP -->|2. 307 预签名 URL\n优先使用 public_endpoint| UI
    UI -->|3. Range 直连播放/下载| S3
    WVP -->|定时并发 DELETE 过期对象| S3
```

---

## 4. 详细设计

### 4.1 仓库一：`C:\Users\yunzai\CLionProjects\ZLMediaKit`

#### 4.1.1 `S3MultipartWriter` 非阻塞有界队列与指数退避重试
涉及文件：`src/Record/S3MultipartWriter.h`、`src/Record/S3MultipartWriter.cpp`。
- **移除阻塞信号量**：删除 `toolkit::semaphore _slots`，替换为锁保护的待发送队列 `std::deque<std::pair<int, std::string>> _pending_parts`。
- **双层内存上限**：
  - 并发在途上限：`_inflight < _max_inflight`（默认 3）。
  - 待发缓冲上限：`_pending_parts.size() < _max_pending`（默认取 `_max_inflight`，单流总缓冲上限 = `2 × max_inflight × part_size`，默认 6 × 8 MB = 48 MB）。
- **非阻塞写入与背压溢出处理**：
  - `write()` 累积 `_part_buf` 并切出满 `_part_size` 的分片；若 `_upload_id` 未就绪，保留在 `_part_buf`，同时检查 `_part_buf.size() > (_max_inflight + _max_pending) * _part_size` 时触发背压溢出，防止 `beginMultipart` 卡住导致 `_part_buf` 无限增长。
  - 若 `_inflight < _max_inflight`，立即递减队列/分配 `part_number` 并异步发起 `uploadPart`；否则压入 `_pending_parts` 立即返回。
  - 若 `_pending_parts.size() >= _max_pending`（持续背压溢出）：**绝不阻塞**，在锁内设置 `_err = "s3 upload backpressure overflow"`，清空 `_part_buf` 与 `_pending_parts`，若已有 `_upload_id` 则异步调用 `abortMultipart` 释放服务端碎片，并记录 `WarnL`；后续 `write()` 直接忽略，保证 ZLM 实时转发与其它通道零卡顿。
  - `onPartDone()` 在持锁更新 `_etags` 与 `--_inflight` 后，从 `_pending_parts` 弹出下一分片在锁外触发 `doUploadPart()`；全部完成且 `_finished == true` 时执行 `completeMultipart`。
- **非阻塞指数退避重试**：
  - `doUploadPart()` 失败且 `retry > 0` 时，通过 `EventPollerPool::Instance().getPoller()->doDelayTask(delay_ms, ...)` 延迟重投（`delay_ms = min(10000, 1000 * (1 << attempt_index))`，即 1s → 2s → 4s → 8s），并在回调执行前检查 `_aborted`/`!_err.empty()` 避免已中止切片继续重试。
- **已写字节统计**：
  - 增加 `std::atomic<uint64_t> _total_bytes { 0 }`，每次有效 `write(data, len)` 累加 `len`，提供 `uint64_t totalBytes() const` 供录制器写入 `RecordInfo.file_size`。

#### 4.1.2 流式 fMP4 秒开改造、`MP4RecorderS3Stream` / `FlvRecorderS3` 元数据补齐与 FastStart 默认化
涉及文件：`src/Record/MP4.h/.cpp`、`src/Record/MP4Muxer.h/.cpp`、`src/Record/MP4RecorderS3Stream.h/.cpp`、`src/Record/FlvRecorderS3.h/.cpp`。
- **`MP4FileMemory` 累计偏移模式（不影响原实时直播调用方）**：
  - 增加可选开关（如 `setStreamingOffsetMode(bool)`，默认 `false`），启用后维护 `uint64_t _base_offset = 0`：
    - `onTell()` 返回 `_base_offset + _offset`；
    - `onSeek(int64_t offset)` 当 `offset >= 0` 时要求 `offset >= _base_offset` 且 `offset - _base_offset <= _memory.size()`，映射到相对偏移 `offset - _base_offset`；
    - `getAndClearMemory()` 清空 `_memory` 前执行 `_base_offset += _memory.size(); _offset = 0;`。
  - 已核实 `libmov` 的 `fmp4-writer.c` 在 `flags = 0` 时仅在当前分片内回写 `moof` 大小和在最终 `mfra` 块内回写 `mfra` 大小，绝不回溯已清空的历史分片，同时把全局 `moof_offset` 准确写入每个 `tfra` 索引项。
- **专用流式录制复用器 `MP4MuxerS3Fmp4`（替代 `MP4RecorderS3Stream` 内对直播用 `MP4MuxerMemory` 的复用）**：
  - `createWriter()` 调用 `_memory_file->createWriter(0, true)`（**不传 `MOV_FLAG_SEGMENT`**），以生成标准单文件 fMP4（`ftyp(isom/mp42/avc1/dash/iso5) + moov(mvex)` + 多个 GOP 级 `moof/mdat` + 末尾 `mfra/tfra/mfro`）。
  - `inputFrame()` 不再逐帧 `saveSegment()`，而是**在收到新视频关键帧（或纯音频累积满 2 秒 / 超过 200 非关键帧）时**先 `saveSegment()` 并通过 `getAndClearMemory()` 吐出一个完整 GOP 的 `moof + mdat` 给 `S3MultipartWriter`（10 分钟切片由 ~15,000 碎块降至 ~300 个 GOP 分片）。
  - `finalize()` 依次调用 `flush()` → `MP4MuxerInterface::resetTracks()`（触发 `fmp4_writer_destroy` 刷出最后一片并写入几 KB 的 `mfra/tfra/mfro` 尾索引）→ 通过 `getAndClearMemory()` 将尾片与 `mfra` 一并交给 `S3MultipartWriter`。
- **`MP4RecorderS3Stream::asyncClose()`**：
  - 先读取 `duration_ms = muxer->getDuration()`（必须在 `resetTracks()` 清理 `_tracks` 之前读取！），再调用 `muxer->finalize()` 刷出尾分片与 `mfra` 索引；
  - 赋值 `info.time_len = duration_ms / 1000.0f` 与 `info.file_size = writer->totalBytes()`；
  - 若 `info.file_size < 1024`：调用 `writer->abort()` 并记录 `WarnL` 丢弃极短切片（与 `MP4RecorderS3` 行为对齐），不发送成功 Hook；
  - 否则在 `writer->finish(...)` 回调成功时携带填充完整的 `info` 触发 `Broadcast::kBroadcastRecordMP4`。
- **`MP4MuxerMemoryFull`（`memory` 模式）默认 FastStart**：
  - `MP4MuxerMemoryFull::createWriter()` 强制开启 `MOV_FLAG_FASTSTART`（不再依赖 `conf/config.ini` 默认关闭的 `fastStart=0`），确保内存整片模式产出的普通 MP4 同样 `moov` 前置、一次 Range 请求即可秒开。
- **`FlvRecorderS3`**：
  - 新增 `uint32_t _max_relative_ts = 0`（在 `createFile()` 重置为 `0`，在 `onRtmpPacket()` 非 config 帧中更新 `_max_relative_ts = std::max(_max_relative_ts, ts)`）；
  - `asyncClose()` 中设置 `info.time_len = _max_relative_ts / 1000.0f` 与 `info.file_size = writer->totalBytes()`；同样过滤 `< 1024` 字节的极短切片并 `abort()`。

#### 4.1.3 `S3Uploader` 兼容与日志脱敏
涉及文件：`src/Record/S3Uploader.h/.cpp`、`src/Common/config.h/.cpp`、`src/Record/Recorder.cpp`、`server/WebApi.cpp`、`conf/config.ini`。
- **Virtual-Host / Path-Style 开关**：
  - `S3Config` 新增 `bool path_style = true;`；新增配置项 `s3.path_style=1`（默认保持 Path-Style，兼容现有 MinIO 部署）。
  - `path_style == false` 时，请求 Host 改为 `bucket + "." + _host`，`canonical_uri` 改为 `"/" + uriEncodePath(key)`（根路径为 `"/"`）。
  - `makeUrl()` 对 `endpoint` 和 `public_endpoint` 统一按服务级 S3 入口 + `path_style` 规则拼装（`path_style == true` 时 `{base}/{bucket}/{key}`；`path_style == false` 时 `{scheme}://{bucket}.{host}/{key}`），与 `rust_wvp` 侧寻址规则保持完全一致。
- **鉴权日志脱敏**：
  - 移除 `S3Uploader::sendRequest` 中打印 `access_key` 与完整 `authorization` 签名的 `DebugL` 输出，仅保留 `method`、`url`、`amz_date` 与 `body.size()`。

---

### 4.2 仓库二：`c:\Users\yunzai\gitSpace\rust_wvp`

#### 4.2.1 清理未提交的 `wvp-archive-agent` 相关改动
- 删除 `crates/tools/src/bin/wvp-archive-agent.rs` 与 `deploy/tests/archive_agent.py`。
- 回退 `crates/tools/Cargo.toml` 与 `deploy/Dockerfile` 中仅为 `wvp-archive-agent` 引入的依赖与二进制打包项。
- 从 `crates/server/src/main.rs` 移除 `/internal/archive/lease` 与 `/internal/archive/complete` 路由；从 `crates/server/src/s3_archive.rs` 移除 `WVP_ARCHIVE_AGENTS`、`agents()`、`agent_for()`、`check_agent()`、`lease()`、`complete()`。
- 从 `schema.sql`、`schema_pg.sql`、`crates/storage/src/lib.rs`、`crates/storage/src/pg.rs`、`cloud_record.rs`、`s3_archive.rs` 移除 `cloud_records.agent_node` 列及引用。

#### 4.2.2 数据库 Schema、五方言兼容与百万级索引
涉及文件：`crates/storage/src/schema.sql`、`crates/storage/src/schema_pg.sql`、`crates/storage/src/lib.rs`、`crates/storage/src/pg.rs`。
- **`s3_targets` 表字段**：
  - `id TEXT PRIMARY KEY`
  - `enabled INTEGER NOT NULL DEFAULT 0`
  - `direct_play INTEGER NOT NULL DEFAULT 0`
  - `auto_upload_local INTEGER NOT NULL DEFAULT 1`（控制是否自动归档本机 `storage_type="local"` 录像，默认 `1` 保持向后兼容）
  - `endpoint TEXT NOT NULL DEFAULT ''`（内网上传/清理及匹配 ZLM Hook）
  - `public_endpoint TEXT NOT NULL DEFAULT ''`（浏览器预签名直连域名，可选；为空则回落 `endpoint`）
  - `region TEXT NOT NULL DEFAULT 'us-east-1'`
  - `bucket TEXT NOT NULL DEFAULT ''`
  - `access_key TEXT NOT NULL DEFAULT ''`
  - `secret_key TEXT NOT NULL DEFAULT ''`
  - `prefix TEXT NOT NULL DEFAULT 'wvp/'`
  - `path_style INTEGER NOT NULL DEFAULT 1`
  - `allow_plain_http INTEGER NOT NULL DEFAULT 0`
  - `delete_local_after_upload INTEGER NOT NULL DEFAULT 0`
  - `remote_retention_days INTEGER NOT NULL DEFAULT 30`
  - `updated TEXT NOT NULL DEFAULT ...`
- **`cloud_records` 扩展字段**：
  - 保留 `storage_id TEXT NOT NULL DEFAULT 'default'`；
  - 新增 `record_tag TEXT NOT NULL DEFAULT ''`。
- **修复五方言 DDL 兼容**：
  - 移除 `schema.sql` 与 `schema_pg.sql` 中的 `INSERT INTO s3_targets ... ON CONFLICT(id) DO NOTHING;` DML 语句，防止 `dialects.rs` 生成 MySQL 8 / DM8 非法语法；
  - 将 `s3_config -> s3_targets('default')` 的一次性幂等迁移放入 `init_sqlite_schema`（`crates/storage/src/lib.rs`）和 `init_postgres_schema`（`crates/storage/src/pg.rs`）的升级逻辑中执行，同时幂等执行 `ALTER TABLE` 补列（`public_endpoint`、`auto_upload_local`、`storage_id`、`record_tag`、`lease`）。
- **百万级复合索引**：
  - `CREATE INDEX IF NOT EXISTS idx_cloud_records_storage_expiry ON cloud_records(storage_id, storage_kind, start_time);`
  - `CREATE INDEX IF NOT EXISTS idx_cloud_records_local_cleanup ON cloud_records(storage_kind, archive_status, start_time);`
  - `CREATE INDEX IF NOT EXISTS idx_s3_upload_jobs_status_retry ON s3_upload_jobs(status, next_retry_at);`

#### 4.2.3 ZLM S3 `on_record_mp4` Hook 接收与安全匹配
涉及文件：`crates/server/src/hook.rs`、`crates/server/src/cloud_record.rs`、`crates/server/src/s3_archive.rs`。
- **`RecordMp4Event` 扩展（全部 `#[serde(default)]` 向后兼容标准 ZLM）**：
  - `storage_type: String`（`"s3"` 或 `"local"` / `""`）
  - `s3_endpoint: String`
  - `s3_public_endpoint: String`
  - `s3_bucket: String`
  - `s3_region: String`
  - `s3_object_key: String`
  - `record_tag: String`
  - 注意：`time_len` 在 ZLM JSON 中是浮点秒（[MP4RecorderS3.cpp](file:///C:/Users/yunzai/CLionProjects/ZLMediaKit/src/Record/MP4RecorderS3.cpp#L129) 为 `float`），当前 `hook.rs` 定义为 `i64`——如果 ZLM 发来小数如 `600.12` 会导致 Axum JSON 反序列化直接 **422 失败**！**必须改为支持 `f64` 并四舍五入转 `i64`（自定义反序列化或 `f64` 再 `.round().max(0.0) as i64`）**！
- **Endpoint 规范化与目标匹配 (`s3_archive::match_registered_target`)**：
  - 规范化规则：`Url::parse` 后取小写 `scheme`、小写 `host`、去掉默认端口（`http:80` / `https:443`）与尾斜杠。
  - 从 `s3_targets` 查找满足以下条件的目标（优先 `enabled=1`，再按 `id ASC`）：
    - `bucket == hook.s3_bucket`；且
    - `norm(target.endpoint) == norm(hook.s3_endpoint)` 或（当 `target.public_endpoint` 非空且 `hook.s3_public_endpoint` 非空时）`norm(target.public_endpoint) == norm(hook.s3_public_endpoint)`，或 `norm(target.endpoint) == norm(hook.s3_public_endpoint)`（兼容内外网别名）。
    - 若目标定义了非空 `region` 且 Hook 上报了 `s3_region`，保持不强制拒绝但记 debug，避免部分 S3 兼容网关大小写差异。
  - 严格校验 `s3_object_key`：非空、去除前导 `/` 后不为空、分段中不含 `.` / `..`、不含控制字符或反斜杠。
- **入库行为**：
  - **`storage_type == "s3"`**：
    - 必须命中已登记的 `s3_targets` 且 `enabled == 1`；若未命中或 key 非法，记 `tracing::warn!` 并返回 `false`（触发 `metrics.record_write_error()`），**绝不信任外部未知地址入库**；
    - 命中后在一个事务内写入 `cloud_records`：`storage_kind='s3'`, `storage_id=matched.id`, `object_key=clean_key`, `archive_status='archived'`, `file_path=event.file_path`, `record_tag=clean_tag`（截断至 128 字符），`ON CONFLICT(stream_id, file_name) DO NOTHING` 保证 Hook 重试幂等；**不写入 `s3_upload_jobs`**。
  - **`storage_type == "" | "local"`**：
    - 保持现有逻辑入库为 `storage_kind='local', archive_status='local', record_tag=clean_tag`；
    - `enqueue_record` 仅在路由匹配到的 `s3_targets` 同时满足 `enabled=1 AND auto_upload_local=1` 时才入队 `s3_upload_jobs`。

#### 4.2.4 多节点管理 API、预签名直连与下载卸载
涉及文件：`crates/server/src/s3_archive.rs`、`crates/server/src/cloud_record.rs`、`crates/server/src/main.rs`。
- **REST API 契约**：
  - `GET /api/v1/cloud-records/s3/config?id=<target_id>`：返回当前选中节点详情（新增 `public_endpoint`、`auto_upload_local`、`has_records` 标记历史是否已绑定录像）、完整节点摘要列表 `targets: [{ id, enabled, direct_play, auto_upload_local, endpoint, public_endpoint, bucket, remote_retention_days, record_count }]`（保留 `nodes: string[]` 兼容字段）和 `routes`。
  - `POST /api/v1/cloud-records/s3/config`：支持保存/新建指定 `id` 的存储节点。校验 `public_endpoint`（可选；非空时同 `endpoint` 协议与格式校验）。当 `has_records == true` 时，禁止修改 `endpoint`/`bucket`/`path_style`（返回 `409 Conflict`），但**允许**随时修改 `public_endpoint`、`direct_play`、`auto_upload_local`、`enabled`、`remote_retention_days`、`delete_local_after_upload`、凭据。
  - `POST /api/v1/cloud-records/s3/targets/{id}/delete`：删除未使用的非 `default` 存储节点（校验不被 `cloud_records` 与 `s3_routes` 引用，否则返回 `409 Conflict`，遵守项目 POST + `X-WVP: 1` 约定）。
  - 保留 `POST /api/v1/cloud-records/s3/routes`、`POST /api/v1/cloud-records/s3/backfill`、`GET /api/v1/cloud-records/s3/jobs`、`POST /api/v1/cloud-records/s3/sync`。
- **预签名直连播放与下载 (`S3Client::presign`)**：
  - 签发预签名 URL 时优先使用 `cfg.public_endpoint`（若非空），否则回落 `cfg.endpoint`；两者均按服务级 S3 入口解释并沿用节点的 `path_style` 规则（设计决策：不引入独立 bucket CNAME 开关，与 ZLM `makeUrl()` 保持统一）。
  - 支持可选 `download_filename: Option<&str>`：当 `direct_play == true` 且 `download == 1` 时，按 ASCII 字典序在规范 query 中追加 `response-content-disposition=attachment%3B%20filename%3D%22<clean_name>%22` 并参与 SigV4 签名，下载也通过 `307 Temporary Redirect` 直连对象存储，不经主服务代理流量。
  - `serve_file` 按文件扩展名动态设置 `Content-Type`（`.flv` 返回 `video/x-flv`，其余返回 `video/mp4`），响应附加 `Cache-Control: no-store` 与 `Referrer-Policy: no-referrer`。

#### 4.2.5 500 路规模性能与内存硬化
- **SQL 下推分页（[cloud_record.rs](file:///c:/Users/yunzai/gitSpace/rust_wvp/crates/server/src/cloud_record.rs) `list_records`)**：
  - 权限范围（`all_ch` 或 `allowed` 通道集合）与关键词 `q`（匹配 `file_name`/`c.name`/`stream_id`/`record_tag`）及时间范围统一拼入参数化 SQL `WHERE` 子句；
  - 分页模式使用 `SELECT COUNT(*)` + `ORDER BY r.start_time DESC LIMIT ? OFFSET ?`，彻底消除全表拉入内存；
  - 响应条目补充返回 `record_tag` 字段。
- **本地文件流式响应（[cloud_record.rs](file:///c:/Users/yunzai/gitSpace/rust_wvp/crates/server/src/cloud_record.rs) `serve_file`)**：
  - 无论是完整 `200 OK` 还是 `206 Partial Content`，均采用 `tokio::io::AsyncReadExt::take(len)` + `tokio_util::io::ReaderStream::with_capacity(..., 64 * 1024)` + `Body::from_stream` 流式返回，内存恒定 O(1)。
- **本地回落上传优化（[s3_archive.rs](file:///c:/Users/yunzai/gitSpace/rust_wvp/crates/server/src/s3_archive.rs)）**：
  - `https://` 目标上传使用 `UNSIGNED-PAYLOAD` 避免双读录像盘（`http://` 保留 SHA-256 校验，兼容明文内网校验及现有 `t14` 回归测试）；
  - 重试上限提高至 `12` 次，退避公式调整为 `min(1800, 15 * 2^(attempts-1))`（覆盖数小时对象存储维护窗口）；
  - 远端过期清理每次最多处理 `500` 条过期录像，使用 8 并发 `JoinSet` 执行 `DELETE` 后批量清理索引，适配 7.2 万/天规模。

#### 4.2.6 前端管理界面（遵循 `.ui-craft/brief.md` 与 `.ui-craft/tokens.md`）
涉及文件：`web/src/s3-storage.tsx`、`web/src/records.tsx`。

布局草图（Dense Dashboard 密度 9，主操作蓝色强调，标识符与时间使用等宽字体）：

```text
+----------------------------------------------------------------------------------+
| 存储节点管理                                         [+ 新建存储节点] [立即同步] |
+----------------------+-----------------------------------------------------------+
| 节点列表 (左侧/顶部) | 当前节点配置：minio-east  [已启用] [307直连] [历史已锁定]  |
| > default   (已启用) | 内网 Endpoint*        | 对外 Public Endpoint (可选直连)    |
|   minio-east(已启用) | 存储桶 Bucket*        | 区域 Region*                       |
|   oss-cold  (未启用) | Access Key*           | Secret Key (已配置，留空保留)      |
|                      | 对象键前缀            | 远端保留天数 (0=不清理)            |
|                      | [x] 启用节点  [x] 预签名直连回放/下载  [x] Path-Style      |
|                      | [x] 允许 HTTP 明文  [ ] 同时归档本机本地录像 [ ] 传后删本地|
|                      | 提示：ZLM 直传录像按内网 Endpoint + Bucket 自动匹配入库    |
|                      |                                    [删除节点] [保存配置]   |
+----------------------+-----------------------------------------------------------+
| 本机本地录像归档路由 (仅 auto_upload_local 开启时生效)        [+ 添加/更新路由]   |
| 范围(全局/分组/设备/通道) | 选择器 | 目标存储节点 | 操作(删除)                    |
+----------------------------------------------------------------------------------+
| 归档上传队列 (N) — 展示本机回落上传任务                                          |
| 录像文件 | 存储节点 | S3 对象键 | 状态 | 尝试次数 | 最近错误 | 更新时间          |
+----------------------------------------------------------------------------------+
```

- 在 [web/src/records.tsx](file:///c:/Users/yunzai/gitSpace/rust_wvp/web/src/records.tsx) 云端录像表格中：
  - `CloudRecordRow` 增加 `storage_id?: string` 与 `record_tag?: string`；
  - 存储状态列展示 `S3 · {storage_id}`（悬停展示 `object_key`），有 `record_tag` 时并列显示紧凑标签徽标；
  - 历史 `.flv` 录像在列表中保留下载按钮；点击播放 `.flv` 时给出清晰中文提示（说明为历史 FLV 录像，请点击下载到本地播放），不做 `mpegts.js` 点播改造；
  - 窄屏（390px / 1024px）下节点列表自动切换为顶部水平切换栏，表格保留横向滚动区域；明暗主题均引用语义 CSS 变量，零 `window.confirm()`（删除节点复用现有 `ConfirmDialogHost` 或二次确认）。

---

## 5. 留给实施阶段的工程细节

- ZLM `S3MultipartWriter` 延迟重试时的 `weak_ptr` 生命周期保护与单测/静态检查写法。
- `rust_wvp` 端 SQLite / PostgreSQL 动态占位符拼接 helper 的具体实现（复用 `crates/server/src/listing.rs` 或 `cloud_record.rs` 内置构造器）。
- React 组件内部状态拆分、表单错误文案细节与响应式断点类名的微调。

---

## 6. 验证标准

- **`rust_wvp`**：
  1. `cargo fmt --all -- --check` 通过；
  2. `cargo clippy --workspace --all-targets -- -D warnings` 零告警；
  3. `cargo test --workspace` 全绿，新增自动化测试覆盖：
     - ZLM `on_record_mp4` 携带 `storage_type="s3"` 浮点 `time_len` 匹配已登记节点直接入库（不入队 `s3_upload_jobs`）及幂等重放；
     - 未登记 `s3_endpoint`/`s3_bucket` 或非法 `s3_object_key` 被拒绝；
     - `storage_type="local"` 在 `auto_upload_local=0` 时不入队、`auto_upload_local=1` 时正常入队；
     - `public_endpoint` 预签名 307 直连播放与 `download=1` 携带 `response-content-disposition` 直连下载；
     - `list_records` SQL 分页 + 通道权限过滤 + `record_tag` 筛选；
     - 本地 `serve_file` 完整与 Range 206 流式读取；
     - `s3_targets` 删除保护（`default` 与在用节点返回 409，闲置节点可删）；
     - 五方言 DDL 校验（MySQL 8 / DM8 生成结果不含 `ON CONFLICT`）。
  4. `web/` 下 `npm run build` 与类型检查通过；如有浏览器验证条件，覆盖明暗主题与宽窄屏。
- **`ZLMediaKit`**：
  - `git diff --check` 干净无格式错误；
  - 若本机存在可用的 CMake/编译器环境则尝试编译与跑测，否则明确标注需在 Linux 目标机执行的构建与 MinIO 联调验收项（`upload_mode=stream` 下 S3 断网验证直播零卡顿、恢复后新切片 `file_size`/`time_len` 准确且 `rust_wvp` 无断录误报）。
