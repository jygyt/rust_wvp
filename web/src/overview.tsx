import { useCallback, useEffect, useRef, useState } from "react";
import {
  Activity,
  AlertTriangle,
  ArrowUpRight,
  CircleCheck,
  RefreshCw,
  Server,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { ACTION_LABELS, formatAuditTime, type AuditRow } from "./audit-logs";
import { phases } from "./catalog";

type DeviceIssue = {
  id: string;
  name: string;
  status: string;
  sync: keyof typeof phases;
};

type OverviewData = {
  devices: {
    total: number;
    online: number;
    offline: number;
    pending: number;
    unconfigured: number;
    issues: DeviceIssue[];
  };
  channels: {
    total: number;
    online: number;
    offline: number;
    unknown: number;
  };
  live: {
    sources: number;
    viewers: number;
    main_sources: number;
    sub_sources: number;
  };
  shares: {
    active: number;
  };
  storage?: {
    total_bytes: number;
    watermark_bytes: number;
    usage_percent: number;
    alert: boolean;
    record_count: number;
  };
  sip: {
    running: boolean;
    listen: string | null;
    tcp: boolean;
  };
  recent_audit: AuditRow[];
};

const statusLabel: Record<string, string> = {
  online: "在线",
  offline: "离线",
  pending: "等待注册",
  unconfigured: "未配置",
};

function pct(part: number, total: number) {
  if (!total) return "0%";
  return `${Math.round((part / total) * 100)}%`;
}

export function Overview({
  canUsers,
  canPlay,
  canAdd,
  onDrillDevices,
  onOpenSipLogs,
  onOpenAudit,
  onOpenLive,
  onAddDevice,
}: {
  canUsers: boolean;
  canPlay: boolean;
  canAdd: boolean;
  onDrillDevices: (filter: string) => void;
  onOpenSipLogs: (device: { id: string; name: string }) => void;
  onOpenAudit: () => void;
  onOpenLive: () => void;
  onAddDevice: () => void;
}) {
  const [data, setData] = useState<OverviewData>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [updated, setUpdated] = useState("");
  const seqRef = useRef(0);

  const load = useCallback(async () => {
    const seq = ++seqRef.current;
    setBusy(true);
    try {
      const res = await fetch("/api/v1/overview");
      if (!res.ok) {
        if (res.status === 401) location.reload();
        throw Error(res.status === 403 ? "没有查看运行概览的权限" : "无法读取运行概览");
      }
      const json = (await res.json()) as OverviewData;
      if (seq !== seqRef.current) return;
      setData(json);
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      if (seq === seqRef.current) setError((e as Error).message);
    } finally {
      if (seq === seqRef.current) setBusy(false);
    }
  }, []);

  useEffect(() => {
    void load();
    const timer = setInterval(() => {
      if (!document.hidden) void load();
    }, 10000);
    const onVis = () => {
      if (!document.hidden) void load();
    };
    document.addEventListener("visibilitychange", onVis);
    return () => {
      ++seqRef.current;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onVis);
    };
  }, [load]);

  const dev = data?.devices;
  const ch = data?.channels;
  const live = data?.live;
  const issues = dev?.issues ?? [];

  return (
    <div className="overview-wrap">
      {error && (
        <div className="ov-alert" role="alert">
          <AlertTriangle size={16} />
          <span>
            {error}
            {updated ? `（保留 ${updated} 快照）` : ""}
          </span>
          <Button variant="outline" size="sm" onClick={() => void load()}>
            重试
          </Button>
        </div>
      )}

      {data?.storage?.alert && (
        <div className="ov-alert" role="alert">
          <AlertTriangle size={16} />
          <span>
            云端录像磁盘水位告警：当前占用 {data.storage.usage_percent}%（共{" "}
            {data.storage.record_count} 个录像文件），请检查保留策略或触发清理。
          </span>
        </div>
      )}

      <section className="panel ov-panel" aria-labelledby="ov-issues-title">
        <div className="ov-head">
          <div>
            <h2 id="ov-issues-title">需处置事项</h2>
            <small>
              离线设备与目录同步异常优先展示
              {updated ? ` · ${updated} 更新` : ""}
            </small>
          </div>
          <div className="ov-head-actions">
            <Button
              variant="outline"
              size="sm"
              disabled={busy}
              onClick={() => void load()}
            >
              <RefreshCw size={14} />
              刷新
            </Button>
            {issues.length > 0 && (
              <Button
                variant="outline"
                size="sm"
                onClick={() => onDrillDevices("issues")}
              >
                筛选异常设备
                <ArrowUpRight size={14} />
              </Button>
            )}
          </div>
        </div>
        {!data ? (
          <div className="ov-skel-list">
            {[1, 2].map((i) => (
              <div key={i} className="skeleton" />
            ))}
          </div>
        ) : dev && dev.total === 0 ? (
          <div className="empty ov-empty">
            <Server size={24} />
            暂无可见设备档案
            <span>
              {canAdd
                ? "请先登记设备，再配置 SIP 接入密码以完成注册与目录同步。"
                : "请联系管理员分配设备或通道范围。"}
            </span>
            {canAdd && (
              <Button variant="outline" size="sm" onClick={onAddDevice}>
                登记第一台设备
              </Button>
            )}
          </div>
        ) : issues.length === 0 ? (
          <div className="ov-healthy">
            <CircleCheck size={16} />
            <span>
              当前没有离线设备或目录同步异常（共 {dev?.total ?? "—"} 台设备，
              {dev?.online ?? "—"} 台在线）。
            </span>
          </div>
        ) : (
          <div className="scroll">
            <table>
              <thead>
                <tr>
                  <th>设备名称</th>
                  <th>国标编号</th>
                  <th>接入状态</th>
                  <th>目录同步</th>
                  <th>操作</th>
                </tr>
              </thead>
              <tbody>
                {issues.map((item) => (
                  <tr key={item.id}>
                    <td>{item.name}</td>
                    <td className="mono">{item.id}</td>
                    <td>
                      <span
                        className={
                          "presence " +
                          (item.status === "offline" ? "offline" : item.status)
                        }
                      >
                        {statusLabel[item.status] ?? item.status}
                      </span>
                    </td>
                    <td>{phases[item.sync] ?? item.sync}</td>
                    <td>
                      <div className="ov-row-actions">
                        <Button
                          variant="outline"
                          size="sm"
                          onClick={() =>
                            onOpenSipLogs({ id: item.id, name: item.name })
                          }
                        >
                          信令日志
                        </Button>
                        <Button
                          variant="outline"
                          size="sm"
                          onClick={() => onDrillDevices(item.status)}
                        >
                          查看列表
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      <section className="panel ov-panel" aria-label="关键运行指标">
        <div className="ov-metrics">
          <button
            type="button"
            className="ov-metric"
            onClick={() => onDrillDevices("all")}
          >
            <span className="ov-label">设备在线</span>
            <strong className="num">
              {dev ? `${dev.online} / ${dev.total}` : "—"}
              <small>台</small>
            </strong>
            <div className="ov-bar" aria-hidden="true">
              <i
                className="ok"
                style={{ width: dev ? pct(dev.online, dev.total) : "0%" }}
              />
              <i
                className="warn"
                style={{ width: dev ? pct(dev.pending, dev.total) : "0%" }}
              />
              <i
                className="err"
                style={{ width: dev ? pct(dev.offline, dev.total) : "0%" }}
              />
            </div>
            <span className="ov-sub">
              离线 {dev?.offline ?? "—"} · 等待 {dev?.pending ?? "—"} · 未配置{" "}
              {dev?.unconfigured ?? "—"}
            </span>
          </button>

          <button
            type="button"
            className="ov-metric"
            onClick={() => onDrillDevices("all")}
          >
            <span className="ov-label">通道在线</span>
            <strong className="num">
              {ch ? `${ch.online} / ${ch.total}` : "—"}
              <small>路</small>
            </strong>
            <div className="ov-bar" aria-hidden="true">
              <i
                className="ok"
                style={{ width: ch ? pct(ch.online, ch.total) : "0%" }}
              />
              <i
                className="err"
                style={{ width: ch ? pct(ch.offline, ch.total) : "0%" }}
              />
            </div>
            <span className="ov-sub">
              离线 {ch?.offline ?? "—"} · 未知 {ch?.unknown ?? "—"}
            </span>
          </button>

          <button
            type="button"
            className="ov-metric"
            disabled={!canPlay}
            onClick={onOpenLive}
          >
            <span className="ov-label">活跃源流</span>
            <strong className="num">
              {live ? live.sources : "—"}
              <small>路</small>
            </strong>
            <span className="ov-sub">
              主码流 {live?.main_sources ?? "—"} · 子码流{" "}
              {live?.sub_sources ?? "—"}
            </span>
          </button>

          <button
            type="button"
            className="ov-metric"
            disabled={!canPlay}
            onClick={onOpenLive}
          >
            <span className="ov-label">观看租约</span>
            <strong className="num">
              {live ? live.viewers : "—"}
              <small>个</small>
            </strong>
            <span className="ov-sub">
              含免登录有效分享 {data?.shares.active ?? "—"} 条
            </span>
          </button>

          <div className="ov-metric static">
            <span className="ov-label">SIP 信令服务</span>
            <strong>
              <span
                className={
                  "presence " + (data?.sip.running ? "online" : "offline")
                }
              >
                <Activity size={15} />
                {data ? (data.sip.running ? "运行中" : "未启动") : "—"}
              </span>
            </strong>
            <span className="ov-sub mono">
              {data?.sip.listen
                ? `${data.sip.listen} · ${data.sip.tcp ? "UDP+TCP" : "UDP"}`
                : "未配置监听"}
            </span>
          </div>
        </div>
      </section>

      {canUsers && (
        <section className="panel ov-panel" aria-labelledby="ov-audit-title">
          <div className="ov-head">
            <div>
              <h2 id="ov-audit-title">最近审计事件</h2>
              <small>仅管理员可见，记录登录、权限、设备、云台与分享变更</small>
            </div>
            <Button variant="outline" size="sm" onClick={onOpenAudit}>
              查看全部
              <ArrowUpRight size={14} />
            </Button>
          </div>
          {!data ? (
            <div className="ov-skel-list">
              {[1, 2, 3].map((i) => (
                <div key={i} className="skeleton" />
              ))}
            </div>
          ) : data.recent_audit.length === 0 ? (
            <div className="empty ov-empty">暂无审计记录</div>
          ) : (
            <div className="scroll">
              <table>
                <thead>
                  <tr>
                    <th>时间</th>
                    <th>操作者</th>
                    <th>动作</th>
                    <th>目标</th>
                    <th>详情</th>
                  </tr>
                </thead>
                <tbody>
                  {data.recent_audit.map((row) => (
                    <tr key={row.id}>
                      <td className="mono">{formatAuditTime(row.created)}</td>
                      <td>{row.actor}</td>
                      <td>
                        {ACTION_LABELS[row.action] ?? row.action}
                        <span className="session-tag mono">{row.action}</span>
                      </td>
                      <td className="mono">{row.target}</td>
                      <td>{row.detail || "—"}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>
      )}
    </div>
  );
}
