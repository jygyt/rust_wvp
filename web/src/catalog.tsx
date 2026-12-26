import { useEffect, useMemo, useRef, useState } from "react";
import {
  Cctv,
  ChevronRight,
  FolderTree,
  Network,
  Plus,
  RefreshCw,
  Search,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { EmptyState } from "@/components/ui/primitives";

import { Select } from "@/components/ui/select";
import { useVirtualSlice } from "@/lib/use-virtual";
export const phases = {
  idle: "未同步",
  queued: "排队中",
  syncing: "同步中",
  complete: "同步完成",
  partial: "目录不完整",
  failed: "同步失败",
};

export type Channel = {
  id: string;
  device: string;
  code: string;
  parent: string;
  civil_code?: string;
  business_group?: string;
  source_type?: string;
  name: string;
  updated: string;
  status: "ON" | "OFF" | "UNKNOWN";
};

type TreeMode = "device" | "civil" | "group";

type TreeNode = {
  key: string;
  label: string;
  kind: string;
  count: number;
  children: TreeNode[];
  channels: { id: string }[];
};

type Source = {
  id: string;
  name: string;
  status: string;
  sync: keyof typeof phases;
};

function collectIds(node: TreeNode): Set<string> {
  const out = new Set<string>();
  for (const ch of node.channels) out.add(ch.id);
  for (const child of node.children) {
    for (const id of collectIds(child)) out.add(id);
  }
  return out;
}

function findNode(
  nodes: TreeNode[],
  path: string,
  prefix = "",
): TreeNode | null {
  for (const node of nodes) {
    const full = prefix ? `${prefix}/${node.key}` : node.key;
    if (full === path) return node;
    const hit = findNode(node.children, path, full);
    if (hit) return hit;
  }
  return null;
}

export function Catalog({
  devices,
  channels,
  syncRev = 0,
  sync,
  play,
  share,
  reload,
  canSync = true,
  canPlay = true,
}: {
  play: (c: Channel) => void;
  share?: (c: Channel) => void;
  reload?: () => void;
  devices: Source[];
  channels: Channel[];
  syncRev?: number;
  sync: (id: string) => Promise<void>;
  canSync?: boolean;
  canPlay?: boolean;
}) {
  const [mode, setMode] = useState<TreeMode>("device");
  const [treeNodes, setTreeNodes] = useState<TreeNode[]>([]);
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [selectedPath, setSelectedPath] = useState("");
  const [q, setQ] = useState("");
  const [page, go] = useState(0);
  const [pageSize, setPageSize] = useState(50);
  const [pageItems, setPageItems] = useState<Channel[] | null>(null);
  const [pageTotal, setPageTotal] = useState(0);
  const pageReqRef = useRef(0);

  const addRef = useRef<HTMLDialogElement>(null);
  const [mDevice, setMDevice] = useState("");
  const [mCode, setMCode] = useState("");
  const [mName, setMName] = useState("");
  const [mParent, setMParent] = useState("");
  const [mCivil, setMCivil] = useState("");
  const [mGroup, setMGroup] = useState("");
  const [mStatus, setMStatus] = useState("ON");
  const [mErr, setMErr] = useState("");
  const [mBusy, setMBusy] = useState(false);

  useEffect(() => {
    let active = true;
    void fetch(`/api/v1/channels/tree?mode=${mode}`)
      .then((r) => (r.ok ? r.json() : null))
      .then((data) => {
        if (!active || !data) return;
        setTreeNodes((data.nodes as TreeNode[]) ?? []);
      })
      .catch(() => {
        if (active) setTreeNodes([]);
      });
    return () => {
      active = false;
    };
  }, [mode, channels.length, syncRev]);

  const sources = useMemo(
    () => new Map(devices.map((d) => [d.id, d])),
    [devices],
  );

  const selectedIds = useMemo(() => {
    if (!selectedPath) return null;
    const node = findNode(treeNodes, selectedPath);
    return node ? collectIds(node) : new Set<string>();
  }, [treeNodes, selectedPath]);

  const selectedDevice =
    mode === "device" && selectedPath && !selectedPath.includes("/")
      ? sources.get(selectedPath)
      : undefined;

  const serverFilterParams = useMemo(() => {
    const qs = new URLSearchParams({
      page: String(page + 1),
      page_size: String(pageSize),
    });
    if (q.trim()) qs.set("q", q.trim());
    if (selectedPath && !selectedPath.includes("/")) {
      if (mode === "device") qs.set("device_id", selectedPath);
      else if (mode === "civil" && selectedPath !== "未分区划")
        qs.set("civil_code", selectedPath);
      else if (mode === "group" && selectedPath !== "未分组")
        qs.set("business_group", selectedPath);
    }
    return qs.toString();
  }, [page, pageSize, q, mode, selectedPath]);

  const useSubtreeClientFilter = Boolean(
    selectedPath &&
      (selectedPath.includes("/") ||
        (mode === "civil" && selectedPath === "未分区划") ||
        (mode === "group" && selectedPath === "未分组")),
  );

  useEffect(() => {
    if (useSubtreeClientFilter) {
      setPageItems(null);
      return;
    }
    const seq = ++pageReqRef.current;
    void fetch(`/api/v1/channels?${serverFilterParams}`)
      .then((r) => (r.ok ? r.json() : null))
      .then((data: { items?: Channel[]; total?: number } | null) => {
        if (seq !== pageReqRef.current || !data || !Array.isArray(data.items))
          return;
        setPageItems(data.items);
        setPageTotal(data.total ?? data.items.length);
      })
      .catch(() => {
        if (seq === pageReqRef.current) setPageItems(null);
      });
  }, [serverFilterParams, useSubtreeClientFilter, syncRev, channels.length]);

  const clientFiltered = useMemo(() => {
    if (!useSubtreeClientFilter && pageItems !== null) return [];
    return channels.filter((c) => {
      if (selectedIds && !selectedIds.has(c.id)) return false;
      const kw = q.trim().toLowerCase();
      if (!kw) return true;
      return (
        c.name +
        c.code +
        (c.civil_code ?? "") +
        (c.business_group ?? "") +
        (sources.get(c.device)?.name ?? "")
      )
        .toLowerCase()
        .includes(kw);
    });
  }, [useSubtreeClientFilter, pageItems, channels, selectedIds, q, sources]);

  const totalCount =
    !useSubtreeClientFilter && pageItems !== null
      ? pageTotal
      : clientFiltered.length;
  const pages = Math.max(1, Math.ceil(totalCount / pageSize));
  const index = Math.min(page, pages - 1);
  const visibleRows =
    !useSubtreeClientFilter && pageItems !== null
      ? pageItems
      : clientFiltered.slice(index * pageSize, index * pageSize + pageSize);
  const virt = useVirtualSlice(visibleRows.length, 44, 6);

  function toggleExpand(path: string) {
    setExpanded((old) => {
      const next = new Set(old);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  }

  function renderNodes(nodes: TreeNode[], prefix = "", depth = 0) {
    return nodes.map((node) => {
      const full = prefix ? `${prefix}/${node.key}` : node.key;
      const isOpen = expanded.has(full);
      const hasChildren = node.children.length > 0;
      return (
        <div key={full}>
          <button
            title={node.key}
            style={{ paddingLeft: `${8 + depth * 14}px` }}
            aria-expanded={hasChildren ? isOpen : undefined}
            aria-pressed={selectedPath === full}
            onClick={() => {
              setSelectedPath((cur) => (cur === full ? "" : full));
              go(0);
              if (hasChildren) toggleExpand(full);
            }}
          >
            {hasChildren ? (
              <ChevronRight size={14} />
            ) : (
              <FolderTree size={14} />
            )}
            <span>{node.label}</span>
            <b>{node.count}</b>
          </button>
          {hasChildren && isOpen && renderNodes(node.children, full, depth + 1)}
        </div>
      );
    });
  }

  function openManual() {
    setMErr("");
    if (!mDevice && devices.length) setMDevice(devices[0].id);
    addRef.current?.showModal();
  }

  async function submitManual(e: React.FormEvent) {
    e.preventDefault();
    setMBusy(true);
    setMErr("");
    try {
      const res = await fetch("/api/v1/channels", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          device_id: mDevice,
          code: mCode.trim(),
          name: mName.trim(),
          parent: mParent.trim(),
          civil_code: mCivil.trim(),
          business_group: mGroup.trim(),
          status: mStatus,
        }),
      });
      if (!res.ok) {
        if (res.status === 401) location.reload();
        throw Error(
          res.status === 409
            ? "该设备下已存在相同 20 位通道编号"
            : res.status === 400
              ? "请检查设备、20 位通道编号和名称"
              : "手工补充通道失败",
        );
      }
      setMCode("");
      setMName("");
      setMParent("");
      setMCivil("");
      setMGroup("");
      addRef.current?.close();
      reload?.();
    } catch (err) {
      setMErr((err as Error).message);
    } finally {
      setMBusy(false);
    }
  }

  return (
    <div className="catalog panel">
      <aside aria-label="目录分组树">
        <div className="tree-modes" role="group" aria-label="分组视图">
          {(
            [
              ["device", "按设备"],
              ["civil", "行政区划"],
              ["group", "业务分组"],
            ] as const
          ).map(([k, label]) => (
            <button
              key={k}
              type="button"
              aria-pressed={mode === k}
              onClick={() => {
                setMode(k);
                setSelectedPath("");
                setExpanded(new Set());
                go(0);
              }}
            >
              {label}
            </button>
          ))}
        </div>
        <button
          className="tree-root"
          aria-pressed={!selectedPath}
          onClick={() => {
            setSelectedPath("");
            go(0);
          }}
        >
          <Network size={16} />
          全部通道 <b>{channels.length}</b>
        </button>
        {renderNodes(treeNodes)}
      </aside>
      <section>
        <div className="filter-bar">
          <div className="search-box">
            <Search size={14} />
            <Input
              placeholder="搜索通道名称、编号、区划或分组"
              aria-label="搜索通道"
              value={q}
              onChange={(e) => {
                setQ(e.target.value);
                go(0);
              }}
            />
          </div>
          <div className="flex items-center gap-2 ml-auto flex-wrap">
            {selectedDevice && (
              <>
                <span className="text-xs text-muted-foreground">
                  {phases[selectedDevice.sync]}
                </span>
                {canSync && (
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={
                      selectedDevice.status !== "online" ||
                      ["queued", "syncing"].includes(selectedDevice.sync)
                    }
                    onClick={() => sync(selectedDevice.id)}
                  >
                    <RefreshCw size={13} />
                    同步目录
                  </Button>
                )}
              </>
            )}
            {canSync && (
              <Button size="sm" onClick={openManual}>
                <Plus size={14} />
                补充通道
              </Button>
            )}
          </div>
        </div>
        <div
          className="scroll"
          ref={virt.containerRef}
          onScroll={virt.onScroll}
        >
          <table>
            <thead>
              <tr>
                <th>通道名称</th>
                <th>国标编号</th>
                <th>所属设备</th>
                <th>区划 / 分组</th>
                <th>目录状态</th>
                <th>上次同步</th>
                <th className="text-right">操作</th>
              </tr>
            </thead>
            <tbody>
              {virt.topSpacer > 0 && (
                <tr aria-hidden="true">
                  <td
                    colSpan={7}
                    style={{ height: virt.topSpacer, padding: 0, border: 0 }}
                  />
                </tr>
              )}
              {visibleRows.slice(virt.startIndex, virt.endIndex).map((c) => {
                const source = sources.get(c.device);
                const groupMeta = [c.civil_code, c.business_group]
                  .filter(Boolean)
                  .join(" · ");
                const isVirtual = [
                  "proxy",
                  "push",
                  "jt808",
                  "onvif",
                  "vendor",
                ].includes(c.source_type ?? "");
                const statusText =
                  c.source_type === "push"
                    ? { ON: "推流中", OFF: "等待推流", UNKNOWN: "未知" }[
                        c.status
                      ]
                    : !isVirtual && source?.status !== "online"
                      ? "设备未连接"
                      : { ON: "在线", OFF: "离线", UNKNOWN: "未知" }[c.status];
                const statusCls =
                  statusText === "在线" || statusText === "推流中"
                    ? "online"
                    : statusText === "离线" || statusText === "设备未连接"
                      ? "offline"
                      : "unconfigured";
                return (
                  <tr key={c.id}>
                    <td>
                      <div className="flex items-center gap-1.5">
                        <Cctv
                          size={14}
                          className="text-muted-foreground shrink-0"
                        />
                        <span className="font-medium">{c.name}</span>
                        {c.source_type === "manual" && (
                          <span className="session-tag">手工</span>
                        )}
                        {c.source_type === "proxy" && (
                          <span className="session-tag">代理</span>
                        )}
                        {c.source_type === "push" && (
                          <span className="session-tag">推流</span>
                        )}
                        {c.source_type === "jt808" && (
                          <span className="session-tag">部标808</span>
                        )}
                        {c.source_type === "onvif" && (
                          <span className="session-tag">ONVIF</span>
                        )}
                        {c.source_type === "vendor" && (
                          <span className="session-tag">厂商SDK</span>
                        )}
                      </div>
                    </td>
                    <td className="mono text-xs text-muted-foreground">
                      {c.code}
                    </td>
                    <td className="text-xs">
                      {c.source_type === "proxy"
                        ? "拉流代理"
                        : c.source_type === "push"
                          ? "推流通道"
                          : c.source_type === "jt808"
                            ? `车载808 (${c.device})`
                            : c.source_type === "onvif"
                              ? `ONVIF (${c.device})`
                              : c.source_type === "vendor"
                                ? `厂商SDK (${c.device})`
                                : (source?.name ?? c.device)}
                    </td>
                    <td className="mono text-xs text-muted-foreground">
                      {groupMeta || "—"}
                    </td>
                    <td>
                      <span className={"presence " + statusCls}>
                        {statusText}
                      </span>
                    </td>
                    <td className="mono text-xs text-muted-foreground">
                      {new Date(
                        c.updated.replace(" ", "T") + "Z",
                      ).toLocaleString("zh-CN", { hour12: false })}
                    </td>
                    <td>
                      <div className="ov-row-actions justify-end">
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={
                            !canPlay ||
                            (!isVirtual && source?.status !== "online") ||
                            c.status === "OFF"
                          }
                          onClick={() => play(c)}
                        >
                          预览
                        </Button>
                        {canPlay && share && (
                          <Button
                            size="sm"
                            variant="ghost"
                            onClick={() => share(c)}
                          >
                            分享
                          </Button>
                        )}
                      </div>
                    </td>
                  </tr>
                );
              })}
              {virt.bottomSpacer > 0 && (
                <tr aria-hidden="true">
                  <td
                    colSpan={7}
                    style={{ height: virt.bottomSpacer, padding: 0, border: 0 }}
                  />
                </tr>
              )}
            </tbody>
          </table>
        </div>
        {!visibleRows.length && (
          <EmptyState
            compact
            icon={<Cctv size={20} />}
            title={q || selectedPath ? "没有匹配通道" : "暂无通道目录"}
            description={
              q || selectedPath
                ? "请尝试调整搜索词或切换到「全部通道」。"
                : "设备完成 SIP 注册后将自动查询目录，也可手工补充通道。"
            }
            action={
              q || selectedPath ? (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    setQ("");
                    setSelectedPath("");
                    go(0);
                  }}
                >
                  清空筛选
                </Button>
              ) : undefined
            }
          />
        )}
        <footer className="row">
          <span className="mono">共 {totalCount} 个通道</span>
          <div className="flex items-center gap-2 ml-auto">
            <Select
              className="policy text-xs"
              aria-label="通道每页条数"
              value={String(pageSize)}
              onChange={(e) => {
                setPageSize(Number(e.target.value) || 50);
                go(0);
              }}
            >
              <option value="25">25 条/页</option>
              <option value="50">50 条/页</option>
              <option value="100">100 条/页</option>
            </Select>
            <Button
              size="sm"
              variant="outline"
              disabled={!index}
              onClick={() => go(index - 1)}
            >
              上一页
            </Button>
            <span className="mono text-xs">
              {index + 1} / {pages}
            </span>
            <Button
              size="sm"
              variant="outline"
              disabled={index + 1 >= pages}
              onClick={() => go(index + 1)}
            >
              下一页
            </Button>
          </div>
        </footer>
      </section>

      <dialog ref={addRef} aria-label="手工补充通道">
        <form onSubmit={(e) => void submitManual(e)}>
          <div className="row">
            <h1>手工补充通道</h1>
            <button
              type="button"
              className="icon-btn"
              aria-label="关闭"
              onClick={() => addRef.current?.close()}
            >
              <X size={16} />
            </button>
          </div>
          <label>
            所属设备
            <Select
              className="policy w-full mt-2"
              value={mDevice}
              onChange={(e) => setMDevice(e.target.value)}
              required
            >
              {devices.map((d) => (
                <option key={d.id} value={d.id}>
                  {d.name} ({d.id})
                </option>
              ))}
            </Select>
          </label>
          <label>
            通道编号
            <Input
              required
              pattern="[0-9]{20}"
              maxLength={20}
              inputMode="numeric"
              value={mCode}
              onChange={(e) => setMCode(e.target.value)}
              placeholder="20 位国标数字编号"
            />
          </label>
          <label>
            通道名称
            <Input
              required
              maxLength={128}
              value={mName}
              onChange={(e) => setMName(e.target.value)}
              placeholder="例如，地下室东口"
            />
          </label>
          <label>
            父节点 ParentID（可选）
            <Input
              maxLength={64}
              value={mParent}
              onChange={(e) => setMParent(e.target.value)}
              placeholder="留空默认所属设备"
            />
          </label>
          <label>
            行政区划 CivilCode（可选）
            <Input
              maxLength={32}
              value={mCivil}
              onChange={(e) => setMCivil(e.target.value)}
              placeholder="例如，340202"
            />
          </label>
          <label>
            业务分组 BusinessGroupID（可选）
            <Input
              maxLength={64}
              value={mGroup}
              onChange={(e) => setMGroup(e.target.value)}
              placeholder="例如，BG-PARK-01"
            />
          </label>
          <label>
            初始状态
            <Select
              className="policy w-full mt-2"
              value={mStatus}
              onChange={(e) => setMStatus(e.target.value)}
            >
              <option value="ON">在线 ON</option>
              <option value="OFF">离线 OFF</option>
              <option value="UNKNOWN">未知</option>
            </Select>
          </label>
          {mErr && <p role="alert">{mErr}</p>}
          <Button className="mt-6 w-full" disabled={mBusy || !devices.length}>
            {mBusy ? "保存中…" : "保存通道"}
          </Button>
        </form>
      </dialog>
    </div>
  );
}
