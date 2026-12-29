import { useState } from "react";
import { AlertTriangle, ChevronRight, CircleCheck, HardDrive, RefreshCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Banner, PaginationBar } from "@/components/ui/primitives";

export type StorageInfo = {
  total_bytes: number;
  watermark_bytes: number;
  usage_percent: number;
  alert: boolean;
  record_count: number;
  last_cleanup: number | null;
  cleanup_failed: number | null;
  disk: {
    status: "unknown" | "ok" | "warning" | "critical";
    total_bytes?: number;
    available_bytes?: number;
  };
  recording: {
    enabled_plans: number;
    due: number;
    active: number;
    missing: number;
    stale: number;
    not_recording: number;
    missing_channels: {
      channel_id: string;
      name: string;
      reason: "not_recording" | "segment_timeout";
      last_end: number | null;
    }[];
  };
};

function size(bytes?: number) {
  if (bytes == null) return "—";
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
  const i = Math.min(units.length - 1, Math.floor(Math.log2(Math.max(bytes, 1)) / 10));
  return `${(bytes / 1024 ** i).toFixed(i ? 2 : 0)} ${units[i]}`;
}

function time(seconds: number | null) {
  return seconds == null ? "—" : new Date(seconds * 1000).toLocaleString("zh-CN", { hour12: false });
}

export function StorageOperations({ data, busy, error, updated, refresh, openPlan }: {
  data: StorageInfo | null;
  busy: boolean;
  error: boolean;
  updated: number;
  refresh: () => void;
  openPlan: (id: string) => void;
}) {
  const [filter, setFilter] = useState("");
  const [page, setPage] = useState(1);
  const [limit, setLimit] = useState(25);
  const disk = data?.disk;
  const rec = data?.recording;
  const issues = (rec?.missing_channels ?? []).filter((item) =>
    (item.name + item.channel_id).toLowerCase().includes(filter.trim().toLowerCase()),
  );
  const current = Math.min(page, Math.max(1, Math.ceil(issues.length / limit)));
  const diskUsed = disk?.total_bytes && disk.available_bytes != null
    ? 100 * (1 - disk.available_bytes / disk.total_bytes) : null;

  return (
    <section aria-label="存储运维" className="rec-tables storage-ops">
      <header className="flex flex-wrap items-center gap-2">
        <HardDrive size={17} />
        <h2 className="text-sm font-medium">存储运维</h2>
        <span className="ops-muted">每 30 秒刷新 · 上次成功 {updated ? time(updated / 1000) : "—"}</span>
        <Button className="ml-auto" size="sm" variant="outline" disabled={busy} onClick={refresh}>
          <RefreshCw size={14} />{busy ? "刷新中" : "刷新"}
        </Button>
      </header>
      {error && <Banner variant="error" onRetry={refresh}>刷新失败。{data ? "以下为上次成功读取的数据。" : "请检查连接和账号权限。"}</Banner>}
      {!data && !error && <p role="status">正在读取录像目录和计划状态…</p>}
      {data && rec && disk && (
        <>
          {disk.status !== "ok" && (
            <Banner variant={disk.status === "critical" ? "error" : "warning"}>
              {disk.status === "unknown" ? "无法读取录像目录容量，请检查挂载和访问权限。" :
                `录像磁盘可用空间不超过 ${disk.status === "critical" ? 5 : 10}%，请检查同盘文件并安排扩容。`}
            </Banner>
          )}
          {data.alert && <Banner variant="warning">录像已达到清理水位，请检查录像保留策略与归档进度。</Banner>}
          {!!data.cleanup_failed && <Banner variant="warning">上次清理有 {data.cleanup_failed} 个文件未删除。请检查文件挂载和写权限，系统将在下轮重试。</Banner>}
          <div className="ops-measures rec-box">
            <div>
              <span>录像磁盘可用空间</span>
              <strong className="mono">{size(disk.available_bytes)} <small>/ {size(disk.total_bytes)}</small></strong>
              {diskUsed != null && <progress aria-label="磁盘已用比例" max={100} value={diskUsed} data-risk={disk.status} />}
              <span className="ops-muted">{diskUsed != null ? `挂载卷已用 ${diskUsed.toFixed(1)}%` : "挂载卷状态未知"}</span>
            </div>
            <div>
              <span>本地录像占用 / 清理水位</span>
              <strong className="mono">{size(data.total_bytes)} <small>/ {data.watermark_bytes ? size(data.watermark_bytes) : "未设置"}</small></strong>
              {!!data.watermark_bytes && <progress aria-label="录像水位占比" max={100} value={data.usage_percent} data-risk={data.alert ? "warning" : "ok"} />}
              <span className="ops-muted">{data.record_count} 个文件 · 上次清理 {time(data.last_cleanup)}</span>
            </div>
            <div>
              <span>在录 / 当前应录</span>
              <strong className="mono">{rec.active} <small>/ {rec.due} 路</small></strong>
              <span className="ops-muted">已启用 {rec.enabled_plans} 路 · 未录制 {rec.not_recording} 路 · 分片超时 {rec.stale} 路</span>
            </div>
          </div>
          <div className="rec-box">
            <div className="rec-box-head flex-wrap gap-2">
              <h3>录像异常 · {rec.missing} 路</h3>
              <Input className="max-w-64" value={filter} onChange={(e) => { setFilter(e.target.value); setPage(1); }}
                placeholder="搜索通道名称或编号" aria-label="搜索异常通道" />
            </div>
            {!issues.length ? (
              <div className="ops-empty">
                {filter ? <><span>没有匹配的通道</span><Button size="sm" variant="outline" onClick={() => setFilter("")}>清空搜索</Button></> :
                  <><CircleCheck size={16} />{rec.due ? "当前应录通道未发现异常" : "当前没有处于录制时段的计划"}</>}
              </div>
            ) : (
              <>
                <div className="ops-table">
                  <table>
                    <thead><tr><th>通道</th><th>异常</th><th>最近分片结束</th><th>建议检查</th><th>操作</th></tr></thead>
                    <tbody>{issues.slice((current - 1) * limit, current * limit).map((item) => (
                      <tr key={item.channel_id}>
                        <td>{item.name}<small className="mono">{item.channel_id}</small></td>
                        <td><span className="presence pending"><AlertTriangle size={13} />{item.reason === "segment_timeout" ? "分片超时" : "未录制"}</span></td>
                        <td className="mono">{time(item.last_end)}</td>
                        <td>{item.reason === "segment_timeout" ? "ZLM 目录、回调和时钟" : "通道连接和媒体节点"}</td>
                        <td><Button size="sm" variant="outline" onClick={() => openPlan(item.channel_id)}>查看计划<ChevronRight size={13} /></Button></td>
                      </tr>
                    ))}</tbody>
                  </table>
                </div>
                <PaginationBar asFooter={false} total={issues.length} unit="路" page={current} pageSize={limit}
                  onPageChange={setPage} onPageSizeChange={(n) => { setLimit(n); setPage(1); }} />
              </>
            )}
          </div>
          <p className="ops-muted">连续录制超过 15 分钟仍未收到近期有效分片时提示超时。回调延迟也可能触发此提示。</p>
        </>
      )}
    </section>
  );
}
