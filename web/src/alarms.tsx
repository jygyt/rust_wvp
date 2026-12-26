import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  Bell,
  Check,
  CheckCheck,
  Film,
  Image as ImageIcon,
  RefreshCw,
  Search,
  ShieldCheck,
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
import { useVisibleInterval } from "@/lib/use-interval";
type AlarmRow = {
  id: string;
  device_id: string;
  device_name: string;
  channel_id: string;
  channel_name: string;
  channel_code: string;
  alarm_time: string;
  alarm_epoch: number;
  alarm_priority: string;
  alarm_method: string;
  alarm_type: string;
  description: string;
  longitude: number | null;
  latitude: number | null;
  status: "pending" | "confirmed" | "resolved";
  confirmed_by: string;
  confirmed_at: number | null;
  has_snapshot: boolean;
  record_id: string;
  created: string;
};

type DeviceLite = {
  id: string;
  name: string;
  status: string;
  alarm_subscribed?: boolean;
};

const priorityMeta: Record<string, { label: string; cls: string }> = {
  "1": { label: "一级（紧急）", cls: "offline" },
  "2": { label: "二级（重要）", cls: "pending" },
  "3": { label: "三级（一般）", cls: "pending" },
  "4": { label: "四级（提示）", cls: "unconfigured" },
};

const methodLabels: Record<string, string> = {
  "1": "电话报警",
  "2": "设备报警",
  "3": "短信报警",
  "4": "GPS 报警",
  "5": "视频报警",
  "6": "设备故障",
  "7": "其他报警",
};

const statusMeta: Record<string, { label: string; cls: string }> = {
  pending: { label: "待处置", cls: "offline" },
  confirmed: { label: "已确认", cls: "pending" },
  resolved: { label: "已解决", cls: "online" },
};

async function alarmApi<T>(path: string, data?: unknown): Promise<T> {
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
          400: "请求参数有误",
          403: "没有操作权限",
          404: "目标记录不存在",
          409: "设备当前未连接，无法下发订阅",
        } as Record<number, string>
      )[res.status] || "告警服务暂不可用",
    );
  }
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

export type AlarmRecordJump = {
  channelId: string;
  alarmTime?: string;
  recordId?: string;
};

export function Alarms({
  devices,
  canAdd,
  onOpenRecords,
  onRefreshDevices,
}: {
  devices: DeviceLite[];
  canAdd: boolean;
  onOpenRecords: (target?: AlarmRecordJump) => void;
  onRefreshDevices: () => void;
}) {
  const [rows, setRows] = useState<AlarmRow[] | null>(null);
  const [total, setTotal] = useState<number | null>(null);
  const [counts, setCounts] = useState<{
    all: number;
    pending: number;
    confirmed: number;
    resolved: number;
  } | null>(null);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(50);
  const [statusFilter, setStatusFilter] = useState("all");
  const [deviceFilter, setDeviceFilter] = useState("");
  const [q, setQ] = useState("");
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [detail, setDetail] = useState<AlarmRow | null>(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [updated, setUpdated] = useState("");
  const [busy, setBusy] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const reqSeq = useRef(0);

  const load = useCallback(async () => {
    const seq = ++reqSeq.current;
    try {
      const qs = new URLSearchParams({
        page: String(page),
        page_size: String(pageSize),
      });
      if (statusFilter !== "all") qs.set("status", statusFilter);
      if (deviceFilter) qs.set("device_id", deviceFilter);
      if (q.trim()) qs.set("q", q.trim());
      const data = await alarmApi<
        | AlarmRow[]
        | {
            items: AlarmRow[];
            total: number;
            counts?: {
              all: number;
              pending: number;
              confirmed: number;
              resolved: number;
            };
          }
      >("alarms?" + qs.toString());
      if (seq !== reqSeq.current) return;
      const items = Array.isArray(data) ? data : data.items;
      setRows(items);
      setTotal(Array.isArray(data) ? data.length : data.total);
      if (!Array.isArray(data) && data.counts) setCounts(data.counts);
      setSelected((prev) => {
        const keep = new Set<string>();
        const ids = new Set(items.map((r) => r.id));
        prev.forEach((id) => {
          if (ids.has(id)) keep.add(id);
        });
        return keep;
      });
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      if (seq === reqSeq.current) setError((e as Error).message);
    }
  }, [page, pageSize, statusFilter, deviceFilter, q]);

  useEffect(() => {
    void load();
  }, [load]);
  useVisibleInterval(() => void load(), 10000);

  const filtered = rows;

  const allChecked =
    !!filtered?.length && filtered.every((r) => selected.has(r.id));

  function toggleAll() {
    if (!filtered?.length) return;
    if (allChecked) {
      setSelected(new Set());
    } else {
      setSelected(new Set(filtered.map((r) => r.id)));
    }
  }

  function toggleOne(id: string) {
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  async function batchConfirm(ids: string[], nextStatus: "confirmed" | "resolved") {
    if (!ids.length) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await alarmApi<{ updated: number }>("alarms/confirm", {
        ids,
        status: nextStatus,
      });
      setNotice(
        `已${nextStatus === "resolved" ? "标记解决" : "确认"} ${res.updated} 条告警`,
      );
      setSelected(new Set());
      if (detail && ids.includes(detail.id)) {
        setDetail({ ...detail, status: nextStatus });
      }
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function subscribeSelectedDevice() {
    if (!deviceFilter) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await alarmApi(`devices/${deviceFilter}/subscribe-alarm`, {});
      setNotice("已排队下发 SIP Alarm 告警订阅");
      onRefreshDevices();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  function openDetail(row: AlarmRow) {
    setDetail(row);
    dialog.current?.showModal();
  }

  const onlineDevices = devices.filter((d) => d.status === "online");

  return (
    <section className="panel" aria-label="告警中心">
      <div className="filter-bar">
        <div className="search-box">
          <Search size={15} />
          <Input
            aria-label="搜索告警内容或设备"
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setPage(1);
            }}
            placeholder="搜索设备、通道或告警描述"
          />
        </div>
        <Select
          aria-label="按设备筛选"
          className="policy text-xs"
          value={deviceFilter}
          onChange={(e) => {
            setDeviceFilter(e.target.value);
            setPage(1);
          }}
        >
          <option value="">全部设备</option>
          {devices.map((d) => (
            <option key={d.id} value={d.id}>
              {d.name} ({d.status === "online" ? "在线" : "离线"})
              {d.alarm_subscribed ? " · 已订阅" : ""}
            </option>
          ))}
        </Select>
        <div className="filter-chips" role="group" aria-label="处置状态">
          {(
            [
              ["all", "全部", counts?.all],
              ["pending", "待处置", counts?.pending],
              ["confirmed", "已确认", counts?.confirmed],
              ["resolved", "已解决", counts?.resolved],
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
        <div className="flex flex-wrap gap-2 ml-auto">
          {canAdd && deviceFilter && (
            <Button
              variant="outline"
              size="sm"
              disabled={
                busy || !onlineDevices.some((d) => d.id === deviceFilter)
              }
              onClick={() => void subscribeSelectedDevice()}
            >
              <Bell size={14} /> 订阅该设备告警
            </Button>
          )}
          <Button
            variant="outline"
            size="sm"
            onClick={() => void load()}
          >
            <RefreshCw size={14} /> 刷新
          </Button>
        </div>
      </div>

      {selected.size > 0 && canAdd && (
        <div className="batch-bar">
          <strong className="font-medium text-foreground">
            已选择 {selected.size} 条告警
          </strong>
          <Button
            size="sm"
            variant="outline"
            disabled={busy}
            onClick={() => void batchConfirm(Array.from(selected), "confirmed")}
          >
            <Check size={13} /> 批量确认
          </Button>
          <Button
            size="sm"
            disabled={busy}
            onClick={() => void batchConfirm(Array.from(selected), "resolved")}
          >
            <CheckCheck size={13} /> 批量解决
          </Button>
          <Button
            size="sm"
            variant="ghost"
            onClick={() => setSelected(new Set())}
          >
            取消选择
          </Button>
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

      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th style={{ width: 38 }}>
                <input
                  type="checkbox"
                  aria-label="全选告警"
                  checked={allChecked}
                  onChange={toggleAll}
                />
              </th>
              <th>告警时间</th>
              <th>级别 / 状态</th>
              <th>设备与通道</th>
              <th>方式与描述</th>
              <th>联动</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {!filtered ? (
              <TableSkeleton cols={7} rows={4} />
            ) : (
              filtered.map((row) => {
                  const pr = priorityMeta[row.alarm_priority] ?? priorityMeta["3"];
                  const st = statusMeta[row.status] ?? statusMeta.pending;
                  return (
                    <tr key={row.id}>
                      <td>
                        <input
                          type="checkbox"
                          aria-label={`选择告警 ${row.id}`}
                          checked={selected.has(row.id)}
                          onChange={() => toggleOne(row.id)}
                        />
                      </td>
                      <td className="mono text-xs">{row.alarm_time || "—"}</td>
                      <td>
                        <div className="flex flex-col gap-0.5 text-xs">
                          <span className={"presence " + pr.cls}>
                            <AlertTriangle size={12} /> {pr.label}
                          </span>
                          <span className={"presence " + st.cls}>{st.label}</span>
                        </div>
                      </td>
                      <td>
                        <div className="flex flex-col gap-0.5">
                          <span>{row.channel_name || row.device_name || row.device_id}</span>
                          <span className="mono text-xs text-[var(--muted-foreground)]">
                            {row.channel_code || row.device_id}
                          </span>
                        </div>
                      </td>
                      <td className="text-xs">
                        <div>
                          {methodLabels[row.alarm_method] ?? `方式 ${row.alarm_method}`}
                          {row.alarm_type ? ` · 类型 ${row.alarm_type}` : ""}
                        </div>
                        <div className="text-[var(--muted-foreground)]">
                          {row.description || "—"}
                        </div>
                      </td>
                      <td className="text-xs">
                        <div className="flex flex-wrap gap-1.5">
                          {row.has_snapshot && (
                            <span className="session-tag inline-flex items-center gap-1">
                              <ImageIcon size={11} /> 抓图
                            </span>
                          )}
                          {row.record_id && (
                            <span className="session-tag inline-flex items-center gap-1">
                              <Film size={11} /> 录像
                            </span>
                          )}
                          {!row.has_snapshot && !row.record_id && "—"}
                        </div>
                      </td>
                      <td>
                        <div className="ov-row-actions">
                          {(row.channel_id || row.record_id) && (
                            <Button
                              size="sm"
                              variant="outline"
                              title="定位到该告警通道与发生时间回放录像"
                              onClick={() =>
                                onOpenRecords({
                                  channelId: row.channel_id,
                                  alarmTime: row.alarm_time,
                                  recordId: row.record_id || undefined,
                                })
                              }
                            >
                              <Film size={12} /> 回放
                            </Button>
                          )}
                          <Button
                            size="sm"
                            variant="outline"
                            onClick={() => openDetail(row)}
                          >
                            详情
                          </Button>
                          {canAdd && row.status === "pending" && (
                            <Button
                              size="sm"
                              variant="outline"
                              disabled={busy}
                              onClick={() =>
                                void batchConfirm([row.id], "confirmed")
                              }
                            >
                              确认
                            </Button>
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
            icon={<ShieldCheck size={20} />}
            title={
              q || statusFilter !== "all" || deviceFilter
                ? "未找到匹配告警"
                : "当前无告警记录"
            }
            description={
              q || statusFilter !== "all" || deviceFilter
                ? "请调整搜索关键词、设备或处置状态筛选。"
                : "选择在线国标设备后可点击「订阅该设备告警」开始接收事件。"
            }
            action={
              q || statusFilter !== "all" || deviceFilter ? (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    setQ("");
                    setStatusFilter("all");
                    setDeviceFilter("");
                    setPage(1);
                  }}
                >
                  清空筛选
                </Button>
              ) : undefined
            }
          />
        )}
      </div>

      <PaginationBar
        total={total}
        unit="条告警"
        page={page}
        pageSize={pageSize}
        onPageChange={setPage}
        onPageSizeChange={(sz) => {
          setPageSize(sz);
          setPage(1);
        }}
        extra={
          counts && total !== null && counts.all !== total
            ? `（总计 ${counts.all} 条${updated ? ` · 上次更新 ${updated}` : ""}）`
            : updated
              ? `· 上次更新 ${updated}`
              : undefined
        }
      />

      <dialog ref={dialog} aria-label="告警详情与联动">
        <div className="row">
          <h1>告警详情与联动</h1>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭"
            onClick={() => dialog.current?.close()}
          >
            <X size={16} />
          </button>
        </div>
        {detail && (
          <div className="flex flex-col gap-3 mt-3 text-xs">
            <div className="ov-kv">
              <span>
                设备 <b>{detail.device_name || detail.device_id}</b>
              </span>
              <span>
                通道 <b className="mono">{detail.channel_code || "—"}</b>
              </span>
              <span>
                时间 <b className="mono">{detail.alarm_time || "—"}</b>
              </span>
              <span>
                处置人 <b>{detail.confirmed_by || "—"}</b>
              </span>
            </div>
            <p className="text-sm">{detail.description || "无附加描述"}</p>
            {detail.has_snapshot ? (
              <img
                src={`/api/v1/alarms/${detail.id}/snapshot`}
                alt="告警联动抓拍快照"
                className="w-full max-h-72 object-contain rounded border bg-[var(--video-bg)]"
              />
            ) : (
              <div className="p-6 text-center rounded border text-[var(--muted-foreground)]">
                暂无联动抓拍图（告警发生时通道须处于实时就绪状态）
              </div>
            )}
            <div className="flex flex-wrap gap-2 justify-between pt-2">
              <div className="flex gap-2">
                {(detail.channel_id || detail.record_id) && (
                  <Button
                    variant="outline"
                    onClick={() => {
                      dialog.current?.close();
                      onOpenRecords({
                        channelId: detail.channel_id,
                        alarmTime: detail.alarm_time,
                        recordId: detail.record_id || undefined,
                      });
                    }}
                  >
                    <Film size={14} /> 定位回放（{detail.alarm_time || "当前通道"}）
                  </Button>
                )}
              </div>
              <div className="flex gap-2">
                {canAdd && detail.status !== "confirmed" && detail.status !== "resolved" && (
                  <Button
                    variant="outline"
                    disabled={busy}
                    onClick={() => void batchConfirm([detail.id], "confirmed")}
                  >
                    确认告警
                  </Button>
                )}
                {canAdd && detail.status !== "resolved" && (
                  <Button
                    disabled={busy}
                    onClick={() => void batchConfirm([detail.id], "resolved")}
                  >
                    标记已解决
                  </Button>
                )}
              </div>
            </div>
          </div>
        )}
      </dialog>
    </section>
  );
}
