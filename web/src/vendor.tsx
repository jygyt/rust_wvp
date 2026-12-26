import { useCallback, useEffect, useRef, useState } from "react";
import {
  Activity,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  ShieldAlert,
  Trash2,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Banner, TableSkeleton } from "@/components/ui/primitives";
import type { Channel } from "./catalog";

import { Select } from "@/components/ui/select";
import { confirmAction } from "@/components/ui/confirm-dialog";
type WorkerHealth = {
  vendor: string;
  lib_path: string;
  status: string;
  pid: number | null;
  restart_count: number;
  last_error: string;
};

type VendorGateway = {
  id: string;
  name: string;
  vendor: "hikvision_isup" | "hikvision_sdk" | "dahua_sdk";
  listen_addr: string;
  isup_listen_addr: string | null;
  isup_online_devices: number;
  alarms_count: number;
  has_ehome_key: boolean;
  lib_path: string;
  plugin_mode: string;
  enabled: boolean;
  device_count: number;
  channel_count: number;
  worker_health: WorkerHealth;
  created: string;
};

type VendorChannel = {
  id: string;
  channel_id: string;
  channel_no: number;
  name: string;
  stream_id: string;
  online: boolean;
};

type VendorDevice = {
  id: string;
  gateway_id: string;
  gateway_name: string;
  vendor: string;
  device_code: string;
  name: string;
  model: string;
  gb_device_id: string;
  status: string;
  channels: VendorChannel[];
};

const VENDOR_LABELS: Record<string, string> = {
  hikvision_isup: "海康 ISUP/EHome",
  hikvision_sdk: "海康 SDK 隔离进程",
  dahua_sdk: "大华 SDK 隔离进程",
};

const HEALTH_LABELS: Record<string, string> = {
  running: "运行中",
  stopped: "已停止",
  crashed: "已崩溃",
  error: "异常",
  worker_binary_missing: "缺少 Worker",
};

export function VendorSdkPanel({
  canAdd,
  canPlay,
  channels,
  onPlay,
  onChanged,
}: {
  canAdd: boolean;
  canPlay: boolean;
  channels: Channel[];
  onPlay: (ch: Channel) => void;
  onChanged: () => void;
}) {
  const dlgRef = useRef<HTMLDialogElement>(null);
  const [gateways, setGateways] = useState<VendorGateway[] | null>(null);
  const [devices, setDevices] = useState<VendorDevice[] | null>(null);
  const [devTotal, setDevTotal] = useState(0);
  const [devPage, setDevPage] = useState(1);
  const [devPageSize, setDevPageSize] = useState(25);
  const [devQ, setDevQ] = useState("");
  const [devStatus, setDevStatus] = useState("all");
  const [err, setErr] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");
  const reqSeq = useRef(0);

  const [name, setName] = useState("");
  const [vendor, setVendor] = useState<"hikvision_isup" | "hikvision_sdk" | "dahua_sdk">(
    "hikvision_isup",
  );
  const [listenAddr, setListenAddr] = useState("127.0.0.1:0");
  const [ehomeKey, setEhomeKey] = useState("");
  const [libPath, setLibPath] = useState("");
  const [syncCode, setSyncCode] = useState("");

  const load = useCallback(async () => {
    const seq = ++reqSeq.current;
    try {
      const qs = new URLSearchParams({
        page: String(devPage),
        page_size: String(devPageSize),
        q: devQ.trim(),
        status: devStatus,
      });
      const [gRes, dRes] = await Promise.all([
        fetch("/api/v1/vendor/gateways"),
        fetch("/api/v1/vendor/devices?" + qs.toString()),
      ]);
      if (!gRes.ok || !dRes.ok) throw Error("读取厂商 SDK / ISUP 网关失败");
      const gwList = (await gRes.json()) as VendorGateway[];
      const devData = (await dRes.json()) as
        | VendorDevice[]
        | { items: VendorDevice[]; total: number };
      if (seq !== reqSeq.current) return;
      setGateways(gwList);
      if (Array.isArray(devData)) {
        setDevices(devData);
        setDevTotal(devData.length);
      } else {
        setDevices(devData.items);
        setDevTotal(devData.total);
      }
      setErr("");
    } catch (e) {
      if (seq === reqSeq.current) setErr((e as Error).message);
    }
  }, [devPage, devPageSize, devQ, devStatus]);

  useEffect(() => {
    void load();
  }, [load]);

  const devTotalPages = Math.max(1, Math.ceil(devTotal / devPageSize));

  async function createGateway(e: React.FormEvent) {
    e.preventDefault();
    setBusy("create");
    setErr("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/vendor/gateways", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          name: name.trim(),
          vendor,
          listen_addr: vendor === "hikvision_isup" ? listenAddr.trim() : "",
          ehome_key: ehomeKey,
          lib_path: libPath.trim(),
        }),
      });
      if (!res.ok) throw Error("创建网关失败，请检查名称、厂商类型与监听地址");
      setName("");
      setEhomeKey("");
      setLibPath("");
      dlgRef.current?.close();
      setNotice("已创建厂商接入网关并启动隔离进程。");
      await load();
      onChanged();
    } catch (ex) {
      setErr((ex as Error).message);
    } finally {
      setBusy("");
    }
  }

  async function gatewayAction(
    id: string,
    kind: "sync" | "restart" | "crash-test" | "delete",
  ) {
    if (
      kind === "delete" &&
      !(await confirmAction({
        title: "删除厂商 SDK / ISUP 网关",
        description: "将同步移除该网关映射的虚拟国标设备与通道。",
        confirmText: "确认删除",
        destructive: true,
      }))
    ) {
      return;
    }
    setBusy(`${id}:${kind}`);
    setErr("");
    setNotice("");
    try {
      const body =
        kind === "sync" && syncCode.trim()
          ? { device_code: syncCode.trim() }
          : {};
      const res = await fetch(`/api/v1/vendor/gateways/${id}/${kind}`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      if (!res.ok) throw Error("执行网关操作失败");
      if (kind === "sync") {
        setNotice("已同步设备目录到统一通道体系。");
      } else if (kind === "restart") {
        setNotice("已重启隔离适配进程。");
      } else if (kind === "crash-test") {
        const data = (await res.json()) as {
          isolated: boolean;
          recovered: boolean;
          worker_health: WorkerHealth;
        };
        setNotice(
          data.recovered
            ? `隔离演练完成：主服务不受影响，Worker 已自动拉起（累计重启 ${data.worker_health.restart_count} 次，新 PID ${data.worker_health.pid ?? "—"}）。`
            : "隔离演练已触发，但 Worker 未能恢复。",
        );
      } else {
        setNotice("已移除网关。");
      }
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
        <span className="text-sm font-medium">
          海康 ISUP/EHome 与大华 SDK 网关 ({gateways?.length ?? "—"})
        </span>
        <div className="flex-1" />
        <Input
          aria-label="同步目标设备编码"
          className="w-44"
          value={syncCode}
          onChange={(e) => setSyncCode(e.target.value)}
          placeholder="可选设备编码（如 DH-NVR-01）"
        />
        <Button size="sm" variant="outline" onClick={() => void load()}>
          <RefreshCw size={13} />
          刷新
        </Button>
        {canAdd && (
          <Button
            size="sm"
            onClick={() => {
              setErr("");
              dlgRef.current?.showModal();
            }}
          >
            <Plus size={14} />
            新增网关
          </Button>
        )}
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
          <Banner variant="success" onDismiss={() => setNotice("")} className="mb-0">
            {notice}
          </Banner>
        </div>
      )}

      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>网关与协议</th>
              <th>监听地址 / 动态库</th>
              <th>驱动模式</th>
              <th>进程状态</th>
              <th className="num">PID</th>
              <th className="num">重启次数</th>
              <th className="num">设备 / 通道 / 告警</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {!gateways ? (
              <TableSkeleton cols={8} rows={3} />
            ) : gateways.length === 0 ? (
              <tr>
                <td colSpan={8} className="rec-empty-cell">
                  暂无厂商 SDK / ISUP 网关，点击「新增网关」创建隔离进程实例。
                </td>
              </tr>
            ) : (
              gateways.map((g) => {
                const st = g.worker_health.status;
                return (
                  <tr key={g.id}>
                    <td>
                      <div className="font-medium">{g.name}</div>
                      <small className="text-muted-foreground">
                        {VENDOR_LABELS[g.vendor] ?? g.vendor}
                        {g.has_ehome_key ? " · 已配置密钥" : ""}
                      </small>
                    </td>
                    <td className="mono">
                      <div>{g.isup_listen_addr || g.listen_addr || "—"}</div>
                      {g.lib_path && (
                        <small className="text-muted-foreground">
                          {g.lib_path}
                        </small>
                      )}
                    </td>
                    <td>
                      <span className="session-tag">
                        {g.plugin_mode === "native_plugin_available"
                          ? "原生库就绪"
                          : "模拟驱动"}
                      </span>
                    </td>
                    <td>
                      <span
                        className={
                          "presence " +
                          (st === "running"
                            ? "online"
                            : st === "stopped"
                              ? "pending"
                              : "offline")
                        }
                      >
                        <Activity size={14} />
                        {HEALTH_LABELS[st] ?? st}
                      </span>
                    </td>
                    <td className="mono num">{g.worker_health.pid ?? "—"}</td>
                    <td className="mono num">{g.worker_health.restart_count}</td>
                    <td className="mono num">
                      {g.device_count} / {g.channel_count} / {g.alarms_count}
                    </td>
                    <td>
                      {canAdd && (
                        <div className="flex flex-wrap items-center gap-1">
                          <Button
                            size="sm"
                            variant="outline"
                            disabled={busy === `${g.id}:sync`}
                            onClick={() => void gatewayAction(g.id, "sync")}
                          >
                            同步
                          </Button>
                          <Button
                            size="sm"
                            variant="outline"
                            disabled={busy === `${g.id}:restart`}
                            onClick={() => void gatewayAction(g.id, "restart")}
                          >
                            <RotateCcw size={12} />
                            重启
                          </Button>
                          <Button
                            size="sm"
                            variant="outline"
                            title="触发子进程崩溃以验证隔离与自动重启"
                            disabled={busy === `${g.id}:crash-test`}
                            onClick={() =>
                              void gatewayAction(g.id, "crash-test")
                            }
                          >
                            <ShieldAlert size={12} />
                            隔离演练
                          </Button>
                          <Button
                            size="sm"
                            variant="outline"
                            aria-label="删除网关"
                            disabled={busy === `${g.id}:delete`}
                            onClick={() => void gatewayAction(g.id, "delete")}
                          >
                            <Trash2 size={12} />
                          </Button>
                        </div>
                      )}
                    </td>
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
      </div>
      <footer className="row">
        <span className="mono">共 {devices ? devTotal : "—"} 台厂商 SDK / ISUP 设备</span>
        <div className="flex items-center gap-2 ml-auto">
          <Select
            className="policy text-xs"
            aria-label="厂商设备每页条数"
            value={String(devPageSize)}
            onChange={(e) => {
              setDevPageSize(Number(e.target.value) || 25);
              setDevPage(1);
            }}
          >
            <option value="25">25 条/页</option>
            <option value="50">50 条/页</option>
            <option value="100">100 条/页</option>
          </Select>
          <Button
            size="sm"
            variant="outline"
            disabled={devPage <= 1}
            onClick={() => setDevPage((p) => Math.max(1, p - 1))}
          >
            上一页
          </Button>
          <span className="mono text-xs">
            {devPage} / {devTotalPages}
          </span>
          <Button
            size="sm"
            variant="outline"
            disabled={devPage >= devTotalPages}
            onClick={() => setDevPage((p) => Math.min(devTotalPages, p + 1))}
          >
            下一页
          </Button>
        </div>
      </footer>

      <div className="filter-bar border-t">
        <div className="search-box">
          <Search size={15} />
          <Input
            aria-label="搜索厂商映射设备"
            value={devQ}
            onChange={(e) => {
              setDevQ(e.target.value);
              setDevPage(1);
            }}
            placeholder="搜索厂商设备名称、编码、网关或虚拟国标号"
          />
        </div>
        <div className="filter-chips" role="group" aria-label="厂商设备状态">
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
              aria-pressed={devStatus === k}
              onClick={() => {
                setDevStatus(k);
                setDevPage(1);
              }}
            >
              {label}
            </button>
          ))}
        </div>
        <span className="text-xs text-muted-foreground mono ml-auto">
          已映射设备 {devices ? devTotal : "—"} 台
        </span>
      </div>
      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>设备名称 / 编码</th>
              <th>所属网关</th>
              <th>虚拟国标号</th>
              <th>通道列表</th>
            </tr>
          </thead>
          <tbody>
            {!devices ? (
              <TableSkeleton cols={4} rows={2} />
            ) : devices.length === 0 ? (
              <tr>
                <td colSpan={4} className="rec-empty-cell">
                  暂无已同步设备，请在上方点击网关「同步」按钮。
                </td>
              </tr>
            ) : (
              devices.map((d) => (
                <tr key={d.id}>
                  <td>
                    <div className="font-medium">{d.name}</div>
                    <small className="mono text-muted-foreground">
                      {d.device_code} · {d.model || "—"}
                    </small>
                  </td>
                  <td>{d.gateway_name}</td>
                  <td className="mono">{d.gb_device_id}</td>
                  <td>
                    <div className="flex flex-col gap-1">
                      {d.channels.map((vc) => {
                        const ch = chMap.get(vc.channel_id);
                        return (
                          <div
                            key={vc.id}
                            className="flex items-center gap-2 text-xs"
                          >
                            <span className="mono">#{vc.channel_no}</span>
                            <span>{vc.name}</span>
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
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
      <footer className="row">
        <span className="mono">共 {devices ? devTotal : "—"} 台厂商 SDK / ISUP 设备</span>
        <div className="flex items-center gap-2 ml-auto">
          <Select
            className="policy text-xs"
            aria-label="厂商设备每页条数"
            value={String(devPageSize)}
            onChange={(e) => {
              setDevPageSize(Number(e.target.value) || 25);
              setDevPage(1);
            }}
          >
            <option value="25">25 条/页</option>
            <option value="50">50 条/页</option>
            <option value="100">100 条/页</option>
          </Select>
          <Button
            size="sm"
            variant="outline"
            disabled={devPage <= 1}
            onClick={() => setDevPage((p) => Math.max(1, p - 1))}
          >
            上一页
          </Button>
          <span className="mono text-xs">
            {devPage} / {devTotalPages}
          </span>
          <Button
            size="sm"
            variant="outline"
            disabled={devPage >= devTotalPages}
            onClick={() => setDevPage((p) => Math.min(devTotalPages, p + 1))}
          >
            下一页
          </Button>
        </div>
      </footer>

      <dialog ref={dlgRef} aria-labelledby="vendor-gw-dlg-title">
        <form onSubmit={(e) => void createGateway(e)}>
          <div className="row">
            <h1 id="vendor-gw-dlg-title">新增厂商 SDK / ISUP 网关</h1>
            <button
              type="button"
              className="icon-btn"
              aria-label="关闭弹窗"
              onClick={() => dlgRef.current?.close()}
            >
              <X size={16} />
            </button>
          </div>
          <label>
            网关名称
            <Input
              required
              maxLength={80}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="例如，海康厂区 ISUP 中心"
            />
          </label>
          <label>
            协议 / 厂商类型
            <Select
              className="policy w-full mt-2"
              value={vendor}
              onChange={(e) =>
                setVendor(
                  e.target.value as
                    | "hikvision_isup"
                    | "hikvision_sdk"
                    | "dahua_sdk",
                )
              }
            >
              <option value="hikvision_isup">海康 ISUP / EHome (CMS TCP)</option>
              <option value="hikvision_sdk">海康 HCNetSDK (隔离进程)</option>
              <option value="dahua_sdk">大华 dhnetsdk (隔离进程)</option>
            </Select>
          </label>
          {vendor === "hikvision_isup" && (
            <label>
              ISUP CMS 监听地址
              <Input
                value={listenAddr}
                onChange={(e) => setListenAddr(e.target.value)}
                placeholder="127.0.0.1:0 或 0.0.0.0:7660"
              />
            </label>
          )}
          <label>
            EHome / 接入密钥（可选，仅存储不回显）
            <Input
              type="password"
              maxLength={128}
              value={ehomeKey}
              onChange={(e) => setEhomeKey(e.target.value)}
              placeholder="留空则不校验密钥"
            />
          </label>
          <label>
            官方动态库路径（可选，不存在时自动降级模拟驱动）
            <Input
              maxLength={300}
              value={libPath}
              onChange={(e) => setLibPath(e.target.value)}
              placeholder="/opt/vendor/libdhnetsdk.so"
            />
          </label>
          <Button className="mt-6 w-full" disabled={busy === "create"}>
            {busy === "create" ? "创建中…" : "创建并启动隔离进程"}
          </Button>
        </form>
      </dialog>
    </div>
  );
}
