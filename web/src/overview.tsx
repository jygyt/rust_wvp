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
import { Banner, EmptyState, TableSkeleton } from "@/components/ui/primitives";
import { ACTION_LABELS, formatAuditTime, type AuditRow } from "./audit-logs";
import { phases } from "./catalog";
import { useFirstFrame } from "./lib/first-frame";

type DeviceIssue = {
  id: string;
  name: string;
  status: string;
  sync: keyof typeof phases;
  protocol?: "gb28181" | "onvif" | "jt808" | "vendor";
};

const protoBadge: Record<string, string> = {
  gb28181: "国标",
  onvif: "ONVIF",
  jt808: "部标 808",
  vendor: "厂商 SDK",
};

type OverviewData = {
  devices: {
    total: number;
    online: number;
    offline: number;
    pending: number;
    unconfigured: number;
    all_total?: number;
    all_online?: number;
    all_offline?: number;
    by_protocol?: {
      gb28181: number;
      gb28181_online: number;
      onvif: number;
      onvif_online: number;
      jt808: number;
      jt808_online: number;
      vendor: number;
      vendor_online: number;
    };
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
    disk?: { status: "unknown" | "warning" | "critical" | "ok" };
    cleanup_failed?: number | null;
    usage_percent: number;
    alert: boolean;
    record_count: number;
  };
  media_nodes?: {
    total: number;
    online: number;
    degraded: number;
    maintenance?: number;
    offline: number;
  };
  media_node_issues?: Array<{
    id: string;
    name: string;
    status: string;
    maintenance: boolean;
    consecutive_failures: number;
    fail_threshold: number;
    last_error: string;
    network_zone: string;
  }>;
  alarms?: {
    pending: number;
  };
  recording?: {
    enabled_plans: number;
    due: number;
    active: number;
    missing: number;
    missing_channels: Array<{ channel_id: string; name: string }>;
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
  canSip,
  onDrillDevices,
  onOpenSipLogs,
  onDiagnoseDevice,
  onDiagnoseFirst,
  onOpenAudit,
  onOpenLive,
  onAddDevice,
  onOpenSip,
  onOpenMedia,
  onOpenAlarms,
  onOpenRecords,
}: {
  canUsers: boolean;
  canPlay: boolean;
  canAdd: boolean;
  canSip: boolean;
  onDrillDevices: (
    filter: string,
    proto?: "gb28181" | "onvif" | "jt808" | "vendor",
  ) => void;
  onOpenSipLogs: (device: { id: string; name: string }) => void;
  onDiagnoseDevice?: (deviceId: string) => void;
  onDiagnoseFirst?: () => void;
  onOpenAudit: () => void;
  onOpenLive: () => void;
  onAddDevice: () => void;
  onOpenSip: () => void;
  onOpenMedia: () => void;
  onOpenAlarms?: () => void;
  onOpenRecords?: () => void;
}) {
  const [data, setData] = useState<OverviewData>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [updated, setUpdated] = useState("");
  const { confirmed: firstFrameConfirmed } = useFirstFrame();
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
        <Banner
          variant="error"
          onRetry={() => void load()}
          className="mb-0"
        >
          {error}
          {updated ? `（保留 ${updated} 快照）` : ""}
        </Banner>
      )}

      {data?.storage && (data.storage.alert || !!data.storage.cleanup_failed ||
        (data.storage.disk && data.storage.disk.status !== "ok") || !!data.recording?.missing) && (
        <Banner variant={data.storage.disk?.status === "critical" ? "error" : "warning"} className="mb-0">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              {data.storage.disk?.status === "critical" && "录像磁盘可用空间不超过 5%，请立即检查。"}
              {data.storage.disk?.status === "warning" && "录像磁盘可用空间不超过 10%。"}
              {data.storage.disk?.status === "unknown" && "无法读取录像磁盘容量，请检查目录挂载。"}
              {data.storage.alert && "本地录像已达到清理水位。"}
              {!!data.storage.cleanup_failed && `上次清理有 ${data.storage.cleanup_failed} 个文件未删除。`}
              {!!data.recording?.missing && `计划录像异常 ${data.recording.missing} 路（${data.recording.missing_channels.slice(0,3).map(c=>c.name).join("、")}${data.recording.missing>3?" 等":""}）。`}
            </div>
            {onOpenRecords && (
              <Button size="sm" variant="outline" onClick={onOpenRecords}>查看存储运维</Button>
            )}
          </div>
        </Banner>
      )}

      {(data?.media_node_issues?.length ?? 0) > 0 && (
        <Banner variant="error" className="mb-0">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span>
              媒体节点状态异常（{data?.media_node_issues?.length} 台）：
              {data?.media_node_issues
                ?.slice(0, 3)
                .map(
                  (n) =>
                    `${n.name}（${n.maintenance ? "维护中" : n.status === "offline" ? "离线" : "降级"}）`,
                )
                .join("、")}
            </span>
            <Button size="sm" variant="outline" onClick={onOpenMedia}>
              查看媒体节点
            </Button>
          </div>
        </Banner>
      )}

      {(() => {
        if (!data) return null;
        const allDevTotal = dev ? (dev.all_total ?? dev.total) : 0;
        const allDevOnline = dev ? (dev.all_online ?? dev.online) : 0;
        const gbTotal = dev?.total ?? 0;
        const nonGbTotal =
          (dev?.by_protocol?.onvif ?? 0) +
          (dev?.by_protocol?.jt808 ?? 0) +
          (dev?.by_protocol?.vendor ?? 0);
        const pureExternal = gbTotal === 0 && nonGbTotal > 0;
        const step1 = (data.media_nodes?.online ?? 0) > 0;
        const step2 = allDevTotal > 0;
        const step3 = data.sip.running || pureExternal;
        const step4 = allDevOnline > 0 && (ch?.total ?? 0) > 0;
        const step5 = firstFrameConfirmed;
        const doneCount = [step1, step2, step3, step4, step5].filter(Boolean).length;
        if (doneCount === 5) return null;
        return (
          <section className="panel ov-panel onboarding-card" aria-label="快速接入引导">
            <div className="ov-head">
              <div>
                <h2>快速接入引导（5 步闭环跟踪至首帧出图）</h2>
                <small>
                  依次完成媒体节点、设备接入、{pureExternal ? "接入协议就绪" : "SIP 监听"}、通道同步与首帧视频验收
                </small>
              </div>
              <span className="mono text-xs text-muted-foreground">
                已完成 {doneCount} / 5
              </span>
            </div>
            <div className="onboarding-steps">
              {[
                {
                  done: step1,
                  title: "1. 媒体节点（ZLMediaKit）在线",
                  desc: step1
                    ? `已有 ${data.media_nodes?.online} 台媒体节点在线就绪`
                    : "需至少配置 1 台可达的 ZLMediaKit 媒体节点",
                  actionLabel: "查看媒体节点",
                  onAction: onOpenMedia,
                  showAction: true,
                },
                {
                  done: step2,
                  title: "2. 登记或自动发现首台设备",
                  desc: step2
                    ? `已接入 ${allDevTotal} 台设备（国标 ${dev?.total ?? 0} · ONVIF ${dev?.by_protocol?.onvif ?? 0}）`
                    : "录入 20 位国标设备编号、使用 ONVIF 发现或配置全局默认 SIP 密码自动入库",
                  actionLabel: "登记设备",
                  onAction: onAddDevice,
                  showAction: canAdd,
                },
                {
                  done: step3,
                  title: pureExternal
                    ? "3. 协议接入服务就绪（纯 ONVIF / 非国标免 SIP）"
                    : "3. 配置 SIP 监听与接入密码",
                  desc: data.sip.running
                    ? `SIP 正在监听 ${data.sip.listen ?? "5060"}`
                    : pureExternal
                      ? "当前为 ONVIF / 非国标接入部署，无需启用国标 SIP 监听（后续接入国标时可随时开启）"
                      : "国标接入需在 SIP 设置中填写监听地址和密码；纯 ONVIF 接入可跳过此步直接发现摄像机",
                  actionLabel: "打开 SIP 设置",
                  onAction: onOpenSip,
                  showAction: canSip,
                },
                {
                  done: step4,
                  title: "4. 摄像机上线并同步通道目录",
                  desc: step4
                    ? `已有 ${allDevOnline} 台设备在线、${ch?.total} 路通道就绪`
                    : allDevOnline > 0
                      ? "设备已上线，尚未收到通道。请检查目录同步结果。"
                      : "将 SIP 参数填入摄像机或通过 ONVIF 接入，等待通道就绪。",
                  actionLabel: allDevOnline > 0 ? "检查目录" : "检查注册",
                  onAction: () => onDrillDevices("all"),
                  showAction: allDevTotal > 0,
                },
                {
                  done: step5,
                  title: "5. 通道首帧出图验收",
                  desc: step5
                    ? "当前账号已在此浏览器显示过视频首帧"
                    : step4
                      ? "点击一键视频诊断串联检测注册、目录、INVITE、收流与浏览器首帧"
                      : "待设备上线并同步通道后，执行一键视频诊断或前往实时监控验证首帧",
                  actionLabel: onDiagnoseFirst && step4 ? "一键视频诊断" : "前往实时监控",
                  onAction: onDiagnoseFirst && step4 ? onDiagnoseFirst : onOpenLive,
                  showAction: canPlay,
                },
              ].map((step) => (
                <div
                  key={step.title}
                  className={"onboarding-step" + (step.done ? " done" : "")}
                >
                  <span className="onboarding-dot" aria-hidden="true">
                    {step.done ? <CircleCheck size={16} /> : <span />}
                  </span>
                  <div className="onboarding-copy">
                    <strong>{step.title}</strong>
                    <small>{step.desc}</small>
                  </div>
                  {step.showAction && !step.done && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      onClick={step.onAction}
                    >
                      {step.actionLabel}
                    </Button>
                  )}
                </div>
              ))}
            </div>
          </section>
        );
      })()}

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
          <div className="scroll">
            <table>
              <tbody>
                <TableSkeleton cols={5} rows={3} />
              </tbody>
            </table>
          </div>
        ) : dev && (dev.all_total ?? dev.total) === 0 ? (
          <EmptyState
            compact
            icon={<Server size={20} />}
            title="暂无可见设备档案"
            description={
              canAdd
                ? "请先登记设备或通过 ONVIF 发现接入，再在顶栏「SIP 设置」配置接入密码以完成注册与目录同步。"
                : "请联系管理员分配设备或通道范围。"
            }
            action={
              canAdd ? (
                <Button size="sm" onClick={onAddDevice}>
                  登记第一台设备
                </Button>
              ) : undefined
            }
          />
        ) : issues.length === 0 ? (
          <div className="ov-healthy">
            <CircleCheck size={15} />
            <span>
              当前没有离线设备或目录同步异常（共 {dev ? (dev.all_total ?? dev.total) : "—"} 台设备，
              {dev ? (dev.all_online ?? dev.online) : "—"} 台在线）。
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
                  <th className="text-right">操作</th>
                </tr>
              </thead>
              <tbody>
                {issues.map((item) => {
                  const proto = item.protocol ?? "gb28181";
                  return (
                    <tr key={`${proto}:${item.id}`}>
                      <td className="font-medium">
                        <span>{item.name}</span>
                        <span className="session-tag ml-1.5">
                          {protoBadge[proto] ?? proto}
                        </span>
                      </td>
                      <td className="mono text-xs text-muted-foreground">
                        {item.id}
                      </td>
                      <td>
                        <span
                          className={
                            "presence " +
                            (item.status === "offline" ? "offline" : item.status)
                          }
                        >
                          <AlertTriangle size={12} />
                          {statusLabel[item.status] ?? item.status}
                        </span>
                      </td>
                      <td className="text-xs text-muted-foreground">
                        {proto === "gb28181"
                          ? (phases[item.sync] ?? item.sync)
                          : "—"}
                      </td>
                      <td>
                        <div className="ov-row-actions justify-end">
                          {proto === "gb28181" && canPlay && onDiagnoseDevice && (
                            <Button
                              variant="outline"
                              size="sm"
                              onClick={() => onDiagnoseDevice(item.id)}
                            >
                              视频诊断
                            </Button>
                          )}
                          {proto === "gb28181" && (
                            <Button
                              variant="outline"
                              size="sm"
                              onClick={() =>
                                onOpenSipLogs({ id: item.id, name: item.name })
                              }
                            >
                              信令日志
                            </Button>
                          )}
                          <Button
                            variant="ghost"
                            size="sm"
                            onClick={() => onDrillDevices(item.status, proto)}
                          >
                            查看列表
                          </Button>
                        </div>
                      </td>
                    </tr>
                  );
                })}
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
              {dev
                ? `${dev.all_online ?? dev.online} / ${dev.all_total ?? dev.total}`
                : "—"}
              <small>台</small>
            </strong>
            <div className="ov-bar" aria-hidden="true">
              <i
                className="ok"
                style={{
                  width: dev
                    ? pct(dev.all_online ?? dev.online, dev.all_total ?? dev.total)
                    : "0%",
                }}
              />
              <i
                className="warn"
                style={{
                  width: dev ? pct(dev.pending, dev.all_total ?? dev.total) : "0%",
                }}
              />
              <i
                className="err"
                style={{
                  width: dev
                    ? pct(dev.all_offline ?? dev.offline, dev.all_total ?? dev.total)
                    : "0%",
                }}
              />
            </div>
            <span className="ov-sub">
              {dev?.by_protocol
                ? `国标 ${dev.by_protocol.gb28181_online}/${dev.by_protocol.gb28181} · ONVIF ${dev.by_protocol.onvif_online}/${dev.by_protocol.onvif} · 808 ${dev.by_protocol.jt808_online}/${dev.by_protocol.jt808} · 厂商 ${dev.by_protocol.vendor_online}/${dev.by_protocol.vendor}`
                : `离线 ${dev?.all_offline ?? dev?.offline ?? "—"} · 等待 ${dev?.pending ?? "—"} · 未配置 ${dev?.unconfigured ?? "—"}`}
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

          <button
            type="button"
            className="ov-metric"
            onClick={onOpenMedia}
          >
            <span className="ov-label">媒体节点</span>
            <strong className="num">
              {data?.media_nodes
                ? `${data.media_nodes.online} / ${data.media_nodes.total}`
                : "—"}
              <small>台</small>
            </strong>
            <span className="ov-sub">
              降级 {data?.media_nodes?.degraded ?? 0} · 维护{" "}
              {data?.media_nodes?.maintenance ?? 0} · 离线{" "}
              {data?.media_nodes?.offline ?? 0}
            </span>
          </button>

          <button
            type="button"
            className="ov-metric"
            disabled={!onOpenRecords}
            onClick={() => onOpenRecords?.()}
          >
            <span className="ov-label">计划录像</span>
            <strong className="num">
              {data?.recording
                ? `${data.recording.active} / ${data.recording.due}`
                : "—"}
              <small>路</small>
            </strong>
            <span className="ov-sub">
              {data?.recording?.missing
                ? `异常 ${data.recording.missing} 路`
                : !data?.recording ? "—" : data.recording.due ? "在录 / 当前应录" : "当前无应录通道"}
            </span>
          </button>

          <button
            type="button"
            className="ov-metric"
            disabled={!onOpenAlarms}
            onClick={() => onOpenAlarms?.()}
          >
            <span className="ov-label">待处理告警</span>
            <strong className="num">
              {data?.alarms ? data.alarms.pending : "—"}
              <small>条</small>
            </strong>
            <span className="ov-sub">
              {data?.alarms?.pending ? "点击进入告警中心处置" : "当前无未处置告警"}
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
            <div className="scroll">
              <table>
                <tbody>
                  <TableSkeleton cols={5} rows={3} />
                </tbody>
              </table>
            </div>
          ) : data.recent_audit.length === 0 ? (
            <EmptyState compact title="暂无审计记录" description="产生登录、配置或控制动作后将在此展示最近事件。" />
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
                      <td className="mono text-xs text-muted-foreground">
                        {formatAuditTime(row.created)}
                      </td>
                      <td className="font-medium">{row.actor}</td>
                      <td>
                        {ACTION_LABELS[row.action] ?? row.action}
                        <span className="session-tag mono">{row.action}</span>
                      </td>
                      <td className="mono text-xs text-muted-foreground">
                        {row.target}
                      </td>
                      <td className="text-xs text-muted-foreground">
                        {row.detail || "—"}
                      </td>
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
