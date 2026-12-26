import { useCallback, useEffect, useRef, useState } from "react";
import {
  Car,
  CircleCheck,
  CircleOff,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Search,
  Trash2,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Banner, EmptyState, TableSkeleton } from "@/components/ui/primitives";
import type { Channel } from "./catalog";

import { Select } from "@/components/ui/select";
import { confirmAction } from "@/components/ui/confirm-dialog";
import { useVisibleInterval } from "@/lib/use-interval";
type TerminalRow = {
  id: string;
  phone: string;
  name: string;
  plate_no: string;
  plate_color: number;
  protocol_version: "2013" | "2019";
  channel_count: number;
  gb_device_id: string;
  status: "online" | "offline";
  last_seen: number | null;
  last_lng: number | null;
  last_lat: number | null;
  created: string;
};

type GwStatus = {
  listen_808: string | null;
  listen_1078: string | null;
  connected: number;
  active_streams: number;
};

async function jtApi<T>(path: string, data?: unknown): Promise<T> {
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
          400: "请检查终端手机号（6-20 位数字）、通道数（1-16）与 20 位国标映射 ID",
          403: "没有操作权限",
          404: "终端不存在",
          409: "终端手机号或国标映射 ID 已存在",
        } as Record<number, string>
      )[res.status] || "JT/T 808 网关暂不可用",
    );
  }
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

export function Jt808Panel({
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
  const [rows, setRows] = useState<TerminalRow[] | null>(null);
  const [total, setTotal] = useState(0);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(25);
  const [gw, setGw] = useState<GwStatus | null>(null);
  const [q, setQ] = useState("");
  const [filter, setFilter] = useState("all");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const reqSeq = useRef(0);

  const dialog = useRef<HTMLDialogElement>(null);
  const [editing, setEditing] = useState<TerminalRow | null>(null);
  const [fPhone, setFPhone] = useState("");
  const [fName, setFName] = useState("");
  const [fPlate, setFPlate] = useState("");
  const [fVer, setFVer] = useState<"2013" | "2019">("2019");
  const [fChCnt, setFChCnt] = useState("4");
  const [fGbId, setFGbId] = useState("");
  const [fErr, setFErr] = useState("");

  const load = useCallback(async () => {
    const seq = ++reqSeq.current;
    try {
      const qs = new URLSearchParams({
        page: String(page),
        page_size: String(pageSize),
        q: q.trim(),
        status: filter,
      });
      const [list, st] = await Promise.all([
        jtApi<TerminalRow[] | { items: TerminalRow[]; total: number }>(
          "jt808/terminals?" + qs.toString(),
        ),
        jtApi<GwStatus>("jt808/status"),
      ]);
      if (seq !== reqSeq.current) return;
      if (Array.isArray(list)) {
        setRows(list);
        setTotal(list.length);
      } else {
        setRows(list.items);
        setTotal(list.total);
      }
      setGw(st);
      setError("");
    } catch (e) {
      if (seq === reqSeq.current) setError((e as Error).message);
    }
  }, [page, pageSize, q, filter]);

  useEffect(() => {
    void load();
  }, [load]);
  useVisibleInterval(() => void load(), 10000);

  const filtered = rows;
  const totalPages = Math.max(1, Math.ceil(total / pageSize));

  function openNew() {
    setEditing(null);
    setFPhone("");
    setFName("");
    setFPlate("");
    setFVer("2019");
    setFChCnt("4");
    setFGbId("");
    setFErr("");
    dialog.current?.showModal();
  }

  function openEdit(r: TerminalRow) {
    setEditing(r);
    setFPhone(r.phone);
    setFName(r.name);
    setFPlate(r.plate_no);
    setFVer(r.protocol_version);
    setFChCnt(String(r.channel_count));
    setFGbId(r.gb_device_id);
    setFErr("");
    dialog.current?.showModal();
  }

  async function save(e: React.FormEvent) {
    e.preventDefault();
    setFErr("");
    setBusy(true);
    try {
      if (editing) {
        await jtApi(`jt808/terminals/${editing.id}/update`, {
          name: fName.trim(),
          plate_no: fPlate.trim(),
          protocol_version: fVer,
          channel_count: Number(fChCnt),
        });
        setNotice(`已更新部标终端「${fName.trim()}」`);
      } else {
        await jtApi("jt808/terminals", {
          phone: fPhone.trim(),
          name: fName.trim(),
          plate_no: fPlate.trim(),
          protocol_version: fVer,
          channel_count: Number(fChCnt),
          gb_device_id: fGbId.trim(),
        });
        setNotice(`已登记部标终端「${fName.trim()}」并生成统一通道`);
      }
      dialog.current?.close();
      await load();
      onChanged();
    } catch (err) {
      setFErr((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function remove(r: TerminalRow) {
    if (
      !(await confirmAction({
        title: `删除车载部标终端「${r.name}」`,
        description: "将同时移除该终端关联的所有虚拟国标通道。",
        confirmText: "确认删除",
        destructive: true,
      }))
    )
      return;
    try {
      await jtApi(`jt808/terminals/${r.id}/delete`, {});
      setNotice(`已删除部标终端「${r.name}」`);
      await load();
      onChanged();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  function previewFirst(r: TerminalRow) {
    const ch = channels.find((c) => c.device === r.gb_device_id) ?? {
      id: `jtch-${r.gb_device_id}-01`,
      device: r.gb_device_id,
      code: r.gb_device_id,
      parent: r.gb_device_id,
      source_type: "jt808",
      name: `${r.name}-CH1`,
      updated: new Date().toISOString(),
      status: "ON" as const,
    };
    onPlay(ch);
  }

  return (
    <>
      <div className="filter-bar">
        <div className="search-box">
          <Search size={15} />
          <Input
            aria-label="搜索车载部标终端"
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setPage(1);
            }}
            placeholder="搜索车牌号、终端手机号或国标映射 ID"
          />
        </div>
        <div className="filter-chips" role="group" aria-label="部标状态">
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
              aria-pressed={filter === k}
              onClick={() => {
                setFilter(k);
                setPage(1);
              }}
            >
              {label}
            </button>
          ))}
        </div>
        <div className="flex flex-wrap items-center gap-2 ml-auto text-xs">
          {gw && (
            <span className="session-tag mono">
              808: {gw.listen_808 ?? "待启动"} · 1078:{" "}
              {gw.listen_1078 ?? "待启动"} · 连接 {gw.connected}
            </span>
          )}
          <Button size="sm" variant="outline" onClick={() => void load()}>
            <RefreshCw size={14} />
          </Button>
          {canAdd && (
            <Button size="sm" onClick={openNew}>
              <Plus size={14} /> 登记 808 终端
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

      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>终端 / 车牌与状态</th>
              <th>SIM 手机号</th>
              <th>协议版本</th>
              <th>转国标设备 ID</th>
              <th className="num">通道数</th>
              <th>最新定位</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {!filtered ? (
              <TableSkeleton cols={7} rows={3} />
            ) : (
              filtered.map((r) => (
                  <tr key={r.id}>
                    <td>
                      <div className="flex flex-col gap-0.5">
                        <span className="inline-flex items-center gap-1.5">
                          <Car size={15} /> {r.name}
                          {r.plate_no && (
                            <span className="session-tag">{r.plate_no}</span>
                          )}
                        </span>
                        <span
                          className={
                            "presence " +
                            (r.status === "online" ? "online" : "offline")
                          }
                        >
                          {r.status === "online" ? (
                            <CircleCheck size={12} />
                          ) : (
                            <CircleOff size={12} />
                          )}
                          {r.status === "online" ? "在线" : "离线"}
                        </span>
                      </div>
                    </td>
                    <td className="mono text-xs">{r.phone}</td>
                    <td className="mono text-xs">JT/T 808-{r.protocol_version}</td>
                    <td className="mono text-xs">{r.gb_device_id}</td>
                    <td className="num text-xs">{r.channel_count}</td>
                    <td className="mono text-xs">
                      {r.last_lng != null && r.last_lat != null
                        ? `${r.last_lng.toFixed(4)}, ${r.last_lat.toFixed(4)}`
                        : "—"}
                    </td>
                    <td>
                      <div className="ov-row-actions">
                        {canPlay && (
                          <Button
                            size="sm"
                            variant="outline"
                            onClick={() => previewFirst(r)}
                          >
                            <Play size={13} /> 预览 CH1
                          </Button>
                        )}
                        {canAdd && (
                          <>
                            <Button
                              size="sm"
                              variant="outline"
                              onClick={() => openEdit(r)}
                            >
                              <Pencil size={13} /> 配置
                            </Button>
                            <Button
                              size="sm"
                              variant="outline"
                              aria-label={`删除 ${r.name}`}
                              onClick={() => void remove(r)}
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
        {filtered?.length === 0 && (
          <EmptyState
            compact
            icon={<Car size={20} />}
            title={q || filter !== "all" ? "未找到匹配部标终端" : "暂无 JT/T 808 车载终端"}
            description="支持部标 2013/2019 终端自动注册接入，或手工预登记并映射 20 位国标编码。"
            action={
              canAdd ? (
                <Button size="sm" onClick={openNew}>
                  登记第一台部标终端
                </Button>
              ) : undefined
            }
          />
        )}
      </div>
      <footer className="row">
        <span className="mono">共 {filtered ? total : "—"} 台车载部标 808 终端</span>
        <div className="flex items-center gap-2 ml-auto">
          <Select
            className="policy text-xs"
            aria-label="部标终端每页条数"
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

      <dialog ref={dialog} aria-label="JT/T 808 终端参数配置">
        <form onSubmit={save}>
          <div className="row">
            <h1>{editing ? `配置终端 · ${editing.phone}` : "登记 JT/T 808 终端"}</h1>
            <button
              type="button"
              aria-label="关闭"
              onClick={() => dialog.current?.close()}
            >
              <X />
            </button>
          </div>
          {!editing && (
            <label>
              终端 SIM 手机号（6–20 位数字）
              <Input
                required
                inputMode="numeric"
                value={fPhone}
                onChange={(e) => setFPhone(e.target.value)}
                placeholder="例如 13800138001"
              />
            </label>
          )}
          <label>
            终端名称
            <Input
              required
              maxLength={80}
              value={fName}
              onChange={(e) => setFName(e.target.value)}
              placeholder="例如 巡逻车 01"
            />
          </label>
          <label>
            车牌号
            <Input
              value={fPlate}
              onChange={(e) => setFPlate(e.target.value)}
              placeholder="例如 京A88888"
            />
          </label>
          <div className="grid grid-cols-2 gap-2">
            <label>
              部标协议版本
              <Select
                className="policy w-full"
                value={fVer}
                onChange={(e) => setFVer(e.target.value as "2013" | "2019")}
              >
                <option value="2019">JT/T 808-2019</option>
                <option value="2013">JT/T 808-2013</option>
              </Select>
            </label>
            <label>
              逻辑视频通道数（1–16）
              <Input
                type="number"
                min={1}
                max={16}
                value={fChCnt}
                onChange={(e) => setFChCnt(e.target.value)}
              />
            </label>
          </div>
          {!editing && (
            <label>
              映射 20 位国标设备 ID（留空自动派生）
              <Input
                maxLength={20}
                pattern="^$|[0-9]{20}"
                value={fGbId}
                onChange={(e) => setFGbId(e.target.value)}
                placeholder="留空自动生成 8080000000..."
              />
            </label>
          )}
          {fErr && <p role="alert">{fErr}</p>}
          <Button disabled={busy} className="mt-5 w-full">
            {busy ? "保存中…" : "保存终端参数"}
          </Button>
        </form>
      </dialog>
    </>
  );
}
