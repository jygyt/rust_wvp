import { Ptz } from "./ptz";
import { connectRtc } from "./rtc";
import { Crosshair } from "lucide-react";
import { useEffect, useState, useRef } from "react";
import {
  Cctv,
  Maximize,
  MonitorPlay,
  Search,
  Square,
  PanelLeft,
  RotateCcw,
} from "lucide-react";
import type { Channel } from "./catalog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import "./live.css";

type Device = { id: string; name: string; status: string };
type View = { channel: Channel; key: number };
type Session = { lease: string };
type Stream = { state: string; url: string | null };
const errors: Record<string, string> = {
  sip_error: "设备未接听或拒绝点播",
  rtp_error: "媒体节点无法分配 RTP 端口",
  media_timeout: "未收到视频流，请检查 RTP 网络",
  disconnected: "设备连接已断开",
  closing: "正在结束上一会话，请稍后重试",
};
async function post<T>(path: string, data: unknown): Promise<T> {
  const res = await fetch("/api/v1/live-sessions" + path, {
    method: "POST",
    headers: { "X-WVP": "1", "Content-Type": "application/json" },
    body: JSON.stringify(data),
    keepalive: path.endsWith("/stop"),
    signal: AbortSignal.timeout(10000),
  });
  if (!res.ok)
    throw Error(
      (
        {
          401: "登录已失效，请重新登录",
          403: "没有此通道的预览权限",
          404: "通道或租约已失效",
          409: "设备未连接或上一会话正在关闭",
          503: "请检查媒体节点及 RTP 地址配置",
        } as Record<number, string>
      )[res.status] ?? "点播请求失败",
    );
  return res.status === 204 ? (undefined as T) : await res.json();
}
function Player({
  channel,
  retry,
  rtc,
  report,
}: {
  channel: Channel;
  retry: () => void;
  rtc: boolean;
  report: (lease: string) => void;
}) {
  const [protocol, label] = useState("");
  const video = useRef<HTMLVideoElement>(null);
  const [hint, set] = useState("正在申请视频流…"),
    [error, warn] = useState("");
  useEffect(() => {
    const el = video.current!;
    let active = true,
      lease = "",
      timer = 0,
      firstFrame = 0;
    let player:
      ReturnType<typeof import("mpegts.js").default.createPlayer> | undefined;
    let peer: RTCPeerConnection | undefined;
    let attempt: AbortController | undefined;
    function closeRtc() {
      attempt?.abort();
      attempt = undefined;
      peer?.close();
      peer = undefined;
      el.srcObject = null;
    }
    function release() {
      if (!lease) return;
      void post("/" + channel.id + "/stop", { lease }).catch(() => {});
      lease = "";
    }
    function stop() {
      active = false;
      window.clearTimeout(timer);
      window.clearTimeout(firstFrame);
      report("");
      release();
      closeRtc();
      const old = player;
      player = undefined;
      old?.destroy();
    }
    function fail(message: string) {
      if (active) {
        warn(message);
        stop();
      }
    }
    const playing = () => {
      if (active) {
        window.clearTimeout(firstFrame);
        report(lease);
        set("");
      }
    };
    el.addEventListener("playing", playing);
    async function poll() {
      try {
        const result = await post<Stream>("/" + channel.id + "/renew", {
          lease,
        });
        if (!active) return;
        if (result.state === "ready" && result.url) {
          if (!player && !peer) {
            if (rtc && typeof RTCPeerConnection !== "undefined") {
              set("正在连接 WebRTC…");
              attempt = new AbortController();
              const controller = attempt;
              const timeout = window.setTimeout(() => controller.abort(), 6500);
              try {
                peer = new RTCPeerConnection();
                await connectRtc(
                  el,
                  peer,
                  (sdp) => post("/" + channel.id + "/webrtc", { lease, sdp }),
                  controller.signal,
                );
                if (!active) return;
                label("WebRTC");
                peer.onconnectionstatechange = () => {
                  if (active && peer?.connectionState === "failed")
                    fail("WebRTC 已断开，请重试");
                };
              } catch {
                closeRtc();
                if (!active) return;
                set("WebRTC 不可用，正在切换 WS-FLV…");
              } finally {
                window.clearTimeout(timeout);
              }
            }
          }
          if (!player && !peer) {
            label("WS-FLV");
            if (!rtc) set("正在解码…");
            const { default: mpeg } = await import("mpegts.js");
            if (!active) return;
            if (!mpeg.isSupported()) return fail("浏览器不支持 MSE 播放");
            player = mpeg.createPlayer(
              { type: "flv", isLive: true, url: result.url, hasAudio: false },
              { enableStashBuffer: false, liveBufferLatencyChasing: true },
            );
            player.on(mpeg.Events.ERROR, () =>
              fail("播放失败，请检查 WS-FLV、播放鉴权或编码"),
            );
            player.attachMediaElement(el);
            firstFrame = window.setTimeout(
              () => fail("首帧超时，请检查设备编码"),
              15000,
            );
            player.load();
            await el.play();
          }
        } else if (result.state !== "starting")
          return fail(errors[result.state] ?? "点播失败");
        if (active)
          timer = window.setTimeout(poll, player || peer ? 8000 : 800);
      } catch (e) {
        fail((e as Error).message);
      }
    }
    void post<Session>("", { channel_id: channel.id })
      .then((s) => {
        lease = s.lease;
        if (!active) {
          release();
          return;
        }
        set("等待设备发送视频…");
        void poll();
      })
      .catch((e) => fail(e.message));
    window.addEventListener("pagehide", stop);
    return () => {
      window.removeEventListener("pagehide", stop);
      el.removeEventListener("playing", playing);
      stop();
    };
  }, [channel.id, rtc]);
  return (
    <>
      <video muted playsInline ref={video} />
      {!error && !hint && <span className="protocol">{protocol}</span>}
      {(error || hint) && (
        <div className="live-hint" role="status">
          {error || hint}
          {error && (
            <button onClick={retry}>
              <RotateCcw size={14} />
              重试
            </button>
          )}
        </div>
      )}
    </>
  );
}
export function Live({
  devices,
  channels,
  initial,
}: {
  devices: Device[];
  channels: Channel[];
  initial: Channel | null;
}) {
  const [size, layout] = useState(
    initial || matchMedia("(max-width:850px)").matches ? 1 : 4,
  );
  const [views, update] = useState<Record<number, View>>(
    initial ? { 0: { channel: initial, key: 0 } } : {},
  );
  const [focus, select] = useState(0),
    [q, search] = useState(""),
    [sidebar, show] = useState(true);
  const [ptz, toggle] = useState(false);
  const [preferRtc, prefer] = useState(size === 1);
  const [leases, bind] = useState<Record<number, string>>({});
  const current = views[focus];
  const serial = useRef(0);
  const sources = new Map(devices.map((d) => [d.id, d]));
  const filtered = channels.filter((c) =>
    (c.name + c.code + sources.get(c.device)?.name)
      .toLowerCase()
      .includes(q.trim().toLowerCase()),
  );
  function play(i: number, channel: Channel) {
    const item = { channel, key: ++serial.current };
    update((old) => ({ ...old, [i]: item }));
    const empty = Array.from({ length: size }, (_, n) => n).find(
      (n) => n !== i && !views[n],
    );
    select(ptz ? i : (empty ?? i));
  }
  function remove(i: number) {
    update((old) => {
      const next = { ...old };
      delete next[i];
      return next;
    });
    select(i);
  }
  return (
    <div className="live panel">
      <div className="live-tools">
        <button
          title="切换通道列表"
          aria-label="切换通道列表"
          aria-pressed={sidebar}
          onClick={() => show(!sidebar)}
        >
          <PanelLeft size={16} />
        </button>
        <span>画面 {String(focus + 1).padStart(2, "0")}</span>
        <button
          className="ptz-toggle"
          aria-pressed={ptz}
          title="云台控制"
          onClick={() => toggle(!ptz)}
        >
          <Crosshair size={16} />
          云台
        </button>
        <select
          className="policy"
          aria-label="播放协议"
          value={preferRtc ? "rtc" : "flv"}
          onChange={(e) => prefer(e.target.value === "rtc")}
        >
          <option value="rtc">WebRTC 优先</option>
          <option value="flv">WS-FLV</option>
        </select>
        <div className="layouts">
          {[1, 4, 9, 16].map((n) => (
            <button
              key={n}
              aria-pressed={size === n}
              title={n + " 分屏"}
              onClick={() => {
                const retained: Record<number, View> = {};
                for (const [i, v] of Object.entries(views))
                  if (Number(i) < n) retained[Number(i)] = v;
                if (n === 1 && views[focus]) retained[0] = views[focus];
                update(retained);
                select(0);
                layout(n);
                prefer(n === 1);
              }}
            >
              {n}
            </button>
          ))}
        </div>
        <Button
          variant="outline"
          size="sm"
          disabled={!Object.keys(views).length}
          onClick={() => {
            update({});
            select(0);
          }}
        >
          <Square />
          全部停止
        </Button>
      </div>
      <div className="live-body">
        {sidebar && (
          <aside>
            <label>
              <Search />
              <Input
                placeholder="搜索设备或通道"
                value={q}
                onChange={(e) => search(e.target.value)}
                aria-label="搜索视频通道"
              />
            </label>
            {!filtered.length && (
              <p>
                {q
                  ? "没有匹配的通道"
                  : "设备注册并同步目录后，通道将显示在这里。"}
              </p>
            )}
            {filtered.map((c) => {
              const d = sources.get(c.device);
              const offline = d?.status !== "online" || c.status === "OFF";
              return (
                <button
                  key={c.id}
                  title={c.code}
                  disabled={offline}
                  onClick={() => play(focus, c)}
                >
                  <Cctv size={16} />
                  <span>
                    {c.name}
                    <small>
                      {d?.name} ·{" "}
                      {offline
                        ? "离线"
                        : c.status === "ON"
                          ? "在线"
                          : "状态未知"}
                    </small>
                  </span>
                </button>
              );
            })}
          </aside>
        )}
        <div
          className="wall"
          style={{
            gridTemplateColumns:
              "repeat(" + Math.sqrt(size) + ",minmax(0,1fr))",
            gridTemplateRows: "repeat(" + Math.sqrt(size) + ",minmax(0,1fr))",
          }}
        >
          {Array.from({ length: size }, (_, i) => {
            const v = views[i];
            return (
              <section
                key={i}
                tabIndex={0}
                aria-label={"画面 " + (i + 1)}
                data-active={focus === i}
                onClick={() => select(i)}
                onKeyDown={(e) => {
                  if (e.currentTarget === e.target && e.key === "Enter")
                    select(i);
                }}
              >
                {v ? (
                  <Player
                    key={v.key + "-" + preferRtc}
                    rtc={preferRtc}
                    report={(value) =>
                      bind((old) => {
                        const next = { ...old };
                        if (value) next[v.key] = value;
                        else delete next[v.key];
                        return next;
                      })
                    }
                    channel={v.channel}
                    retry={() => play(i, v.channel)}
                  />
                ) : (
                  <div className="live-hint">
                    <MonitorPlay size={24} />
                    {i === focus &&
                      size <= 4 &&
                      (sidebar ? "选择通道播放" : "展开通道列表播放")}
                  </div>
                )}
                <div className="tile-name">
                  <b>{String(i + 1).padStart(2, "0")}</b>
                  <span>{v?.channel.name}</span>
                  {v && (
                    <>
                      <button
                        title="全屏"
                        aria-label="全屏"
                        onClick={(e) => {
                          const tile = e.currentTarget.closest("section");
                          if (document.fullscreenElement)
                            void document.exitFullscreen();
                          else void tile?.requestFullscreen();
                        }}
                      >
                        <Maximize size={15} />
                      </button>
                      <button
                        title="停止"
                        aria-label="停止"
                        onClick={() => remove(i)}
                      >
                        <Square size={14} />
                      </button>
                    </>
                  )}
                </div>
              </section>
            );
          })}
        </div>
        {ptz && (
          <Ptz
            key={current?.key ?? -1}
            name={current?.channel.name ?? "未选择通道"}
            channel={current?.channel.id ?? ""}
            lease={current ? (leases[current.key] ?? "") : ""}
          />
        )}
      </div>
    </div>
  );
}
