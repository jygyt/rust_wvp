import { useCallback, useEffect, useRef, useState } from "react";
import { Check, Copy, RefreshCw, Rss, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Banner, EmptyState } from "@/components/ui/primitives";
import { Gb2022Panel } from "@/gb2022-panel";
import { Gb2022OpsPanel } from "@/gb2022-ops-panel";

import { Select } from "@/components/ui/select";
export type DeviceInfoSummary = {
  id: string;
  name: string;
  status?: string;
  manufacturer?: string;
  model?: string;
  firmware?: string;
  max_channels?: number;
  device_status?: string;
  device_reason?: string;
  rtp_mode?: string;
  strict_ssrc?: boolean | null;
  network_zone?: string;
  gb_version?: string;
  info_updated?: string | null;
  status_updated?: string | null;
  subscribed?: boolean;
};

type TraceEntry = {
  time_ms: number;
  dir: "IN" | "OUT";
  transport: string;
  peer: string;
  summary: string;
  raw: string;
};

type TraceResponse = {
  device_id: string;
  entries: TraceEntry[];
};

function fmtTime(ms: number) {
  const d = new Date(ms);
  return `${d.toLocaleTimeString("zh-CN", { hour12: false })}.${String(
    d.getMilliseconds(),
  ).padStart(3, "0")}`;
}

function fmtIso(raw?: string | null) {
  if (!raw) return "—";
  const iso = raw.includes("T") ? raw : raw.replace(" ", "T") + "Z";
  const d = new Date(iso);
  return Number.isNaN(d.getTime())
    ? raw
    : d.toLocaleString("zh-CN", { hour12: false });
}

export function SipLogsDrawer({
  device,
  canAdd = false,
  onRefreshDevices,
  onClose,
}: {
  device: DeviceInfoSummary | null;
  canAdd?: boolean;
  onRefreshDevices?: () => void;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [entries, setEntries] = useState<TraceEntry[]>();
  const [dir, setDir] = useState<"ALL" | "IN" | "OUT">("ALL");
  const [auto, setAuto] = useState(true);
  const [busy, setBusy] = useState(false);
  const [actionBusy, setActionBusy] = useState("");
  const [actionMsg, setActionMsg] = useState("");
  const [cfgName, setCfgName] = useState("");
  const [cfgMode, setCfgMode] = useState("");
  const [cfgSsrc, setCfgSsrc] = useState<"default" | "strict" | "relaxed">("default");
  const [cfgZone, setCfgZone] = useState("lan");
  const [error, setError] = useState("");
  const [updated, setUpdated] = useState("");
  const [copiedIdx, setCopiedIdx] = useState<number | null>(null);

  const load = useCallback(async () => {
    if (!device) return;
    setBusy(true);
    try {
      const res = await fetch(`/api/v1/devices/${device.id}/sip-logs`);
      if (!res.ok) {
        if (res.status === 401) location.reload();
        throw Error(
          res.status === 403 ? "没有查看该设备信令日志的权限" : "无法读取信令日志",
        );
      }
      const data = (await res.json()) as TraceResponse;
      setEntries(data.entries);
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }, [device]);

  async function trigger(kind: "info" | "subscribe") {
    if (!device) return;
    setActionBusy(kind);
    setActionMsg("");
    setError("");
    try {
      const res = await fetch(`/api/v1/devices/${device.id}/${kind}`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: "{}",
      });
      if (!res.ok) {
        if (res.status === 401) location.reload();
        throw Error(
          res.status === 409
            ? "设备当前不在线，无法发送指令"
            : res.status === 403
              ? "没有设备配置权限"
              : "指令下发失败",
        );
      }
      setActionMsg(
        kind === "info"
          ? "已排队发送 DeviceInfo / DeviceStatus 查询，稍后刷新查看。"
          : "已排队发送 Catalog SUBSCRIBE 目录订阅。",
      );
      setTimeout(() => {
        void load();
        onRefreshDevices?.();
      }, 600);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setActionBusy("");
    }
  }

  useEffect(() => {
    if (!device) return;
    setCfgName(device.name);
    setCfgMode(device.rtp_mode ?? "");
    setCfgSsrc(
      device.strict_ssrc === true
        ? "strict"
        : device.strict_ssrc === false
          ? "relaxed"
          : "default",
    );
    setCfgZone(device.network_zone || "lan");
  }, [
    device?.id,
    device?.name,
    device?.rtp_mode,
    device?.strict_ssrc,
    device?.network_zone,
  ]);

  async function saveConfig(e: React.FormEvent) {
    e.preventDefault();
    if (!device) return;
    setActionBusy("config");
    setActionMsg("");
    setError("");
    try {
      const strict_ssrc =
        cfgSsrc === "default" ? null : cfgSsrc === "strict";
      const res = await fetch(`/api/v1/devices/${device.id}/config`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          name: cfgName.trim(),
          rtp_mode: cfgMode,
          strict_ssrc,
          network_zone: cfgZone,
        }),
      });
      if (!res.ok) {
        if (res.status === 401) location.reload();
        throw Error(
          res.status === 400
            ? "请检查设备名称与传输策略参数"
            : res.status === 403
              ? "没有修改设备配置的权限"
              : "保存设备策略失败",
        );
      }
      setActionMsg("已保存设备级传输与 SSRC 策略，将在下次新建点播时生效。");
      onRefreshDevices?.();
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setActionBusy("");
    }
  }

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (device) {
      setEntries(undefined);
      setError("");
      setActionMsg("");
      setDir("ALL");
      if (!dialog.open) dialog.showModal();
      void load();
    } else if (dialog.open) {
      dialog.close();
    }
  }, [device?.id, load]);

  useEffect(() => {
    if (!device || !auto) return;
    const timer = setInterval(() => {
      if (!document.hidden) void load();
    }, 3000);
    return () => clearInterval(timer);
  }, [device, auto, load]);

  const filtered = (entries ?? []).filter((e) => dir === "ALL" || e.dir === dir);

  async function copyRaw(raw: string, idx: number) {
    try {
      await navigator.clipboard.writeText(raw);
      setCopiedIdx(idx);
      setTimeout(() => setCopiedIdx((c) => (c === idx ? null : c)), 1500);
    } catch {
      /* ignore clipboard denial in non-HTTPS contexts */
    }
  }

  return (
    <dialog
      ref={ref}
      className="drawer"
      aria-labelledby="sip-drawer-title"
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
          <h1 id="sip-drawer-title">
            设备详情与信令 · {device?.name ?? "—"}
          </h1>
          <small className="mono">
            {device?.id ?? "—"}
            {updated ? ` · ${updated} 更新` : ""} · 凭据已自动脱敏
          </small>
        </div>
        <button
          type="button"
          className="icon-btn"
          aria-label="关闭信令抽屉"
          onClick={onClose}
        >
          <X size={16} />
        </button>
      </div>

      {device && (
        <div className="drawer-meta">
          <div className="drawer-kv">
            <div>
              <span>厂商</span>
              <strong>{device.manufacturer || "—"}</strong>
            </div>
            <div>
              <span>型号</span>
              <strong className="mono">{device.model || "—"}</strong>
            </div>
            <div>
              <span>固件版本</span>
              <strong className="mono">{device.firmware || "—"}</strong>
            </div>
            <div>
              <span>声明通道数</span>
              <strong className="mono">
                {device.max_channels && device.max_channels > 0
                  ? device.max_channels
                  : "—"}
              </strong>
            </div>
            <div>
              <span>运行状态</span>
              <strong>
                {device.device_status || "—"}
                {device.device_reason ? ` (${device.device_reason})` : ""}
              </strong>
            </div>
            <div>
              <span>目录订阅</span>
              <strong>{device.subscribed ? "已订阅" : "未订阅"}</strong>
            </div>
            <div>
              <span>收流模式</span>
              <strong className="mono">
                {device.rtp_mode === "tcp_active"
                  ? "TCP 主动"
                  : device.rtp_mode === "tcp_passive"
                    ? "TCP 被动"
                    : device.rtp_mode === "udp"
                      ? "UDP"
                      : "跟随节点"}
              </strong>
            </div>
            <div>
              <span>SSRC 策略</span>
              <strong>
                {device.strict_ssrc === true
                  ? "严格校验"
                  : device.strict_ssrc === false
                    ? "宽松兼容"
                    : "跟随节点"}
              </strong>
            </div>
          </div>
          {canAdd && (
            <form className="drawer-config" onSubmit={(e) => void saveConfig(e)}>
              <label>
                设备名称
                <input
                  className="policy"
                  required
                  maxLength={80}
                  value={cfgName}
                  onChange={(e) => setCfgName(e.target.value)}
                />
              </label>
              <label>
                RTP 收流模式
                <Select
                  className="policy"
                  aria-label="RTP 收流模式"
                  value={cfgMode}
                  onChange={(e) => setCfgMode(e.target.value)}
                >
                  <option value="">默认（跟随节点）</option>
                  <option value="udp">UDP</option>
                  <option value="tcp_passive">TCP 被动</option>
                  <option value="tcp_active">TCP 主动</option>
                </Select>
              </label>
              <label>
                SSRC 过滤
                <Select
                  className="policy"
                  aria-label="SSRC 过滤策略"
                  value={cfgSsrc}
                  onChange={(e) =>
                    setCfgSsrc(
                      e.target.value as "default" | "strict" | "relaxed",
                    )
                  }
                >
                  <option value="default">默认（跟随节点）</option>
                  <option value="strict">严格校验</option>
                  <option value="relaxed">宽松兼容</option>
                </Select>
              </label>
              <label>
                网络域
                <Select
                  className="policy"
                  aria-label="设备所属网络域"
                  value={cfgZone}
                  onChange={(e) => setCfgZone(e.target.value)}
                >
                  <option value="lan">内网 LAN</option>
                  <option value="wan">公网 WAN</option>
                  <option value="vpn">专网 VPN</option>
                  <option value="gatekeeper">网闸出口</option>
                </Select>
              </label>
              <Button
                type="submit"
                size="sm"
                variant="outline"
                disabled={actionBusy === "config"}
              >
                {actionBusy === "config" ? "保存中…" : "保存策略"}
              </Button>
            </form>
          )}
          <div className="drawer-meta-bar">
            <small className="mono">
              信息同步：{fmtIso(device.info_updated)}
            </small>
            {canAdd && (
              <div className="ov-row-actions">
                <Button
                  variant="outline"
                  size="sm"
                  disabled={
                    device.status !== "online" || actionBusy === "info"
                  }
                  onClick={() => void trigger("info")}
                >
                  <RefreshCw size={13} />
                  {actionBusy === "info" ? "下发中…" : "同步信息"}
                </Button>
                <Button
                  variant="outline"
                  size="sm"
                  disabled={
                    device.status !== "online" || actionBusy === "subscribe"
                  }
                  onClick={() => void trigger("subscribe")}
                >
                  <Rss size={13} />
                  {actionBusy === "subscribe" ? "订阅中…" : "订阅目录"}
                </Button>
              </div>
            )}
          </div>
          {actionMsg && (
            <p className="drawer-note" role="status">
              {actionMsg}
            </p>
          )}
          <Gb2022Panel
            deviceId={device.id}
            online={device.status === "online"}
            canAdd={canAdd}
          />
          <Gb2022OpsPanel
            deviceId={device.id}
            online={device.status === "online"}
            canAdd={canAdd}
          />
        </div>
      )}

      <div className="drawer-tools">
        <div className="drawer-filter" role="group" aria-label="方向筛选">
          {(["ALL", "IN", "OUT"] as const).map((k) => (
            <button
              key={k}
              type="button"
              aria-pressed={dir === k}
              onClick={() => setDir(k)}
            >
              {k === "ALL" ? "全部" : k === "IN" ? "接收 IN" : "发送 OUT"}
            </button>
          ))}
        </div>
        <label className="drawer-auto">
          <input
            type="checkbox"
            checked={auto}
            onChange={(e) => setAuto(e.target.checked)}
          />
          自动刷新
        </label>
        <Button
          variant="outline"
          size="sm"
          disabled={busy}
          onClick={() => void load()}
        >
          <RefreshCw size={14} />
          刷新
        </Button>
      </div>

      {error && (
        <div className="px-4 pt-3">
          <Banner variant="error" onRetry={() => void load()} className="mb-0">
            {error}
          </Banner>
        </div>
      )}

      <div className="drawer-body">
        {!entries ? (
          <div className="ov-skel-list">
            {[1, 2, 3].map((i) => (
              <div key={i} className="skeleton" />
            ))}
          </div>
        ) : filtered.length === 0 ? (
          <EmptyState
            compact
            title="该设备暂无匹配的 SIP 信令记录"
            description="设备发送 REGISTER、心跳或目录响应后将保留最近 64 条脱敏报文。"
          />
        ) : (
          filtered.map((entry, idx) => (
            <details key={`${entry.time_ms}-${idx}`} className="sip-entry">
              <summary>
                <span className={"sip-dir " + entry.dir.toLowerCase()}>
                  {entry.dir}
                </span>
                <span className="sip-meta mono">{entry.transport}</span>
                <span className="sip-meta mono">{fmtTime(entry.time_ms)}</span>
                <span className="sip-sum mono">{entry.summary}</span>
              </summary>
              <div className="sip-raw-wrap">
                <div className="sip-raw-bar">
                  <span className="mono">对端 {entry.peer}</span>
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => void copyRaw(entry.raw, idx)}
                  >
                    {copiedIdx === idx ? <Check size={13} /> : <Copy size={13} />}
                    {copiedIdx === idx ? "已复制" : "复制报文"}
                  </Button>
                </div>
                <pre className="mono">{entry.raw}</pre>
              </div>
            </details>
          ))
        )}
      </div>
    </dialog>
  );
}
