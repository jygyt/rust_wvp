import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Check,
  CircleCheck,
  CircleOff,
  Copy,
  KeyRound,
  Pause,
  Pencil,
  Play,
  Plus,
  Radio,
  RefreshCw,
  RotateCw,
  Search,
  Trash2,
  Video,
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
import type { Channel } from "./catalog";

import { Select } from "@/components/ui/select";
import { confirmAction } from "@/components/ui/confirm-dialog";
import { useVisibleInterval } from "@/lib/use-interval";
type ProxyRow = {
  id: string;
  channel_id: string;
  name: string;
  stream_id: string;
  url: string;
  rtp_type: number;
  enabled: boolean;
  on_demand: boolean;
  enable_hls: boolean;
  enable_mp4: boolean;
  gb_code: string;
  status: string;
  retries: number;
  last_error: string;
  last_online: number | null;
  created: string;
  updated: string;
};

type PushRow = {
  id: string;
  channel_id: string;
  name: string;
  stream_name: string;
  stream_id: string;
  key_preview: string;
  rtmp_url_template: string;
  rtsp_url_template: string;
  enabled: boolean;
  gb_code: string;
  online: boolean;
  last_publish: number | null;
  created: string;
  updated: string;
};

type PushSecret = {
  id: string;
  stream_id: string;
  publish_key: string;
  rtmp_url: string;
  rtsp_url: string;
};

const rtpLabels: Record<number, string> = {
  0: "TCP",
  1: "UDP",
  2: "组播",
};

const proxyStatusMeta: Record<string, { label: string; cls: string }> = {
  online: { label: "在线", cls: "online" },
  pulling: { label: "拉流中", cls: "pending" },
  reconnecting: { label: "重连中", cls: "pending" },
  paused: { label: "已手动停止", cls: "unconfigured" },
  stop_pending: { label: "等待停流", cls: "pending" },
  idle: { label: "空闲", cls: "unconfigured" },
  error: { label: "异常", cls: "offline" },
  disabled: { label: "已禁用", cls: "offline" },
};

async function streamApi<T>(path: string, data?: unknown): Promise<T> {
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
          400: "请检查输入格式（源地址需为 rtsp/rtsps/rtmp/rtmps，国标编码须为 20 位数字）",
          403: "没有操作权限",
          404: "目标流已不存在，请刷新列表",
          409: "流标识或国标编码已被占用，或通道已禁用",
          502: "媒体节点调用失败，请确认 ZLM 可达",
          503: "尚未配置媒体节点 data/zlm.json",
        } as Record<number, string>
      )[res.status] || "请求失败，请稍后重试",
    );
  }
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

export function Streams({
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
  const [mode, setMode] = useState<"proxy" | "push">("proxy");
  const [proxies, setProxies] = useState<ProxyRow[] | null>(null);
  const [pushes, setPushes] = useState<PushRow[] | null>(null);
  const [proxyTotal, setProxyTotal] = useState<number | null>(null);
  const [pushTotal, setPushTotal] = useState<number | null>(null);
  const [proxyCounts, setProxyCounts] = useState<{
    total: number;
    online: number;
    pulling: number;
    idle: number;
    error: number;
  } | null>(null);
  const [pushCounts, setPushCounts] = useState<{
    total: number;
    online: number;
    idle: number;
    disabled: number;
  } | null>(null);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(25);
  const [q, setQ] = useState("");
  const [filter, setFilter] = useState("all");
  const [error, setError] = useState("");
  const [creationError, setCreationError] = useState("");
  const [notice, setNotice] = useState("");
  const [updated, setUpdated] = useState("");
  const [busy, setBusy] = useState(false);
  const [copiedKey, setCopiedKey] = useState("");
  const reqSeq = useRef(0);

  // Proxy create/edit modal state
  const proxyDialog = useRef<HTMLDialogElement>(null);
  const [editingProxy, setEditingProxy] = useState<ProxyRow | null>(null);
  const [pName, setPName] = useState("");
  const [pUrl, setPUrl] = useState("");
  const [pRtp, setPRtp] = useState("0");
  const [pEnabled, setPEnabled] = useState(true);
  const [pOnDemand, setPOnDemand] = useState(false);
  const [pHls, setPHls] = useState(true);
  const [pMp4, setPMp4] = useState(false);
  const [pGb, setPGb] = useState("");
  const [pErr, setPErr] = useState("");

  // Push create/edit modal state
  const pushDialog = useRef<HTMLDialogElement>(null);
  const [editingPush, setEditingPush] = useState<PushRow | null>(null);
  const [sName, setSName] = useState("");
  const [sStreamName, setSStreamName] = useState("");
  const [sEnabled, setSEnabled] = useState(true);
  const [sGb, setSGb] = useState("");
  const [sErr, setSErr] = useState("");

  // Secret reveal dialog
  const secretDialog = useRef<HTMLDialogElement>(null);
  const [secretInfo, setSecretInfo] = useState<PushSecret | null>(null);
  const [secretErr, setSecretErr] = useState("");

  const load = useCallback(async () => {
    const seq = ++reqSeq.current;
    try {
      const pxQs = new URLSearchParams({
        page: String(mode === "proxy" ? page : 1),
        page_size: String(pageSize),
      });
      const psQs = new URLSearchParams({
        page: String(mode === "push" ? page : 1),
        page_size: String(pageSize),
      });
      if (mode === "proxy") {
        if (q.trim()) pxQs.set("q", q.trim());
        if (filter !== "all") pxQs.set("status", filter);
      } else {
        if (q.trim()) psQs.set("q", q.trim());
        if (filter !== "all") psQs.set("status", filter);
      }
      const [px, ps] = await Promise.all([
        streamApi<
          | ProxyRow[]
          | {
              items: ProxyRow[];
              total: number;
              counts?: {
                total: number;
                online: number;
                pulling: number;
                idle: number;
                error: number;
              };
            }
        >("streams/proxies?" + pxQs.toString()),
        streamApi<
          | PushRow[]
          | {
              items: PushRow[];
              total: number;
              counts?: {
                total: number;
                online: number;
                idle: number;
                disabled: number;
              };
            }
        >("streams/push?" + psQs.toString()),
      ]);
      if (seq !== reqSeq.current) return;
      if (Array.isArray(px)) {
        setProxies(px);
        setProxyTotal(px.length);
      } else {
        setProxies(px.items);
        setProxyTotal(px.total);
        if (px.counts) setProxyCounts(px.counts);
      }
      if (Array.isArray(ps)) {
        setPushes(ps);
        setPushTotal(ps.length);
      } else {
        setPushes(ps.items);
        setPushTotal(ps.total);
        if (ps.counts) setPushCounts(ps.counts);
      }
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      if (seq === reqSeq.current) setError((e as Error).message);
    }
  }, [mode, page, pageSize, q, filter]);

  useEffect(() => {
    void load();
  }, [load]);
  useVisibleInterval(() => void load(), 10000);

  const channelMap = useMemo(
    () => new Map(channels.map((c) => [c.id, c])),
    [channels],
  );

  const filteredProxies = proxies;
  const filteredPushes = pushes;

  async function copyText(id: string, value: string) {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedKey(id);
      setTimeout(() => setCopiedKey((v) => (v === id ? "" : v)), 1500);
    } catch {
      /* ignore */
    }
  }

  function openNewProxy() {
    setEditingProxy(null);
    setPName("");
    setPUrl("");
    setPRtp("0");
    setPEnabled(true);
    setPOnDemand(false);
    setPHls(true);
    setPMp4(false);
    setPGb("");
    setPErr("");
    proxyDialog.current?.showModal();
  }

  function openEditProxy(row: ProxyRow) {
    setEditingProxy(row);
    setPName(row.name);
    setPUrl(row.url);
    setPRtp(String(row.rtp_type));
    setPEnabled(row.enabled);
    setPOnDemand(row.on_demand);
    setPHls(row.enable_hls);
    setPMp4(row.enable_mp4);
    setPGb(row.gb_code);
    setPErr("");
    proxyDialog.current?.showModal();
  }

  async function submitProxy(e: React.FormEvent) {
    e.preventDefault();
    setPErr("");
    setBusy(true);
    try {
      const payload = {
        name: pName.trim(),
        url: pUrl.trim(),
        rtp_type: Number(pRtp),
        enabled: pEnabled,
        on_demand: pOnDemand,
        enable_hls: pHls,
        enable_mp4: pMp4,
        gb_code: pGb.trim(),
      };
      setCreationError("");
      if (editingProxy) {
        await streamApi(`streams/proxies/${editingProxy.id}/update`, payload);
        setNotice("拉流代理已更新");
      } else {
        const created = await streamApi<Pick<ProxyRow, "status" | "last_error">>("streams/proxies", payload);
        if (created.status === "error") {
          setNotice("");
          setCreationError(`代理已保存，启动失败。${created.last_error || "请检查媒体节点和拉流地址"}，修复后点击「拉流」。`);
        } else {
          setNotice("拉流代理已创建");
        }
      }
      proxyDialog.current?.close();
      await load();
      onChanged();
    } catch (err) {
      setPErr((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function toggleProxy(row: ProxyRow) {
    setCreationError("");
    setNotice("");
    setError("");
    try {
      const active =
        row.status === "online" ||
        row.status === "pulling" ||
        row.status === "reconnecting";
      await streamApi(
        `streams/proxies/${row.id}/${active ? "stop" : "start"}`,
        {},
      );
      setNotice(active ? "已停止拉流代理" : "已触发拉流代理");
      await load();
      onChanged();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  async function removeProxy(row: ProxyRow) {
    if (
      !(await confirmAction({
        title: `删除拉流代理「${row.name}」`,
        description: "删除后将中断关联预览与录像。",
        confirmText: "确认删除",
        destructive: true,
      }))
    )
      return;
    setError("");
    try {
      await streamApi(`streams/proxies/${row.id}/delete`, {});
      setNotice("拉流代理已删除");
      await load();
      onChanged();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  async function reconcileAll() {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await streamApi<{
        checked: number;
        online: number;
        reconnected: number;
        failed: number;
      }>("streams/reconcile", {});
      setNotice(
        `巡检完成：共 ${res.checked} 路，在线 ${res.online}，触发重连 ${res.reconnected}，失败 ${res.failed}`,
      );
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  function openNewPush() {
    setEditingPush(null);
    setSName("");
    setSStreamName("");
    setSEnabled(true);
    setSGb("");
    setSErr("");
    pushDialog.current?.showModal();
  }

  function openEditPush(row: PushRow) {
    setEditingPush(row);
    setSName(row.name);
    setSStreamName(row.stream_name);
    setSEnabled(row.enabled);
    setSGb(row.gb_code);
    setSErr("");
    pushDialog.current?.showModal();
  }

  async function submitPush(e: React.FormEvent) {
    e.preventDefault();
    setSErr("");
    setBusy(true);
    try {
      if (editingPush) {
        await streamApi(`streams/push/${editingPush.id}/update`, {
          name: sName.trim(),
          enabled: sEnabled,
          gb_code: sGb.trim(),
        });
        pushDialog.current?.close();
        setNotice("推流通道已更新");
      } else {
        const created = await streamApi<PushSecret>("streams/push", {
          name: sName.trim(),
          stream_name: sStreamName.trim(),
          enabled: sEnabled,
          gb_code: sGb.trim(),
        });
        pushDialog.current?.close();
        setSecretInfo(created);
        setSecretErr("");
        secretDialog.current?.showModal();
        setNotice("推流通道已创建，请及时复制推流凭据");
      }
      await load();
      onChanged();
    } catch (err) {
      setSErr((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function revealSecret(row: PushRow) {
    setSecretErr("");
    try {
      const info = await streamApi<PushSecret>(
        `streams/push/${row.id}/reveal`,
        {},
      );
      setSecretInfo(info);
      secretDialog.current?.showModal();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  async function rotateSecret(id: string) {
    if (
      !(await confirmAction({
        title: "轮换推流鉴权密钥",
        description: "轮换密钥后旧推流地址将立即失效，推流端需更换新密钥重连。",
        confirmText: "确认轮换",
        destructive: true,
      }))
    )
      return;
    setSecretErr("");
    setError("");
    try {
      const info = await streamApi<PushSecret>(`streams/push/${id}/rotate`, {});
      setSecretInfo(info);
      secretDialog.current?.showModal();
      setNotice("推流密钥已轮换");
      await load();
    } catch (e) {
      const msg = (e as Error).message;
      setSecretErr(msg);
      setError(msg);
    }
  }

  async function removePush(row: PushRow) {
    if (
      !(await confirmAction({
        title: `删除推流通道「${row.name}」`,
        description: "删除后该推流地址将立即停止鉴权并断开关联观看。",
        confirmText: "确认删除",
        destructive: true,
      }))
    )
      return;
    setError("");
    try {
      await streamApi(`streams/push/${row.id}/delete`, {});
      setNotice("推流通道已删除");
      await load();
      onChanged();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  function previewChannel(channelId: string, name: string, code: string, sourceType: string) {
    const ch = channelMap.get(channelId) ?? {
      id: channelId,
      device: sourceType === "proxy" ? "virtual-proxy" : "virtual-push",
      code,
      parent: sourceType === "proxy" ? "virtual-proxy" : "virtual-push",
      source_type: sourceType,
      name,
      updated: new Date().toISOString(),
      status: "ON" as const,
    };
    onPlay(ch);
  }

  return (
    <section className="panel" aria-label="推拉流管理">
      <div className="filter-bar">
        <div className="filter-chips" role="group" aria-label="流类型">
          <button
            type="button"
            aria-pressed={mode === "proxy"}
            onClick={() => {
              setMode("proxy");
              setFilter("all");
              setPage(1);
            }}
          >
            <Video size={14} /> 拉流代理 ({proxyCounts?.total ?? proxyTotal ?? "—"})
          </button>
          <button
            type="button"
            aria-pressed={mode === "push"}
            onClick={() => {
              setMode("push");
              setFilter("all");
              setPage(1);
            }}
          >
            <Radio size={14} /> 推流通道 ({pushCounts?.total ?? pushTotal ?? "—"})
          </button>
        </div>

        <div className="search-box">
          <Search size={15} />
          <Input
            aria-label="搜索流名称、地址或国标编码"
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setPage(1);
            }}
            placeholder="搜索名称、流标识、源地址或国标编码"
          />
        </div>

        <div className="filter-chips" role="group" aria-label="状态筛选">
          {(mode === "proxy"
            ? ([
                ["all", "全部", proxyCounts?.total],
                ["online", "在线", proxyCounts?.online],
                ["pulling", "拉流/重连", proxyCounts?.pulling],
                ["idle", "空闲/停止", proxyCounts?.idle],
                ["error", "异常/禁用", proxyCounts?.error],
              ] as const)
            : ([
                ["all", "全部", pushCounts?.total],
                ["online", "推流中", pushCounts?.online],
                ["idle", "等待推流", pushCounts?.idle],
                ["disabled", "已禁用", pushCounts?.disabled],
              ] as const)
          ).map(([k, label, cnt]) => (
            <button
              key={k}
              type="button"
              aria-pressed={filter === k}
              onClick={() => {
                setFilter(k);
                setPage(1);
              }}
            >
              {label}
              {cnt !== undefined ? ` (${cnt})` : ""}
            </button>
          ))}
        </div>

        <div className="flex flex-wrap gap-2 ml-auto">
          {canAdd && mode === "proxy" && (
            <Button size="sm" variant="outline" disabled={busy} onClick={reconcileAll}>
              <RefreshCw size={13} /> 巡检重连
            </Button>
          )}
          {canAdd && (
            <Button size="sm" onClick={mode === "proxy" ? openNewProxy : openNewPush}>
              <Plus size={14} />
              {mode === "proxy" ? "新增拉流代理" : "新增推流通道"}
            </Button>
          )}
        </div>
      </div>

      {creationError && (
        <div className="px-4 pt-3">
          <Banner variant="error" onDismiss={() => setCreationError("")} className="mb-0">
            {creationError}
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
      {error && (
        <div className="px-4 pt-3">
          <Banner variant="error" onRetry={() => void load()} className="mb-0">
            {error}
            {updated && `（上次成功 ${updated}）`}
          </Banner>
        </div>
      )}

      {mode === "proxy" ? (
        <div className="scroll">
          <table>
            <thead>
              <tr>
                <th>名称与状态</th>
                <th>国标编码</th>
                <th>源地址（脱敏）</th>
                <th>传输 / 模式</th>
                <th className="num">重连次数</th>
                <th className="text-right">操作</th>
              </tr>
            </thead>
            <tbody>
              {!filteredProxies ? (
                <TableSkeleton cols={6} rows={3} />
              ) : (
                filteredProxies.map((row) => {
                    const meta =
                      proxyStatusMeta[row.status] ?? proxyStatusMeta.idle;
                    const active =
                      row.status === "online" ||
                      row.status === "pulling" ||
                      row.status === "reconnecting";
                    return (
                      <tr key={row.id}>
                        <td>
                          <div className="flex flex-col gap-0.5">
                            <span>{row.name}</span>
                            <span className={"presence " + meta.cls}>
                              {row.status === "online" ? (
                                <CircleCheck size={13} />
                              ) : (
                                <CircleOff size={13} />
                              )}
                              {meta.label}
                              {row.last_error ? ` · ${row.last_error}` : ""}
                            </span>
                          </div>
                        </td>
                        <td className="mono">
                          {row.gb_code ? (
                            <button
                              type="button"
                              className="copy-id mono"
                              title="复制国标编码"
                              onClick={() =>
                                void copyText(row.id + "-gb", row.gb_code)
                              }
                            >
                              {row.gb_code}
                              {copiedKey === row.id + "-gb" ? (
                                <Check size={12} />
                              ) : (
                                <Copy size={12} />
                              )}
                            </button>
                          ) : (
                            "—"
                          )}
                        </td>
                        <td className="mono text-xs" title={row.url}>
                          {row.url}
                        </td>
                        <td className="text-xs">
                          {rtpLabels[row.rtp_type] ?? "TCP"} ·{" "}
                          {row.on_demand ? "按需" : "常驻"}
                          {row.enable_hls ? " · HLS" : ""}
                          {row.enable_mp4 ? " · MP4" : ""}
                        </td>
                        <td className="num text-xs">{row.retries}</td>
                        <td>
                          <div className="ov-row-actions justify-end">
                            {canPlay && (
                              <Button
                                size="sm"
                                variant="outline"
                                disabled={!row.enabled || row.status === "paused" || row.status === "stop_pending"}
                                onClick={() =>
                                  previewChannel(
                                    row.channel_id,
                                    row.name,
                                    row.gb_code || row.stream_id,
                                    "proxy",
                                  )
                                }
                              >
                                <Play size={13} /> 预览
                              </Button>
                            )}
                            {canAdd && (
                              <>
                                <Button
                                  size="sm"
                                  variant="ghost"
                                  disabled={!row.enabled || row.status === "stop_pending"}
                                  onClick={() => void toggleProxy(row)}
                                >
                                  {active ? (
                                    <>
                                      <Pause size={13} /> 停止
                                    </>
                                  ) : (
                                    <>
                                      <Play size={13} /> 拉流
                                    </>
                                  )}
                                </Button>
                                <Button
                                  size="sm"
                                  variant="ghost"
                                  onClick={() => openEditProxy(row)}
                                >
                                  <Pencil size={13} /> 编辑
                                </Button>
                                <Button
                                  size="sm"
                                  variant="ghost"
                                  aria-label={`删除 ${row.name}`}
                                  title="删除拉流代理"
                                  onClick={() => void removeProxy(row)}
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
          {filteredProxies?.length === 0 && (
            <EmptyState
              compact
              icon={<Video size={20} />}
              title={
                q || filter !== "all" ? "未找到匹配的拉流代理" : "暂无拉流代理配置"
              }
              description={
                q || filter !== "all"
                  ? "请调整搜索关键词或状态筛选。"
                  : "配置 RTSP/RTMP 源地址后可支持按需拉流、断源重连并映射到统一通道。"
              }
              action={
                q || filter !== "all" ? (
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => {
                      setQ("");
                      setFilter("all");
                      setPage(1);
                    }}
                  >
                    清空筛选
                  </Button>
                ) : canAdd ? (
                  <Button size="sm" onClick={openNewProxy}>
                    新增第一路拉流代理
                  </Button>
                ) : undefined
              }
            />
          )}
        </div>
      ) : (
        <div className="scroll">
          <table>
            <thead>
              <tr>
                <th>名称与状态</th>
                <th>流标识</th>
                <th>国标编码</th>
                <th>鉴权密钥</th>
                <th className="text-right">操作</th>
              </tr>
            </thead>
            <tbody>
              {!filteredPushes ? (
                <TableSkeleton cols={5} rows={3} />
              ) : (
                filteredPushes.map((row) => (
                    <tr key={row.id}>
                      <td>
                        <div className="flex flex-col gap-0.5">
                          <span>{row.name}</span>
                          <span
                            className={
                              "presence " +
                              (!row.enabled
                                ? "offline"
                                : row.online
                                  ? "online"
                                  : "pending")
                            }
                          >
                            {row.online ? (
                              <CircleCheck size={13} />
                            ) : (
                              <CircleOff size={13} />
                            )}
                            {!row.enabled
                              ? "已禁用"
                              : row.online
                                ? "推流中"
                                : "等待推流"}
                          </span>
                        </div>
                      </td>
                      <td className="mono text-xs">{row.stream_id}</td>
                      <td className="mono">
                        {row.gb_code ? (
                          <button
                            type="button"
                            className="copy-id mono"
                            title="复制国标编码"
                            onClick={() =>
                              void copyText(row.id + "-gb", row.gb_code)
                            }
                          >
                            {row.gb_code}
                            {copiedKey === row.id + "-gb" ? (
                              <Check size={12} />
                            ) : (
                              <Copy size={12} />
                            )}
                          </button>
                        ) : (
                          "—"
                        )}
                      </td>
                      <td className="mono text-xs">{row.key_preview}</td>
                      <td>
                        <div className="ov-row-actions justify-end">
                          {canPlay && (
                            <Button
                              size="sm"
                              variant="outline"
                              disabled={!row.enabled}
                              onClick={() =>
                                previewChannel(
                                  row.channel_id,
                                  row.name,
                                  row.gb_code || row.stream_id,
                                  "push",
                                )
                              }
                            >
                              <Play size={13} /> 预览
                            </Button>
                          )}
                          {canAdd && (
                            <>
                              <Button
                                size="sm"
                                variant="outline"
                                onClick={() => void revealSecret(row)}
                              >
                                <KeyRound size={13} /> 凭据
                              </Button>
                              <Button
                                size="sm"
                                variant="ghost"
                                onClick={() => void rotateSecret(row.id)}
                              >
                                <RotateCw size={13} /> 轮换
                              </Button>
                              <Button
                                size="sm"
                                variant="ghost"
                                onClick={() => openEditPush(row)}
                              >
                                <Pencil size={13} /> 编辑
                              </Button>
                              <Button
                                size="sm"
                                variant="ghost"
                                aria-label={`删除 ${row.name}`}
                                title="删除推流通道"
                                onClick={() => void removePush(row)}
                              >
                                <Trash2 size={13} />
                              </Button>
                            </>
                          )}
                        </div>
                      </td>
                    </tr>
                  ))
              )}
            </tbody>
          </table>
          {filteredPushes?.length === 0 && (
            <EmptyState
              compact
              icon={<Radio size={20} />}
              title={
                q || filter !== "all" ? "未找到匹配的推流通道" : "暂无推流通道配置"
              }
              description={
                q || filter !== "all"
                  ? "请调整搜索关键词或状态筛选。"
                  : "创建推流通道以分配独立鉴权密钥并绑定国标编码。"
              }
              action={
                q || filter !== "all" ? (
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => {
                      setQ("");
                      setFilter("all");
                      setPage(1);
                    }}
                  >
                    清空筛选
                  </Button>
                ) : canAdd ? (
                  <Button size="sm" onClick={openNewPush}>
                    新增第一路推流通道
                  </Button>
                ) : undefined
              }
            />
          )}
        </div>
      )}

      <PaginationBar
        total={mode === "proxy" ? proxyTotal : pushTotal}
        unit={mode === "proxy" ? "路拉流代理" : "路推流通道"}
        page={page}
        pageSize={pageSize}
        onPageChange={setPage}
        onPageSizeChange={(sz) => {
          setPageSize(sz);
          setPage(1);
        }}
        extra={updated ? `· 上次更新 ${updated}` : undefined}
      />

      <dialog ref={proxyDialog} aria-label="拉流代理配置">
        <form onSubmit={submitProxy}>
          <div className="row">
            <h1>{editingProxy ? "编辑拉流代理" : "新增拉流代理"}</h1>
            <button
              type="button"
              aria-label="关闭"
              onClick={() => proxyDialog.current?.close()}
            >
              <X />
            </button>
          </div>
          <label>
            通道名称
            <Input
              required
              maxLength={80}
              value={pName}
              onChange={(e) => setPName(e.target.value)}
              placeholder="例如，南门 RTSP 枪机"
            />
          </label>
          <label>
            源流地址
            <Input
              required={!editingProxy}
              maxLength={512}
              value={pUrl}
              onChange={(e) => setPUrl(e.target.value)}
              placeholder="rtsp:// 或 rtmp:// 地址（留空或保持脱敏串则不改密码）"
            />
          </label>
          <label>
            传输方式
            <Select
              className="policy w-full"
              value={pRtp}
              onChange={(e) => setPRtp(e.target.value)}
            >
              <option value="0">RTSP TCP</option>
              <option value="1">RTSP UDP</option>
              <option value="2">组播（Multicast）</option>
            </Select>
          </label>
          <label>
            绑定 20 位国标编码（可选，用于转国标级联）
            <Input
              maxLength={20}
              inputMode="numeric"
              pattern="^$|[0-9]{20}"
              value={pGb}
              onChange={(e) => setPGb(e.target.value)}
              placeholder="留空则暂不绑定国标编码"
            />
          </label>
          <div className="flex flex-wrap gap-4 mt-3 text-sm">
            <label className="flex items-center gap-2">
              <input
                type="checkbox"
                checked={pEnabled}
                onChange={(e) => setPEnabled(e.target.checked)}
              />
              启用代理
            </label>
            <label className="flex items-center gap-2">
              <input
                type="checkbox"
                checked={pOnDemand}
                onChange={(e) => setPOnDemand(e.target.checked)}
              />
              按需拉流
            </label>
            <label className="flex items-center gap-2">
              <input
                type="checkbox"
                checked={pHls}
                onChange={(e) => setPHls(e.target.checked)}
              />
              转 HLS
            </label>
            <label className="flex items-center gap-2">
              <input
                type="checkbox"
                checked={pMp4}
                onChange={(e) => setPMp4(e.target.checked)}
              />
              ZLM 直录 MP4
            </label>
          </div>
          {pErr && <p role="alert">{pErr}</p>}
          <Button disabled={busy} className="mt-6 w-full">
            {busy ? "保存中…" : "保存拉流代理"}
          </Button>
        </form>
      </dialog>

      <dialog ref={pushDialog} aria-label="推流通道配置">
        <form onSubmit={submitPush}>
          <div className="row">
            <h1>{editingPush ? "编辑推流通道" : "新增推流通道"}</h1>
            <button
              type="button"
              aria-label="关闭"
              onClick={() => pushDialog.current?.close()}
            >
              <X />
            </button>
          </div>
          <label>
            通道名称
            <Input
              required
              maxLength={80}
              value={sName}
              onChange={(e) => setSName(e.target.value)}
              placeholder="例如，移动布控推流 01"
            />
          </label>
          {!editingPush && (
            <label>
              流标识（字母/数字/_/-，2–48 位）
              <Input
                required
                minLength={2}
                maxLength={48}
                pattern="[a-zA-Z0-9_-]{2,48}"
                value={sStreamName}
                onChange={(e) => setSStreamName(e.target.value)}
                placeholder="例如，uav01"
              />
            </label>
          )}
          <label>
            绑定 20 位国标编码（可选，用于转国标级联）
            <Input
              maxLength={20}
              inputMode="numeric"
              pattern="^$|[0-9]{20}"
              value={sGb}
              onChange={(e) => setSGb(e.target.value)}
              placeholder="留空则暂不绑定国标编码"
            />
          </label>
          <label className="flex items-center gap-2 mt-3 text-sm">
            <input
              type="checkbox"
              checked={sEnabled}
              onChange={(e) => setSEnabled(e.target.checked)}
            />
            允许该通道推流（取消勾选将拒绝 on_publish 并断开预览）
          </label>
          {sErr && <p role="alert">{sErr}</p>}
          <Button disabled={busy} className="mt-6 w-full">
            {busy ? "保存中…" : "保存推流通道"}
          </Button>
        </form>
      </dialog>

      <dialog ref={secretDialog} aria-label="推流鉴权凭据">
        <div className="row">
          <h1>推流鉴权凭据</h1>
          <button
            type="button"
            aria-label="关闭"
            onClick={() => secretDialog.current?.close()}
          >
            <X />
          </button>
        </div>
        {secretInfo && (
          <div className="flex flex-col gap-3 mt-4 text-xs">
            <p className="text-[var(--muted-foreground)]">
              流标识：<span className="mono">{secretInfo.stream_id}</span>
              。请通过 RTMP/RTSP 推流并携带 <code>token</code>{" "}
              鉴权参数，切勿泄漏密钥。
            </p>
            <div className="share-created">
              <code className="mono">{secretInfo.rtmp_url}</code>
              <Button
                size="sm"
                variant="outline"
                onClick={() => void copyText("rtmp", secretInfo.rtmp_url)}
              >
                {copiedKey === "rtmp" ? (
                  <Check size={13} />
                ) : (
                  <Copy size={13} />
                )}
                复制 RTMP
              </Button>
            </div>
            <div className="share-created">
              <code className="mono">{secretInfo.rtsp_url}</code>
              <Button
                size="sm"
                variant="outline"
                onClick={() => void copyText("rtsp", secretInfo.rtsp_url)}
              >
                {copiedKey === "rtsp" ? (
                  <Check size={13} />
                ) : (
                  <Copy size={13} />
                )}
                复制 RTSP
              </Button>
            </div>
            <div className="flex items-center justify-between pt-2">
              <Button
                variant="outline"
                onClick={() => void rotateSecret(secretInfo.id)}
              >
                <RotateCw size={13} /> 立即轮换密钥
              </Button>
              <Button onClick={() => secretDialog.current?.close()}>完成</Button>
            </div>
          </div>
        )}
        {secretErr && <p role="alert">{secretErr}</p>}
      </dialog>
    </section>
  );
}
