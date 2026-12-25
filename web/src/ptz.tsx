import { useEffect, useState, useRef } from "react";
import {
  ArrowUpLeft,
  ArrowUp,
  ArrowUpRight,
  ArrowLeft,
  ArrowRight,
  ArrowDownLeft,
  ArrowDown,
  ArrowDownRight,
  Square,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import { Button } from "@/components/ui/button";
const keys = [
  ["up-left", "左上", ArrowUpLeft],
  ["up", "向上", ArrowUp],
  ["up-right", "右上", ArrowUpRight],
  ["left", "向左", ArrowLeft],
  ["stop", "停止", Square],
  ["right", "向右", ArrowRight],
  ["down-left", "左下", ArrowDownLeft],
  ["down", "向下", ArrowDown],
  ["down-right", "右下", ArrowDownRight],
  ["in", "拉近", ZoomIn],
  ["out", "拉远", ZoomOut],
] as const;
export function Ptz({
  name,
  channel,
  lease,
}: {
  name: string;
  channel: string;
  lease: string;
}) {
  const [speed, setSpeed] = useState(64),
    [msg, say] = useState(""),
    [busy, wait] = useState(false);
  const pending = useRef(false);
  async function send(direction: string, quiet = false) {
    if (!lease) return;
    const stop = direction === "stop";
    if (!stop && pending.current) return;
    if (!stop) {
      pending.current = true;
      wait(true);
    }
    try {
      const r = await fetch("/api/v1/live-sessions/" + channel + "/ptz", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ direction, speed, lease }),
        keepalive: stop,
        signal: AbortSignal.timeout(3000),
      });
      if (!quiet)
        say(
          r.ok
            ? stop
              ? "已请求停止"
              : "点动指令已排队"
            : r.status === 403
              ? "无控制权限或租约已失效"
              : r.status === 409
                ? "设备离线或正在移动"
                : "未能发送指令",
        );
    } catch {
      if (!quiet) say("控制请求失败，请检查设备");
    } finally {
      if (!stop)
        setTimeout(() => {
          pending.current = false;
          wait(false);
        }, 480);
    }
  }
  useEffect(() => {
    const stop = () => {
      if (pending.current) void send("stop", true);
    };
    window.addEventListener("blur", stop);
    return () => {
      window.removeEventListener("blur", stop);
      stop();
    };
  }, [channel, lease]);
  return (
    <aside className="ptz">
      <h2>云台控制</h2>
      <p>{name}</p>
      <div className="pad">
        {keys.map(([dir, label, Icon]) => (
          <Button
            key={dir}
            title={label}
            aria-label={dir === "stop" ? "停止云台" : label}
            variant={dir === "stop" ? "default" : "outline"}
            disabled={!lease || (busy && dir !== "stop")}
            onClick={() => send(dir)}
          >
            <Icon size={16} />
            {dir === "in" || dir === "out" ? label : ""}
          </Button>
        ))}
      </div>
      <label>
        速度 · {speed}
        <input
          type="range"
          disabled={!lease}
          min={16}
          max={240}
          step={16}
          value={speed}
          onChange={(e) => setSpeed(Number(e.target.value))}
        />
      </label>
      <p role="status">
        {lease
          ? msg || "单击点动，350 毫秒后发送停止指令。"
          : "请选择正在播放的画面。"}
      </p>
    </aside>
  );
}
