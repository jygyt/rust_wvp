import { useEffect, useRef, useState } from "react";
import {
  Maximize,
  RotateCcw,
  Scan,
  Video,
  Volume2,
  VolumeX,
} from "lucide-react";
import { connectRtc } from "./rtc";
import { detectBrowserCodecs, normalizeCodec } from "./codec";
import { Button } from "@/components/ui/button";
import "./live.css";

type StartResp = {
  lease: string;
  channel_id: string;
  channel_name: string;
  profile: "main" | "sub";
  label: string;
  expires_at: number;
};

type RenewResp = {
  state: string;
  profile?: "main" | "sub";
  url: string | null;
  ts_url?: string | null;
  video_codec?: string;
};

async function sharePost<T>(path: string, data: unknown): Promise<T> {
  const res = await fetch("/api/v1/public/share/" + path, {
    method: "POST",
    headers: { "X-WVP": "1", "Content-Type": "application/json" },
    body: JSON.stringify(data),
    keepalive: path === "stop",
    signal: AbortSignal.timeout(10000),
  });
  if (!res.ok) {
    throw Error(
      (
        {
          401: "此分享链接已失效或已被管理员撤销",
          403: "请求被拒绝",
          409: "设备未连接或上一会话正在关闭",
          503: "媒体服务暂不可用",
        } as Record<number, string>
      )[res.status] ?? "分享播放请求失败",
    );
  }
  return res.status === 204 ? (undefined as T) : ((await res.json()) as T);
}

export function PublicShare({ token }: { token: string }) {
  const video = useRef<HTMLVideoElement>(null);
  const [meta, setMeta] = useState<Omit<StartResp, "lease"> | null>(null);
  const [hint, setHint] = useState("正在验证分享链接…");
  const [error, setError] = useState("");
  const [protocol, setProtocol] = useState("");
  const [codec, setCodec] = useState("");
  const [muted, setMuted] = useState(true);
  const [attemptNo, setAttemptNo] = useState(0);

  useEffect(() => {
    if (video.current) video.current.muted = muted;
  }, [muted]);

  useEffect(() => {
    const el = video.current!;
    let active = true;
    let lease = "";
    let timer = 0;
    let firstFrame = 0;
    let player:
      | ReturnType<typeof import("mpegts.js").default.createPlayer>
      | undefined;
    let peer: RTCPeerConnection | undefined;
    let abortCtrl: AbortController | undefined;

    function closeRtc() {
      abortCtrl?.abort();
      abortCtrl = undefined;
      peer?.close();
      peer = undefined;
      el.srcObject = null;
    }

    function release() {
      if (!lease) return;
      void sharePost("stop", { token, lease }).catch(() => {});
      lease = "";
    }

    function stop() {
      active = false;
      window.clearTimeout(timer);
      window.clearTimeout(firstFrame);
      release();
      closeRtc();
      const old = player;
      player = undefined;
      old?.destroy();
    }

    function fail(msg: string) {
      if (active) {
        setError(msg);
        stop();
      }
    }

    const onPlaying = () => {
      if (active) {
        window.clearTimeout(firstFrame);
        setHint("");
      }
    };
    el.addEventListener("playing", onPlaying);

    async function poll() {
      try {
        const res = await sharePost<RenewResp>("renew", { token, lease });
        if (!active) return;
        if (res.state === "ready" && (res.url || res.ts_url)) {
          const caps = detectBrowserCodecs();
          const sc = normalizeCodec(res.video_codec);
          if (sc) setCodec(sc);
          const allowRtc =
            typeof RTCPeerConnection !== "undefined" &&
            (sc !== "H265" || caps.rtcH265);
          if (!player && !peer && allowRtc) {
            setHint("正在连接 WebRTC…");
            abortCtrl = new AbortController();
            const ctrl = abortCtrl;
            const timeout = window.setTimeout(() => ctrl.abort(), 6500);
            try {
              peer = new RTCPeerConnection();
              await connectRtc(
                el,
                peer,
                (sdp) => sharePost("webrtc", { token, lease, sdp }),
                ctrl.signal,
                sc || "H264",
              );
              if (!active) return;
              setProtocol("WebRTC");
              peer.onconnectionstatechange = () => {
                if (active && peer?.connectionState === "failed") {
                  fail("播放连接已断开");
                }
              };
            } catch {
              closeRtc();
              if (!active) return;
              setHint("WebRTC 不可用，正在切换低延迟 MSE 播放…");
            } finally {
              window.clearTimeout(timeout);
            }
          }
          if (!player && !peer) {
            const useTs = sc === "H265" && Boolean(res.ts_url);
            const targetUrl = useTs ? res.ts_url! : (res.url ?? res.ts_url!);
            setProtocol(useTs ? "WS-TS" : "WS-FLV");
            const { default: mpeg } = await import("mpegts.js");
            if (!active) return;
            if (!mpeg.isSupported()) return fail("浏览器不支持 MSE 播放");
            player = mpeg.createPlayer(
              { type: useTs ? "mpegts" : "flv", isLive: true, url: targetUrl },
              {
                enableWorker: false,
                enableStashBuffer: false,
                liveBufferLatencyChasing: true,
                autoCleanupSourceBuffer: true,
              },
            );
            player.on(
              mpeg.Events.MEDIA_INFO,
              (info: { videoCodec?: string }) => {
                const nc = normalizeCodec(info?.videoCodec);
                if (nc) setCodec(nc);
              },
            );
            player.on(mpeg.Events.ERROR, () => fail("播放失败或分享链接已撤销"));
            player.attachMediaElement(el);
            firstFrame = window.setTimeout(() => fail("首帧超时"), 15000);
            player.load();
            await el.play().catch(() => {
              el.muted = true;
              return el.play();
            });
          }
        } else if (res.state !== "starting") {
          return fail("设备未接听或流已结束");
        }
        if (active) {
          timer = window.setTimeout(poll, player || peer ? 8000 : 800);
        }
      } catch (e) {
        fail((e as Error).message);
      }
    }

    setError("");
    setHint("正在验证分享链接…");
    setProtocol("");
    void sharePost<StartResp>("start", { token })
      .then((s) => {
        lease = s.lease;
        if (!active) {
          release();
          return;
        }
        setMeta({
          channel_id: s.channel_id,
          channel_name: s.channel_name,
          profile: s.profile,
          label: s.label,
          expires_at: s.expires_at,
        });
        setHint("等待设备发送视频…");
        void poll();
      })
      .catch((e) => fail((e as Error).message));

    window.addEventListener("pagehide", stop);
    return () => {
      window.removeEventListener("pagehide", stop);
      el.removeEventListener("playing", onPlaying);
      stop();
    };
  }, [token, attemptNo]);

  return (
    <main className="public-share">
      <header className="bar">
        <div className="brand">
          <span>
            <Scan size={28} />
            <Video size={14} fill="currentColor" />
          </span>
          WVP <i /> 临时分享预览
        </div>
        {meta && (
          <div className="share-meta">
            <strong>{meta.channel_name}</strong>
            <span className="session-tag">
              {meta.profile === "sub" ? "子流" : "主流"}
            </span>
            {meta.label && <small>{meta.label}</small>}
            <small className="mono">
              有效期至{" "}
              {new Date(meta.expires_at * 1000).toLocaleString("zh-CN", {
                hour12: false,
              })}
            </small>
          </div>
        )}
        <div className="share-head-actions">
          <Button
            variant="outline"
            size="sm"
            aria-label={muted ? "开启声音" : "静音"}
            onClick={() => setMuted((m) => !m)}
          >
            {muted ? <VolumeX size={15} /> : <Volume2 size={15} />}
            {muted ? "静音" : "有声"}
          </Button>
          <Button
            variant="outline"
            size="sm"
            aria-label="全屏"
            onClick={() => {
              if (document.fullscreenElement) void document.exitFullscreen();
              else void video.current?.parentElement?.requestFullscreen();
            }}
          >
            <Maximize size={15} />
            全屏
          </Button>
        </div>
      </header>
      <section className="share-stage">
        <video muted={muted} playsInline ref={video} />
        {!error && !hint && protocol && (
          <span className="protocol">
            {[
              protocol,
              codec === "H265" ? "H.265" : codec === "H264" ? "H.264" : "",
              meta?.profile === "sub" ? "子流" : "主流",
            ]
              .filter(Boolean)
              .join(" · ")}
          </span>
        )}
        {(error || hint) && (
          <div className="live-hint" role="status">
            {error || hint}
            {error && (
              <button onClick={() => setAttemptNo((n) => n + 1)}>
                <RotateCcw size={14} />
                重试
              </button>
            )}
          </div>
        )}
      </section>
    </main>
  );
}
