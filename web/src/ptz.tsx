import { useCallback, useEffect, useRef, useState } from "react";
import {
  ArrowDown,
  ArrowDownLeft,
  ArrowDownRight,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  ArrowUpLeft,
  ArrowUpRight,
  Check,
  Edit3,
  Play,
  RefreshCw,
  Square,
  Trash2,
  X,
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

type PresetRow = {
  preset_id: number;
  name: string;
  updated: string;
};

export function Ptz({
  name,
  channel,
  lease,
}: {
  name: string;
  channel: string;
  lease: string;
}) {
  const [speed, setSpeed] = useState(64);
  const [msg, say] = useState("");
  const [busy, wait] = useState(false);
  const pending = useRef(false);

  // Presets state
  const [presets, setPresets] = useState<PresetRow[]>([]);
  const [presetNum, setPresetNum] = useState("1");
  const [presetName, setPresetName] = useState("");
  const [editingId, setEditingId] = useState<number | null>(null);
  const [editingName, setEditingName] = useState("");
  const [confirmDel, setConfirmDel] = useState<number | null>(null);

  // Cruise & HomePosition state
  const [cruiseGroup, setCruiseGroup] = useState("1");
  const [cruisePreset, setCruisePreset] = useState("1");
  const [cruiseSpeed, setCruiseSpeed] = useState("64");
  const [cruiseStay, setCruiseStay] = useState("10");
  const [homeEnabled, setHomeEnabled] = useState(true);
  const [homeReset, setHomeReset] = useState("60");
  const [homePreset, setHomePreset] = useState("1");

  const loadPresets = useCallback(async () => {
    if (!channel) {
      setPresets([]);
      return;
    }
    try {
      const r = await fetch(`/api/v1/channels/${channel}/presets`);
      if (r.ok) {
        setPresets((await r.json()) as PresetRow[]);
      }
    } catch {
      /* ignore transient fetch failure */
    }
  }, [channel]);

  useEffect(() => {
    setConfirmDel(null);
    setEditingId(null);
    void loadPresets();
  }, [channel, loadPresets]);

  async function postChannel(path: string, body: unknown, okText: string) {
    if (!channel) return false;
    try {
      const r = await fetch(`/api/v1/channels/${channel}/${path}`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify(body),
        signal: AbortSignal.timeout(4000),
      });
      if (r.ok) {
        say(okText);
        return true;
      }
      say(
        r.status === 403
          ? "当前角色无此通道云台权限"
          : r.status === 409
            ? "设备未在线，无法下发指令"
            : r.status === 400
              ? "请检查编号或参数范围"
              : "云台指令发送失败",
      );
      return false;
    } catch {
      say("控制请求超时或网络异常");
      return false;
    }
  }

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

  async function queryDevicePresets() {
    if (await postChannel("presets/query", {}, "已向设备发送预置位查询")) {
      setTimeout(() => void loadPresets(), 700);
    }
  }

  async function setPreset(e: React.FormEvent) {
    e.preventDefault();
    const pid = Number(presetNum);
    if (!Number.isInteger(pid) || pid < 1 || pid > 255) {
      say("预置位编号需为 1–255");
      return;
    }
    if (
      await postChannel(
        "presets",
        { action: "set", preset_id: pid, name: presetName.trim() || undefined },
        `已设置预置位 #${pid}`,
      )
    ) {
      setPresetName("");
      await loadPresets();
    }
  }

  async function renamePreset(pid: number) {
    const trimmed = editingName.trim();
    if (!trimmed) return;
    if (
      await postChannel(
        "presets",
        { action: "rename", preset_id: pid, name: trimmed },
        `已更新预置位 #${pid} 备注`,
      )
    ) {
      setEditingId(null);
      await loadPresets();
    }
  }

  async function deletePreset(pid: number) {
    if (
      await postChannel(
        "presets",
        { action: "delete", preset_id: pid },
        `已删除预置位 #${pid}`,
      )
    ) {
      setConfirmDel(null);
      await loadPresets();
    }
  }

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
            onClick={() => void send(dir)}
          >
            <Icon size={16} />
            {dir === "in" || dir === "out" ? label : ""}
          </Button>
        ))}
      </div>
      <label className="ptz-speed">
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
      <p className="ptz-status" role="status">
        {channel
          ? msg ||
            (lease
              ? "单击点动，350 毫秒后发送停止指令。"
              : "点动需画面就绪；预置位/巡航可直接下发。")
          : "请先选择监控通道。"}
      </p>

      <details className="ptz-section" open>
        <summary>
          预置位 <span className="mono">{presets.length}</span>
        </summary>
        <div className="ptz-sec-body">
          <div className="ptz-btn-row">
            <Button
              size="sm"
              variant="outline"
              disabled={!channel}
              onClick={() => void queryDevicePresets()}
            >
              <RefreshCw size={13} />
              查设备
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={!channel}
              onClick={() => void loadPresets()}
            >
              刷新
            </Button>
          </div>
          <form className="ptz-preset-form" onSubmit={(e) => void setPreset(e)}>
            <input
              type="number"
              min={1}
              max={255}
              value={presetNum}
              aria-label="预置位号"
              onChange={(e) => setPresetNum(e.target.value)}
            />
            <input
              type="text"
              maxLength={64}
              placeholder="备注名称"
              aria-label="预置位备注"
              value={presetName}
              onChange={(e) => setPresetName(e.target.value)}
            />
            <Button size="sm" variant="outline" type="submit" disabled={!channel}>
              设置
            </Button>
          </form>
          {presets.length === 0 ? (
            <small className="ptz-empty">暂无预置位记录，可先查询或设置。</small>
          ) : (
            <div className="ptz-preset-list">
              {presets.map((p) => (
                <div key={p.preset_id} className="ptz-preset-row">
                  <span className="mono ptz-pid">#{p.preset_id}</span>
                  {editingId === p.preset_id ? (
                    <>
                      <input
                        className="ptz-rename"
                        value={editingName}
                        maxLength={64}
                        aria-label="编辑预置位备注"
                        onChange={(e) => setEditingName(e.target.value)}
                      />
                      <button
                        type="button"
                        title="保存备注"
                        onClick={() => void renamePreset(p.preset_id)}
                      >
                        <Check size={14} />
                      </button>
                      <button
                        type="button"
                        title="取消"
                        onClick={() => setEditingId(null)}
                      >
                        <X size={14} />
                      </button>
                    </>
                  ) : confirmDel === p.preset_id ? (
                    <>
                      <span className="ptz-del-warn">确认删除？</span>
                      <button
                        type="button"
                        className="ptz-del-yes"
                        onClick={() => void deletePreset(p.preset_id)}
                      >
                        确认
                      </button>
                      <button
                        type="button"
                        onClick={() => setConfirmDel(null)}
                      >
                        取消
                      </button>
                    </>
                  ) : (
                    <>
                      <span className="ptz-pname" title={p.name}>
                        {p.name}
                      </span>
                      <button
                        type="button"
                        title="调用预置位"
                        onClick={() =>
                          void postChannel(
                            "presets",
                            { action: "call", preset_id: p.preset_id },
                            `已调用预置位 #${p.preset_id}`,
                          )
                        }
                      >
                        <Play size={13} />
                      </button>
                      <button
                        type="button"
                        title="重命名备注"
                        onClick={() => {
                          setEditingId(p.preset_id);
                          setEditingName(p.name);
                          setConfirmDel(null);
                        }}
                      >
                        <Edit3 size={13} />
                      </button>
                      <button
                        type="button"
                        title="删除预置位"
                        onClick={() => {
                          setConfirmDel(p.preset_id);
                          setEditingId(null);
                        }}
                      >
                        <Trash2 size={13} />
                      </button>
                    </>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      </details>

      <details className="ptz-section">
        <summary>巡航 / 看守位 / 辅助</summary>
        <div className="ptz-sec-body">
          <div className="ptz-subhead">巡航组</div>
          <div className="ptz-mini-grid">
            <label>
              组号
              <input
                type="number"
                min={0}
                max={255}
                value={cruiseGroup}
                onChange={(e) => setCruiseGroup(e.target.value)}
              />
            </label>
            <label>
              预置位
              <input
                type="number"
                min={1}
                max={255}
                value={cruisePreset}
                onChange={(e) => setCruisePreset(e.target.value)}
              />
            </label>
            <label>
              速度
              <input
                type="number"
                min={1}
                max={4095}
                value={cruiseSpeed}
                onChange={(e) => setCruiseSpeed(e.target.value)}
              />
            </label>
            <label>
              停留(s)
              <input
                type="number"
                min={1}
                max={4095}
                value={cruiseStay}
                onChange={(e) => setCruiseStay(e.target.value)}
              />
            </label>
          </div>
          <div className="ptz-btn-grid">
            <Button
              size="sm"
              variant="outline"
              disabled={!channel}
              onClick={() =>
                void postChannel(
                  "ptz/cruise",
                  {
                    action: "add",
                    group_id: Number(cruiseGroup),
                    preset_id: Number(cruisePreset),
                  },
                  "已添加巡航点",
                )
              }
            >
              加点
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={!channel}
              onClick={() =>
                void postChannel(
                  "ptz/cruise",
                  {
                    action: "delete",
                    group_id: Number(cruiseGroup),
                    preset_id: Number(cruisePreset),
                  },
                  "已删除巡航点",
                )
              }
            >
              删点
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={!channel}
              onClick={() =>
                void postChannel(
                  "ptz/cruise",
                  {
                    action: "speed",
                    group_id: Number(cruiseGroup),
                    speed: Number(cruiseSpeed),
                  },
                  "已设置巡航速度",
                )
              }
            >
              设速
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={!channel}
              onClick={() =>
                void postChannel(
                  "ptz/cruise",
                  {
                    action: "stay",
                    group_id: Number(cruiseGroup),
                    stay_secs: Number(cruiseStay),
                  },
                  "已设置停留时间",
                )
              }
            >
              停留
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={!channel}
              onClick={() =>
                void postChannel(
                  "ptz/cruise",
                  { action: "start", group_id: Number(cruiseGroup) },
                  "已启动巡航",
                )
              }
            >
              启动
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={!channel}
              onClick={() =>
                void postChannel(
                  "ptz/cruise",
                  { action: "stop", group_id: Number(cruiseGroup) },
                  "已停止巡航",
                )
              }
            >
              停止
            </Button>
          </div>

          <div className="ptz-subhead">看守位</div>
          <div className="ptz-mini-grid">
            <label>
              归位(s)
              <input
                type="number"
                min={1}
                max={3600}
                value={homeReset}
                onChange={(e) => setHomeReset(e.target.value)}
              />
            </label>
            <label>
              预置位
              <input
                type="number"
                min={1}
                max={255}
                value={homePreset}
                onChange={(e) => setHomePreset(e.target.value)}
              />
            </label>
          </div>
          <div className="ptz-home-row">
            <label className="drawer-auto">
              <input
                type="checkbox"
                checked={homeEnabled}
                onChange={(e) => setHomeEnabled(e.target.checked)}
              />
              启用看守位
            </label>
            <Button
              size="sm"
              variant="outline"
              disabled={!channel}
              onClick={() =>
                void postChannel(
                  "ptz/home",
                  {
                    enabled: homeEnabled,
                    reset_time: Number(homeReset),
                    preset_id: Number(homePreset),
                  },
                  homeEnabled ? "已下发看守位设置" : "已关闭看守位",
                )
              }
            >
              应用
            </Button>
          </div>

          <div className="ptz-subhead">聚焦 / 光圈 / 雨刷</div>
          <div className="ptz-btn-grid">
            {(
              [
                ["focus_near", "聚焦近"],
                ["focus_far", "聚焦远"],
                ["iris_in", "光圈大"],
                ["iris_out", "光圈小"],
                ["wiper_on", "雨刷开"],
                ["wiper_off", "雨刷关"],
              ] as const
            ).map(([action, label]) => (
              <Button
                key={action}
                size="sm"
                variant="outline"
                disabled={!channel}
                onClick={() =>
                  void postChannel(
                    "ptz/aux",
                    { action, speed, aux_id: 1 },
                    `已发送${label}指令`,
                  )
                }
              >
                {label}
              </Button>
            ))}
          </div>
        </div>
      </details>
    </aside>
  );
}
