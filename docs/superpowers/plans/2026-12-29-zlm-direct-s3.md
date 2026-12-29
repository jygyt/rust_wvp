# 自改 ZLMediaKit 直传 S3 与 Rust WVP 多存储节点联动实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在去除 `wvp-archive-agent` 的前提下，修复自改 ZLMediaKit 的流式 fMP4 秒开（GOP 分片 + `mfra` 尾索引）与非阻塞 Multipart 上传，并完成 `rust_wvp` 多 S3 存储节点对接、Hook 安全认领、内外网分离预签名直连、百万级索引/流式性能硬化及前端 Dense Dashboard 管理界面。

**Architecture:** 跨双仓协作推进——先修复 `C:\Users\yunzai\CLionProjects\ZLMediaKit` 的配置链接缺陷、非阻塞有界分片队列与 GOP 级 fMP4/`mfra` 尾索引，并用本地 CLion CMake + MSVC 编跑 C++ 单元测试验证；再在 `c:\Users\yunzai\gitSpace\rust_wvp` 清理未提交的 Agent 代码，升级双引擎数据库 Schema 与索引、扩展 `on_record_mp4` Hook 与多节点 REST API、落盘 SQL 下推分页与本地流式 `serve_file`，最后补齐 React 管理界面并完成双仓验证与本地提交。

**Tech Stack:** C++11/17 (`ZLMediaKit` / `ZLToolKit` / `libmov` / CMake + MSVC)、Rust (`Axum` / `Tokio` / `SQLx` SQLite+PostgreSQL / `reqwest` / `tokio-util`)、React 19 + TypeScript + Vite + Tailwind CSS v4 + shadcn/ui。

**Spec:** [2026-12-29-zlm-direct-s3-design.md](file:///c:/Users/yunzai/gitSpace/rust_wvp/docs/superpowers/specs/2026-12-29-zlm-direct-s3-design.md)

## Global Constraints

- 双仓路径：`C:\Users\yunzai\CLionProjects\ZLMediaKit` 与 `c:\Users\yunzai\gitSpace\rust_wvp`。
- 严禁在 ZLM `EventPoller` 线程执行阻塞等待（`semaphore::wait`、同步 I/O、sleep）。
- 严禁在 `rust_wvp` 信任未登记的 Hook S3 地址或将 AccessKey/SecretKey 返回给前端/ZLM/未脱敏日志。
- `public_endpoint` 约定为服务级 S3 入口并沿用节点的 `path_style` 规则，ZLM 与 `rust_wvp` 保持一致。
- 历史 `.flv` 云端录像仅返回 `Content-Type: video/x-flv` 并保留下载，不实现前端 `mpegts.js` 在线点播。
- `rust_wvp` 保持 SQLite + PostgreSQL 双引擎兼容及五方言（SQLite/PG/MySQL8/KingbaseES/DM8）DDL 合法性，不破坏 `t07`、`t14` 等既有回归测试。
- 前端严格遵循 `.ui-craft/brief.md` 与 `.ui-craft/tokens.md` Dense Dashboard 规范（语义 CSS 变量、零 `window.confirm()`、等宽标识符、明暗主题与宽窄屏适配）。
- 遵循 `AGENTS.md`：完成后运行相关验证并分别提交到本地 Git，保留无关变更，不推送远端。

## Review Focus

以下 5 类高危边界条件已在对应任务中锁定自动化测试：
1. **ZLM 上游合并丢失 `namespace S3` 定义与 `[s3]` 配置段**（当前 `config.h` 有声明、`config.cpp` 无定义会导致链接报错）：在 Task 1 恢复定义并新增 `kPathStyle`，以成功编译链接 `test_s3_direct_upload` 锁定。
2. **ZLM 发送浮点 `time_len`（如 `599.84`）导致 Axum `on_record_mp4` 反序列化 422 丢弃回调**：在 Task 4 扩展 `RecordMp4Event` 支持 `f64` 转 `i64`，并用含浮点 `time_len` 的 JSON 集成测试锁定。
3. **Hook 伪造未登记 S3 Endpoint 或路径穿越 `s3_object_key`（如 `../secret.mp4`）**：在 Task 4 用自动化测试验证未登记目标与非法 `object_key` 均拒绝入库并增加错误指标。
4. **`MP4MuxerS3Fmp4` 累计偏移在分片清空后 `mfro`/`tfra` 偏移错位或关闭前 `getDuration()` 为 0**：在 Task 2 的 C++ 单测中解析产出的字节流，校验 `ftyp`、`moov`、`moof`、末尾 16 字节 `mfro` 指向的 `mfra`/`tfra` 及实际 `moof_offset` 精准匹配。
5. **SQL 下推分页在受限角色（仅授权部分通道）叠加关键词 `q` 搜索时越权或 `total` 与 `items` 不一致**：在 Task 5 用受限角色集成测试校验 `total`、`items` 与 `record_tag` 过滤均严格按权限收敛。

---

### Task 1: ZLM `S3Uploader` 配置修复、`path_style` 兼容与日志脱敏

**Files:**
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Common\config.h:543-568`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Common\config.cpp:360-380`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\conf\config.ini` (末尾追加 `[s3]` 段)
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\S3Uploader.h:26-48`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\S3Uploader.cpp:200-290`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\Recorder.cpp:104-136`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\server\WebApi.cpp:2025-2045`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\tests\CMakeLists.txt`
- Create: `C:\Users\yunzai\CLionProjects\ZLMediaKit\tests\test_s3_direct_upload.cpp`

**Interfaces:**
- Produces:
  - `S3::kPathStyle` (`"s3.path_style"`, 默认 `1`) 及恢复的 `S3::kEndpoint`..`S3::kUploadAudioWav` 定义。
  - `S3Config::path_style` (`bool`, 默认 `true`)。
  - `S3Uploader::makeUrl(const std::string &key) const`：对 `endpoint` 与 `public_endpoint` 均按 `path_style` 生成 URL（`true` → `{base}/{bucket}/{key}`；`false` → `{scheme}://{bucket}.{host}/{key}`）。
  - `S3Uploader::buildTarget(const std::string &key, std::string &host, std::string &canonical_uri) const`（供签名与单测复用）。

- [ ] **Step 1: 创建 C++ 测试文件 `tests/test_s3_direct_upload.cpp` 并注册到 `tests/CMakeLists.txt`**

编写测试用例：
- `test_s3_uploader_path_and_vhost_urls()`：断言 `path_style=true` 时 `endpoint="http://10.0.0.5:9000"`、`public_endpoint="https://minio.example.com"`、`bucket="rec"`、`key="a/b.mp4"` 产出 `https://minio.example.com/rec/a/b.mp4`；`path_style=false` 时 `endpoint="https://oss-cn-hangzhou.aliyuncs.com"`、`public_endpoint=""` 产出 `https://rec.oss-cn-hangzhou.aliyuncs.com/a/b.mp4`；`public_endpoint="https://s3-pub.example.com"` 且 `path_style=false` 产出 `https://rec.s3-pub.example.com/a/b.mp4`。
- `test_s3_config_defaults_linked()`：断言 `mINI::Instance()[S3::kUploadMode] == "stream"` 且 `mINI::Instance()[S3::kPathStyle].as<bool>() == true`（同时锁定 `namespace S3` 全部符号可正常链接）。

- [ ] **Step 2: 编译运行验证失败（预期因缺失 `S3::kPathStyle` 及 `namespace S3` 定义而失败）**

Run: `"C:\Program Files\JetBrains\CLion 2024.1.4\bin\cmake\win\x64\bin\cmake.exe" --build C:\Users\yunzai\CLionProjects\ZLMediaKit\cmake-build-debug --target test_s3_direct_upload`
Expected: FAIL（缺少 `kPathStyle` / `S3Config::path_style` 或 `S3::*` 未解析外部符号）。

- [ ] **Step 3: 恢复 `namespace S3` 定义并实现 `path_style` 与日志脱敏**

1. 在 `src/Common/config.h` 的 `namespace S3` 内新增 `extern const std::string kPathStyle;`；在 `src/Common/config.cpp` 的 `namespace Record` 后恢复完整 `namespace S3` 常量与 `onceToken` 默认值（含 `kPathStyle = "s3.path_style"` 默认 `1`）；在 `conf/config.ini` 末尾补充 `[s3]` 配置段（含 `path_style=1` 注释说明）。
2. 在 `S3Uploader.h/.cpp` 增加 `bool path_style = true;`；重构 `makeUrl()` 与 `sendRequest()` 统一处理 path-style 与 virtual-host（含端口保留、尾斜杠剥离与 URI 编码），并删除 `DebugL` 中对 `access_key` 和 `authorization` 的打印（仅保留 `method`、`url`、`amz_date`、`body_size`）。
3. 在 `Recorder.cpp` 和 `server/WebApi.cpp` 读取 `S3::kPathStyle` 赋值给 `s3.path_style`。

- [ ] **Step 4: 编译并执行 `test_s3_direct_upload` 验证通过**

Run: `"C:\Program Files\JetBrains\CLion 2024.1.4\bin\cmake\win\x64\bin\cmake.exe" --build C:\Users\yunzai\CLionProjects\ZLMediaKit\cmake-build-debug --target test_s3_direct_upload` 后运行产出的 `test_s3_direct_upload.exe`。
Expected: 编译链接 0 错误，测试退出码 0。

---

### Task 2: ZLM 非阻塞 `S3MultipartWriter` + GOP 流式 fMP4 秒开（`mfra`）+ 元数据补齐

**Files:**
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\S3MultipartWriter.h`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\S3MultipartWriter.cpp`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\MP4.h:105-145`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\MP4.cpp:140-195`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\MP4Muxer.h:155-260`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\MP4Muxer.cpp:220-325`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\MP4RecorderS3Stream.h`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\MP4RecorderS3Stream.cpp`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\FlvRecorderS3.h`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\src\Record\FlvRecorderS3.cpp`
- Modify: `C:\Users\yunzai\CLionProjects\ZLMediaKit\tests\test_s3_direct_upload.cpp`

**Interfaces:**
- Consumes: Task 1 的 `S3Config`、`S3Uploader`。
- Produces:
  - `S3MultipartWriter::totalBytes() const -> uint64_t`；完全非阻塞的 `write()` / `finish()` / `abort()`；`onPartDone()` 驱动有界 `_pending_parts` 队列与 `doDelayTask` 指数退避重试（`1s -> 2s -> 4s -> 8s`，上限 `10s`）。
  - `MP4FileMemory::setStreamingOffsetMode(bool enabled)`（维护 `_base_offset`，`onTell()` 返回累计偏移，`getAndClearMemory()` 推进 `_base_offset`）。
  - `MP4MuxerS3Fmp4`（继承 `MP4MuxerInterface`，`createWriter(0, true)`，GOP 关键帧切分 `moof+mdat`，`finalize()` 刷出尾分片与 `mfra/tfra/mfro`）。
  - `MP4MuxerMemoryFull::createWriter()` 强制传 `MOV_FLAG_FASTSTART`。
  - `MP4RecorderS3Stream` 与 `FlvRecorderS3` 均正确填充 `RecordInfo.file_size` 与 `RecordInfo.time_len`，并在 `< 1024` 字节时 `abort()` 跳过 Hook。

- [ ] **Step 1: 在 `tests/test_s3_direct_upload.cpp` 补充 3 个核心失败测试**

1. `test_mp4_muxer_s3_fmp4_gop_and_mfra_offsets()`：构造 2 个 H.264 关键帧 GOP（间隔 1000ms）喂入 `MP4MuxerS3Fmp4`，拼接每次回调产出的分片与 `finalize()` 尾块，断言：
   - 开头为 `ftyp` + `moov`（含 `mvex`），且 `getDuration() >= 1000`；
   - 存在 `moof` 盒数量等于 GOP 数（远小于总帧数，证实非逐帧切分）；
   - 末尾 16 字节为 `mfro`，根据 `mfro` 长度定位的盒类型为 `mfra`，其内 `tfra` 记录的每个 `moof_offset` 精准指向拼接字节流中 `"moof"` 4 字节魔数位置。
2. `test_mp4_muxer_memory_full_forces_faststart()`：喂入 H.264 帧后调用 `closeAndGetMemory()`（保持 `Record::kFastStart=false`），断言产出的字节流中 `moov` 盒出现位置早于 `mdat` 盒。
3. `test_s3_multipart_writer_nonblocking_backpressure_and_bytes()`：构造指向不可达端口的 `S3MultipartWriter`（`part_size=1024, max_inflight=1`），在当前线程连续写入 `10 * 1024` 字节，断言 `write()` 总耗时 `< 200ms`（绝不阻塞）且 `finish()` 返回非空错误，`totalBytes() > 0`。

- [ ] **Step 2: 编译测试验证失败**

Run: `"C:\Program Files\JetBrains\CLion 2024.1.4\bin\cmake\win\x64\bin\cmake.exe" --build C:\Users\yunzai\CLionProjects\ZLMediaKit\cmake-build-debug --target test_s3_direct_upload`
Expected: FAIL（`MP4MuxerS3Fmp4`、`totalBytes`、`setStreamingOffsetMode` 尚未定义）。

- [ ] **Step 3: 改造 `S3MultipartWriter` 为非阻塞有界队列 + `doDelayTask` 指数退避 + `totalBytes()`**

- 删除 `toolkit::semaphore _slots`，增加 `std::deque<std::pair<int, std::string>> _pending_parts`、`_max_pending`（默认 `_max_inflight`）和 `std::atomic<uint64_t> _total_bytes{0}`。
- `write()` 中当 `_upload_id.empty()` 且 `_part_buf.size() > (_max_inflight + _max_pending) * _part_size`，或 `_pending_parts.size() >= _max_pending` 时，置 `_err = "s3 upload backpressure overflow"`、清空缓冲、异步触发 `abortMultipart` 并立即返回。
- `doUploadPart()` 失败重试改用 `EventPollerPool::Instance().getPoller()->doDelayTask(delay_ms, ...)`，在触发前检查 `!_aborted && _err.empty()`。

- [ ] **Step 4: 实现 `MP4FileMemory` 累计偏移、`MP4MuxerS3Fmp4`、`MP4MuxerMemoryFull` FastStart 及两类流式录制器元数据补齐**

- `MP4.h/.cpp` 实现 `_streaming_offset_mode` 与 `_base_offset`，确保 `onSeek`/`onTell`/`getAndClearMemory` 精确一致且默认行为不变。
- `MP4Muxer.h/.cpp` 新增 `MP4MuxerS3Fmp4`（仅在视频关键帧切换或纯音频超过 2000ms 时 `saveSegment()`，不传 `MOV_FLAG_SEGMENT`，`finalize()` 刷出最后 GOP + `mfra`），并在 `MP4MuxerMemoryFull::createWriter()` 固定使用 `MOV_FLAG_FASTSTART`。
- `MP4RecorderS3Stream` 切换使用 `MP4MuxerS3Fmp4`，在 `asyncClose()` 中先读 `duration_ms = muxer->getDuration()`，再 `muxer->finalize()`，填入 `info.time_len` 与 `info.file_size = writer->totalBytes()`，`< 1024` 字节则 `writer->abort()` 丢弃。
- `FlvRecorderS3` 记录 `_max_relative_ts`，在 `asyncClose()` 中填入 `info.time_len` 与 `info.file_size = writer->totalBytes()`，`< 1024` 字节则 `writer->abort()` 丢弃。

- [ ] **Step 5: 编译运行 `test_s3_direct_upload` 与 ZLM 既有 MP4 回归测试，并在 ZLM 仓库本地提交**

Run: 编译并运行 `test_s3_direct_upload`、`test_mp4_record_split`、`test_mp4_multi_audio_track`，再执行 `git -C C:\Users\yunzai\CLionProjects\ZLMediaKit diff --check`。
Expected: 全部 PASS，无空白/格式错误。随后仅暂存本次修改文件并本地提交 `feat(s3): nonblocking multipart, GOP fmp4 mfra faststart, and stream metadata`（保留无关 submodule 状态）。

---

### Task 3: `rust_wvp` 清理 Agent 代码、升级双引擎 Schema/索引并修复五方言 DDL

**Files:**
- Delete: `crates/tools/src/bin/wvp-archive-agent.rs`
- Delete: `deploy/tests/archive_agent.py`
- Modify: `crates/tools/Cargo.toml` (回退 Agent 专用依赖)
- Modify: `deploy/Dockerfile` (移除 `wvp-archive-agent` 构建与拷贝)
- Modify: `crates/storage/src/schema.sql:199-217, 409-445`
- Modify: `crates/storage/src/schema_pg.sql:185-205, 403-440`
- Modify: `crates/storage/src/lib.rs:95-155`
- Modify: `crates/storage/src/pg.rs:35-70`
- Modify: `crates/storage/src/dialects.rs:230-293`

**Interfaces:**
- Produces:
  - `s3_targets` 新增 `public_endpoint TEXT NOT NULL DEFAULT ''` 与 `auto_upload_local INTEGER NOT NULL DEFAULT 1`。
  - `cloud_records` 保留 `storage_id TEXT NOT NULL DEFAULT 'default'`，新增 `record_tag TEXT NOT NULL DEFAULT ''`，移除 `agent_node`。
  - 新增 3 个复合索引：`idx_cloud_records_storage_expiry`、`idx_cloud_records_local_cleanup`、`idx_s3_upload_jobs_status_retry`。
  - `s3_config -> s3_targets('default')` 幂等迁移改在 `init_sqlite_schema` / `init_postgres_schema` 执行，DDL 文件中不再包含 `ON CONFLICT`。

- [ ] **Step 1: 在 `crates/storage/src/dialects.rs` 补充五方言 DDL 断言测试**

在 `all_five_dialects_have_table_parity_and_placeholders` 中新增断言：
- `MySql` 与 `Dm8` 生成的 DDL 不包含 `"ON CONFLICT"`；
- 所有五方言 DDL 均包含 `s3_targets`、`s3_routes`、`public_endpoint`、`auto_upload_local`、`record_tag` 以及 3 个新索引名，且不包含 `agent_node`。

- [ ] **Step 2: 运行 `cargo test -p wvp-storage` 验证新断言失败**

Run: `cargo test -p wvp-storage dialects::tests`
Expected: FAIL（当前 `schema_pg.sql` 含 `ON CONFLICT`、缺新列与新索引、仍含 `agent_node`）。

- [ ] **Step 3: 清理 Agent 文件并更新 `schema.sql`、`schema_pg.sql`、`lib.rs`、`pg.rs`**

- 删除 `crates/tools/src/bin/wvp-archive-agent.rs` 和 `deploy/tests/archive_agent.py`，同步清理 `crates/tools/Cargo.toml` 和 `deploy/Dockerfile`。
- 更新 `schema.sql` 与 `schema_pg.sql`：加入 `public_endpoint`、`auto_upload_local`、`record_tag` 和 3 个复合索引；移除 `agent_node` 与内联 `INSERT ... ON CONFLICT`。
- 更新 `init_sqlite_schema`（`lib.rs`）和 `init_postgres_schema`（`pg.rs`）：幂等补列、建索引并执行一次性 `s3_config -> s3_targets('default')` 迁移。

- [ ] **Step 4: 运行 `cargo test -p wvp-storage` 验证通过**

Run: `cargo test -p wvp-storage`
Expected: PASS。

---

### Task 4: `rust_wvp` 后端对接 ZLM S3 Hook、多节点管理与预签名直连播放/下载

**Files:**
- Modify: `crates/server/src/hook.rs:60-85, 265-295`
- Modify: `crates/server/src/cloud_record.rs:300-445, 1130-1195`
- Modify: `crates/server/src/s3_archive.rs`
- Modify: `crates/server/src/main.rs:1900-1925, 2265-2280`
- Modify: `crates/server/src/tests/recording.rs`

**Interfaces:**
- Consumes: Task 3 的 `s3_targets` / `cloud_records` 新列与索引。
- Produces:
  - `hook::RecordMp4Event` 支持 `f64` 反序列化 `time_len` 及 `storage_type`、`s3_endpoint`、`s3_public_endpoint`、`s3_bucket`、`s3_region`、`s3_object_key`、`record_tag`。
  - `s3_archive::match_registered_target(db: &DbPool, endpoint: &str, public_endpoint: &str, bucket: &str) -> Result<Option<String>, Code>`。
  - `s3_archive::delete_target` 挂载在 `POST /api/v1/cloud-records/s3/targets/{id}/delete`。
  - `GET /api/v1/cloud-records/s3/config?id=...` 新增返回 `public_endpoint`、`auto_upload_local`、`has_records`、`targets` 列表；`POST /api/v1/cloud-records/s3/config` 支持保存 `public_endpoint` 与 `auto_upload_local`（历史已锁定节点仍允许更新 `public_endpoint`/`direct_play`/`auto_upload_local` 等非寻址键字段）。
  - `s3_archive::playback(..., download_name: Option<&str>)` 在 `direct_play=true` 时优先使用 `public_endpoint` 签发 307 直连播放与直连下载（含 `response-content-disposition`），`serve_file` 按扩展名返回 `video/x-flv` 或 `video/mp4`。

- [ ] **Step 1: 在 `crates/server/src/tests/recording.rs` 编写覆盖新契约与安全边界的失败测试**

新增测试：
1. `zlm_s3_hook_ingests_registered_target_directly_and_rejects_unknown_or_traversal()`：
   - 配置已启用节点 `minio-east`（`endpoint="http://172.30.6.252:39000/"`、`public_endpoint="https://vod.example.invalid"`、`bucket="video"`、`direct_play=true`、`auto_upload_local=false`）；
   - 发送 `POST /hooks/zlm/on_record_mp4` 携带 `storage_type="s3"`、`time_len: 599.84`、`s3_endpoint="http://172.30.6.252:39000"`、`s3_bucket="video"`、`s3_object_key="record/cam/a.mp4"`、`record_tag="course-01"`，断言 `cloud_records` 入库为 `storage_kind='s3'`、`storage_id='minio-east'`、`archive_status='archived'`、`duration=600`、`record_tag='course-01'`，且 `s3_upload_jobs` 为 0 行；重复投递同一 Hook 保持幂等；
   - 发送未登记 `s3_endpoint="http://evil.invalid:9000"` 与路径穿越 `s3_object_key="../secret.mp4"`，断言均未写入 `cloud_records`；
   - 发送 `storage_type="local"` 在 `auto_upload_local=false` 下仅入库本地且不写入 `s3_upload_jobs`。
2. `s3_public_endpoint_presign_direct_play_download_and_target_delete_guards()`：
   - 断言 `GET /api/v1/cloud-records/{id}/file` 返回 `307` 且 `Location` 指向 `https://vod.example.invalid/video/...`（带 `X-Amz-Signature`）；
   - 断言 `?download=1` 返回 `307` 且 `Location` 含编码后的 `response-content-disposition` 与有效签名；
   - 断言已有录像节点允许修改 `public_endpoint` / `direct_play`（返回 `200`），但修改 `bucket` 返回 `409`；删除 `default` 或在用节点返回 `409`，删除闲置节点返回 `200`。

- [ ] **Step 2: 运行新测试确认失败**

Run: `cargo test -p wvp-server zlm_s3_hook_ingests`
Expected: FAIL（尚未实现对应路由、字段与匹配逻辑）。

- [ ] **Step 3: 实现 Hook 扩展、`s3_archive` 去 Agent + 目标匹配 + `public_endpoint` 直连 + 删除接口**

- 移除 `crates/server/src/main.rs` 中 `/internal/archive/lease` 与 `/internal/archive/complete`，注册 `/api/v1/cloud-records/s3/targets/{id}/delete`。
- 更新 `hook.rs` 的 `RecordMp4Event` 与 `Mp4File`（支持 `f64` `time_len` 与 S3 元数据字段）。
- 更新 `s3_archive.rs`：移除 Agent 逻辑与 `agent_node` 引用；实现 `normalize_endpoint`、`validate_object_key`、`match_registered_target`、`delete_target`、`S3Client::presign`（`public_endpoint` 优先 + ASCII 排序 `response-content-disposition`）；`enqueue_record` 检查 `enabled=1 AND auto_upload_local=1`。
- 更新 `cloud_record.rs`：`ingest_mp4` 分支处理 `storage_type == "s3"` 直录与 `"local"` 兜底；`serve_file` 根据扩展名设置 `video/x-flv` / `video/mp4`，并将 `direct_play` 扩展至 `download=1`。

- [ ] **Step 4: 运行服务端 S3 与录像相关测试验证通过**

Run: `cargo test -p wvp-server -- tests::recording t07_cloud_record t14_s3_sigv4`
Expected: 全部 PASS。

---

### Task 5: `rust_wvp` 500 路规模性能与内存硬化（SQL 分页、流式本地读取、并发远端清理）

**Files:**
- Modify: `crates/server/src/cloud_record.rs:500-540, 730-825, 1045-1235`
- Modify: `crates/server/src/s3_archive.rs:328-385, 540-680`
- Modify: `crates/server/src/tests/recording.rs`

**Interfaces:**
- Consumes: Task 3 的复合索引、Task 4 的 `record_tag` 与 `storage_id`。
- Produces:
  - `cloud_record::list_records`：完全 SQL 下推的 `COUNT(*)` + `LIMIT`/`OFFSET` 分页（兼容 SQLite 与 PostgreSQL 参数绑定与通道范围下推，返回项含 `record_tag` 与 `storage_id`）。
  - `cloud_record::serve_file`：本地文件 `200 OK` 与 `206 Partial Content` 均通过 `ReaderStream` + `AsyncReadExt::take` 流式输出。
  - `s3_archive::put_object`：`https://` 走 `UNSIGNED-PAYLOAD` 单读流式上传，`http://` 保留 SHA-256（兼容内网明文校验与 `t14`）。
  - `s3_archive::sync_target`：重试上限 `12` 次（封顶退避 `1800s`），远端过期清理每次最多 `500` 条、8 并发 `JoinSet` 执行 `DELETE`。

- [ ] **Step 1: 在 `crates/server/src/tests/recording.rs` 编写 SQL 分页权限测试与本地流式 Range 测试**

新增测试：
1. `cloud_records_sql_pagination_enforces_scope_and_record_tag_filter()`：创建 2 个通道与 1 个仅授权通道 A 的操作员角色，各插入多条带不同 `record_tag` 的录像，验证 `page=1&page_size=2&q=course-01` 时受限角色仅看到授权通道记录、`total` 精确匹配、跨页无重复且未泄露未授权通道。
2. `serve_local_file_streams_full_range_and_flv_content_type()`：验证本地 `.mp4` 完整 GET `200`、局部 `Range: bytes=4-11` 返回 `206` 与精确字节及 `Content-Range`、非法 Range 返回 `416`，以及 `.flv` 返回 `Content-Type: video/x-flv`。

- [ ] **Step 2: 运行测试验证当前行为与目标差距**

Run: `cargo test -p wvp-server cloud_records_sql_pagination`
Expected: FAIL（`list_records` 尚未按 `record_tag` 筛选并返回 `record_tag`）。

- [ ] **Step 3: 实现 SQL 下推分页、本地流式 `serve_file` 与并发远端清理**

- 在 `cloud_record.rs` 中将 `list_records` 的通道权限范围（`all_ch` 或参数化 `IN (?, ...)`；当 `!all_ch && allowed.is_empty()` 时直接返回空页）、时间窗口与关键词 `q`（`LOWER(r.file_name) LIKE ? OR LOWER(COALESCE(c.name,'')) LIKE ? OR LOWER(r.stream_id) LIKE ? OR LOWER(r.record_tag) LIKE ?`）下推至 SQL，同一查询条件执行 `COUNT(*)` 与 `LIMIT ? OFFSET ?`。
- 将 `serve_file` 本地读取改为 `file.take(len)` + `ReaderStream::with_capacity(..., 64 * 1024)` + `Body::from_stream`。
- 更新 `s3_archive.rs`：`https` 单读上传、重试上限 `12` 次 + `1800s` 退避封顶、远端过期 8 并发清理（单轮上限 `500`）。

- [ ] **Step 4: 运行全量 Rust 测试与 Clippy / fmt 检查**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: 全部 PASS，零告警。

---

### Task 6: 前端多存储节点与直连回放 UI 升级 + 双仓收口验证与本地提交

**Files:**
- Modify: `web/src/s3-storage.tsx`
- Modify: `web/src/records.tsx:40-55, 700-725, 1650-1690`

**Interfaces:**
- Consumes: Task 4 的 `GET/POST /api/v1/cloud-records/s3/config`、`POST /api/v1/cloud-records/s3/targets/{id}/delete`、`POST /api/v1/cloud-records/s3/routes`、`GET /api/v1/cloud-records/s3/jobs` 及 `cloud-records` 响应中的 `storage_id`、`record_tag`。
- Produces: 符合 `.ui-craft/brief.md` 与 `.ui-craft/tokens.md` Dense Dashboard 规范的多存储节点管理、本地路由配置、上传队列（含存储节点列）以及云端录像存储节点/标签展示与历史 `.flv` 下载提示。

- [ ] **Step 1: 按设计草图升级 `web/src/s3-storage.tsx`**

- 左侧/顶部节点列表展示所有 `targets`（节点 ID 等宽字体、启用/停用状态、直连徽标、Bucket 摘要），支持切换节点与「+ 新建存储节点」。
- 节点配置表单新增 `对外 Public Endpoint (可选直连)` 输入框、`预签名直连回放/下载 (307)` 与 `同时归档本机本地录像` 开关；当 `has_records === true` 时锁定 `Endpoint`、`Bucket`、`Path-Style` 并给出中文原因说明；删除非默认闲置节点使用 `confirmAction`（零 `window.confirm()`）。
- 新增紧凑的「本机本地录像归档路由」表格（支持新增/更新/删除 `global/group/device/channel` 规则，中文提示 ZLM 直传录像按内网 Endpoint + Bucket 自动绑定）。
- 归档上传队列新增「存储节点 (`storage_id`)」列。

- [ ] **Step 2: 升级 `web/src/records.tsx` 的云端录像展示与 `.flv` 下载引导**

- `CloudRecordRow` 补充 `storage_id?: string` 与 `record_tag?: string`。
- 存储列展示 `S3 · {storage_id}`（`title` 悬停展示 `object_key`），有 `record_tag` 时并排显示紧凑标签；点击播放 `.flv` 文件时不强行交给 `<video>` 报错，而是通过 `setNotice` / `pbHint` 清晰提示“该文件为历史 FLV 录像，请点击右侧下载按钮保存到本地播放”。

- [ ] **Step 3: 运行前端构建、类型检查与 Rust 全量校验，并在 `rust_wvp` 本地提交**

Run:
- `cd web; npm run build`（以及 `npx tsc --noEmit`）
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
Expected: 前后端构建与全部测试通过。随后确认 `git status` 仅包含本次任务改动并提交到本地 Git（不推送远端），回复中给出两个仓库的提交短哈希与验证结果。
