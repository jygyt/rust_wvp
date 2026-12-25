import { Ptz } from "./ptz";
import { Talk } from "./talk";
import { connectRtc } from "./rtc";
import { Crosshair, Mic } from "lucide-react";
import { useEffect, useState, useRef } from "react";
import {
  Cctv,
  Maximize,
  MonitorPlay,
  Search,
  Square,
  PanelLeft,
  RotateCcw,
  Volume2,
  VolumeX,
} from "lucide-react";
import type { Channel } from "./catalog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import "./live.css";

type Device = { id: string; name: string; status: string };
type StreamProfile = "main" | "sub";
type ProfilePolicy = "auto" | StreamProfile;
type PlayProtocol = "rtc" | "flv" | "hls";
type View = { channel: Channel; key: number };
type Session = { lease: string };
type Stream = {
  state: string;
  profile?: StreamProfile;
  url: string | null;
  hls_url?: string | null;
};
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
  profile,
  muted,
  retry,
  proto,
  onSwitchFlv,
  report,
}: {
  channel: Channel;
  profile: StreamProfile;
  muted: boolean;
  retry: () => void;
  proto: PlayProtocol;
  onSwitchFlv: () => void;
  report: (lease: string) => void;
}) {
  const [protocol, label] = useState("");
  const [hlsFallbackNotice, setHlsFallbackNotice] = useState(false);
  const video = useRef<HTMLVideoElement>(null);
  const [hint, set] = useState("正在申请视频流…"),
    [error, warn] = useState("");
  useEffect(() => {
    if (video.current) video.current.muted = muted;
  }, [muted]);
  useEffect(() => {
    const el = video.current!;
    let active = true,
      lease = "",
      timer = 0,
      firstFrame = 0;
    let hlsAttached = false;
    let player:
      ReturnType<typeof import("mpegts.js").default.createPlayer> | undefined;
    let peer: RTCPeerConnection | undefined;
    let attempt: AbortController | undefined;
    setHlsFallbackNotice(false);
    function closeRtc() {
      attempt?.abort();
      attempt = undefined;
      peer?.close();
      peer = undefined;
      el.srcObject = null;
    }
    function closeHls() {
      if (!hlsAttached) return;
      hlsAttached = false;
      el.removeAttribute("src");
      el.load();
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
      closeHls();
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
    const mediaError = () => {
      if (active && hlsAttached) {
        fail("HLS 播放失败或租约已失效，请重试");
      }
    };
    el.addEventListener("playing", playing);
    el.addEventListener("error", mediaError);
    function attachNativeHls(hlsUrl: string): boolean {
      const canNative = Boolean(
        el.canPlayType("application/vnd.apple.mpegurl") ||
          el.canPlayType("application/x-mpegURL"),
      );
      if (!canNative) return false;
      label("HLS");
      set("正在缓冲 HLS 分片…");
      hlsAttached = true;
      el.src = hlsUrl;
      firstFrame = window.setTimeout(
        () => fail("HLS 首帧超时，请检查 ZLM HLS 生成"),
        20000,
      );
      void el.play().catch(() => {
        el.muted = true;
        return el.play().catch(() => {});
      });
      return true;
    }
    async function poll() {
      try {
        const result = await post<Stream>("/" + channel.id + "/renew", {
          lease,
        });
        if (!active) return;
        if (result.state === "ready" && (result.url || result.hls_url)) {
          if (!player && !peer && !hlsAttached) {
            if (proto === "hls") {
              if (!result.hls_url) {
                return fail("服务端未返回 HLS 地址");
              }
              if (!attachNativeHls(result.hls_url)) {
                setHlsFallbackNotice(true);
                return fail(
                  "当前浏览器不支持原生 HLS 播放，可一键切回 WS-FLV",
                );
              }
            }
          }
          if (!player && !peer && !hlsAttached) {
            if (proto === "rtc" && typeof RTCPeerConnection !== "undefined") {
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
          if (!player && !peer && !hlsAttached && result.url) {
            label("WS-FLV");
            if (proto === "flv") set("正在解码…");
            const { default: mpeg } = await import("mpegts.js");
            if (!active) return;
            if (!mpeg.isSupported()) {
              if (result.hls_url && attachNativeHls(result.hls_url)) {
                /* fell back to native HLS */
              } else {
                return fail("浏览器不支持 MSE 播放");
              }
            } else {
              player = mpeg.createPlayer(
                { type: "flv", isLive: true, url: result.url },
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
              await el.play().catch(() => {
                el.muted = true;
                return el.play();
              });
            }
          }
        } else if (result.state !== "starting")
          return fail(errors[result.state] ?? "点播失败");
        if (active)
          timer = window.setTimeout(
            poll,
            player || peer || hlsAttached ? 8000 : 800,
          );
      } catch (e) {
        fail((e as Error).message);
      }
    }
    void post<Session>("", { channel_id: channel.id, profile })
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
      el.removeEventListener("error", mediaError);
      stop();
    };
  }, [channel.id, profile, proto]);
  return (
    <>
      <video muted={muted} playsInline ref={video} />
      {!error && !hint && (
        <span className="protocol">
          {protocol} · {profile === "sub" ? "子流" : "主流"}
        </span>
      )}
      {(error || hint) && (
        <div className="live-hint" role="status">
          {error || hint}
          {error && (
            <div className="ov-row-actions">
              <button onClick={retry}>
                <RotateCcw size={14} />
                重试
              </button>
              {hlsFallbackNotice && (
                <button onClick={onSwitchFlv}>切换 WS-FLV</button>
              )}
            </div>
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
  canPtz = true,
}: {
  devices: Device[];
  channels: Channel[];
  initial: Channel | null;
  canPtz?: boolean;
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
  const [talkOpen, setTalkOpen] = useState(false);
  const [proto, setProto] = useState<PlayProtocol>(size === 1 ? "rtc" : "flv");
  const [profilePolicy, setProfilePolicy] = useState<ProfilePolicy>("auto");
  const [soundTile, setSoundTile] = useState<number | null>(null);
  const activeProfile: StreamProfile =
    profilePolicy === "auto" ? (size === 1 ? "main" : "sub") : profilePolicy;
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
    setSoundTile((cur) => (cur === i ? null : cur));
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
        {canPtz && (
          <button
            className="ptz-toggle"
            aria-pressed={ptz}
            title="云台控制"
            onClick={() => toggle(!ptz)}
          >
            <Crosshair size={16} />
            云台
          </button>
        )}
        {canPtz && (
          <button
            className="ptz-toggle"
            aria-pressed={talkOpen}
            title="语音对讲"
            onClick={() => setTalkOpen((v) => !v)}
          >
            <Mic size={16} />
            对讲
          </button>
        )}
        <select
          className="policy"
          aria-label="播放协议"
          value={proto}
          onChange={(e) => setProto(e.target.value as PlayProtocol)}
        >
          <option value="rtc">WebRTC 优先</option>
          <option value="flv">WS-FLV</option>
          <option value="hls">HLS 回退</option>
        </select>
        <select
          className="policy"
          aria-label="码流档位"
          value={profilePolicy}
          onChange={(e) => setProfilePolicy(e.target.value as ProfilePolicy)}
        >
          <option value="auto">自动码流（单屏主/多屏子）</option>
          <option value="main">主码流</option>
          <option value="sub">子码流</option>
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
                setSoundTile((cur) => {
                  if (cur === null) return null;
                  if (n === 1) return cur === focus && views[focus] ? 0 : null;
                  return cur < n && retained[cur] ? cur : null;
                });
                update(retained);
                select(0);
                layout(n);
                setProto((cur) => (n === 1 ? (cur === "hls" ? "hls" : "rtc") : "flv"));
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
            setSoundTile(null);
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
                    key={v.key + "-" + proto + "-" + activeProfile}
                    profile={activeProfile}
                    muted={soundTile !== i}
                    proto={proto}
                    onSwitchFlv={() => setProto("flv")}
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
                        title={
                          soundTile === i
                            ? "静音此画面"
                            : "开启声音（自动静音其他画面）"
                        }
                        aria-label={soundTile === i ? "静音" : "开启声音"}
                        aria-pressed={soundTile === i}
                        onClick={(e) => {
                          e.stopPropagation();
                          setSoundTile((cur) => (cur === i ? null : i));
                        }}
                      >
                        {soundTile === i ? (
                          <Volume2 size={15} />
                        ) : (
                          <VolumeX size={15} />
                        )}
                      </button>
                      <button
                        title="全屏"
                        aria-label="全屏"
                        onClick={(e) => {
                          e.stopPropagation();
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
                        onClick={(e) => {
                          e.stopPropagation();
                          remove(i);
                        }}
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
        {canPtz && (ptz || talkOpen) && (
          <div className="live-right-pane">
            {talkOpen && (
              <Talk
                key={`talk-${current?.key ?? -1}`}
                name={current?.channel.name ?? "未选择通道"}
                channel={current?.channel.id ?? ""}
              />
            )}
            {ptz && (
              <Ptz
                key={current?.key ?? -1}
                name={current?.channel.name ?? "未选择通道"}
                channel={current?.channel.id ?? ""}
                lease={current ? (leases[current.key] ?? "") : ""}
              />
            )}
          </div>
        )}
      </div>
    </div>
  );
}
