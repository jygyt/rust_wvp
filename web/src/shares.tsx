import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Check,
  Copy,
  Link2,
  RefreshCw,
  Search,
  ShieldOff,
  X,
} from "lucide-react";
import type { Channel } from "./catalog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { EmptyState, PaginationBar, TableSkeleton } from "@/components/ui/primitives";

import { Select } from "@/components/ui/select";
type ShareRow = {
  id: string;
  channel_id: string;
  channel_name: string;
  profile: "main" | "sub";
  label: string;
  created_by: string;
  expires_at: number;
  revoked: boolean;
  expired: boolean;
  active_viewers: number;
  created: string;
};

type CreatedShare = {
  id: string;
  token: string;
  channel_id: string;
  profile: "main" | "sub";
  label: string;
  expires_at: number;
  url: string;
};

async function req<T>(path: string, data?: unknown): Promise<T> {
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
          400: "请检查通道、有效期（60秒–7天）与备注长度",
          403: "没有分享或撤销该通道的权限",
          404: "通道或分享链接不存在",
        } as Record<number, string>
      )[res.status] ?? "分享服务请求失败",
    );
  }
  if (res.status === 204) return undefined as T;
  return (await res.json()) as T;
}

function fmtExpiry(epoch: number) {
  return new Date(epoch * 1000).toLocaleString("zh-CN", { hour12: false });
}

export function ShareDialog({
  open,
  initialChannelId,
  channels,
  onClose,
}: {
  open: boolean;
  initialChannelId?: string;
  channels: Channel[];
  onClose: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [allChannels, setAllChannels] = useState<Channel[]>(channels);
  const [rows, setRows] = useState<ShareRow[]>();
  const [channelId, setChannelId] = useState(initialChannelId ?? "");
  const [profile, setProfile] = useState<"main" | "sub">("main");
  const [label, setLabel] = useState("");
  const [ttl, setTtl] = useState("3600");
  const [created, setCreated] = useState<CreatedShare | null>(null);
  const [copied, setCopied] = useState(false);
  const [busy, setBusy] = useState(false);
  const [creating, setCreating] = useState(false);
  const [revoking, setRevoking] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [shareQ, setShareQ] = useState("");
  const [shareFilter, setShareFilter] = useState<"all" | "active" | "inactive">("all");
  const [sharePage, setSharePage] = useState(1);
  const sharePageSize = 20;

  const shareStats = useMemo(() => {
    const list = rows ?? [];
    const active = list.filter((r) => !r.revoked && !r.expired).length;
    return { total: list.length, active, inactive: list.length - active };
  }, [rows]);

  const filteredShares = useMemo(() => {
    if (!rows) return null;
    const kw = shareQ.trim().toLowerCase();
    return rows.filter((r) => {
      const isAct = !r.revoked && !r.expired;
      if (shareFilter === "active" && !isAct) return false;
      if (shareFilter === "inactive" && isAct) return false;
      if (!kw) return true;
      return (r.channel_name + r.channel_id + r.label + r.created_by)
        .toLowerCase()
        .includes(kw);
    });
  }, [rows, shareQ, shareFilter]);

  const pagedShares = useMemo(
    () =>
      filteredShares?.slice(
        (sharePage - 1) * sharePageSize,
        sharePage * sharePageSize,
      ) ?? null,
    [filteredShares, sharePage],
  );

  useEffect(() => {
    setAllChannels(channels);
  }, [channels]);

  const load = useCallback(async () => {
    setBusy(true);
    try {
      const [list, items] = await Promise.all([
        req<ShareRow[]>("shares"),
        channels.length ? Promise.resolve(channels) : req<Channel[]>("channels").catch(() => []),
      ]);
      setRows(list);
      setAllChannels(items);
      if (!channelId && items.length) setChannelId(items[0].id);
      setError("");
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }, [channels, channelId]);

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (open) {
      setCreated(null);
      setNotice("");
      setError("");
      setCopied(false);
      if (initialChannelId) setChannelId(initialChannelId);
      if (!dialog.open) dialog.showModal();
      void load();
    } else if (dialog.open) {
      dialog.close();
    }
  }, [open, initialChannelId, load]);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (!channelId) {
      setError("请先选择通道");
      return;
    }
    setCreating(true);
    setError("");
    setNotice("");
    try {
      const res = await req<CreatedShare>("shares", {
        channel_id: channelId,
        profile,
        label: label.trim(),
        ttl_secs: Number(ttl),
      });
      setCreated(res);
      setLabel("");
      setCopied(false);
      setNotice("已生成独立免登录分享链接，请立即复制保存。");
      await load();
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setCreating(false);
    }
  }

  async function revoke(id: string) {
    setRevoking(id);
    setError("");
    setNotice("");
    try {
      await req(`shares/${id}/revoke`, {});
      setNotice("已撤销分享链接，关联观看连接已即时断开且不可重用。");
      if (created?.id === id) setCreated(null);
      await load();
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setRevoking("");
    }
  }

  const shareUrl = created ? `${location.origin}${created.url}` : "";

  async function copyUrl() {
    if (!shareUrl) return;
    try {
      await navigator.clipboard.writeText(shareUrl);
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    } catch {
      /* ignore */
    }
  }

  return (
    <dialog
      ref={ref}
      className="sessions-dialog share-dialog"
      aria-labelledby="share-title"
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
    >
      <div className="row">
        <h1 id="share-title">免登录分享管理</h1>
        <div className="flex items-center gap-1.5">
          <Button
            variant="outline"
            size="sm"
            disabled={busy}
            onClick={() => void load()}
          >
            <RefreshCw size={13} />
            刷新
          </Button>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭分享管理"
            onClick={onClose}
          >
            <X size={16} />
          </button>
        </div>
      </div>
      <p>
        分享链接与管理端会话隔离，走 ZLM <code className="mono">on_play</code>{" "}
        鉴权并计入源流引用；撤销后立即踢断并拒绝重用。
      </p>

      <form className="share-form" onSubmit={submit}>
        <label>
          通道
          <Select
            className="policy"
            value={channelId}
            onChange={(e) => setChannelId(e.target.value)}
            required
          >
            {allChannels.length === 0 && <option value="">暂无可选通道</option>}
            {allChannels.map((c) => (
              <option key={c.id} value={c.id}>
                {c.name} ({c.code})
              </option>
            ))}
          </Select>
        </label>
        <label>
          码流档位
          <Select
            className="policy"
            value={profile}
            onChange={(e) => setProfile(e.target.value as "main" | "sub")}
          >
            <option value="main">主码流</option>
            <option value="sub">子码流</option>
          </Select>
        </label>
        <label>
          有效期
          <Select
            className="policy"
            value={ttl}
            onChange={(e) => setTtl(e.target.value)}
          >
            <option value="600">10 分钟</option>
            <option value="3600">1 小时</option>
            <option value="21600">6 小时</option>
            <option value="86400">24 小时</option>
            <option value="604800">7 天</option>
          </Select>
        </label>
        <label className="share-label-field">
          备注（可选）
          <Input
            maxLength={80}
            value={label}
            onChange={(e) => setLabel(e.target.value)}
            placeholder="例如：临时巡检外链"
          />
        </label>
        <Button type="submit" disabled={creating || !allChannels.length}>
          <Link2 size={15} />
          {creating ? "创建中…" : "生成链接"}
        </Button>
      </form>

      {created && (
        <div className="share-created" role="status">
          <div>
            <strong>完整分享链接（关闭后不再显示完整令牌）</strong>
            <code className="mono">{shareUrl}</code>
          </div>
          <Button variant="outline" size="sm" onClick={() => void copyUrl()}>
            {copied ? <Check size={14} /> : <Copy size={14} />}
            {copied ? "已复制" : "复制链接"}
          </Button>
        </div>
      )}

      {notice && !created && <p role="status">{notice}</p>}
      {error && (
        <p role="alert">
          {error} <button onClick={() => void load()}>重试</button>
        </p>
      )}

      <div className="flex flex-wrap items-center gap-2 mt-3">
        <div className="search-box flex-1">
          <Search size={14} />
          <Input
            aria-label="搜索分享链接"
            value={shareQ}
            onChange={(e) => {
              setShareQ(e.target.value);
              setSharePage(1);
            }}
            placeholder="搜索通道、备注或创建人…"
          />
        </div>
        <div className="filter-chips" role="group" aria-label="分享状态">
          {(
            [
              ["all", "全部", shareStats.total],
              ["active", "有效", shareStats.active],
              ["inactive", "已失效", shareStats.inactive],
            ] as const
          ).map(([k, lbl, cnt]) => (
            <button
              key={k}
              type="button"
              aria-pressed={shareFilter === k}
              onClick={() => {
                setShareFilter(k);
                setSharePage(1);
              }}
            >
              {lbl} ({cnt})
            </button>
          ))}
        </div>
      </div>

      <div className="scroll sessions-table">
        <table>
          <thead>
            <tr>
              <th>通道</th>
              <th>备注</th>
              <th>创建人</th>
              <th>到期时间</th>
              <th>状态</th>
              <th className="num">观看</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {!pagedShares ? (
              <TableSkeleton cols={7} rows={2} />
            ) : (
              pagedShares.map((row) => {
                const active = !row.revoked && !row.expired;
                return (
                  <tr key={row.id}>
                    <td>
                      {row.channel_name || row.channel_id}
                      <span className="session-tag">
                        {row.profile === "sub" ? "子流" : "主流"}
                      </span>
                    </td>
                    <td>{row.label || "—"}</td>
                    <td>{row.created_by}</td>
                    <td className="mono">{fmtExpiry(row.expires_at)}</td>
                    <td>
                      <span
                        className={
                          "presence " + (active ? "online" : "offline")
                        }
                      >
                        {row.revoked
                          ? "已撤销"
                          : row.expired
                            ? "已过期"
                            : "有效"}
                      </span>
                    </td>
                    <td className="num">{row.active_viewers}</td>
                    <td>
                      <Button
                        variant="outline"
                        size="sm"
                        disabled={!active || revoking === row.id}
                        onClick={() => void revoke(row.id)}
                      >
                        <ShieldOff size={14} />
                        {revoking === row.id ? "撤销中…" : "撤销"}
                      </Button>
                    </td>
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
        {filteredShares && filteredShares.length === 0 && (
          <EmptyState
            compact
            icon={<Link2 size={18} />}
            title={
              rows?.length ? "未找到匹配的分享链接" : "当前没有分享链接"
            }
            description={
              rows?.length
                ? "请调整搜索关键词或状态筛选。"
                : "在上方选择通道并设定有效期即可生成临时播放地址。"
            }
          />
        )}
      </div>
      {filteredShares && filteredShares.length > sharePageSize && (
        <PaginationBar
          asFooter={false}
          total={filteredShares.length}
          unit="条分享链接"
          page={sharePage}
          pageSize={sharePageSize}
          onPageChange={setSharePage}
        />
      )}
    </dialog>
  );
}
