import { useFirstFrame } from "./lib/first-frame";
import { Ptz } from "./ptz";
import { Talk } from "./talk";
import { connectRtc } from "./rtc";
import {
  detectBrowserCodecs,
  normalizeCodec,
  type VideoCodec,
} from "./codec";
import { Bookmark, Camera, Crosshair, Mic, Trash2, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useState, useRef } from "react";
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
import { Select } from "@/components/ui/select";
import { confirmAction } from "@/components/ui/confirm-dialog";
import "./live.css";

type WallPresetRow = {
  id: string;
  name: string;
  layout: number;
  profile_policy: ProfilePolicy;
  proto: PlayProtocol;
  slot_count: number;
  slots: Record<string, string>;
};

type Device = { id: string; name: string; status: string };
type StreamProfile = "main" | "sub";
type ProfilePolicy = "auto" | StreamProfile;
type PlayProtocol = "rtc" | "flv" | "ts" | "hls";
type View = { channel: Channel; key: number };
type Session = { lease: string };
type Stream = {
  state: string;
  progress?: string;
  profile?: StreamProfile;
  url: string | null;
  ts_url?: string | null;
  hls_url?: string | null;
  fmp4_hls_url?: string | null;
  video_codec?: string;
  audio_codec?: string;
  width?: number;
  height?: number;
  fps?: number;
  transcode_available?: boolean;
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
  if (!res.ok) {
    const error = Error(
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
    error.name = "HTTP" + res.status;
    throw error;
  }
  return res.status === 204 ? (undefined as T) : await res.json();
}

export function Player({
  channel,
  profile,
  muted,
  retry,
  proto,
  onSwitchProto,
  onSwitchSub,
  report,
  diagnose,
}: {
  channel: Channel;
  profile: StreamProfile;
  muted: boolean;
  retry: () => void;
  proto: PlayProtocol;
  onSwitchProto: (p: PlayProtocol) => void;
  onSwitchSub: () => void;
  report: (lease: string) => void;
  diagnose?: (stage: string, failure?: string) => void;
}) {
  const { mark: markFirstFrame } = useFirstFrame();
  const caps = useMemo(() => detectBrowserCodecs(), []);
  const [protocol, label] = useState("");
  const [codec, setCodec] = useState<VideoCodec>("");
  const [resLabel, setResLabel] = useState("");
  const [bitrateLabel, setBitrateLabel] = useState("");
  const [canTranscode, setCanTranscode] = useState(false);
  const [hlsFallbackNotice, setHlsFallbackNotice] = useState(false);
  const [hevcFallbackNotice, setHevcFallbackNotice] = useState(false);
  const [transcodeReq, setTranscodeReq] = useState(0);
  const [reconnectAttempt, setReconnectAttempt] = useState(0);
  const video = useRef<HTMLVideoElement>(null);
  const leaseRef = useRef("");
  const hadPlayingRef = useRef(false);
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
      firstFrame = 0,
      reconnectTimer = 0,
      statsTimer = 0;
    let lastRtcBytes = 0;
    let lastRtcTs = 0;
    let hlsAttached = false;
    let stage = "request";
    let frame: number | undefined;
    let tsRetried = false;
    let player:
      | ReturnType<typeof import("mpegts.js").default.createPlayer>
      | undefined;
    let peer: RTCPeerConnection | undefined;
    let attempt: AbortController | undefined;

    setHlsFallbackNotice(false);
    setHevcFallbackNotice(false);
    setCodec("");
    setResLabel("");
    setBitrateLabel("");
    setCanTranscode(false);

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
    function closeMpeg() {
      const old = player;
      player = undefined;
      old?.destroy();
    }
    function release() {
      if (!lease) return;
      void post("/" + channel.id + "/stop", { lease }).catch(() => {});
      lease = "";
      leaseRef.current = "";
    }
    function stop() {
      active = false;
      if (frame !== undefined && typeof el.cancelVideoFrameCallback === "function") {
        el.cancelVideoFrameCallback(frame);
      }
      window.clearTimeout(timer);
      window.clearTimeout(firstFrame);
      window.clearTimeout(reconnectTimer);
      window.clearInterval(statsTimer);
      report("");
      release();
      closeRtc();
      closeHls();
      closeMpeg();
    }
    function fail(message: string, code = "browser") {
      if (active) {
        if (diagnose) {
          diagnose(stage, code);
          stop();
          return;
        }
        if (hadPlayingRef.current && reconnectAttempt < 3) {
          const nextTry = reconnectAttempt + 1;
          const waitSec = 2 ** reconnectAttempt * 2;
          set(`${message}，${waitSec} 秒后自动重连（${nextTry}/3）…`);
          active = false;
          window.clearTimeout(timer);
          window.clearTimeout(firstFrame);
          report("");
          release();
          closeRtc();
          closeHls();
          closeMpeg();
          reconnectTimer = window.setTimeout(
            () => setReconnectAttempt(nextTry),
            waitSec * 1000,
          );
          return;
        }
        warn(message);
        stop();
      }
    }
    const playing = () => {
      if (active) {
        if (frame === undefined) {
          if (typeof el.requestVideoFrameCallback === "function") {
            frame = el.requestVideoFrameCallback(() => {
              if (active) {
                markFirstFrame();
                diagnose?.("frame");
              }
            });
          } else if (el.videoWidth > 0 && el.readyState >= 2) {
            markFirstFrame();
            diagnose?.("frame");
          }
        }
        hadPlayingRef.current = true;
        window.clearTimeout(firstFrame);
        report(lease);
        set("");
        if (peer && !statsTimer) {
          statsTimer = window.setInterval(async () => {
            if (!active || !peer) return;
            try {
              const rep = await peer.getStats();
              rep.forEach((s) => {
                if (
                  s.type === "inbound-rtp" &&
                  (s as { kind?: string }).kind === "video"
                ) {
                  const bytes = (s as { bytesReceived?: number }).bytesReceived ?? 0;
                  const ts = s.timestamp || performance.now();
                  if (lastRtcTs > 0 && ts > lastRtcTs && bytes >= lastRtcBytes) {
                    const kbps = Math.round(
                      ((bytes - lastRtcBytes) * 8) / (ts - lastRtcTs),
                    );
                    if (kbps > 0) {
                      setBitrateLabel(
                        kbps >= 1000
                          ? `${(kbps / 1000).toFixed(1)} Mbps`
                          : `${kbps} kbps`,
                      );
                    }
                  }
                  lastRtcBytes = bytes;
                  lastRtcTs = ts;
                }
              });
            } catch {
              // ignore stats errors on teardown
            }
          }, 2000);
        }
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
      if (!caps.nativeHls) return false;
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

    async function attachMpegts(
      kind: "flv" | "mpegts",
      playUrl: string,
      fallbackTsUrl?: string | null,
      detectedCodec?: VideoCodec,
    ) {
      label(kind === "mpegts" ? "WS-TS" : "WS-FLV");
      set(
        detectedCodec === "H265"
          ? "正在硬解 H.265 视频流…"
          : "正在解码视频流…",
      );
      const { default: mpeg } = await import("mpegts.js");
      if (!active) return;
      if (!mpeg.isSupported()) {
        return fail("当前浏览器不支持 MSE 播放");
      }
      closeMpeg();
      player = mpeg.createPlayer(
        { type: kind, isLive: true, url: playUrl },
        {
          enableWorker: false,
          enableStashBuffer: false,
          liveBufferLatencyChasing: true,
          autoCleanupSourceBuffer: true,
        },
      );
      player.on(
        mpeg.Events.MEDIA_INFO,
        (info: { videoCodec?: string; width?: number; height?: number }) => {
          if (!active) return;
          const nc = normalizeCodec(info?.videoCodec);
          if (nc) setCodec(nc);
          if (info?.width && info?.height) {
            setResLabel(`${info.width}×${info.height}`);
          }
        },
      );
      player.on(
        mpeg.Events.STATISTICS_INFO,
        (info: { speed?: number }) => {
          if (!active || typeof info?.speed !== "number" || info.speed <= 0) return;
          const kbps = Math.round(info.speed * 8);
          setBitrateLabel(
            kbps >= 1000 ? `${(kbps / 1000).toFixed(1)} Mbps` : `${kbps} kbps`,
          );
        },
      );
      player.on(mpeg.Events.ERROR, () => {
        if (!active) return;
        // Enhanced FLV H.265 failed -> automatically retry once via WS-TS
        if (kind === "flv" && !tsRetried && fallbackTsUrl) {
          tsRetried = true;
          closeMpeg();
          window.clearTimeout(firstFrame);
          void attachMpegts("mpegts", fallbackTsUrl, null, detectedCodec);
          return;
        }
        if (detectedCodec === "H265" && !caps.mseH265) {
          setHevcFallbackNotice(true);
          return fail("当前浏览器不支持 H.265 硬件解码，可切换 H.264 子流或启用服务端转码");
        }
        fail("播放失败，请检查流编码（H.264/H.265）、播放鉴权或媒体节点");
      });
      player.attachMediaElement(el);
      firstFrame = window.setTimeout(
        () => fail("首帧超时，请检查设备编码（H.264/H.265）与关键帧间隔"),
        15000,
      );
      player.load();
      await el.play().catch(() => {
        el.muted = true;
        return el.play();
      });
    }

    async function poll() {
      try {
        const result = await post<Stream>("/" + channel.id + "/renew", {
          lease,
        });
        if (!active) return;
        stage = result.state === "ready" ? "decode" : result.progress || "allocate";
        diagnose?.(stage);
        const streamCodec = normalizeCodec(result.video_codec);
        if (streamCodec) setCodec(streamCodec);
        if (result.width && result.height) {
          setResLabel(`${result.width}×${result.height}`);
        }
        if (typeof result.transcode_available === "boolean") {
          setCanTranscode(result.transcode_available);
        }

        if (
          result.state === "ready" &&
          (result.url || result.ts_url || result.hls_url)
        ) {
          if (!player && !peer && !hlsAttached) {
            // Optional server-side H.265 -> H.264 FFmpeg transcode path
            if (transcodeReq > 0) {
              set("正在启动服务端 H.265 → H.264 转码…");
              try {
                const tr = await post<{ url: string; ts_url?: string }>(
                  "/" + channel.id + "/transcode",
                  { lease },
                );
                if (!active) return;
                setCodec("H264");
                await attachMpegts("flv", tr.url, tr.ts_url, "H264");
              } catch {
                return fail("服务端转码不可用，请确认已安装 FFmpeg 或改用 H.264 子流");
              }
            } else if (proto === "hls") {
              const targetHls =
                streamCodec === "H265" && result.fmp4_hls_url
                  ? result.fmp4_hls_url
                  : result.hls_url;
              if (!targetHls) {
                return fail("服务端未返回 HLS 地址");
              }
              if (!attachNativeHls(targetHls)) {
                setHlsFallbackNotice(true);
                return fail(
                  "当前浏览器不支持原生 HLS 播放，可一键切回 WS-FLV / WS-TS",
                );
              }
            } else if (proto === "ts" && result.ts_url) {
              if (streamCodec === "H265" && !caps.mseH265) {
                setHevcFallbackNotice(true);
                return fail(
                  "当前浏览器不支持 H.265 硬解，建议切 H.264 子流或使用服务端转码",
                );
              }
              await attachMpegts("mpegts", result.ts_url, null, streamCodec);
            }
          }

          // Smart WebRTC: for H.265 streams only attempt WebRTC if browser supports WebRTC H.265
          if (!player && !peer && !hlsAttached) {
            const allowRtc =
              proto === "rtc" &&
              typeof RTCPeerConnection !== "undefined" &&
              (streamCodec !== "H265" || caps.rtcH265);
            if (allowRtc) {
              set(
                streamCodec === "H265"
                  ? "正在连接 WebRTC (H.265)…"
                  : "正在连接 WebRTC…",
              );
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
                  streamCodec || "H264",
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
                set("WebRTC 不可用，正在切换低延迟 MSE 播放…");
              } finally {
                window.clearTimeout(timeout);
              }
            }
          }

          // MSE playback: prefer WS-TS for H.265 (broadest HEVC MSE support), WS-FLV for H.264
          if (!player && !peer && !hlsAttached) {
            if (streamCodec === "H265" && !caps.mseH265) {
              if (caps.nativeHlsH265 && result.fmp4_hls_url) {
                attachNativeHls(result.fmp4_hls_url);
              } else {
                setHevcFallbackNotice(true);
                return fail(
                  "检测到 H.265 视频流，当前浏览器缺少 HEVC 硬件解码支持",
                );
              }
            } else if (streamCodec === "H265" && result.ts_url && proto !== "flv") {
              await attachMpegts("mpegts", result.ts_url, null, "H265");
            } else if (result.url) {
              await attachMpegts("flv", result.url, result.ts_url, streamCodec);
            } else if (result.ts_url) {
              await attachMpegts("mpegts", result.ts_url, null, streamCodec);
            }
          }
        } else if (result.state !== "starting")
          return fail(errors[result.state] ?? "点播失败", result.state);

        if (active)
          timer = window.setTimeout(
            poll,
            player || peer || hlsAttached ? 8000 : 800,
          );
      } catch (e) {
        fail((e as Error).message, (e as Error).name);
      }
    }

    void post<Session>("", { channel_id: channel.id, profile })
      .then((s) => {
        lease = s.lease;
        leaseRef.current = s.lease;
        if (!active) {
          release();
          return;
        }
        set("等待设备发送视频…");
        void poll();
      })
      .catch((e) => fail(e.message, e.name));

    window.addEventListener("pagehide", stop);
    return () => {
      window.removeEventListener("pagehide", stop);
      el.removeEventListener("playing", playing);
      el.removeEventListener("error", mediaError);
      stop();
    };
  }, [channel.id, profile, proto, transcodeReq, reconnectAttempt, caps, markFirstFrame]);

  const badgeParts = [
    protocol,
    codec === "H265" ? "H.265" : codec === "H264" ? "H.264" : "",
    resLabel,
    bitrateLabel,
    profile === "sub" ? "子流" : "主流",
  ].filter(Boolean);

  return (
    <>
      <video muted={muted} playsInline ref={video} />
      {!error && !hint && (
        <span className="protocol">{badgeParts.join(" · ")}</span>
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
                <button onClick={() => onSwitchProto("flv")}>切换 WS-FLV</button>
              )}
              {hevcFallbackNotice && profile !== "sub" && (
                <button onClick={onSwitchSub}>切 H.264 子流</button>
              )}
              {hevcFallbackNotice && canTranscode && (
                <button
                  onClick={() => {
                    warn("");
                    setTranscodeReq((n) => n + 1);
                  }}
                >
                  服务端转码 H.264
                </button>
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
  const caps = useMemo(() => detectBrowserCodecs(), []);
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
  const [patrolSec, setPatrolSec] = useState(0);
  const [presetMsg, setPresetMsg] = useState("");
  const [presets, setPresets] = useState<WallPresetRow[]>([]);
  const [selectedPresetId, setSelectedPresetId] = useState("");
  const [presetNameInput, setPresetNameInput] = useState("");
  const [presetBusy, setPresetBusy] = useState(false);
  const savePresetModalRef = useRef<HTMLDialogElement>(null);
  const activeProfile: StreamProfile =
    profilePolicy === "auto" ? (size === 1 ? "main" : "sub") : profilePolicy;
  const [leases, bind] = useState<Record<number, string>>({});
  const current = views[focus];
  const serial = useRef(0);
  const patrolOffset = useRef(0);
  const wallRef = useRef<HTMLDivElement>(null);
  const dragFromRef = useRef<number | null>(null);
  const [dragOverTile, setDragOverTile] = useState<number | null>(null);

  function swapTiles(from: number, to: number) {
    if (from === to || from < 0 || to < 0 || from >= size || to >= size) return;
    update((old) => {
      const next = { ...old };
      const a = old[from];
      const b = old[to];
      if (a) next[to] = a;
      else delete next[to];
      if (b) next[from] = b;
      else delete next[from];
      return next;
    });
    setSoundTile((cur) => (cur === from ? to : cur === to ? from : cur));
    select(to);
  }
  const zoomedFromRef = useRef<{
    size: number;
    views: Record<number, View>;
    focus: number;
    proto: PlayProtocol;
  } | null>(null);

  const loadPresets = useCallback(async () => {
    try {
      const res = await fetch("/api/v1/wall-presets");
      if (!res.ok) return;
      const list = (await res.json()) as WallPresetRow[];
      setPresets(list);
      setSelectedPresetId((cur) =>
        cur && list.some((p) => p.id === cur) ? cur : (list[0]?.id ?? ""),
      );
    } catch {
      /* ignore */
    }
  }, []);

  useEffect(() => {
    void loadPresets();
  }, [loadPresets]);

  function toggleTileZoom(tileIdx: number) {
    if (zoomedFromRef.current) {
      const prev = zoomedFromRef.current;
      zoomedFromRef.current = null;
      layout(prev.size);
      update(prev.views);
      select(prev.focus);
      setProto(prev.proto);
      return;
    }
    if (size > 1 && views[tileIdx]) {
      zoomedFromRef.current = { size, views, focus: tileIdx, proto };
      layout(1);
      update({ 0: views[tileIdx] });
      select(0);
      setProto((cur) => (cur === "hls" || cur === "ts" ? cur : "rtc"));
    }
  }
  const sources = new Map(devices.map((d) => [d.id, d]));
  const filtered = channels.filter((c) =>
    (c.name + c.code + (sources.get(c.device)?.name ?? ""))
      .toLowerCase()
      .includes(q.trim().toLowerCase()),
  );

  useEffect(() => {
    if (patrolSec <= 0) return;
    const onlineList = channels.filter((c) => {
      const d = sources.get(c.device);
      const ext = ["proxy", "push", "jt808", "onvif", "vendor"].includes(
        c.source_type ?? "",
      );
      return (ext || d?.status === "online") && c.status !== "OFF";
    });
    if (!onlineList.length) return;
    const advance = () => {
      const next: Record<number, View> = {};
      const count = Math.min(size, onlineList.length);
      for (let i = 0; i < count; i++) {
        const ch = onlineList[(patrolOffset.current + i) % onlineList.length];
        next[i] = { channel: ch, key: ++serial.current };
      }
      patrolOffset.current = (patrolOffset.current + count) % onlineList.length;
      update(next);
    };
    advance();
    const t = window.setInterval(advance, patrolSec * 1000);
    return () => window.clearInterval(t);
  }, [patrolSec, size, channels.length]);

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

  async function submitSavePreset(e: React.FormEvent) {
    e.preventDefault();
    const name = presetNameInput.trim();
    if (!name) return;
    const slots: Record<string, string> = {};
    for (const [k, v] of Object.entries(views)) {
      slots[String(k)] = v.channel.id;
    }
    setPresetBusy(true);
    try {
      const res = await fetch("/api/v1/wall-presets", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          name,
          layout: size,
          profile_policy: profilePolicy,
          proto,
          slots,
        }),
      });
      if (!res.ok) {
        throw Error(res.status === 403 ? "包含无播放权限的通道，无法保存" : "保存预案失败");
      }
      const created = (await res.json()) as WallPresetRow;
      savePresetModalRef.current?.close();
      setPresetNameInput("");
      await loadPresets();
      setSelectedPresetId(created.id);
      setPresetMsg(`已保存账户预案「${created.name}」（${created.slot_count} 路）`);
      window.setTimeout(() => setPresetMsg(""), 3500);
    } catch (err) {
      setPresetMsg((err as Error).message);
    } finally {
      setPresetBusy(false);
    }
  }

  async function restoreSelectedPreset() {
    if (!selectedPresetId) {
      setPresetMsg("请先选择或保存值守预案");
      window.setTimeout(() => setPresetMsg(""), 2500);
      return;
    }
    setPresetBusy(true);
    try {
      const res = await fetch(
        `/api/v1/wall-presets/${encodeURIComponent(selectedPresetId)}/restore`,
        {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: "{}",
        },
      );
      if (!res.ok) throw Error("恢复预案失败或预案不存在");
      const data = (await res.json()) as {
        name: string;
        layout: number;
        profile_policy: ProfilePolicy;
        proto: PlayProtocol;
        restored: Record<string, string>;
        denied: { slot: number; channel_id: string; reason: string }[];
        missing: { slot: number; channel_id: string }[];
      };
      const chMap = new Map(channels.map((c) => [c.id, c]));
      const next: Record<number, View> = {};
      for (const [idx, cid] of Object.entries(data.restored || {})) {
        const ch = chMap.get(cid);
        if (ch) next[Number(idx)] = { channel: ch, key: ++serial.current };
      }
      zoomedFromRef.current = null;
      layout(data.layout || 4);
      setProfilePolicy(data.profile_policy || "auto");
      setProto(
        data.proto || ((data.layout || 4) === 1 ? "rtc" : "flv"),
      );
      update(next);
      select(0);
      const skipped = (data.denied?.length ?? 0) + (data.missing?.length ?? 0);
      setPresetMsg(
        skipped > 0
          ? `已恢复「${data.name}」${Object.keys(next).length} 路（已拦截 ${data.denied.length} 路撤权通道、跳过 ${data.missing.length} 路失效通道）`
          : `已恢复账户预案「${data.name}」（${Object.keys(next).length} 路）`,
      );
      window.setTimeout(() => setPresetMsg(""), 5000);
    } catch (err) {
      setPresetMsg((err as Error).message);
    } finally {
      setPresetBusy(false);
    }
  }

  async function deleteSelectedPreset() {
    const target = presets.find((p) => p.id === selectedPresetId);
    if (!target) return;
    if (
      !(await confirmAction({
        title: `删除监控墙预案「${target.name}」`,
        description: "仅删除当前账户保存的该条预案，不影响正在播放的画面。",
        confirmText: "确认删除",
        destructive: true,
      }))
    )
      return;
    setPresetBusy(true);
    try {
      const res = await fetch(
        `/api/v1/wall-presets/${encodeURIComponent(target.id)}/delete`,
        {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: "{}",
        },
      );
      if (!res.ok) throw Error("删除预案失败");
      await loadPresets();
      setPresetMsg(`已删除预案「${target.name}」`);
      window.setTimeout(() => setPresetMsg(""), 2500);
    } catch (err) {
      setPresetMsg((err as Error).message);
    } finally {
      setPresetBusy(false);
    }
  }

  function captureSnapshot(tileIndex: number) {
    const tile = wallRef.current?.children[tileIndex];
    const vid = tile?.querySelector("video");
    if (!vid || vid.videoWidth === 0 || vid.videoHeight === 0) return;
    const canvas = document.createElement("canvas");
    canvas.width = vid.videoWidth;
    canvas.height = vid.videoHeight;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.drawImage(vid, 0, 0, canvas.width, canvas.height);
    const a = document.createElement("a");
    a.href = canvas.toDataURL("image/png");
    const name = views[tileIndex]?.channel.name || `tile-${tileIndex + 1}`;
    a.download = `${name}-${Date.now()}.png`;
    a.click();
  }

  const hevcOk = caps.mseH265 || caps.rtcH265 || caps.nativeHlsH265;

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
        <span
          className="session-tag mono"
          title="浏览器原生视频解码能力检测（H.264 / H.265）"
        >
          H.264 {caps.mseH264 || caps.rtcH264 ? "✓" : "—"} · H.265{" "}
          {hevcOk ? "✓" : "子流/转码"}
        </span>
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
        <Select
          className="policy"
          aria-label="播放协议"
          value={proto}
          onChange={(e) => setProto(e.target.value as PlayProtocol)}
        >
          <option value="rtc">WebRTC 优先（自动适配 H.264/H.265）</option>
          <option value="flv">WS-FLV（H.264 / Enhanced H.265）</option>
          <option value="ts">WS-TS（H.264 / H.265 兼容模式）</option>
          <option value="hls">HLS 回退（含 fMP4 H.265）</option>
        </Select>
        <Select
          className="policy"
          aria-label="码流档位"
          value={profilePolicy}
          onChange={(e) => setProfilePolicy(e.target.value as ProfilePolicy)}
        >
          <option value="auto">
            智能分屏（当前：{activeProfile === "main" ? "主码流" : "子码流"}）
          </option>
          <option value="main">强制主码流</option>
          <option value="sub">强制子码流</option>
        </Select>
        <div className="layouts">
          {[1, 4, 9, 16].map((n) => (
            <button
              key={n}
              aria-pressed={size === n}
              title={n + " 分屏"}
              onClick={() => {
                zoomedFromRef.current = null;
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
                setProto((cur) =>
                  n === 1 ? (cur === "hls" || cur === "ts" ? cur : "rtc") : "flv",
                );
              }}
            >
              {n}
            </button>
          ))}
        </div>
        <Select
          className="policy"
          aria-label="自动轮巡周期"
          value={patrolSec}
          onChange={(e) => {
            zoomedFromRef.current = null;
            setPatrolSec(Number(e.target.value));
          }}
        >
          <option value={0}>轮巡：关闭</option>
          <option value={15}>轮巡：15 秒</option>
          <option value={30}>轮巡：30 秒</option>
          <option value={60}>轮巡：60 秒</option>
        </Select>
        <Select
          className="policy"
          aria-label="选择账户预案"
          value={selectedPresetId}
          onChange={(e) => setSelectedPresetId(e.target.value)}
        >
          {presets.length === 0 ? (
            <option value="">账户预案：暂无</option>
          ) : (
            presets.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}（{p.layout}分屏·{p.slot_count}路）
              </option>
            ))
          )}
        </Select>
        <Button
          variant="outline"
          size="sm"
          disabled={presetBusy || !selectedPresetId}
          title="恢复预案并重新复核每路通道权限"
          onClick={() => void restoreSelectedPreset()}
        >
          恢复预案
        </Button>
        <Button
          variant="outline"
          size="sm"
          disabled={presetBusy}
          title="将当前分屏与码流策略按当前账户持久化保存"
          onClick={() => {
            setPresetNameInput(
              presets.find((p) => p.id === selectedPresetId)?.name ||
                `${size}分屏预案`,
            );
            savePresetModalRef.current?.showModal();
          }}
        >
          <Bookmark size={14} />
          存预案
        </Button>
        {selectedPresetId && (
          <Button
            variant="ghost"
            size="sm"
            disabled={presetBusy}
            aria-label="删除当前选中预案"
            title="删除当前选中预案"
            onClick={() => void deleteSelectedPreset()}
          >
            <Trash2 size={13} />
          </Button>
        )}
        {presetMsg && (
          <small className="text-muted-foreground" role="status">
            {presetMsg}
          </small>
        )}
        <Button
          variant="outline"
          size="sm"
          disabled={!Object.keys(views).length}
          onClick={() => {
            zoomedFromRef.current = null;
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
              <Search size={15} />
              <Input
                placeholder="搜索设备或通道"
                value={q}
                onChange={(e) => search(e.target.value)}
                aria-label="搜索视频通道"
              />
            </label>
            <div className="side-list-meta">
              <span>
                在线{" "}
                {
                  channels.filter((c) => {
                    const isExt = [
                      "proxy",
                      "push",
                      "jt808",
                      "onvif",
                      "vendor",
                    ].includes(c.source_type ?? "");
                    const d = sources.get(c.device);
                    return (
                      c.status === "ON" && (isExt || d?.status === "online")
                    );
                  }).length
                }{" "}
                / {channels.length}
              </span>
              {q.trim() && <span>匹配 {filtered.length} 路</span>}
            </div>
            {!filtered.length && (
              <p>
                {q
                  ? "没有匹配的通道"
                  : "设备注册并同步目录后，通道将显示在这里。"}
              </p>
            )}
            {filtered.map((c) => {
              const d = sources.get(c.device);
              const isExternal = [
                "proxy",
                "push",
                "jt808",
                "onvif",
                "vendor",
              ].includes(c.source_type ?? "");
              const offline =
                (!isExternal && d?.status !== "online") || c.status === "OFF";
              const devLabel =
                c.device_name || d?.name || c.source_type || c.device;
              return (
                <button
                  key={c.id}
                  type="button"
                  title={`${c.name} · ${c.code}`}
                  aria-pressed={current?.channel.id === c.id}
                  disabled={offline}
                  onClick={() => play(focus, c)}
                >
                  <Cctv size={16} />
                  <span>
                    {c.name}
                    <small>
                      {devLabel} ·{" "}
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
          ref={wallRef}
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
                draggable={size > 1 && Boolean(v)}
                style={
                  dragOverTile === i
                    ? { outline: "2px dashed var(--primary)", outlineOffset: -2 }
                    : undefined
                }
                onDragStart={(e) => {
                  if (size <= 1 || !v) return;
                  dragFromRef.current = i;
                  e.dataTransfer.effectAllowed = "move";
                  e.dataTransfer.setData("text/plain", String(i));
                }}
                onDragOver={(e) => {
                  if (dragFromRef.current === null || dragFromRef.current === i) return;
                  e.preventDefault();
                  e.dataTransfer.dropEffect = "move";
                  if (dragOverTile !== i) setDragOverTile(i);
                }}
                onDragLeave={() => {
                  if (dragOverTile === i) setDragOverTile(null);
                }}
                onDrop={(e) => {
                  e.preventDefault();
                  const from = dragFromRef.current;
                  dragFromRef.current = null;
                  setDragOverTile(null);
                  if (from !== null) swapTiles(from, i);
                }}
                onDragEnd={() => {
                  dragFromRef.current = null;
                  setDragOverTile(null);
                }}
                onClick={() => select(i)}
                onDoubleClick={() => toggleTileZoom(i)}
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
                    onSwitchProto={(p) => setProto(p)}
                    onSwitchSub={() => setProfilePolicy("sub")}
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
                        title="本地抓图 PNG"
                        aria-label="抓图"
                        onClick={(e) => {
                          e.stopPropagation();
                          captureSnapshot(i);
                        }}
                      >
                        <Camera size={14} />
                      </button>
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

      <dialog ref={savePresetModalRef} aria-labelledby="wall-preset-title">
        <form onSubmit={(e) => void submitSavePreset(e)}>
          <div className="row">
            <h1 id="wall-preset-title">保存监控墙预案</h1>
            <button
              type="button"
              className="icon-btn"
              aria-label="关闭"
              onClick={() => savePresetModalRef.current?.close()}
            >
              <X size={16} />
            </button>
          </div>
          <p>
            预案按当前登录账户持久化至服务端（当前 {size} 分屏 ·{" "}
            {Object.keys(views).length} 路画面），恢复时将实时复核每路通道权限。
          </p>
          <label>
            预案名称（同名将覆盖更新）
            <Input
              required
              maxLength={48}
              value={presetNameInput}
              onChange={(e) => setPresetNameInput(e.target.value)}
              placeholder="例如：夜班重点出入口"
            />
          </label>
          <div className="flex justify-end gap-2 mt-5">
            <Button
              type="button"
              variant="ghost"
              onClick={() => savePresetModalRef.current?.close()}
            >
              取消
            </Button>
            <Button type="submit" disabled={presetBusy}>
              {presetBusy ? "保存中…" : "保存预案"}
            </Button>
          </div>
        </form>
      </dialog>
    </div>
  );
}
