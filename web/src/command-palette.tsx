import { useEffect, useMemo, useRef, useState } from "react";
import { Cctv, Compass, Search, Video, X, Zap, type LucideIcon } from "lucide-react";
import type { Channel } from "./catalog";

export type NavItem = {
  id: string;
  label: string;
  group: string;
  icon?: LucideIcon;
};

export type QuickAction = {
  id: string;
  label: string;
  hint: string;
  icon?: LucideIcon;
  run: () => void;
};

type DeviceBrief = {
  id: string;
  name: string;
  status: string;
};

type Hit =
  | { kind: "page"; id: string; title: string; sub: string; icon?: LucideIcon }
  | {
      kind: "action";
      id: string;
      title: string;
      sub: string;
      icon?: LucideIcon;
      run: () => void;
    }
  | { kind: "device"; id: string; title: string; sub: string }
  | { kind: "channel"; ch: Channel; title: string; sub: string };

const GROUP_LABELS: Record<Hit["kind"], string> = {
  page: "页面导航",
  action: "快捷操作",
  device: "国标设备",
  channel: "通道预览",
};

export function CommandPalette({
  open,
  pages,
  actions = [],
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
  actions?: QuickAction[];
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
      if (
        !term ||
        p.label.toLowerCase().includes(term) ||
        p.group.toLowerCase().includes(term) ||
        p.id.includes(term)
      ) {
        out.push({
          kind: "page",
          id: p.id,
          title: p.label,
          sub: p.group,
          icon: p.icon,
        });
      }
    }
    for (const a of actions) {
      if (
        !term ||
        a.label.toLowerCase().includes(term) ||
        a.hint.toLowerCase().includes(term) ||
        a.id.toLowerCase().includes(term)
      ) {
        out.push({
          kind: "action",
          id: a.id,
          title: a.label,
          sub: a.hint,
          icon: a.icon,
          run: a.run,
        });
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
      if (out.length >= 28) break;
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
        if (out.length >= 40) break;
      }
    }
    return out;
  }, [q, pages, actions, devices, channels, canPlay]);

  if (!open) return null;

  function trigger(hit: Hit) {
    onClose();
    if (hit.kind === "page") onSelectPage(hit.id);
    else if (hit.kind === "action") hit.run();
    else if (hit.kind === "device") onSelectDevice(hit.id);
    else onPlayChannel(hit.ch);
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
            placeholder="搜索页面、快捷操作、设备名称、20 位国标编号或通道…"
          />
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭命令面板"
            onClick={onClose}
          >
            <X size={16} />
          </button>
        </div>
        <div className="cmdk-list">
          {hits.length === 0 ? (
            <div className="cmdk-empty">没有匹配项，请尝试输入页面名、设备编号或操作关键词</div>
          ) : (
            hits.map((h, i) => {
              const showGroup = i === 0 || hits[i - 1].kind !== h.kind;
              return (
                <div key={h.kind === "channel" ? `ch:${h.ch.id}` : `${h.kind}:${h.id}`}>
                  {showGroup && (
                    <div className="cmdk-group-label">{GROUP_LABELS[h.kind]}</div>
                  )}
                  <button
                    type="button"
                    className={"cmdk-item" + (i === idx ? " active" : "")}
                    onMouseEnter={() => setIdx(i)}
                    onClick={() => trigger(h)}
                  >
                    {(() => {
                      if (h.kind === "page") {
                        const PageIcon = h.icon ?? Compass;
                        return <PageIcon size={15} className="shrink-0" />;
                      }
                      if (h.kind === "action") {
                        const ActionIcon = h.icon ?? Zap;
                        return <ActionIcon size={15} className="shrink-0" />;
                      }
                      if (h.kind === "device") {
                        return <Cctv size={15} className="shrink-0" />;
                      }
                      return <Video size={15} className="shrink-0" />;
                    })()}
                    <span className="cmdk-title">{h.title}</span>
                    <span className="cmdk-sub mono">{h.sub}</span>
                  </button>
                </div>
              );
            })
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
