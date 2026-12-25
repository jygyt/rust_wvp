import { useEffect, useRef, useState } from "react";
import { Activity, RefreshCw, Unplug, X } from "lucide-react";
import type { Channel } from "./catalog";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/ui/primitives";

type ViewerInfo = {
  id: string;
  account: string;
  sessions: number;
  current: boolean;
  ttl: number;
};
type LiveGroup = {
  channel_id: string;
  profile?: string;
  stream: string;
  phase: string;
  viewers: ViewerInfo[];
};
const phaseLabels: Record<string, string> = {
  ready: "播放中",
  starting: "建流中",
  closing: "关闭中",
};

async function request<T>(path: string, data?: unknown): Promise<T> {
  const res = await fetch(
    "/api/v1/" + path,
    data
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
          403: "没有查看或管理观看会话的权限",
          404: "该观看租约已结束",
        } as Record<number, string>
      )[res.status] ?? "无法读取活跃会话",
    );
  }
  if (res.status === 204) return undefined as T;
  return res.json();
}

export function LiveSessions({
  channels,
  openSignal = 0,
  triggerVariant = "outline",
  triggerSize = "default",
}: {
  channels: Channel[];
  openSignal?: number;
  triggerVariant?: "outline" | "ghost";
  triggerSize?: "sm" | "default";
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [groups, setGroups] = useState<LiveGroup[]>([]);
  const [names, setNames] = useState<Map<string, string>>(new Map());
  const [busy, setBusy] = useState(false);
  const [kicking, setKicking] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [stamp, setStamp] = useState("");

  useEffect(() => {
    if (openSignal > 0) {
      setNotice("");
      if (!ref.current?.open) ref.current?.showModal();
      void load();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [openSignal]);

  async function load() {
    setBusy(true);
    setError("");
    try {
      const [list, items] = await Promise.all([
        request<LiveGroup[]>("live-sessions"),
        channels.length
          ? Promise.resolve(channels)
          : request<Channel[]>("channels").catch(() => []),
      ]);
      setGroups(list);
      setNames(new Map(items.map((c) => [c.id, c.name])));
      setStamp(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function revoke(channelId: string, viewer: ViewerInfo) {
    setKicking(viewer.id);
    setError("");
    setNotice("");
    try {
      await request(`live-sessions/${channelId}/revoke`, { viewer: viewer.id });
      setNotice("已断开该观看连接，同通道其他观看者不受影响。");
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setKicking("");
    }
  }

  const rows = groups.flatMap((g) =>
    g.viewers.map((v) => ({ group: g, viewer: v })),
  );

  return (
    <>
      <Button
        variant={triggerVariant}
        size={triggerSize}
        title="查看并管理当前活跃观看会话"
        onClick={() => {
          setNotice("");
          ref.current?.showModal();
          void load();
        }}
      >
        <Activity size={14} />
        <span className="hidden xl:inline">活跃会话</span>
      </Button>
      <dialog
        ref={ref}
        className="sessions-dialog"
        aria-labelledby="sessions-heading"
      >
        <div className="row">
          <h1 id="sessions-heading">活跃观看会话</h1>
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
              aria-label="关闭"
              onClick={() => ref.current?.close()}
            >
              <X size={16} />
            </button>
          </div>
        </div>
        <p>
          共 {groups.length} 路源流 · {rows.length} 个观看租约
          {stamp ? ` · ${stamp} 更新` : ""}
        </p>
        {notice && <p role="status">{notice}</p>}
        {error && (
          <p role="alert">
            {error} <button onClick={() => void load()}>重试</button>
          </p>
        )}
        <div className="scroll sessions-table">
          <table>
            <thead>
              <tr>
                <th>通道</th>
                <th>账户</th>
                <th>状态</th>
                <th className="num">媒体连接</th>
                <th className="num">剩余租期</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {rows.map(({ group, viewer }) => (
                <tr
                  key={
                    group.channel_id +
                    ":" +
                    (group.profile ?? "main") +
                    ":" +
                    viewer.id
                  }
                >
                  <td>
                    {names.get(group.channel_id) ?? group.channel_id}
                    <span className="session-tag">
                      {group.profile === "sub" ? "子流" : "主流"}
                    </span>
                  </td>
                  <td>
                    {viewer.account}
                    {viewer.current && (
                      <span className="session-tag">当前</span>
                    )}
                  </td>
                  <td>{phaseLabels[group.phase] ?? group.phase}</td>
                  <td className="num">{viewer.sessions}</td>
                  <td className="num">{viewer.ttl}s</td>
                  <td>
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={kicking === viewer.id}
                      onClick={() => void revoke(group.channel_id, viewer)}
                    >
                      <Unplug />
                      {kicking === viewer.id ? "断开中…" : "断开"}
                    </Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {!busy && !rows.length && (
            <EmptyState
              compact
              icon={<Activity size={18} />}
              title="当前没有活跃的实时观看会话"
              description="开启预览后，可在此查看源流复用情况并单独断开指定连接。"
            />
          )}
        </div>
      </dialog>
    </>
  );
}
