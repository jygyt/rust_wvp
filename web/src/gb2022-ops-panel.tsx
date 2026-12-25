import { useCallback, useEffect, useState } from "react";
import { HardDrive, RefreshCw, ShieldAlert, Upload } from "lucide-react";
import { Button } from "@/components/ui/button";

import { Select } from "@/components/ui/select";
import { confirmAction } from "@/components/ui/confirm-dialog";
type SdCard = {
  slot: number;
  status: string;
  total_mb: number;
  free_mb: number;
  format: string;
};

type OpsData = {
  device_id: string;
  smart_track?: { mode?: string; duration_secs?: number; target_id?: string };
  sd_cards?: SdCard[];
  upgrade?: { status: string; version: string; progress: number; message: string };
  device_record?: {
    enabled?: boolean;
    stream_type?: string;
    pre_record_secs?: number;
    retention_days?: number;
    schedule?: string;
  };
  device_alarm?: {
    enabled?: boolean;
    sensitivity?: number;
    motion_detect?: boolean;
    tamper_detect?: boolean;
    io_alarm?: boolean;
    interval_secs?: number;
  };
};

export function Gb2022OpsPanel({
  deviceId,
  online,
  canAdd,
}: {
  deviceId: string;
  online: boolean;
  canAdd: boolean;
}) {
  const [ops, setOps] = useState<OpsData | null>(null);
  const [busy, setBusy] = useState("");
  const [msg, setMsg] = useState("");
  const [err, setErr] = useState("");

  const [trackMode, setTrackMode] = useState("off");
  const [trackDur, setTrackDur] = useState(60);
  const [fwVer, setFwVer] = useState("");
  const [fwUrl, setFwUrl] = useState("");
  const [fwSum, setFwSum] = useState("");

  const [recEn, setRecEn] = useState(true);
  const [recStream, setRecStream] = useState("main");
  const [recPre, setRecPre] = useState(10);
  const [recDays, setRecDays] = useState(15);
  const [recSched, setRecSched] = useState("00:00-23:59");

  const [almEn, setAlmEn] = useState(true);
  const [almSens, setAlmSens] = useState(60);
  const [almMotion, setAlmMotion] = useState(true);
  const [almTamper, setAlmTamper] = useState(false);
  const [almIo, setAlmIo] = useState(false);
  const [almInt, setAlmInt] = useState(30);

  const load = useCallback(async () => {
    try {
      const res = await fetch(`/api/v1/devices/${deviceId}/gb2022-ops`);
      if (!res.ok) return;
      const d = (await res.json()) as OpsData;
      setOps(d);
      setTrackMode(d.smart_track?.mode || "off");
      setTrackDur(d.smart_track?.duration_secs ?? 60);
      if (d.device_record && typeof d.device_record.enabled === "boolean") {
        setRecEn(d.device_record.enabled);
        setRecStream(d.device_record.stream_type || "main");
        setRecPre(d.device_record.pre_record_secs ?? 10);
        setRecDays(d.device_record.retention_days ?? 15);
        setRecSched(d.device_record.schedule || "00:00-23:59");
      }
      if (d.device_alarm && typeof d.device_alarm.enabled === "boolean") {
        setAlmEn(d.device_alarm.enabled);
        setAlmSens(d.device_alarm.sensitivity ?? 60);
        setAlmMotion(Boolean(d.device_alarm.motion_detect));
        setAlmTamper(Boolean(d.device_alarm.tamper_detect));
        setAlmIo(Boolean(d.device_alarm.io_alarm));
        setAlmInt(d.device_alarm.interval_secs ?? 30);
      }
    } catch {
      /* ignore transient fetch errors */
    }
  }, [deviceId]);

  useEffect(() => {
    void load();
  }, [load]);

  async function post(sub: string, body: unknown, okText: string) {
    setBusy(sub);
    setMsg("");
    setErr("");
    try {
      const res = await fetch(`/api/v1/devices/${deviceId}/gb2022-ops/${sub}`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      if (!res.ok) {
        throw Error(
          res.status === 409
            ? "设备当前不在线"
            : res.status === 403
              ? "无运维配置权限"
              : res.status === 400
                ? "请检查输入参数格式与范围"
                : "运维指令下发失败",
        );
      }
      setMsg(okText);
      setTimeout(() => void load(), 350);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy("");
    }
  }

  const cards = ops?.sd_cards ?? [];
  const upg = ops?.upgrade;

  return (
    <details className="drawer-gb2022">
      <summary>
        <span>国标 2022 智能运维、存储卡与升级</span>
        <small className="mono">
          {upg && upg.status !== "idle"
            ? `升级: ${upg.status} (${upg.progress}%)`
            : `存储卡 ${cards.length}`}
        </small>
      </summary>
      <div className="gb2022-body">
        <div className="gb2022-toolbar">
          <small className="mono">
            升级状态：{upg?.status || "idle"}
            {upg?.version ? ` · ${upg.version}` : ""}
            {upg && upg.progress > 0 ? ` · ${upg.progress}%` : ""}
            {upg?.message ? ` (${upg.message})` : ""}
          </small>
          {canAdd && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={!online || busy === "query"}
              onClick={() =>
                void post(
                  "query",
                  { kind: "all" },
                  "已下发存储卡与设备录像/报警参数回读请求。",
                )
              }
            >
              <RefreshCw size={13} />
              回读运维状态
            </Button>
          )}
        </div>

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

        <div className="gb2022-grid">
          <div className="gb2022-sec">
            <h3>
              <HardDrive size={12} style={{ display: "inline", marginRight: 4 }} />
              设备存储卡状态与管理
            </h3>
            {cards.length === 0 ? (
              <div className="gb2022-row">
                <span className="muted">暂未回读到存储卡信息</span>
                {canAdd && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={!online || busy === "sd-manage"}
                    onClick={() => {
                      void (async () => {
                        if (
                          await confirmAction({
                            title: "格式化设备 1 号存储卡",
                            description: "存储卡内全部录像将被永久清空，此操作不可撤销。",
                            confirmText: "确认格式化",
                            destructive: true,
                          })
                        ) {
                          void post(
                            "sd-manage",
                            { slot: 1, action: "format" },
                            "已下发 1 号槽位格式化指令。",
                          );
                        }
                      })();
                    }}
                  >
                    格式化槽位 1
                  </Button>
                )}
              </div>
            ) : (
              cards.map((c) => (
                <div key={c.slot} className="gb2022-row">
                  <span className="mono">槽位 {c.slot}</span>
                  <span className="presence online">{c.status}</span>
                  <span className="mono num">
                    可用 {c.free_mb} / {c.total_mb} MB ({c.format || "—"})
                  </span>
                  {canAdd && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={!online || busy === "sd-manage"}
                      onClick={() => {
                        void (async () => {
                          if (
                            await confirmAction({
                              title: `格式化槽位 ${c.slot} 存储卡`,
                              description: "存储卡内录像将被永久清空，此操作不可撤销。",
                              confirmText: "确认格式化",
                              destructive: true,
                            })
                          ) {
                            void post(
                              "sd-manage",
                              { slot: c.slot, action: "format" },
                              `已下发槽位 ${c.slot} 格式化指令。`,
                            );
                          }
                        })();
                      }}
                    >
                      格式化
                    </Button>
                  )}
                </div>
              ))
            )}
          </div>

          {canAdd && (
            <div className="gb2022-sec">
              <h3>
                <Upload size={12} style={{ display: "inline", marginRight: 4 }} />
                远程固件升级（DeviceUpgrade）
              </h3>
              <div className="gb2022-row">
                <input
                  className="policy mono"
                  placeholder="目标版本号 (如 V5.8.2)"
                  value={fwVer}
                  onChange={(e) => setFwVer(e.target.value)}
                />
                <input
                  className="policy mono"
                  placeholder="固件包 URL (http/https)"
                  value={fwUrl}
                  onChange={(e) => setFwUrl(e.target.value)}
                />
                <input
                  className="policy mono"
                  placeholder="SHA256 校验值(可选)"
                  value={fwSum}
                  onChange={(e) => setFwSum(e.target.value)}
                />
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  disabled={!online || !fwVer.trim() || !fwUrl.trim() || busy === "upgrade"}
                  onClick={() => {
                    void (async () => {
                      if (
                        await confirmAction({
                          title: `下发固件 ${fwVer.trim()} 升级信令`,
                          description: "设备升级期间可能重启并短暂离线，请确认固件包来源可靠。",
                          confirmText: "确认升级",
                          destructive: true,
                        })
                      ) {
                        void post(
                          "upgrade",
                          {
                            firmware_version: fwVer.trim(),
                            url: fwUrl.trim(),
                            checksum: fwSum.trim(),
                            manufacturer: "",
                          },
                          "已排队发送 DeviceUpgrade 升级指令。",
                        );
                      }
                    })();
                  }}
                >
                  下发升级
                </Button>
              </div>
            </div>
          )}

          <div className="gb2022-sec">
            <h3>智能跟踪控制</h3>
            <div className="gb2022-row">
              <Select
                className="policy"
                aria-label="智能跟踪模式"
                value={trackMode}
                onChange={(e) => setTrackMode(e.target.value)}
              >
                <option value="off">关闭跟踪</option>
                <option value="auto">自动跟踪</option>
                <option value="manual">手动锁定跟踪</option>
              </Select>
              <input
                className="policy mono num"
                type="number"
                min={0}
                max={3600}
                aria-label="跟踪时长秒"
                value={trackDur}
                onChange={(e) => setTrackDur(Number(e.target.value))}
              />
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={!online || busy === "smart-track"}
                onClick={() =>
                  void post(
                    "smart-track",
                    { mode: trackMode, duration_secs: trackDur, target_id: "" },
                    "已下发智能跟踪控制指令。",
                  )
                }
              >
                应用跟踪
              </Button>
            </div>
          </div>

          <div className="gb2022-sec">
            <h3>设备端录像计划与报警参数</h3>
            <div className="gb2022-row">
              <label className="drawer-auto">
                <input
                  type="checkbox"
                  disabled={!canAdd}
                  checked={recEn}
                  onChange={(e) => setRecEn(e.target.checked)}
                />
                设备端录像
              </label>
              <Select
                className="policy"
                aria-label="设备端录像码流"
                disabled={!canAdd}
                value={recStream}
                onChange={(e) => setRecStream(e.target.value)}
              >
                <option value="main">主码流</option>
                <option value="sub">子码流</option>
              </Select>
              <input
                className="policy mono num"
                type="number"
                aria-label="预录秒"
                disabled={!canAdd}
                value={recPre}
                onChange={(e) => setRecPre(Number(e.target.value))}
              />
              <input
                className="policy mono num"
                type="number"
                aria-label="设备端保留天数"
                disabled={!canAdd}
                value={recDays}
                onChange={(e) => setRecDays(Number(e.target.value))}
              />
              <input
                className="policy mono"
                aria-label="设备端录像时段"
                disabled={!canAdd}
                value={recSched}
                onChange={(e) => setRecSched(e.target.value)}
              />
              {canAdd && (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  disabled={!online || busy === "record-config"}
                  onClick={() =>
                    void post(
                      "record-config",
                      {
                        enabled: recEn,
                        stream_type: recStream,
                        pre_record_secs: recPre,
                        retention_days: recDays,
                        schedule: recSched,
                      },
                      "已下发设备端录像计划配置。",
                    )
                  }
                >
                  保存录像计划
                </Button>
              )}
            </div>
            <div className="gb2022-row">
              <label className="drawer-auto">
                <input
                  type="checkbox"
                  disabled={!canAdd}
                  checked={almEn}
                  onChange={(e) => setAlmEn(e.target.checked)}
                />
                <ShieldAlert size={12} /> 报警启用
              </label>
              <input
                className="policy mono num"
                type="number"
                min={1}
                max={100}
                aria-label="灵敏度"
                disabled={!canAdd}
                value={almSens}
                onChange={(e) => setAlmSens(Number(e.target.value))}
              />
              <label className="drawer-auto">
                <input
                  type="checkbox"
                  disabled={!canAdd}
                  checked={almMotion}
                  onChange={(e) => setAlmMotion(e.target.checked)}
                />
                移动侦测
              </label>
              <label className="drawer-auto">
                <input
                  type="checkbox"
                  disabled={!canAdd}
                  checked={almTamper}
                  onChange={(e) => setAlmTamper(e.target.checked)}
                />
                遮挡报警
              </label>
              <label className="drawer-auto">
                <input
                  type="checkbox"
                  disabled={!canAdd}
                  checked={almIo}
                  onChange={(e) => setAlmIo(e.target.checked)}
                />
                IO 报警
              </label>
              <input
                className="policy mono num"
                type="number"
                min={0}
                max={3600}
                aria-label="报警间隔秒"
                disabled={!canAdd}
                value={almInt}
                onChange={(e) => setAlmInt(Number(e.target.value))}
              />
              {canAdd && (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  disabled={!online || busy === "alarm-config"}
                  onClick={() =>
                    void post(
                      "alarm-config",
                      {
                        enabled: almEn,
                        sensitivity: almSens,
                        motion_detect: almMotion,
                        tamper_detect: almTamper,
                        io_alarm: almIo,
                        interval_secs: almInt,
                      },
                      "已下发设备端报警参数配置。",
                    )
                  }
                >
                  保存报警参数
                </Button>
              )}
            </div>
          </div>
        </div>
      </div>
    </details>
  );
}
