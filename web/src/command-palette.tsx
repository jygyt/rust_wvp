import { useEffect, useMemo, useRef, useState } from "react";
import { Cctv, Compass, Search, Video, X } from "lucide-react";
import type { Channel } from "./catalog";

export type NavItem = {
  id: string;
  label: string;
  group: string;
};

type DeviceBrief = {
  id: string;
  name: string;
  status: string;
};

type Hit =
  | { kind: "page"; id: string; title: string; sub: string }
  | { kind: "device"; id: string; title: string; sub: string }
  | { kind: "channel"; ch: Channel; title: string; sub: string };

export function CommandPalette({
  open,
  pages,
  devices,
  channels,
  canPlay,
  onClose,
  onSelectPage,
  onSelectDevice,
  onPlayChannel,
}: {
  open: boolean;
  pages: NavItem[];
  devices: DeviceBrief[];
  channels: Channel[];
  canPlay: boolean;
  onClose: () => void;
  onSelectPage: (id: string) => void;
  onSelectDevice: (id: string) => void;
  onPlayChannel: (ch: Channel) => void;
}) {
  const inputRef = useRef<HTMLInputElement>(null);
  const [q, setQ] = useState("");
  const [idx, setIdx] = useState(0);

  useEffect(() => {
    if (open) {
      setQ("");
      setIdx(0);
      window.setTimeout(() => inputRef.current?.focus(), 0);
    }
  }, [open]);

  const hits = useMemo<Hit[]>(() => {
    const term = q.trim().toLowerCase();
    const out: Hit[] = [];
    for (const p of pages) {
      if (!term || p.label.toLowerCase().includes(term) || p.id.includes(term)) {
        out.push({ kind: "page", id: p.id, title: p.label, sub: p.group });
      }
    }
    for (const d of devices) {
      if (
        term &&
        (d.name.toLowerCase().includes(term) || d.id.toLowerCase().includes(term))
      ) {
        out.push({
          kind: "device",
          id: d.id,
          title: d.name,
          sub: `设备 · ${d.id}`,
        });
      }
      if (out.length >= 24) break;
    }
    if (canPlay) {
      for (const ch of channels) {
        if (
          term &&
          (ch.name.toLowerCase().includes(term) ||
            ch.code.toLowerCase().includes(term))
        ) {
          out.push({
            kind: "channel",
            ch,
            title: ch.name,
            sub: `通道预览 · ${ch.code}`,
          });
        }
        if (out.length >= 36) break;
      }
    }
    return out;
  }, [q, pages, devices, channels, canPlay]);

  if (!open) return null;

  function trigger(hit: Hit) {
    if (hit.kind === "page") onSelectPage(hit.id);
    else if (hit.kind === "device") onSelectDevice(hit.id);
    else onPlayChannel(hit.ch);
    onClose();
  }

  return (
    <div
      className="cmdk-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="全局快速跳转"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="cmdk-box">
        <div className="cmdk-head">
          <Search size={16} />
          <input
            ref={inputRef}
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setIdx(0);
            }}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                onClose();
              } else if (e.key === "ArrowDown") {
                e.preventDefault();
                setIdx((i) => Math.min(Math.max(0, hits.length - 1), i + 1));
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                setIdx((i) => Math.max(0, i - 1));
              } else if (e.key === "Enter" && hits[idx]) {
                e.preventDefault();
                trigger(hits[idx]);
              }
            }}
            placeholder="搜索页面、设备名称、20 位国标编号或通道预览…"
          />
          <button type="button" aria-label="关闭命令面板" onClick={onClose}>
            <X size={16} />
          </button>
        </div>
        <div className="cmdk-list">
          {hits.length === 0 ? (
            <div className="cmdk-empty">没有匹配项</div>
          ) : (
            hits.map((h, i) => (
              <button
                type="button"
                key={
                  h.kind === "channel"
                    ? `ch:${h.ch.id}`
                    : `${h.kind}:${h.id}`
                }
                className={"cmdk-item" + (i === idx ? " active" : "")}
                onMouseEnter={() => setIdx(i)}
                onClick={() => trigger(h)}
              >
                {h.kind === "page" ? (
                  <Compass size={15} />
                ) : h.kind === "device" ? (
                  <Cctv size={15} />
                ) : (
                  <Video size={15} />
                )}
                <span className="cmdk-title">{h.title}</span>
                <span className="cmdk-sub mono">{h.sub}</span>
              </button>
            ))
          )}
        </div>
        <div className="cmdk-foot">
          <span>↑↓ 选择 · Enter 打开 · Esc 关闭</span>
          <span className="mono">Ctrl / ⌘ K</span>
        </div>
      </div>
    </div>
  );
}
