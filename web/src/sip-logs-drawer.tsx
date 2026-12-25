import { useCallback, useEffect, useRef, useState } from "react";
import { Check, Copy, RefreshCw, X } from "lucide-react";
import { Button } from "@/components/ui/button";

type TraceEntry = {
  time_ms: number;
  dir: "IN" | "OUT";
  transport: string;
  peer: string;
  summary: string;
  raw: string;
};

type TraceResponse = {
  device_id: string;
  entries: TraceEntry[];
};

function fmtTime(ms: number) {
  const d = new Date(ms);
  return `${d.toLocaleTimeString("zh-CN", { hour12: false })}.${String(
    d.getMilliseconds(),
  ).padStart(3, "0")}`;
}

export function SipLogsDrawer({
  device,
  onClose,
}: {
  device: { id: string; name: string } | null;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [entries, setEntries] = useState<TraceEntry[]>();
  const [dir, setDir] = useState<"ALL" | "IN" | "OUT">("ALL");
  const [auto, setAuto] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [updated, setUpdated] = useState("");
  const [copiedIdx, setCopiedIdx] = useState<number | null>(null);

  const load = useCallback(async () => {
    if (!device) return;
    setBusy(true);
    try {
      const res = await fetch(`/api/v1/devices/${device.id}/sip-logs`);
      if (!res.ok) {
        if (res.status === 401) location.reload();
        throw Error(
          res.status === 403 ? "没有查看该设备信令日志的权限" : "无法读取信令日志",
        );
      }
      const data = (await res.json()) as TraceResponse;
      setEntries(data.entries);
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }, [device]);

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (device) {
      setEntries(undefined);
      setError("");
      setDir("ALL");
      if (!dialog.open) dialog.showModal();
      void load();
    } else if (dialog.open) {
      dialog.close();
    }
  }, [device, load]);

  useEffect(() => {
    if (!device || !auto) return;
    const timer = setInterval(() => {
      if (!document.hidden) void load();
    }, 3000);
    return () => clearInterval(timer);
  }, [device, auto, load]);

  const filtered = (entries ?? []).filter((e) => dir === "ALL" || e.dir === dir);

  async function copyRaw(raw: string, idx: number) {
    try {
      await navigator.clipboard.writeText(raw);
      setCopiedIdx(idx);
      setTimeout(() => setCopiedIdx((c) => (c === idx ? null : c)), 1500);
    } catch {
      /* ignore clipboard denial in non-HTTPS contexts */
    }
  }

  return (
    <dialog
      ref={ref}
      className="drawer"
      aria-labelledby="sip-drawer-title"
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        if (e.target === ref.current) onClose();
      }}
    >
      <div className="drawer-head">
        <div>
          <h1 id="sip-drawer-title">
            SIP 信令诊断 · {device?.name ?? "—"}
          </h1>
          <small className="mono">
            {device?.id ?? "—"}
            {updated ? ` · ${updated} 更新` : ""} · 凭据已自动脱敏
          </small>
        </div>
        <button type="button" aria-label="关闭信令抽屉" onClick={onClose}>
          <X size={18} />
        </button>
      </div>

      <div className="drawer-tools">
        <div className="drawer-filter" role="group" aria-label="方向筛选">
          {(["ALL", "IN", "OUT"] as const).map((k) => (
            <button
              key={k}
              type="button"
              aria-pressed={dir === k}
              onClick={() => setDir(k)}
            >
              {k === "ALL" ? "全部" : k === "IN" ? "接收 IN" : "发送 OUT"}
            </button>
          ))}
        </div>
        <label className="drawer-auto">
          <input
            type="checkbox"
            checked={auto}
            onChange={(e) => setAuto(e.target.checked)}
          />
          自动刷新
        </label>
        <Button
          variant="outline"
          size="sm"
          disabled={busy}
          onClick={() => void load()}
        >
          <RefreshCw size={14} />
          刷新
        </Button>
      </div>

      {error && (
        <p className="drawer-err" role="alert">
          {error} <button onClick={() => void load()}>重试</button>
        </p>
      )}

      <div className="drawer-body">
        {!entries ? (
          <div className="ov-skel-list">
            {[1, 2, 3].map((i) => (
              <div key={i} className="skeleton" />
            ))}
          </div>
        ) : filtered.length === 0 ? (
          <div className="empty drawer-empty">
            该设备暂无匹配的 SIP 信令记录
            <span>设备发送 REGISTER、心跳或目录响应后将保留最近 64 条脱敏报文。</span>
          </div>
        ) : (
          filtered.map((entry, idx) => (
            <details key={`${entry.time_ms}-${idx}`} className="sip-entry">
              <summary>
                <span className={"sip-dir " + entry.dir.toLowerCase()}>
                  {entry.dir}
                </span>
                <span className="sip-meta mono">{entry.transport}</span>
                <span className="sip-meta mono">{fmtTime(entry.time_ms)}</span>
                <span className="sip-sum mono">{entry.summary}</span>
              </summary>
              <div className="sip-raw-wrap">
                <div className="sip-raw-bar">
                  <span className="mono">对端 {entry.peer}</span>
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => void copyRaw(entry.raw, idx)}
                  >
                    {copiedIdx === idx ? <Check size={13} /> : <Copy size={13} />}
                    {copiedIdx === idx ? "已复制" : "复制报文"}
                  </Button>
                </div>
                <pre className="mono">{entry.raw}</pre>
              </div>
            </details>
          ))
        )}
      </div>
    </dialog>
  );
}
