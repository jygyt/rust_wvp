import { useCallback, useEffect, useRef, useState } from "react";
import {
  Cloud,
  Plus,
  RefreshCw,
  Route,
  Save,
  Trash2,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { confirmAction } from "@/components/ui/confirm-dialog";
import { Input } from "@/components/ui/input";
import { Banner } from "@/components/ui/primitives";
import { Select } from "@/components/ui/select";

type TargetSummary = {
  id: string;
  enabled: boolean;
  direct_play: boolean;
  auto_upload_local: boolean;
  endpoint: string;
  public_endpoint: string;
  bucket: string;
  remote_retention_days: number;
  record_count: number;
  pending_jobs?: number;
  failed_jobs?: number;
};

type RouteRow = {
  scope: "global" | "group" | "device" | "channel";
  selector: string;
  target: string;
};

type S3ConfigDto = {
  id: string;
  nodes: string[];
  targets?: TargetSummary[];
  routes?: RouteRow[];
  has_records?: boolean;
  direct_play: boolean;
  auto_upload_local?: boolean;
  enabled: boolean;
  endpoint: string;
  public_endpoint?: string;
  region: string;
  bucket: string;
  access_key: string;
  has_secret: boolean;
  secret_preview: string;
  prefix: string;
  path_style: boolean;
  allow_plain_http: boolean;
  delete_local_after_upload: boolean;
  remote_retention_days: number;
};

type S3JobRow = {
  storage_id?: string;
  record_id: string;
  object_key: string;
  status: string;
  attempts: number;
  next_retry_at: number;
  last_error: string;
  updated: string;
  file_name: string;
  file_size: number;
};

const jobStatusLabel: Record<string, { label: string; cls: string }> = {
  pending: { label: "待上传", cls: "pending" },
  uploading: { label: "上传中", cls: "pending" },
  completed: { label: "已归档", cls: "online" },
  failed: { label: "重试中", cls: "offline" },
};

const scopeLabel: Record<string, string> = {
  global: "全局默认",
  group: "业务分组",
  device: "设备",
  channel: "通道",
};

const TARGET_ID_RE = /^[A-Za-z0-9_-]{1,64}$/;

export function S3StorageSettings({
  canManage,
  onSynced,
}: {
  canManage: boolean;
  onSynced: () => void;
}) {
  const [selectedId, setSelectedId] = useState("default");
  const [creating, setCreating] = useState(false);
  const [newTargetId, setNewTargetId] = useState("");
  const [targets, setTargets] = useState<TargetSummary[]>([]);
  const [routes, setRoutes] = useState<RouteRow[]>([]);
  const [hasRecords, setHasRecords] = useState(false);

  const [enabled, setEnabled] = useState(false);
  const [directPlay, setDirectPlay] = useState(false);
  const [autoUploadLocal, setAutoUploadLocal] = useState(true);
  const [endpoint, setEndpoint] = useState("");
  const [publicEndpoint, setPublicEndpoint] = useState("");
  const [region, setRegion] = useState("us-east-1");
  const [bucket, setBucket] = useState("");
  const [accessKey, setAccessKey] = useState("");
  const [secretKey, setSecretKey] = useState("");
  const [secretPreview, setSecretPreview] = useState("");
  const [prefix, setPrefix] = useState("wvp/");
  const [pathStyle, setPathStyle] = useState(true);
  const [allowPlain, setAllowPlain] = useState(false);
  const [deleteLocal, setDeleteLocal] = useState(false);
  const [remoteDays, setRemoteDays] = useState("30");

  const [routeScope, setRouteScope] = useState<RouteRow["scope"]>("global");
  const [routeSelector, setRouteSelector] = useState("*");
  const [routeTarget, setRouteTarget] = useState("default");

  const [jobs, setJobs] = useState<S3JobRow[]>([]);
  const [busy, setBusy] = useState(false);
  const request = useRef<AbortController | null>(null);
  const reqSeq = useRef(0);
  const [loading, setLoading] = useState(true);
  const [loadedId, setLoadedId] = useState<string | null>(null);
  const ready = creating || loadedId === selectedId;
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");

  const applyConfig = useCallback((c: S3ConfigDto) => {
    setTargets(c.targets ?? []);
    setRoutes(c.routes ?? []);
    setHasRecords(Boolean(c.has_records));
    setEnabled(c.enabled);
    setDirectPlay(Boolean(c.direct_play));
    setAutoUploadLocal(c.auto_upload_local ?? true);
    setEndpoint(c.endpoint);
    setPublicEndpoint(c.public_endpoint ?? "");
    setRegion(c.region || "us-east-1");
    setBucket(c.bucket);
    setAccessKey(c.access_key);
    setSecretPreview(c.secret_preview);
    setSecretKey("");
    setPrefix(c.prefix);
    setPathStyle(c.path_style);
    setAllowPlain(c.allow_plain_http);
    setDeleteLocal(c.delete_local_after_upload);
    setRemoteDays(String(c.remote_retention_days));
  }, []);

  const load = useCallback(
    async (targetId: string) => {
      request.current?.abort();
      const seq = ++reqSeq.current;
      const controller = new AbortController();
      request.current = controller;
      const { signal } = controller;
      setLoading(true);
      setLoadedId(null);
      setError("");
      try {
        const [cRes, jRes] = await Promise.all([
          fetch(`/api/v1/cloud-records/s3/config?id=${encodeURIComponent(targetId)}`, { signal }),
          fetch("/api/v1/cloud-records/s3/jobs", { signal }),
        ]);
        const config: S3ConfigDto | null = cRes.ok ? await cRes.json() : null;
        const queue: S3JobRow[] | null = jRes.ok ? await jRes.json() : null;
        if (signal.aborted || reqSeq.current !== seq) return;
        if (config) {
          applyConfig(config);
          setLoadedId(targetId);
          const enabledFirst = config.targets?.find((t) => t.enabled)?.id ?? "default";
          setRouteTarget((prev) =>
            config.targets?.some((t) => t.id === prev && t.enabled) ? prev : enabledFirst,
          );
        }
        if (queue) setJobs(queue);
        if (!config || !queue) {
          setError(
            cRes.status === 403 || jRes.status === 403
              ? "没有查看对象存储配置的权限"
              : "加载对象存储配置或上传队列失败",
          );
        }
      } catch {
        if (!signal.aborted && reqSeq.current === seq) {
          setError("无法加载对象存储配置");
        }
      } finally {
        if (!signal.aborted && reqSeq.current === seq) setLoading(false);
      }
    },
    [applyConfig],
  );

  useEffect(() => {
    void load("default");
    return () => request.current?.abort();
  }, [load]);

  function startCreate() {
    request.current?.abort();
    reqSeq.current += 1;
    setLoading(false);
    setCreating(true);
    setNewTargetId("");
    setHasRecords(false);
    setEnabled(true);
    setDirectPlay(true);
    setAutoUploadLocal(false);
    setEndpoint("");
    setPublicEndpoint("");
    setRegion("us-east-1");
    setBucket("");
    setAccessKey("");
    setSecretKey("");
    setSecretPreview("");
    setPrefix("wvp/");
    setPathStyle(true);
    setAllowPlain(true);
    setDeleteLocal(false);
    setRemoteDays("30");
    setError("");
    setNotice("");
  }

  function selectTarget(id: string) {
    setCreating(false);
    setSelectedId(id);
    setError("");
    setNotice("");
    void load(id);
  }

  async function save(e: React.FormEvent) {
    e.preventDefault();
    if (busy || loading || !ready) return;
    const targetId = creating ? newTargetId.trim() : selectedId;
    if (!TARGET_ID_RE.test(targetId)) {
      setError("存储节点 ID 仅允许 1-64 位字母、数字、下划线或连字符");
      return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/cloud-records/s3/config", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          id: targetId,
          enabled,
          direct_play: directPlay,
          auto_upload_local: autoUploadLocal,
          endpoint: endpoint.trim(),
          public_endpoint: publicEndpoint.trim(),
          region: region.trim(),
          bucket: bucket.trim(),
          access_key: accessKey.trim(),
          secret_key: secretKey.trim() || undefined,
          prefix: prefix.trim(),
          path_style: pathStyle,
          allow_plain_http: allowPlain,
          delete_local_after_upload: autoUploadLocal && deleteLocal,
          remote_retention_days: Number(remoteDays) || 0,
        }),
      });
      if (!res.ok) {
        throw Error(
          res.status === 409
            ? "请检查同一存储桶的内外网地址是否与已启用节点重复。已关联录像的节点不能更改内网地址、桶或寻址方式。"
            : res.status === 400
              ? "请检查内网/对外 Endpoint（HTTP 须勾选明文）、Bucket、AccessKey 与 SecretKey"
              : res.status === 403
                ? "没有配置对象存储的权限"
                : "保存 S3 存储节点配置失败",
        );
      }
      setCreating(false);
      setSelectedId(targetId);
      setNotice(`存储节点 ${targetId} 配置已保存`);
      await load(targetId);
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function removeTarget(id: string) {
    const ok = await confirmAction({
      title: `删除存储节点 ${id}`,
      description: "仅未关联录像且未被归档路由引用的节点可删除，此操作不可撤销。",
      confirmText: "确认删除",
      destructive: true,
    });
    if (!ok) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await fetch(
        `/api/v1/cloud-records/s3/targets/${encodeURIComponent(id)}/delete`,
        {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: JSON.stringify({}),
        },
      );
      if (!res.ok) {
        throw Error(
          res.status === 409
            ? "默认节点、已有历史录像或被路由引用的节点不可删除"
            : "删除存储节点失败",
        );
      }
      setNotice(`已删除存储节点 ${id}`);
      setSelectedId("default");
      await load("default");
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function saveRoute(e: React.FormEvent) {
    e.preventDefault();
    const selector = routeScope === "global" ? "*" : routeSelector.trim();
    if (!selector) {
      setError("请填写路由匹配选择器");
      return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/cloud-records/s3/routes", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          scope: routeScope,
          selector,
          target: routeTarget,
        }),
      });
      if (!res.ok) {
        throw Error(
          res.status === 409
            ? "目标存储节点未启用，请先启用后再绑定路由"
            : "保存归档路由失败",
        );
      }
      setNotice(`已绑定 ${scopeLabel[routeScope]} (${selector}) → ${routeTarget}`);
      await load(selectedId);
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function removeRoute(r: RouteRow) {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/cloud-records/s3/routes", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          scope: r.scope,
          selector: r.selector,
          target: "",
        }),
      });
      if (!res.ok) throw Error("移除归档路由失败");
      setNotice(`已移除路由 ${scopeLabel[r.scope]} (${r.selector})`);
      await load(selectedId);
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function syncNow() {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/cloud-records/s3/sync", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ force: true }),
      });
      if (!res.ok) throw Error("触发 S3 归档与清理失败");
      const r = (await res.json()) as {
        uploaded: number;
        failed: number;
        remote_deleted: number;
      };
      setNotice(
        `同步完成：本机补传 ${r.uploaded}，失败重试 ${r.failed}，远端过期清理 ${r.remote_deleted}`,
      );
      await load(selectedId);
      onSynced();
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  const currentSummary = targets.find((t) => t.id === selectedId);
  const enabledTargets = targets.filter((t) => t.enabled);
  const canDeleteCurrent =
    canManage &&
    !creating &&
    selectedId !== "default" &&
    !hasRecords &&
    !routes.some((r) => r.target === selectedId) &&
    Boolean(currentSummary);

  return (
    <div className="rec-tables">
      <div className="rec-box">
        <div className="rec-box-head flex-wrap gap-2">
          <h3 className="inline-flex items-center gap-1.5">
            <Cloud size={15} /> S3 / MinIO 存储节点与回放
          </h3>
          {canManage && (
            <div className="flex flex-wrap items-center gap-2">
              <Button
                size="sm"
                variant="outline"
                disabled={busy}
                onClick={startCreate}
              >
                <Plus size={13} /> 新建存储节点
              </Button>
              <Button
                size="sm"
                variant="outline"
                disabled={busy || creating || loading}
                onClick={() => void syncNow()}
              >
                <RefreshCw size={13} /> 同步并清理过期录像
              </Button>
            </div>
          )}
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
            <Banner variant="error" className="mb-0">
              {error}
            </Banner>
          </div>
        )}

        <div className="p-4 flex flex-col lg:flex-row gap-4 text-xs">
          {/* Storage target selector rail */}
          <div className="lg:w-64 shrink-0 flex flex-row lg:flex-col gap-1.5 overflow-x-auto pb-1 lg:pb-0 lg:border-r lg:border-[var(--border)] lg:pr-4">
            {targets.length === 0 ? (
              <button
                type="button"
                disabled={busy}
                onClick={() => selectTarget("default")}
                className="text-left px-3 py-2 rounded-md border border-[var(--primary)] bg-[var(--primary)]/10"
              >
                <div className="mono font-medium">default</div>
                <div className="text-xs text-[var(--muted-foreground)]">
                  尚未配置
                </div>
              </button>
            ) : (
              targets.map((t) => {
                const active = !creating && selectedId === t.id;
                return (
                  <button
                    key={t.id}
                    type="button"
                    disabled={busy}
                    aria-pressed={active}
                    onClick={() => selectTarget(t.id)}
                    className={
                      "min-w-[168px] lg:min-w-0 text-left px-3 py-2 rounded-md border transition-colors " +
                      (active
                        ? "border-[var(--primary)] bg-[var(--primary)]/10 text-[var(--foreground)]"
                        : "border-[var(--border)] hover:bg-[var(--hover-bg)]/50 text-[var(--foreground)]")
                    }
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="mono font-medium truncate">{t.id}</span>
                      <span
                        className={
                          "presence " + (t.enabled ? "online" : "offline")
                        }
                      >
                        {t.enabled ? "已启用" : "停用"}
                      </span>
                    </div>
                    <div className="mt-1 flex items-center justify-between gap-1 text-xs text-[var(--muted-foreground)]">
                      <span className="mono truncate">
                        {t.bucket || "未填 Bucket"}
                      </span>
                      <span className="mono shrink-0">
                        {t.record_count} 条
                      </span>
                    </div>
                    <div className="mt-1 flex flex-wrap gap-1">
                      {t.direct_play && (
                        <span className="px-1.5 py-0.5 rounded bg-[var(--primary)]/15 text-[var(--primary)] text-xs">
                          307 直连
                        </span>
                      )}
                      {!t.auto_upload_local && (
                        <span className="px-1.5 py-0.5 rounded bg-[var(--surface-subtle)] text-[var(--muted-foreground)] text-xs">
                          仅 ZLM 直传
                        </span>
                      )}
                      {(t.pending_jobs ?? 0) > 0 && (
                        <span className="px-1.5 py-0.5 rounded bg-[var(--warning)]/15 text-[var(--warning)] mono text-xs">
                          待传 {t.pending_jobs}
                        </span>
                      )}
                      {(t.failed_jobs ?? 0) > 0 && (
                        <span className="px-1.5 py-0.5 rounded bg-[var(--destructive)]/15 text-[var(--destructive)] mono text-xs">
                          失败 {t.failed_jobs}
                        </span>
                      )}
                    </div>
                  </button>
                );
              })
            )}
          </div>

          {/* Selected / new target configuration form */}
          {!ready && (
            <div className="flex-1 min-w-0 py-2 text-muted-foreground" role="status">
              {loading ? `正在加载 ${selectedId} 的配置…` : (
                <Button size="sm" variant="outline" onClick={() => void load(selectedId)}>
                  <RefreshCw size={13} /> 重新加载 {selectedId}
                </Button>
              )}
            </div>
          )}
          {ready && <form onSubmit={save} className="flex-1 min-w-0">
            <fieldset disabled={busy} className="flex flex-col gap-3 min-w-0">
            <div className="flex flex-wrap items-center justify-between gap-2 pb-2 border-b border-[var(--border)]">
              <div className="flex items-center gap-2">
                {creating ? (
                  <label className="flex items-center gap-2 font-medium">
                    新节点 ID
                    <Input
                      value={newTargetId}
                      onChange={(e) => setNewTargetId(e.target.value)}
                      placeholder="例如 minio-east"
                      className="w-48 mono h-8"
                      disabled={!canManage}
                    />
                  </label>
                ) : (
                  <>
                    <span className="font-medium text-sm mono break-all">{selectedId}</span>
                    {hasRecords && (
                      <span className="px-1.5 py-0.5 rounded border border-[var(--border)] text-xs text-[var(--muted-foreground)]">
                        已绑定历史录像 · 寻址字段锁定
                      </span>
                    )}
                  </>
                )}
              </div>
              <span className="text-xs text-[var(--muted-foreground)]">
                同一存储桶的内外网地址不能与其他已启用节点重复
              </span>
            </div>

            <div className="grid grid-cols-1 md:grid-cols-2 2xl:grid-cols-3 gap-3 items-end">
              <label className="flex flex-col gap-1 font-medium text-muted-foreground">
                内网 Endpoint 地址（匹配 ZLM Hook）
                <Input
                  value={endpoint}
                  onChange={(e) => setEndpoint(e.target.value)}
                  disabled={!canManage || hasRecords}
                  placeholder="http://172.30.6.252:39000"
                  className="mono"
                />
              </label>
              <label className="flex flex-col gap-1 font-medium text-muted-foreground">
                对外 Public Endpoint（可选，307 浏览器直连）
                <Input
                  value={publicEndpoint}
                  onChange={(e) => setPublicEndpoint(e.target.value)}
                  disabled={!canManage}
                  placeholder="https://minio.example.com（留空复用内网）"
                  className="mono"
                />
              </label>
              <label className="flex flex-col gap-1 font-medium text-muted-foreground">
                存储桶 Bucket
                <Input
                  value={bucket}
                  onChange={(e) => setBucket(e.target.value)}
                  disabled={!canManage || hasRecords}
                  placeholder="video"
                  className="mono"
                />
              </label>
              <label className="flex flex-col gap-1 font-medium text-muted-foreground">
                区域 Region
                <Input
                  value={region}
                  onChange={(e) => setRegion(e.target.value)}
                  disabled={!canManage}
                  placeholder="us-east-1"
                  className="mono"
                />
              </label>
              <label className="flex flex-col gap-1 font-medium text-muted-foreground">
                Access Key
                <Input
                  value={accessKey}
                  onChange={(e) => setAccessKey(e.target.value)}
                  disabled={!canManage}
                  className="mono"
                />
              </label>
              <label className="flex flex-col gap-1 font-medium text-muted-foreground">
                Secret Key
                {secretPreview ? `（已配置 ${secretPreview}，留空保留）` : ""}
                <Input
                  type="password"
                  value={secretKey}
                  onChange={(e) => setSecretKey(e.target.value)}
                  disabled={!canManage}
                  placeholder={secretPreview ? "••••••••" : "输入 Secret Key"}
                />
              </label>
              <label className="flex flex-col gap-1 font-medium text-muted-foreground">
                本机上传对象前缀
                <Input
                  value={prefix}
                  onChange={(e) => setPrefix(e.target.value)}
                  disabled={!canManage}
                  placeholder="wvp/"
                  className="mono"
                />
              </label>
              <label className="flex flex-col gap-1 font-medium text-muted-foreground">
                远端保留天数（0 表示不自动清理）
                <Input
                  type="number"
                  min={0}
                  max={3650}
                  className="mono"
                  value={remoteDays}
                  onChange={(e) => setRemoteDays(e.target.value)}
                  disabled={!canManage}
                />
              </label>
            </div>

            <div className="flex flex-wrap items-center gap-x-5 gap-y-2 pt-1">
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={enabled}
                  disabled={!canManage}
                  onChange={(e) => setEnabled(e.target.checked)}
                />
                启用该存储节点
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={directPlay}
                  disabled={!canManage}
                  onChange={(e) => setDirectPlay(e.target.checked)}
                />
                预签名直连回放与下载（307）
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={pathStyle}
                  disabled={!canManage || hasRecords}
                  onChange={(e) => setPathStyle(e.target.checked)}
                />
                Path-Style（MinIO / RustFS 推荐）
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={allowPlain}
                  disabled={!canManage}
                  onChange={(e) => setAllowPlain(e.target.checked)}
                />
                允许 HTTP 明文内网
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={autoUploadLocal}
                  disabled={!canManage}
                  onChange={(e) => {
                    const checked = e.target.checked;
                    setAutoUploadLocal(checked);
                    if (!checked) setDeleteLocal(false);
                  }}
                />
                同时归档本机录像（仅使用 ZLM 直传时可关闭）
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={deleteLocal}
                  disabled={!canManage || !autoUploadLocal}
                  onChange={(e) => setDeleteLocal(e.target.checked)}
                />
                本机上传成功后删除本地副本
              </label>
            </div>

            {canManage && (
              <div className="flex flex-wrap items-center justify-end gap-2 pt-2 border-t border-[var(--border)]">
                {creating && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() => selectTarget(selectedId)}
                  >
                    取消新建
                  </Button>
                )}
                {canDeleteCurrent && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={busy}
                    onClick={() => void removeTarget(selectedId)}
                  >
                    <Trash2 size={13} /> 删除节点
                  </Button>
                )}
                <Button size="sm" disabled={busy}>
                  <Save size={13} /> 保存节点配置
                </Button>
              </div>
            )}
            </fieldset>
          </form>}
        </div>
      </div>

      {/* Local fallback routing rules */}
      <div className="rec-box">
        <div className="rec-box-head flex-wrap gap-2">
          <h3 className="inline-flex items-center gap-1.5">
            <Route size={15} /> 本机录像归档路由 ({routes.length})
          </h3>
          <span className="text-xs text-[var(--muted-foreground)]">
            仅用于本机录像。ZLM 直传按地址和存储桶匹配。
          </span>
        </div>
        {canManage && (
          <form
            onSubmit={saveRoute}
            className="px-4 py-3 border-b border-[var(--border)] flex flex-wrap items-center gap-2 text-xs"
          >
            <Select
              aria-label="路由范围"
              value={routeScope}
              onValueChange={(v) => {
                const next = v as RouteRow["scope"];
                setRouteScope(next);
                setRouteSelector(next === "global" ? "*" : "");
              }}
            >
              <option value="global">全局默认 (*)</option>
              <option value="group">业务分组</option>
              <option value="device">设备 ID</option>
              <option value="channel">通道 ID</option>
            </Select>
            <Input
              value={routeScope === "global" ? "*" : routeSelector}
              onChange={(e) => setRouteSelector(e.target.value)}
              disabled={routeScope === "global"}
              placeholder="输入分组名 / 设备 ID / 通道 ID"
              className="w-56 mono h-9"
            />
            <Select
              aria-label="目标存储节点"
              value={routeTarget}
              onValueChange={setRouteTarget}
            >
              {enabledTargets.length > 0 ? (
                enabledTargets.map((t) => (
                  <option key={t.id} value={t.id}>
                    {t.id}
                  </option>
                ))
              ) : (
                <option value="default">default（请先启用）</option>
              )}
            </Select>
            <Button
              size="sm"
              variant="outline"
              disabled={busy || creating || loading || !ready || enabledTargets.length === 0}
            >
              绑定路由
            </Button>
          </form>
        )}
        <div className="scroll">
          <table>
            <thead>
              <tr>
                <th>范围</th>
                <th>选择器</th>
                <th>目标存储节点</th>
                {canManage && <th>操作</th>}
              </tr>
            </thead>
            <tbody>
              {routes.length === 0 ? (
                <tr>
                  <td colSpan={canManage ? 4 : 3} className="rec-empty-cell">
                    暂无自定义路由（本机录像默认使用 default 节点）
                  </td>
                </tr>
              ) : (
                routes.map((r) => (
                  <tr key={`${r.scope}:${r.selector}`}>
                    <td>{scopeLabel[r.scope] ?? r.scope}</td>
                    <td className="mono">{r.selector}</td>
                    <td className="mono">{r.target}</td>
                    {canManage && (
                      <td>
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={busy || creating || loading || !ready}
                          onClick={() => void removeRoute(r)}
                        >
                          <Trash2 size={12} /> 移除
                        </Button>
                      </td>
                    )}
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </div>

      {/* Local fallback upload queue */}
      <div className="rec-box">
        <div className="rec-box-head flex-wrap gap-2">
          <h3>本机归档上传队列 ({jobs.length})</h3>
        </div>
        <div className="scroll">
          <table>
            <thead>
              <tr>
                <th>录像文件</th>
                <th>存储节点</th>
                <th>S3 对象键</th>
                <th>状态</th>
                <th className="num">尝试次数</th>
                <th>最近错误</th>
                <th>更新时间</th>
              </tr>
            </thead>
            <tbody>
              {jobs.length === 0 ? (
                <tr>
                  <td colSpan={7} className="rec-empty-cell">
                    暂无本机待上传任务（ZLM 直传录像完成即归档，不进入此队列）
                  </td>
                </tr>
              ) : (
                jobs.map((j) => {
                  const meta = jobStatusLabel[j.status] ?? jobStatusLabel.pending;
                  return (
                    <tr key={j.record_id}>
                      <td className="mono">{j.file_name || j.record_id}</td>
                      <td className="mono text-xs">{j.storage_id || "default"}</td>
                      <td className="mono text-xs">{j.object_key}</td>
                      <td>
                        <span className={"presence " + meta.cls}>
                          {meta.label}
                        </span>
                      </td>
                      <td className="num mono">{j.attempts}</td>
                      <td className="text-xs text-[var(--muted-foreground)]">
                        {j.last_error || "—"}
                      </td>
                      <td className="mono text-xs">{j.updated}</td>
                    </tr>
                  );
                })
              )}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
