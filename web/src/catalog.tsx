import { useEffect, useMemo, useRef, useState } from "react";
import {
  Cctv,
  ChevronRight,
  FolderTree,
  Network,
  Pencil,
  Play,
  Share2,
  Plus,
  RefreshCw,
  Search,
  Sparkles,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Banner, EmptyState, PaginationBar, TableSkeleton } from "@/components/ui/primitives";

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
  device_name?: string;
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
};

type Source = {
  id: string;
  name: string;
  status: string;
  sync: keyof typeof phases;
};

type CascadePlatformLite = {
  id: string;
  name: string;
  server_id: string;
  status: string;
  enabled: boolean;
};

function generateGb20Code(civil = "") {
  const prefix = /^[0-9]{6,8}$/.test(civil.trim())
    ? civil.trim().padEnd(10, "0")
    : "3402000000";
  const seq = String(Math.floor(100000 + Math.random() * 899999));
  return `${prefix}1310${seq}`;
}

export function Catalog({
  devices,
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
  const [pageData, setPageData] = useState<{
    query: string; items: Channel[]; total: number; updated: string;
  }>();
  const [pageError, setPageError] = useState("");
  const [treeError, setTreeError] = useState(false);
  const [retry, setRetry] = useState(0);
  const [treeLoaded, setTreeLoaded] = useState(false);

  const addRef = useRef<HTMLDialogElement>(null);
  const editRef = useRef<HTMLDialogElement>(null);
  const [mDevice, setMDevice] = useState("");
  const [mCode, setMCode] = useState("");
  const [mName, setMName] = useState("");
  const [mParent, setMParent] = useState("");
  const [mCivil, setMCivil] = useState("");
  const [mGroup, setMGroup] = useState("");
  const [mStatus, setMStatus] = useState("ON");

  const [editCh, setEditCh] = useState<Channel | null>(null);
  const [eCode, setECode] = useState("");
  const [eName, setEName] = useState("");
  const [eParent, setEParent] = useState("");
  const [eCivil, setECivil] = useState("");
  const [eGroup, setEGroup] = useState("");
  const [eStatus, setEStatus] = useState("ON");
  const [ePlatforms, setEPlatforms] = useState<CascadePlatformLite[]>([]);
  const [eSelectedPids, setESelectedPids] = useState<Set<string>>(new Set());
  const [ePushCatalog, setEPushCatalog] = useState(true);
  const [eLoadingCascade, setELoadingCascade] = useState(false);
  const [eErr, setEErr] = useState("");
  const [eBusy, setEBusy] = useState(false);
  const [editNotice, setEditNotice] = useState("");
  const [mErr, setMErr] = useState("");
  const [mBusy, setMBusy] = useState(false);

  useEffect(() => {
    const controller = new AbortController();
    void fetch(`/api/v1/channels/tree?mode=${mode}&summary=true`, { signal: controller.signal })
      .then(async r => {
        if (!r.ok) throw Error();
        const data = await r.json();
        if (controller.signal.aborted) return;
        setTreeNodes(data.nodes ?? []);
        setTreeLoaded(true);
        setTreeError(false);
      })
      .catch(() => {
        if (!controller.signal.aborted) setTreeError(true);
      });
    return () => controller.abort();
  }, [mode, syncRev, retry]);

  const sources = useMemo(
    () => new Map(devices.map((d) => [d.id, d])),
    [devices],
  );

  // Encode each branch independently so a group name containing "/" stays intact.
  const selectedDevice = mode === "device" && selectedPath && !selectedPath.includes("/")
    ? sources.get(decodeURIComponent(selectedPath)) : undefined;

  const serverFilterParams = useMemo(() => {
    const params = new URLSearchParams({ page: String(page + 1), page_size: String(pageSize) });
    if (q.trim()) params.set("q", q.trim());
    if (selectedPath) {
      const parts = selectedPath.split("/").map(decodeURIComponent);
      if (mode === "civil") params.set("civil_code", parts[parts.length - 1]);
      else {
        params.set(mode === "device" ? "device_id" : "business_group", parts[0]);
        if (parts[1]) params.set("parent", parts[1]);
      }
    }
    return params.toString();
  }, [page, pageSize, q, mode, selectedPath]);

  useEffect(() => {
    const controller = new AbortController();
    setPageError("");
    void fetch(`/api/v1/channels?${serverFilterParams}`, { signal: controller.signal })
      .then(async res => {
        if (!res.ok) throw Error();
        const data = await res.json();
        if (controller.signal.aborted) return;
        const last = Math.max(0, Math.ceil(data.total / pageSize) - 1);
        if (page > last) {
          go(last);
          return;
        }
        setPageData({
          query: serverFilterParams, items: data.items, total: data.total,
          updated: new Date().toLocaleTimeString("zh-CN", { hour12: false }),
        });
      })
      .catch(() => {
        if (!controller.signal.aborted) setPageError("通道列表更新失败");
      });
    return () => controller.abort();
  }, [serverFilterParams, syncRev, retry, pageSize, page]);

  const current = pageData?.query === serverFilterParams ? pageData : undefined;
  const visibleRows = current?.items ?? [];
  const virt = useVirtualSlice(visibleRows.length, 45, 6);
  useEffect(() => {
    virt.containerRef.current?.scrollTo(0, 0);
  }, [serverFilterParams]);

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
      const key = encodeURIComponent(node.key);
      const full = prefix ? `${prefix}/${key}` : key;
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

  async function openEditGb(c: Channel) {
    setEditCh(c);
    setECode(c.code || "");
    setEName(c.name || "");
    setEParent(c.parent || c.device || "");
    setECivil(c.civil_code || "");
    setEGroup(c.business_group || "");
    setEStatus(c.status || "ON");
    setEPushCatalog(true);
    setEErr("");
    setEPlatforms([]);
    setESelectedPids(new Set());
    setELoadingCascade(true);
    editRef.current?.showModal();
    try {
      const [pRes, bRes] = await Promise.all([
        fetch("/api/v1/cascade/platforms"),
        fetch(`/api/v1/channels/${encodeURIComponent(c.id)}/cascade-bindings`),
      ]);
      if (pRes.ok) {
        const list = (await pRes.json()) as CascadePlatformLite[];
        setEPlatforms(Array.isArray(list) ? list : []);
      }
      if (bRes.ok) {
        const data = (await bRes.json()) as {
          bindings?: { platform_id: string }[];
        };
        setESelectedPids(
          new Set((data.bindings ?? []).map((b) => b.platform_id)),
        );
      }
    } catch {
      /* ignore optional cascade load failure */
    } finally {
      setELoadingCascade(false);
    }
  }

  function toggleEditPlatform(pid: string) {
    setESelectedPids((prev) => {
      const next = new Set(prev);
      if (next.has(pid)) next.delete(pid);
      else next.add(pid);
      return next;
    });
  }

  async function submitEditGb(e: React.FormEvent) {
    e.preventDefault();
    if (!editCh) return;
    setEBusy(true);
    setEErr("");
    try {
      const res = await fetch(
        `/api/v1/channels/${encodeURIComponent(editCh.id)}/update`,
        {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: JSON.stringify({
            name: eName.trim(),
            code: eCode.trim(),
            parent: eParent.trim(),
            civil_code: eCivil.trim(),
            business_group: eGroup.trim(),
            status: eStatus,
            cascade_platform_ids: Array.from(eSelectedPids),
            push_catalog: ePushCatalog,
          }),
        },
      );
      if (!res.ok) {
        const body = (await res.json().catch(() => null)) as {
          error?: string;
        } | null;
        throw Error(
          body?.error ||
            (res.status === 409
              ? "20 位国标编码在当前设备或所选上级平台中已存在冲突"
              : res.status === 403
                ? "当前账户没有编辑该通道国标属性的权限"
                : "保存失败，请检查 20 位数字国标编码与输入项"),
        );
      }
      const boundN = eSelectedPids.size;
      setEditNotice(
        boundN > 0
          ? `已保存通道「${eName.trim()}」（国标号 ${eCode.trim()}），并绑定至 ${boundN} 个上级国标平台${ePushCatalog ? "且已触发目录推送" : ""}。`
          : `已保存通道「${eName.trim()}」的国标编码（${eCode.trim()}）与分组属性。`,
      );
      editRef.current?.close();
      setEditCh(null);
      reload?.();
    } catch (ex) {
      setEErr((ex as Error).message);
    } finally {
      setEBusy(false);
    }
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
                if (k !== mode) {
                  setTreeLoaded(false);
                  setTreeNodes([]);
                }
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
          全部通道 <b>{treeLoaded ? treeNodes.reduce((n, node) => n + node.count, 0) : "—"}</b>
        </button>
        {treeError && (
          <Banner variant="error" onRetry={() => setRetry(n => n + 1)}>分组更新失败</Banner>
        )}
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
        {editNotice && (
          <div className="px-4 py-2 text-xs bg-[var(--surface-subtle)] border-b border-[var(--border)] flex items-center justify-between gap-2">
            <span>{editNotice}</span>
            <button
              type="button"
              className="icon-btn"
              aria-label="关闭提示"
              onClick={() => setEditNotice("")}
            >
              <X size={14} />
            </button>
          </div>
        )}
        <div
          className="scroll"
          ref={virt.containerRef}
          onScroll={virt.onScroll}
        >
          <table>
            <thead>
              <tr>
                <th>通道名称</th>
                <th>目录状态</th>
                <th>国标编号</th>
                <th>所属设备</th>
                <th>区划 / 分组</th>
                <th>上次同步</th>
                <th className="text-right">操作</th>
              </tr>
            </thead>
            <tbody>
              {!current && !pageError && <TableSkeleton cols={7} rows={4} />}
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
                const devDisplay =
                  c.source_type === "proxy"
                    ? "拉流代理"
                    : c.source_type === "push"
                      ? "推流通道"
                      : c.device_name ||
                        source?.name ||
                        (c.source_type === "jt808"
                          ? `车载808 (${c.device})`
                          : c.source_type === "onvif"
                            ? `ONVIF (${c.device})`
                            : c.source_type === "vendor"
                              ? `厂商SDK (${c.device})`
                              : c.device);
                return (
                  <tr key={c.id}>
                    <td>
                      <div className="flex items-center gap-1.5 min-w-0">
                        <Cctv
                          size={14}
                          className="text-muted-foreground shrink-0"
                        />
                        <div className="channel-name">
                          <span className="block font-medium truncate" title={c.name}>
                            {c.name}
                          </span>
                          <span className="mono text-xs text-muted-foreground sm:hidden" title={c.code}>
                            …{c.code.slice(-6)}
                          </span>
                        </div>
                        {c.source_type === "manual" && (
                          <span className="session-tag shrink-0">手工</span>
                        )}
                        {c.source_type === "proxy" && (
                          <span className="session-tag shrink-0">代理</span>
                        )}
                        {c.source_type === "push" && (
                          <span className="session-tag shrink-0">推流</span>
                        )}
                        {c.source_type === "jt808" && (
                          <span className="session-tag shrink-0">部标808</span>
                        )}
                        {c.source_type === "onvif" && (
                          <span className="session-tag shrink-0">ONVIF</span>
                        )}
                        {c.source_type === "vendor" && (
                          <span className="session-tag shrink-0">厂商SDK</span>
                        )}
                      </div>
                    </td>
                    <td>
                      <span className={"presence " + statusCls}>
                        {statusText}
                      </span>
                    </td>
                    <td className="mono text-xs text-muted-foreground">
                      {c.code}
                    </td>
                    <td className="text-xs">
                      <span
                        className="block truncate max-w-[130px]"
                        title={`${devDisplay} (${c.device})`}
                      >
                        {devDisplay}
                      </span>
                    </td>
                    <td className="mono text-xs text-muted-foreground">
                      <span
                        className="block truncate max-w-[120px]"
                        title={groupMeta || undefined}
                      >
                        {groupMeta || "—"}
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
                          title="预览"
                          aria-label={`预览 ${c.name}`}
                          onClick={() => play(c)}
                        >
                          <Play size={14} className="min-[640px]:hidden" />
                          <span className="max-[640px]:sr-only">预览</span>
                        </Button>
                        {canSync && (
                          <Button
                            size="sm"
                            variant="outline"
                            aria-label={`编辑国标 ${c.name}`}
                            title="编辑 20 位国标编码、行政区划/分组并一键向上级国标平台注册"
                            onClick={() => void openEditGb(c)}
                          >
                            <Pencil size={12} />
                            <span className="max-[640px]:sr-only">编辑国标</span>
                          </Button>
                        )}
                        {canPlay && share && (
                          <Button
                            size="sm"
                            variant="ghost"
                            title="分享"
                            aria-label={`分享 ${c.name}`}
                            onClick={() => share(c)}
                          >
                            <Share2 size={14} className="min-[640px]:hidden" />
                            <span className="max-[640px]:sr-only">分享</span>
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
        {pageError && (
          <Banner variant="error" onRetry={() => setRetry(n => n + 1)}>
            {pageError}{current ? `，保留 ${current.updated} 的数据` : ""}
          </Banner>
        )}
        {current && !pageError && !visibleRows.length && (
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
        <PaginationBar
          total={current?.total ?? null}
          unit="个通道"
          page={page + 1}
          pageSize={pageSize}
          onPageChange={(p) => go(p - 1)}
          onPageSizeChange={(sz) => {
            setPageSize(sz);
            go(0);
          }}
        />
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

      <dialog
        ref={editRef}
        aria-label="编辑通道国标属性与向上注册"
        style={{ width: "min(94vw, 560px)" }}
      >
        <form onSubmit={(e) => void submitEditGb(e)}>
          <div className="row">
            <div>
              <h1>编辑通道国标属性与向上注册</h1>
              <small className="text-muted-foreground">
                支持将 ONVIF、推拉流、车载 808、厂商 SDK 等任意通道规范为 20 位国标编码并注册到上级平台
              </small>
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
          {editCh && (
            <div className="text-xs text-muted-foreground flex items-center gap-2 mt-2 mb-1">
              <span>接入来源：</span>
              <span className="session-tag">
                {editCh.source_type === "onvif"
                  ? "ONVIF"
                  : editCh.source_type === "proxy"
                    ? "拉流代理"
                    : editCh.source_type === "push"
                      ? "推流通道"
                      : editCh.source_type === "jt808"
                        ? "车载 808"
                        : editCh.source_type === "vendor"
                          ? "厂商 SDK"
                          : editCh.source_type === "manual"
                            ? "手工"
                            : "国标 28181"}
              </span>
              <span className="mono">{editCh.id}</span>
            </div>
          )}
          <label>
            20 位国标通道编码
            <div className="flex items-center gap-2 mt-1">
              <Input
                required
                className="mono flex-1"
                pattern="[0-9]{20}"
                maxLength={20}
                inputMode="numeric"
                value={eCode}
                onChange={(e) => setECode(e.target.value)}
                placeholder="20 位国标数字编号，例如 34020000001310000001"
              />
              <Button
                type="button"
                size="sm"
                variant="outline"
                title="按当前行政区划前缀生成 20 位国标编码"
                onClick={() => setECode(generateGb20Code(eCivil))}
              >
                <Sparkles size={13} />
                生成国标号
              </Button>
            </div>
          </label>
          <label>
            通道名称
            <Input
              required
              maxLength={128}
              value={eName}
              onChange={(e) => setEName(e.target.value)}
              placeholder="例如：前台主摄像机"
            />
          </label>
          <div className="grid grid-cols-2 gap-2">
            <label>
              行政区划 CivilCode
              <Input
                className="mono"
                maxLength={32}
                value={eCivil}
                onChange={(e) => setECivil(e.target.value)}
                placeholder="例如：34020000"
              />
            </label>
            <label>
              业务分组 BusinessGroupID
              <Input
                className="mono"
                maxLength={64}
                value={eGroup}
                onChange={(e) => setEGroup(e.target.value)}
                placeholder="例如：BG-01"
              />
            </label>
          </div>
          <div className="grid grid-cols-2 gap-2">
            <label>
              父节点 ParentID
              <Input
                className="mono"
                maxLength={64}
                value={eParent}
                onChange={(e) => setEParent(e.target.value)}
              />
            </label>
            <label>
              目录状态
              <Select
                className="policy w-full mt-2"
                value={eStatus}
                onChange={(e) => setEStatus(e.target.value)}
              >
                <option value="ON">在线 ON</option>
                <option value="OFF">离线 OFF</option>
                <option value="UNKNOWN">未知</option>
              </Select>
            </label>
          </div>

          <div className="mt-3 p-3 rounded border border-[var(--border)] bg-[var(--surface-subtle)]">
            <div className="text-xs font-medium mb-2 flex items-center justify-between">
              <span>向上级国标平台注册（国标级联授权）</span>
              <span className="mono text-[11px] text-muted-foreground">
                已选 {eSelectedPids.size} 个平台
              </span>
            </div>
            {eLoadingCascade ? (
              <p className="text-xs text-muted-foreground">正在加载上级平台列表…</p>
            ) : ePlatforms.length === 0 ? (
              <p className="text-xs text-muted-foreground">
                尚未配置上级国标平台；保存国标编码后，可前往左侧「互联与媒体 → 国标级联」新增上级平台并授权此通道。
              </p>
            ) : (
              <div className="flex flex-col gap-1.5 max-h-36 overflow-auto">
                {ePlatforms.map((plat) => (
                  <label
                    key={plat.id}
                    className="flex items-center gap-2 text-xs cursor-pointer m-0 py-1 px-1.5 rounded hover:bg-[var(--hover-bg)]"
                  >
                    <input
                      type="checkbox"
                      className="w-auto h-4 m-0 shrink-0"
                      checked={eSelectedPids.has(plat.id)}
                      onChange={() => toggleEditPlatform(plat.id)}
                    />
                    <span className="font-medium">{plat.name}</span>
                    <span className="mono text-[11px] text-muted-foreground">
                      {plat.server_id}
                    </span>
                    <span
                      className={
                        "presence ml-auto " +
                        (plat.status === "online" ? "online" : "offline")
                      }
                    >
                      {plat.status === "online" ? "在线" : "未在线"}
                    </span>
                  </label>
                ))}
              </div>
            )}
            {ePlatforms.length > 0 && (
              <label className="flex items-center gap-2 text-xs mt-2 pt-2 border-t border-[var(--border)] cursor-pointer m-0">
                <input
                  type="checkbox"
                  className="w-auto h-4 m-0 shrink-0"
                  checked={ePushCatalog}
                  onChange={(e) => setEPushCatalog(e.target.checked)}
                />
                <span>保存后立即向上级平台推送 Catalog 目录变更</span>
              </label>
            )}
          </div>

          {eErr && (
            <p className="drawer-err mt-3" role="alert">
              {eErr}
            </p>
          )}
          <div className="flex justify-end gap-2 mt-4">
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => editRef.current?.close()}
            >
              取消
            </Button>
            <Button type="submit" size="sm" disabled={eBusy}>
              {eBusy ? "保存并同步中…" : "保存国标配置"}
            </Button>
          </div>
        </form>
      </dialog>
    </div>
  );
}
