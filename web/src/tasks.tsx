import { useCallback, useEffect, useState } from "react";
import {
  CheckCircle2,
  CloudUpload,
  Download,
  ListChecks,
  Play,
  RefreshCw,
  XCircle,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Banner, EmptyState, TableSkeleton } from "@/components/ui/primitives";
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
  const [viewTab, setViewTab] = useState<"ops" | "downloads" | "s3">("ops");
  const [busy, setBusy] = useState(false);
  const [opBusy, setOpBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [expandedId, setExpandedId] = useState("");
  const [updated, setUpdated] = useState("");

  const load = useCallback(async () => {
    setBusy(true);
    try {
      const res = await fetch("/api/v1/tasks");
      if (!res.ok) throw Error("无法加载任务中心数据");
      setData((await res.json()) as TasksPayload);
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }, []);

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

  return (
    <section className="panel" aria-label="任务中心">
      <div className="filter-bar">
        <div className="filter-chips" role="group" aria-label="任务类型">
          <button
            type="button"
            aria-pressed={viewTab === "ops"}
            onClick={() => setViewTab("ops")}
          >
            <ListChecks size={14} /> 批量运维 ({data?.summary.ops_count ?? "—"})
          </button>
          <button
            type="button"
            aria-pressed={viewTab === "downloads"}
            onClick={() => setViewTab("downloads")}
          >
            <Download size={14} /> 录像下载 ({data?.summary.downloads_count ?? "—"})
          </button>
          {canUsers && (
            <button
              type="button"
              aria-pressed={viewTab === "s3"}
              onClick={() => setViewTab("s3")}
            >
              <CloudUpload size={14} /> S3 归档 ({data?.summary.s3_count ?? "—"})
            </button>
          )}
        </div>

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
            <Button
              size="sm"
              variant="outline"
              disabled={Boolean(opBusy)}
              onClick={() => void triggerBatch("s3_sync", "触发 S3 归档同步")}
            >
              <CloudUpload size={13} />
              立即归档
            </Button>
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
                data.ops_tasks.map((t) => {
                  const st = statusMap[t.status] ?? { label: t.status, cls: "unconfigured" };
                  const isOpen = expandedId === t.id;
                  return (
                    <>
                      <tr key={t.id}>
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
                        <tr key={`${t.id}-det`}>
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
                    </>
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
                data.downloads.map((d) => {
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
                data.s3_jobs.map((j) => {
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

        {data &&
          ((viewTab === "ops" && data.ops_tasks.length === 0) ||
            (viewTab === "downloads" && data.downloads.length === 0) ||
            (viewTab === "s3" && data.s3_jobs.length === 0)) && (
            <EmptyState
              compact
              icon={<ListChecks size={20} />}
              title="暂无任务记录"
              description="通过上方批量运维按钮、设备列表批量配置或录像下载发起任务后，将在此集中追踪进度与结果。"
            />
          )}
      </div>

      <footer>
        <span className="mono">
          批量运维 {data?.summary.ops_count ?? "—"} · 下载{" "}
          {data?.summary.downloads_count ?? "—"} · 进行中{" "}
          {data?.summary.running ?? "—"} · 异常 {data?.summary.failed ?? "—"}
        </span>
        {updated && <span className="mono">上次更新 {updated}</span>}
      </footer>
    </section>
  );
}
