import { useMemo, useState } from "react";
import { Cctv, ChevronRight, Network, RefreshCw, Search } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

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
  name: string;
  updated: string;
  status: "ON" | "OFF" | "UNKNOWN";
};
type Source = {
  id: string;
  name: string;
  status: string;
  sync: keyof typeof phases;
};
export function Catalog({
  devices,
  channels,
  sync,
  play,
  share,
  canSync = true,
  canPlay = true,
}: {
  play: (c: Channel) => void;
  share?: (c: Channel) => void;
  devices: Source[];
  channels: Channel[];
  sync: (id: string) => Promise<void>;
  canSync?: boolean;
  canPlay?: boolean;
}) {
  const [device, choose] = useState(""),
    [channel, select] = useState(""),
    [q, setQ] = useState(""),
    [page, go] = useState(0);
  const grouped = useMemo(() => {
    const m = new Map<string, Channel[]>();
    for (const c of channels) {
      if (!m.has(c.device)) m.set(c.device, []);
      m.get(c.device)!.push(c);
    }
    return m;
  }, [channels]);
  const sources = new Map(devices.map((d) => [d.id, d]));
  const d = sources.get(device);
  const filtered = (device ? (grouped.get(device) ?? []) : channels).filter(
    (c) =>
      (!channel || c.id === channel) &&
      (c.name + c.code).toLowerCase().includes(q.trim().toLowerCase()),
  );
  const pages = Math.max(1, Math.ceil(filtered.length / 25)),
    index = Math.min(page, pages - 1);
  function focus(id = "", child = "") {
    choose(id);
    select(child);
    go(0);
    setQ("");
  }
  return (
    <div className="catalog panel">
      <aside aria-label="设备树">
        <button
          className="tree-root"
          aria-pressed={!device}
          onClick={() => focus()}
        >
          <Network size={16} />
          全部通道 <b>{channels.length}</b>
        </button>
        {devices.map((source) => {
          const list = grouped.get(source.id) ?? [];
          return (
            <div key={source.id}>
              <button
                title={source.id}
                aria-expanded={device === source.id}
                aria-pressed={device === source.id && !channel}
                onClick={() =>
                  focus(device === source.id && !channel ? "" : source.id)
                }
              >
                <ChevronRight size={15} />
                <span>{source.name}</span>
                <b>{list.length}</b>
              </button>
              {device === source.id &&
                list.map((c) => (
                  <button
                    key={c.id}
                    className="leaf"
                    aria-pressed={channel === c.id}
                    onClick={() => focus(source.id, c.id)}
                  >
                    <Cctv size={14} />
                    <span>{c.name}</span>
                  </button>
                ))}
            </div>
          );
        })}
      </aside>
      <section>
        <div className="row">
          <Search size={16} />
          <Input
            placeholder="搜索通道名称或编号"
            aria-label="搜索通道"
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              go(0);
            }}
          />
          {d && (
            <>
              <span>{phases[d.sync]}</span>
              {canSync && (
                <Button
                  variant="outline"
                  disabled={
                    d.status !== "online" ||
                    ["queued", "syncing"].includes(d.sync)
                  }
                  onClick={() => sync(d.id)}
                >
                  <RefreshCw />
                  同步目录
                </Button>
              )}
            </>
          )}
        </div>
        <div className="scroll">
          <table>
            <thead>
              <tr>
                <th>通道名称</th>
                <th>国标编号</th>
                <th>所属设备</th>
                <th>目录状态</th>
                <th>上次同步</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {filtered.slice(index * 25, index * 25 + 25).map((c) => {
                const source = sources.get(c.device);
                return (
                  <tr key={c.id}>
                    <td>
                      <Cctv size={16} />
                      {c.name}
                    </td>
                    <td>{c.code}</td>
                    <td>{source?.name ?? c.device}</td>
                    <td>
                      {source?.status !== "online"
                        ? "设备未连接"
                        : { ON: "在线", OFF: "离线", UNKNOWN: "未知" }[
                            c.status
                          ]}
                    </td>
                    <td>
                      {new Date(
                        c.updated.replace(" ", "T") + "Z",
                      ).toLocaleString("zh-CN", { hour12: false })}
                    </td>
                    <td>
                      <div className="ov-row-actions">
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={
                            !canPlay ||
                            source?.status !== "online" ||
                            c.status === "OFF"
                          }
                          onClick={() => play(c)}
                        >
                          预览
                        </Button>
                        {canPlay && share && (
                          <Button
                            size="sm"
                            variant="outline"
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
            </tbody>
          </table>
        </div>
        {!filtered.length && (
          <div className="empty">
            <Cctv />
            {q || channel
              ? "没有匹配通道"
              : "暂无通道，设备注册后将自动查询目录。"}
            {(q || channel) && (
              <Button variant="outline" onClick={() => focus(device)}>
                清空筛选
              </Button>
            )}
          </div>
        )}
        <footer className="row">
          共 {filtered.length} 个通道{" "}
          <Button
            variant="outline"
            disabled={!index}
            onClick={() => go(index - 1)}
          >
            上一页
          </Button>
          {index + 1} / {pages}
          <Button
            variant="outline"
            disabled={index + 1 >= pages}
            onClick={() => go(index + 1)}
          >
            下一页
          </Button>
        </footer>
      </section>
    </div>
  );
}
