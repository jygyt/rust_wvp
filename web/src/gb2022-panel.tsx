import { useCallback, useEffect, useState } from "react";
import { Camera, Crosshair, RefreshCw, Save } from "lucide-react";
import { Button } from "@/components/ui/button";

import { Select } from "@/components/ui/select";
type ChannelLite = {
  id: string;
  device: string;
  code: string;
  name: string;
};

type EncodeStream = {
  codec: string;
  width: number;
  height: number;
  fps: number;
  bitrate_kbps: number;
  gop: number;
  bitrate_mode: string;
};

type OsdItem = { text: string; pos_x: number; pos_y: number; enabled: boolean };
type MaskArea = { x: number; y: number; width: number; height: number };

type Gb2022Config = {
  channel_id: string;
  gb_version: string;
  ptz_type: number;
  resolution: string;
  encode?: { main?: EncodeStream; sub?: EncodeStream };
  osd?: { show_time?: boolean; time_pos_x?: number; time_pos_y?: number; items?: OsdItem[] };
  mask?: { enabled?: boolean; areas?: MaskArea[] };
  flip_mode?: string;
  ptz_position?: { pan: number; tilt: number; zoom: number } | null;
  last_snapshot_url?: string;
  last_snapshot_at?: string | null;
};

const DEFAULT_MAIN: EncodeStream = {
  codec: "H.264",
  width: 1920,
  height: 1080,
  fps: 25,
  bitrate_kbps: 4096,
  gop: 25,
  bitrate_mode: "CBR",
};

const DEFAULT_SUB: EncodeStream = {
  codec: "H.264",
  width: 640,
  height: 360,
  fps: 15,
  bitrate_kbps: 512,
  gop: 15,
  bitrate_mode: "VBR",
};

export function Gb2022Panel({
  deviceId,
  online,
  canAdd,
}: {
  deviceId: string;
  online: boolean;
  canAdd: boolean;
}) {
  const [channels, setChannels] = useState<ChannelLite[]>([]);
  const [chId, setChId] = useState("");
  const [cfg, setCfg] = useState<Gb2022Config | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState("");
  const [msg, setMsg] = useState("");
  const [err, setErr] = useState("");

  const [mainEnc, setMainEnc] = useState<EncodeStream>(DEFAULT_MAIN);
  const [subEnc, setSubEnc] = useState<EncodeStream>(DEFAULT_SUB);
  const [showTime, setShowTime] = useState(true);
  const [osdText, setOsdText] = useState("");
  const [osdX, setOsdX] = useState(40);
  const [osdY, setOsdY] = useState(40);
  const [maskOn, setMaskOn] = useState(false);
  const [maskArea, setMaskArea] = useState<MaskArea>({
    x: 10,
    y: 10,
    width: 120,
    height: 80,
  });
  const [flip, setFlip] = useState("none");
  const [ptzMode, setPtzMode] = useState<"absolute" | "relative">("absolute");
  const [pan, setPan] = useState(0);
  const [tilt, setTilt] = useState(0);
  const [zoom, setZoom] = useState(1);
  const [snapNum, setSnapNum] = useState(1);
  const [snapInterval, setSnapInterval] = useState(1);
  const [snapUrl, setSnapUrl] = useState("");

  const loadChannels = useCallback(async () => {
    try {
      const res = await fetch("/api/v1/channels?device_id=" + encodeURIComponent(deviceId));
      if (!res.ok) return;
      const list = (await res.json()) as ChannelLite[];
      const mine = list.filter((c) => c.device === deviceId);
      setChannels(mine);
      setChId((prev) =>
        mine.some((c) => c.id === prev) ? prev : mine[0]?.id ?? "",
      );
    } catch {
      /* ignore transient fetch error */
    }
  }, [deviceId]);

  const loadConfig = useCallback(async (id: string) => {
    if (!id) {
      setCfg(null);
      return;
    }
    setLoading(true);
    setErr("");
    try {
      const res = await fetch(`/api/v1/channels/${id}/gb2022`);
      if (!res.ok) throw Error(res.status === 403 ? "无权限读取通道 2022 配置" : "读取 2022 配置失败");
      const data = (await res.json()) as Gb2022Config;
      setCfg(data);
      if (data.encode?.main) setMainEnc(data.encode.main);
      else setMainEnc(DEFAULT_MAIN);
      if (data.encode?.sub) setSubEnc(data.encode.sub);
      else setSubEnc(DEFAULT_SUB);
      setShowTime(Boolean(data.osd?.show_time ?? true));
      const firstOsd = data.osd?.items?.[0];
      setOsdText(firstOsd?.text ?? "");
      setOsdX(firstOsd?.pos_x ?? 40);
      setOsdY(firstOsd?.pos_y ?? 40);
      setMaskOn(Boolean(data.mask?.enabled));
      if (data.mask?.areas?.[0]) setMaskArea(data.mask.areas[0]);
      setFlip(data.flip_mode || "none");
      if (data.ptz_position) {
        setPan(data.ptz_position.pan);
        setTilt(data.ptz_position.tilt);
        setZoom(data.ptz_position.zoom);
      }
      setSnapUrl(data.last_snapshot_url || "");
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadChannels();
  }, [loadChannels]);

  useEffect(() => {
    if (chId) void loadConfig(chId);
  }, [chId, loadConfig]);

  async function post(sub: string, body: unknown, okText: string) {
    if (!chId) return;
    setBusy(sub);
    setMsg("");
    setErr("");
    try {
      const res = await fetch(`/api/v1/channels/${chId}/gb2022/${sub}`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      if (!res.ok) {
        throw Error(
          res.status === 409
            ? "设备离线，无法下发 2022 指令"
            : res.status === 403
              ? "当前账号无操作权限"
              : res.status === 400
                ? "参数范围不符合规范"
                : "指令下发失败",
        );
      }
      setMsg(okText);
      setTimeout(() => void loadConfig(chId), 400);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy("");
    }
  }

  return (
    <details className="drawer-gb2022">
      <summary>
        <span>国标 2022 高级配置</span>
        <small className="mono">
          {cfg?.gb_version === "2022" ? "GB/T 28181-2022" : "兼容 2016/2022"}
        </small>
      </summary>
      <div className="gb2022-body">
        {channels.length === 0 ? (
          <div className="empty drawer-empty">该设备暂无通道，请先同步目录后再配置。</div>
        ) : (
          <>
            <div className="gb2022-toolbar">
              <label>
                目标通道
                <Select
                  className="policy"
                  aria-label="选择 2022 配置通道"
                  value={chId}
                  onChange={(e) => setChId(e.target.value)}
                >
                  {channels.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.name} ({c.code})
                    </option>
                  ))}
                </Select>
              </label>
              {canAdd && (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  disabled={!online || busy === "query"}
                  onClick={() =>
                    void post("query", { kind: "all" }, "已下发全部 2022 参数回读请求。")
                  }
                >
                  <RefreshCw size={13} />
                  {busy === "query" ? "回读中…" : "回读设备参数"}
                </Button>
              )}
            </div>

            {loading && <div className="skeleton" style={{ height: 48 }} />}
            {err && (
              <p className="drawer-err" role="alert">
                {err}
              </p>
            )}
            {msg && (
              <p className="drawer-note" role="status">
                {msg}
              </p>
            )}

            {cfg && (
              <div className="gb2022-grid">
                <div className="gb2022-sec">
                  <h3>编码参数（主/子码流）</h3>
                  <div className="gb2022-row">
                    <span className="muted">主码流</span>
                    <Select
                      className="policy"
                      aria-label="主码流编码"
                      disabled={!canAdd}
                      value={mainEnc.codec}
                      onChange={(e) =>
                        setMainEnc({ ...mainEnc, codec: e.target.value })
                      }
                    >
                      <option value="H.264">H.264</option>
                      <option value="H.265">H.265</option>
                      <option value="SVAC">SVAC</option>
                    </Select>
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="主码流宽"
                      disabled={!canAdd}
                      value={mainEnc.width}
                      onChange={(e) =>
                        setMainEnc({ ...mainEnc, width: Number(e.target.value) })
                      }
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="主码流高"
                      disabled={!canAdd}
                      value={mainEnc.height}
                      onChange={(e) =>
                        setMainEnc({ ...mainEnc, height: Number(e.target.value) })
                      }
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="主码流帧率"
                      disabled={!canAdd}
                      value={mainEnc.fps}
                      onChange={(e) =>
                        setMainEnc({ ...mainEnc, fps: Number(e.target.value) })
                      }
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="主码流码率kbps"
                      disabled={!canAdd}
                      value={mainEnc.bitrate_kbps}
                      onChange={(e) =>
                        setMainEnc({
                          ...mainEnc,
                          bitrate_kbps: Number(e.target.value),
                        })
                      }
                    />
                  </div>
                  <div className="gb2022-row">
                    <span className="muted">子码流</span>
                    <Select
                      className="policy"
                      aria-label="子码流编码"
                      disabled={!canAdd}
                      value={subEnc.codec}
                      onChange={(e) =>
                        setSubEnc({ ...subEnc, codec: e.target.value })
                      }
                    >
                      <option value="H.264">H.264</option>
                      <option value="H.265">H.265</option>
                      <option value="SVAC">SVAC</option>
                    </Select>
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="子码流宽"
                      disabled={!canAdd}
                      value={subEnc.width}
                      onChange={(e) =>
                        setSubEnc({ ...subEnc, width: Number(e.target.value) })
                      }
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="子码流高"
                      disabled={!canAdd}
                      value={subEnc.height}
                      onChange={(e) =>
                        setSubEnc({ ...subEnc, height: Number(e.target.value) })
                      }
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="子码流帧率"
                      disabled={!canAdd}
                      value={subEnc.fps}
                      onChange={(e) =>
                        setSubEnc({ ...subEnc, fps: Number(e.target.value) })
                      }
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="子码流码率kbps"
                      disabled={!canAdd}
                      value={subEnc.bitrate_kbps}
                      onChange={(e) =>
                        setSubEnc({
                          ...subEnc,
                          bitrate_kbps: Number(e.target.value),
                        })
                      }
                    />
                  </div>
                  {canAdd && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={!online || busy === "encode"}
                      onClick={() =>
                        void post(
                          "encode",
                          { main: mainEnc, sub: subEnc },
                          "已下发主/子码流编码参数。",
                        )
                      }
                    >
                      <Save size={13} />
                      下发编码参数
                    </Button>
                  )}
                </div>

                <div className="gb2022-sec">
                  <h3>OSD 字符叠加与画面翻转</h3>
                  <div className="gb2022-row">
                    <label className="drawer-auto">
                      <input
                        type="checkbox"
                        disabled={!canAdd}
                        checked={showTime}
                        onChange={(e) => setShowTime(e.target.checked)}
                      />
                      显示时间
                    </label>
                    <input
                      className="policy"
                      maxLength={64}
                      placeholder="通道叠加文本"
                      disabled={!canAdd}
                      value={osdText}
                      onChange={(e) => setOsdText(e.target.value)}
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="OSD X"
                      disabled={!canAdd}
                      value={osdX}
                      onChange={(e) => setOsdX(Number(e.target.value))}
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="OSD Y"
                      disabled={!canAdd}
                      value={osdY}
                      onChange={(e) => setOsdY(Number(e.target.value))}
                    />
                    {canAdd && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        disabled={!online || busy === "osd"}
                        onClick={() =>
                          void post(
                            "osd",
                            {
                              show_time: showTime,
                              time_pos_x: 16,
                              time_pos_y: 16,
                              items: osdText.trim()
                                ? [
                                    {
                                      text: osdText.trim(),
                                      pos_x: osdX,
                                      pos_y: osdY,
                                      enabled: true,
                                    },
                                  ]
                                : [],
                            },
                            "已下发 OSD 叠加配置。",
                          )
                        }
                      >
                        保存 OSD
                      </Button>
                    )}
                  </div>
                  <div className="gb2022-row">
                    <label>
                      翻转
                      <Select
                        className="policy"
                        aria-label="画面翻转模式"
                        disabled={!canAdd}
                        value={flip}
                        onChange={(e) => setFlip(e.target.value)}
                      >
                        <option value="none">不翻转</option>
                        <option value="horizontal">水平镜像</option>
                        <option value="vertical">垂直翻转</option>
                        <option value="both">旋转 180°</option>
                      </Select>
                    </label>
                    {canAdd && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        disabled={!online || busy === "flip"}
                        onClick={() =>
                          void post("flip", { mode: flip }, "已下发画面翻转配置。")
                        }
                      >
                        应用翻转
                      </Button>
                    )}
                  </div>
                </div>

                <div className="gb2022-sec">
                  <h3>视频遮挡与抓拍上传</h3>
                  <div className="gb2022-row">
                    <label className="drawer-auto">
                      <input
                        type="checkbox"
                        disabled={!canAdd}
                        checked={maskOn}
                        onChange={(e) => setMaskOn(e.target.checked)}
                      />
                      启用遮挡
                    </label>
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="遮挡 X"
                      disabled={!canAdd}
                      value={maskArea.x}
                      onChange={(e) =>
                        setMaskArea({ ...maskArea, x: Number(e.target.value) })
                      }
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="遮挡 Y"
                      disabled={!canAdd}
                      value={maskArea.y}
                      onChange={(e) =>
                        setMaskArea({ ...maskArea, y: Number(e.target.value) })
                      }
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="遮挡宽"
                      disabled={!canAdd}
                      value={maskArea.width}
                      onChange={(e) =>
                        setMaskArea({
                          ...maskArea,
                          width: Number(e.target.value),
                        })
                      }
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      aria-label="遮挡高"
                      disabled={!canAdd}
                      value={maskArea.height}
                      onChange={(e) =>
                        setMaskArea({
                          ...maskArea,
                          height: Number(e.target.value),
                        })
                      }
                    />
                    {canAdd && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        disabled={!online || busy === "mask"}
                        onClick={() =>
                          void post(
                            "mask",
                            {
                              enabled: maskOn,
                              areas: maskOn ? [maskArea] : [],
                            },
                            "已下发视频遮挡区域配置。",
                          )
                        }
                      >
                        保存遮挡
                      </Button>
                    )}
                  </div>
                  <div className="gb2022-row">
                    <input
                      className="policy mono num"
                      type="number"
                      min={1}
                      max={10}
                      aria-label="抓拍张数"
                      value={snapNum}
                      onChange={(e) => setSnapNum(Number(e.target.value))}
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      min={1}
                      max={60}
                      aria-label="抓拍间隔秒"
                      value={snapInterval}
                      onChange={(e) => setSnapInterval(Number(e.target.value))}
                    />
                    <input
                      className="policy mono"
                      placeholder="上传 URL (http://...)"
                      value={snapUrl}
                      onChange={(e) => setSnapUrl(e.target.value)}
                    />
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={!online || busy === "snapshot"}
                      onClick={() =>
                        void post(
                          "snapshot",
                          {
                            snap_num: snapNum,
                            interval: snapInterval,
                            upload_url: snapUrl,
                            session_id: `wvp-${Date.now()}`,
                          },
                          "已下发设备抓拍上传指令。",
                        )
                      }
                    >
                      <Camera size={13} />
                      抓拍上传
                    </Button>
                  </div>
                </div>

                <div className="gb2022-sec">
                  <h3>精准 PTZ 定位</h3>
                  <div className="gb2022-row">
                    <Select
                      className="policy"
                      aria-label="精准定位模式"
                      value={ptzMode}
                      onChange={(e) =>
                        setPtzMode(e.target.value as "absolute" | "relative")
                      }
                    >
                      <option value="absolute">绝对定位</option>
                      <option value="relative">相对微调</option>
                    </Select>
                    <input
                      className="policy mono num"
                      type="number"
                      step="0.5"
                      aria-label="Pan 角度"
                      value={pan}
                      onChange={(e) => setPan(Number(e.target.value))}
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      step="0.5"
                      aria-label="Tilt 角度"
                      value={tilt}
                      onChange={(e) => setTilt(Number(e.target.value))}
                    />
                    <input
                      className="policy mono num"
                      type="number"
                      step="0.5"
                      aria-label="Zoom 倍数"
                      value={zoom}
                      onChange={(e) => setZoom(Number(e.target.value))}
                    />
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={!online || busy === "ptz-precise"}
                      onClick={() =>
                        void post(
                          "ptz-precise",
                          { mode: ptzMode, pan, tilt, zoom, speed: 64 },
                          "已下发精准 PTZ 定位指令。",
                        )
                      }
                    >
                      <Crosshair size={13} />
                      定位
                    </Button>
                  </div>
                </div>
              </div>
            )}
          </>
        )}
      </div>
    </details>
  );
}
