import { useCallback, useEffect, useRef, useState } from "react";
import {
  Clock,
  Play,
  Radar,
  RefreshCw,
  RotateCcw,
  Search,
  Trash2,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Banner, EmptyState, TableSkeleton } from "@/components/ui/primitives";
import { confirmAction } from "@/components/ui/confirm-dialog";
import type { Channel } from "./catalog";

type Discovered = {
  endpoint_uuid: string;
  xaddrs: string[];
  scopes: string[];
  name: string;
  hardware: string;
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
  status: string;
  profiles: OnvifProfile[];
};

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
  const scanRequest = useRef<AbortController | null>(null);
  const [found, setFound] = useState<Discovered[]>([]);
  const [xaddr, setXaddr] = useState("");
  const [name, setName] = useState("");
  const [username, setUsername] = useState("admin");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState("");
  const [err, setErr] = useState("");

  useEffect(() => {
    const d = ref.current;
    if (!d) return;
    if (open) {
      setErr("");
      setMsg("");
      if (!d.open) d.showModal();
    } else if (d.open) {
      d.close();
    }
    return () => scanRequest.current?.abort();
  }, [open]);

  async function scan() {
    setErr("");
    setMsg("");
    setFound([]);
    const address = target.trim();
    const [ip, port = "3702", extra] = address.split(":");
    const octets = ip.split(".");
    if (address && (extra !== undefined || octets.length !== 4 ||
      octets.some((v) => !/^(0|[1-9]\d{0,2})$/.test(v) || Number(v) > 255) ||
      Number(octets[0]) === 0 || Number(octets[0]) >= 224 ||
      !/^[1-9]\d{0,4}$/.test(port) || Number(port) > 65535)) {
      setErr("请输入单个 IPv4 地址或 IPv4:端口，例如 192.168.50.2:13702。");
      return;
    }
    const controller = new AbortController();
    scanRequest.current = controller;
    setScanning(true);
    try {
      const res = await fetch("/api/v1/onvif/discover", {
        method: "POST",
        signal: controller.signal,
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify(address
          ? { target: `${ip}:${port}`, timeout_ms: 3000 }
          : { timeout_ms: 1200 }),
      });
      if (res.status === 403) throw Error("当前账号没有设备接入权限。");
      if (!res.ok) throw Error("WS-Discovery 扫描失败");
      const data = (await res.json()) as { devices: Discovered[] };
      setFound(data.devices || []);
      setMsg(
        data.devices.length === 0
          ? address
            ? "未收到响应。请检查跨网段路由和 UDP 端口。设备不支持单播时，请使用远端发现代理或填写下方服务地址。"
            : "本地未发现设备。跨网段可填写设备或发现代理地址。"
          : `发现 ${data.devices.length} 台 ONVIF 摄像机，点击行自动填入服务地址。`,
      );
    } catch (e) {
      if (!controller.signal.aborted) setErr((e as Error).message);
    } finally {
      if (scanRequest.current === controller) setScanning(false);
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
                  ? "请输入有效的 http/https ONVIF XAddr"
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

  return (
    <dialog
      ref={ref}
      style={{ width: "min(94vw, 620px)", padding: 0 }}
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
          <h1 id="onvif-dlg-title">ONVIF 发现与接入</h1>
          <small>在本地或远端网段发现设备，也可直接填写服务地址。</small>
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
      <div className="p-4 flex flex-col gap-3">
        <form className="flex flex-col gap-1" onSubmit={(e) => {
          e.preventDefault();
          if (!scanning) void scan();
        }}>
          <label htmlFor="onvif-target" className="text-xs">发现目标（可选）</label>
          <div className="flex flex-wrap items-center gap-2">
            <Input id="onvif-target" className="mono min-w-0 flex-1 basis-48"
              value={target} disabled={scanning} maxLength={21}
              aria-describedby="onvif-hint" placeholder="设备 IP 或代理 IP:端口"
              onChange={(e) => {
                setTarget(e.target.value);
                setFound([]);
                setErr("");
                setMsg("");
              }} />
          <Button
            type="submit"
            size="sm"
            variant="outline"
            disabled={scanning}
          >
            <Radar size={14} />
            {scanning ? "发现中…" : target.trim() ? "定向发现" : "本地发现"}
          </Button>
          </div>
          <small id="onvif-hint" className="text-muted-foreground">
            留空使用本地组播。跨网段填设备 IP（默认 UDP 3702）或远端代理地址，例如 192.168.50.2:13702。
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
          <div className="scroll" style={{ maxHeight: 160 }}>
            <table style={{ tableLayout: "fixed", width: "100%", minWidth: 0 }}>
              <thead>
                <tr>
                  <th>设备名称 / 型号</th>
                  <th>服务地址</th>
                </tr>
              </thead>
              <tbody>
                {found.map((d, i) => (
                  <tr
                    key={`${d.endpoint_uuid}-${i}`}
                    tabIndex={0}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" || e.key === " ") {
                        e.preventDefault();
                        e.currentTarget.click();
                      }
                    }}
                    style={{ cursor: "pointer" }}
                    onClick={() => {
                      if (d.xaddrs[0]) setXaddr(d.xaddrs[0]);
                      if (d.name) setName(d.name);
                    }}
                  >
                    <td style={{ whiteSpace: "normal", overflowWrap: "anywhere" }}>
                      {d.name || "—"}
                      <small className="mono block text-muted-foreground">{d.hardware || "—"}</small>
                    </td>
                    <td className="mono" style={{ whiteSpace: "normal", overflowWrap: "anywhere" }}>
                      {d.xaddrs[0] || "—"}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        <form className="flex flex-col gap-3" onSubmit={(e) => void enroll(e)}>
          <label className="flex flex-col gap-1 text-xs">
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
            设备名称（留空自动读取厂商型号）
            <Input
              maxLength={80}
              placeholder="例如：西门球机"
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
          <small className="text-muted-foreground">
            海康/大华摄像机需先在设备 Web 端「网络 → 高级配置 → 集成协议」中启用 ONVIF 并填写该处的独立 ONVIF 账户与密码。
          </small>
          <div className="flex justify-end gap-2">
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
  onPlay,
  onOpenDiscover,
  onChanged,
}: {
  canAdd: boolean;
  canPlay: boolean;
  channels: Channel[];
  onPlay: (c: Channel) => void;
  onOpenDiscover: () => void;
  onChanged: () => void;
}) {
  const [devices, setDevices] = useState<OnvifDevice[]>();
  const [total, setTotal] = useState(0);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(25);
  const [q, setQ] = useState("");
  const [statusFilter, setStatusFilter] = useState("all");
  const [err, setErr] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");
  const reqSeq = useRef(0);

  const load = useCallback(async () => {
    const seq = ++reqSeq.current;
    try {
      const qs = new URLSearchParams({
        page: String(page),
        page_size: String(pageSize),
        q: q.trim(),
        status: statusFilter,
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
  }, [page, pageSize, q, statusFilter]);

  useEffect(() => {
    void load();
  }, [load]);

  const totalPages = Math.max(1, Math.ceil(total / pageSize));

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
            placeholder="搜索名称、XAddr、厂商型号或虚拟国标号"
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
          <Banner variant="success" onDismiss={() => setNotice("")} className="mb-0">
            {notice}
          </Banner>
        </div>
      )}

      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>名称与厂商</th>
              <th>XAddr</th>
              <th>虚拟国标号</th>
              <th>Profile 通道</th>
              <th className="text-right">操作</th>
            </tr>
          </thead>
          <tbody>
            {!devices ? (
              <TableSkeleton cols={5} rows={3} />
            ) : devices.length === 0 ? (
              <tr>
                <td colSpan={5} className="p-0 border-b-0">
                  <EmptyState
                    compact
                    icon={<Radar size={20} />}
                    title="暂无已接入的 ONVIF 摄像机"
                    description="使用 WS-Discovery 扫描局域网摄像机或手动录入 XAddr 地址接入。"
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
                  <td className="mono text-xs text-muted-foreground">{d.xaddr}</td>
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
      <footer className="row">
        <span className="mono">共 {devices ? total : "—"} 台 ONVIF 摄像机</span>
        <div className="flex items-center gap-2 ml-auto">
          <Select
            className="policy text-xs"
            aria-label="ONVIF 每页条数"
            value={String(pageSize)}
            onChange={(e) => {
              setPageSize(Number(e.target.value) || 25);
              setPage(1);
            }}
          >
            <option value="25">25 条/页</option>
            <option value="50">50 条/页</option>
            <option value="100">100 条/页</option>
          </Select>
          <Button
            size="sm"
            variant="outline"
            disabled={page <= 1}
            onClick={() => setPage((p) => Math.max(1, p - 1))}
          >
            上一页
          </Button>
          <span className="mono text-xs">
            {page} / {totalPages}
          </span>
          <Button
            size="sm"
            variant="outline"
            disabled={page >= totalPages}
            onClick={() => setPage((p) => Math.min(totalPages, p + 1))}
          >
            下一页
          </Button>
        </div>
      </footer>
    </div>
  );
}
