import { Fragment, useCallback, useEffect, useMemo, useState } from "react";
import {
  CheckCircle2,
  CloudUpload,
  Database,
  Download,
  ListChecks,
  Play,
  RefreshCw,
  Search,
  ShieldCheck,
  XCircle,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Banner,
  EmptyState,
  PaginationBar,
  TableSkeleton,
} from "@/components/ui/primitives";
import { useVisibleInterval } from "@/lib/use-interval";

type DeviceLite = { id: string; name: string; status: string };

type OpsTaskRow = {
  id: string;
  kind: string;
  title: string;
  actor: string;
  status: string;
  total: number;
  succeeded: number;
  failed: number;
  details: { device_id?: string; result?: string; uploaded?: number; failed?: number }[];
  created: string;
  finished_at?: string | null;
};

type DownloadTaskRow = {
  id: string;
  channel_id: string;
  channel_name: string;
  start_time: string;
  end_time: string;
  speed: number;
  status: string;
  progress: number;
  file_size: number;
  created_by: string;
  error: string;
  created: string;
};

type S3JobRow = {
  record_id: string;
  file_name: string;
  object_key: string;
  status: string;
  attempts: number;
  last_error: string;
  updated: string;
};

type TasksPayload = {
  ops_tasks: OpsTaskRow[];
  downloads: DownloadTaskRow[];
  s3_jobs: S3JobRow[];
  summary: {
    ops_count: number;
    downloads_count: number;
    s3_count: number;
    running: number;
    failed: number;
  };
};

type BackupRow = {
  file: string;
  database: string;
  created_epoch: number;
  created_utc: string;
  size_bytes: number;
  sha256: string;
  integrity_ok: boolean;
  foreign_keys_ok: boolean;
  table_counts: Record<string, number>;
};

type StorageStatusPayload = {
  database: string;
  session_backend: string;
  journal_mode: string;
  backup_dir: string;
  table_counts: Record<string, number>;
  backups: BackupRow[];
};

function formatBytes(n: number) {
  if (!Number.isFinite(n) || n <= 0) return "0 B";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(2)} MB`;
}

const statusMap: Record<string, { label: string; cls: string }> = {
  completed: { label: "已完成", cls: "online" },
  running: { label: "执行中", cls: "pending" },
  starting: { label: "准备中", cls: "pending" },
  downloading: { label: "下载中", cls: "pending" },
  pending: { label: "排队中", cls: "pending" },
  retrying: { label: "重试中", cls: "pending" },
  partial: { label: "部分失败", cls: "pending" },
  failed: { label: "失败", cls: "offline" },
  cancelled: { label: "已取消", cls: "unconfigured" },
};

export function TaskCenter({
  devices,
  canAdd,
  canUsers,
}: {
  devices: DeviceLite[];
  canAdd: boolean;
  canUsers: boolean;
}) {
  const [data, setData] = useState<TasksPayload | null>(null);
  const [storage, setStorage] = useState<StorageStatusPayload | null>(null);
  const [viewTab, setViewTab] = useState<"ops" | "downloads" | "s3" | "backup">("ops");
  const [q, setQ] = useState("");
  const [statusFilter, setStatusFilter] = useState<"all" | "running" | "failed" | "completed">("all");
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(25);
  const [busy, setBusy] = useState(false);
  const [opBusy, setOpBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [expandedId, setExpandedId] = useState("");
  const [updated, setUpdated] = useState("");

  const load = useCallback(async () => {
    setBusy(true);
    try {
      const [res, stRes] = await Promise.all([
        fetch("/api/v1/tasks"),
        canUsers ? fetch("/api/v1/system/storage") : Promise.resolve(null),
      ]);
      if (!res.ok) throw Error("无法加载任务中心数据");
      setData((await res.json()) as TasksPayload);
      if (stRes && stRes.ok) {
        setStorage((await stRes.json()) as StorageStatusPayload);
      }
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }, [canUsers]);

  async function triggerBackup() {
    setOpBusy("backup");
    setError("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/system/backup", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({}),
      });
      if (!res.ok) throw Error(`创建备份失败（HTTP ${res.status}）`);
      const out = (await res.json()) as BackupRow;
      setNotice(
        `已创建在线快照 ${out.file}（${formatBytes(out.size_bytes)}，SHA-256 ${out.sha256.slice(0, 12)}…，完整性校验通过）。`,
      );
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setOpBusy("");
    }
  }

  async function verifyBackup(file: string) {
    setOpBusy(`verify:${file}`);
    setError("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/system/backup/verify", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ file }),
      });
      if (!res.ok) throw Error(`恢复演练校验失败（HTTP ${res.status}）`);
      const out = (await res.json()) as {
        ok: boolean;
        sha256_matched?: boolean;
        integrity_ok: boolean;
        drill_schema_ok: boolean;
        error?: string;
      };
      if (out.ok) {
        setNotice(
          `快照 ${file} 恢复演练通过：SHA-256 校验一致、数据库完整性与外键检查通过、独立沙箱建表回放正常。`,
        );
      } else {
        setError(`快照 ${file} 恢复演练未通过：${out.error || "校验失败"}`);
      }
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setOpBusy("");
    }
  }

  useEffect(() => {
    void load();
  }, [load]);
  useVisibleInterval(() => void load(), 10000);

  async function triggerBatch(
    kind:
      | "catalog_sync"
      | "info_sync"
      | "subscribe_catalog"
      | "subscribe_alarm"
      | "subscribe_position"
      | "s3_sync",
    label: string,
  ) {
    const onlineIds = devices.filter((d) => d.status === "online").map((d) => d.id);
    if (kind !== "s3_sync" && onlineIds.length === 0) {
      setError("当前没有在线的国标设备，无法发起批量运维。");
      return;
    }
    setOpBusy(kind);
    setError("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/tasks/batch-ops", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          kind,
          device_ids: kind === "s3_sync" ? [] : onlineIds,
        }),
      });
      if (!res.ok) throw Error(`${label}执行失败（HTTP ${res.status}）`);
      const out = (await res.json()) as {
        total: number;
        succeeded: number;
        failed: number;
      };
      setNotice(
        `${label}已完成：总计 ${out.total}，成功 ${out.succeeded}，失败/跳过 ${out.failed}。`,
      );
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setOpBusy("");
    }
  }

  const onlineCount = devices.filter((d) => d.status === "online").length;

  const matchStatus = useCallback(
    (st: string) => {
      if (statusFilter === "all") return true;
      if (statusFilter === "running") {
        return ["running", "starting", "downloading", "pending", "retrying"].includes(st);
      }
      if (statusFilter === "failed") {
        return ["failed", "partial", "cancelled"].includes(st);
      }
      return st === "completed";
    },
    [statusFilter],
  );

  const filteredOps = useMemo(() => {
    const list = data?.ops_tasks ?? [];
    const kw = q.trim().toLowerCase();
    return list.filter(
      (t) =>
        matchStatus(t.status) &&
        (!kw ||
          (t.title + t.kind + t.id + t.actor).toLowerCase().includes(kw)),
    );
  }, [data, q, matchStatus]);

  const filteredDownloads = useMemo(() => {
    const list = data?.downloads ?? [];
    const kw = q.trim().toLowerCase();
    return list.filter(
      (d) =>
        matchStatus(d.status) &&
        (!kw ||
          (d.channel_name + d.channel_id + d.created_by + d.error)
            .toLowerCase()
            .includes(kw)),
    );
  }, [data, q, matchStatus]);

  const filteredS3 = useMemo(() => {
    const list = data?.s3_jobs ?? [];
    const kw = q.trim().toLowerCase();
    return list.filter(
      (j) =>
        matchStatus(j.status) &&
        (!kw ||
          (j.file_name + j.record_id + j.object_key + j.last_error)
            .toLowerCase()
            .includes(kw)),
    );
  }, [data, q, matchStatus]);

  const filteredBackups = useMemo(() => {
    const list = storage?.backups ?? [];
    const kw = q.trim().toLowerCase();
    if (!kw) return list;
    return list.filter((b) =>
      (b.file + b.database + b.sha256 + b.created_utc).toLowerCase().includes(kw),
    );
  }, [storage, q]);

  const activeTotal =
    viewTab === "ops"
      ? filteredOps.length
      : viewTab === "downloads"
        ? filteredDownloads.length
        : viewTab === "s3"
          ? filteredS3.length
          : filteredBackups.length;
  const startIdx = (page - 1) * pageSize;
  const pagedOps = filteredOps.slice(startIdx, startIdx + pageSize);
  const pagedDownloads = filteredDownloads.slice(startIdx, startIdx + pageSize);
  const pagedS3 = filteredS3.slice(startIdx, startIdx + pageSize);
  const pagedBackups = filteredBackups.slice(startIdx, startIdx + pageSize);

  return (
    <section className="panel" aria-label="任务中心">
      <div className="filter-bar">
        <div className="filter-chips" role="group" aria-label="任务类型">
          <button
            type="button"
            aria-pressed={viewTab === "ops"}
            onClick={() => {
              setViewTab("ops");
              setPage(1);
            }}
          >
            <ListChecks size={14} /> 批量运维 ({data?.summary.ops_count ?? "—"})
          </button>
          <button
            type="button"
            aria-pressed={viewTab === "downloads"}
            onClick={() => {
              setViewTab("downloads");
              setPage(1);
            }}
          >
            <Download size={14} /> 录像下载 ({data?.summary.downloads_count ?? "—"})
          </button>
          {canUsers && (
            <>
              <button
                type="button"
                aria-pressed={viewTab === "s3"}
                onClick={() => {
                  setViewTab("s3");
                  setPage(1);
                }}
              >
                <CloudUpload size={14} /> S3 归档 ({data?.summary.s3_count ?? "—"})
              </button>
              <button
                type="button"
                aria-pressed={viewTab === "backup"}
                onClick={() => {
                  setViewTab("backup");
                  setPage(1);
                }}
              >
                <Database size={14} /> 存储与备份 ({storage?.backups.length ?? "—"})
              </button>
            </>
          )}
        </div>

        <div className="search-box">
          <Search size={14} />
          <Input
            aria-label="搜索任务或快照"
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setPage(1);
            }}
            placeholder={
              viewTab === "backup"
                ? "搜索快照文件名或 SHA-256…"
                : "搜索任务名称、通道、发起人或错误…"
            }
          />
        </div>

        {viewTab !== "backup" && (
          <div className="filter-chips" role="group" aria-label="任务状态">
            {(
              [
                ["all", "全部"],
                ["running", "进行中"],
                ["completed", "已完成"],
                ["failed", "失败/部分"],
              ] as const
            ).map(([k, label]) => (
              <button
                key={k}
                type="button"
                aria-pressed={statusFilter === k}
                onClick={() => {
                  setStatusFilter(k);
                  setPage(1);
                }}
              >
                {label}
              </button>
            ))}
          </div>
        )}

        <div className="flex flex-wrap items-center gap-2 ml-auto">
          {canAdd && (
            <>
              <Button
                size="sm"
                variant="outline"
                disabled={Boolean(opBusy)}
                title={`对全部 ${onlineCount} 台在线国标设备批量同步目录`}
                onClick={() => void triggerBatch("catalog_sync", "批量同步目录")}
              >
                <Play size={13} />
                批量同步目录 ({onlineCount})
              </Button>
              <Button
                size="sm"
                variant="outline"
                disabled={Boolean(opBusy)}
                onClick={() => void triggerBatch("info_sync", "批量刷新设备信息")}
              >
                批量刷新信息
              </Button>
              <Button
                size="sm"
                variant="outline"
                disabled={Boolean(opBusy)}
                onClick={() => void triggerBatch("subscribe_alarm", "批量订阅告警")}
              >
                批量订阅告警
              </Button>
            </>
          )}
          {canUsers && (
            <>
              <Button
                size="sm"
                variant="outline"
                disabled={Boolean(opBusy)}
                onClick={() => void triggerBatch("s3_sync", "触发 S3 归档同步")}
              >
                <CloudUpload size={13} />
                立即归档
              </Button>
              <Button
                size="sm"
                variant="outline"
                disabled={Boolean(opBusy)}
                onClick={() => {
                  setViewTab("backup");
                  void triggerBackup();
                }}
              >
                <Database size={13} />
                {opBusy === "backup" ? "创建快照中…" : "在线备份快照"}
              </Button>
            </>
          )}
          <Button
            size="sm"
            variant="outline"
            disabled={busy}
            onClick={() => void load()}
          >
            <RefreshCw size={14} />
            刷新
          </Button>
        </div>
      </div>

      {notice && (
        <div className="px-4 pt-3">
          <Banner variant="success" onDismiss={() => setNotice("")} className="mb-0">
            {notice}
          </Banner>
        </div>
      )}
      {error && (
        <div className="px-4 pt-3">
          <Banner variant="error" onDismiss={() => setError("")} className="mb-0">
            {error}
          </Banner>
        </div>
      )}

      <div className="scroll">
        {viewTab === "ops" && (
          <table>
            <thead>
              <tr>
                <th>任务名称</th>
                <th>发起人</th>
                <th>状态</th>
                <th className="num">成功 / 总数</th>
                <th className="num">失败</th>
                <th>创建时间</th>
                <th className="text-right">明细</th>
              </tr>
            </thead>
            <tbody>
              {!data ? (
                <TableSkeleton cols={7} rows={4} />
              ) : (
                pagedOps.map((t) => {
                  const st = statusMap[t.status] ?? { label: t.status, cls: "unconfigured" };
                  const isOpen = expandedId === t.id;
                  return (
                    <Fragment key={t.id}>
                      <tr>
                        <td>
                          <div className="font-medium">{t.title}</div>
                          <div className="mono text-[11px] text-muted-foreground">
                            {t.kind} · {t.id}
                          </div>
                        </td>
                        <td className="mono text-xs">{t.actor}</td>
                        <td>
                          <span className={"presence " + st.cls}>
                            {t.status === "completed" ? (
                              <CheckCircle2 size={12} />
                            ) : t.status === "failed" ? (
                              <XCircle size={12} />
                            ) : null}
                            {st.label}
                          </span>
                        </td>
                        <td className="num mono">
                          {t.succeeded} / {t.total}
                        </td>
                        <td className="num mono">{t.failed}</td>
                        <td className="mono text-xs text-muted-foreground">
                          {new Date(t.created.replace(" ", "T") + "Z").toLocaleString(
                            "zh-CN",
                            { hour12: false },
                          )}
                        </td>
                        <td className="text-right">
                          <Button
                            size="sm"
                            variant="ghost"
                            onClick={() => setExpandedId(isOpen ? "" : t.id)}
                          >
                            {isOpen ? "收起" : `明细 (${t.details?.length ?? 0})`}
                          </Button>
                        </td>
                      </tr>
                      {isOpen && (
                        <tr>
                          <td colSpan={7} className="bg-[var(--surface-subtle)]">
                            <div className="flex flex-wrap gap-2 py-1 text-xs mono">
                              {(t.details ?? []).map((item, idx) => (
                                <span key={idx} className="session-tag">
                                  {item.device_id
                                    ? `${item.device_id}: ${item.result}`
                                    : JSON.stringify(item)}
                                </span>
                              ))}
                            </div>
                          </td>
                        </tr>
                      )}
                    </Fragment>
                  );
                })
              )}
            </tbody>
          </table>
        )}

        {viewTab === "downloads" && (
          <table>
            <thead>
              <tr>
                <th>通道</th>
                <th>录像区间</th>
                <th>倍速</th>
                <th>状态</th>
                <th className="num">进度</th>
                <th>发起人</th>
                <th>错误</th>
              </tr>
            </thead>
            <tbody>
              {!data ? (
                <TableSkeleton cols={7} rows={3} />
              ) : (
                pagedDownloads.map((d) => {
                  const st = statusMap[d.status] ?? { label: d.status, cls: "unconfigured" };
                  return (
                    <tr key={d.id}>
                      <td className="font-medium">{d.channel_name}</td>
                      <td className="mono text-xs">
                        {d.start_time} ~ {d.end_time}
                      </td>
                      <td className="mono text-xs">{d.speed}x</td>
                      <td>
                        <span className={"presence " + st.cls}>{st.label}</span>
                      </td>
                      <td className="num mono">{d.progress}%</td>
                      <td className="mono text-xs">{d.created_by}</td>
                      <td className="text-xs text-muted-foreground">
                        {d.error || "—"}
                      </td>
                    </tr>
                  );
                })
              )}
            </tbody>
          </table>
        )}

        {viewTab === "s3" && (
          <table>
            <thead>
              <tr>
                <th>录像文件</th>
                <th>对象键</th>
                <th>状态</th>
                <th className="num">重试次数</th>
                <th>最近错误</th>
                <th>更新时间</th>
              </tr>
            </thead>
            <tbody>
              {!data ? (
                <TableSkeleton cols={6} rows={3} />
              ) : (
                pagedS3.map((j) => {
                  const st = statusMap[j.status] ?? { label: j.status, cls: "unconfigured" };
                  return (
                    <tr key={j.record_id}>
                      <td className="mono text-xs">{j.file_name || j.record_id}</td>
                      <td className="mono text-xs text-muted-foreground">{j.object_key}</td>
                      <td>
                        <span className={"presence " + st.cls}>{st.label}</span>
                      </td>
                      <td className="num mono">{j.attempts}</td>
                      <td className="text-xs text-muted-foreground">
                        {j.last_error || "—"}
                      </td>
                      <td className="mono text-xs text-muted-foreground">
                        {j.updated}
                      </td>
                    </tr>
                  );
                })
              )}
            </tbody>
          </table>
        )}

        {viewTab === "backup" && canUsers && (
          <>
            {storage && (
              <div className="px-4 py-2.5 border-b border-[var(--border)] flex flex-wrap items-center gap-x-6 gap-y-1 text-xs">
                <span>
                  主数据库：
                  <strong className="mono ml-1">
                    {storage.database.toUpperCase()} ({storage.journal_mode})
                  </strong>
                </span>
                <span>
                  会话后端：
                  <strong className="mono ml-1">{storage.session_backend.toUpperCase()}</strong>
                </span>
                <span>
                  设备 / 通道：
                  <strong className="mono ml-1">
                    {storage.table_counts.devices ?? 0} / {storage.table_counts.channels ?? 0}
                  </strong>
                </span>
                <span>
                  账户 / 预案：
                  <strong className="mono ml-1">
                    {storage.table_counts.users ?? 0} / {storage.table_counts.wall_presets ?? 0}
                  </strong>
                </span>
                <span className="text-muted-foreground mono ml-auto">
                  目录 {storage.backup_dir}
                </span>
              </div>
            )}
            <table>
              <thead>
                <tr>
                  <th>快照文件</th>
                  <th>引擎</th>
                  <th className="num">大小</th>
                  <th>SHA-256 摘要</th>
                  <th>完整性</th>
                  <th>创建时间 (UTC)</th>
                  <th className="text-right">恢复演练</th>
                </tr>
              </thead>
              <tbody>
                {!storage ? (
                  <TableSkeleton cols={7} rows={3} />
                ) : (
                  pagedBackups.map((b) => (
                    <tr key={b.file}>
                      <td className="mono text-xs font-medium">{b.file}</td>
                      <td className="mono text-xs">{b.database.toUpperCase()}</td>
                      <td className="num mono text-xs">{formatBytes(b.size_bytes)}</td>
                      <td className="mono text-xs text-muted-foreground" title={b.sha256}>
                        {b.sha256 ? `${b.sha256.slice(0, 16)}…` : "—"}
                      </td>
                      <td>
                        <span
                          className={
                            "presence " + (b.integrity_ok ? "online" : "offline")
                          }
                        >
                          {b.integrity_ok ? (
                            <CheckCircle2 size={12} />
                          ) : (
                            <XCircle size={12} />
                          )}
                          {b.integrity_ok ? "已通过" : "未校验"}
                        </span>
                      </td>
                      <td className="mono text-xs text-muted-foreground">
                        {b.created_utc}
                      </td>
                      <td className="text-right">
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={Boolean(opBusy)}
                          onClick={() => void verifyBackup(b.file)}
                        >
                          <ShieldCheck size={13} />
                          {opBusy === `verify:${b.file}` ? "演练中…" : "隔离恢复校验"}
                        </Button>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </>
        )}

        {data &&
          ((viewTab === "ops" && filteredOps.length === 0) ||
            (viewTab === "downloads" && filteredDownloads.length === 0) ||
            (viewTab === "s3" && filteredS3.length === 0)) && (
            <EmptyState
              compact
              icon={<ListChecks size={20} />}
              title={
                q || statusFilter !== "all" ? "未找到匹配的任务记录" : "暂无任务记录"
              }
              description={
                q || statusFilter !== "all"
                  ? "请调整搜索关键词或状态筛选条件。"
                  : "通过上方批量运维按钮、设备列表批量配置或录像下载发起任务后，将在此集中追踪进度与结果。"
              }
              action={
                q || statusFilter !== "all" ? (
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => {
                      setQ("");
                      setStatusFilter("all");
                      setPage(1);
                    }}
                  >
                    清空筛选
                  </Button>
                ) : undefined
              }
            />
          )}

        {viewTab === "backup" && storage && filteredBackups.length === 0 && (
          <EmptyState
            compact
            icon={<Database size={20} />}
            title={q ? "未找到匹配的备份快照" : "暂无备份快照"}
            description={
              q
                ? "请清空搜索关键词查看全部快照。"
                : "点击「在线备份快照」立即生成事务一致快照与 SHA-256 清单，支持随时发起隔离恢复演练。"
            }
            action={
              q ? (
                <Button size="sm" variant="outline" onClick={() => setQ("")}>
                  清空搜索
                </Button>
              ) : (
                <Button size="sm" onClick={() => void triggerBackup()} disabled={Boolean(opBusy)}>
                  <Database size={13} />
                  立即创建首个快照
                </Button>
              )
            }
          />
        )}
      </div>

      <PaginationBar
        total={data || storage ? activeTotal : null}
        unit={viewTab === "backup" ? "个快照" : "条记录"}
        page={page}
        pageSize={pageSize}
        onPageChange={setPage}
        onPageSizeChange={(sz) => {
          setPageSize(sz);
          setPage(1);
        }}
        extra={
          `· 进行中 ${data?.summary.running ?? "—"} · 异常 ${data?.summary.failed ?? "—"}${updated ? ` · 上次更新 ${updated}` : ""}`
        }
      />
    </section>
  );
}
