import { useEffect, useRef, useState } from "react";
import { CheckCircle2, Circle, CircleAlert, Download, Loader2, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Select } from "@/components/ui/select";
import type { Channel } from "./catalog";
import { Player } from "./live";

const steps = [
  ["register", "设备注册"],
  ["catalog", "可见通道"],
  ["request", "点播权限与节点调度"],
  ["allocate", "RTP 端口分配"],
  ["invite", "SIP 点播协商"],
  ["media", "媒体流就绪"],
  ["decode", "浏览器首帧"],
] as const;

const advice: Record<string, string> = {
  unconfigured: "请在 SIP 设置中配置设备接入密码。",
  pending: "等待设备注册。请核对平台编号、域、监听地址和密码。",
  offline: "设备离线。请检查最近心跳、设备供电和注册网络。",
  empty: "没有可见通道。请同步设备目录，并检查账号的通道范围。",
  catalog: "读取目录失败。请检查网络和设备查看权限。",
  unavailable: "可见通道均已离线。请检查摄像机与录像机的连接。",
  HTTP401: "登录已失效，请重新登录。",
  HTTP403: "此操作未获授权，请检查角色权限及通道范围。",
  HTTP404: "通道或观看租约已失效，请刷新后重试。",
  HTTP409: "设备尚未连接或上次会话正在关闭，请检查注册状态后重试。",
  HTTP503: "没有可用的媒体节点，请检查节点状态、容量和 RTP 配置。",
  rtp_error: "收流端口分配失败，请检查 ZLM 和 RTP 端口余量。",
  connect: "TCP 主动收流连接失败，请核对设备返回的地址和端口。",
  sip_error: "设备未接听或拒绝点播，请在信令中检查 INVITE 响应。",
  media_timeout: "等待收流超时，请检查 SDP 接收地址、RTP 端口和传输模式。",
  disconnected: "设备已断开，请检查注册和网络状态。",
  closing: "上一会话正在结束，请稍后重试。",
  decode: "媒体已就绪，浏览器未显示视频帧。请检查播放网络、编码支持和关键帧间隔。",
  timeout: "诊断超时，请查看当前步骤的信令和媒体节点状态。",
  cancelled: "已停止诊断。",
};

type Result = { stage: string; error?: string; elapsed?: number };
type Device = { id: string; name: string; status: string };

export default function VideoDiagnostic({ device, close, logs }: {
  device: Device;
  close: () => void;
  logs: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [attempt, retry] = useState(0);
  const [channels, setChannels] = useState<Channel[]>([]);
  const [selected, select] = useState("");
  const [result, setResult] = useState<Result>({ stage: "register" });
  const { stage, error, elapsed } = result;
  const running = elapsed === undefined;
  const channel = channels.find(c => c.id === selected);
  const index = stage === "frame" ? steps.length :
    steps.findIndex(([key]) => key === (stage === "connect" ? "media" : stage));

  useEffect(() => {
    const el = dialog.current!;
    el.showModal();
    return () => el.close();
  }, []);

  const start = useRef(0);
  const preferred = useRef("");
  const runId = useRef(0);
  useEffect(() => {
    const id = ++runId.current;
    const controller = new AbortController();
    start.current = performance.now();
    const finish = (stage: string, error: string) => {
      if (id === runId.current)
        setResult({ stage, error, elapsed: Math.round(performance.now() - start.current) });
    };
    if (device.status !== "online") {
      finish("register", device.status);
      return;
    }
    setResult({ stage: "catalog" });
    const timeout = window.setTimeout(() => {
      controller.abort();
      setResult(old => old.elapsed !== undefined ? old : {
        stage: old.stage, error: "timeout", elapsed: Math.round(performance.now() - start.current),
      });
    }, 40000);
    fetch("/api/v1/channels?device_id=" + encodeURIComponent(device.id), { signal: controller.signal })
      .then(async res => {
        if (!res.ok) return finish("catalog", res.status === 403 ? "HTTP403" : "catalog");
        const data: Channel[] = await res.json();
        if (controller.signal.aborted) return;
        const list = data.filter(c => c.device === device.id);
        setChannels(list);
        const available = list.filter(c => c.status !== "OFF");
        const next = available.find(c => c.id === preferred.current) ||
          available.find(c => c.status === "ON") || available[0];
        if (!next) return finish("catalog", list.length ? "unavailable" : "empty");
        select(next.id);
        setResult({ stage: "request" });
      })
      .catch(() => { if (!controller.signal.aborted) finish("catalog", "catalog"); });
    return () => {
      controller.abort();
      window.clearTimeout(timeout);
    };
  }, [attempt, device.id, device.status]);

  function restart(id: string) {
    preferred.current = id;
    select("");
    setChannels([]);
    retry(n => n + 1);
  }

  function diagnose(current: string, failure?: string) {
    const ms = Math.round(performance.now() - start.current);
    if (current === "frame" && !failure) {
      try {
        localStorage.setItem("wvp.onboarding.firstFrame", new Date().toISOString());
        window.dispatchEvent(new Event("wvp:first-frame"));
      } catch {
        // ignore storage errors
      }
    }
    setResult(old => old.elapsed !== undefined ? old : {
      stage: current,
      error: failure,
      elapsed: failure || current === "frame" ? ms : undefined,
    });
  }

  const message = error
    ? stage === "connect" && error === "rtp_error" ? advice.connect :
      advice[error] ?? (stage === "decode" ? advice.decode : "请求失败，请检查网络及服务状态。")
    : stage === "frame" ? "已显示视频首帧，本次诊断结束。" :
      stage === "connect" ? "正在建立 TCP 主动收流连接…" : "正在检测，完成后自动停止本次预览。";
  const lines = steps.map(([key, label], i) => ({
    key, label, state: i < index ? "通过" : i > index ? "未检测" :
      error === "cancelled" ? "已停止" : error ? "失败" : "检测中",
  }));

  async function download() {
    const mask = (s: string) => s.length > 4 ? "****" + s.slice(-4) : "****";
    const redactLine = (s: string) =>
      s
        .replace(/\b\d{20}\b/g, (m) => mask(m))
        .replace(/\b(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\b/g, "$1.$2.*.*");
    let traceSection: string[] = [];
    try {
      const res = await fetch(`/api/v1/devices/${encodeURIComponent(device.id)}/sip-logs`);
      if (res.ok) {
        const json = (await res.json()) as {
          entries?: { time_ms: number; dir: string; transport: string; summary: string }[];
        };
        const recent = (json.entries ?? []).slice(0, 8);
        if (recent.length > 0) {
          traceSection = [
            "",
            "最近脱敏 SIP 信令摘要（最多 8 条）",
            ...recent.map((e) => {
              const ts = new Date(e.time_ms).toISOString();
              return `${ts} [${e.dir}/${e.transport}] ${redactLine(e.summary)}`;
            }),
          ];
        }
      }
    } catch {
      // Export still proceeds even if sip-logs fetch is unavailable.
    }
    const text = [
      "国标视频全链路诊断报告（已脱敏）",
      "生成时间 " + new Date().toISOString(),
      "设备 " + mask(device.id),
      "通道 " + (channel ? mask(channel.code) : "—"),
      "",
      "逐阶段结果",
      ...lines.map(row => row.label + "  " + row.state),
      "",
      "诊断结论 " + message,
      "总耗时 " + elapsed + " ms",
      ...traceSection,
    ].join("\n");
    const link = document.createElement("a");
    link.href = URL.createObjectURL(new Blob(["\uFEFF", text], { type: "text/plain;charset=utf-8" }));
    link.download = "video-diagnostic.txt";
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  }

  return (
    <dialog ref={dialog} aria-labelledby="diagnostic-title" onCancel={close}
      style={{ width: "min(94vw, 540px)", padding: 0 }}>
      <div className="drawer-head">
        <div className="min-w-0">
          <h1 id="diagnostic-title">视频诊断</h1>
          <small className="block break-all">{device.name} · {device.id}</small>
        </div>
        <button className="icon-btn" aria-label="关闭诊断" onClick={close}><X size={16} /></button>
      </div>
      <div className="flex flex-col gap-3 p-4 text-sm">
        {channel && (
          <label className="flex flex-col gap-1 text-xs">
            诊断通道 · 主码流
            <Select value={selected} onChange={e => restart(e.target.value)}>
              {channels.map(c => <option key={c.id} value={c.id} disabled={c.status === "OFF"}>
                {c.name || c.code} {c.status === "OFF" ? "（离线）" : ""}
              </option>)}
            </Select>
          </label>
        )}
        <ol className="m-0 list-none p-0">
          {lines.map(({key, label, state}, i) => {
            const Icon = i < index ? CheckCircle2 : i !== index ? Circle : error ? CircleAlert : Loader2;
            return <li key={key} className="flex items-center gap-2 border-b py-2">
              <Icon size={15} aria-hidden className={i === index && running ? "motion-safe:animate-spin" : ""}
                style={{ color: i < index ? "var(--success)" : i !== index ? "var(--muted-foreground)" :
                  error ? "var(--destructive)" : "var(--primary)" }} />
              {label}<span className="ml-auto text-xs text-muted-foreground">{state}</span>
            </li>;
          })}
        </ol>
        {running && channel && (
          <div className="relative h-28 overflow-hidden rounded bg-black [&_video]:h-full [&_video]:w-full">
            <Player key={attempt} channel={channel} profile="main" muted proto="rtc"
              retry={() => restart(selected)} onSwitchProto={() => {}} onSwitchSub={() => {}}
              report={() => {}} diagnose={diagnose} />
          </div>
        )}
        <div role="status" className="text-sm leading-6">{message}
          {!running && <span className="mono ml-2 text-xs text-muted-foreground">{elapsed} ms</span>}
        </div>
        <div className="flex flex-wrap items-center justify-end gap-2">
          <Button size="sm" variant="ghost" onClick={logs}>查看信令</Button>
          {!running && <Button size="sm" variant="outline" onClick={() => void download()}><Download size={14}/>导出脱敏报告</Button>}
          {running ? <Button size="sm" variant="outline" onClick={close}>停止并关闭</Button>
            : <Button size="sm" onClick={() => restart(selected)}>重新诊断</Button>}
        </div>
      </div>
    </dialog>
  );
}
