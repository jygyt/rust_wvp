import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  AlertTriangle,
  CircleCheck,
  CircleOff,
  FolderTree,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Send,
  Shield,
  Square,
  Trash2,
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
type PlatformRow = {
  id: string;
  name: string;
  server_id: string;
  server_domain: string;
  server_ip: string;
  server_port: number;
  local_id: string;
  local_domain: string;
  username: string;
  has_password: boolean;
  transport: "UDP" | "TCP";
  expires: number;
  keepalive_interval: number;
  charset: string;
  enabled: boolean;
  gatekeeper_mode: boolean;
  gatekeeper_ip: string;
  gatekeeper_port_min: number;
  gatekeeper_port_max: number;
  status: "online" | "registering" | "offline" | "error";
  last_register: number | null;
  last_keepalive: number | null;
  last_error: string;
  channel_count: number;
  active_pushes: number;
};

type MappedRow = {
  channel_id: string;
  mapped_code: string;
  mapped_name: string;
  parent_group: string;
  civil_code: string;
};

type CascadeSession = {
  id: string;
  platform_id: string;
  platform_name: string;
  channel_id: string;
  mapped_code: string;
  call_id: string;
  kind: "play" | "playback";
  stream_id: string;
  ssrc: string;
  dst_ip: string;
  dst_port: number;
  src_port: number | null;
  last_info: string;
  started_at: number;
};

const statusMeta: Record<string, { label: string; cls: string }> = {
  online: { label: "已注册在线", cls: "online" },
  registering: { label: "注册中", cls: "pending" },
  offline: { label: "离线", cls: "unconfigured" },
  error: { label: "异常", cls: "offline" },
};

async function cascadeApi<T>(path: string, data?: unknown): Promise<T> {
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
    const txt = await res.text();
    let extra = "";
    try {
      const j = JSON.parse(txt) as { conflicts?: string[] };
      if (j.conflicts?.length) {
        extra = `：冲突编号 ${j.conflicts.join("、")}`;
      }
    } catch {
      /* ignore */
    }
    throw Error(
      ((
        {
          400: "请检查 20 位国标编号、10 位域编码、IPv4 地址、端口与必填密码",
          403: "没有国标级联管理权限",
          404: "上级平台或会话不存在",
          409: "平台 ID 或通道映射国标编号存在冲突" + extra,
        } as Record<number, string>
      )[res.status] || "国标级联服务暂不可用"),
    );
  }
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

function default20Code(ch: Channel, idx: number): string {
  if (/^[0-9]{20}$/.test(ch.code)) return ch.code;
  return `340200000013200${String(10000 + idx).slice(-5)}`;
}

export function Cascade({
  canAdd,
  channels,
}: {
  canAdd: boolean;
  channels: Channel[];
}) {
  const [subTab, setSubTab] = useState<"platforms" | "sessions">("platforms");
  const [platforms, setPlatforms] = useState<PlatformRow[] | null>(null);
  const [platTotal, setPlatTotal] = useState<number | null>(null);
  const [platCounts, setPlatCounts] = useState<{
    total: number;
    online: number;
    offline: number;
  } | null>(null);
  const [sessions, setSessions] = useState<CascadeSession[] | null>(null);
  const [q, setQ] = useState("");
  const [statusFilter, setStatusFilter] = useState("all");
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(25);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [updated, setUpdated] = useState("");
  const [busy, setBusy] = useState(false);
  const reqSeq = useRef(0);

  // Platform modal
  const platDialog = useRef<HTMLDialogElement>(null);
  const [editing, setEditing] = useState<PlatformRow | null>(null);
  const [fId, setFId] = useState("");
  const [fName, setFName] = useState("");
  const [fServerId, setFServerId] = useState("");
  const [fServerDomain, setFServerDomain] = useState("");
  const [fServerIp, setFServerIp] = useState("");
  const [fServerPort, setFServerPort] = useState("5060");
  const [fLocalId, setFLocalId] = useState("34020000002000000001");
  const [fLocalDomain, setFLocalDomain] = useState("3402000000");
  const [fUser, setFUser] = useState("");
  const [fPass, setFPass] = useState("");
  const [fTransport, setFTransport] = useState<"UDP" | "TCP">("UDP");
  const [fExpires, setFExpires] = useState("3600");
  const [fKeepalive, setFKeepalive] = useState("60");
  const [fEnabled, setFEnabled] = useState(true);
  const [fGk, setFGk] = useState(false);
  const [fGkIp, setFGkIp] = useState("");
  const [fGkMin, setFGkMin] = useState("31000");
  const [fGkMax, setFGkMax] = useState("31100");
  const [fErr, setFErr] = useState("");

  // Channel authorization drawer/modal
  const authDialog = useRef<HTMLDialogElement>(null);
  const [authPlat, setAuthPlat] = useState<PlatformRow | null>(null);
  const [draftMap, setDraftMap] = useState<Map<string, MappedRow>>(new Map());
  const [authErr, setAuthErr] = useState("");
  const [authQ, setAuthQ] = useState("");
  const [authOnlyBound, setAuthOnlyBound] = useState(false);

  const load = useCallback(async () => {
    const seq = ++reqSeq.current;
    try {
      const qs = new URLSearchParams({
        page: String(subTab === "platforms" ? page : 1),
        page_size: String(pageSize),
      });
      if (subTab === "platforms") {
        if (q.trim()) qs.set("q", q.trim());
        if (statusFilter !== "all") qs.set("status", statusFilter);
      }
      const [pl, ss] = await Promise.all([
        cascadeApi<
          | PlatformRow[]
          | {
              items: PlatformRow[];
              total: number;
              counts?: { total: number; online: number; offline: number };
            }
        >("cascade/platforms?" + qs.toString()),
        cascadeApi<CascadeSession[]>("cascade/sessions"),
      ]);
      if (seq !== reqSeq.current) return;
      if (Array.isArray(pl)) {
        setPlatforms(pl);
        setPlatTotal(pl.length);
      } else {
        setPlatforms(pl.items);
        setPlatTotal(pl.total);
        if (pl.counts) setPlatCounts(pl.counts);
      }
      setSessions(ss);
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      if (seq === reqSeq.current) setError((e as Error).message);
    }
  }, [subTab, page, pageSize, q, statusFilter]);

  useEffect(() => {
    void load();
  }, [load]);
  useVisibleInterval(() => void load(), 8000);

  const filteredSessions = useMemo(() => {
    if (!sessions) return null;
    const kw = q.trim().toLowerCase();
    if (!kw) return sessions;
    return sessions.filter((s) =>
      (s.platform_name + s.mapped_code + s.stream_id + s.dst_ip)
        .toLowerCase()
        .includes(kw),
    );
  }, [sessions, q]);

  const pagedSessions = useMemo(() => {
    if (!filteredSessions) return null;
    const start = (page - 1) * pageSize;
    return filteredSessions.slice(start, start + pageSize);
  }, [filteredSessions, page, pageSize]);

  const filteredAuthChannels = useMemo(() => {
    const kw = authQ.trim().toLowerCase();
    return channels.filter((ch) => {
      if (authOnlyBound && !draftMap.has(ch.id)) return false;
      if (!kw) return true;
      return (ch.name + ch.code + (ch.device_name ?? "") + (ch.civil_code ?? ""))
        .toLowerCase()
        .includes(kw);
    });
  }, [channels, authQ, authOnlyBound, draftMap]);

  const conflictCodes = useMemo(() => {
    const counts = new Map<string, number>();
    draftMap.forEach((v) => {
      const c = v.mapped_code.trim();
      if (c) counts.set(c, (counts.get(c) ?? 0) + 1);
    });
    const dup = new Set<string>();
    counts.forEach((n, code) => {
      if (n > 1) dup.add(code);
    });
    return dup;
  }, [draftMap]);

  function openNew() {
    setEditing(null);
    setFId("");
    setFName("");
    setFServerId("");
    setFServerDomain("");
    setFServerIp("");
    setFServerPort("5060");
    setFLocalId("34020000002000000001");
    setFLocalDomain("3402000000");
    setFUser("");
    setFPass("");
    setFTransport("UDP");
    setFExpires("3600");
    setFKeepalive("60");
    setFEnabled(true);
    setFGk(false);
    setFGkIp("");
    setFGkMin("31000");
    setFGkMax("31100");
    setFErr("");
    platDialog.current?.showModal();
  }

  function openEdit(p: PlatformRow) {
    setEditing(p);
    setFId(p.id);
    setFName(p.name);
    setFServerId(p.server_id);
    setFServerDomain(p.server_domain);
    setFServerIp(p.server_ip);
    setFServerPort(String(p.server_port));
    setFLocalId(p.local_id);
    setFLocalDomain(p.local_domain);
    setFUser(p.username);
    setFPass("");
    setFTransport(p.transport);
    setFExpires(String(p.expires));
    setFKeepalive(String(p.keepalive_interval));
    setFEnabled(p.enabled);
    setFGk(p.gatekeeper_mode);
    setFGkIp(p.gatekeeper_ip);
    setFGkMin(String(p.gatekeeper_port_min));
    setFGkMax(String(p.gatekeeper_port_max));
    setFErr("");
    platDialog.current?.showModal();
  }

  async function submitPlatform(e: React.FormEvent) {
    e.preventDefault();
    setFErr("");
    setBusy(true);
    try {
      const payload = {
        id: fId.trim(),
        name: fName.trim(),
        server_id: fServerId.trim(),
        server_domain: fServerDomain.trim(),
        server_ip: fServerIp.trim(),
        server_port: Number(fServerPort),
        local_id: fLocalId.trim(),
        local_domain: fLocalDomain.trim(),
        username: fUser.trim(),
        password: fPass.trim() || undefined,
        transport: fTransport,
        expires: Number(fExpires),
        keepalive_interval: Number(fKeepalive),
        enabled: fEnabled,
        gatekeeper_mode: fGk,
        gatekeeper_ip: fGkIp.trim(),
        gatekeeper_port_min: Number(fGkMin),
        gatekeeper_port_max: Number(fGkMax),
      };
      if (editing) {
        await cascadeApi(`cascade/platforms/${editing.id}/update`, payload);
        setNotice(`已更新上级平台「${fName.trim()}」`);
      } else {
        await cascadeApi("cascade/platforms", { ...payload, password: fPass.trim() });
        setNotice(`已添加上级平台「${fName.trim()}」`);
      }
      platDialog.current?.close();
      await load();
    } catch (err) {
      setFErr((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function openAuth(p: PlatformRow) {
    setAuthPlat(p);
    setAuthErr("");
    setAuthQ("");
    setAuthOnlyBound(false);
    try {
      const rows = await cascadeApi<MappedRow[]>(
        `cascade/platforms/${p.id}/channels`,
      );
      setDraftMap(new Map(rows.map((r) => [r.channel_id, r])));
      authDialog.current?.showModal();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  function toggleChannel(ch: Channel, idx: number) {
    setDraftMap((prev) => {
      const next = new Map(prev);
      if (next.has(ch.id)) {
        next.delete(ch.id);
      } else {
        next.set(ch.id, {
          channel_id: ch.id,
          mapped_code: default20Code(ch, idx),
          mapped_name: ch.name,
          parent_group: "",
          civil_code: ch.civil_code ?? "",
        });
      }
      return next;
    });
  }

  function editMapped(
    chId: string,
    field: "mapped_code" | "mapped_name" | "civil_code",
    value: string,
  ) {
    setDraftMap((prev) => {
      const cur = prev.get(chId);
      if (!cur) return prev;
      const next = new Map(prev);
      next.set(chId, { ...cur, [field]: value });
      return next;
    });
  }

  async function saveAuth() {
    if (!authPlat) return;
    if (conflictCodes.size > 0) {
      setAuthErr(`存在重复的 20 位上级映射编码：${Array.from(conflictCodes).join("、")}`);
      return;
    }
    setBusy(true);
    setAuthErr("");
    try {
      const items = Array.from(draftMap.values());
      await cascadeApi(`cascade/platforms/${authPlat.id}/channels`, { items });
      authDialog.current?.close();
      setNotice(`已保存「${authPlat.name}」通道授权（${items.length} 路）`);
      await load();
    } catch (e) {
      setAuthErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function actionPlatform(p: PlatformRow, kind: "reconnect" | "push-catalog") {
    setError("");
    setNotice("");
    try {
      await cascadeApi(`cascade/platforms/${p.id}/${kind}`, {});
      setNotice(
        kind === "reconnect"
          ? `已触发「${p.name}」重新注册`
          : `已向「${p.name}」推送虚拟目录`,
      );
      setTimeout(() => void load(), 400);
    } catch (e) {
      setError((e as Error).message);
    }
  }

  async function removePlatform(p: PlatformRow) {
    if (
      !(await confirmAction({
        title: `删除上级平台「${p.name}」`,
        description: "删除后将向该上级平台注销并立即断开所有级联推流。",
        confirmText: "确认删除",
        destructive: true,
      }))
    )
      return;
    try {
      await cascadeApi(`cascade/platforms/${p.id}/delete`, {});
      setNotice(`已删除上级平台「${p.name}」`);
      await load();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  async function stopSession(s: CascadeSession) {
    try {
      await cascadeApi(`cascade/sessions/${s.id}/stop`, {});
      setNotice(`已断开级联推流 ${s.mapped_code}`);
      await load();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  return (
    <section className="panel" aria-label="国标级联">
      <div className="filter-bar">
        <div className="filter-chips" role="group" aria-label="级联视图">
          <button
            type="button"
            aria-pressed={subTab === "platforms"}
            onClick={() => {
              setSubTab("platforms");
              setPage(1);
            }}
          >
            <FolderTree size={14} /> 上级平台 ({platCounts?.total ?? platTotal ?? "—"})
          </button>
          <button
            type="button"
            aria-pressed={subTab === "sessions"}
            onClick={() => {
              setSubTab("sessions");
              setPage(1);
            }}
          >
            <Activity size={14} /> 级联活跃推流 ({sessions?.length ?? "—"})
          </button>
        </div>
        <div className="search-box">
          <Search size={14} />
          <Input
            aria-label="搜索级联平台或推流"
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setPage(1);
            }}
            placeholder={
              subTab === "platforms"
                ? "搜索平台名称、国标 ID 或地址"
                : "搜索平台名、映射编号或目标 IP"
            }
          />
        </div>
        {subTab === "platforms" && (
          <div className="filter-chips" role="group" aria-label="平台状态">
            {(
              [
                ["all", "全部", platCounts?.total],
                ["online", "在线", platCounts?.online],
                ["offline", "离线", platCounts?.offline],
              ] as const
            ).map(([k, label, cnt]) => (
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
                {cnt !== undefined ? ` (${cnt})` : ""}
              </button>
            ))}
          </div>
        )}
        <div className="flex gap-2 ml-auto">
          <Button variant="outline" size="sm" onClick={() => void load()}>
            <RefreshCw size={14} /> 刷新
          </Button>
          {canAdd && (
            <Button size="sm" onClick={openNew}>
              <Plus size={14} /> 新增上级平台
            </Button>
          )}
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
          <Banner variant="error" onRetry={() => void load()} className="mb-0">
            {error}
          </Banner>
        </div>
      )}

      {subTab === "platforms" ? (
        <div className="scroll">
          <table>
            <thead>
              <tr>
                <th>平台与状态</th>
                <th>上级国标 ID / 地址</th>
                <th>网闸适配</th>
                <th className="num">授权通道</th>
                <th className="num">活跃推流</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {!platforms ? (
                <TableSkeleton cols={6} rows={3} />
              ) : (
                platforms.map((p) => {
                    const st = statusMeta[p.status] ?? statusMeta.offline;
                    return (
                      <tr key={p.id}>
                        <td>
                          <div className="flex flex-col gap-0.5">
                            <span className="font-medium">{p.name}</span>
                            <span className={"presence " + st.cls}>
                              {p.status === "online" ? (
                                <CircleCheck size={13} />
                              ) : (
                                <CircleOff size={13} />
                              )}
                              {st.label}
                              {!p.enabled ? "（已禁用）" : ""}
                              {p.last_error ? ` · ${p.last_error}` : ""}
                            </span>
                          </div>
                        </td>
                        <td className="mono text-xs">
                          <div>{p.server_id}</div>
                          <div className="text-[var(--muted-foreground)]">
                            {p.transport} · {p.server_ip}:{p.server_port}
                          </div>
                        </td>
                        <td className="text-xs">
                          {p.gatekeeper_mode ? (
                            <span className="session-tag inline-flex items-center gap-1 mono">
                              <Shield size={11} /> {p.gatekeeper_ip || "默认"} :{" "}
                              {p.gatekeeper_port_min}-{p.gatekeeper_port_max}
                            </span>
                          ) : (
                            "—"
                          )}
                        </td>
                        <td className="num text-xs">{p.channel_count}</td>
                        <td className="num text-xs">{p.active_pushes}</td>
                        <td>
                          <div className="ov-row-actions">
                            {canAdd && (
                              <>
                                <Button
                                  size="sm"
                                  variant="outline"
                                  onClick={() => void openAuth(p)}
                                >
                                  <FolderTree size={13} /> 通道授权
                                </Button>
                                <Button
                                  size="sm"
                                  variant="outline"
                                  onClick={() => void actionPlatform(p, "reconnect")}
                                >
                                  <RefreshCw size={13} /> 重连
                                </Button>
                                <Button
                                  size="sm"
                                  variant="outline"
                                  disabled={p.status !== "online"}
                                  onClick={() => void actionPlatform(p, "push-catalog")}
                                >
                                  <Send size={13} /> 推目录
                                </Button>
                                <Button
                                  size="sm"
                                  variant="outline"
                                  onClick={() => openEdit(p)}
                                >
                                  <Pencil size={13} /> 编辑
                                </Button>
                                <Button
                                  size="sm"
                                  variant="outline"
                                  aria-label={`删除 ${p.name}`}
                                  onClick={() => void removePlatform(p)}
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
          {platforms?.length === 0 && (
            <EmptyState
              compact
              icon={<FolderTree size={20} />}
              title={
                q || statusFilter !== "all"
                  ? "未找到匹配的上级平台"
                  : "暂无上级级联平台"
              }
              description={
                q || statusFilter !== "all"
                  ? "请调整搜索关键词或状态筛选。"
                  : "配置上级国标平台与通道映射后，可同时向多个上级推送实时流、回放与云台控制。"
              }
              action={
                q || statusFilter !== "all" ? (
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => {
                      setQ("");
                      setStatusFilter("all");
                      setPage(1);
                    }}
                  >
                    清空筛选
                  </Button>
                ) : canAdd ? (
                  <Button size="sm" onClick={openNew}>
                    新增第一个上级平台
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
                <th>上级平台</th>
                <th>映射编号 / 类型</th>
                <th>本地源流 / SSRC</th>
                <th>目标地址</th>
                <th className="num">网闸源端口</th>
                <th>最近 INFO 流控</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {(pagedSessions ?? []).map((s) => (
                <tr key={s.id}>
                  <td>{s.platform_name}</td>
                  <td className="mono text-xs">
                    <div>{s.mapped_code}</div>
                    <span className="session-tag">
                      {s.kind === "playback" ? "录像回放" : "实时复用"}
                    </span>
                  </td>
                  <td className="mono text-xs">
                    <div>{s.stream_id}</div>
                    <div className="text-[var(--muted-foreground)]">SSRC {s.ssrc}</div>
                  </td>
                  <td className="mono text-xs">
                    {s.dst_ip}:{s.dst_port}
                  </td>
                  <td className="num text-xs">{s.src_port ?? "—"}</td>
                  <td className="mono text-xs">{s.last_info || "—"}</td>
                  <td>
                    {canAdd && (
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => void stopSession(s)}
                      >
                        <Square size={12} /> 断开
                      </Button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {filteredSessions?.length === 0 && (
            <EmptyState
              compact
              icon={<Activity size={20} />}
              title={q ? "未找到匹配的活跃推流" : "当前无活跃级联推流"}
              description={
                q
                  ? "请清空搜索关键词重试。"
                  : "当上级平台点播或回放已授权通道时，活跃推流会话将在此实时展示。"
              }
            />
          )}
        </div>
      )}

      <PaginationBar
        total={subTab === "platforms" ? platTotal : (filteredSessions?.length ?? null)}
        unit={subTab === "platforms" ? "个上级平台" : "路活跃推流"}
        page={page}
        pageSize={pageSize}
        onPageChange={setPage}
        onPageSizeChange={(sz) => {
          setPageSize(sz);
          setPage(1);
        }}
        extra={
          `· 活跃推流 ${sessions?.length ?? "—"} 路${updated ? ` · 上次更新 ${updated}` : ""}`
        }
      />

      <dialog ref={platDialog} aria-label="上级平台配置" style={{ maxWidth: 640, width: "92vw" }}>
        <form onSubmit={submitPlatform}>
          <div className="row">
            <h1>{editing ? `编辑上级平台 · ${editing.name}` : "新增上级国标平台"}</h1>
            <button type="button" aria-label="关闭" onClick={() => platDialog.current?.close()}>
              <X />
            </button>
          </div>
          <div className="grid grid-cols-2 gap-3 mt-2">
            <label>
              平台名称
              <Input required value={fName} onChange={(e) => setFName(e.target.value)} placeholder="例如 省厅总平台" />
            </label>
            <label>
              传输协议
              <Select
                className="policy w-full"
                value={fTransport}
                onChange={(e) => setFTransport(e.target.value as "UDP" | "TCP")}
              >
                <option value="UDP">UDP</option>
                <option value="TCP">TCP</option>
              </Select>
            </label>
            <label>
              上级 SIP 国标编号（20 位）
              <Input required pattern="[0-9]{20}" maxLength={20} value={fServerId} onChange={(e) => setFServerId(e.target.value)} placeholder="11000000002000000001" />
            </label>
            <label>
              上级 SIP 域（10 位）
              <Input required pattern="[0-9]{10}" maxLength={10} value={fServerDomain} onChange={(e) => setFServerDomain(e.target.value)} placeholder="1100000000" />
            </label>
            <label>
              上级 SIP IPv4 地址
              <Input required value={fServerIp} onChange={(e) => setFServerIp(e.target.value)} placeholder="10.0.0.100" />
            </label>
            <label>
              上级 SIP 端口
              <Input required type="number" min={1} max={65535} value={fServerPort} onChange={(e) => setFServerPort(e.target.value)} />
            </label>
            <label>
              本级上报国标编号（20 位）
              <Input required pattern="[0-9]{20}" maxLength={20} value={fLocalId} onChange={(e) => setFLocalId(e.target.value)} />
            </label>
            <label>
              本级 SIP 域（10 位）
              <Input required pattern="[0-9]{10}" maxLength={10} value={fLocalDomain} onChange={(e) => setFLocalDomain(e.target.value)} />
            </label>
            <label>
              鉴权用户名（留空默认本级编号）
              <Input value={fUser} onChange={(e) => setFUser(e.target.value)} />
            </label>
            <label>
              鉴权密码{editing ? "（留空保留原密码）" : ""}
              <Input required={!editing} type="password" value={fPass} onChange={(e) => setFPass(e.target.value)} />
            </label>
            <label>
              注册有效期（秒）
              <Input type="number" min={60} max={86400} value={fExpires} onChange={(e) => setFExpires(e.target.value)} />
            </label>
            <label>
              心跳周期（秒）
              <Input type="number" min={5} max={600} value={fKeepalive} onChange={(e) => setFKeepalive(e.target.value)} />
            </label>
          </div>
          <div className="flex flex-wrap gap-4 mt-3 text-xs">
            <label className="flex items-center gap-1.5">
              <input type="checkbox" checked={fEnabled} onChange={(e) => setFEnabled(e.target.checked)} />
              启用级联注册
            </label>
            <label className="flex items-center gap-1.5">
              <input type="checkbox" checked={fGk} onChange={(e) => setFGk(e.target.checked)} />
              启用网闸出口模式（固定端口段 + 地址改写）
            </label>
          </div>
          {fGk && (
            <div className="grid grid-cols-3 gap-2 mt-2">
              <label>
                网闸映射出口 IP
                <Input value={fGkIp} onChange={(e) => setFGkIp(e.target.value)} placeholder="192.168.88.10" />
              </label>
              <label>
                固定源端口起
                <Input type="number" min={1024} max={65535} value={fGkMin} onChange={(e) => setFGkMin(e.target.value)} />
              </label>
              <label>
                固定源端口止
                <Input type="number" min={1024} max={65535} value={fGkMax} onChange={(e) => setFGkMax(e.target.value)} />
              </label>
            </div>
          )}
          {fErr && <p role="alert">{fErr}</p>}
          <Button disabled={busy} className="mt-5 w-full">
            {busy ? "保存中…" : "保存上级平台"}
          </Button>
        </form>
      </dialog>

      <dialog ref={authDialog} aria-label="通道授权与编号映射" style={{ maxWidth: 760, width: "94vw" }}>
        <div className="row">
          <h1>通道授权与编号映射 · {authPlat?.name}</h1>
          <button type="button" aria-label="关闭" onClick={() => authDialog.current?.close()}>
            <X />
          </button>
        </div>
        {conflictCodes.size > 0 && (
          <p className="mt-2 text-xs text-[var(--destructive)] inline-flex items-center gap-1" role="alert">
            <AlertTriangle size={14} /> 检测到重复映射编码：{Array.from(conflictCodes).join("、")}
          </p>
        )}
        {authErr && <p role="alert">{authErr}</p>}
        <div className="flex flex-wrap items-center gap-2 mt-3">
          <div className="search-box flex-1">
            <Search size={14} />
            <Input
              aria-label="筛选授权通道"
              value={authQ}
              onChange={(e) => setAuthQ(e.target.value)}
              placeholder="搜索本地通道名称、20 位编号、设备名或行政区划…"
            />
          </div>
          <label className="flex items-center gap-1.5 text-xs">
            <input
              type="checkbox"
              checked={authOnlyBound}
              onChange={(e) => setAuthOnlyBound(e.target.checked)}
            />
            仅看已授权 ({draftMap.size})
          </label>
        </div>
        <div className="scroll mt-3" style={{ maxHeight: "50vh" }}>
          <table>
            <thead>
              <tr>
                <th style={{ width: 38 }}>授权</th>
                <th>本地通道</th>
                <th>上级 20 位映射编号</th>
                <th>上报名称</th>
                <th>行政区划</th>
              </tr>
            </thead>
            <tbody>
              {filteredAuthChannels.map((ch, idx) => {
                const m = draftMap.get(ch.id);
                const dup = !!m && conflictCodes.has(m.mapped_code.trim());
                return (
                  <tr key={ch.id}>
                    <td>
                      <input
                        type="checkbox"
                        checked={!!m}
                        onChange={() => toggleChannel(ch, idx)}
                      />
                    </td>
                    <td className="text-xs">
                      <div>{ch.name}</div>
                      <div className="mono text-[var(--muted-foreground)]">{ch.code}</div>
                    </td>
                    <td>
                      {m ? (
                        <Input
                          className="h-8 mono text-xs"
                          style={dup ? { borderColor: "var(--destructive)" } : undefined}
                          maxLength={20}
                          value={m.mapped_code}
                          onChange={(e) => editMapped(ch.id, "mapped_code", e.target.value)}
                        />
                      ) : (
                        "—"
                      )}
                    </td>
                    <td>
                      {m ? (
                        <Input
                          className="h-8 text-xs"
                          value={m.mapped_name}
                          onChange={(e) => editMapped(ch.id, "mapped_name", e.target.value)}
                        />
                      ) : (
                        "—"
                      )}
                    </td>
                    <td>
                      {m ? (
                        <Input
                          className="h-8 mono text-xs"
                          value={m.civil_code}
                          onChange={(e) => editMapped(ch.id, "civil_code", e.target.value)}
                        />
                      ) : (
                        "—"
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
        <div className="flex items-center justify-between mt-4 text-xs">
          <span>已授权 {draftMap.size} / {channels.length} 路通道</span>
          <Button disabled={busy || conflictCodes.size > 0} onClick={() => void saveAuth()}>
            {busy ? "保存中…" : "保存通道授权"}
          </Button>
        </div>
      </dialog>
    </section>
  );
}
