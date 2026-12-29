import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Cctv,
  Download,
  HardDrive,
  Pause,
  Play,
  RefreshCw,
  Search,
  Square,
  Trash2,
  XCircle,
} from "lucide-react";
import type { Channel } from "./catalog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { PaginationBar } from "@/components/ui/primitives";
import { StorageOperations, type StorageInfo } from "./storage-operations";
import { S3StorageSettings } from "./s3-storage";

import { Select } from "@/components/ui/select";
type DeviceLite = { id: string; name: string; status: string };

type SourceTab = "device" | "cloud" | "plans" | "s3" | "operations";

type RecordItem = {
  device_id: string;
  name: string;
  file_path: string;
  start_time: string;
  end_time: string;
  start_epoch: number;
  end_epoch: number;
  rec_type: string;
  file_size: number;
};

type CloudRecordRow = {
  id: string;
  channel_id: string;
  channel_name: string;
  stream_id: string;
  file_name: string;
  file_size: number;
  start_time: number;
  duration: number;
  storage_kind: string;
  storage_id?: string;
  object_key?: string;
  archive_status?: string;
  record_tag?: string;
  created: string;
};

type RecordPlanRow = {
  channel_id: string;
  channel_name: string;
  enabled: boolean;
  profile: "main" | "sub";
  window_start: string;
  window_end: string;
  retention_days: number;
  max_bytes: number;
  recording: boolean;
  updated: string;
};

type DownloadTask = {
  id: string;
  channel_id: string;
  channel_name: string;
  start_time: string;
  end_time: string;
  speed: number;
  status: string;
  progress: number;
  file_size: number;
  created_by: string;
  error: string;
  created: string;
};

function toLocalInput(d: Date) {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(
    d.getHours(),
  )}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

function normalizeIso(raw: string) {
  if (!raw) return "";
  return raw.length === 16 ? raw + ":00" : raw;
}

function fmtSize(bytes: number) {
  if (!bytes || bytes <= 0) return "—";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024)
    return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function fmtDur(secs: number) {
  if (secs <= 0) return "—";
  const h = Math.floor(secs / 3600);
  const m = Math.floor((secs % 3600) / 60);
  const s = secs % 60;
  return h > 0
    ? `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`
    : `${m}:${String(s).padStart(2, "0")}`;
}

function fmtEpoch(epoch: number) {
  if (!epoch) return "—";
  return new Date(epoch * 1000).toLocaleString("zh-CN", { hour12: false });
}

function fmtTick(epoch: number, wallUtc = false) {
  if (!epoch) return "—";
  const d = new Date(epoch * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  if (wallUtc) {
    return `${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(
      d.getUTCHours(),
    )}:${pad(d.getUTCMinutes())}`;
  }
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(
    d.getHours(),
  )}:${pad(d.getMinutes())}`;
}

function parseInputEpoch(raw: string, wallUtc = false) {
  const iso = normalizeIso(raw);
  const ms = Date.parse(wallUtc && !iso.endsWith("Z") ? iso + "Z" : iso);
  return Number.isNaN(ms) ? 0 : Math.floor(ms / 1000);
}

const dlStatusLabel: Record<string, string> = {
  starting: "准备中",
  downloading: "下载中",
  completed: "已完成",
  cancelled: "已取消",
  failed: "失败",
};

export type RecordJumpTarget = {
  operations?: boolean;
  channelId: string;
  alarmTime?: string;
  recordId?: string;
  nonce: number;
};

type MultiTrackRow = {
  channel_id: string;
  channel_name: string;
  segments: {
    id: string;
    file_name: string;
    file_size: number;
    start_time: number;
    end_time: number;
    duration: number;
    storage_kind: string;
  }[];
};

export function Records({
  devices,
  channels,
  canManagePlans = false,
  jumpTarget = null,
}: {
  devices: DeviceLite[];
  channels: Channel[];
  canManagePlans?: boolean;
  jumpTarget?: RecordJumpTarget | null;
}) {
  const today = useMemo(() => {
    const start = new Date();
    start.setHours(0, 0, 0, 0);
    const end = new Date();
    end.setHours(23, 59, 59, 0);
    return { start: toLocalInput(start), end: toLocalInput(end) };
  }, []);

  const [sourceTab, setSourceTab] = useState<SourceTab>("device");
  const [q, setQ] = useState("");
  const [selectedId, setSelectedId] = useState(channels[0]?.id ?? "");
  const [startTime, setStartTime] = useState(today.start);
  const [endTime, setEndTime] = useState(today.end);
  const [items, setItems] = useState<RecordItem[] | null>(null);
  const [partial, setPartial] = useState(false);
  const [querying, setQuerying] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");

  // Cloud records & plans state
  const [cloudItems, setCloudItems] = useState<CloudRecordRow[]>([]);
  const [cloudTotal, setCloudTotal] = useState(0);
  const [cloudPage, setCloudPage] = useState(1);
  const [cloudPageSize, setCloudPageSize] = useState(25);
  const [cloudQ, setCloudQ] = useState("");
  const [cloudActiveId, setCloudActiveId] = useState("");
  const [storage, setStorage] = useState<StorageInfo | null>(null);
  const [plans, setPlans] = useState<RecordPlanRow[]>([]);
  const [planQ, setPlanQ] = useState("");
  const [planPage, setPlanPage] = useState(1);
  const [planPageSize, setPlanPageSize] = useState(25);
  const [segPage, setSegPage] = useState(1);
  const [segPageSize, setSegPageSize] = useState(25);
  const [planEnabled, setPlanEnabled] = useState(false);
  const [planProfile, setPlanProfile] = useState<"main" | "sub">("main");
  const [planStart, setPlanStart] = useState("00:00");
  const [planEnd, setPlanEnd] = useState("23:59");
  const [planDays, setPlanDays] = useState("7");
  const [planMaxMb, setPlanMaxMb] = useState("0");
  const [planBusy, setPlanBusy] = useState(false);

  // Device playback state
  const [lease, setLease] = useState("");
  const [pbRange, setPbRange] = useState<{ start: number; end: number } | null>(
    null,
  );
  const [playOffset, setPlayOffset] = useState(0);
  const [paused, setPaused] = useState(false);
  const [scale, setScale] = useState("1");
  const [keyframeOnly, setKeyframeOnly] = useState(false);
  const [pbHint, setPbHint] = useState("");
  const [pbProto, setPbProto] = useState("");
  const videoRef = useRef<HTMLVideoElement>(null);
  const leaseRef = useRef("");
  const chRef = useRef(selectedId);
  chRef.current = selectedId;

  // Downloads state
  const [dlSpeed, setDlSpeed] = useState("4");
  const [downloads, setDownloads] = useState<DownloadTask[]>([]);
  const [dlTotal, setDlTotal] = useState(0);
  const [dlPage, setDlPage] = useState(1);
  const [dlPageSize, setDlPageSize] = useState(25);
  const [dlBusy, setDlBusy] = useState(false);

  // Alarm jump anchor & multi-channel synchronized timeline state
  const [alarmAnchorEpoch, setAlarmAnchorEpoch] = useState<number | null>(null);
  const [compareIds, setCompareIds] = useState<string[]>([]);
  const [multiTracks, setMultiTracks] = useState<MultiTrackRow[]>([]);
  const [multiOpen, setMultiOpen] = useState(false);

  useEffect(() => {
    if (!jumpTarget) return;
    if (jumpTarget.operations) { setSourceTab("operations"); return; }
    if (jumpTarget.channelId) {
      setSelectedId(jumpTarget.channelId);
    }
    if (jumpTarget.alarmTime) {
      const normalized = jumpTarget.alarmTime.trim().replace(" ", "T");
      const parsed = Date.parse(normalized);
      if (!Number.isNaN(parsed)) {
        const anchorSec = Math.floor(parsed / 1000);
        setAlarmAnchorEpoch(anchorSec);
        setStartTime(toLocalInput(new Date((anchorSec - 300) * 1000)));
        setEndTime(toLocalInput(new Date((anchorSec + 600) * 1000)));
      }
    } else {
      setAlarmAnchorEpoch(null);
    }
    if (jumpTarget.recordId) {
      setSourceTab("cloud");
      setCloudActiveId(jumpTarget.recordId);
      setNotice(`已定位至告警关联云端录像（${jumpTarget.alarmTime || "自动选中"}）`);
    } else {
      setSourceTab("device");
      setNotice(`已定位至告警通道与时间窗（${jumpTarget.alarmTime || "当前时段"}），点击「检索录像」即可回放`);
    }
    setError("");
  }, [jumpTarget]);

  const loadMultiTimeline = useCallback(async () => {
    if (!multiOpen || compareIds.length === 0) {
      setMultiTracks([]);
      return;
    }
    const s = parseInputEpoch(startTime);
    const e = parseInputEpoch(endTime);
    try {
      const qs = new URLSearchParams({
        channel_ids: compareIds.join(","),
        start: String(s),
        end: String(e),
      });
      const r = await fetch(`/api/v1/cloud-records/timeline?${qs.toString()}`);
      if (r.ok) {
        const j = (await r.json()) as { tracks?: MultiTrackRow[] };
        setMultiTracks(j.tracks ?? []);
      }
    } catch {
      /* ignore */
    }
  }, [multiOpen, compareIds, startTime, endTime]);

  useEffect(() => {
    void loadMultiTimeline();
  }, [loadMultiTimeline]);

  useEffect(() => {
    if (!selectedId && channels.length) setSelectedId(channels[0].id);
  }, [channels, selectedId]);

  const devMap = useMemo(
    () => new Map(devices.map((d) => [d.id, d])),
    [devices],
  );
  const isChOnline = useCallback(
    (c: Channel) => {
      const isExt = ["proxy", "push", "jt808", "onvif", "vendor"].includes(
        c.source_type ?? "",
      );
      if (isExt) return c.status === "ON";
      return devMap.get(c.device)?.status === "online" && c.status !== "OFF";
    },
    [devMap],
  );
  const filteredChannels = channels.filter((c) =>
    (c.name + c.code + (c.device_name ?? "") + (devMap.get(c.device)?.name ?? ""))
      .toLowerCase()
      .includes(q.trim().toLowerCase()),
  );
  const onlineChannelCount = useMemo(
    () => channels.filter((c) => isChOnline(c)).length,
    [channels, isChOnline],
  );
  const activeChannel = channels.find((c) => c.id === selectedId) ?? null;

  const filteredPlans = useMemo(() => {
    const kw = planQ.trim().toLowerCase();
    if (!kw) return plans;
    return plans.filter((p) =>
      (p.channel_name + p.channel_id).toLowerCase().includes(kw),
    );
  }, [plans, planQ]);
  const pagedPlans = useMemo(
    () =>
      filteredPlans.slice(
        (planPage - 1) * planPageSize,
        planPage * planPageSize,
      ),
    [filteredPlans, planPage, planPageSize],
  );
  const pagedDeviceItems = useMemo(() => {
    if (!items) return null;
    return items.slice((segPage - 1) * segPageSize, segPage * segPageSize);
  }, [items, segPage, segPageSize]);

  const loadDownloads = useCallback(async () => {
    setDlBusy(true);
    try {
      const qs = new URLSearchParams({
        page: String(dlPage),
        page_size: String(dlPageSize),
      });
      const r = await fetch(`/api/v1/downloads?${qs.toString()}`);
      if (r.ok) {
        const data = (await r.json()) as
          | DownloadTask[]
          | { items: DownloadTask[]; total: number };
        if (Array.isArray(data)) {
          setDownloads(data);
          setDlTotal(data.length);
        } else {
          setDownloads(data.items);
          setDlTotal(data.total);
        }
      }
    } catch {
      /* ignore */
    } finally {
      setDlBusy(false);
    }
  }, [dlPage, dlPageSize]);

  const [storageError, setStorageError] = useState(false);
  const [storageUpdated, setStorageUpdated] = useState(0);
  const [storageBusy, setStorageBusy] = useState(false);
  const storageRequest = useRef(false);
  const loadStorage = useCallback(async () => {
    if (storageRequest.current) return;
    storageRequest.current = true;
    setStorageBusy(true);
    try {
      const r = await fetch("/api/v1/cloud-records/storage", {signal: AbortSignal.timeout(10000)});
      if (!r.ok) throw Error();
      setStorage((await r.json()) as StorageInfo);
      setStorageUpdated(Date.now());
      setStorageError(false);
    } catch {
      setStorageError(true);
    } finally {
      storageRequest.current = false;
      setStorageBusy(false);
    }
  }, []);

  useEffect(() => {
    if (sourceTab !== "operations") return;
    const refresh = () => { if (!document.hidden) void loadStorage(); };
    refresh();
    document.addEventListener("visibilitychange",refresh);
    const timer = window.setInterval(refresh,30000);
    return () => {
      document.removeEventListener("visibilitychange",refresh);
      window.clearInterval(timer);
    };
  },[loadStorage,sourceTab]);

  const loadCloudRecords = useCallback(async () => {
    if (!selectedId) {
      setCloudItems([]);
      setCloudTotal(0);
      return;
    }
    setQuerying(true);
    setError("");
    try {
      const params = new URLSearchParams({
        channel_id: selectedId,
        page: String(cloudPage),
        page_size: String(cloudPageSize),
      });
      const s = parseInputEpoch(startTime);
      const e = parseInputEpoch(endTime);
      if (s > 0) params.set("start", String(s));
      if (e > 0) params.set("end", String(e));
      if (cloudQ.trim()) params.set("q", cloudQ.trim());
      const r = await fetch(`/api/v1/cloud-records?${params.toString()}`);
      if (!r.ok) {
        if (r.status === 401) location.reload();
        throw Error(
          r.status === 403 ? "无权限查看此通道云端录像" : "加载云端录像失败",
        );
      }
      const raw = (await r.json()) as
        | CloudRecordRow[]
        | { items: CloudRecordRow[]; total: number };
      const list = Array.isArray(raw) ? raw : raw.items;
      const tot = Array.isArray(raw) ? raw.length : raw.total;
      setCloudItems(list);
      setCloudTotal(tot);
      setNotice(
        tot === 0
          ? "所选时间段暂无云端录像文件。"
          : `共检索到 ${tot} 个云端 MP4 录像文件。`,
      );
      await loadStorage();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setQuerying(false);
    }
  }, [selectedId, startTime, endTime, cloudPage, cloudPageSize, cloudQ, loadStorage]);

  const loadPlans = useCallback(async () => {
    try {
      const r = await fetch("/api/v1/record-plans");
      if (r.ok) {
        const list = (await r.json()) as RecordPlanRow[];
        setPlans(list);
        const cur = list.find((p) => p.channel_id === selectedId);
        if (cur) {
          setPlanEnabled(cur.enabled);
          setPlanProfile(cur.profile);
          setPlanStart(cur.window_start);
          setPlanEnd(cur.window_end);
          setPlanDays(String(cur.retention_days));
          setPlanMaxMb(
            cur.max_bytes > 0
              ? String(Math.round(cur.max_bytes / 1024 / 1024))
              : "0",
          );
        } else {
          setPlanEnabled(false);
          setPlanProfile("main");
          setPlanStart("00:00");
          setPlanEnd("23:59");
          setPlanDays("7");
          setPlanMaxMb("0");
        }
      }
    } catch {
      /* ignore */
    }
  }, [selectedId]);

  useEffect(() => {
    void loadDownloads();
    void loadStorage();
    const t = window.setInterval(() => {
      if (!document.hidden) void loadDownloads();
    }, 6000);
    return () => window.clearInterval(t);
  }, [loadDownloads, loadStorage]);

  useEffect(() => {
    if (sourceTab === "cloud") void loadCloudRecords();
    if (sourceTab === "plans") {
      void loadPlans();
      void loadStorage();
    }
  }, [sourceTab, selectedId, loadCloudRecords, loadPlans, loadStorage]);

  const stopPlayback = useCallback(async (quiet = false) => {
    const curLease = leaseRef.current;
    const curCh = chRef.current;
    leaseRef.current = "";
    setLease("");
    setPbRange(null);
    setPlayOffset(0);
    setPaused(false);
    setPbProto("");
    setCloudActiveId("");
    if (videoRef.current) {
      videoRef.current.removeAttribute("src");
      videoRef.current.load();
    }
    if (curLease && curCh) {
      await fetch(`/api/v1/channels/${curCh}/playback/stop`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ lease: curLease }),
        keepalive: true,
      }).catch(() => {});
    }
    if (!quiet) setPbHint("已停止回放并释放设备会话。");
  }, []);

  useEffect(() => {
    return () => {
      if (leaseRef.current) void stopPlayback(true);
    };
  }, [stopPlayback]);

  // Poll device playback renew & attach WS-FLV player once ready.
  useEffect(() => {
    if (!lease || !selectedId) return;
    let active = true;
    let timer = 0;
    let player:
      | ReturnType<typeof import("mpegts.js").default.createPlayer>
      | undefined;

    async function poll() {
      try {
        const r = await fetch(`/api/v1/channels/${selectedId}/playback/renew`, {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: JSON.stringify({ lease }),
        });
        if (!r.ok) {
          if (active) {
            setPbHint("回放租约已结束。");
            leaseRef.current = "";
            setLease("");
          }
          return;
        }
        const st = (await r.json()) as {
          state: string;
          url: string | null;
          paused: boolean;
          scale: number;
        };
        if (!active) return;
        setPaused(st.paused);
        setScale(String(st.scale));
        if (st.state === "ready" && st.url && !player && videoRef.current) {
          setPbProto("WS-FLV");
          setPbHint("");
          const { default: mpeg } = await import("mpegts.js");
          if (!active || !videoRef.current) return;
          if (!mpeg.isSupported()) {
            setPbHint("当前浏览器不支持 MSE 播放。");
            return;
          }
          player = mpeg.createPlayer(
            { type: "flv", isLive: true, url: st.url },
            { enableStashBuffer: false },
          );
          player.on(mpeg.Events.ERROR, () => {
            if (active) setPbHint("回放流中断，可点击片段重试。");
          });
          player.attachMediaElement(videoRef.current);
          player.load();
          await videoRef.current.play().catch(() => {});
        } else if (st.state !== "starting" && st.state !== "ready") {
          setPbHint("设备未响应回放请求或媒体超时。");
          leaseRef.current = "";
          setLease("");
          return;
        }
        if (active) timer = window.setTimeout(poll, player ? 8000 : 600);
      } catch {
        if (active) setPbHint("续租失败，请检查网络连接。");
      }
    }
    void poll();
    return () => {
      active = false;
      window.clearTimeout(timer);
      player?.destroy();
    };
  }, [lease, selectedId]);

  async function queryDeviceRecords() {
    if (!selectedId) {
      setError("请先在左侧选择通道。");
      return;
    }
    setQuerying(true);
    setError("");
    setNotice("");
    setPartial(false);
    try {
      const r = await fetch(`/api/v1/channels/${selectedId}/records/query`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          start_time: normalizeIso(startTime),
          end_time: normalizeIso(endTime),
        }),
      });
      if (!r.ok) {
        if (r.status === 401) location.reload();
        throw Error(
          r.status === 409
            ? "设备当前不在线，无法检索录像。"
            : r.status === 400
              ? "请确认结束时间晚于开始时间。"
              : "录像检索失败。",
        );
      }
      const data = (await r.json()) as {
        items: RecordItem[];
        complete: boolean;
        partial: boolean;
      };
      setItems(data.items);
      setSegPage(1);
      setPartial(data.partial);
      setNotice(
        data.items.length === 0
          ? "所选时间段内无设备录像。"
          : data.partial
            ? `设备响应超时，已合并显示 ${data.items.length} 段录像。`
            : `共检索到 ${data.items.length} 段设备录像。`,
      );
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setQuerying(false);
    }
  }

  async function startPlayback(sTime: string, eTime: string) {
    if (!selectedId) return;
    await stopPlayback(true);
    setError("");
    setPbHint("正在向设备请求回放流…");
    try {
      const r = await fetch(`/api/v1/channels/${selectedId}/playback/start`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          start_time: normalizeIso(sTime),
          end_time: normalizeIso(eTime),
        }),
      });
      if (!r.ok) {
        throw Error(
          r.status === 409
            ? "设备不在线，无法发起回放。"
            : r.status === 503
              ? "媒体节点暂不可用。"
              : "发起回放失败。",
        );
      }
      const data = (await r.json()) as {
        lease: string;
        start_epoch: number;
        end_epoch: number;
      };
      leaseRef.current = data.lease;
      setLease(data.lease);
      setPbRange({ start: data.start_epoch, end: data.end_epoch });
      setPlayOffset(0);
      setPaused(false);
      setScale("1");
      setKeyframeOnly(false);
    } catch (e) {
      setPbHint("");
      setError((e as Error).message);
    }
  }

  async function playCloudRecord(rec: CloudRecordRow) {
    await stopPlayback(true);
    setError("");
    setPbHint("");
    if (rec.file_name.toLowerCase().endsWith(".flv")) {
      const msg =
        "该文件为历史 FLV 录像，浏览器原生不支持直接点播，请点击右侧「下载」保存到本地播放。";
      setPbHint(msg);
      setNotice(msg);
      return;
    }
    setCloudActiveId(rec.id);
    setPbProto("MP4 Range");
    if (videoRef.current) {
      videoRef.current.src = `/api/v1/cloud-records/${rec.id}/file`;
      void videoRef.current.play().catch(() => {});
    }
  }

  async function controlPlayback(
    action: "play" | "pause" | "scale" | "reverse" | "keyframe" | "seek",
    extra?: { scale?: number; offset_secs?: number },
  ) {
    if (!lease || !selectedId) return;
    try {
      const r = await fetch(`/api/v1/channels/${selectedId}/playback/control`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ lease, action, ...extra }),
      });
      if (!r.ok) throw Error("流控指令发送失败");
      if (action === "pause") setPaused(true);
      if (action === "play") {
        setPaused(false);
        setKeyframeOnly(false);
      }
      if ((action === "scale" || action === "reverse") && extra?.scale) {
        setScale(String(extra.scale));
        setPaused(false);
        setKeyframeOnly(false);
      }
      if (action === "keyframe") {
        setScale(String(extra?.scale ?? 4));
        setPaused(false);
        setKeyframeOnly(true);
      }
      if (action === "seek" && typeof extra?.offset_secs === "number") {
        setPlayOffset(extra.offset_secs);
        setPaused(false);
        setPbHint(`已定位至 +${fmtDur(extra.offset_secs)}`);
      }
    } catch (e) {
      setError((e as Error).message);
    }
  }

  async function startDownload(sTime: string, eTime: string, size = 0) {
    if (!selectedId) return;
    setError("");
    try {
      const r = await fetch(`/api/v1/channels/${selectedId}/downloads`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          start_time: normalizeIso(sTime),
          end_time: normalizeIso(eTime),
          speed: Number(dlSpeed),
          file_size: size,
        }),
      });
      if (!r.ok) {
        throw Error(
          r.status === 409
            ? "设备不在线，无法创建下载任务。"
            : "创建下载任务失败。",
        );
      }
      setNotice(`已创建 ${dlSpeed}x 倍速下载任务。`);
      await loadDownloads();
    } catch (e) {
      setError((e as Error).message);
    }
  }

  async function cancelDownload(taskId: string) {
    try {
      const r = await fetch(`/api/v1/downloads/${taskId}/cancel`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: "{}",
      });
      if (r.ok) {
        setNotice("已取消下载任务并回收设备会话。");
        await loadDownloads();
      }
    } catch {
      setError("取消下载任务失败。");
    }
  }

  async function savePlan(e: React.FormEvent) {
    e.preventDefault();
    if (!selectedId) return;
    setPlanBusy(true);
    setError("");
    setNotice("");
    try {
      const maxMb = Number(planMaxMb) || 0;
      const r = await fetch(`/api/v1/channels/${selectedId}/record-plan`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          enabled: planEnabled,
          profile: planProfile,
          window_start: planStart,
          window_end: planEnd,
          retention_days: Number(planDays),
          max_bytes: Math.max(0, Math.round(maxMb * 1024 * 1024)),
        }),
      });
      if (!r.ok) {
        throw Error(
          r.status === 403
            ? "没有配置录像计划的权限"
            : r.status === 400
              ? "请检查时间格式（HH:MM）和保留天数"
              : "保存录像计划失败",
        );
      }
      setNotice("已保存通道云端录像计划。");
      await loadPlans();
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setPlanBusy(false);
    }
  }

  async function triggerReconcile() {
    setPlanBusy(true);
    setError("");
    setNotice("");
    try {
      const r = await fetch("/api/v1/record-plans/reconcile", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: "{}",
      });
      if (!r.ok) throw Error("触发调度与清理失败（需要全局管理权限）");
      const res = (await r.json()) as {
        started: number;
        stopped: number;
        deleted: number;
        failed: number;
        cleanup_failed: number;
      };
      setNotice(
        `调度完成：启动 ${res.started} 路，停止 ${res.stopped} 路，清理 ${res.deleted} 个文件。调度失败 ${res.failed} 项，清理失败 ${res.cleanup_failed} 个。`,
      );
      await Promise.all([loadPlans(), loadStorage()]);
      if (sourceTab === "cloud") await loadCloudRecords();
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setPlanBusy(false);
    }
  }

  const isWallUtc = sourceTab === "device";
  const winStart = parseInputEpoch(startTime, isWallUtc);
  const winEnd = Math.max(winStart + 1, parseInputEpoch(endTime, isWallUtc));
  const winSpan = winEnd - winStart;

  function handleTimelineClick(e: React.MouseEvent<HTMLDivElement>) {
    const rect = e.currentTarget.getBoundingClientRect();
    const ratio = Math.max(
      0,
      Math.min(1, (e.clientX - rect.left) / rect.width),
    );
    const targetEpoch = Math.floor(winStart + ratio * winSpan);
    if (sourceTab === "cloud") {
      if (cloudItems.length) {
        const hit =
          cloudItems.find(
            (c) =>
              targetEpoch >= c.start_time &&
              targetEpoch <= c.start_time + Math.max(1, c.duration),
          ) ?? cloudItems[0];
        void playCloudRecord(hit);
      }
      return;
    }
    if (lease && pbRange) {
      const off = Math.max(0, targetEpoch - pbRange.start);
      void controlPlayback("seek", { offset_secs: off });
    } else if (items?.length) {
      const hit =
        items.find(
          (seg) =>
            targetEpoch >= seg.start_epoch && targetEpoch <= seg.end_epoch,
        ) ?? items[0];
      void startPlayback(hit.start_time, hit.end_time);
    }
  }

  return (
    <div className={`records-layout panel ${sourceTab === "operations" ? "ops-open" : ""}`}>
      <aside aria-label="回放通道">
        <label className="rec-search">
          <Search size={15} />
          <Input
            placeholder="搜索通道"
            aria-label="搜索回放通道"
            value={q}
            onChange={(e) => setQ(e.target.value)}
          />
        </label>
        <div className="side-list-meta">
          <span>
            在线 {onlineChannelCount} / {channels.length}
          </span>
          {q.trim() && <span>匹配 {filteredChannels.length} 路</span>}
        </div>
        {!filteredChannels.length && (
          <p className="rec-empty-side">暂无匹配通道</p>
        )}
        {filteredChannels.map((c) => {
          const dev = devMap.get(c.device);
          const online = isChOnline(c);
          const devLabel =
            c.device_name || dev?.name || c.source_type || c.device;
          return (
            <button
              key={c.id}
              type="button"
              title={`${c.name} · ${c.code}`}
              aria-pressed={selectedId === c.id}
              onClick={() => {
                if (c.id !== selectedId) {
                  void stopPlayback(true);
                  setSelectedId(c.id);
                  if (sourceTab === "plans") { setPlanQ(""); setPlanPage(1); }
                  setCloudPage(1);
                  setSegPage(1);
                  setItems(null);
                  setNotice("");
                  setError("");
                }
              }}
            >
              <Cctv size={15} />
              <span>
                {c.name}
                <small>
                  {devLabel} · {online ? "在线" : "离线"}
                </small>
              </span>
            </button>
          );
        })}
      </aside>

      <section className="records-main">
        <div className="rec-toolbar">
          <div className="rec-source-tabs" role="group" aria-label="录像来源">
            {(
              [
                ["device", "设备录像"],
                ["cloud", "云端录像"],
                ["plans", "录像计划"],
                ["operations", "存储运维"],
                ["s3", "存储与归档"],
              ] as const
            ).map(([k, label]) => (
              <button
                key={k}
                type="button"
                aria-pressed={sourceTab === k}
                onClick={() => {
                  setError("");
                  setNotice("");
                  setSourceTab(k);
                }}
              >
                {label}
              </button>
            ))}
          </div>

          {sourceTab !== "plans" && sourceTab !== "operations" && sourceTab !== "s3" && (
            <>
              <label className="rec-dt">
                开始
                <input
                  type="datetime-local"
                  step={1}
                  value={startTime}
                  onChange={(e) => setStartTime(e.target.value)}
                />
              </label>
              <label className="rec-dt">
                结束
                <input
                  type="datetime-local"
                  step={1}
                  value={endTime}
                  onChange={(e) => setEndTime(e.target.value)}
                />
              </label>
              <Button
                size="sm"
                disabled={querying || !selectedId}
                onClick={() =>
                  void (sourceTab === "device"
                    ? queryDeviceRecords()
                    : loadCloudRecords())
                }
              >
                <Search size={14} />
                {querying ? "检索中…" : "检索录像"}
              </Button>
            </>
          )}

          {sourceTab === "device" && (
            <div className="rec-dl-group">
              <Select
                className="policy"
                aria-label="下载倍速"
                value={dlSpeed}
                onChange={(e) => setDlSpeed(e.target.value)}
              >
                <option value="1">1x</option>
                <option value="2">2x</option>
                <option value="4">4x</option>
              </Select>
              <Button
                size="sm"
                variant="outline"
                disabled={!selectedId}
                onClick={() => void startDownload(startTime, endTime)}
              >
                <Download size={14} />
                下载时段
              </Button>
            </div>
          )}

          {sourceTab !== "device" && sourceTab !== "operations" && storage && (
            <div className="rec-storage-chip">
              <HardDrive size={14} />
              <span className="mono">
                {fmtSize(storage.total_bytes)} / {fmtSize(storage.watermark_bytes)} (
                {storage.usage_percent}%)
              </span>
              {storage.alert && (
                <span className="presence offline">
                  <AlertTriangle size={13} />
                  高水位
                </span>
              )}
              {canManagePlans && (
                <Button
                  size="sm"
                  variant="outline"
                  disabled={planBusy}
                  onClick={() => void triggerReconcile()}
                >
                  <Trash2 size={13} />
                  调度/清理
                </Button>
              )}
            </div>
          )}
        </div>

        {(error || notice) && (
          <p
            className={error ? "rec-err" : "rec-notice"}
            role={error ? "alert" : "status"}
          >
            {error || notice}
          </p>
        )}

        {sourceTab === "operations" ? (
          <StorageOperations data={storage} busy={storageBusy} error={storageError} updated={storageUpdated}
            refresh={loadStorage}
            openPlan={(id) => {
              setSelectedId(id);
              setPlanQ(id);
              setPlanPage(1);
              setSourceTab("plans");
            }}
          />
        ) : sourceTab === "s3" ? (
          <S3StorageSettings
            canManage={canManagePlans}
            onSynced={() => {
              void loadStorage();
              void loadCloudRecords();
            }}
          />
        ) : sourceTab === "plans" ? (
          <div className="rec-tables">
            {canManagePlans && (
              <div className="rec-box">
                <div className="rec-box-head">
                  <h3>
                    通道录像计划 · {activeChannel?.name ?? plans.find(p => p.channel_id === selectedId)?.channel_name ?? "请选择通道"}
                  </h3>
                </div>
                <form
                  className="plan-form"
                  onSubmit={(e) => void savePlan(e)}
                >
                  <label className="drawer-auto">
                    <input
                      type="checkbox"
                      checked={planEnabled}
                      onChange={(e) => setPlanEnabled(e.target.checked)}
                    />
                    启用云端录像
                  </label>
                  <label>
                    码流
                    <Select
                      className="policy"
                      value={planProfile}
                      onChange={(e) =>
                        setPlanProfile(e.target.value as "main" | "sub")
                      }
                    >
                      <option value="main">主码流</option>
                      <option value="sub">子码流</option>
                    </Select>
                  </label>
                  <label>
                    开始 (HH:MM)
                    <Input
                      pattern="[0-9]{2}:[0-9]{2}"
                      value={planStart}
                      onChange={(e) => setPlanStart(e.target.value)}
                    />
                  </label>
                  <label>
                    结束 (HH:MM)
                    <Input
                      pattern="[0-9]{2}:[0-9]{2}"
                      value={planEnd}
                      onChange={(e) => setPlanEnd(e.target.value)}
                    />
                  </label>
                  <label>
                    保留天数
                    <Input
                      type="number"
                      min={1}
                      max={3650}
                      value={planDays}
                      onChange={(e) => setPlanDays(e.target.value)}
                    />
                  </label>
                  <label>
                    空间上限 (MB, 0=不限)
                    <Input
                      type="number"
                      min={0}
                      value={planMaxMb}
                      onChange={(e) => setPlanMaxMb(e.target.value)}
                    />
                  </label>
                  <Button
                    size="sm"
                    type="submit"
                    disabled={planBusy || !selectedId}
                  >
                    {planBusy ? "保存中…" : "保存计划"}
                  </Button>
                </form>
              </div>
            )}

            <div className="rec-box">
              <div className="rec-box-head">
                <h3>已配置录像计划 ({filteredPlans.length})</h3>
                <div className="flex items-center gap-2 ml-auto">
                  <div className="search-box">
                    <Search size={14} />
                    <Input
                      aria-label="搜索录像计划通道"
                      value={planQ}
                      onChange={(e) => {
                        setPlanQ(e.target.value);
                        setPlanPage(1);
                      }}
                      placeholder="搜索通道名称或 ID"
                    />
                  </div>
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => void loadPlans()}
                  >
                    <RefreshCw size={13} />
                    刷新
                  </Button>
                </div>
              </div>
              <div className="scroll">
                <table>
                  <thead>
                    <tr>
                      <th>通道</th>
                      <th>启用</th>
                      <th>码流</th>
                      <th>时间段</th>
                      <th className="num">保留天数</th>
                      <th className="num">空间上限</th>
                      <th>当前状态</th>
                    </tr>
                  </thead>
                  <tbody>
                    {pagedPlans.length === 0 ? (
                      <tr>
                        <td colSpan={7} className="rec-empty-cell">
                          {planQ ? "未找到匹配的录像计划" : "暂无已配置的云端录像计划"}
                        </td>
                      </tr>
                    ) : (
                      pagedPlans.map((p) => (
                        <tr key={p.channel_id}>
                          <td>{p.channel_name || p.channel_id}</td>
                          <td>{p.enabled ? "已启用" : "停用"}</td>
                          <td>{p.profile === "sub" ? "子流" : "主流"}</td>
                          <td className="mono">
                            {p.window_start}–{p.window_end}
                          </td>
                          <td className="num">{p.retention_days} 天</td>
                          <td className="num">
                            {p.max_bytes > 0 ? fmtSize(p.max_bytes) : "不限"}
                          </td>
                          <td>
                            <span
                              className={
                                "presence " + (p.recording ? "online" : "")
                              }
                            >
                              {p.recording ? "录制中" : "待机"}
                            </span>
                          </td>
                        </tr>
                      ))
                    )}
                  </tbody>
                </table>
              </div>
              <PaginationBar
                asFooter={false}
                total={filteredPlans.length}
                unit="条计划"
                page={planPage}
                pageSize={planPageSize}
                onPageChange={setPlanPage}
                onPageSizeChange={(sz) => {
                  setPlanPageSize(sz);
                  setPlanPage(1);
                }}
              />
            </div>
          </div>
        ) : (
          <>
            <div className="rec-stage">
              <video
                ref={videoRef}
                playsInline
                muted={sourceTab === "device"}
                controls={sourceTab === "cloud" && Boolean(cloudActiveId)}
              />
              {pbProto && (
                <span className="protocol">
                  {pbProto}
                  {sourceTab === "device"
                    ? ` · ${Number(scale) < 0 ? `倒放 ${scale}x` : `${scale}x`}${keyframeOnly ? " · 关键帧" : ""}${paused ? " · 已暂停" : ""}`
                    : ""}
                </span>
              )}
              {!lease && !cloudActiveId && !pbHint && (
                <div className="live-hint">
                  {activeChannel
                    ? `已选「${activeChannel.name}」，请检索并点击录像片段或时间轴回放`
                    : "请先在左侧选择通道"}
                </div>
              )}
              {pbHint && (
                <div className="live-hint" role="status">
                  {pbHint}
                </div>
              )}
            </div>

            {sourceTab === "device" && (
              <div className="rec-controls">
                <Button
                  size="sm"
                  variant="outline"
                  disabled={!lease}
                  onClick={() =>
                    void controlPlayback(paused ? "play" : "pause")
                  }
                >
                  {paused ? <Play size={14} /> : <Pause size={14} />}
                  {paused ? "继续" : "暂停"}
                </Button>
                <Select
                  className="policy"
                  aria-label="回放倍速"
                  disabled={!lease}
                  value={scale}
                  onChange={(e) =>
                    void controlPlayback("scale", {
                      scale: Number(e.target.value),
                    })
                  }
                >
                  <option value="-4">-4.0x 倒放</option>
                  <option value="-2">-2.0x 倒放</option>
                  <option value="-1">-1.0x 倒放</option>
                  <option value="0.5">0.5x</option>
                  <option value="1">1.0x</option>
                  <option value="2">2.0x</option>
                  <option value="4">4.0x</option>
                </Select>
                <Button
                  size="sm"
                  variant={Number(scale) < 0 ? "default" : "outline"}
                  disabled={!lease}
                  onClick={() =>
                    void controlPlayback(
                      Number(scale) < 0 ? "scale" : "reverse",
                      { scale: Number(scale) < 0 ? 1 : -1 },
                    )
                  }
                >
                  {Number(scale) < 0 ? "恢复正放" : "倒放 -1x"}
                </Button>
                <Button
                  size="sm"
                  variant={keyframeOnly ? "default" : "outline"}
                  disabled={!lease}
                  onClick={() =>
                    void controlPlayback(
                      keyframeOnly ? "scale" : "keyframe",
                      { scale: keyframeOnly ? 1 : 4 },
                    )
                  }
                >
                  {keyframeOnly ? "退出抽帧" : "关键帧抽帧"}
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={!lease}
                  onClick={() => void stopPlayback()}
                >
                  <Square size={14} />
                  停止回放
                </Button>
                <span className="mono rec-pos">
                  {pbRange ? `偏移 +${fmtDur(playOffset)}` : "未播放"}
                </span>
              </div>
            )}

            <div className="rec-timeline-wrap">
              <div
                className="rec-timeline"
                role="slider"
                aria-label="录像时间轴（点击定位）"
                aria-valuemin={winStart}
                aria-valuemax={winEnd}
                aria-valuenow={pbRange ? pbRange.start + playOffset : winStart}
                tabIndex={0}
                onClick={handleTimelineClick}
              >
                {sourceTab === "device"
                  ? (items ?? []).map((seg, i) => {
                      const left = Math.max(
                        0,
                        Math.min(
                          100,
                          ((seg.start_epoch - winStart) / winSpan) * 100,
                        ),
                      );
                      const right = Math.max(
                        left,
                        Math.min(
                          100,
                          ((seg.end_epoch - winStart) / winSpan) * 100,
                        ),
                      );
                      return (
                        <div
                          key={`${seg.start_time}-${i}`}
                          className="rec-seg"
                          style={{
                            left: `${left}%`,
                            width: `${Math.max(0.6, right - left)}%`,
                          }}
                          title={`${seg.start_time} ~ ${seg.end_time} (${fmtSize(
                            seg.file_size,
                          )})`}
                        />
                      );
                    })
                  : cloudItems.map((seg) => {
                      const left = Math.max(
                        0,
                        Math.min(
                          100,
                          ((seg.start_time - winStart) / winSpan) * 100,
                        ),
                      );
                      const right = Math.max(
                        left,
                        Math.min(
                          100,
                          ((seg.start_time + Math.max(1, seg.duration) - winStart) /
                            winSpan) *
                            100,
                        ),
                      );
                      return (
                        <div
                          key={seg.id}
                          className="rec-seg"
                          style={{
                            left: `${left}%`,
                            width: `${Math.max(0.6, right - left)}%`,
                          }}
                          title={`${seg.file_name} (${fmtSize(seg.file_size)})`}
                        />
                      );
                    })}
                {alarmAnchorEpoch !== null &&
                  alarmAnchorEpoch >= winStart &&
                  alarmAnchorEpoch <= winEnd && (
                    <div
                      className="rec-needle"
                      style={{
                        left: `${((alarmAnchorEpoch - winStart) / winSpan) * 100}%`,
                        background: "var(--destructive)",
                        width: 3,
                      }}
                      title={`告警发生时间：${fmtEpoch(alarmAnchorEpoch)}`}
                    />
                  )}
                {sourceTab === "device" && pbRange && (
                  <div
                    className="rec-needle"
                    style={{
                      left: `${Math.max(
                        0,
                        Math.min(
                          100,
                          ((pbRange.start + playOffset - winStart) / winSpan) *
                            100,
                        ),
                      )}%`,
                    }}
                  />
                )}
              </div>
              <div className="rec-ticks mono">
                {[0, 0.25, 0.5, 0.75, 1].map((p) => (
                  <span key={p}>
                    {fmtTick(Math.floor(winStart + p * winSpan), isWallUtc)}
                  </span>
                ))}
              </div>

              <div className="mt-2 pt-2 border-t flex flex-wrap items-center gap-2 text-xs">
                <Button
                  type="button"
                  size="sm"
                  variant={multiOpen ? "default" : "outline"}
                  onClick={() => {
                    const next = !multiOpen;
                    setMultiOpen(next);
                    if (next && compareIds.length === 0) {
                      setCompareIds(channels.slice(0, 4).map((c) => c.id));
                    }
                  }}
                >
                  {multiOpen ? "收起多路时间轴" : "多路时间轴对比（最多 4 路）"}
                </Button>
                {multiOpen &&
                  channels.slice(0, 8).map((c) => {
                    const active = compareIds.includes(c.id);
                    return (
                      <button
                        key={c.id}
                        type="button"
                        className="session-tag"
                        style={{
                          cursor: "pointer",
                          border: active
                            ? "1px solid var(--primary)"
                            : "1px solid var(--border)",
                          opacity: active ? 1 : 0.65,
                        }}
                        onClick={() => {
                          setCompareIds((prev) =>
                            prev.includes(c.id)
                              ? prev.filter((x) => x !== c.id)
                              : prev.length < 4
                                ? [...prev, c.id]
                                : prev,
                          );
                        }}
                      >
                        {c.name}
                      </button>
                    );
                  })}
              </div>

              {multiOpen && (
                <div className="mt-2 flex flex-col gap-1.5">
                  {multiTracks.length === 0 ? (
                    <span className="text-xs text-muted-foreground">
                      所选通道在当前时间窗暂无多路云端录像片段。
                    </span>
                  ) : (
                    multiTracks.map((tr) => (
                      <div
                        key={tr.channel_id}
                        className="grid items-center gap-2"
                        style={{ gridTemplateColumns: "120px minmax(0, 1fr)" }}
                      >
                        <button
                          type="button"
                          className="text-left text-xs truncate hover:underline"
                          title={`切换到 ${tr.channel_name}`}
                          onClick={() => {
                            setSelectedId(tr.channel_id);
                            setSourceTab("cloud");
                          }}
                        >
                          {tr.channel_name}
                        </button>
                        <div className="rec-timeline" style={{ height: 18 }}>
                          {tr.segments.map((seg) => {
                            const left = Math.max(
                              0,
                              Math.min(
                                100,
                                ((seg.start_time - winStart) / winSpan) * 100,
                              ),
                            );
                            const right = Math.max(
                              left,
                              Math.min(
                                100,
                                ((seg.end_time - winStart) / winSpan) * 100,
                              ),
                            );
                            return (
                              <div
                                key={seg.id}
                                className="rec-seg"
                                style={{
                                  left: `${left}%`,
                                  width: `${Math.max(0.8, right - left)}%`,
                                }}
                                title={`${tr.channel_name} · ${seg.file_name} (${fmtEpoch(seg.start_time)})`}
                                onClick={(ev) => {
                                  ev.stopPropagation();
                                  setSelectedId(tr.channel_id);
                                  setSourceTab("cloud");
                                  setCloudActiveId(seg.id);
                                }}
                              />
                            );
                          })}
                          {alarmAnchorEpoch !== null &&
                            alarmAnchorEpoch >= winStart &&
                            alarmAnchorEpoch <= winEnd && (
                              <div
                                className="rec-needle"
                                style={{
                                  left: `${((alarmAnchorEpoch - winStart) / winSpan) * 100}%`,
                                  background: "var(--destructive)",
                                }}
                              />
                            )}
                        </div>
                      </div>
                    ))
                  )}
                </div>
              )}
            </div>

            {sourceTab === "cloud" ? (
              <div className="rec-tables">
                <div className="rec-box">
                  <div className="rec-box-head">
                    <h3>云端录像文件 ({cloudTotal})</h3>
                    <div className="search-box ml-auto">
                      <Search size={14} />
                      <Input
                        aria-label="搜索云端录像文件名"
                        value={cloudQ}
                        onChange={(e) => {
                          setCloudQ(e.target.value);
                          setCloudPage(1);
                        }}
                        placeholder="搜索文件名或流标识"
                      />
                    </div>
                  </div>
                  <div className="scroll">
                    <table>
                      <thead>
                        <tr>
                          <th>文件名</th>
                          <th>开始时间</th>
                          <th className="num">时长</th>
                          <th className="num">大小</th>
                          <th>存储</th>
                          <th>操作</th>
                        </tr>
                      </thead>
                      <tbody>
                        {cloudItems.length === 0 ? (
                          <tr>
                            <td colSpan={6} className="rec-empty-cell">
                              {cloudQ
                                ? "未找到匹配的云端 MP4 录像"
                                : "所选时间段暂无云端 MP4 录像"}
                            </td>
                          </tr>
                        ) : (
                          cloudItems.map((seg) => (
                            <tr
                              key={seg.id}
                              className={
                                cloudActiveId === seg.id
                                  ? "row-selected"
                                  : undefined
                              }
                            >
                              <td className="mono">
                                <div>{seg.file_name}</div>
                                {seg.record_tag && (
                                  <div className="text-[11px] text-[var(--muted-foreground)]">
                                    标签: {seg.record_tag}
                                  </div>
                                )}
                              </td>
                              <td className="mono">{fmtEpoch(seg.start_time)}</td>
                              <td className="num">{fmtDur(seg.duration)}</td>
                              <td className="num">{fmtSize(seg.file_size)}</td>
                              <td>
                                <span
                                  className="session-tag"
                                  title={seg.object_key || undefined}
                                >
                                  {seg.storage_kind === "s3"
                                    ? `S3 · ${seg.storage_id || "default"}`
                                    : seg.archive_status === "pending"
                                      ? "本地 · 待归档"
                                      : seg.archive_status === "failed"
                                        ? "本地 · 归档失败"
                                        : "本地存储"}
                                </span>
                              </td>
                              <td>
                                <div className="ov-row-actions">
                                  <Button
                                    size="sm"
                                    variant="outline"
                                    onClick={() => void playCloudRecord(seg)}
                                  >
                                    <Play size={13} />
                                    播放
                                  </Button>
                                  <a
                                    className="rec-dl-link"
                                    href={`/api/v1/cloud-records/${seg.id}/file?download=1`}
                                  >
                                    <Download size={13} />
                                    下载
                                  </a>
                                </div>
                              </td>
                            </tr>
                          ))
                        )}
                      </tbody>
                    </table>
                  </div>
                  <PaginationBar
                    asFooter={false}
                    total={cloudTotal}
                    unit="个云端录像"
                    page={cloudPage}
                    pageSize={cloudPageSize}
                    onPageChange={setCloudPage}
                    onPageSizeChange={(sz) => {
                      setCloudPageSize(sz);
                      setCloudPage(1);
                    }}
                  />
                </div>
              </div>
            ) : (
              <div className="rec-tables">
                <div className="rec-box">
                  <div className="rec-box-head">
                    <h3>
                      录像片段 {items ? `(${items.length})` : ""}
                      {partial && <span className="session-tag">部分结果</span>}
                    </h3>
                  </div>
                  <div className="scroll">
                    <table>
                      <thead>
                        <tr>
                          <th>开始时间</th>
                          <th>结束时间</th>
                          <th className="num">时长</th>
                          <th className="num">大小</th>
                          <th>类型</th>
                          <th>操作</th>
                        </tr>
                      </thead>
                      <tbody>
                        {!items ? (
                          <tr>
                            <td colSpan={6} className="rec-empty-cell">
                              选择时间范围后点击「检索录像」
                            </td>
                          </tr>
                        ) : items.length === 0 ? (
                          <tr>
                            <td colSpan={6} className="rec-empty-cell">
                              所选时间段无设备录像
                            </td>
                          </tr>
                        ) : (
                          (pagedDeviceItems ?? []).map((seg, i) => (
                            <tr key={`${seg.file_path}-${i}`}>
                              <td className="mono">{seg.start_time}</td>
                              <td className="mono">{seg.end_time}</td>
                              <td className="num">
                                {fmtDur(
                                  Math.max(0, seg.end_epoch - seg.start_epoch),
                                )}
                              </td>
                              <td className="num">{fmtSize(seg.file_size)}</td>
                              <td>{seg.rec_type || "all"}</td>
                              <td>
                                <div className="ov-row-actions">
                                  <Button
                                    size="sm"
                                    variant="outline"
                                    onClick={() =>
                                      void startPlayback(
                                        seg.start_time,
                                        seg.end_time,
                                      )
                                    }
                                  >
                                    <Play size={13} />
                                    播放
                                  </Button>
                                  <Button
                                    size="sm"
                                    variant="outline"
                                    onClick={() =>
                                      void startDownload(
                                        seg.start_time,
                                        seg.end_time,
                                        seg.file_size,
                                      )
                                    }
                                  >
                                    <Download size={13} />
                                    下载
                                  </Button>
                                </div>
                              </td>
                            </tr>
                          ))
                        )}
                      </tbody>
                    </table>
                  </div>
                  {items && items.length > 0 && (
                    <PaginationBar
                      asFooter={false}
                      total={items.length}
                      unit="段录像"
                      page={segPage}
                      pageSize={segPageSize}
                      onPageChange={setSegPage}
                      onPageSizeChange={(sz) => {
                        setSegPageSize(sz);
                        setSegPage(1);
                      }}
                    />
                  )}
                </div>

                <div className="rec-box">
                  <div className="rec-box-head">
                    <h3>下载任务 ({dlTotal})</h3>
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={dlBusy}
                      onClick={() => void loadDownloads()}
                    >
                      <RefreshCw size={13} />
                      刷新
                    </Button>
                  </div>
                  <div className="scroll">
                    <table>
                      <thead>
                        <tr>
                          <th>通道</th>
                          <th>时间段</th>
                          <th className="num">倍速</th>
                          <th>状态</th>
                          <th className="num">进度</th>
                          <th>创建人</th>
                          <th>操作</th>
                        </tr>
                      </thead>
                      <tbody>
                        {downloads.length === 0 ? (
                          <tr>
                            <td colSpan={7} className="rec-empty-cell">
                              暂无录像下载任务
                            </td>
                          </tr>
                        ) : (
                          downloads.map((d) => (
                            <tr key={d.id}>
                              <td>{d.channel_name || d.channel_id}</td>
                              <td className="mono">
                                {d.start_time} ~ {d.end_time}
                              </td>
                              <td className="num">{d.speed}x</td>
                              <td>{dlStatusLabel[d.status] ?? d.status}</td>
                              <td className="num">{Math.round(d.progress)}%</td>
                              <td>{d.created_by}</td>
                              <td>
                                <Button
                                  size="sm"
                                  variant="outline"
                                  disabled={d.status !== "downloading"}
                                  onClick={() => void cancelDownload(d.id)}
                                >
                                  <XCircle size={13} />
                                  取消
                                </Button>
                              </td>
                            </tr>
                          ))
                        )}
                      </tbody>
                    </table>
                  </div>
                  <PaginationBar
                    asFooter={false}
                    total={dlTotal}
                    unit="个下载任务"
                    page={dlPage}
                    pageSize={dlPageSize}
                    onPageChange={setDlPage}
                    onPageSizeChange={(sz) => {
                      setDlPageSize(sz);
                      setDlPage(1);
                    }}
                  />
                </div>
              </div>
            )}
          </>
        )}
      </section>
    </div>
  );
}
