import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Cctv,
  Download,
  Pause,
  Play,
  RefreshCw,
  Search,
  Square,
  XCircle,
} from "lucide-react";
import type { Channel } from "./catalog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

type DeviceLite = { id: string; name: string; status: string };

type RecordItem = {
  device_id: string;
  name: string;
  file_path: string;
  start_time: string;
  end_time: string;
  start_epoch: number;
  end_epoch: number;
  rec_type: string;
  file_size: number;
};

type DownloadTask = {
  id: string;
  channel_id: string;
  channel_name: string;
  start_time: string;
  end_time: string;
  speed: number;
  status: string;
  progress: number;
  file_size: number;
  created_by: string;
  error: string;
  created: string;
};

function toLocalInput(d: Date) {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(
    d.getHours(),
  )}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

function normalizeIso(raw: string) {
  if (!raw) return "";
  return raw.length === 16 ? raw + ":00" : raw;
}

function fmtSize(bytes: number) {
  if (!bytes || bytes <= 0) return "—";
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024)
    return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function fmtDur(secs: number) {
  if (secs <= 0) return "—";
  const h = Math.floor(secs / 3600);
  const m = Math.floor((secs % 3600) / 60);
  const s = secs % 60;
  return h > 0
    ? `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`
    : `${m}:${String(s).padStart(2, "0")}`;
}

function fmtTick(epoch: number) {
  if (!epoch) return "—";
  const d = new Date(epoch * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(
    d.getHours(),
  )}:${pad(d.getMinutes())}`;
}

function parseInputEpoch(raw: string) {
  const iso = normalizeIso(raw);
  const ms = Date.parse(iso.endsWith("Z") ? iso : iso + "Z");
  return Number.isNaN(ms) ? 0 : Math.floor(ms / 1000);
}

const dlStatusLabel: Record<string, string> = {
  starting: "准备中",
  downloading: "下载中",
  completed: "已完成",
  cancelled: "已取消",
  failed: "失败",
};

export function Records({
  devices,
  channels,
}: {
  devices: DeviceLite[];
  channels: Channel[];
}) {
  const today = useMemo(() => {
    const start = new Date();
    start.setHours(0, 0, 0, 0);
    const end = new Date();
    end.setHours(23, 59, 59, 0);
    return { start: toLocalInput(start), end: toLocalInput(end) };
  }, []);

  const [q, setQ] = useState("");
  const [selectedId, setSelectedId] = useState(channels[0]?.id ?? "");
  const [startTime, setStartTime] = useState(today.start);
  const [endTime, setEndTime] = useState(today.end);
  const [items, setItems] = useState<RecordItem[] | null>(null);
  const [partial, setPartial] = useState(false);
  const [querying, setQuerying] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");

  // Playback state
  const [lease, setLease] = useState("");
  const [pbRange, setPbRange] = useState<{ start: number; end: number } | null>(
    null,
  );
  const [playOffset, setPlayOffset] = useState(0);
  const [paused, setPaused] = useState(false);
  const [scale, setScale] = useState("1");
  const [pbHint, setPbHint] = useState("");
  const [pbProto, setPbProto] = useState("");
  const videoRef = useRef<HTMLVideoElement>(null);
  const leaseRef = useRef("");
  const chRef = useRef(selectedId);
  chRef.current = selectedId;

  // Downloads state
  const [dlSpeed, setDlSpeed] = useState("4");
  const [downloads, setDownloads] = useState<DownloadTask[]>([]);
  const [dlBusy, setDlBusy] = useState(false);

  useEffect(() => {
    if (!selectedId && channels.length) setSelectedId(channels[0].id);
  }, [channels, selectedId]);

  const devMap = useMemo(
    () => new Map(devices.map((d) => [d.id, d])),
    [devices],
  );
  const filteredChannels = channels.filter((c) =>
    (c.name + c.code + (devMap.get(c.device)?.name ?? ""))
      .toLowerCase()
      .includes(q.trim().toLowerCase()),
  );
  const activeChannel = channels.find((c) => c.id === selectedId) ?? null;

  const loadDownloads = useCallback(async () => {
    setDlBusy(true);
    try {
      const r = await fetch("/api/v1/downloads");
      if (r.ok) setDownloads((await r.json()) as DownloadTask[]);
    } catch {
      /* ignore */
    } finally {
      setDlBusy(false);
    }
  }, []);

  useEffect(() => {
    void loadDownloads();
    const t = window.setInterval(() => {
      if (!document.hidden) void loadDownloads();
    }, 6000);
    return () => window.clearInterval(t);
  }, [loadDownloads]);

  const stopPlayback = useCallback(async (quiet = false) => {
    const curLease = leaseRef.current;
    const curCh = chRef.current;
    leaseRef.current = "";
    setLease("");
    setPbRange(null);
    setPlayOffset(0);
    setPaused(false);
    setPbProto("");
    if (videoRef.current) {
      videoRef.current.removeAttribute("src");
      videoRef.current.load();
    }
    if (curLease && curCh) {
      await fetch(`/api/v1/channels/${curCh}/playback/stop`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ lease: curLease }),
        keepalive: true,
      }).catch(() => {});
    }
    if (!quiet) setPbHint("已停止回放并释放设备会话。");
  }, []);

  useEffect(() => {
    return () => {
      if (leaseRef.current) void stopPlayback(true);
    };
  }, [stopPlayback]);

  // Poll playback renew & attach WS-FLV player once ready.
  useEffect(() => {
    if (!lease || !selectedId) return;
    let active = true;
    let timer = 0;
    let player:
      | ReturnType<typeof import("mpegts.js").default.createPlayer>
      | undefined;

    async function poll() {
      try {
        const r = await fetch(`/api/v1/channels/${selectedId}/playback/renew`, {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: JSON.stringify({ lease }),
        });
        if (!r.ok) {
          if (active) {
            setPbHint("回放租约已结束。");
            leaseRef.current = "";
            setLease("");
          }
          return;
        }
        const st = (await r.json()) as {
          state: string;
          url: string | null;
          paused: boolean;
          scale: number;
        };
        if (!active) return;
        setPaused(st.paused);
        setScale(String(st.scale));
        if (st.state === "ready" && st.url && !player && videoRef.current) {
          setPbProto("WS-FLV");
          setPbHint("");
          const { default: mpeg } = await import("mpegts.js");
          if (!active || !videoRef.current) return;
          if (!mpeg.isSupported()) {
            setPbHint("当前浏览器不支持 MSE 播放。");
            return;
          }
          player = mpeg.createPlayer(
            { type: "flv", isLive: true, url: st.url },
            { enableStashBuffer: false },
          );
          player.on(mpeg.Events.ERROR, () => {
            if (active) setPbHint("回放流中断，可点击片段重试。");
          });
          player.attachMediaElement(videoRef.current);
          player.load();
          await videoRef.current.play().catch(() => {});
        } else if (st.state !== "starting" && st.state !== "ready") {
          setPbHint("设备未响应回放请求或媒体超时。");
          leaseRef.current = "";
          setLease("");
          return;
        }
        if (active) timer = window.setTimeout(poll, player ? 8000 : 600);
      } catch {
        if (active) setPbHint("续租失败，请检查网络连接。");
      }
    }
    void poll();
    return () => {
      active = false;
      window.clearTimeout(timer);
      player?.destroy();
    };
  }, [lease, selectedId]);

  async function queryRecords() {
    if (!selectedId) {
      setError("请先在左侧选择通道。");
      return;
    }
    setQuerying(true);
    setError("");
    setNotice("");
    setPartial(false);
    try {
      const r = await fetch(`/api/v1/channels/${selectedId}/records/query`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          start_time: normalizeIso(startTime),
          end_time: normalizeIso(endTime),
        }),
      });
      if (!r.ok) {
        if (r.status === 401) location.reload();
        throw Error(
          r.status === 409
            ? "设备当前不在线，无法检索录像。"
            : r.status === 400
              ? "请确认结束时间晚于开始时间。"
              : "录像检索失败。",
        );
      }
      const data = (await r.json()) as {
        items: RecordItem[];
        complete: boolean;
        partial: boolean;
      };
      setItems(data.items);
      setPartial(data.partial);
      setNotice(
        data.items.length === 0
          ? "所选时间段内无设备录像。"
          : data.partial
            ? `设备响应超时，已合并显示 ${data.items.length} 段录像。`
            : `共检索到 ${data.items.length} 段设备录像。`,
      );
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setQuerying(false);
    }
  }

  async function startPlayback(sTime: string, eTime: string) {
    if (!selectedId) return;
    await stopPlayback(true);
    setError("");
    setPbHint("正在向设备请求回放流…");
    try {
      const r = await fetch(`/api/v1/channels/${selectedId}/playback/start`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          start_time: normalizeIso(sTime),
          end_time: normalizeIso(eTime),
        }),
      });
      if (!r.ok) {
        throw Error(
          r.status === 409
            ? "设备不在线，无法发起回放。"
            : r.status === 503
              ? "媒体节点暂不可用。"
              : "发起回放失败。",
        );
      }
      const data = (await r.json()) as {
        lease: string;
        start_epoch: number;
        end_epoch: number;
      };
      leaseRef.current = data.lease;
      setLease(data.lease);
      setPbRange({ start: data.start_epoch, end: data.end_epoch });
      setPlayOffset(0);
      setPaused(false);
      setScale("1");
    } catch (e) {
      setPbHint("");
      setError((e as Error).message);
    }
  }

  async function controlPlayback(
    action: "play" | "pause" | "scale" | "seek",
    extra?: { scale?: number; offset_secs?: number },
  ) {
    if (!lease || !selectedId) return;
    try {
      const r = await fetch(`/api/v1/channels/${selectedId}/playback/control`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ lease, action, ...extra }),
      });
      if (!r.ok) throw Error("流控指令发送失败");
      if (action === "pause") setPaused(true);
      if (action === "play") setPaused(false);
      if (action === "scale" && extra?.scale) {
        setScale(String(extra.scale));
        setPaused(false);
      }
      if (action === "seek" && typeof extra?.offset_secs === "number") {
        setPlayOffset(extra.offset_secs);
        setPaused(false);
        setPbHint(`已定位至 +${fmtDur(extra.offset_secs)}`);
      }
    } catch (e) {
      setError((e as Error).message);
    }
  }

  async function startDownload(sTime: string, eTime: string, size = 0) {
    if (!selectedId) return;
    setError("");
    try {
      const r = await fetch(`/api/v1/channels/${selectedId}/downloads`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          start_time: normalizeIso(sTime),
          end_time: normalizeIso(eTime),
          speed: Number(dlSpeed),
          file_size: size,
        }),
      });
      if (!r.ok) {
        throw Error(
          r.status === 409
            ? "设备不在线，无法创建下载任务。"
            : "创建下载任务失败。",
        );
      }
      setNotice(`已创建 ${dlSpeed}x 倍速下载任务。`);
      await loadDownloads();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  async function cancelDownload(taskId: string) {
    try {
      const r = await fetch(`/api/v1/downloads/${taskId}/cancel`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: "{}",
      });
      if (r.ok) {
        setNotice("已取消下载任务并回收设备会话。");
        await loadDownloads();
      }
    } catch {
      setError("取消下载任务失败。");
    }
  }

  const winStart = parseInputEpoch(startTime);
  const winEnd = Math.max(winStart + 1, parseInputEpoch(endTime));
  const winSpan = winEnd - winStart;

  function handleTimelineClick(e: React.MouseEvent<HTMLDivElement>) {
    const rect = e.currentTarget.getBoundingClientRect();
    const ratio = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
    const targetEpoch = Math.floor(winStart + ratio * winSpan);
    if (lease && pbRange) {
      const off = Math.max(0, targetEpoch - pbRange.start);
      void controlPlayback("seek", { offset_secs: off });
    } else if (items?.length) {
      const hit =
        items.find(
          (seg) => targetEpoch >= seg.start_epoch && targetEpoch <= seg.end_epoch,
        ) ?? items[0];
      void startPlayback(hit.start_time, hit.end_time);
    }
  }

  return (
    <div className="records-layout panel">
      <aside aria-label="回放通道">
        <label className="rec-search">
          <Search size={15} />
          <Input
            placeholder="搜索通道"
            aria-label="搜索回放通道"
            value={q}
            onChange={(e) => setQ(e.target.value)}
          />
        </label>
        {!filteredChannels.length && (
          <p className="rec-empty-side">暂无匹配通道</p>
        )}
        {filteredChannels.map((c) => {
          const dev = devMap.get(c.device);
          const online = dev?.status === "online";
          return (
            <button
              key={c.id}
              type="button"
              aria-pressed={selectedId === c.id}
              onClick={() => {
                if (c.id !== selectedId) {
                  void stopPlayback(true);
                  setSelectedId(c.id);
                  setItems(null);
                  setNotice("");
                  setError("");
                }
              }}
            >
              <Cctv size={15} />
              <span>
                {c.name}
                <small>
                  {dev?.name ?? c.device} · {online ? "在线" : "离线"}
                </small>
              </span>
            </button>
          );
        })}
      </aside>

      <section className="records-main">
        <div className="rec-toolbar">
          <span className="session-tag">设备录像</span>
          <label className="rec-dt">
            开始
            <input
              type="datetime-local"
              step={1}
              value={startTime}
              onChange={(e) => setStartTime(e.target.value)}
            />
          </label>
          <label className="rec-dt">
            结束
            <input
              type="datetime-local"
              step={1}
              value={endTime}
              onChange={(e) => setEndTime(e.target.value)}
            />
          </label>
          <Button
            size="sm"
            disabled={querying || !selectedId}
            onClick={() => void queryRecords()}
          >
            <Search size={14} />
            {querying ? "检索中…" : "检索录像"}
          </Button>
          <div className="rec-dl-group">
            <select
              className="policy"
              aria-label="下载倍速"
              value={dlSpeed}
              onChange={(e) => setDlSpeed(e.target.value)}
            >
              <option value="1">1x</option>
              <option value="2">2x</option>
              <option value="4">4x</option>
            </select>
            <Button
              size="sm"
              variant="outline"
              disabled={!selectedId}
              onClick={() => void startDownload(startTime, endTime)}
            >
              <Download size={14} />
              下载时段
            </Button>
          </div>
        </div>

        {(error || notice) && (
          <p
            className={error ? "rec-err" : "rec-notice"}
            role={error ? "alert" : "status"}
          >
            {error || notice}
          </p>
        )}

        <div className="rec-stage">
          <video ref={videoRef} playsInline muted controls={false} />
          {pbProto && (
            <span className="protocol">
              {pbProto} · {scale}x{paused ? " · 已暂停" : ""}
            </span>
          )}
          {!lease && !pbHint && (
            <div className="live-hint">
              {activeChannel
                ? `已选「${activeChannel.name}」，请检索并点击录像片段或时间轴回放`
                : "请先在左侧选择通道"}
            </div>
          )}
          {pbHint && (
            <div className="live-hint" role="status">
              {pbHint}
            </div>
          )}
        </div>

        <div className="rec-controls">
          <Button
            size="sm"
            variant="outline"
            disabled={!lease}
            onClick={() => void controlPlayback(paused ? "play" : "pause")}
          >
            {paused ? <Play size={14} /> : <Pause size={14} />}
            {paused ? "继续" : "暂停"}
          </Button>
          <select
            className="policy"
            aria-label="回放倍速"
            disabled={!lease}
            value={scale}
            onChange={(e) =>
              void controlPlayback("scale", { scale: Number(e.target.value) })
            }
          >
            <option value="0.5">0.5x</option>
            <option value="1">1.0x</option>
            <option value="2">2.0x</option>
            <option value="4">4.0x</option>
          </select>
          <Button
            size="sm"
            variant="outline"
            disabled={!lease}
            onClick={() => void stopPlayback()}
          >
            <Square size={14} />
            停止回放
          </Button>
          <span className="mono rec-pos">
            {pbRange ? `偏移 +${fmtDur(playOffset)}` : "未播放"}
          </span>
        </div>

        <div className="rec-timeline-wrap">
          <div
            className="rec-timeline"
            role="slider"
            aria-label="录像时间轴（点击定位）"
            aria-valuemin={winStart}
            aria-valuemax={winEnd}
            aria-valuenow={pbRange ? pbRange.start + playOffset : winStart}
            tabIndex={0}
            onClick={handleTimelineClick}
          >
            {(items ?? []).map((seg, i) => {
              const left = Math.max(
                0,
                Math.min(100, ((seg.start_epoch - winStart) / winSpan) * 100),
              );
              const right = Math.max(
                left,
                Math.min(100, ((seg.end_epoch - winStart) / winSpan) * 100),
              );
              return (
                <div
                  key={`${seg.start_time}-${i}`}
                  className="rec-seg"
                  style={{
                    left: `${left}%`,
                    width: `${Math.max(0.6, right - left)}%`,
                  }}
                  title={`${seg.start_time} ~ ${seg.end_time} (${fmtSize(
                    seg.file_size,
                  )})`}
                />
              );
            })}
            {pbRange && (
              <div
                className="rec-needle"
                style={{
                  left: `${Math.max(
                    0,
                    Math.min(
                      100,
                      ((pbRange.start + playOffset - winStart) / winSpan) * 100,
                    ),
                  )}%`,
                }}
              />
            )}
          </div>
          <div className="rec-ticks mono">
            {[0, 0.25, 0.5, 0.75, 1].map((p) => (
              <span key={p}>{fmtTick(Math.floor(winStart + p * winSpan))}</span>
            ))}
          </div>
        </div>

        <div className="rec-tables">
          <div className="rec-box">
            <div className="rec-box-head">
              <h3>
                录像片段 {items ? `(${items.length})` : ""}
                {partial && <span className="session-tag">部分结果</span>}
              </h3>
            </div>
            <div className="scroll">
              <table>
                <thead>
                  <tr>
                    <th>开始时间</th>
                    <th>结束时间</th>
                    <th className="num">时长</th>
                    <th className="num">大小</th>
                    <th>类型</th>
                    <th>操作</th>
                  </tr>
                </thead>
                <tbody>
                  {!items ? (
                    <tr>
                      <td colSpan={6} className="rec-empty-cell">
                        选择时间范围后点击「检索录像」
                      </td>
                    </tr>
                  ) : items.length === 0 ? (
                    <tr>
                      <td colSpan={6} className="rec-empty-cell">
                        所选时间段无设备录像
                      </td>
                    </tr>
                  ) : (
                    items.map((seg, i) => (
                      <tr key={`${seg.file_path}-${i}`}>
                        <td className="mono">{seg.start_time}</td>
                        <td className="mono">{seg.end_time}</td>
                        <td className="num">
                          {fmtDur(Math.max(0, seg.end_epoch - seg.start_epoch))}
                        </td>
                        <td className="num">{fmtSize(seg.file_size)}</td>
                        <td>{seg.rec_type || "all"}</td>
                        <td>
                          <div className="ov-row-actions">
                            <Button
                              size="sm"
                              variant="outline"
                              onClick={() =>
                                void startPlayback(seg.start_time, seg.end_time)
                              }
                            >
                              <Play size={13} />
                              播放
                            </Button>
                            <Button
                              size="sm"
                              variant="outline"
                              onClick={() =>
                                void startDownload(
                                  seg.start_time,
                                  seg.end_time,
                                  seg.file_size,
                                )
                              }
                            >
                              <Download size={13} />
                              下载
                            </Button>
                          </div>
                        </td>
                      </tr>
                    ))
                  )}
                </tbody>
              </table>
            </div>
          </div>

          <div className="rec-box">
            <div className="rec-box-head">
              <h3>下载任务 ({downloads.length})</h3>
              <Button
                size="sm"
                variant="outline"
                disabled={dlBusy}
                onClick={() => void loadDownloads()}
              >
                <RefreshCw size={13} />
                刷新
              </Button>
            </div>
            <div className="scroll">
              <table>
                <thead>
                  <tr>
                    <th>通道</th>
                    <th>时间段</th>
                    <th className="num">倍速</th>
                    <th>状态</th>
                    <th className="num">进度</th>
                    <th>创建人</th>
                    <th>操作</th>
                  </tr>
                </thead>
                <tbody>
                  {downloads.length === 0 ? (
                    <tr>
                      <td colSpan={7} className="rec-empty-cell">
                        暂无录像下载任务
                      </td>
                    </tr>
                  ) : (
                    downloads.map((d) => (
                      <tr key={d.id}>
                        <td>{d.channel_name || d.channel_id}</td>
                        <td className="mono">
                          {d.start_time} ~ {d.end_time}
                        </td>
                        <td className="num">{d.speed}x</td>
                        <td>{dlStatusLabel[d.status] ?? d.status}</td>
                        <td className="num">{Math.round(d.progress)}%</td>
                        <td>{d.created_by}</td>
                        <td>
                          <Button
                            size="sm"
                            variant="outline"
                            disabled={d.status !== "downloading"}
                            onClick={() => void cancelDownload(d.id)}
                          >
                            <XCircle size={13} />
                            取消
                          </Button>
                        </td>
                      </tr>
                    ))
                  )}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      </section>
    </div>
  );
}
