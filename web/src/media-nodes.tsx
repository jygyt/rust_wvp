import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  AlertTriangle,
  CircleCheck,
  CircleOff,
  Compass,
  Layers,
  Network,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Server,
  Sliders,
  Trash2,
  Wrench,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Banner,
  EmptyState,
  PaginationBar,
  TableSkeleton,
} from "@/components/ui/primitives";
import { Select } from "@/components/ui/select";
import { confirmAction } from "@/components/ui/confirm-dialog";
import { useVisibleInterval } from "@/lib/use-interval";

type PresetZone = "lan" | "wan" | "vpn" | "gatekeeper";

type NodeRoute = {
  zone: string;
  sdp_ip: string;
  play_base_url: string;
  webrtc_ice_ip: string;
  cascade_ip: string;
};

type MediaNodeRow = {
  id: string;
  name: string;
  url: string;
  secret_preview: string;
  allow_plain_http: boolean;
  rtp_ip: string;
  rtp_mode: string;
  strict_ssrc: boolean;
  rtp_port_min: number;
  rtp_port_max: number;
  rtp_ports_total: number;
  rtp_ports_used: number;
  rtp_ports_free: number;
  max_streams: number;
  weight: number;
  network_zone: string;
  play_domain: string;
  webrtc_ice_ip: string;
  hook_base_url: string;
  enabled: boolean;
  maintenance: boolean;
  auto_config: boolean;
  status:
    | "online"
    | "degraded"
    | "maintenance"
    | "offline"
    | "disabled"
    | "unknown";
  consecutive_failures: number;
  fail_threshold: number;
  zlm_node_id: string;
  active_streams: number;
  local_sessions: number;
  reserved_slots: number;
  remaining_capacity: number;
  scheduling_reason: string;
  bandwidth_kbps: number;
  disk_usage_pct: number;
  last_error: string;
  last_seen: number | null;
  routes: NodeRoute[];
};

type ResolvedView = {
  node_id: string;
  node_name: string;
  zone: string;
  zone_matched?: boolean;
  sdp_ip: string;
  play_base_url: string;
  webrtc_ice_ip: string;
  cascade_ip: string;
};

type NodeSessionItem = {
  kind: string;
  channel_id?: string;
  stream_id?: string;
  name?: string;
  account?: string;
  profile?: string;
  phase?: string;
  status?: string;
  viewers?: number;
  mode?: string;
  scale?: number;
  paused?: boolean;
  pinned?: string[];
  task_id?: string;
  network_zone?: string;
};

type NodeSessionsResp = {
  node_id: string;
  node_name: string;
  status: string;
  maintenance: boolean;
  total: number;
  reserved_slots: number;
  counts_by_kind: Record<string, number>;
  sessions: NodeSessionItem[];
};

const PRESET_ZONES: PresetZone[] = ["lan", "wan", "vpn", "gatekeeper"];

const zoneLabels: Record<string, string> = {
  lan: "内网 LAN",
  wan: "公网 WAN",
  vpn: "专网 VPN",
  gatekeeper: "网闸出口",
};

const sessionKindLabels: Record<string, string> = {
  live: "实时预览",
  cloud_record: "云端录像",
  playback: "录像回放",
  download: "录像下载",
  talk: "语音对讲",
  proxy: "拉流代理",
  push: "推流接入",
};

const statusMeta: Record<string, { label: string; cls: string }> = {
  online: { label: "在线", cls: "online" },
  degraded: { label: "降级/告警", cls: "pending" },
  maintenance: { label: "维护模式", cls: "pending" },
  offline: { label: "离线失联", cls: "offline" },
  disabled: { label: "已禁用", cls: "unconfigured" },
  unknown: { label: "待探测", cls: "unconfigured" },
};

function formatZone(zone: string): string {
  return zoneLabels[zone] ?? zone;
}

async function mediaApi<T>(path: string, data?: unknown): Promise<T> {
  const res = await fetch(
    "/api/v1/" + path,
    data !== undefined
      ? {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: JSON.stringify(data),
        }
      : {},
  );
  if (!res.ok) {
    if (res.status === 401) location.reload();
    throw Error(
      (
        {
          400: "请检查节点地址（HTTP 须勾选明文）、网络域（仅小写字母/数字/-/_）、端口段与 IPv4 格式",
          403: "没有媒体节点管理权限",
          404: "节点不存在，请刷新列表",
          409: "节点 ID 已存在",
          502: "节点不可达或 ZLM 拒绝下发配置",
          503: "当前无可用健康媒体节点",
        } as Record<number, string>
      )[res.status] || "媒体节点服务暂不可用",
    );
  }
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

const emptyRoute = (zone: string): NodeRoute => ({
  zone,
  sdp_ip: "",
  play_base_url: "",
  webrtc_ice_ip: "",
  cascade_ip: "",
});

export function MediaNodes({ canAdd }: { canAdd: boolean }) {
  const [nodes, setNodes] = useState<MediaNodeRow[] | null>(null);
  const [q, setQ] = useState("");
  const [statusFilter, setStatusFilter] = useState("all");
  const [zoneFilter, setZoneFilter] = useState("all");
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(25);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [updated, setUpdated] = useState("");
  const [busy, setBusy] = useState(false);

  // Route simulator state
  const [simZone, setSimZone] = useState<string>("wan");
  const [simResult, setSimResult] = useState<ResolvedView | null>(null);
  const [simErr, setSimErr] = useState("");

  // Per-node sessions modal state
  const sessionsDlg = useRef<HTMLDialogElement>(null);
  const [sessionsData, setSessionsData] = useState<NodeSessionsResp | null>(
    null,
  );
  const [sessionsErr, setSessionsErr] = useState("");
  const [sessionsLoading, setSessionsLoading] = useState(false);

  // Create / Edit dialog state
  const dialog = useRef<HTMLDialogElement>(null);
  const [editing, setEditing] = useState<MediaNodeRow | null>(null);
  const [fId, setFId] = useState("");
  const [fName, setFName] = useState("");
  const [fUrl, setFUrl] = useState("");
  const [fSecret, setFSecret] = useState("");
  const [fPlain, setFPlain] = useState(false);
  const [fRtpIp, setFRtpIp] = useState("");
  const [fRtpMode, setFRtpMode] = useState("udp");
  const [fStrict, setFStrict] = useState(true);
  const [fPortMin, setFPortMin] = useState("30000");
  const [fPortMax, setFPortMax] = useState("30500");
  const [fMaxStreams, setFMaxStreams] = useState("200");
  const [fWeight, setFWeight] = useState("100");
  const [fFailThreshold, setFFailThreshold] = useState("3");
  const [fZone, setFZone] = useState<string>("lan");
  const [fPlayDomain, setFPlayDomain] = useState("");
  const [fIceIp, setFIceIp] = useState("");
  const [fHookBase, setFHookBase] = useState("");
  const [fEnabled, setFEnabled] = useState(true);
  const [fMaintenance, setFMaintenance] = useState(false);
  const [fRoutes, setFRoutes] = useState<NodeRoute[]>([
    emptyRoute("wan"),
    emptyRoute("gatekeeper"),
  ]);
  const [fErr, setFErr] = useState("");

  const load = useCallback(async () => {
    try {
      const list = await mediaApi<MediaNodeRow[]>("media/nodes");
      setNodes(list);
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      setError((e as Error).message);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);
  useVisibleInterval(() => void load(), 10000);

  const allZones = useMemo(() => {
    const set = new Set<string>(PRESET_ZONES);
    for (const n of nodes ?? []) {
      if (n.network_zone) set.add(n.network_zone);
      for (const r of n.routes) {
        if (r.zone) set.add(r.zone);
      }
    }
    return Array.from(set);
  }, [nodes]);

  const stats = useMemo(() => {
    const list = nodes ?? [];
    let online = 0;
    let maintenance = 0;
    let offline = 0;
    let streams = 0;
    let bw = 0;
    let portsFree = 0;
    for (const n of list) {
      if (n.status === "online") online++;
      else if (n.status === "maintenance" || n.maintenance) maintenance++;
      else if (n.status === "offline" || n.status === "degraded") offline++;
      streams += Math.max(n.active_streams, n.local_sessions ?? 0);
      bw += n.bandwidth_kbps;
      portsFree += n.rtp_ports_free;
    }
    return {
      total: list.length,
      online,
      maintenance,
      offline,
      streams,
      bw,
      portsFree,
    };
  }, [nodes]);

  const filtered = useMemo(() => {
    if (!nodes) return null;
    const kw = q.trim().toLowerCase();
    return nodes.filter((n) => {
      const hit = (
        n.id +
        n.name +
        n.url +
        n.zlm_node_id +
        n.rtp_ip +
        n.network_zone
      )
        .toLowerCase()
        .includes(kw);
      if (!hit) return false;
      if (statusFilter !== "all" && n.status !== statusFilter) return false;
      if (
        zoneFilter !== "all" &&
        n.network_zone !== zoneFilter &&
        !n.routes.some((r) => r.zone === zoneFilter)
      )
        return false;
      return true;
    });
  }, [nodes, q, statusFilter, zoneFilter]);

  const pagedNodes = useMemo(() => {
    if (!filtered) return null;
    return filtered.slice((page - 1) * pageSize, page * pageSize);
  }, [filtered, page, pageSize]);

  function openNew() {
    setEditing(null);
    setFId("");
    setFName("");
    setFUrl("");
    setFSecret("");
    setFPlain(false);
    setFRtpIp("");
    setFRtpMode("udp");
    setFStrict(true);
    setFPortMin("30000");
    setFPortMax("30500");
    setFMaxStreams("200");
    setFWeight("100");
    setFFailThreshold("3");
    setFZone("lan");
    setFPlayDomain("");
    setFIceIp("");
    setFHookBase("");
    setFEnabled(true);
    setFMaintenance(false);
    setFRoutes([emptyRoute("wan"), emptyRoute("gatekeeper")]);
    setFErr("");
    dialog.current?.showModal();
  }

  function openEdit(n: MediaNodeRow) {
    setEditing(n);
    setFId(n.id);
    setFName(n.name);
    setFUrl(n.url);
    setFSecret("");
    setFPlain(n.allow_plain_http);
    setFRtpIp(n.rtp_ip);
    setFRtpMode(n.rtp_mode);
    setFStrict(n.strict_ssrc);
    setFPortMin(String(n.rtp_port_min));
    setFPortMax(String(n.rtp_port_max));
    setFMaxStreams(String(n.max_streams));
    setFWeight(String(n.weight));
    setFFailThreshold(String(n.fail_threshold || 3));
    setFZone(n.network_zone);
    setFPlayDomain(n.play_domain);
    setFIceIp(n.webrtc_ice_ip);
    setFHookBase(n.hook_base_url);
    setFEnabled(n.enabled);
    setFMaintenance(Boolean(n.maintenance));
    const existing = new Map(n.routes.map((r) => [r.zone, r]));
    const routeZones = Array.from(
      new Set([...PRESET_ZONES, ...n.routes.map((r) => r.zone)]),
    );
    setFRoutes(routeZones.map((z) => existing.get(z) ?? emptyRoute(z)));
    setFErr("");
    dialog.current?.showModal();
  }

  function updateDraftRoute(
    zone: string,
    field: keyof Omit<NodeRoute, "zone">,
    val: string,
  ) {
    setFRoutes((prev) =>
      prev.map((r) => (r.zone === zone ? { ...r, [field]: val } : r)),
    );
  }

  async function saveNode(e: React.FormEvent) {
    e.preventDefault();
    setFErr("");
    setBusy(true);
    try {
      const compactRoutes = fRoutes.filter(
        (r) =>
          r.sdp_ip.trim() ||
          r.play_base_url.trim() ||
          r.webrtc_ice_ip.trim() ||
          r.cascade_ip.trim(),
      );
      const payload = {
        id: fId.trim(),
        name: fName.trim(),
        url: fUrl.trim(),
        secret: fSecret.trim() || undefined,
        allow_plain_http: fPlain,
        rtp_ip: fRtpIp.trim(),
        rtp_mode: fRtpMode,
        strict_ssrc: fStrict,
        rtp_port_min: Number(fPortMin),
        rtp_port_max: Number(fPortMax),
        max_streams: Number(fMaxStreams),
        weight: Number(fWeight),
        fail_threshold: Number(fFailThreshold),
        network_zone: fZone.trim().toLowerCase(),
        play_domain: fPlayDomain.trim(),
        webrtc_ice_ip: fIceIp.trim(),
        hook_base_url: fHookBase.trim(),
        enabled: fEnabled,
        maintenance: fMaintenance,
        routes: compactRoutes,
      };
      if (editing) {
        await mediaApi(`media/nodes/${editing.id}/update`, payload);
        setNotice(`已更新媒体节点「${fName.trim()}」`);
      } else {
        await mediaApi("media/nodes", { ...payload, secret: fSecret.trim() });
        setNotice(`已添加媒体节点「${fName.trim()}」`);
      }
      dialog.current?.close();
      await load();
    } catch (err) {
      setFErr((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function probeAll() {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await mediaApi<{
        online: number;
        degraded: number;
        maintenance?: number;
        offline: number;
        evicted_sessions: number;
      }>("media/nodes/probe", {});
      setNotice(
        `全量探测完成：在线 ${res.online}，降级 ${res.degraded}，维护 ${res.maintenance ?? 0}，离线 ${res.offline}` +
          (res.evicted_sessions > 0
            ? `，已回收失联节点会话 ${res.evicted_sessions} 路`
            : ""),
      );
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function probeOne(node: MediaNodeRow) {
    setBusy(true);
    setError("");
    try {
      const res = await mediaApi<{ status: string; evicted_sessions: number }>(
        `media/nodes/${node.id}/probe`,
        {},
      );
      setNotice(
        `节点「${node.name}」探测结果：${statusMeta[res.status]?.label ?? res.status}` +
          (res.evicted_sessions
            ? `（已回收 ${res.evicted_sessions} 路孤立会话）`
            : ""),
      );
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function toggleMaintenance(node: MediaNodeRow) {
    const entering = !node.maintenance;
    if (
      !(await confirmAction({
        title: entering
          ? `将「${node.name}」切入维护模式`
          : `将「${node.name}」退出维护模式`,
        description: entering
          ? "维护模式下将停止向该节点分配新流，已有实时预览、录像与对讲会话不受影响。"
          : "退出维护后将自动探测节点状态，健康后立即恢复参与调度。",
        confirmText: entering ? "进入维护" : "退出维护",
      }))
    ) {
      return;
    }
    setBusy(true);
    setError("");
    try {
      await mediaApi(`media/nodes/${node.id}/maintenance`, {
        maintenance: entering,
      });
      if (!entering) {
        await mediaApi(`media/nodes/${node.id}/probe`, {}).catch(() => {});
      }
      setNotice(
        entering
          ? `节点「${node.name}」已进入维护模式（停止接新流，保留现有会话）`
          : `节点「${node.name}」已退出维护模式并重新探测`,
      );
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function openNodeSessions(node: MediaNodeRow) {
    setSessionsErr("");
    setSessionsData(null);
    setSessionsLoading(true);
    if (!sessionsDlg.current?.open) {
      sessionsDlg.current?.showModal();
    }
    try {
      const resp = await mediaApi<NodeSessionsResp>(
        `media/nodes/${node.id}/sessions`,
      );
      setSessionsData(resp);
    } catch (e) {
      setSessionsErr((e as Error).message);
    } finally {
      setSessionsLoading(false);
    }
  }

  async function applyBaseline(node: MediaNodeRow) {
    if (
      !(await confirmAction({
        title: `下发 ZLM 基线参数至「${node.name}」`,
        description: `将通过 setServerConfig 更新首帧等待、RTP 端口段${node.hook_base_url ? "与 Hook 回调地址" : ""}配置。`,
        confirmText: "确认下发",
      }))
    )
      return;
    setBusy(true);
    setError("");
    try {
      const res = await mediaApi<{ changed: number; hooks_configured: boolean }>(
        `media/nodes/${node.id}/apply-config`,
        {},
      );
      setNotice(
        `已向「${node.name}」下发 ZLM 配置（变更 ${res.changed} 项${res.hooks_configured ? "，已写入 6 类 Hook" : ""}）`,
      );
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function removeNode(node: MediaNodeRow) {
    if (
      !(await confirmAction({
        title: `删除媒体节点「${node.name}」`,
        description: "该节点上正在运行的实时预览、回放与对讲会话将被立即回收断开。",
        confirmText: "确认删除",
        destructive: true,
      }))
    )
      return;
    setError("");
    try {
      await mediaApi(`media/nodes/${node.id}/delete`, {});
      setNotice(`已删除节点「${node.name}」`);
      await load();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  async function previewRoute(zone: string, nodeId?: string) {
    setSimZone(zone);
    setSimErr("");
    try {
      const qs = new URLSearchParams({ zone });
      if (nodeId) qs.set("node_id", nodeId);
      setSimResult(await mediaApi<ResolvedView>("media/resolve?" + qs.toString()));
    } catch (e) {
      setSimResult(null);
      setSimErr((e as Error).message);
    }
  }

  return (
    <section className="panel" aria-label="媒体节点管理">
      <div className="px-4 py-3 border-b flex flex-wrap items-center justify-between gap-3 text-xs">
        <div className="ov-kv">
          <span>
            节点总数 <b className="mono">{stats.total}</b>
          </span>
          <span>
            在线 <b className="mono">{stats.online}</b>
          </span>
          <span>
            维护中 <b className="mono">{stats.maintenance}</b>
          </span>
          <span>
            降级/离线 <b className="mono">{stats.offline}</b>
          </span>
          <span>
            活跃源流 <b className="mono">{stats.streams}</b>
          </span>
          <span>
            汇总带宽{" "}
            <b className="mono">{(stats.bw / 1000).toFixed(2)} Mbps</b>
          </span>
          <span>
            RTP 端口余量 <b className="mono">{stats.portsFree}</b>
          </span>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-[var(--muted-foreground)]">出口路由试算：</span>
          <div className="filter-chips" role="group" aria-label="出口路由试算网域">
            {allZones.map((z) => (
              <button
                key={z}
                type="button"
                aria-pressed={simZone === z && Boolean(simResult)}
                onClick={() => void previewRoute(z)}
              >
                {formatZone(z)}
              </button>
            ))}
          </div>
        </div>
      </div>

      {(simResult || simErr) && (
        <div className="px-4 py-2 border-b text-xs flex flex-wrap items-center gap-4 bg-[color-mix(in_srgb,var(--primary)_5%,transparent)]">
          {simErr ? (
            <span className="text-[var(--destructive)]">{simErr}</span>
          ) : (
            simResult && (
              <>
                <span className="inline-flex items-center gap-1 font-medium">
                  <Compass size={13} /> 调度命中：{simResult.node_name} (
                  <span className="mono">{simResult.node_id}</span>)
                  {simResult.zone_matched === false && (
                    <span className="text-[var(--warning)]">（跨区回退）</span>
                  )}
                </span>
                <span>
                  SDP 收流 IP <b className="mono">{simResult.sdp_ip}</b>
                </span>
                <span>
                  播放域 <b className="mono">{simResult.play_base_url}</b>
                </span>
                <span>
                  WebRTC ICE{" "}
                  <b className="mono">{simResult.webrtc_ice_ip || "默认"}</b>
                </span>
                <span>
                  级联出口 <b className="mono">{simResult.cascade_ip}</b>
                </span>
              </>
            )
          )}
        </div>
      )}

      <div className="filter-bar">
        <div className="search-box">
          <Search size={15} />
          <Input
            aria-label="搜索媒体节点"
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setPage(1);
            }}
            placeholder="搜索节点名称、ID、管理地址、网络域或 RTP IP"
          />
        </div>
        <div className="filter-chips" role="group" aria-label="节点状态">
          {(
            [
              ["all", "全部"],
              ["online", "在线"],
              ["maintenance", "维护中"],
              ["degraded", "降级/告警"],
              ["offline", "离线"],
              ["disabled", "已禁用"],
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
        <Select
          aria-label="按网络域筛选"
          className="policy text-xs"
          value={zoneFilter}
          onChange={(e) => {
            setZoneFilter(e.target.value);
            setPage(1);
          }}
        >
          <option value="all">全部网络域</option>
          {allZones.map((z) => (
            <option key={z} value={z}>
              {formatZone(z)}
            </option>
          ))}
        </Select>
        <div className="flex flex-wrap gap-2 ml-auto">
          {canAdd && (
            <Button
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={() => void probeAll()}
            >
              <RefreshCw size={13} /> 全量探测
            </Button>
          )}
          {canAdd && (
            <Button size="sm" onClick={openNew}>
              <Plus size={14} /> 新增媒体节点
            </Button>
          )}
        </div>
      </div>

      {notice && (
        <div className="px-4 pt-3">
          <Banner
            variant="success"
            onDismiss={() => setNotice("")}
            className="mb-0"
          >
            {notice}
          </Banner>
        </div>
      )}
      {error && (
        <div className="px-4 pt-3">
          <Banner variant="error" onRetry={() => void load()} className="mb-0">
            {error}
            {updated && `（上次成功 ${updated}）`}
          </Banner>
        </div>
      )}

      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>节点状态与调度原因</th>
              <th>管理地址 / 网络域</th>
              <th className="num">负载 / 剩余容量</th>
              <th className="num">RTP 端口余量</th>
              <th className="num">带宽</th>
              <th>多网段路由</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {!pagedNodes ? (
              <TableSkeleton cols={7} rows={3} />
            ) : (
              pagedNodes.map((n) => {
                const st = statusMeta[n.status] ?? statusMeta.unknown;
                const used = Math.max(n.active_streams, n.local_sessions ?? 0);
                return (
                  <tr key={n.id}>
                    <td>
                      <div className="flex flex-col gap-0.5">
                        <span className="font-medium">
                          {n.name}{" "}
                          <span className="mono text-xs text-[var(--muted-foreground)]">
                            ({n.id})
                          </span>
                        </span>
                        <span className={"presence " + st.cls}>
                          {n.status === "online" ? (
                            <CircleCheck size={13} />
                          ) : n.status === "maintenance" ? (
                            <Wrench size={13} />
                          ) : n.status === "degraded" ? (
                            <AlertTriangle size={13} />
                          ) : (
                            <CircleOff size={13} />
                          )}
                          {st.label}
                          {n.consecutive_failures > 0
                            ? ` · 失败 ${n.consecutive_failures}/${n.fail_threshold}`
                            : ""}
                          {n.zlm_node_id ? ` · ${n.zlm_node_id}` : ""}
                        </span>
                        <small className="text-[var(--muted-foreground)]">
                          {n.last_error || n.scheduling_reason || "—"}
                        </small>
                      </div>
                    </td>
                    <td className="text-xs">
                      <div className="mono">{n.url}</div>
                      <div className="text-[var(--muted-foreground)]">
                        区域 {formatZone(n.network_zone)} · 权重{" "}
                        <span className="mono">{n.weight}</span> · 离线阈值{" "}
                        <span className="mono">{n.fail_threshold || 3}</span>
                      </div>
                    </td>
                    <td className="num text-xs">
                      <div className="mono">
                        {used} / {n.max_streams}
                      </div>
                      <small className="mono text-[var(--muted-foreground)]">
                        余 {n.remaining_capacity ?? Math.max(0, n.max_streams - used)}
                        {n.reserved_slots > 0 ? ` · 预占 ${n.reserved_slots}` : ""}
                      </small>
                    </td>
                    <td className="num text-xs mono">
                      {n.rtp_ports_free} / {n.rtp_ports_total}
                    </td>
                    <td className="num text-xs mono">
                      {(n.bandwidth_kbps / 1000).toFixed(2)} Mbps
                    </td>
                    <td className="text-xs">
                      <div className="flex flex-wrap gap-1">
                        <span className="session-tag">
                          {formatZone(n.network_zone)}
                        </span>
                        {n.routes.map((r) => (
                          <span
                            key={r.zone}
                            className="session-tag inline-flex items-center gap-1"
                          >
                            <Network size={10} />
                            {formatZone(r.zone)}
                          </span>
                        ))}
                      </div>
                    </td>
                    <td>
                      <div className="ov-row-actions">
                        <Button
                          size="sm"
                          variant="outline"
                          onClick={() => void openNodeSessions(n)}
                        >
                          <Layers size={13} /> 会话
                        </Button>
                        {canAdd && (
                          <>
                            <Button
                              size="sm"
                              variant="outline"
                              disabled={busy}
                              onClick={() => void probeOne(n)}
                            >
                              <Activity size={13} /> 探测
                            </Button>
                            <Button
                              size="sm"
                              variant="outline"
                              disabled={busy || !n.enabled}
                              onClick={() => void toggleMaintenance(n)}
                            >
                              <Wrench size={13} />
                              {n.maintenance ? "退出维护" : "维护"}
                            </Button>
                            <Button
                              size="sm"
                              variant="outline"
                              disabled={busy || !n.enabled}
                              onClick={() => void applyBaseline(n)}
                            >
                              <Sliders size={13} /> 下发基线
                            </Button>
                            <Button
                              size="sm"
                              variant="outline"
                              onClick={() => openEdit(n)}
                            >
                              <Pencil size={13} /> 编辑
                            </Button>
                            <Button
                              size="sm"
                              variant="outline"
                              aria-label={`删除 ${n.name}`}
                              onClick={() => void removeNode(n)}
                            >
                              <Trash2 size={13} />
                            </Button>
                          </>
                        )}
                      </div>
                    </td>
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
        {filtered?.length === 0 && (
          <EmptyState
            compact
            icon={<Server size={20} />}
            title={
              nodes?.length
                ? "未找到匹配的媒体节点"
                : "尚未登记 ZLMediaKit 媒体节点"
            }
            description={
              nodes?.length
                ? "请尝试调整状态或网络域筛选条件。"
                : "可点击下方按钮添加节点；若本地存在 data/zlm.json，服务重启时会自动迁移入库。"
            }
            action={
              nodes?.length ? (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    setQ("");
                    setStatusFilter("all");
                    setZoneFilter("all");
                  }}
                >
                  清空筛选
                </Button>
              ) : canAdd ? (
                <Button size="sm" onClick={openNew}>
                  新增第一台媒体节点
                </Button>
              ) : undefined
            }
          />
        )}
      </div>

      <PaginationBar
        total={filtered?.length ?? null}
        unit="台媒体节点"
        page={page}
        pageSize={pageSize}
        onPageChange={setPage}
        onPageSizeChange={(sz) => {
          setPageSize(sz);
          setPage(1);
        }}
        extra={
          nodes && filtered && nodes.length !== filtered.length
            ? `（全部 ${nodes.length} 台${updated ? ` · 上次更新 ${updated}` : ""}）`
            : updated
              ? `· 上次更新 ${updated}`
              : undefined
        }
      />

      <dialog
        ref={sessionsDlg}
        aria-label="节点运行业务会话"
        style={{ maxWidth: 740, width: "94vw", padding: 0 }}
        onClick={(e) => {
          if (e.target === sessionsDlg.current) sessionsDlg.current?.close();
        }}
      >
        <div className="drawer-head">
          <div>
            <h1>
              节点运行会话
              {sessionsData ? ` · ${sessionsData.node_name}` : ""}
            </h1>
            <small>
              实时汇总该节点上的实时预览、云端录像、设备回放/下载、语音对讲与推拉流会话。
            </small>
          </div>
          <div className="flex items-center gap-2">
            {sessionsData && (
              <Button
                size="sm"
                variant="outline"
                disabled={sessionsLoading}
                onClick={() => {
                  const target = nodes?.find(
                    (n) => n.id === sessionsData.node_id,
                  );
                  if (target) void openNodeSessions(target);
                }}
              >
                <RefreshCw size={13} /> 刷新
              </Button>
            )}
            <button
              type="button"
              className="icon-btn"
              aria-label="关闭会话窗口"
              onClick={() => sessionsDlg.current?.close()}
            >
              <X size={16} />
            </button>
          </div>
        </div>
        <div className="p-4 flex flex-col gap-3">
          {sessionsErr && (
            <p className="drawer-err" role="alert">
              {sessionsErr}
            </p>
          )}
          {sessionsLoading && (
            <p className="text-xs text-[var(--muted-foreground)]">
              正在查询节点实时业务会话…
            </p>
          )}
          {sessionsData && (
            <>
              <div className="ov-kv text-xs">
                <span>
                  总会话 <b className="mono">{sessionsData.total}</b>
                </span>
                <span>
                  容量预占 <b className="mono">{sessionsData.reserved_slots}</b>
                </span>
                {Object.entries(sessionsData.counts_by_kind).map(([k, v]) => (
                  <span key={k}>
                    {sessionKindLabels[k] ?? k} <b className="mono">{v}</b>
                  </span>
                ))}
              </div>
              {sessionsData.sessions.length === 0 ? (
                <EmptyState
                  compact
                  icon={<Layers size={18} />}
                  title="当前节点暂无运行中的业务会话"
                  description="适合执行维护切换或配置调整。"
                />
              ) : (
                <div className="scroll" style={{ maxHeight: 360 }}>
                  <table>
                    <thead>
                      <tr>
                        <th>业务类型</th>
                        <th>流标识 / 通道</th>
                        <th>状态 / 详情</th>
                      </tr>
                    </thead>
                    <tbody>
                      {sessionsData.sessions.map((s, idx) => (
                        <tr key={`${s.kind}-${s.stream_id ?? idx}-${idx}`}>
                          <td>
                            <span className="session-tag">
                              {sessionKindLabels[s.kind] ?? s.kind}
                            </span>
                          </td>
                          <td className="mono text-xs">
                            <div>{s.stream_id || "—"}</div>
                            <small className="text-[var(--muted-foreground)]">
                              {s.channel_id || s.name || "—"}
                            </small>
                          </td>
                          <td className="text-xs text-[var(--muted-foreground)]">
                            {s.phase || s.status || "running"}
                            {s.profile ? ` · ${s.profile}` : ""}
                            {s.viewers !== undefined
                              ? ` · 观看 ${s.viewers}`
                              : ""}
                            {s.account ? ` · ${s.account}` : ""}
                            {s.mode ? ` · ${s.mode}` : ""}
                            {s.pinned && s.pinned.length > 0
                              ? ` · 保活(${s.pinned.length})`
                              : ""}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </>
          )}
        </div>
      </dialog>

      <dialog
        ref={dialog}
        aria-label="媒体节点配置"
        style={{ maxWidth: 680, width: "92vw" }}
      >
        <form onSubmit={saveNode}>
          <div className="row">
            <h1>{editing ? `编辑媒体节点 · ${editing.id}` : "新增媒体节点"}</h1>
            <button
              type="button"
              aria-label="关闭"
              onClick={() => dialog.current?.close()}
            >
              <X />
            </button>
          </div>
          <datalist id="wvp-zone-presets">
            {allZones.map((z) => (
              <option key={z} value={z}>
                {formatZone(z)}
              </option>
            ))}
          </datalist>
          <div className="grid grid-cols-2 gap-3 mt-2">
            {!editing && (
              <label>
                节点 ID（留空自动生成）
                <Input
                  maxLength={48}
                  value={fId}
                  onChange={(e) => setFId(e.target.value)}
                  placeholder="例如 zlm-zone-a"
                />
              </label>
            )}
            <label>
              节点名称
              <Input
                required
                maxLength={80}
                value={fName}
                onChange={(e) => setFName(e.target.value)}
                placeholder="例如 A区主力 ZLM"
              />
            </label>
            <label>
              管理接口地址
              <Input
                required
                value={fUrl}
                onChange={(e) => setFUrl(e.target.value)}
                placeholder="https://10.0.0.10:5443 或 http://127.0.0.1:8080"
              />
            </label>
            <label>
              ZLM API 密钥{editing ? "（留空保留原密钥）" : ""}
              <Input
                required={!editing}
                type="password"
                value={fSecret}
                onChange={(e) => setFSecret(e.target.value)}
                placeholder={editing ? "••••••••" : "输入 api.secret"}
              />
            </label>
            <label>
              默认 SDP 收流 IPv4
              <Input
                value={fRtpIp}
                onChange={(e) => setFRtpIp(e.target.value)}
                placeholder="留空则取管理地址主机 IP"
              />
            </label>
            <label>
              所属网络域（支持自定义如 zone-a）
              <Input
                required
                list="wvp-zone-presets"
                className="mono"
                maxLength={32}
                value={fZone}
                onChange={(e) => setFZone(e.target.value)}
                placeholder="lan / wan / vpn / gatekeeper / zone-a"
              />
            </label>
            <label>
              默认播放基址（可选）
              <Input
                value={fPlayDomain}
                onChange={(e) => setFPlayDomain(e.target.value)}
                placeholder="https://media.example.com:8443"
              />
            </label>
            <label>
              WebRTC ICE 外网 IP（可选）
              <Input
                value={fIceIp}
                onChange={(e) => setFIceIp(e.target.value)}
                placeholder="例如 203.0.113.10"
              />
            </label>
            <label>
              Hook 回调基址（一键下发基线用）
              <Input
                value={fHookBase}
                onChange={(e) => setFHookBase(e.target.value)}
                placeholder="例如 http://127.0.0.1:18080"
              />
            </label>
            <label>
              默认 RTP 传输模式
              <Select
                className="policy w-full"
                value={fRtpMode}
                onChange={(e) => setFRtpMode(e.target.value)}
              >
                <option value="udp">UDP</option>
                <option value="tcp_passive">TCP 被动</option>
                <option value="tcp_active">TCP 主动</option>
              </Select>
            </label>
          </div>

          <div className="grid grid-cols-5 gap-2 mt-2">
            <label>
              RTP 起始端口
              <Input
                type="number"
                min={1024}
                max={65535}
                value={fPortMin}
                onChange={(e) => setFPortMin(e.target.value)}
              />
            </label>
            <label>
              RTP 结束端口
              <Input
                type="number"
                min={1024}
                max={65535}
                value={fPortMax}
                onChange={(e) => setFPortMax(e.target.value)}
              />
            </label>
            <label>
              流容量上限
              <Input
                type="number"
                min={1}
                max={10000}
                value={fMaxStreams}
                onChange={(e) => setFMaxStreams(e.target.value)}
              />
            </label>
            <label>
              调度权重
              <Input
                type="number"
                min={1}
                max={1000}
                value={fWeight}
                onChange={(e) => setFWeight(e.target.value)}
              />
            </label>
            <label>
              连续失败阈值
              <Input
                type="number"
                min={1}
                max={10}
                value={fFailThreshold}
                onChange={(e) => setFFailThreshold(e.target.value)}
              />
            </label>
          </div>

          <div className="flex flex-wrap gap-4 mt-3 text-xs">
            <label className="flex items-center gap-1.5">
              <input
                type="checkbox"
                checked={fEnabled}
                onChange={(e) => setFEnabled(e.target.checked)}
              />
              启用节点参与调度
            </label>
            <label className="flex items-center gap-1.5">
              <input
                type="checkbox"
                checked={fMaintenance}
                onChange={(e) => setFMaintenance(e.target.checked)}
              />
              维护模式（保留现有会话，不接新流）
            </label>
            <label className="flex items-center gap-1.5">
              <input
                type="checkbox"
                checked={fPlain}
                onChange={(e) => setFPlain(e.target.checked)}
              />
              允许 HTTP 明文调用
            </label>
            <label className="flex items-center gap-1.5">
              <input
                type="checkbox"
                checked={fStrict}
                onChange={(e) => setFStrict(e.target.checked)}
              />
              严格 SSRC 校验
            </label>
          </div>

          <fieldset className="mt-4 p-3 rounded border">
            <legend className="text-xs font-medium px-1">
              多网段出口路由覆盖（按网络域动态改写 SDP / 播放域 / ICE / 级联 IP）
            </legend>
            <div className="flex flex-col gap-2 mt-1">
              {fRoutes.map((r) => (
                <div
                  key={r.zone}
                  className="grid grid-cols-5 gap-2 items-center text-xs"
                >
                  <span className="font-medium">{formatZone(r.zone)}</span>
                  <Input
                    placeholder="SDP IP"
                    value={r.sdp_ip}
                    onChange={(e) =>
                      updateDraftRoute(r.zone, "sdp_ip", e.target.value)
                    }
                  />
                  <Input
                    placeholder="播放域名 https://..."
                    value={r.play_base_url}
                    onChange={(e) =>
                      updateDraftRoute(r.zone, "play_base_url", e.target.value)
                    }
                  />
                  <Input
                    placeholder="WebRTC ICE IP"
                    value={r.webrtc_ice_ip}
                    onChange={(e) =>
                      updateDraftRoute(r.zone, "webrtc_ice_ip", e.target.value)
                    }
                  />
                  <Input
                    placeholder="级联出口 IP"
                    value={r.cascade_ip}
                    onChange={(e) =>
                      updateDraftRoute(r.zone, "cascade_ip", e.target.value)
                    }
                  />
                </div>
              ))}
            </div>
          </fieldset>

          {fErr && <p role="alert">{fErr}</p>}
          <Button disabled={busy} className="mt-5 w-full">
            {busy ? "保存中…" : "保存媒体节点"}
          </Button>
        </form>
      </dialog>
    </section>
  );
}
