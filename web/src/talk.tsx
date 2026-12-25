import { useCallback, useEffect, useRef, useState } from "react";
import { Mic, MicOff, PhoneCall, PhoneOff, ShieldAlert } from "lucide-react";
import { Button } from "@/components/ui/button";

import { Select } from "@/components/ui/select";
type TalkStatus = {
  active: boolean;
  holder?: string;
  mode?: "broadcast" | "sendrecv";
  mine?: boolean;
  device_connected?: boolean;
  since_ms?: number;
  ttl_secs?: number;
};

type TalkMode = "broadcast" | "sendrecv";

export function Talk({
  name,
  channel,
}: {
  name: string;
  channel: string;
}) {
  const [status, setStatus] = useState<TalkStatus>({ active: false });
  const [mode, setMode] = useState<TalkMode>("broadcast");
  const [lease, setLease] = useState("");
  const [muted, setMuted] = useState(false);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState("");
  const [error, setError] = useState("");

  const peerRef = useRef<RTCPeerConnection | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const leaseRef = useRef("");
  const channelRef = useRef(channel);
  channelRef.current = channel;

  const isSecure =
    typeof window !== "undefined" &&
    window.isSecureContext &&
    Boolean(navigator.mediaDevices?.getUserMedia);

  const fetchStatus = useCallback(async () => {
    if (!channel) {
      setStatus({ active: false });
      return;
    }
    try {
      const r = await fetch(`/api/v1/channels/${channel}/talk`);
      if (r.ok) {
        setStatus((await r.json()) as TalkStatus);
      }
    } catch {
      /* ignore transient errors */
    }
  }, [channel]);

  const cleanupLocal = useCallback(() => {
    peerRef.current?.close();
    peerRef.current = null;
    if (streamRef.current) {
      for (const track of streamRef.current.getTracks()) track.stop();
      streamRef.current = null;
    }
    setMuted(false);
  }, []);

  const hangup = useCallback(
    async (quiet = false) => {
      const curLease = leaseRef.current;
      const curChannel = channelRef.current;
      leaseRef.current = "";
      setLease("");
      cleanupLocal();
      if (curLease && curChannel) {
        try {
          await fetch(`/api/v1/channels/${curChannel}/talk/stop`, {
            method: "POST",
            headers: { "X-WVP": "1", "Content-Type": "application/json" },
            body: JSON.stringify({ lease: curLease }),
            keepalive: true,
          });
        } catch {
          /* ignore */
        }
      }
      if (!quiet) {
        setMsg("已挂断并释放对讲占用锁。");
        setError("");
        void fetchStatus();
      }
    },
    [cleanupLocal, fetchStatus],
  );

  useEffect(() => {
    setError("");
    setMsg("");
    void fetchStatus();
    const timer = window.setInterval(() => {
      if (!document.hidden) void fetchStatus();
    }, 5000);
    return () => {
      window.clearInterval(timer);
      if (leaseRef.current) {
        void hangup(true);
      }
    };
  }, [channel, fetchStatus, hangup]);

  useEffect(() => {
    if (!lease || !channel) return;
    const timer = window.setInterval(() => {
      void fetch(`/api/v1/channels/${channel}/talk/renew`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ lease }),
      })
        .then(async (r) => {
          if (!r.ok) {
            await hangup(true);
            setError("对讲租约已失效，请重新发起。");
          } else {
            const info = (await r.json()) as TalkStatus;
            setStatus({ ...info, mine: true });
          }
        })
        .catch(() => {});
    }, 15000);
    const onHide = () => {
      if (leaseRef.current) void hangup(true);
    };
    window.addEventListener("pagehide", onHide);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("pagehide", onHide);
    };
  }, [lease, channel, hangup]);

  async function startTalk() {
    if (!channel || busy) return;
    setError("");
    setMsg("");
    if (!isSecure) {
      setError("当前非 HTTPS 安全上下文，浏览器不允许采集麦克风。");
      return;
    }
    setBusy(true);
    try {
      const startRes = await fetch(`/api/v1/channels/${channel}/talk/start`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ mode }),
      });
      if (startRes.status === 409) {
        const body = (await startRes.json().catch(() => ({}))) as {
          holder?: string;
          error?: string;
        };
        throw Error(
          body.holder
            ? `当前通道正由 ${body.holder} 占用，请等待对方挂断。`
            : "设备不在线或对讲通道冲突。",
        );
      }
      if (!startRes.ok) {
        if (startRes.status === 401) location.reload();
        throw Error(
          startRes.status === 403
            ? "当前角色无此通道对讲权限"
            : startRes.status === 503
              ? "媒体节点暂不可用"
              : "启动对讲失败",
        );
      }
      const started = (await startRes.json()) as {
        lease: string;
        holder: string;
      };
      leaseRef.current = started.lease;
      setLease(started.lease);

      // Request microphone and negotiate WebRTC push (type=push).
      const mic = await navigator.mediaDevices.getUserMedia({
        audio: true,
        video: false,
      });
      streamRef.current = mic;
      const peer = new RTCPeerConnection();
      peerRef.current = peer;
      for (const track of mic.getAudioTracks()) {
        peer.addTrack(track, mic);
      }
      const offer = await peer.createOffer({ offerToReceiveAudio: false });
      await peer.setLocalDescription(offer);
      const rtcRes = await fetch(`/api/v1/channels/${channel}/talk/webrtc`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          lease: started.lease,
          sdp: offer.sdp ?? "",
        }),
      });
      if (!rtcRes.ok) {
        throw Error("WebRTC 上行推流协商失败，请检查 ZLM 与麦克风配置。");
      }
      const answer = (await rtcRes.json()) as { sdp: string };
      await peer.setRemoteDescription({ type: "answer", sdp: answer.sdp });
      setMsg(
        mode === "broadcast"
          ? "已发起 GB28181 语音广播，正在等待设备反向建连。"
          : "已建立双向对讲通道。",
      );
      void fetchStatus();
    } catch (e) {
      await hangup(true);
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  function toggleMute() {
    const next = !muted;
    if (streamRef.current) {
      for (const track of streamRef.current.getAudioTracks()) {
        track.enabled = !next;
      }
    }
    setMuted(next);
  }

  const occupiedByOther = status.active && !status.mine && !lease;

  return (
    <section className="talk-panel" aria-label="语音对讲">
      <div className="talk-head">
        <h2>语音对讲</h2>
        <span
          className={
            "talk-badge " + (status.active || lease ? "busy" : "idle")
          }
        >
          {lease
            ? "通话中"
            : status.active
              ? `占用：${status.holder ?? "其他用户"}`
              : "空闲"}
        </span>
      </div>
      <p className="talk-sub">{name}</p>

      {!isSecure && (
        <div className="talk-warn" role="alert">
          <ShieldAlert size={14} />
          <span>需要 HTTPS 或本机回环地址以访问麦克风。</span>
        </div>
      )}

      <label className="talk-mode">
        对讲模式
        <Select
          className="policy"
          aria-label="对讲模式"
          value={mode}
          disabled={Boolean(lease)}
          onChange={(e) => setMode(e.target.value as TalkMode)}
        >
          <option value="broadcast">GB28181 广播（Broadcast）</option>
          <option value="sendrecv">双向对讲（sendrecv）</option>
        </Select>
      </label>

      {occupiedByOther && (
        <p className="talk-occupied" role="status">
          当前通道正由 <strong>{status.holder}</strong> 使用（
          {status.mode === "sendrecv" ? "双向对讲" : "语音广播"}
          {typeof status.ttl_secs === "number"
            ? `，约 ${status.ttl_secs}s 后超时释放`
            : ""}
          ）。
        </p>
      )}

      <div className="talk-actions">
        {!lease ? (
          <Button
            size="sm"
            disabled={!channel || busy || occupiedByOther || !isSecure}
            onClick={() => void startTalk()}
          >
            <PhoneCall size={14} />
            {busy ? "接通中…" : "开始对讲"}
          </Button>
        ) : (
          <>
            <Button size="sm" variant="outline" onClick={toggleMute}>
              {muted ? <MicOff size={14} /> : <Mic size={14} />}
              {muted ? "取消静音" : "静音"}
            </Button>
            <Button
              size="sm"
              variant="destructive"
              onClick={() => void hangup()}
            >
              <PhoneOff size={14} />
              挂断
            </Button>
          </>
        )}
      </div>

      {msg && (
        <p className="drawer-note" role="status">
          {msg}
        </p>
      )}
      {error && (
        <p className="talk-err" role="alert">
          {error}
        </p>
      )}
    </section>
  );
}
