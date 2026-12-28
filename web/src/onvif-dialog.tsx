import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  BookmarkPlus,
  CheckCircle2,
  Clock,
  Pencil,
  Play,
  Radar,
  RefreshCw,
  RotateCcw,
  Search,
  Trash2,
  X,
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
import { confirmAction } from "@/components/ui/confirm-dialog";
import type { Channel } from "./catalog";

type Discovered = {
  endpoint_uuid: string;
  xaddrs: string[];
  scopes: string[];
  name: string;
  hardware: string;
  already_enrolled?: boolean;
  existing_device_id?: string | null;
  existing_name?: string | null;
};

type OnvifRelay = {
  id: string;
  name: string;
  target: string;
  network_zone: string;
  note: string;
};

type OnvifProfile = {
  id: string;
  channel_id: string;
  profile_token: string;
  name: string;
  rtsp_uri: string;
  width: number;
  height: number;
  encoding: string;
};

type OnvifDevice = {
  id: string;
  name: string;
  xaddr: string;
  username: string;
  manufacturer: string;
  model: string;
  firmware: string;
  gb_device_id: string;
  network_zone?: string;
  status: string;
  profiles: OnvifProfile[];
};

type DiagStage = {
  ok: boolean;
  skipped?: boolean;
  detail: string;
  node_id?: string;
  node_name?: string;
  zone_matched?: boolean;
  latency_ms?: number;
  video_codec?: string;
  width?: number;
  height?: number;
  browser_hint?: string;
};

type DiagResult = {
  ok: boolean;
  xaddr: string;
  network_zone: string;
  stages: {
    discovery: DiagStage;
    auth: DiagStage;
    media_route: DiagStage;
    rtsp_pull: DiagStage;
  };
};

type BatchEnrollResult = {
  total: number;
  enrolled: number;
  duplicate: number;
  failed: number;
  results: Array<{
    xaddr: string;
    ok: boolean;
    status: "enrolled" | "duplicate" | "failed";
    name?: string;
    error?: string;
  }>;
};

const PRESET_ZONES = ["lan", "wan", "vpn", "gatekeeper"];
const ZONE_LABELS: Record<string, string> = {
  lan: "内网 LAN",
  wan: "公网 WAN",
  vpn: "专网 VPN",
  gatekeeper: "网闸出口",
};

function zoneLabel(z?: string) {
  const k = z || "lan";
  return ZONE_LABELS[k] ?? k;
}

function DiagCard({ diag }: { diag: DiagResult }) {
  const rows: Array<[string, DiagStage]> = [
    ["1. 发现可达性", diag.stages.discovery],
    ["2. ONVIF 登录与取流", diag.stages.auth],
    ["3. 媒体节点区域路由", diag.stages.media_route],
    ["4. ZLM RTSP 拉流与出图", diag.stages.rtsp_pull],
  ];
  return (
    <div className="p-3 rounded border text-xs flex flex-col gap-1.5 bg-[color-mix(in_srgb,var(--primary)_4%,transparent)]">
      <div className="flex items-center justify-between font-medium">
        <span>
          连通性诊断 · <span className="mono">{zoneLabel(diag.network_zone)}</span>
        </span>
        <span
          className={
            diag.ok
              ? "text-[var(--success)]"
              : "text-[var(--destructive)]"
          }
        >
          {diag.ok ? "全部通过" : "存在阻塞项"}
        </span>
      </div>
      {rows.map(([title, st]) => (
        <div key={title} className="flex items-start gap-2">
          {st.skipped ? (
            <Clock
              size={13}
              className="mt-0.5 shrink-0 text-[var(--muted-foreground)]"
            />
          ) : st.ok ? (
            <CheckCircle2
              size={13}
              className="mt-0.5 shrink-0 text-[var(--success)]"
            />
          ) : (
            <XCircle
              size={13}
              className="mt-0.5 shrink-0 text-[var(--destructive)]"
            />
          )}
          <div className="min-w-0">
            <span className="font-medium">{title}：</span>
            <span className="text-[var(--muted-foreground)]">{st.detail}</span>
            {st.video_codec && (
              <span className="mono ml-1.5">
                [{st.video_codec}
                {st.width ? ` ${st.width}×${st.height}` : ""}]
              </span>
            )}
            {st.browser_hint && (
              <div className="text-[var(--muted-foreground)]">
                {st.browser_hint}
              </div>
            )}
          </div>
        </div>
      ))}
    </div>
  );
}

export function OnvifDiscoverDialog({
  open,
  onClose,
  onEnrolled,
}: {
  open: boolean;
  onClose: () => void;
  onEnrolled: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [scanning, setScanning] = useState(false);
  const [target, setTarget] = useState("");
  const [relayId, setRelayId] = useState("");
  const [relays, setRelays] = useState<OnvifRelay[]>([]);
  const [relayName, setRelayName] = useState("");
  const [showSaveRelay, setShowSaveRelay] = useState(false);
  const [zoneChoices, setZoneChoices] = useState<string[]>(PRESET_ZONES);
  const [networkZone, setNetworkZone] = useState("lan");

  const scanRequest = useRef<AbortController | null>(null);
  const [found, setFound] = useState<Discovered[]>([]);
  const [selectedXaddrs, setSelectedXaddrs] = useState<Set<string>>(new Set());
  const [xaddr, setXaddr] = useState("");
  const [name, setName] = useState("");
  const [username, setUsername] = useState("admin");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [batchBusy, setBatchBusy] = useState(false);
  const [batchResult, setBatchResult] = useState<BatchEnrollResult | null>(
    null,
  );
  const [diagBusy, setDiagBusy] = useState(false);
  const [diag, setDiag] = useState<DiagResult | null>(null);
  const [msg, setMsg] = useState("");
  const [err, setErr] = useState("");

  const loadMeta = useCallback(async () => {
    try {
      const [relRes, nodesRes] = await Promise.all([
        fetch("/api/v1/onvif/relays"),
        fetch("/api/v1/media/nodes"),
      ]);
      if (relRes.ok) {
        const list = (await relRes.json()) as OnvifRelay[];
        setRelays(list);
      }
      if (nodesRes.ok) {
        const nodes = (await nodesRes.json()) as Array<{
          network_zone?: string;
          routes?: Array<{ zone: string }>;
        }>;
        const set = new Set<string>(PRESET_ZONES);
        for (const n of nodes) {
          if (n.network_zone) set.add(n.network_zone);
          for (const r of n.routes ?? []) {
            if (r.zone) set.add(r.zone);
          }
        }
        setZoneChoices(Array.from(set));
      }
    } catch {
      // ignore metadata load error
    }
  }, []);

  useEffect(() => {
    const d = ref.current;
    if (!d) return;
    if (open) {
      setErr("");
      setMsg("");
      setDiag(null);
      setBatchResult(null);
      void loadMeta();
      if (!d.open) d.showModal();
    } else if (d.open) {
      d.close();
    }
    return () => scanRequest.current?.abort();
  }, [open, loadMeta]);

  async function saveCurrentRelay() {
    setErr("");
    setMsg("");
    const addr = target.trim();
    const rname = relayName.trim() || `${networkZone} 发现代理`;
    if (!addr) {
      setErr("请先填写远端代理 IP:端口，再保存代理。");
      return;
    }
    try {
      const res = await fetch("/api/v1/onvif/relays", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          name: rname,
          target: addr,
          network_zone: networkZone.trim().toLowerCase() || "lan",
        }),
      });
      if (!res.ok) {
        throw Error(
          res.status === 409
            ? "该代理地址已保存"
            : "保存失败，请检查代理地址与网络域格式",
        );
      }
      setRelayName("");
      setShowSaveRelay(false);
      setMsg(`已保存发现代理「${rname}」`);
      await loadMeta();
    } catch (e) {
      setErr((e as Error).message);
    }
  }

  async function deleteRelay(id: string) {
    try {
      const res = await fetch(`/api/v1/onvif/relays/${id}/delete`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: "{}",
      });
      if (res.ok) {
        if (relayId === id) setRelayId("");
        await loadMeta();
      }
    } catch {
      // ignore
    }
  }

  async function scan() {
    setErr("");
    setMsg("");
    setFound([]);
    setSelectedXaddrs(new Set());
    setBatchResult(null);
    const address = target.trim();
    const [ip, port = "3702", extra] = address.split(":");
    const octets = ip.split(".");
    if (
      !relayId &&
      address &&
      (extra !== undefined ||
        octets.length !== 4 ||
        octets.some((v) => !/^(0|[1-9]\d{0,2})$/.test(v) || Number(v) > 255) ||
        Number(octets[0]) === 0 ||
        Number(octets[0]) >= 224 ||
        !/^[1-9]\d{0,4}$/.test(port) ||
        Number(port) > 65535)
    ) {
      setErr("请输入单个 IPv4 地址或 IPv4:端口，例如 192.168.50.2:13702。");
      return;
    }
    const controller = new AbortController();
    scanRequest.current = controller;
    setScanning(true);
    try {
      const body = relayId
        ? { relay_id: relayId, timeout_ms: 3000 }
        : address
          ? {
              target: `${ip}:${port}`,
              network_zone: networkZone.trim().toLowerCase() || "lan",
              timeout_ms: 3000,
            }
          : {
              network_zone: networkZone.trim().toLowerCase() || "lan",
              timeout_ms: 1200,
            };
      const res = await fetch("/api/v1/onvif/discover", {
        method: "POST",
        signal: controller.signal,
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      if (res.status === 403) throw Error("当前账号没有设备接入权限。");
      if (!res.ok) throw Error("WS-Discovery 扫描失败");
      const data = (await res.json()) as {
        devices: Discovered[];
        network_zone?: string;
      };
      if (data.network_zone) setNetworkZone(data.network_zone);
      const list = data.devices || [];
      setFound(list);
      const dupCount = list.filter((d) => d.already_enrolled).length;
      setMsg(
        list.length === 0
          ? address || relayId
            ? "未收到响应。请检查跨网段路由和 UDP 端口。设备不支持单播时，请使用远端发现代理或填写下方服务地址。"
            : "本地未发现设备。跨网段可选择已保存代理或填写代理地址。"
          : `发现 ${list.length} 台摄像机（其中 ${dupCount} 台已接入，可勾选未接入设备批量接入，或点击行单独接入）。`,
      );
    } catch (e) {
      if (!controller.signal.aborted) setErr((e as Error).message);
    } finally {
      if (scanRequest.current === controller) setScanning(false);
    }
  }

  async function runDiagnose() {
    if (!xaddr.trim()) {
      setErr("请先填写或点选一台摄像机的 XAddr 再诊断。");
      return;
    }
    setDiagBusy(true);
    setErr("");
    setDiag(null);
    try {
      const res = await fetch("/api/v1/onvif/diagnose", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          xaddr: xaddr.trim(),
          username: username.trim(),
          password,
          network_zone: networkZone.trim().toLowerCase() || "lan",
          relay_id: relayId || undefined,
          target: !relayId && target.trim() ? target.trim() : undefined,
        }),
      });
      if (!res.ok) throw Error("诊断调用失败，请检查 XAddr 与网络域格式");
      setDiag((await res.json()) as DiagResult);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setDiagBusy(false);
    }
  }

  async function batchEnrollSelected() {
    const items = found
      .filter((d) => d.xaddrs[0] && selectedXaddrs.has(d.xaddrs[0]))
      .map((d) => ({ xaddr: d.xaddrs[0], name: d.name || "" }));
    if (items.length === 0) return;
    setBatchBusy(true);
    setErr("");
    setBatchResult(null);
    try {
      const res = await fetch("/api/v1/onvif/devices/batch-enroll", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          default_username: username.trim(),
          default_password: password,
          default_network_zone: networkZone.trim().toLowerCase() || "lan",
          items,
        }),
      });
      if (!res.ok) throw Error("批量接入请求失败");
      const data = (await res.json()) as BatchEnrollResult;
      setBatchResult(data);
      setMsg(
        `批量接入完成：成功 ${data.enrolled} 台，跳过重复 ${data.duplicate} 台，失败 ${data.failed} 台。`,
      );
      if (data.enrolled > 0) {
        setSelectedXaddrs(new Set());
        onEnrolled();
      }
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBatchBusy(false);
    }
  }

  async function enroll(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setErr("");
    setMsg("");
    try {
      const res = await fetch("/api/v1/onvif/devices", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          xaddr: xaddr.trim(),
          name: name.trim(),
          username: username.trim(),
          password,
          network_zone: networkZone.trim().toLowerCase() || "lan",
        }),
      });
      if (!res.ok) {
        const body = (await res.json().catch(() => null)) as {
          error?: string;
        } | null;
        throw Error(
          body?.error ||
            (res.status === 409
              ? "该 ONVIF 服务地址已接入"
              : res.status === 502
                ? "连接摄像机 ONVIF SOAP 服务失败，请检查地址与凭据"
                : res.status === 400
                  ? "请输入有效的 http/https ONVIF XAddr 与网络域"
                  : "接入失败"),
        );
      }
      setPassword("");
      setXaddr("");
      setName("");
      onEnrolled();
      onClose();
    } catch (ex) {
      setErr((ex as Error).message);
    } finally {
      setBusy(false);
    }
  }

  const selectableCount = found.filter(
    (d) => d.xaddrs[0] && !d.already_enrolled,
  ).length;

  return (
    <dialog
      ref={ref}
      style={{ width: "min(96vw, 720px)", padding: 0 }}
      aria-labelledby="onvif-dlg-title"
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        if (e.target === ref.current) onClose();
      }}
    >
      <div className="drawer-head">
        <div>
          <h1 id="onvif-dlg-title">ONVIF 多网段发现、诊断与接入</h1>
          <small>
            按网络区域绑定 ZLM 节点拉流；支持保存远端发现代理、重复识别、批量接入与四段式诊断。
          </small>
        </div>
        <button
          type="button"
          className="icon-btn"
          aria-label="关闭弹窗"
          onClick={onClose}
        >
          <X size={16} />
        </button>
      </div>
      <datalist id="wvp-onvif-zones">
        {zoneChoices.map((z) => (
          <option key={z} value={z}>
            {zoneLabel(z)}
          </option>
        ))}
      </datalist>
      <div className="p-4 flex flex-col gap-3">
        {relays.length > 0 && (
          <div className="flex flex-col gap-1">
            <span className="text-xs text-[var(--muted-foreground)]">
              已保存的远端发现代理（点击自动切换目标与所属网络域）：
            </span>
            <div className="flex flex-wrap gap-1.5">
              {relays.map((r) => (
                <span
                  key={r.id}
                  className="inline-flex items-center gap-1 text-xs rounded border px-2 py-0.5"
                >
                  <button
                    type="button"
                    className="font-medium hover:underline"
                    onClick={() => {
                      setRelayId(r.id);
                      setTarget(r.target);
                      setNetworkZone(r.network_zone);
                      setFound([]);
                    }}
                  >
                    {r.name} ({zoneLabel(r.network_zone)} ·{" "}
                    <span className="mono">{r.target}</span>)
                  </button>
                  <button
                    type="button"
                    aria-label={`删除代理 ${r.name}`}
                    className="text-[var(--muted-foreground)] hover:text-[var(--destructive)]"
                    onClick={() => void deleteRelay(r.id)}
                  >
                    <X size={12} />
                  </button>
                </span>
              ))}
            </div>
          </div>
        )}

        <form
          className="flex flex-col gap-1.5"
          onSubmit={(e) => {
            e.preventDefault();
            if (!scanning) void scan();
          }}
        >
          <label htmlFor="onvif-target" className="text-xs">
            发现目标（可选）与目标网络区域
          </label>
          <div className="flex flex-wrap items-center gap-2">
            <Input
              id="onvif-target"
              className="mono min-w-0 flex-1 basis-44"
              value={target}
              disabled={scanning}
              maxLength={21}
              aria-describedby="onvif-hint"
              placeholder="设备 IP 或代理 IP:端口"
              onChange={(e) => {
                setTarget(e.target.value);
                setRelayId("");
                setFound([]);
                setErr("");
                setMsg("");
              }}
            />
            <Input
              aria-label="目标网络区域"
              list="wvp-onvif-zones"
              className="mono w-32"
              maxLength={32}
              value={networkZone}
              placeholder="zone-a"
              onChange={(e) => setNetworkZone(e.target.value)}
            />
            <Button
              type="submit"
              size="sm"
              variant="outline"
              disabled={scanning}
            >
              <Radar size={14} />
              {scanning
                ? "发现中…"
                : target.trim() || relayId
                  ? "定向/代理发现"
                  : "本地发现"}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() => setShowSaveRelay((v) => !v)}
            >
              <BookmarkPlus size={14} />
              保存代理
            </Button>
          </div>
          {showSaveRelay && (
            <div className="flex items-center gap-2 mt-1">
              <Input
                className="flex-1"
                placeholder="代理名称，例如：B区机房代理"
                value={relayName}
                onChange={(e) => setRelayName(e.target.value)}
              />
              <Button
                type="button"
                size="sm"
                onClick={() => void saveCurrentRelay()}
              >
                确认保存
              </Button>
            </div>
          )}
          <small id="onvif-hint" className="text-muted-foreground">
            留空使用本地组播；跨网段填远端代理地址（如 192.168.50.2:13702）并设置所属网络域（如 lan、zone-a），拉流时优先选择同区域 ZLM。
          </small>
        </form>

        {err && (
          <p className="drawer-err" role="alert">
            {err}
          </p>
        )}
        {msg && (
          <p className="drawer-note" role="status">
            {msg}
          </p>
        )}

        {found.length > 0 && (
          <div className="flex flex-col gap-2">
            <div className="flex items-center justify-between text-xs">
              <span className="text-[var(--muted-foreground)]">
                可勾选未接入设备批量使用下方账号/密码与网络域接入
              </span>
              <div className="flex items-center gap-2">
                {selectableCount > 0 && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() => {
                      const next = new Set<string>();
                      for (const d of found) {
                        if (d.xaddrs[0] && !d.already_enrolled) {
                          next.add(d.xaddrs[0]);
                        }
                      }
                      setSelectedXaddrs(next);
                    }}
                  >
                    全选未接入 ({selectableCount})
                  </Button>
                )}
                {selectedXaddrs.size > 0 && (
                  <Button
                    type="button"
                    size="sm"
                    disabled={batchBusy}
                    onClick={() => void batchEnrollSelected()}
                  >
                    {batchBusy
                      ? "批量接入中…"
                      : `批量接入所选 (${selectedXaddrs.size})`}
                  </Button>
                )}
              </div>
            </div>
            <div className="scroll" style={{ maxHeight: 170 }}>
              <table style={{ tableLayout: "fixed", width: "100%", minWidth: 0 }}>
                <thead>
                  <tr>
                    <th style={{ width: 32 }} />
                    <th>设备名称 / 型号</th>
                    <th>服务地址</th>
                    <th style={{ width: 76 }}>状态</th>
                  </tr>
                </thead>
                <tbody>
                  {found.map((d, i) => {
                    const xa = d.xaddrs[0] || "";
                    const checked = xa !== "" && selectedXaddrs.has(xa);
                    return (
                      <tr
                        key={`${d.endpoint_uuid}-${i}`}
                        style={{ cursor: "pointer" }}
                        onClick={() => {
                          if (xa) setXaddr(xa);
                          if (d.name) setName(d.name);
                        }}
                      >
                        <td onClick={(e) => e.stopPropagation()}>
                          <input
                            type="checkbox"
                            disabled={!xa || Boolean(d.already_enrolled)}
                            checked={checked}
                            aria-label={`选择 ${d.name || xa}`}
                            onChange={(e) => {
                              setSelectedXaddrs((prev) => {
                                const next = new Set(prev);
                                if (e.target.checked) next.add(xa);
                                else next.delete(xa);
                                return next;
                              });
                            }}
                          />
                        </td>
                        <td
                          style={{
                            whiteSpace: "normal",
                            overflowWrap: "anywhere",
                          }}
                        >
                          {d.name || "—"}
                          <small className="mono block text-muted-foreground">
                            {d.hardware || "—"}
                          </small>
                        </td>
                        <td
                          className="mono text-xs"
                          style={{
                            whiteSpace: "normal",
                            overflowWrap: "anywhere",
                          }}
                        >
                          {xa || "—"}
                        </td>
                        <td className="text-xs">
                          {d.already_enrolled ? (
                            <span className="session-tag">已接入</span>
                          ) : (
                            <span className="text-[var(--primary)]">可接入</span>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          </div>
        )}

        {batchResult && (
          <div className="p-2.5 rounded border text-xs flex flex-col gap-1">
            <div className="font-medium">
              批量接入明细（共 {batchResult.total}：成功 {batchResult.enrolled} ·
              重复 {batchResult.duplicate} · 失败 {batchResult.failed}）
            </div>
            {batchResult.results.map((r, i) => (
              <div key={`${r.xaddr}-${i}`} className="mono">
                {r.status === "enrolled"
                  ? "✓"
                  : r.status === "duplicate"
                    ? "↷"
                    : "✕"}{" "}
                {r.xaddr}
                {r.error ? ` — ${r.error}` : ""}
              </div>
            ))}
          </div>
        )}

        <form className="flex flex-col gap-3" onSubmit={(e) => void enroll(e)}>
          <div className="grid grid-cols-3 gap-2">
            <label className="flex flex-col gap-1 text-xs col-span-2">
              ONVIF 服务地址 (XAddr)
              <Input
                required
                className="mono"
                placeholder="http://192.168.1.50/onvif/device_service"
                value={xaddr}
                onChange={(e) => setXaddr(e.target.value)}
              />
            </label>
            <label className="flex flex-col gap-1 text-xs">
              所属网络区域
              <Input
                required
                list="wvp-onvif-zones"
                className="mono"
                maxLength={32}
                value={networkZone}
                placeholder="lan / zone-a"
                onChange={(e) => setNetworkZone(e.target.value)}
              />
            </label>
          </div>
          <label className="flex flex-col gap-1 text-xs">
            设备名称（留空自动读取厂商型号）
            <Input
              maxLength={80}
              placeholder="例如：B区东门球机"
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </label>
          <div className="grid grid-cols-2 gap-2">
            <label className="flex flex-col gap-1 text-xs">
              用户名
              <Input
                value={username}
                onChange={(e) => setUsername(e.target.value)}
              />
            </label>
            <label className="flex flex-col gap-1 text-xs">
              密码（仅用于鉴权，不回显）
              <Input
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
            </label>
          </div>
          {diag && <DiagCard diag={diag} />}
          <small className="text-muted-foreground">
            海康/大华摄像机需先在设备 Web 端「网络 → 高级配置 → 集成协议」中启用 ONVIF 并填写独立 ONVIF 账户与密码。
          </small>
          <div className="flex flex-wrap justify-end gap-2">
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={diagBusy || !xaddr.trim()}
              onClick={() => void runDiagnose()}
            >
              <Activity size={13} />
              {diagBusy ? "诊断中…" : "分步连通性诊断"}
            </Button>
            <Button type="button" variant="outline" size="sm" onClick={onClose}>
              取消
            </Button>
            <Button type="submit" size="sm" disabled={busy || !xaddr.trim()}>
              {busy ? "探测并接入中…" : "连接并接入"}
            </Button>
          </div>
        </form>
      </div>
    </dialog>
  );
}

export function OnvifPanel({
  canAdd,
  canPlay,
  channels,
  refreshKey = 0,
  initialStatus = "all",
  onPlay,
  onOpenDiscover,
  onChanged,
}: {
  canAdd: boolean;
  canPlay: boolean;
  channels: Channel[];
  refreshKey?: number;
  initialStatus?: string;
  onPlay: (c: Channel) => void;
  onOpenDiscover: () => void;
  onChanged: () => void;
}) {
  const [devices, setDevices] = useState<OnvifDevice[]>();
  const [total, setTotal] = useState(0);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(25);
  const [q, setQ] = useState("");
  const [statusFilter, setStatusFilter] = useState(initialStatus);
  const [zoneFilter, setZoneFilter] = useState("all");
  const [err, setErr] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");
  const [rowDiag, setRowDiag] = useState<DiagResult | null>(null);
  const [editing, setEditing] = useState<OnvifDevice | null>(null);
  const [editName, setEditName] = useState("");
  const [editZone, setEditZone] = useState("lan");
  const [editUser, setEditUser] = useState("");
  const [editPass, setEditPass] = useState("");
  const editRef = useRef<HTMLDialogElement>(null);
  const reqSeq = useRef(0);

  useEffect(() => {
    setStatusFilter(initialStatus);
    setPage(1);
  }, [initialStatus]);

  const load = useCallback(async () => {
    const seq = ++reqSeq.current;
    try {
      const qs = new URLSearchParams({
        page: String(page),
        page_size: String(pageSize),
        q: q.trim(),
        status: statusFilter,
        network_zone: zoneFilter,
      });
      const res = await fetch("/api/v1/onvif/devices?" + qs.toString());
      if (!res.ok) throw Error("无法加载 ONVIF 设备列表");
      const data = (await res.json()) as
        | OnvifDevice[]
        | { items: OnvifDevice[]; total: number };
      if (seq !== reqSeq.current) return;
      if (Array.isArray(data)) {
        setDevices(data);
        setTotal(data.length);
      } else {
        setDevices(data.items);
        setTotal(data.total);
      }
      setErr("");
    } catch (e) {
      if (seq === reqSeq.current) setErr((e as Error).message);
    }
  }, [page, pageSize, q, statusFilter, zoneFilter]);

  useEffect(() => {
    void load();
  }, [load, refreshKey]);

  const knownZones = useMemo(() => {
    const s = new Set<string>(PRESET_ZONES);
    for (const d of devices ?? []) {
      if (d.network_zone) s.add(d.network_zone);
    }
    return Array.from(s);
  }, [devices]);

  function openEdit(d: OnvifDevice) {
    setEditing(d);
    setEditName(d.name);
    setEditZone(d.network_zone || "lan");
    setEditUser(d.username || "");
    setEditPass("");
    editRef.current?.showModal();
  }

  async function saveEdit(e: React.FormEvent) {
    e.preventDefault();
    if (!editing) return;
    setBusy(`${editing.id}:edit`);
    setErr("");
    try {
      const res = await fetch(`/api/v1/onvif/devices/${editing.id}/update`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          name: editName.trim(),
          network_zone: editZone.trim().toLowerCase(),
          username: editUser.trim(),
          password: editPass || undefined,
        }),
      });
      if (!res.ok) throw Error("更新失败，请检查名称和网络区域格式");
      editRef.current?.close();
      setNotice(`已更新 ONVIF 设备「${editName.trim()}」（区域：${editZone.trim().toLowerCase()}）`);
      await load();
      onChanged();
    } catch (ex) {
      setErr((ex as Error).message);
    } finally {
      setBusy("");
    }
  }

  async function diagnoseDevice(d: OnvifDevice) {
    setBusy(`${d.id}:diag`);
    setErr("");
    setRowDiag(null);
    try {
      const res = await fetch("/api/v1/onvif/diagnose", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ device_id: d.id }),
      });
      if (!res.ok) throw Error("诊断调用失败");
      setRowDiag((await res.json()) as DiagResult);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy("");
    }
  }

  async function act(id: string, kind: "sync-time" | "reboot" | "delete") {
    if (
      kind === "reboot" &&
      !(await confirmAction({
        title: "重启 ONVIF 摄像机",
        description: "设备重启期间将短暂离线并中断正在进行的预览或录像。",
        confirmText: "确认重启",
        destructive: true,
      }))
    ) {
      return;
    }
    if (
      kind === "delete" &&
      !(await confirmAction({
        title: "移除 ONVIF 摄像机",
        description: "将同步删除该摄像机映射的虚拟国标通道。",
        confirmText: "确认移除",
        destructive: true,
      }))
    ) {
      return;
    }
    setBusy(`${id}:${kind}`);
    setErr("");
    setNotice("");
    try {
      const res = await fetch(`/api/v1/onvif/devices/${id}/${kind}`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: "{}",
      });
      if (!res.ok) throw Error("操作失败");
      setNotice(
        kind === "sync-time"
          ? "已向设备下发 UTC 校时。"
          : kind === "reboot"
            ? "已发送设备重启指令。"
            : "已移除 ONVIF 设备。",
      );
      await load();
      onChanged();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy("");
    }
  }

  const chMap = new Map(channels.map((c) => [c.id, c]));

  return (
    <div>
      <div className="filter-bar">
        <div className="search-box">
          <Search size={15} />
          <Input
            aria-label="搜索 ONVIF 摄像机"
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setPage(1);
            }}
            placeholder="搜索名称、XAddr、网络域、厂商型号或虚拟国标号"
          />
        </div>
        <div className="filter-chips" role="group" aria-label="ONVIF 状态">
          {(
            [
              ["all", "全部"],
              ["online", "在线"],
              ["offline", "离线"],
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
        <div className="filter-chips" role="group" aria-label="ONVIF 网络区域">
          <button
            type="button"
            aria-pressed={zoneFilter === "all"}
            onClick={() => {
              setZoneFilter("all");
              setPage(1);
            }}
          >
            全部区域
          </button>
          {knownZones.map((z) => (
            <button
              key={z}
              type="button"
              aria-pressed={zoneFilter === z}
              onClick={() => {
                setZoneFilter(z);
                setPage(1);
              }}
            >
              {zoneLabel(z)}
            </button>
          ))}
        </div>
        <div className="flex flex-wrap items-center gap-2 ml-auto">
          <Button size="sm" variant="outline" onClick={() => void load()}>
            <RefreshCw size={13} />
            刷新
          </Button>
          {canAdd && (
            <Button size="sm" onClick={onOpenDiscover}>
              <Radar size={14} />
              ONVIF 发现与接入
            </Button>
          )}
        </div>
      </div>

      {err && (
        <div className="px-4 pt-3">
          <Banner variant="error" onRetry={() => void load()} className="mb-0">
            {err}
          </Banner>
        </div>
      )}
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
      {rowDiag && (
        <div className="px-4 pt-3">
          <div className="relative">
            <DiagCard diag={rowDiag} />
            <button
              type="button"
              aria-label="关闭诊断结果"
              className="icon-btn"
              style={{ position: "absolute", top: 6, right: 6 }}
              onClick={() => setRowDiag(null)}
            >
              <X size={14} />
            </button>
          </div>
        </div>
      )}

      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>名称与厂商</th>
              <th>网络域</th>
              <th>XAddr</th>
              <th>虚拟国标号</th>
              <th>Profile 通道</th>
              <th className="text-right">操作</th>
            </tr>
          </thead>
          <tbody>
            {!devices ? (
              <TableSkeleton cols={6} rows={3} />
            ) : devices.length === 0 ? (
              <tr>
                <td colSpan={6} className="p-0 border-b-0">
                  <EmptyState
                    compact
                    icon={<Radar size={20} />}
                    title="暂无匹配的 ONVIF 摄像机"
                    description="使用 WS-Discovery / 远端代理扫描摄像机或手动录入 XAddr 地址接入。"
                    action={
                      canAdd ? (
                        <Button size="sm" onClick={onOpenDiscover}>
                          <Radar size={14} />
                          ONVIF 发现与接入
                        </Button>
                      ) : undefined
                    }
                  />
                </td>
              </tr>
            ) : (
              devices.map((d) => (
                <tr key={d.id}>
                  <td>
                    <div className="font-medium">{d.name}</div>
                    <small className="mono text-muted-foreground">
                      {d.manufacturer || "—"} {d.model || ""} {d.firmware || ""}
                    </small>
                  </td>
                  <td className="text-xs">
                    <span className="session-tag mono">
                      {zoneLabel(d.network_zone)}
                    </span>
                  </td>
                  <td className="mono text-xs text-muted-foreground">
                    {d.xaddr}
                  </td>
                  <td className="mono text-xs text-muted-foreground">
                    {d.gb_device_id}
                  </td>
                  <td>
                    <div className="flex flex-col gap-1">
                      {d.profiles.map((pr) => {
                        const ch = chMap.get(pr.channel_id);
                        return (
                          <div
                            key={pr.id}
                            className="flex items-center gap-2 text-xs"
                          >
                            <span>{pr.name}</span>
                            <span className="mono text-muted-foreground">
                              {pr.width > 0 ? `${pr.width}×${pr.height}` : "—"}{" "}
                              {pr.encoding}
                            </span>
                            {canPlay && ch && (
                              <Button
                                size="sm"
                                variant="outline"
                                onClick={() => onPlay(ch)}
                              >
                                <Play size={12} />
                                预览
                              </Button>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  </td>
                  <td>
                    {canAdd && (
                      <div className="ov-row-actions justify-end">
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy === `${d.id}:diag`}
                          onClick={() => void diagnoseDevice(d)}
                        >
                          <Activity size={12} />
                          诊断
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          onClick={() => openEdit(d)}
                        >
                          <Pencil size={12} />
                          编辑
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy === `${d.id}:sync-time`}
                          onClick={() => void act(d.id, "sync-time")}
                        >
                          <Clock size={12} />
                          校时
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy === `${d.id}:reboot`}
                          onClick={() => void act(d.id, "reboot")}
                        >
                          <RotateCcw size={12} />
                          重启
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          aria-label={`移除 ${d.name}`}
                          title="移除设备"
                          disabled={busy === `${d.id}:delete`}
                          onClick={() => void act(d.id, "delete")}
                        >
                          <Trash2 size={13} />
                        </Button>
                      </div>
                    )}
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
      <PaginationBar
        total={devices ? total : null}
        unit="台 ONVIF 摄像机"
        page={page}
        pageSize={pageSize}
        onPageChange={setPage}
        onPageSizeChange={(sz) => {
          setPageSize(sz);
          setPage(1);
        }}
      />

      <dialog
        ref={editRef}
        aria-label="编辑 ONVIF 设备"
        style={{ width: "min(92vw, 440px)", padding: 0 }}
        onClick={(e) => {
          if (e.target === editRef.current) editRef.current?.close();
        }}
      >
        <div className="drawer-head">
          <div>
            <h1>编辑 ONVIF 设备</h1>
            <small>修改所属网络区域后，现有实时流将切换至对应区域 ZLM。</small>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭"
            onClick={() => editRef.current?.close()}
          >
            <X size={16} />
          </button>
        </div>
        <form
          className="p-4 flex flex-col gap-3"
          onSubmit={(e) => void saveEdit(e)}
        >
          <label className="flex flex-col gap-1 text-xs">
            设备名称
            <Input
              required
              maxLength={80}
              value={editName}
              onChange={(e) => setEditName(e.target.value)}
            />
          </label>
          <label className="flex flex-col gap-1 text-xs">
            所属网络区域
            <Input
              required
              className="mono"
              maxLength={32}
              value={editZone}
              onChange={(e) => setEditZone(e.target.value)}
              placeholder="lan / wan / vpn / zone-a"
            />
          </label>
          <label className="flex flex-col gap-1 text-xs">
            ONVIF 用户名
            <Input
              value={editUser}
              onChange={(e) => setEditUser(e.target.value)}
            />
          </label>
          <label className="flex flex-col gap-1 text-xs">
            ONVIF 密码（留空保持不变）
            <Input
              type="password"
              value={editPass}
              onChange={(e) => setEditPass(e.target.value)}
            />
          </label>
          <div className="flex justify-end gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() => editRef.current?.close()}
            >
              取消
            </Button>
            <Button type="submit" size="sm" disabled={busy !== ""}>
              保存修改
            </Button>
          </div>
        </form>
      </dialog>
    </div>
  );
}
