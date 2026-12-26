import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Compass,
  LocateFixed,
  MapPin,
  Minus,
  Pause,
  Play,
  Plus,
  RefreshCw,
  Route,
  Settings2,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Banner } from "@/components/ui/primitives";

import { Select } from "@/components/ui/select";
type DeviceLite = {
  id: string;
  name: string;
  status: string;
  position_subscribed?: boolean;
};

type MapConfig = {
  tile_url: string;
  coord_system: "wgs84" | "gcj02";
  center_lng: number;
  center_lat: number;
  zoom: number;
};

type DevicePos = {
  device_id: string;
  device_name: string;
  status: string;
  longitude: number;
  latitude: number;
  gcj_lng: number;
  gcj_lat: number;
  speed: number;
  direction: number;
  altitude: number;
  recorded_at: string;
  recorded_epoch: number;
};

type TrackPoint = {
  longitude: number;
  latitude: number;
  gcj_lng: number;
  gcj_lat: number;
  speed: number;
  direction: number;
  altitude: number;
  recorded_at: string;
  recorded_epoch: number;
};

const TILE = 256;

function lngLatToWorld(lng: number, lat: number, zoom: number) {
  const scale = TILE * Math.pow(2, zoom);
  const clampedLat = Math.max(-85.0511, Math.min(85.0511, lat));
  const x = ((lng + 180) / 360) * scale;
  const sinLat = Math.sin((clampedLat * Math.PI) / 180);
  const y =
    (0.5 - Math.log((1 + sinLat) / (1 - sinLat)) / (4 * Math.PI)) * scale;
  return { x, y };
}

function worldToLngLat(x: number, y: number, zoom: number) {
  const scale = TILE * Math.pow(2, zoom);
  const lng = (x / scale) * 360 - 180;
  const n = Math.PI - (2 * Math.PI * y) / scale;
  const lat = (180 / Math.PI) * Math.atan(0.5 * (Math.exp(n) - Math.exp(-n)));
  return { lng, lat };
}

async function mapApi<T>(path: string, data?: unknown): Promise<T> {
  const res = await fetch(
    "/api/v1/" + path,
    data !== undefined
      ? {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: JSON.stringify(data),
        }
      : {},
  );
  if (!res.ok) {
    if (res.status === 401) location.reload();
    throw Error(
      (
        {
          400: "地图参数或瓦片地址格式无效",
          403: "没有操作权限",
          409: "设备当前未连接，无法订阅位置",
        } as Record<number, string>
      )[res.status] || "地图接口暂不可用",
    );
  }
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

function toLocalDtMinute(d: Date) {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function OfflineMap({
  devices,
  canAdd,
  onRefreshDevices,
}: {
  devices: DeviceLite[];
  canAdd: boolean;
  onRefreshDevices: () => void;
}) {
  const [cfg, setCfg] = useState<MapConfig>({
    tile_url: "",
    coord_system: "gcj02",
    center_lng: 116.397428,
    center_lat: 39.90923,
    zoom: 12,
  });
  const [center, setCenter] = useState({ lng: 116.397428, lat: 39.90923 });
  const [zoom, setZoom] = useState(12);
  const [coordSys, setCoordSys] = useState<"wgs84" | "gcj02">("gcj02");
  const [positions, setPositions] = useState<DevicePos[]>([]);
  const [selectedDev, setSelectedDev] = useState("");
  const [track, setTrack] = useState<TrackPoint[]>([]);
  const [trackIdx, setTrackIdx] = useState(0);
  const [playing, setPlaying] = useState(false);
  const [startDate, setStartDate] = useState(() => {
    const d = new Date();
    d.setHours(0, 0, 0, 0);
    return toLocalDtMinute(d);
  });
  const [endDate, setEndDate] = useState(() => {
    const d = new Date();
    d.setHours(23, 59, 0, 0);
    return toLocalDtMinute(d);
  });
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [viewSize, setViewSize] = useState({ w: 960, h: 520 });
  const stageRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{ x: number; y: number; wx: number; wy: number } | null>(null);
  const cfgDialog = useRef<HTMLDialogElement>(null);

  // Config editor draft
  const [dTile, setDTile] = useState("");
  const [dCoord, setDCoord] = useState<"wgs84" | "gcj02">("gcj02");
  const [dLng, setDLng] = useState("116.397428");
  const [dLat, setDLat] = useState("39.90923");
  const [dZoom, setDZoom] = useState("12");

  const loadAll = useCallback(async () => {
    try {
      const [c, p] = await Promise.all([
        mapApi<MapConfig>("map/config"),
        mapApi<DevicePos[]>("map/positions"),
      ]);
      setCfg(c);
      setPositions(p);
      setError("");
    } catch (e) {
      setError((e as Error).message);
    }
  }, []);

  useEffect(() => {
    void loadAll().then(() => {});
  }, [loadAll]);

  useEffect(() => {
    setCenter({ lng: cfg.center_lng, lat: cfg.center_lat });
    setZoom(cfg.zoom);
    setCoordSys(cfg.coord_system);
  }, [cfg.center_lng, cfg.center_lat, cfg.zoom, cfg.coord_system]);

  useEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => {
      setViewSize({ w: el.clientWidth || 960, h: el.clientHeight || 520 });
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  useEffect(() => {
    if (!playing || track.length < 2) return;
    const t = setInterval(() => {
      setTrackIdx((i) => {
        if (i + 1 >= track.length) {
          setPlaying(false);
          return i;
        }
        return i + 1;
      });
    }, 600);
    return () => clearInterval(t);
  }, [playing, track.length]);

  const pickCoord = useCallback(
    (p: { longitude: number; latitude: number; gcj_lng: number; gcj_lat: number }) =>
      coordSys === "gcj02"
        ? { lng: p.gcj_lng, lat: p.gcj_lat }
        : { lng: p.longitude, lat: p.latitude },
    [coordSys],
  );

  const centerWorld = useMemo(
    () => lngLatToWorld(center.lng, center.lat, zoom),
    [center.lng, center.lat, zoom],
  );

  const project = useCallback(
    (lng: number, lat: number) => {
      const w = lngLatToWorld(lng, lat, zoom);
      return {
        x: viewSize.w / 2 + (w.x - centerWorld.x),
        y: viewSize.h / 2 + (w.y - centerWorld.y),
      };
    },
    [zoom, viewSize.w, viewSize.h, centerWorld],
  );

  const tiles = useMemo(() => {
    if (!cfg.tile_url) return [];
    const minX = Math.floor((centerWorld.x - viewSize.w / 2) / TILE);
    const maxX = Math.floor((centerWorld.x + viewSize.w / 2) / TILE);
    const minY = Math.floor((centerWorld.y - viewSize.h / 2) / TILE);
    const maxY = Math.floor((centerWorld.y + viewSize.h / 2) / TILE);
    const limit = Math.pow(2, zoom);
    const list: { key: string; url: string; left: number; top: number }[] = [];
    for (let tx = minX; tx <= maxX; tx++) {
      for (let ty = minY; ty <= maxY; ty++) {
        if (ty < 0 || ty >= limit) continue;
        const wx = ((tx % limit) + limit) % limit;
        const url = cfg.tile_url
          .replace("{z}", String(zoom))
          .replace("{x}", String(wx))
          .replace("{y}", String(ty));
        list.push({
          key: `${zoom}-${tx}-${ty}`,
          url,
          left: viewSize.w / 2 + (tx * TILE - centerWorld.x),
          top: viewSize.h / 2 + (ty * TILE - centerWorld.y),
        });
      }
    }
    return list;
  }, [cfg.tile_url, centerWorld, viewSize.w, viewSize.h, zoom]);

  const trackLine = useMemo(() => {
    if (track.length < 2) return "";
    return track
      .map((pt) => {
        const c = pickCoord(pt);
        const s = project(c.lng, c.lat);
        return `${s.x.toFixed(1)},${s.y.toFixed(1)}`;
      })
      .join(" ");
  }, [track, pickCoord, project]);

  async function queryTrack(devId?: string) {
    const id = devId ?? selectedDev;
    if (!id) return;
    setError("");
    setNotice("");
    setPlaying(false);
    try {
      const s = Math.floor(Date.parse(startDate) / 1000);
      const e = Math.floor(Date.parse(endDate) / 1000);
      const qs = new URLSearchParams({ device_id: id });
      if (!Number.isNaN(s)) qs.set("start", String(s));
      if (!Number.isNaN(e)) qs.set("end", String(e));
      const pts = await mapApi<TrackPoint[]>("map/tracks?" + qs.toString());
      setTrack(pts);
      setTrackIdx(0);
      if (pts.length) {
        const first = pickCoord(pts[0]);
        setCenter({ lng: first.lng, lat: first.lat });
        setNotice(`已加载 ${pts.length} 个轨迹点`);
      } else {
        setNotice("所选时间范围内无 GPS 轨迹记录");
      }
    } catch (err) {
      setError((err as Error).message);
    }
  }

  async function subscribePos(devId: string) {
    setError("");
    setNotice("");
    try {
      await mapApi(`devices/${devId}/subscribe-position`, { interval: 5 });
      setNotice("已排队下发 SIP MobilePosition 位置订阅（间隔 5 秒）");
      onRefreshDevices();
    } catch (err) {
      setError((err as Error).message);
    }
  }

  function openConfig() {
    setDTile(cfg.tile_url);
    setDCoord(cfg.coord_system);
    setDLng(String(cfg.center_lng));
    setDLat(String(cfg.center_lat));
    setDZoom(String(cfg.zoom));
    cfgDialog.current?.showModal();
  }

  async function saveConfig(e: React.FormEvent) {
    e.preventDefault();
    setError("");
    try {
      await mapApi("map/config", {
        tile_url: dTile.trim(),
        coord_system: dCoord,
        center_lng: Number(dLng),
        center_lat: Number(dLat),
        zoom: Number(dZoom),
      });
      cfgDialog.current?.close();
      setNotice("离线地图配置已保存");
      await loadAll();
    } catch (err) {
      setError((err as Error).message);
    }
  }

  const activePoint = track[trackIdx] ? pickCoord(track[trackIdx]) : null;
  const activeScreen = activePoint ? project(activePoint.lng, activePoint.lat) : null;

  return (
    <section className="panel" aria-label="电子地图">
      <div className="filter-bar">
        <Select
          aria-label="选择设备"
          className="policy text-xs"
          value={selectedDev}
          onChange={(e) => setSelectedDev(e.target.value)}
        >
          <option value="">选择设备查看轨迹</option>
          {devices.map((d) => (
            <option key={d.id} value={d.id}>
              {d.name} ({d.status === "online" ? "在线" : "离线"})
              {d.position_subscribed ? " · 已订阅" : ""}
            </option>
          ))}
        </Select>
        <Input
          type="datetime-local"
          aria-label="轨迹开始时间"
          className="w-44 h-9 text-xs mono"
          value={startDate}
          onChange={(e) => setStartDate(e.target.value)}
        />
        <Input
          type="datetime-local"
          aria-label="轨迹结束时间"
          className="w-44 h-9 text-xs mono"
          value={endDate}
          onChange={(e) => setEndDate(e.target.value)}
        />
        <Button
          size="sm"
          variant="outline"
          disabled={!selectedDev}
          onClick={() => void queryTrack()}
        >
          <Route size={14} /> 查询轨迹
        </Button>
        {canAdd && selectedDev && (
          <Button
            size="sm"
            variant="outline"
            disabled={!devices.some((d) => d.id === selectedDev && d.status === "online")}
            onClick={() => void subscribePos(selectedDev)}
          >
            <LocateFixed size={14} /> 订阅位置
          </Button>
        )}
        <div className="filter-chips" role="group" aria-label="坐标系">
          <button
            type="button"
            aria-pressed={coordSys === "gcj02"}
            onClick={() => setCoordSys("gcj02")}
          >
            GCJ-02
          </button>
          <button
            type="button"
            aria-pressed={coordSys === "wgs84"}
            onClick={() => setCoordSys("wgs84")}
          >
            WGS-84
          </button>
        </div>
        <div className="flex gap-2 ml-auto">
          <Button size="sm" variant="outline" onClick={() => void loadAll()}>
            <RefreshCw size={14} />
          </Button>
          {canAdd && (
            <Button size="sm" variant="outline" onClick={openConfig}>
              <Settings2 size={14} /> 离线瓦片配置
            </Button>
          )}
        </div>
      </div>

      {notice && (
        <div className="px-4 pt-3">
          <Banner variant="success" onDismiss={() => setNotice("")} className="mb-0">
            {notice}
          </Banner>
        </div>
      )}
      {error && (
        <div className="px-4 pt-3">
          <Banner variant="error" onRetry={() => void loadAll()} className="mb-0">
            {error}
          </Banner>
        </div>
      )}

      <div
        ref={stageRef}
        className="relative overflow-hidden select-none border-t border-b"
        style={{
          height: 500,
          backgroundColor: "var(--background)",
          backgroundImage: cfg.tile_url
            ? undefined
            : "linear-gradient(to right, var(--border) 1px, transparent 1px), linear-gradient(to bottom, var(--border) 1px, transparent 1px)",
          backgroundSize: cfg.tile_url ? undefined : "48px 48px",
          cursor: dragRef.current ? "grabbing" : "grab",
        }}
        onPointerDown={(e) => {
          (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
          dragRef.current = {
            x: e.clientX,
            y: e.clientY,
            wx: centerWorld.x,
            wy: centerWorld.y,
          };
        }}
        onPointerMove={(e) => {
          if (!dragRef.current) return;
          const dx = e.clientX - dragRef.current.x;
          const dy = e.clientY - dragRef.current.y;
          setCenter(
            worldToLngLat(dragRef.current.wx - dx, dragRef.current.wy - dy, zoom),
          );
        }}
        onPointerUp={() => {
          dragRef.current = null;
        }}
        onWheel={(e) => {
          e.preventDefault();
          setZoom((z) => Math.max(1, Math.min(20, z + (e.deltaY < 0 ? 1 : -1))));
        }}
      >
        {tiles.map((t) => (
          <img
            key={t.key}
            src={t.url}
            alt=""
            draggable={false}
            style={{
              position: "absolute",
              left: t.left,
              top: t.top,
              width: TILE,
              height: TILE,
              pointerEvents: "none",
            }}
            onError={(e) => {
              (e.currentTarget as HTMLImageElement).style.opacity = "0";
            }}
          />
        ))}

        <svg
          width={viewSize.w}
          height={viewSize.h}
          style={{ position: "absolute", inset: 0, pointerEvents: "none" }}
        >
          {trackLine && (
            <polyline
              points={trackLine}
              fill="none"
              stroke="var(--primary)"
              strokeWidth={3}
              strokeLinejoin="round"
              strokeLinecap="round"
            />
          )}
          {activeScreen && (
            <circle
              cx={activeScreen.x}
              cy={activeScreen.y}
              r={7}
              fill="var(--primary)"
              stroke="var(--card)"
              strokeWidth={2}
            />
          )}
        </svg>

        {positions.map((pos) => {
          const c = pickCoord(pos);
          const sc = project(c.lng, c.lat);
          if (sc.x < -40 || sc.x > viewSize.w + 40 || sc.y < -40 || sc.y > viewSize.h + 40)
            return null;
          return (
            <button
              key={pos.device_id}
              type="button"
              title={`${pos.device_name} (${c.lng.toFixed(5)}, ${c.lat.toFixed(5)})`}
              onClick={() => {
                setSelectedDev(pos.device_id);
                setCenter({ lng: c.lng, lat: c.lat });
              }}
              style={{
                position: "absolute",
                left: sc.x,
                top: sc.y,
                transform: "translate(-50%, -100%)",
                display: "flex",
                flexDirection: "column",
                alignItems: "center",
                background: "transparent",
                border: "none",
                cursor: "pointer",
              }}
            >
              <span
                className="px-2 py-0.5 rounded text-[11px] font-medium whitespace-nowrap"
                style={{
                  background: "var(--card)",
                  border: "1px solid var(--border)",
                  color: "var(--foreground)",
                }}
              >
                {pos.device_name}
              </span>
              <MapPin
                size={22}
                color={pos.status === "online" ? "var(--success)" : "var(--danger)"}
                fill={
                  pos.status === "online"
                    ? "var(--success-soft)"
                    : "var(--danger-soft)"
                }
              />
            </button>
          );
        })}

        <div className="absolute right-3 top-3 flex flex-col gap-1">
          <Button
            size="sm"
            variant="outline"
            aria-label="放大"
            onClick={() => setZoom((z) => Math.min(20, z + 1))}
          >
            <Plus size={14} />
          </Button>
          <Button
            size="sm"
            variant="outline"
            aria-label="缩小"
            onClick={() => setZoom((z) => Math.max(1, z - 1))}
          >
            <Minus size={14} />
          </Button>
          <Button
            size="sm"
            variant="outline"
            aria-label="回到中心"
            onClick={() => {
              setCenter({ lng: cfg.center_lng, lat: cfg.center_lat });
              setZoom(cfg.zoom);
            }}
          >
            <Compass size={14} />
          </Button>
        </div>

        <div
          className="absolute left-3 bottom-3 px-2.5 py-1 rounded text-xs mono"
          style={{
            background: "var(--card)",
            border: "1px solid var(--border)",
            color: "var(--muted-foreground)",
          }}
        >
          {coordSys.toUpperCase()} · Z{zoom} · {center.lng.toFixed(5)},{" "}
          {center.lat.toFixed(5)}
          {!cfg.tile_url ? " · 网格底图（未配置离线瓦片）" : ""}
        </div>
      </div>

      {track.length > 0 && (
        <div className="flex flex-wrap items-center gap-3 px-4 py-2 text-xs">
          <Button
            size="sm"
            variant="outline"
            onClick={() => setPlaying((p) => !p)}
          >
            {playing ? <Pause size={13} /> : <Play size={13} />}
            {playing ? "暂停回放" : "播放轨迹"}
          </Button>
          <input
            type="range"
            min={0}
            max={Math.max(0, track.length - 1)}
            value={trackIdx}
            onChange={(e) => setTrackIdx(Number(e.target.value))}
            className="flex-1 min-w-40"
            aria-label="轨迹进度"
          />
          <span className="mono">
            {trackIdx + 1} / {track.length} ·{" "}
            {track[trackIdx]?.recorded_at || "—"} ·{" "}
            {track[trackIdx]?.speed?.toFixed(1) ?? "0.0"} km/h
          </span>
        </div>
      )}

      <footer>
        已定位设备 {positions.length} 台（在线{" "}
        {positions.filter((p) => p.status === "online").length} 台）
        {!positions.length && "（设备通过 SIP MobilePosition 上报后自动显示）"}
      </footer>

      <dialog ref={cfgDialog} aria-label="离线瓦片地图配置">
        <form onSubmit={saveConfig}>
          <div className="row">
            <h1>离线瓦片地图配置</h1>
            <button
              type="button"
              aria-label="关闭"
              onClick={() => cfgDialog.current?.close()}
            >
              <X />
            </button>
          </div>
          <label>
            内网瓦片地址模板（支持 {"{z}/{x}/{y}"}，留空使用网格底图）
            <Input
              maxLength={512}
              value={dTile}
              onChange={(e) => setDTile(e.target.value)}
              placeholder="/tiles/{z}/{x}/{y}.png 或 http://10.0.0.10/tiles/{z}/{x}/{y}.png"
            />
          </label>
          <label>
            默认坐标系
            <Select
              className="policy w-full"
              value={dCoord}
              onChange={(e) => setDCoord(e.target.value as "wgs84" | "gcj02")}
            >
              <option value="gcj02">GCJ-02（国测局火星坐标）</option>
              <option value="wgs84">WGS-84（原始 GPS 坐标）</option>
            </Select>
          </label>
          <div className="grid grid-cols-3 gap-2">
            <label>
              中心经度
              <Input
                type="number"
                step="0.0001"
                value={dLng}
                onChange={(e) => setDLng(e.target.value)}
              />
            </label>
            <label>
              中心纬度
              <Input
                type="number"
                step="0.0001"
                value={dLat}
                onChange={(e) => setDLat(e.target.value)}
              />
            </label>
            <label>
              默认层级
              <Input
                type="number"
                min={1}
                max={20}
                value={dZoom}
                onChange={(e) => setDZoom(e.target.value)}
              />
            </label>
          </div>
          <Button className="mt-6 w-full">保存地图配置</Button>
        </form>
      </dialog>
    </section>
  );
}
