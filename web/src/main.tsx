import "@fontsource/ibm-plex-sans/latin-500.css";
import "@fontsource/ibm-plex-mono/latin-400.css";
import "./style.css";
import { lazy, Suspense, useEffect, useState, useRef, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { useVisibleInterval } from "./lib/use-interval";
import { FirstFrameProvider } from "./lib/first-frame";
import { SipSettings } from "./sip-settings";
import { LiveSessions } from "./sessions";
import { ShareDialog } from "./shares";
import { SipLogsDrawer } from "./sip-logs-drawer";
import { Catalog, phases, type Channel } from "./catalog";
import { CommandPalette, type NavItem, type QuickAction } from "./command-palette";
import {
  Banner,
  EmptyState,
  PageHeader,
  PaginationBar,
  TableSkeleton,
} from "@/components/ui/primitives";

const OnvifDiscoverDialog = lazy(() =>
  import("./onvif-dialog").then((m) => ({ default: m.OnvifDiscoverDialog })),
);
const AccessControl = lazy(() =>
  import("./access-control").then((m) => ({ default: m.AccessControl })),
);
const Overview = lazy(() =>
  import("./overview").then((m) => ({ default: m.Overview })),
);
const AuditLogs = lazy(() =>
  import("./audit-logs").then((m) => ({ default: m.AuditLogs })),
);
const PublicShare = lazy(() =>
  import("./public-share").then((m) => ({ default: m.PublicShare })),
);
const VideoDiagnostic = lazy(() => import("./video-diagnostic"));
const Live = lazy(() => import("./live").then((m) => ({ default: m.Live })));
const Records = lazy(() =>
  import("./records").then((m) => ({ default: m.Records })),
);
const Streams = lazy(() =>
  import("./streams").then((m) => ({ default: m.Streams })),
);
const Alarms = lazy(() =>
  import("./alarms").then((m) => ({ default: m.Alarms })),
);
const OfflineMap = lazy(() =>
  import("./map").then((m) => ({ default: m.OfflineMap })),
);
const MediaNodes = lazy(() =>
  import("./media-nodes").then((m) => ({ default: m.MediaNodes })),
);
const Cascade = lazy(() =>
  import("./cascade").then((m) => ({ default: m.Cascade })),
);
const Jt808Panel = lazy(() =>
  import("./jt808").then((m) => ({ default: m.Jt808Panel })),
);
const OnvifPanel = lazy(() =>
  import("./onvif-dialog").then((m) => ({ default: m.OnvifPanel })),
);
const VendorSdkPanel = lazy(() =>
  import("./vendor").then((m) => ({ default: m.VendorSdkPanel })),
);
const SecurityPanel = lazy(() =>
  import("./security").then((m) => ({ default: m.SecurityPanel })),
);
const AiDrawer = lazy(() =>
  import("./ai-drawer").then((m) => ({ default: m.AiDrawer })),
);
const TaskCenter = lazy(() =>
  import("./tasks").then((m) => ({ default: m.TaskCenter })),
);

import {
  Scan,
  Video,
  Sun,
  Moon,
  Monitor,
  ArrowRight,
  Eye,
  EyeOff,
  Plus,
  LogOut,
  Search,
  Cctv,
  CircleCheck,
  CircleOff,
  Clock3,
  Settings2,
  X,
  Server,
  UserRound,
  LockKeyhole,
  Link2,
  Copy,
  Check,
  FileText,
  Bot,
  PanelLeft,
  Bell,
  HelpCircle,
  LayoutDashboard,
  MonitorPlay,
  History,
  MapPin,
  FolderTree,
  Radio,
  Network,
  ShieldCheck,
  KeyRound,
  Car,
  Cpu,
  Radar,
  Download,
  ChevronRight,
  Activity,
  Trash2,
  ListChecks,
  RefreshCw,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import {
  ConfirmDialogHost,
  confirmAction,
} from "@/components/ui/confirm-dialog";
import { useVirtualSlice } from "@/lib/use-virtual";

type Me = {
  user: string | null;
  setup: boolean;
  permissions?: string[];
  roles?: string[];
};

const statuses = {
  online: [CircleCheck, "在线"],
  offline: [CircleOff, "离线"],
  pending: [Clock3, "等待注册"],
  unconfigured: [Settings2, "未配置"],
} as const;

type Device = {
  id: string;
  name: string;
  created: string;
  transport: string | null;
  sync: keyof typeof phases;
  status: keyof typeof statuses;
  subscribed?: boolean;
  alarm_subscribed?: boolean;
  position_subscribed?: boolean;
  manufacturer?: string;
  model?: string;
  firmware?: string;
  max_channels?: number;
  device_status?: string;
  device_reason?: string;
  rtp_mode?: string;
  strict_ssrc?: boolean | null;
  network_zone?: string;
  gb35114_enabled?: boolean;
  sgcc_b_enabled?: boolean;
  info_updated?: string | null;
  status_updated?: string | null;
};

type NavDef = NavItem & {
  icon: typeof LayoutDashboard;
  subtitle: string;
};

function Status({ status }: { status: Device["status"] }) {
  const [Icon, label] = statuses[status] ?? statuses.unconfigured;
  return (
    <span className={"presence " + status}>
      <Icon size={13} />
      {label}
    </span>
  );
}

async function api<T>(path: string, data?: unknown): Promise<T> {
  const res = await fetch(
    "/api/v1/" + path,
    data
      ? {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: JSON.stringify(data),
        }
      : {},
  );
  if (!res.ok) {
    if (res.status === 401 && path !== "login") location.reload();
    throw Error(
      (
        {
          400: "请检查输入格式",
          401: "账户名或密码不正确",
          403:
            path === "login"
              ? "该账户已被禁用，请联系管理员"
              : "没有操作权限",
          409:
            path === "devices"
              ? "此国标编号已存在"
              : path.endsWith("/catalog")
                ? "设备未连接，请等待重新注册"
                : "管理员状态已改变，请刷新页面",
        } as Record<number, string>
      )[res.status] || "服务暂时不可用",
    );
  }
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

function Brand() {
  return (
    <div className="brand">
      <span>
        <Scan size={20} />
        <Video size={10} fill="currentColor" />
      </span>
      WVP <i />
      <em className="brand-sub not-italic">视频管理平台</em>
    </div>
  );
}

function Theme() {
  const [theme, set] = useState(localStorage.theme || "system");
  useEffect(() => {
    const query = matchMedia("(prefers-color-scheme: dark)");
    function apply() {
      document.documentElement.dataset.theme =
        theme === "system" ? (query.matches ? "dark" : "light") : theme;
    }
    apply();
    localStorage.theme = theme;
    query.addEventListener("change", apply);
    return () => query.removeEventListener("change", apply);
  }, [theme]);
  return (
    <div className="themes" role="group" aria-label="外观主题">
      {[Monitor, Sun, Moon].map((Icon, i) => {
        const value = ["system", "light", "dark"][i];
        const name = ["跟随系统", "浅色主题", "深色主题"][i];
        return (
          <button
            key={value}
            type="button"
            title={name}
            aria-label={name}
            aria-pressed={theme === value}
            onClick={() => set(value)}
          >
            <Icon size={14} />
          </button>
        );
      })}
    </div>
  );
}

function Blueprint() {
  return (
    <svg className="plan" viewBox="0 0 600 440" aria-hidden="true">
      <defs>
        <pattern id="grid" width="64" height="36" patternUnits="userSpaceOnUse">
          <path
            d="M0 0L64 36M64 0L0 36"
            stroke="#91c3ff"
            strokeOpacity=".16"
            fill="none"
          />
        </pattern>
      </defs>
      <rect y="36" width="600" height="404" fill="url(#grid)" />
      {[
        [92, 194, 58],
        [173, 143, 81],
        [277, 107, 43],
        [404, 145, 96],
        [497, 204, 62],
        [139, 288, 34],
        [384, 252, 52],
        [484, 310, 28],
        [250, 367, 24],
      ].map(([x, y, h], i) => (
        <g
          key={x}
          transform={"translate(" + x + " " + y + ")"}
          stroke="#78afff"
          strokeWidth=".9"
          strokeLinejoin="round"
        >
          <path d={"M-41 0v" + h + "l41 23 41 -23v-" + h} fill="#163266" />
          <path d={"M0 23v" + h + "l41 -23v-" + h} fill="#10254c" />
          <path d="M-41 0L0 -23 41 0 0 23Z" fill="#21498a" />
          {Array.from({ length: Math.floor(h / 11) }, (_, k) => (
            <path
              key={k}
              d={"M-34 " + (10 + k * 11) + "l28 16m12 0l28 -16"}
              strokeOpacity=".48"
              strokeDasharray="5 3"
            />
          ))}
          {[1, 4, 5].includes(i) && (
            <>
              <path d="M0 0V-40" strokeDasharray="2 2" stroke="#93c5fd" />
              <circle
                cy="-40"
                r="8"
                fill="#93c5fd"
                fillOpacity=".15"
                stroke="#93c5fd"
              />
              <circle cy="-40" r="2.5" fill="#e2edff" />
            </>
          )}
        </g>
      ))}
      <ellipse
        cx="294"
        cy="301"
        rx="84"
        ry="43"
        stroke="#93c5fd"
        strokeDasharray="5 5"
        fill="#3b82f6"
        fillOpacity=".1"
      />
      <g transform="translate(300 144)" stroke="#bfdbfe" strokeWidth="1.6">
        <path d="M-54 -12v25a54 27 0 0 0 108 0v-25" fill="#2554a3" />
        <ellipse cy="-12" rx="54" ry="26" fill="#4f83d1" />
        <path d="M-40 27a40 40 0 0 0 80 0q-40 21 -80 0" fill="#0d2247" />
        <circle cx="12" cy="51" r="10" fill="#1d4ed8" />
        <circle cx="12" cy="51" r="3.5" fill="#dbeafe" />
      </g>
    </svg>
  );
}

function Access({ setup }: { setup: boolean }) {
  const [show, toggle] = useState(false),
    [error, fail] = useState(""),
    [busy, setBusy] = useState(false);
  return (
    <main className="access">
      <section className="art">
        <Brand />
        <Blueprint />
        <footer>
          WVP / VIDEO MANAGEMENT PLATFORM <span>01</span>
        </footer>
      </section>
      <section className="entry">
        <header>
          <Brand />
          <Theme />
        </header>
        <form
          onSubmit={async (e) => {
            e.preventDefault();
            const data = new FormData(e.currentTarget);
            if (setup && data.get("password") !== data.get("repeat"))
              return fail("两次密码输入不一致");
            setBusy(true);
            try {
              const username = setup
                ? "admin"
                : String(data.get("username") || "admin").trim();
              await api("login", {
                username,
                password: data.get("password"),
                setup,
              });
              location.reload();
            } catch (err) {
              fail((err as Error).message);
              setBusy(false);
            }
          }}
        >
          <h1>{setup ? "初始化管理平台" : "登录管理平台"}</h1>
          <p>
            {setup
              ? "首次使用，请为本机管理员设置密码。"
              : "使用已授权账户访问视频管理平台。"}
          </p>
          <label>
            {setup ? "管理员账户" : "登录账户"}
            <div className="entry-field">
              <UserRound />
              <Input
                name="username"
                defaultValue="admin"
                readOnly={setup}
                required
                minLength={3}
                maxLength={32}
                pattern="[a-z0-9_-]{3,32}"
                autoComplete="username"
                placeholder="输入账户名，如 admin"
              />
            </div>
          </label>
          {(setup ? ["password", "repeat"] : ["password"]).map((name, i) => (
            <label key={name}>
              {i ? "确认密码" : setup ? "设置密码" : "密码"}
              <div className="entry-field">
                <LockKeyhole />
                <Input
                  name={name}
                  type={show ? "text" : "password"}
                  minLength={12}
                  maxLength={128}
                  required
                  autoComplete={setup ? "new-password" : "current-password"}
                  placeholder={
                    i
                      ? "再次输入密码"
                      : setup
                        ? "至少 12 个字符"
                        : "输入管理员密码"
                  }
                />
                {!i && (
                  <button
                    aria-label={show ? "隐藏密码" : "显示密码"}
                    title={show ? "隐藏密码" : "显示密码"}
                    type="button"
                    onClick={() => toggle(!show)}
                  >
                    {show ? <EyeOff size={15} /> : <Eye size={15} />}
                  </button>
                )}
              </div>
            </label>
          ))}
          {error && (
            <Banner variant="error" className="mt-4 mb-0">
              {error}
            </Banner>
          )}
          <Button disabled={busy} className="w-full mt-6 h-10">
            {busy ? "请稍候…" : setup ? "创建管理员" : "登录"}
            <ArrowRight size={15} />
          </Button>
        </form>
        <footer>WVP Rust · v0.1.0</footer>
      </section>
    </main>
  );
}

const VALID_TABS = new Set([
  "overview",
  "live",
  "records",
  "devices",
  "catalog",
  "streams",
  "alarms",
  "map",
  "media",
  "cascade",
  "tasks",
  "access",
  "audit",
  "security",
]);

function tabFromPath(): string {
  const seg = window.location.pathname.replace(/^\/+|\/+$/g, "").split("/")[0];
  return VALID_TABS.has(seg) ? seg : "overview";
}

function Devices({
  user,
  permissions,
}: {
  user: string;
  permissions: string[];
}) {
  const canAdd = permissions.includes("device:add");
  const canPlay = permissions.includes("live:play");
  const canPtz = permissions.includes("ptz:control");
  const canSip = permissions.includes("sip:configure");
  const canUsers = permissions.includes("user:manage");
  const [tab, setTab] = useState(tabFromPath),
    [sidebarOpen, setSidebarOpen] = useState(
      () =>
        localStorage.getItem("wvp.sidebar") !== "0" &&
        !matchMedia("(max-width:1024px)").matches,
    ),
    [cmdkOpen, setCmdkOpen] = useState(false),
    [helpOpen, setHelpOpen] = useState(false),
    [sipOpen, setSipOpen] = useState(false),
    [sipSignal, setSipSignal] = useState(0),
    [sessionsSignal, setSessionsSignal] = useState(0),
    [liveAlarm, setLiveAlarm] = useState<{
      id: string;
      device_id: string;
      channel_id: string;
      description: string;
      alarm_time: string;
    } | null>(null),
    [deviceProto, setDeviceProto] = useState<
      "gb28181" | "jt808" | "onvif" | "vendor"
    >("gb28181"),
    [onvifOpen, setOnvifOpen] = useState(false),
    [onvifRev, setOnvifRev] = useState(0),
    [aiOpen, setAiOpen] = useState(false),
    [initial, choose] = useState<Channel | null>(null),
    [recordJump, setRecordJump] = useState<{
      channelId: string;
      alarmTime?: string;
      recordId?: string;
      nonce: number;
    } | null>(null),
    [testId, setTestId] = useState<string | null>(null),
    [diagDeviceId, setDiagDeviceId] = useState<string | null>(null),
    needChannels =
      cmdkOpen ||
      tab === "streams" ||
      tab === "cascade" ||
      (tab === "devices" && deviceProto !== "gb28181") ||
      tab === "live" ||
      tab === "records" ||
      tab === "access",
    [channels, setChannels] = useState<Channel[]>([]),
    [feedback, notice] = useState(""),
    [feedbackKind, setFeedbackKind] = useState<"success" | "error">("success"),
    [statusFilter, setStatusFilter] = useState("all"),
    [selectedDeviceIdx, setSelectedDeviceIdx] = useState(0),
    [selectedIds, setSelectedIds] = useState<Set<string>>(() => new Set()),
    [batchZone, setBatchZone] = useState("lan"),
    [batchRtp, setBatchRtp] = useState("udp"),
    [batchBusy, setBatchBusy] = useState(false),
    [copiedId, setCopiedId] = useState(""),
    [shareOpen, setShareOpen] = useState(false),
    [shareChannelId, setShareChannelId] = useState<string | undefined>(
      undefined,
    ),
    [devPage, setDevPage] = useState(1),
    [devPageSize, setDevPageSize] = useState(50),
    [devicePage, setDevicePage] = useState<{
      query: string;
      items: Device[];
      total: number;
      updated: string;
    }>(),
    [devCounts, setDevCounts] = useState<{
      total: number;
      online: number;
      offline: number;
      pending: number;
      unconfigured: number;
      issues: number;
      all_total?: number;
      all_online?: number;
      all_offline?: number;
      by_protocol?: {
        gb28181: number;
        gb28181_online: number;
        onvif: number;
        onvif_online: number;
        jt808: number;
        jt808_online: number;
        vendor: number;
        vendor_online: number;
      };
    } | null>(null),
    [channelsRev, setChannelsRev] = useState(0),
    [sseState, setSseState] = useState<"connecting" | "live" | "reconnecting">(
      "connecting",
    ),
    [syncSeq, setSyncSeq] = useState(0),
    [pwErr, setPwErr] = useState(""),
    [pwBusy, setPwBusy] = useState(false);
  const pwModal = useRef<HTMLDialogElement>(null);
  const lastSyncRef = useRef<{ seq: number; checksum: string }>({
    seq: 0,
    checksum: "",
  });
  const hadDisconnectRef = useRef(false);
  const pageReqRef = useRef(0);

  async function deleteDeviceRow(d: Device) {
    if (
      !(await confirmAction({
        title: `删除国标设备「${d.name}」`,
        description: `编号 ${d.id} 及其全部同步通道、活跃观看与 SIP 密码配置将被一并清理。`,
        confirmText: "确认删除",
        destructive: true,
      }))
    )
      return;
    notice("");
    try {
      await api(`devices/${d.id}/delete`, {});
      setSelectedIds((prev) => {
        const next = new Set(prev);
        next.delete(d.id);
        return next;
      });
      if (diagDeviceId === d.id) setDiagDeviceId(null);
      setFeedbackKind("success");
      notice(`已删除国标设备「${d.name}」`);
      await load();
    } catch (e) {
      setFeedbackKind("error");
      notice((e as Error).message);
    }
  }

  async function submitSelfPassword(form: HTMLFormElement) {
    const fd = new FormData(form);
    const current_password = String(fd.get("current_password") || "");
    const new_password = String(fd.get("new_password") || "");
    const confirm_password = String(fd.get("confirm_password") || "");
    if (new_password.length < 12) {
      setPwErr("新密码长度至少为 12 位。");
      return;
    }
    if (new_password !== confirm_password) {
      setPwErr("两次输入的新密码不一致。");
      return;
    }
    setPwErr("");
    setPwBusy(true);
    try {
      await api("me/password", { current_password, new_password });
      form.reset();
      pwModal.current?.close();
      setFeedbackKind("success");
      notice("登录密码已更新，下次登录请使用新密码。");
    } catch (e) {
      setPwErr((e as Error).message);
    } finally {
      setPwBusy(false);
    }
  }

  async function sync(id: string) {
    notice("");
    try {
      await api("devices/" + id + "/catalog", {});
      setFeedbackKind("success");
      notice("已下发目录同步请求");
      await load();
    } catch (e) {
      setFeedbackKind("error");
      notice((e as Error).message);
    }
  }

  const [rows, set] = useState<Device[]>(),
    [q, search] = useState(""),
    [error, fail] = useState(""),
    [issue, warn] = useState("");
  const showDevicePage = tab === "devices" && deviceProto === "gb28181";
  const deviceQuery = new URLSearchParams({
    page: String(showDevicePage ? devPage : 1),
    page_size: String(showDevicePage ? devPageSize : 1),
    q: showDevicePage ? q.trim() : "",
    status: showDevicePage ? statusFilter : "all",
  }).toString();
  const currentPage = devicePage?.query === deviceQuery ? devicePage : undefined;
  const results = currentPage?.items;
  const detailId = testId || diagDeviceId;
  const needDevices = cmdkOpen || sipOpen ||
    ["overview", "security", "access", "records", "live", "alarms", "tasks", "map", "catalog"].includes(tab) ||
    Boolean(detailId && !results?.some(d => d.id === detailId));
  const [directoryError, setDirectoryError] = useState("");
  const modal = useRef<HTMLDialogElement>(null),
    input = useRef<HTMLInputElement>(null);

  function view(next: string) {
    setTab(next);
    const target = "/" + next;
    if (window.location.pathname !== target) {
      window.history.pushState(null, "", target);
    }
    if (matchMedia("(max-width:900px)").matches) {
      setSidebarOpen(false);
    }
  }

  useEffect(() => {
    const onPop = () => setTab(tabFromPath());
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);

  useEffect(() => {
    const narrow = matchMedia("(max-width:1024px)");
    const resize = () => {
      setSidebarOpen(!narrow.matches && localStorage.getItem("wvp.sidebar") !== "0");
    };
    narrow.addEventListener("change", resize);
    return () => narrow.removeEventListener("change", resize);
  }, []);

  function toggleSidebar() {
    if (!matchMedia("(max-width:1024px)").matches) {
      localStorage.setItem("wvp.sidebar", sidebarOpen ? "0" : "1");
    }
    setSidebarOpen(!sidebarOpen);
  }

  async function loadDevicePage() {
    const seq = ++pageReqRef.current;
    try {
      const res = await api<{
        items: Device[];
        total: number;
        page: number;
        page_size: number;
        seq?: number;
        counts?: {
          total: number;
          online: number;
          offline: number;
          pending: number;
          unconfigured: number;
          issues: number;
          all_total?: number;
          all_online?: number;
          all_offline?: number;
          by_protocol?: {
            gb28181: number;
            gb28181_online: number;
            onvif: number;
            onvif_online: number;
            jt808: number;
            jt808_online: number;
            vendor: number;
            vendor_online: number;
          };
        };
      }>("devices?" + deviceQuery);
      if (seq !== pageReqRef.current) return;
      const time = new Date().toLocaleTimeString("zh-CN", { hour12: false });
      if (showDevicePage) {
        const lastPage = Math.max(1, Math.ceil(res.total / devPageSize));
        if (devPage > lastPage) {
          setDevPage(lastPage);
          return;
        }
        setDevicePage({ query: deviceQuery, items: res.items, total: res.total, updated: time });
      }
      if (res.counts) setDevCounts(res.counts);
      if (typeof res.seq === "number") {
        setSyncSeq(res.seq);
        if (res.seq > lastSyncRef.current.seq) {
          lastSyncRef.current.seq = res.seq;
        }
      }
      fail("");
      stamp(time);
    } catch (e) {
      if (seq === pageReqRef.current) fail((e as Error).message);
    }
  }

  async function verifyConsistencyAfterReconnect() {
    try {
      const state = await api<{
        seq: number;
        devices_total: number;
        devices_online: number;
        channels_total: number;
        checksum: string;
      }>("sync/state");
      const prev = lastSyncRef.current;
      const drifted =
        !prev.checksum ||
        prev.checksum !== state.checksum ||
        state.seq > prev.seq;
      lastSyncRef.current = { seq: state.seq, checksum: state.checksum };
      setSyncSeq(state.seq);
      if (drifted) {
        void load();
        setChannelsRev((n) => n + 1);
      }
    } catch {
      void load();
    }
  }

  const pageRefreshRef = useRef(loadDevicePage);
  pageRefreshRef.current = loadDevicePage;
  const directoryRefreshRef = useRef(loadDirectory);
  directoryRefreshRef.current = loadDirectory;
  const sseVerifyRef = useRef<() => void>(() => {});
  sseVerifyRef.current = () => {
    void verifyConsistencyAfterReconnect();
  };

  useEffect(() => {
    if (typeof EventSource === "undefined") return;
    const es = new EventSource("/api/v1/events");
    let refreshTimer = 0;
    let refreshDirectory = false;
    let refreshPage = false;
    let refreshCatalog = false;
    // Merge event bursts without resetting the timer on each individual message.
    function schedule(page: boolean, directory: boolean, catalog = false) {
      refreshCatalog ||= catalog;
      refreshDirectory ||= directory;
      refreshPage ||= page;
      if (refreshTimer) return;
      refreshTimer = window.setTimeout(() => {
        refreshTimer = 0;
        if (refreshDirectory) void directoryRefreshRef.current();
        if (refreshPage) void pageRefreshRef.current();
        if (refreshCatalog) setChannelsRev((n) => n + 1);
        refreshDirectory = refreshPage = refreshCatalog = false;
      }, 400);
    }
    es.addEventListener("connected", (ev) => {
      setSseState("live");
      try {
        const d = JSON.parse((ev as MessageEvent).data) as { seq?: number };
        if (typeof d.seq === "number") setSyncSeq(d.seq);
      } catch {
        /* ignore */
      }
      if (hadDisconnectRef.current) {
        hadDisconnectRef.current = false;
        sseVerifyRef.current();
      } else {
        void api<{ seq: number; checksum: string }>("sync/state")
          .then((s) => {
            lastSyncRef.current = { seq: s.seq, checksum: s.checksum };
            setSyncSeq(s.seq);
          })
          .catch(() => {});
      }
    });
    es.onerror = () => {
      hadDisconnectRef.current = true;
      setSseState("reconnecting");
    };
    es.addEventListener("resync", () => {
      sseVerifyRef.current();
    });
    es.addEventListener("device_changed", (ev) => {
      try {
        const d = JSON.parse((ev as MessageEvent).data) as {
          seq?: number;
          device_id: string;
          action: string;
          status?: Device["status"] | null;
          transport?: string | null;
          sync?: Device["sync"] | null;
        };
        if (typeof d.seq === "number") {
          setSyncSeq(d.seq);
          lastSyncRef.current.seq = Math.max(lastSyncRef.current.seq, d.seq);
        }
        if (d.action === "add" || d.action === "delete") {
          schedule(true, true);
          return;
        }
        const patchList = (list: Device[]) =>
          list.map((row) =>
            row.id !== d.device_id
              ? row
              : {
                  ...row,
                  status: d.status ?? row.status,
                  transport: d.transport !== undefined ? d.transport : row.transport,
                  sync: d.sync ?? row.sync,
                },
          );
        set((prev) => prev && patchList(prev));
        setDevicePage((prev) => prev && { ...prev, items: patchList(prev.items) });
        // A status change can move an item into or out of the active filter.
        schedule(true, false);
        stamp(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
      } catch {
        /* ignore */
      }
    });
    es.addEventListener("channels_changed", (ev) => {
      try {
        const d = JSON.parse((ev as MessageEvent).data) as { seq?: number };
        if (typeof d.seq === "number") {
          setSyncSeq(d.seq);
          lastSyncRef.current.seq = Math.max(lastSyncRef.current.seq, d.seq);
        }
      } catch {
        /* ignore */
      }
      schedule(false, true, true);
    });
    es.addEventListener("alarm", (ev) => {
      try {
        const d = JSON.parse((ev as MessageEvent).data) as {
          id: string;
          device_id: string;
          channel_id: string;
          description: string;
          alarm_type?: string;
          alarm_time: string;
        };
        setLiveAlarm({
          id: d.id,
          device_id: d.device_id,
          channel_id: d.channel_id,
          description: d.description || d.alarm_type || "收到新设备告警",
          alarm_time: d.alarm_time || "",
        });
      } catch {
        /* ignore */
      }
    });
    return () => {
      es.close();
      window.clearTimeout(refreshTimer);
    };
  }, []);

  const [updated, stamp] = useState("");
  const request = useRef(0);

  async function loadDirectory() {
    const seq = ++request.current;
    if (!needDevices && !needChannels) {
      setDirectoryError("");
      return;
    }
    try {
      const [data, items] = await Promise.all([
        needDevices ? api<Device[]>("devices") : Promise.resolve(null),
        needChannels ? api<Channel[]>("channels") : Promise.resolve(null),
      ]);
      if (seq !== request.current) return;
      if (data) set(data);
      if (items) setChannels(items);
      setDirectoryError("");
    } catch (e) {
      if (seq === request.current) setDirectoryError((e as Error).message);
    }
  }

  async function load() {
    // An operation may finish after the operator has changed tabs or filters.
    await Promise.all([pageRefreshRef.current(), directoryRefreshRef.current()]);
  }

  useEffect(() => {
    void loadDirectory();
    return () => { ++request.current; };
  }, [needDevices, needChannels]);

  useEffect(() => {
    void loadDevicePage();
    return () => { ++pageReqRef.current; };
  }, [deviceQuery, showDevicePage]);

  useVisibleInterval(() => void loadDevicePage(), 20000);
  // Full directories are only used by pickers, the wall and bulk workflows.
  useVisibleInterval(
    () => {
      void loadDirectory();
      if (tab === "catalog") setChannelsRev((n) => n + 1);
    },
    !needChannels && !needDevices ? null : sseState === "live" ? 120000 : 20000,
  );

  useEffect(() => {
    function key(e: KeyboardEvent) {
      if (
        (e.metaKey || e.ctrlKey) &&
        e.key.toLowerCase() === "k" &&
        !modal.current?.open
      ) {
        e.preventDefault();
        setCmdkOpen((v) => !v);
      } else if (e.key === "?" && !modal.current?.open) {
        const t = e.target as HTMLElement | null;
        if (
          !t ||
          (t.tagName !== "INPUT" &&
            t.tagName !== "TEXTAREA" &&
            t.tagName !== "SELECT" &&
            !t.isContentEditable)
        ) {
          e.preventDefault();
          setHelpOpen((v) => !v);
        }
      } else if (e.key === "Escape") {
        setHelpOpen(false);
        setAiOpen(false);
      }
    }
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, []);

  const issueCount =
    devCounts?.issues ??
    rows?.filter(
      (d) => d.status === "offline" || ["partial", "failed"].includes(d.sync),
    ).length ??
    0;
  const onlineCount =
    devCounts?.online ?? rows?.filter((d) => d.status === "online").length ?? 0;
  const allDevicesTotal = devCounts?.all_total ?? rows?.length ?? 0;
  const allDevicesOnline = devCounts?.all_online ?? onlineCount;
  const protoCounts = devCounts?.by_protocol;

  const devVirt = useVirtualSlice(results?.length ?? 0, 45, 6);

  useEffect(() => {
    if (!showDevicePage) return;
    setSelectedDeviceIdx(0);
    devVirt.containerRef.current?.scrollTo(0, 0);
  }, [showDevicePage, devPage, devPageSize, q, statusFilter]);

  useEffect(() => {
    const list = devVirt.containerRef.current;
    if (!showDevicePage || !list || !results?.length) return;
    const active = list.querySelector<HTMLElement>("tr.row-selected");
    if (!active) {
      // The selected row can be outside the mounted virtual window.
      list.scrollTop = selectedDeviceIdx * 45;
      return;
    }
    const row = active.getBoundingClientRect();
    const bounds = list.getBoundingClientRect();
    const top = bounds.top + (list.querySelector("thead")?.clientHeight ?? 0);
    if (row.top < top) list.scrollTop += row.top - top;
    else if (row.bottom > bounds.bottom) list.scrollTop += row.bottom - bounds.bottom;
  }, [selectedDeviceIdx]);

  const findDevice = (id: string) =>
    (showDevicePage && results?.find(d => d.id === id)) || rows?.find(d => d.id === id);
  const testDevice = testId && findDevice(testId);
  const diagDevice = (diagDeviceId && findDevice(diagDeviceId)) || null;

  useEffect(() => {
    function nav(e: KeyboardEvent) {
      if (
        tab !== "devices" ||
        deviceProto !== "gb28181" ||
        modal.current?.open ||
        testId ||
        diagDeviceId ||
        shareOpen ||
        cmdkOpen
      )
        return;
      const target = e.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable)
      )
        return;
      if (!results?.length || e.ctrlKey || e.metaKey || e.altKey || e.isComposing) return;
      if (document.querySelector("dialog[open], [role=dialog]")) return;
      if (e.key === "j" || e.key === "J") {
        e.preventDefault();
        setSelectedDeviceIdx((i) => Math.min(results.length - 1, i + 1));
      } else if (e.key === "k" || e.key === "K") {
        e.preventDefault();
        setSelectedDeviceIdx((i) => Math.max(0, i - 1));
      } else if (e.key === "Enter" && results[selectedDeviceIdx]) {
        if (target?.closest("button, a, [role=button]")) return;
        e.preventDefault();
        setDiagDeviceId(results[selectedDeviceIdx].id);
      }
    }
    window.addEventListener("keydown", nav);
    return () => window.removeEventListener("keydown", nav);
  }, [tab, deviceProto, results, selectedDeviceIdx, testId, diagDeviceId, shareOpen, cmdkOpen]);

  async function copyDeviceId(id: string) {
    try {
      await navigator.clipboard.writeText(id);
      setCopiedId(id);
      setTimeout(() => setCopiedId((v) => (v === id ? "" : v)), 1500);
    } catch {
      /* ignore */
    }
  }

  async function runBatchConfig(payload: Record<string, unknown>) {
    const ids = Array.from(selectedIds);
    if (!ids.length) return;
    setBatchBusy(true);
    notice("");
    try {
      await api("devices/batch-config", { device_ids: ids, ...payload });
      setSelectedIds(new Set());
      setFeedbackKind("success");
      notice(`已批量更新 ${ids.length} 台设备配置`);
      await load();
    } catch (e) {
      setFeedbackKind("error");
      notice((e as Error).message);
    } finally {
      setBatchBusy(false);
    }
  }

  function openAddDevice() {
    warn("");
    modal.current?.showModal();
  }

  const navDefs: NavDef[] = [
    {
      id: "overview",
      label: "运行概览",
      group: "值守监控",
      icon: LayoutDashboard,
      subtitle: "优先定位离线设备、同步异常与关键运行态势",
    },
    ...(canPlay
      ? [
          {
            id: "live",
            label: "实时监控",
            group: "值守监控",
            icon: MonitorPlay,
            subtitle: "1/4/9/16 分屏实时预览、主子码流切换、云台与双向语音对讲",
          },
          {
            id: "records",
            label: "录像回放",
            group: "值守监控",
            icon: History,
            subtitle: "设备录像检索、可视化时间轴流控、云端录制计划与 S3 归档",
          },
        ]
      : []),
    {
      id: "alarms",
      label: "告警中心",
      group: "值守监控",
      icon: Bell,
      subtitle: "国标告警订阅接收、联动快照回看与批量处置",
    },
    {
      id: "map",
      label: "电子地图",
      group: "值守监控",
      icon: MapPin,
      subtitle: "离线瓦片点位状态、GPS 轨迹回放与坐标系切换",
    },
    {
      id: "devices",
      label: "设备接入",
      group: "接入管理",
      icon: Cctv,
      subtitle: "统一管理 GB/T 28181、JT/T 808、ONVIF 与厂商 SDK/ISUP 设备",
    },
    {
      id: "catalog",
      label: "通道目录",
      group: "接入管理",
      icon: FolderTree,
      subtitle: "按设备、行政区划或业务分组检索通道并发起预览/分享",
    },
    {
      id: "streams",
      label: "推拉流管理",
      group: "接入管理",
      icon: Radio,
      subtitle: "RTSP/RTMP 拉流代理、推流鉴权密钥与转国标编号绑定",
    },
    {
      id: "media",
      label: "媒体节点",
      group: "互联与媒体",
      icon: Server,
      subtitle: "ZLMediaKit 节点池容量探测、多网域路由与一键基线下发",
    },
    {
      id: "cascade",
      label: "国标级联",
      group: "互联与媒体",
      icon: Network,
      subtitle: "多上级平台注册互联、通道编号映射与网闸端口适配",
    },
    {
      id: "tasks",
      label: "任务中心",
      group: "系统与安全",
      icon: ListChecks,
      subtitle: "集中追踪批量运维、录像下载与 S3 归档任务进度与明细",
    },
    ...(canUsers
      ? [
          {
            id: "access",
            label: "访问权限",
            group: "系统与安全",
            icon: ShieldCheck,
            subtitle: "多用户与同角色动作 + 通道范围联检，保存前核验变更影响",
          },
          {
            id: "audit",
            label: "审计日志",
            group: "系统与安全",
            icon: FileText,
            subtitle: "检索登录、权限变更、设备配置、云台控制与分享撤销记录",
          },
        ]
      : []),
    ...(canUsers || canSip
      ? [
          {
            id: "security",
            label: "安全与国密",
            group: "系统与安全",
            icon: KeyRound,
            subtitle: "GB 35114 A 级国密证书签发、VKEK 协商与国网 B 接口配置",
          },
        ]
      : []),
  ];

  const navGroups = Array.from(new Set(navDefs.map((n) => n.group)));
  const currentNav = navDefs.find((n) => n.id === tab) ?? navDefs[0];

  const quickActions: QuickAction[] = [
    ...(canAdd
      ? [
          {
            id: "add-device",
            label: "登记国标设备",
            hint: "设备接入 · 新增 GB/T 28181",
            icon: Plus,
            run: openAddDevice,
          },
          {
            id: "onvif-discover",
            label: "ONVIF 局域网发现",
            hint: "设备接入 · 探测并接入摄像机",
            icon: Radar,
            run: () => {
              setDeviceProto("onvif");
              view("devices");
              setOnvifOpen(true);
            },
          },
        ]
      : []),
    ...(canSip
      ? [
          {
            id: "sip-settings",
            label: "打开 SIP 接入设置",
            hint: "全局设置 · 网卡监听与设备密码",
            icon: Settings2,
            run: () => setSipSignal((n) => n + 1),
          },
        ]
      : []),
    ...(canPlay
      ? [
          {
            id: "live-sessions",
            label: "查看活跃观看会话",
            hint: "全局运维 · 源流复用与单连接踢流",
            icon: Activity,
            run: () => setSessionsSignal((n) => n + 1),
          },
          {
            id: "share-manager",
            label: "管理免登录分享链接",
            hint: "全局运维 · 创建或撤销分享令牌",
            icon: Link2,
            run: () => {
              setShareChannelId(undefined);
              setShareOpen(true);
            },
          },
        ]
      : []),
    {
      id: "ai-assistant",
      label: "打开 AI 值守助手",
      hint: "智能排障 · 多轮诊断与受控操作",
      icon: Bot,
      run: () => setAiOpen(true),
    },
    {
      id: "change-password",
      label: "修改当前账户密码",
      hint: "账户安全 · 自助更新登录密码",
      icon: KeyRound,
      run: () => {
        setPwErr("");
        pwModal.current?.showModal();
      },
    },
  ];

  // Contextual right-side actions for PageHeader (strictly scoped to current view)
  let pageActions: ReactNode = null;
  if (tab === "overview") {
    pageActions = (
      <>
        {canPlay && (
          <Button
            size="sm"
            variant="outline"
            onClick={() => {
              choose(null);
              view("live");
            }}
          >
            <MonitorPlay size={14} />
            实时监控
          </Button>
        )}
        {canAdd && (
          <Button size="sm" onClick={openAddDevice}>
            <Plus size={14} />
            添加设备
          </Button>
        )}
      </>
    );
  } else if (tab === "devices" && canAdd) {
    pageActions = (
      <>
        <Button
          size="sm"
          variant="outline"
          onClick={() => setOnvifOpen(true)}
        >
          <Radar size={14} />
          ONVIF 发现
        </Button>
        <Button size="sm" onClick={openAddDevice}>
          <Plus size={14} />
          添加国标设备
        </Button>
      </>
    );
  }

  return (
    <>
      <header className="bar">
        <div className="bar-left">
          <button
            type="button"
            className="icon-btn"
            aria-label={sidebarOpen ? "收起导航栏" : "展开导航栏"}
            aria-pressed={sidebarOpen}
            title={sidebarOpen ? "收起导航栏" : "展开导航栏"}
            onClick={toggleSidebar}
          >
            <PanelLeft size={16} />
          </button>
          <Brand />
          <nav className="bar-crumb" aria-label="当前位置">
            <span>{currentNav.group}</span>
            <ChevronRight size={13} />
            <strong>{currentNav.label}</strong>
          </nav>
        </div>

        <button
          type="button"
          className="bar-search"
          onClick={() => setCmdkOpen(true)}
          title="全局搜索与快捷跳转 (Ctrl/⌘ K)"
        >
          <Search size={14} />
          <span>搜索页面、设备、通道或操作…</span>
          <kbd>⌘K</kbd>
        </button>

        <div className="bar-right">
          <button
            type="button"
            className="icon-btn bar-mobile-search"
            aria-label="全局搜索与快捷操作"
            title="全局搜索与快捷跳转 (Ctrl/⌘ K)"
            onClick={() => setCmdkOpen(true)}
          >
            <Search size={15} />
          </button>
          <div className="bar-desktop-tools">
            {canSip && (
              <SipSettings
                devices={rows ?? []}
                reload={load}
                onOpenChange={setSipOpen}
                openSignal={sipSignal}
                triggerVariant="ghost"
                triggerSize="sm"
              />
            )}
            {canPlay && (
              <LiveSessions
                channels={channels}
                openSignal={sessionsSignal}
                triggerVariant="ghost"
                triggerSize="sm"
              />
            )}
            {canPlay && (
              <Button
                size="sm"
                variant="ghost"
                title="管理免登录通道分享链接"
                onClick={() => {
                  setShareChannelId(undefined);
                  setShareOpen(true);
                }}
              >
                <Link2 size={14} />
                <span className="hidden xl:inline">分享</span>
              </Button>
            )}
            <span className="bar-divider" aria-hidden="true" />
          </div>
          <Button
            size="sm"
            variant={aiOpen ? "default" : "outline"}
            onClick={() => setAiOpen((v) => !v)}
            title="打开或关闭 AI 智能值守助手"
          >
            <Bot size={14} />
            <span className="hidden md:inline">AI 助手</span>
          </Button>
          <button
            type="button"
            className="icon-btn bar-help-btn"
            aria-label="快捷键帮助"
            title="键盘快捷键 (?)"
            onClick={() => setHelpOpen((v) => !v)}
          >
            <HelpCircle size={15} />
          </button>
          <Theme />
          <button
            type="button"
            className="icon-btn"
            aria-label="修改当前账户密码"
            title="修改登录密码"
            onClick={() => {
              setPwErr("");
              pwModal.current?.showModal();
            }}
          >
            <KeyRound size={14} />
          </button>
          <button
            type="button"
            className="bar-user"
            title={`当前账户 ${user}，点击退出登录`}
            onClick={() =>
              api("logout", {})
                .then(() => location.reload())
                .catch((e) => fail(e.message))
            }
          >
            <UserRound size={14} />
            <span className="hidden sm:inline">{user}</span>
            <LogOut size={13} className="opacity-70" />
          </button>
        </div>
      </header>

      <div className="shell">
        {sidebarOpen && (
          <div
            className="side-backdrop"
            aria-hidden="true"
            onClick={() => setSidebarOpen(false)}
          />
        )}
        <aside
          className={"side-nav" + (sidebarOpen ? "" : " rail")}
          aria-label="主导航"
        >
          {navGroups.map((grp) => (
            <div key={grp} className="side-group">
              <div className="side-group-title">{grp}</div>
              {navDefs
                .filter((n) => n.group === grp)
                .map((n) => {
                  const Icon = n.icon;
                  const showDevBadge = n.id === "devices" && devCounts !== null;
                  return (
                    <button
                      key={n.id}
                      type="button"
                      className={"side-item" + (tab === n.id ? " active" : "")}
                      title={!sidebarOpen ? `${n.group} · ${n.label}` : undefined}
                      aria-label={n.label}
                      aria-current={tab === n.id ? "page" : undefined}
                      onClick={() => {
                        if (n.id === "live") choose(null);
                        view(n.id);
                      }}
                    >
                      <Icon size={16} />
                      <span className="side-item-label">{n.label}</span>
                      {showDevBadge && (
                        <span
                          className={
                            "side-item-badge" + (issueCount > 0 ? " warn" : "")
                          }
                          title={
                            protoCounts
                              ? `总计 ${allDevicesTotal} 台（在线 ${allDevicesOnline}）· 国标 ${protoCounts.gb28181} · ONVIF ${protoCounts.onvif} · 808 ${protoCounts.jt808} · 厂商 ${protoCounts.vendor}`
                              : issueCount > 0
                                ? `${issueCount} 台异常 / ${allDevicesTotal} 台总计`
                                : `${allDevicesOnline} 台在线 / ${allDevicesTotal} 台总计`
                          }
                        >
                          {issueCount > 0 ? `${issueCount} 异常` : allDevicesTotal}
                        </span>
                      )}
                    </button>
                  );
                })}
            </div>
          ))}
          <div className="side-footer">
            <div
              className="side-footer-row"
              title={
                protoCounts
                  ? `国标 ${protoCounts.gb28181_online}/${protoCounts.gb28181} · ONVIF ${protoCounts.onvif_online}/${protoCounts.onvif} · 808 ${protoCounts.jt808_online}/${protoCounts.jt808} · 厂商 ${protoCounts.vendor_online}/${protoCounts.vendor}`
                  : undefined
              }
            >
              <span>设备在线</span>
              <strong className="mono">
                {rows || devCounts ? `${allDevicesOnline} / ${allDevicesTotal}` : "—"}
              </strong>
            </div>
            {updated && (
              <div className="side-footer-row">
                <span>上次同步</span>
                <span className="mono">{updated}</span>
              </div>
            )}
          </div>
        </aside>

        <main className="devices">
          {liveAlarm && (
            <div className="sse-alarm-bar" role="alert">
              <Bell size={15} />
              <span>
                <strong>实时告警</strong>：{liveAlarm.description}（
                <span className="mono">{liveAlarm.device_id}</span>
                {liveAlarm.alarm_time ? ` · ${liveAlarm.alarm_time}` : ""}）
              </span>
              <div className="flex-1" />
              <Button
                size="sm"
                variant="outline"
                onClick={() => {
                  view("alarms");
                  setLiveAlarm(null);
                }}
              >
                查看告警
              </Button>
              <button
                type="button"
                aria-label="忽略告警提示"
                onClick={() => setLiveAlarm(null)}
              >
                <X size={15} />
              </button>
            </div>
          )}

          <PageHeader
            title={currentNav.label}
            subtitle={currentNav.subtitle}
            actions={pageActions}
          />

          {directoryError && (
            <Banner variant="error" onRetry={() => void loadDirectory()}>
              {directoryError}，目录未更新。
            </Banner>
          )}
          {feedback && (
            <Banner
              variant={feedbackKind}
              onDismiss={() => notice("")}
            >
              {feedback}
            </Banner>
          )}

          <Suspense
            fallback={
              <div className="panel">
                <div className="ov-skel-list">
                  {[1, 2, 3, 4].map((i) => (
                    <div key={i} className="skeleton" />
                  ))}
                </div>
              </div>
            }
          >
            {tab === "overview" ? (
              <Overview
                canUsers={canUsers}
                canPlay={canPlay}
                canAdd={canAdd}
                canSip={canSip}
                onDrillDevices={(filter, proto) => {
                  setDeviceProto(proto ?? "gb28181");
                  setDevPage(1);
                  setStatusFilter(filter);
                  setSelectedDeviceIdx(0);
                  view("devices");
                }}
                onOpenSipLogs={(d) => setDiagDeviceId(d.id)}
                onDiagnoseDevice={(id) => setTestId(id)}
                onDiagnoseFirst={() => {
                  const target =
                    rows?.find((d) => d.status === "online") ?? rows?.[0];
                  if (target) setTestId(target.id);
                  else if (channels.length > 0) {
                    choose(channels[0]);
                    view("live");
                  } else view("devices");
                }}
                onOpenAudit={() => view("audit")}
                onOpenLive={() => {
                  choose(null);
                  view("live");
                }}
                onAddDevice={openAddDevice}
                onOpenSip={() => setSipSignal((n) => n + 1)}
                onOpenMedia={() => view("media")}
                onOpenAlarms={() => view("alarms")}
                onOpenRecords={() => view("records")}
              />
            ) : tab === "audit" && canUsers ? (
              <AuditLogs />
            ) : tab === "security" && (canUsers || canSip) ? (
              <SecurityPanel
                devices={rows ?? []}
                canUsers={canUsers}
                canAdd={canAdd}
                onRefreshDevices={() => void load()}
              />
            ) : tab === "access" && canUsers ? (
              <AccessControl
                currentUser={user}
                devices={rows ?? []}
                channels={channels}
              />
            ) : tab === "records" && canPlay ? (
              <Records
                devices={rows ?? []}
                channels={channels}
                canManagePlans={canAdd}
                jumpTarget={recordJump}
              />
            ) : tab === "live" && canPlay ? (
              <>
                <Live
                  devices={rows ?? []}
                  channels={channels}
                  initial={initial}
                  canPtz={canPtz}
                />
              </>
            ) : tab === "cascade" ? (
              <Cascade canAdd={canAdd} channels={channels} />
            ) : tab === "media" ? (
              <MediaNodes canAdd={canAdd} />
            ) : tab === "alarms" ? (
              <Alarms
                devices={rows ?? []}
                canAdd={canAdd}
                onOpenRecords={(target) => {
                  if (target) {
                    setRecordJump({ ...target, nonce: Date.now() });
                  }
                  view("records");
                }}
                onRefreshDevices={() => void load()}
              />
            ) : tab === "tasks" ? (
              <TaskCenter
                devices={rows ?? []}
                canAdd={canAdd}
                canUsers={canUsers}
              />
            ) : tab === "map" ? (
              <OfflineMap
                devices={rows ?? []}
                canAdd={canAdd}
                onRefreshDevices={() => void load()}
              />
            ) : tab === "streams" ? (
              <Streams
                canAdd={canAdd}
                canPlay={canPlay}
                channels={channels}
                onPlay={(channel) => {
                  choose(channel);
                  view("live");
                }}
                onChanged={() => void load()}
              />
            ) : tab === "catalog" ? (
              <>
                <Catalog
                  devices={rows ?? []}
                  syncRev={channelsRev}
                  sync={sync}
                  canSync={canAdd}
                  canPlay={canPlay}
                  play={(channel) => {
                    choose(channel);
                    view("live");
                  }}
                  share={(channel) => {
                    setShareChannelId(channel.id);
                    setShareOpen(true);
                  }}
                  reload={() => {
                    setChannelsRev((n) => n + 1);
                    void load();
                  }}
                />
              </>
            ) : (
              <div className="panel">
                <div className="proto-tabs">
                  <div
                    className="proto-tabs-list"
                    role="tablist"
                    aria-label="接入协议切换"
                  >
                    <button
                      type="button"
                      className="proto-tab"
                      aria-pressed={deviceProto === "gb28181"}
                      onClick={() => setDeviceProto("gb28181")}
                    >
                      <Cctv size={14} />
                      国标 GB/T 28181
                      <span className="proto-tab-count">
                        {protoCounts?.gb28181 ?? rows?.length ?? "—"}
                      </span>
                    </button>
                    <button
                      type="button"
                      className="proto-tab"
                      aria-pressed={deviceProto === "jt808"}
                      onClick={() => setDeviceProto("jt808")}
                    >
                      <Car size={14} />
                      车载部标 JT/T 808
                      <span className="proto-tab-count">
                        {protoCounts?.jt808 ?? "—"}
                      </span>
                    </button>
                    <button
                      type="button"
                      className="proto-tab"
                      aria-pressed={deviceProto === "onvif"}
                      onClick={() => setDeviceProto("onvif")}
                    >
                      <Radar size={14} />
                      ONVIF 摄像机
                      <span className="proto-tab-count">
                        {protoCounts?.onvif ?? "—"}
                      </span>
                    </button>
                    <button
                      type="button"
                      className="proto-tab"
                      aria-pressed={deviceProto === "vendor"}
                      onClick={() => setDeviceProto("vendor")}
                    >
                      <Cpu size={14} />
                      厂商 SDK / ISUP
                      <span className="proto-tab-count">
                        {protoCounts?.vendor ?? "—"}
                      </span>
                    </button>
                  </div>
                </div>

                {deviceProto === "jt808" ? (
                  <Jt808Panel
                    canAdd={canAdd}
                    canPlay={canPlay}
                    channels={channels}
                    initialStatus={
                      statusFilter === "offline" || statusFilter === "online"
                        ? statusFilter
                        : "all"
                    }
                    onPlay={(channel) => {
                      choose(channel);
                      view("live");
                    }}
                    onChanged={() => {
                      void load();
                    }}
                  />
                ) : deviceProto === "onvif" ? (
                  <OnvifPanel
                    canAdd={canAdd}
                    canPlay={canPlay}
                    channels={channels}
                    refreshKey={onvifRev}
                    initialStatus={
                      statusFilter === "offline" || statusFilter === "online"
                        ? statusFilter
                        : "all"
                    }
                    onPlay={(channel) => {
                      choose(channel);
                      view("live");
                    }}
                    onOpenDiscover={() => setOnvifOpen(true)}
                    onChanged={() => {
                      void load();
                    }}
                  />
                ) : deviceProto === "vendor" ? (
                  <VendorSdkPanel
                    canAdd={canAdd}
                    canPlay={canPlay}
                    channels={channels}
                    onPlay={(channel) => {
                      choose(channel);
                      view("live");
                    }}
                    onChanged={() => {
                      void load();
                    }}
                  />
                ) : (
                  <>
                    <div className="filter-bar">
                      <div
                        className="filter-chips"
                        role="group"
                        aria-label="状态筛选"
                      >
                        {(
                          [
                            ["all", "全部", devCounts?.total],
                            ["issues", "异常", devCounts?.issues],
                            ["online", "在线", devCounts?.online],
                            ["offline", "离线", devCounts?.offline],
                            ["pending", "等待注册", devCounts?.pending],
                            ["unconfigured", "未配置", devCounts?.unconfigured],
                          ] as const
                        ).map(([key, label, cnt]) => (
                          <button
                            key={key}
                            type="button"
                            aria-pressed={statusFilter === key}
                            onClick={() => {
                              setDevPage(1);
                              setStatusFilter(key);
                              setSelectedDeviceIdx(0);
                            }}
                          >
                            {label}
                            {cnt !== undefined ? ` (${cnt})` : ""}
                          </button>
                        ))}
                      </div>
                      <div className="search-box ml-auto">
                        <Search size={14} />
                        <Input
                          aria-label="搜索设备"
                          ref={input}
                          value={q}
                          onChange={(e) => {
                            setDevPage(1);
                            search(e.target.value);
                            setSelectedDeviceIdx(0);
                          }}
                          placeholder="搜索设备名称或 20 位编号"
                        />
                      </div>
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => {
                          window.location.href = "/api/v1/devices/export";
                        }}
                      >
                        <Download size={13} />
                        导出 CSV
                      </Button>
                    </div>

                    {canAdd && selectedIds.size > 0 && (() => {
                      const visibleIds = new Set((results ?? []).map((d) => d.id));
                      let visibleCount = 0;
                      for (const id of selectedIds) {
                        if (visibleIds.has(id)) visibleCount++;
                      }
                      const hiddenCount = selectedIds.size - visibleCount;
                      return (
                      <div className="batch-bar">
                        <strong className="font-medium text-foreground">
                          已选 {selectedIds.size} 台设备
                        </strong>
                        {hiddenCount > 0 && (
                          <span className="text-xs text-[var(--warning)]">
                            含当前页/筛选外 {hiddenCount} 台（批量操作将覆盖全部 {selectedIds.size} 台）
                          </span>
                        )}
                        {hiddenCount > 0 && visibleCount > 0 && (
                          <Button
                            size="sm"
                            variant="outline"
                            onClick={() =>
                              setSelectedIds(
                                new Set(
                                  Array.from(selectedIds).filter((id) =>
                                    visibleIds.has(id),
                                  ),
                                ),
                              )
                            }
                          >
                            仅保留本页 ({visibleCount})
                          </Button>
                        )}
                        <datalist id="wvp-batch-zones">
                          <option value="lan">内网 (lan)</option>
                          <option value="wan">公网 (wan)</option>
                          <option value="vpn">专网 (vpn)</option>
                          <option value="gatekeeper">网闸 (gatekeeper)</option>
                        </datalist>
                        <Input
                          list="wvp-batch-zones"
                          className="mono w-32 h-8 text-xs"
                          aria-label="批量目标网域"
                          value={batchZone}
                          placeholder="lan / zone-a"
                          onChange={(e) => setBatchZone(e.target.value)}
                        />
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={batchBusy}
                          onClick={() =>
                            void runBatchConfig({ network_zone: batchZone.trim().toLowerCase() })
                          }
                        >
                          应用网域
                        </Button>
                        <Select
                          className="policy text-xs"
                          aria-label="批量传输模式"
                          value={batchRtp}
                          onChange={(e) => setBatchRtp(e.target.value)}
                        >
                          <option value="udp">UDP</option>
                          <option value="tcp_passive">TCP 被动</option>
                          <option value="tcp_active">TCP 主动</option>
                        </Select>
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={batchBusy}
                          onClick={() =>
                            void runBatchConfig({ rtp_mode: batchRtp })
                          }
                        >
                          应用传输
                        </Button>
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={batchBusy}
                          onClick={() => {
                            setBatchBusy(true);
                            void api<{ succeeded: number; failed: number }>(
                              "tasks/batch-ops",
                              {
                                kind: "catalog_sync",
                                device_ids: Array.from(selectedIds),
                              },
                            )
                              .then((r) => {
                                setFeedbackKind("success");
                                notice(
                                  `批量同步目录已提交：成功入队 ${r.succeeded} 台，离线/跳过 ${r.failed} 台（可在「任务中心」查看明细）`,
                                );
                              })
                              .catch((e) => {
                                setFeedbackKind("error");
                                notice((e as Error).message);
                              })
                              .finally(() => setBatchBusy(false));
                          }}
                        >
                          批量同步目录
                        </Button>
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={batchBusy}
                          onClick={() => {
                            setBatchBusy(true);
                            void api<{ succeeded: number; failed: number }>(
                              "tasks/batch-ops",
                              {
                                kind: "subscribe_alarm",
                                device_ids: Array.from(selectedIds),
                              },
                            )
                              .then((r) => {
                                setFeedbackKind("success");
                                notice(
                                  `批量订阅告警已提交：成功 ${r.succeeded} 台，离线/跳过 ${r.failed} 台`,
                                );
                              })
                              .catch((e) => {
                                setFeedbackKind("error");
                                notice((e as Error).message);
                              })
                              .finally(() => setBatchBusy(false));
                          }}
                        >
                          批量订阅告警
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          onClick={() => setSelectedIds(new Set())}
                        >
                          清空全部选择
                        </Button>
                      </div>
                      );
                    })()}

                    {error && (
                      <div className="px-4 pt-3">
                        <Banner
                          variant="error"
                          onRetry={() => void load()}
                          className="mb-0"
                        >
                          {error}，设备状态未更新{currentPage ? `，保留 ${currentPage.updated} 的数据` : ""}。
                        </Banner>
                      </div>
                    )}

                    {(!error || results) && (
                      <div
                        className="scroll device-list"
                        ref={devVirt.containerRef}
                        onScroll={devVirt.onScroll}
                        style={{ maxHeight: "62vh" }}
                      >
                        <table>
                          <thead>
                            <tr>
                              {canAdd && (
                                <th style={{ width: 38 }}>
                                  <input
                                    type="checkbox"
                                    aria-label="全选当前设备"
                                    checked={
                                      Boolean(results?.length) &&
                                      results!.every((d) =>
                                        selectedIds.has(d.id),
                                      )
                                    }
                                    onChange={(e) => {
                                      if (!results) return;
                                      setSelectedIds((prev) => {
                                        const next = new Set(prev);
                                        if (e.target.checked) {
                                          for (const d of results) next.add(d.id);
                                        } else {
                                          for (const d of results) next.delete(d.id);
                                        }
                                        return next;
                                      });
                                    }}
                                  />
                                </th>
                              )}
                              <th>设备名称</th>
                              <th>接入状态</th>
                              <th>国标编号</th>
                              <th>目录同步</th>
                              <th>登记时间</th>
                              <th className="text-right">操作</th>
                            </tr>
                          </thead>
                          <tbody>
                            {!results ? (
                              <TableSkeleton cols={canAdd ? 7 : 6} rows={4} />
                            ) : (
                              <>
                                {devVirt.topSpacer > 0 && (
                                  <tr aria-hidden="true">
                                    <td
                                      colSpan={canAdd ? 7 : 6}
                                      style={{
                                        height: devVirt.topSpacer,
                                        padding: 0,
                                        border: 0,
                                      }}
                                    />
                                  </tr>
                                )}
                                {results
                                  .slice(devVirt.startIndex, devVirt.endIndex)
                                  .map((d, relIdx) => {
                                    const idx = devVirt.startIndex + relIdx;
                                    return (
                                <tr
                                  key={d.id}
                                  className={
                                    idx === selectedDeviceIdx
                                      ? "row-selected"
                                      : undefined
                                  }
                                  onClick={() => setSelectedDeviceIdx(idx)}
                                >
                                  {canAdd && (
                                    <td onClick={(e) => e.stopPropagation()}>
                                      <input
                                        type="checkbox"
                                        aria-label={`选择设备 ${d.name}`}
                                        checked={selectedIds.has(d.id)}
                                        onChange={(e) => {
                                          setSelectedIds((prev) => {
                                            const next = new Set(prev);
                                            if (e.target.checked)
                                              next.add(d.id);
                                            else next.delete(d.id);
                                            return next;
                                          });
                                        }}
                                      />
                                    </td>
                                  )}
                                  <td>
                                    <div className="flex items-center gap-2">
                                      <Cctv
                                        size={15}
                                        className="text-muted-foreground shrink-0"
                                      />
                                      <div className="device-name">
                                        <span className="block font-medium truncate" title={d.name}>
                                          {d.name}
                                        </span>
                                        <span className="mono text-xs text-muted-foreground sm:hidden" title={d.id}>
                                          …{d.id.slice(-6)}
                                        </span>
                                      </div>
                                    </div>
                                  </td>
                                  <td>
                                    <div className="flex items-center gap-1.5">
                                      <Status status={d.status} />
                                      {d.transport && (
                                        <span className="mono text-[11px] text-muted-foreground">
                                          {d.transport}
                                        </span>
                                      )}
                                    </div>
                                  </td>
                                  <td>
                                    <button
                                      type="button"
                                      className="copy-id mono"
                                      title="点击复制 20 位国标编号"
                                      onClick={(e) => {
                                        e.stopPropagation();
                                        void copyDeviceId(d.id);
                                      }}
                                    >
                                      {d.id}
                                      {copiedId === d.id ? (
                                        <Check size={12} />
                                      ) : (
                                        <Copy size={12} />
                                      )}
                                    </button>
                                  </td>
                                  <td className="text-xs text-muted-foreground">
                                    {phases[d.sync]}
                                  </td>
                                  <td className="mono text-xs text-muted-foreground">
                                    {new Date(
                                      d.created.replace(" ", "T") + "Z",
                                    ).toLocaleString("zh-CN", {
                                      hour12: false,
                                    })}
                                  </td>
                                  <td>
                                    <div className="ov-row-actions justify-end">
                                      <Button
                                        variant="ghost"
                                        size="sm"
                                        title="同步目录"
                                        aria-label={`同步目录 ${d.name}`}
                                        disabled={
                                          !canAdd ||
                                          d.status !== "online" ||
                                          ["queued", "syncing"].includes(d.sync)
                                        }
                                        onClick={(e) => {
                                          e.stopPropagation();
                                          void sync(d.id);
                                        }}
                                      >
                                        <RefreshCw size={14} className="min-[1360px]:hidden" />
                                        <span className="max-[1360px]:sr-only">同步目录</span>
                                      </Button>
                                      {canPlay && (
                                        <Button
                                          variant="outline"
                                          size="sm"
                                          title="视频诊断"
                                          aria-label={`视频诊断 ${d.name}`}
                                          onClick={(e) => {
                                            e.stopPropagation();
                                            setTestId(d.id);
                                          }}
                                        >
                                          <Activity size={14} className="min-[1360px]:hidden" />
                                          <span className="max-[1360px]:sr-only">视频诊断</span>
                                        </Button>
                                      )}
                                      <Button
                                        variant="outline"
                                        size="sm"
                                        title="详情与信令"
                                        aria-label={`详情与信令 ${d.name}`}
                                        onClick={(e) => {
                                          e.stopPropagation();
                                          setDiagDeviceId(d.id);
                                        }}
                                      >
                                        <FileText size={13} />
                                        <span className="max-[1360px]:sr-only">详情与信令</span>
                                      </Button>
                                      {canAdd && (
                                        <Button
                                          variant="ghost"
                                          size="sm"
                                          aria-label={`删除设备 ${d.name}`}
                                          title="删除设备"
                                          onClick={(e) => {
                                            e.stopPropagation();
                                            void deleteDeviceRow(d);
                                          }}
                                        >
                                          <Trash2 size={13} />
                                        </Button>
                                      )}
                                    </div>
                                  </td>
                                </tr>
                                    );
                                  })}
                                {devVirt.bottomSpacer > 0 && (
                                  <tr aria-hidden="true">
                                    <td
                                      colSpan={canAdd ? 7 : 6}
                                      style={{
                                        height: devVirt.bottomSpacer,
                                        padding: 0,
                                        border: 0,
                                      }}
                                    />
                                  </tr>
                                )}
                              </>
                            )}
                          </tbody>
                        </table>
                      </div>
                    )}

                    {!error && results?.length === 0 && (
                      <EmptyState
                        icon={<Server size={20} />}
                        title={(devCounts?.total ?? rows?.length ?? 0) > 0 ? "未找到匹配设备" : "暂无国标设备档案"}
                        description={
                          (devCounts?.total ?? rows?.length ?? 0) > 0
                            ? "当前筛选条件没有匹配项，可清空筛选查看全部设备。"
                            : canAdd
                              ? "先登记设备档案，再在顶栏「SIP 设置」中配置接入密码即可上线。"
                              : "请联系管理员为您所在角色分配设备或通道范围。"
                        }
                        action={
                          (devCounts?.total ?? rows?.length ?? 0) > 0 ? (
                            <Button
                              size="sm"
                              variant="outline"
                              onClick={() => {
                                search("");
                                setStatusFilter("all");
                                setDevPage(1);
                              }}
                            >
                              清空筛选
                            </Button>
                          ) : canAdd ? (
                            <Button size="sm" onClick={openAddDevice}>
                              <Plus size={14} />
                              登记第一台设备
                            </Button>
                          ) : undefined
                        }
                      />
                    )}

                    <PaginationBar
                      total={currentPage?.total ?? null}
                      unit="台设备"
                      page={devPage}
                      pageSize={devPageSize}
                      onPageChange={setDevPage}
                      onPageSizeChange={(sz) => {
                        setDevPageSize(sz);
                        setDevPage(1);
                      }}
                      extra={
                        <>
                          {devCounts && currentPage && devCounts.total !== currentPage.total
                            ? `（全部 ${devCounts.total} 台）`
                            : ""}
                          <span
                            className="ml-2"
                            title="通过 SSE 实时增量同步，断线重连自动执行一致性校验"
                          >
                            {sseState === "reconnecting"
                              ? "增量连接重连中…"
                              : sseState === "live"
                                ? `实时增量 #${syncSeq}`
                                : "连接增量通道…"}
                          </span>
                        </>
                      }
                    />
                  </>
                )}
              </div>
            )}

            <Suspense fallback={null}>
              {onvifOpen && (
                <OnvifDiscoverDialog
                  open={onvifOpen}
                  onClose={() => setOnvifOpen(false)}
                  onEnrolled={() => {
                    setDeviceProto("onvif");
                    setOnvifRev((n) => n + 1);
                    void load();
                  }}
                />
              )}
            </Suspense>

            {testDevice && canPlay && (
              <Suspense fallback={<span role="status">正在加载视频诊断…</span>}>
                <VideoDiagnostic
                  key={testDevice.id}
                  device={testDevice}
                  close={() => setTestId(null)}
                  logs={() => {
                    setTestId(null);
                    setDiagDeviceId(testDevice.id);
                  }}
                />
              </Suspense>
            )}
            <SipLogsDrawer
              device={diagDevice}
              canAdd={canAdd}
              onRefreshDevices={() => void load()}
              onClose={() => setDiagDeviceId(null)}
            />

            <AiDrawer
              open={aiOpen}
              canConfig={canUsers || canSip}
              activeTab={tab}
              activeDeviceId={
                diagDevice?.id ?? results?.[selectedDeviceIdx]?.id ?? ""
              }
              onClose={() => setAiOpen(false)}
              onNavigate={(t) => view(t)}
            />
          </Suspense>

          {canPlay && (
            <ShareDialog
              open={shareOpen}
              initialChannelId={shareChannelId}
              channels={channels}
              onClose={() => setShareOpen(false)}
            />
          )}

          <dialog ref={modal} aria-label="添加国标设备">
            <form
              onSubmit={async (e) => {
                e.preventDefault();
                const form = e.currentTarget;
                try {
                  await api(
                    "devices",
                    Object.fromEntries(new FormData(form)),
                  );
                  modal.current?.close();
                  form.reset();
                  load();
                } catch (err) {
                  warn((err as Error).message);
                }
              }}
            >
              <div className="row">
                <h1>添加国标设备</h1>
                <button
                  type="button"
                  className="icon-btn"
                  aria-label="关闭"
                  onClick={() => modal.current?.close()}
                >
                  <X size={16} />
                </button>
              </div>
              <p>登记后请在顶栏「SIP 设置」中为该设备配置接入密码。</p>
              <label>
                设备名称
                <Input
                  name="name"
                  required
                  maxLength={80}
                  placeholder="例如：北门入口 IPC"
                />
              </label>
              <label>
                20 位国标编号
                <Input
                  name="id"
                  className="mono"
                  inputMode="numeric"
                  pattern="[0-9]{20}"
                  required
                  maxLength={20}
                  placeholder="34020000001320000001"
                />
              </label>
              {issue && <p role="alert">{issue}</p>}
              <div className="flex justify-end gap-2 mt-5">
                <Button
                  type="button"
                  variant="ghost"
                  onClick={() => modal.current?.close()}
                >
                  取消
                </Button>
                <Button type="submit">保存设备</Button>
              </div>
            </form>
          </dialog>
          <dialog ref={pwModal} aria-labelledby="pw-modal-title">
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void submitSelfPassword(e.currentTarget);
              }}
            >
              <div className="row">
                <h1 id="pw-modal-title">修改登录密码</h1>
                <button
                  type="button"
                  className="icon-btn"
                  aria-label="关闭"
                  onClick={() => pwModal.current?.close()}
                >
                  <X size={16} />
                </button>
              </div>
              <p>当前登录账户：{user}。新密码长度须为 12–128 位。</p>
              <label>
                当前密码
                <Input
                  name="current_password"
                  type="password"
                  autoComplete="current-password"
                  required
                />
              </label>
              <label>
                新密码（至少 12 位）
                <Input
                  name="new_password"
                  type="password"
                  autoComplete="new-password"
                  minLength={12}
                  maxLength={128}
                  required
                />
              </label>
              <label>
                确认新密码
                <Input
                  name="confirm_password"
                  type="password"
                  autoComplete="new-password"
                  minLength={12}
                  maxLength={128}
                  required
                />
              </label>
              {pwErr && <p role="alert">{pwErr}</p>}
              <div className="flex justify-end gap-2 mt-5">
                <Button
                  type="button"
                  variant="ghost"
                  onClick={() => pwModal.current?.close()}
                >
                  取消
                </Button>
                <Button type="submit" disabled={pwBusy}>
                  {pwBusy ? "保存中…" : "确认修改"}
                </Button>
              </div>
            </form>
          </dialog>
        </main>
      </div>

      <ConfirmDialogHost />

      <CommandPalette
        open={cmdkOpen}
        pages={navDefs}
        actions={quickActions}
        devices={rows ?? []}
        channels={channels}
        canPlay={canPlay}
        onClose={() => setCmdkOpen(false)}
        onSelectPage={(id) => {
          if (id === "live") choose(null);
          view(id);
        }}
        onSelectDevice={(id) => {
          setDeviceProto("gb28181");
          view("devices");
          setDiagDeviceId(id);
        }}
        onPlayChannel={(ch) => {
          choose(ch);
          view("live");
        }}
      />

      {helpOpen && (
        <div
          className="cmdk-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="键盘快捷键帮助"
          onClick={(e) => {
            if (e.target === e.currentTarget) setHelpOpen(false);
          }}
        >
          <div className="cmdk-box">
            <div className="cmdk-head">
              <HelpCircle size={16} />
              <strong className="flex-1 text-sm text-foreground">
                键盘快捷键
              </strong>
              <button
                type="button"
                className="icon-btn"
                aria-label="关闭快捷键帮助"
                onClick={() => setHelpOpen(false)}
              >
                <X size={16} />
              </button>
            </div>
            <div className="p-4 flex flex-col gap-2 text-xs">
              {[
                [
                  "Ctrl / ⌘ K",
                  "打开全局命令面板（跳转页面、快捷操作、设备与通道预览）",
                ],
                ["J / K", "在国标设备列表中下移 / 上移选中行"],
                ["Enter", "打开当前选中设备的详情与 SIP 诊断抽屉"],
                ["双击视频画面", "实时监控墙放大单画面，再次双击恢复分屏布局"],
                ["Esc", "关闭当前弹窗、抽屉或帮助层"],
                ["?", "打开 / 关闭快捷键帮助"],
              ].map(([k, desc]) => (
                <div
                  key={k}
                  className="flex items-center justify-between gap-4 py-1.5 border-b last:border-b-0"
                >
                  <kbd>{k}</kbd>
                  <span className="text-muted-foreground text-right">
                    {desc}
                  </span>
                </div>
              ))}
            </div>
          </div>
        </div>
      )}
    </>
  );
}

function App() {
  const shareToken = new URLSearchParams(location.search).get("share");
  const [me, set] = useState<Me>(),
    [error, fail] = useState(false);
  useEffect(() => {
    if (shareToken) return;
    api<Me>("me")
      .then(set)
      .catch(() => fail(true));
  }, [shareToken]);
  if (shareToken)
    return (
      <Suspense fallback={<div className="empty">正在加载分享播放器…</div>}>
        <PublicShare token={shareToken} />
      </Suspense>
    );
  if (error)
    return (
      <EmptyState
        icon={<Server size={20} />}
        title="无法连接管理服务"
        description="请确认 Rust WVP 后端正在运行，然后重新连接。"
        action={<Button onClick={() => location.reload()}>重新连接</Button>}
      />
    );
  return !me ? (
    <EmptyState
      icon={<Scan size={20} />}
      title="正在读取平台配置…"
      description="正在检查会话状态与权限范围"
    />
  ) : me.user ? (
    <FirstFrameProvider key={me.user} user={me.user}>
      <Devices
        user={me.user}
        permissions={me.permissions ?? ["device:list", "live:play"]}
      />
    </FirstFrameProvider>
  ) : (
    <Access setup={me.setup} />
  );
}

createRoot(document.getElementById("root")!).render(<App />);
