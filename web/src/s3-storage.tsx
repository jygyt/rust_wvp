import { useCallback, useEffect, useState } from "react";
import { Cloud, RefreshCw, Save } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Banner } from "@/components/ui/primitives";

type S3ConfigDto = {
  enabled: boolean;
  endpoint: string;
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

export function S3StorageSettings({
  canManage,
  onSynced,
}: {
  canManage: boolean;
  onSynced: () => void;
}) {
  const [enabled, setEnabled] = useState(false);
  const [endpoint, setEndpoint] = useState("");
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
  const [jobs, setJobs] = useState<S3JobRow[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");

  const load = useCallback(async () => {
    try {
      const [cRes, jRes] = await Promise.all([
        fetch("/api/v1/cloud-records/s3/config"),
        fetch("/api/v1/cloud-records/s3/jobs"),
      ]);
      if (cRes.ok) {
        const c = (await cRes.json()) as S3ConfigDto;
        setEnabled(c.enabled);
        setEndpoint(c.endpoint);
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
      }
      if (jRes.ok) {
        setJobs((await jRes.json()) as S3JobRow[]);
      }
      setError("");
    } catch {
      setError("无法加载对象存储配置");
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function save(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/cloud-records/s3/config", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          enabled,
          endpoint: endpoint.trim(),
          region: region.trim(),
          bucket: bucket.trim(),
          access_key: accessKey.trim(),
          secret_key: secretKey.trim() || undefined,
          prefix: prefix.trim(),
          path_style: pathStyle,
          allow_plain_http: allowPlain,
          delete_local_after_upload: deleteLocal,
          remote_retention_days: Number(remoteDays) || 30,
        }),
      });
      if (!res.ok) {
        throw Error(
          res.status === 400
            ? "请检查 S3 Endpoint（HTTP 须勾选明文）、存储桶、AccessKey 与 SecretKey"
            : res.status === 403
              ? "没有配置对象存储的权限"
              : "保存 S3 配置失败",
        );
      }
      setNotice("对象存储与归档策略已保存");
      await load();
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
        `归档同步完成：成功上传 ${r.uploaded}，失败重试 ${r.failed}，远端过期清理 ${r.remote_deleted}`,
      );
      await load();
      onSynced();
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="rec-tables">
      <div className="rec-box">
        <div className="rec-box-head">
          <h3 className="inline-flex items-center gap-1.5">
            <Cloud size={15} /> S3 / MinIO 对象存储与归档策略（AWS SigV4）
          </h3>
          {canManage && (
            <Button
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={() => void syncNow()}
            >
              <RefreshCw size={13} /> 立即同步与远端清理
            </Button>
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
        <form onSubmit={save} className="p-4 flex flex-col gap-3 text-xs">
          <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3">
            <label className="flex flex-col gap-1 font-medium text-muted-foreground">
              Endpoint 地址
              <Input
                value={endpoint}
                onChange={(e) => setEndpoint(e.target.value)}
                disabled={!canManage}
                placeholder="https://minio.internal:9000"
              />
            </label>
            <label className="flex flex-col gap-1 font-medium text-muted-foreground">
              存储桶 Bucket
              <Input
                value={bucket}
                onChange={(e) => setBucket(e.target.value)}
                disabled={!canManage}
                placeholder="wvp-records"
              />
            </label>
            <label className="flex flex-col gap-1 font-medium text-muted-foreground">
              区域 Region
              <Input
                value={region}
                onChange={(e) => setRegion(e.target.value)}
                disabled={!canManage}
                placeholder="us-east-1"
              />
            </label>
            <label className="flex flex-col gap-1 font-medium text-muted-foreground">
              Access Key
              <Input
                value={accessKey}
                onChange={(e) => setAccessKey(e.target.value)}
                disabled={!canManage}
              />
            </label>
            <label className="flex flex-col gap-1 font-medium text-muted-foreground">
              Secret Key{secretPreview ? `（已配置 ${secretPreview}，留空保留）` : ""}
              <Input
                type="password"
                value={secretKey}
                onChange={(e) => setSecretKey(e.target.value)}
                disabled={!canManage}
                placeholder={secretPreview ? "••••••••" : "输入 Secret Key"}
              />
            </label>
            <label className="flex flex-col gap-1 font-medium text-muted-foreground">
              对象键前缀 / 远端保留天数
              <div className="flex gap-2">
                <Input
                  value={prefix}
                  onChange={(e) => setPrefix(e.target.value)}
                  disabled={!canManage}
                  placeholder="wvp/"
                />
                <Input
                  type="number"
                  min={0}
                  max={3650}
                  className="w-24 mono"
                  value={remoteDays}
                  onChange={(e) => setRemoteDays(e.target.value)}
                  disabled={!canManage}
                  title="远端保留天数（0 表示不自动清理）"
                />
              </div>
            </label>
          </div>
          <div className="flex flex-wrap items-center gap-4">
            <label className="flex items-center gap-1.5">
              <input
                type="checkbox"
                checked={enabled}
                disabled={!canManage}
                onChange={(e) => setEnabled(e.target.checked)}
              />
              启用 S3 异步归档
            </label>
            <label className="flex items-center gap-1.5">
              <input
                type="checkbox"
                checked={pathStyle}
                disabled={!canManage}
                onChange={(e) => setPathStyle(e.target.checked)}
              />
              Path-Style（MinIO 推荐）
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
                checked={deleteLocal}
                disabled={!canManage}
                onChange={(e) => setDeleteLocal(e.target.checked)}
              />
              上传成功后删除本地副本（点播自动走 S3 Range 代理）
            </label>
            {canManage && (
              <Button size="sm" disabled={busy} className="ml-auto">
                <Save size={13} /> 保存 S3 配置
              </Button>
            )}
          </div>
        </form>
      </div>

      <div className="rec-box">
        <div className="rec-box-head">
          <h3>归档上传队列 ({jobs.length})</h3>
        </div>
        <div className="scroll">
          <table>
            <thead>
              <tr>
                <th>录像文件</th>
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
                  <td colSpan={6} className="rec-empty-cell">
                    暂无归档上传任务
                  </td>
                </tr>
              ) : (
                jobs.map((j) => {
                  const meta = jobStatusLabel[j.status] ?? jobStatusLabel.pending;
                  return (
                    <tr key={j.record_id}>
                      <td className="mono">{j.file_name || j.record_id}</td>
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
