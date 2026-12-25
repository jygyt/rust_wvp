import { lazy, Suspense, useEffect, useState, useRef } from "react";
import { createRoot } from "react-dom/client";
import { SipSettings } from "./sip-settings";
import { LiveSessions } from "./sessions";
import { ShareDialog } from "./shares";
import { SipLogsDrawer } from "./sip-logs-drawer";
import { Catalog, phases, type Channel } from "./catalog";
import { CommandPalette, type NavItem } from "./command-palette";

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
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import "@fontsource/ibm-plex-sans/latin-500.css";
import "@fontsource/ibm-plex-mono/latin-400.css";
import "./style.css";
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
function Status({ status }: { status: Device["status"] }) {
  const [Icon, label] = statuses[status] ?? statuses.unconfigured;
  return (
    <span className={"presence " + status}>
      <Icon size={15} />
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
        <Scan size={32} />
        <Video size={16} fill="currentColor" />
      </span>
      WVP <i />
      视频管理平台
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
    <div className="themes">
      {[Monitor, Sun, Moon].map((Icon, i) => {
        const value = ["system", "light", "dark"][i];
        const name = ["跟随系统", "浅色", "深色"][i];
        return (
          <button
            key={value}
            title={name}
            aria-label={name}
            aria-pressed={theme === value}
            onClick={() => set(value)}
          >
            <Icon size={16} />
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
            strokeOpacity=".19"
            fill="none"
          />
        </pattern>
        <linearGradient id="beam" x2="0" y2="1">
          <stop stopColor="#76e9ff" stopOpacity=".6" />
          <stop offset="1" stopColor="#439dff" stopOpacity=".04" />
        </linearGradient>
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
          <path d={"M-41 0v" + h + "l41 23 41 -23v-" + h} fill="#123c87" />
          <path d={"M0 23v" + h + "l41 -23v-" + h} fill="#0b285c" />
          <path d="M-41 0L0 -23 41 0 0 23Z" fill="#2456a6" />
          {Array.from({ length: Math.floor(h / 11) }, (_, k) => (
            <path
              key={k}
              d={"M-34 " + (10 + k * 11) + "l28 16m12 0l28 -16"}
              strokeOpacity=".56"
              strokeDasharray="5 3"
            />
          ))}
          {[1, 4, 5].includes(i) && (
            <>
              <path d="M0 0V-40" strokeDasharray="2 2" stroke="#70faff" />
              <circle
                cy="-40"
                r="9"
                fill="#59faff"
                fillOpacity=".15"
                stroke="#59faff"
              />
              <circle cy="-40" r="3" fill="white" />
            </>
          )}
        </g>
      ))}
      <ellipse
        cx="294"
        cy="301"
        rx="84"
        ry="43"
        stroke="#62daff"
        strokeDasharray="5 5"
        fill="#24aef9"
        fillOpacity=".14"
      />
      <path d="M290 174L210 301Q294 390 378 301L311 174" fill="url(#beam)" />
      <g transform="translate(300 144)" stroke="#bbecff" strokeWidth="2">
        <path d="M-54 -12v25a54 27 0 0 0 108 0v-25" fill="#3276ce" />
        <ellipse cy="-12" rx="54" ry="26" fill="#7dbbff" />
        <path d="M-40 27a40 40 0 0 0 80 0q-40 21 -80 0" fill="#092356" />
        <circle cx="12" cy="51" r="10" fill="#1563c2" />
        <circle cx="12" cy="51" r="4" fill="#84fcff" />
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
            <div>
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
              <div>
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
                    type="button"
                    onClick={() => toggle(!show)}
                  >
                    {show ? <EyeOff /> : <Eye />}
                  </button>
                )}
              </div>
            </label>
          ))}
          {error && <p role="alert">{error}</p>}
          <Button disabled={busy} className="w-full mt-6 h-11">
            {busy ? "请稍候…" : setup ? "创建管理员" : "登录"}
            <ArrowRight />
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
    [liveAlarm, setLiveAlarm] = useState<{
      id: string;
      device_id: string;
      channel_id: string;
      description: string;
      alarm_time: string;
    } | null>(null),
    [deviceProto, setDeviceProto] = useState<"gb28181" | "jt808" | "onvif" | "vendor">("gb28181"),
    [onvifOpen, setOnvifOpen] = useState(false),
    [aiOpen, setAiOpen] = useState(false),
    [initial, choose] = useState<Channel | null>(null),
    [diagDeviceId, setDiagDeviceId] = useState<string | null>(null),
    needChannels =
      cmdkOpen ||
      tab === "catalog" ||
      tab === "streams" ||
      tab === "cascade" ||
      (tab === "devices" && deviceProto !== "gb28181") ||
      tab === "live" ||
      tab === "records" ||
      tab === "access",
    [channels, setChannels] = useState<Channel[]>([]),
    [feedback, notice] = useState(""),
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
    );
  async function sync(id: string) {
    notice("");
    try {
      await api("devices/" + id + "/catalog", {});
      await load();
    } catch (e) {
      notice((e as Error).message);
    }
  }
  const [rows, set] = useState<Device[]>(),
    [q, search] = useState(""),
    [error, fail] = useState(""),
    [issue, warn] = useState("");
  const modal = useRef<HTMLDialogElement>(null),
    input = useRef<HTMLInputElement>(null);
  function view(next: string) {
    setTab(next);
    const target = "/" + next;
    if (window.location.pathname !== target) {
      window.history.pushState(null, "", target);
    }
  }
  useEffect(() => {
    const onPop = () => setTab(tabFromPath());
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);
  useEffect(() => {
    localStorage.setItem("wvp.sidebar", sidebarOpen ? "1" : "0");
  }, [sidebarOpen]);
  useEffect(() => {
    if (typeof EventSource === "undefined") return;
    const es = new EventSource("/api/v1/events");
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
    return () => es.close();
  }, []);
  const [updated, stamp] = useState("");
  const request = useRef(0);
  async function load() {
    const seq = ++request.current;
    try {
      const [data, items] = await Promise.all([
        api<Device[]>("devices"),
        needChannels ? api<Channel[]>("channels") : Promise.resolve(null),
      ]);
      if (seq !== request.current) return;
      set(data);
      if (items) setChannels(items);
      fail("");
      stamp(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      if (seq === request.current) fail((e as Error).message);
    }
  }
  useEffect(() => {
    load();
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
      }
    }
    window.addEventListener("keydown", key);
    function refresh() {
      if (!document.hidden) void load();
    }
    const timer = setInterval(refresh, 10000);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      ++request.current;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", refresh);
      window.removeEventListener("keydown", key);
    };
  }, [needChannels]);
  const results = rows?.filter((d) => {
    const matchText = (d.id + d.name)
      .toLowerCase()
      .includes(q.toLowerCase().trim());
    if (!matchText) return false;
    if (statusFilter === "all") return true;
    if (statusFilter === "issues")
      return d.status === "offline" || ["partial", "failed"].includes(d.sync);
    return d.status === statusFilter;
  });
  const diagDevice =
    (diagDeviceId && rows?.find((d) => d.id === diagDeviceId)) || null;
  useEffect(() => {
    function nav(e: KeyboardEvent) {
      if (tab !== "devices" || modal.current?.open || diagDeviceId || shareOpen)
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
      if (!results?.length) return;
      if (e.key === "j" || e.key === "J") {
        e.preventDefault();
        setSelectedDeviceIdx((i) => Math.min(results.length - 1, i + 1));
      } else if (e.key === "k" || e.key === "K") {
        e.preventDefault();
        setSelectedDeviceIdx((i) => Math.max(0, i - 1));
      } else if (e.key === "Enter" && results[selectedDeviceIdx]) {
        const d = results[selectedDeviceIdx];
        setDiagDeviceId(d.id);
      }
    }
    window.addEventListener("keydown", nav);
    return () => window.removeEventListener("keydown", nav);
  }, [tab, results, selectedDeviceIdx, diagDeviceId, shareOpen]);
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
      notice(`已批量更新 ${ids.length} 台设备配置`);
      await load();
    } catch (e) {
      notice((e as Error).message);
    } finally {
      setBatchBusy(false);
    }
  }
  function open() {
    warn("");
    modal.current?.showModal();
  }
  const navItems: NavItem[] = [
    { id: "overview", label: "运行概览", group: "值守监控" },
    ...(canPlay
      ? [
          { id: "live", label: "实时监控", group: "值守监控" },
          { id: "records", label: "录像回放", group: "值守监控" },
        ]
      : []),
    { id: "alarms", label: "告警中心", group: "值守监控" },
    { id: "map", label: "电子地图", group: "值守监控" },
    { id: "devices", label: "设备接入", group: "接入管理" },
    { id: "catalog", label: "通道目录", group: "接入管理" },
    { id: "streams", label: "推拉流管理", group: "接入管理" },
    { id: "media", label: "媒体节点", group: "互联与媒体" },
    { id: "cascade", label: "国标级联", group: "互联与媒体" },
    ...(canUsers
      ? [
          { id: "access", label: "访问权限", group: "系统与安全" },
          { id: "audit", label: "审计日志", group: "系统与安全" },
        ]
      : []),
    ...(canUsers || canSip
      ? [{ id: "security", label: "安全与国密", group: "系统与安全" }]
      : []),
  ];
  const navGroups = Array.from(new Set(navItems.map((n) => n.group)));
  return (
    <>
      <header className="bar">
        <div className="flex items-center gap-2">
          <Button
            size="sm"
            variant="ghost"
            aria-label="折叠或展开导航栏"
            aria-pressed={sidebarOpen}
            onClick={() => setSidebarOpen((v) => !v)}
          >
            <PanelLeft size={16} />
          </Button>
          <Brand />
        </div>
        <div className="flex items-center gap-2">
          <Button
            size="sm"
            variant="outline"
            onClick={() => setCmdkOpen(true)}
            title="全局搜索与跳转 (Ctrl/⌘ K)"
          >
            <Search size={14} />
            搜索
            <kbd className="mono text-xs opacity-70 ml-1">⌘K</kbd>
          </Button>
          <Button
            size="sm"
            variant="ghost"
            aria-label="快捷键帮助"
            title="快捷键帮助 (?)"
            onClick={() => setHelpOpen((v) => !v)}
          >
            <HelpCircle size={15} />
          </Button>
          <Button
            size="sm"
            variant="outline"
            onClick={() => setAiOpen((v) => !v)}
          >
            <Bot size={15} />
            AI 助手
          </Button>
          <Theme />
          <Button
            variant="ghost"
            onClick={() =>
              api("logout", {})
                .then(() => location.reload())
                .catch((e) => fail(e.message))
            }
          >
            {user}
            <LogOut />
          </Button>
        </div>
      </header>
      <div className={"shell" + (sidebarOpen ? "" : " collapsed")}>
        {sidebarOpen && (
          <aside className="side-nav" aria-label="主导航">
            {navGroups.map((grp) => (
              <div key={grp} className="side-group">
                <div className="side-group-title">{grp}</div>
                {navItems
                  .filter((n) => n.group === grp)
                  .map((n) => (
                    <button
                      key={n.id}
                      type="button"
                      className={"side-item" + (tab === n.id ? " active" : "")}
                      aria-current={tab === n.id ? "page" : undefined}
                      onClick={() => {
                        if (n.id === "live") choose(null);
                        view(n.id);
                      }}
                    >
                      {n.label}
                    </button>
                  ))}
              </div>
            ))}
          </aside>
        )}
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
        <div className="row">
          <h1>
            {tab === "overview"
              ? "运行概览"
              : tab === "live"
                ? "实时监控"
                : tab === "records"
                  ? "录像回放"
                  : tab === "access"
                    ? "访问权限"
                    : tab === "audit"
                      ? "审计日志"
                      : tab === "catalog"
                        ? "通道目录"
                        : tab === "streams"
                          ? "推拉流管理"
                          : tab === "alarms"
                            ? "告警中心"
                            : tab === "map"
                              ? "电子地图"
                              : tab === "media"
                                ? "媒体节点"
                                : tab === "cascade"
                                  ? "国标级联"
                                  : tab === "security"
                                    ? "安全与国密"
                                    : "国标设备"}
          </h1>
          <div className="flex flex-wrap gap-2 justify-end">
            {canPlay && (
              <Button
                variant="outline"
                onClick={() => {
                  setShareChannelId(undefined);
                  setShareOpen(true);
                }}
              >
                <Link2 />
                分享管理
              </Button>
            )}
            {canPlay && <LiveSessions channels={channels} />}
            {canSip && <SipSettings devices={rows ?? []} reload={load} />}
            <Button variant="outline" onClick={() => view("media")}>
              <Server />
              媒体节点
            </Button>
            {canAdd && (
              <Button onClick={open}>
                <Plus />
                添加设备
              </Button>
            )}
          </div>
        </div>
        <p>
          GB/T 28181 ·{" "}
          {rows
            ? `${rows.filter((d) => d.status === "online").length} / ${rows.length} 台在线`
            : "—"}{" "}
          {updated && ` · 上次更新 ${updated}`}
        </p>
        {feedback && <p role="alert">{feedback}</p>}
        <Suspense fallback={<div className="empty">正在加载视图模块…</div>}>
        {tab === "overview" ? (
          <Overview
            canUsers={canUsers}
            canPlay={canPlay}
            canAdd={canAdd}
            onDrillDevices={(filter) => {
              setStatusFilter(filter);
              setSelectedDeviceIdx(0);
              view("devices");
            }}
            onOpenSipLogs={(d) => setDiagDeviceId(d.id)}
            onOpenAudit={() => view("audit")}
            onOpenLive={() => {
              choose(null);
              view("live");
            }}
            onAddDevice={open}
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
          />
        ) : tab === "live" && canPlay ? (
          <>
            {error && (
              <p role="alert">
                {error}，目录未更新。<button onClick={load}>重试</button>
              </p>
            )}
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
            onOpenRecords={() => view("records")}
            onRefreshDevices={() => void load()}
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
            {error && (
              <p role="alert">
                {error}，目录未更新。<button onClick={load}>重试</button>
              </p>
            )}
            <Catalog
              devices={rows ?? []}
              channels={channels}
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
              reload={() => void load()}
            />
          </>
        ) : (
          <div className="panel">
            <div className="px-4 pt-3 pb-2 border-b flex flex-wrap items-center gap-2">
              <div className="filter-chips" role="group" aria-label="接入协议切换">
                <button
                  type="button"
                  aria-pressed={deviceProto === "gb28181"}
                  onClick={() => setDeviceProto("gb28181")}
                >
                  国标 GB/T 28181 ({rows?.length ?? "—"})
                </button>
                <button
                  type="button"
                  aria-pressed={deviceProto === "jt808"}
                  onClick={() => setDeviceProto("jt808")}
                >
                  车载部标 JT/T 808
                </button>
                <button
                  type="button"
                  aria-pressed={deviceProto === "onvif"}
                  onClick={() => setDeviceProto("onvif")}
                >
                  ONVIF 摄像机
                </button>
                <button
                  type="button"
                  aria-pressed={deviceProto === "vendor"}
                  onClick={() => setDeviceProto("vendor")}
                >
                  厂商 SDK / ISUP
                </button>
              </div>
              {canAdd && (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => setOnvifOpen(true)}
                >
                  ONVIF 发现与接入
                </Button>
              )}
            </div>
            {deviceProto === "jt808" ? (
              <Jt808Panel
                canAdd={canAdd}
                canPlay={canPlay}
                channels={channels}
                onPlay={(channel) => {
                  choose(channel);
                  view("live");
                }}
                onChanged={() => void load()}
              />
            ) : deviceProto === "onvif" ? (
              <OnvifPanel
                canAdd={canAdd}
                canPlay={canPlay}
                channels={channels}
                onPlay={(channel) => {
                  choose(channel);
                  view("live");
                }}
                onOpenDiscover={() => setOnvifOpen(true)}
                onChanged={() => void load()}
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
                onChanged={() => void load()}
              />
            ) : (
              <>
            <div className="filter-bar">
              <div className="search-box">
                <Search size={15} />
                <Input
                  aria-label="搜索设备"
                  ref={input}
                  value={q}
                  onChange={(e) => {
                    search(e.target.value);
                    setSelectedDeviceIdx(0);
                  }}
                  placeholder="搜索设备名称或编号"
                />
              </div>
              <div className="filter-chips" role="group" aria-label="状态筛选">
                {(
                  [
                    ["all", "全部"],
                    ["issues", "异常"],
                    ["online", "在线"],
                    ["offline", "离线"],
                    ["pending", "等待注册"],
                    ["unconfigured", "未配置"],
                  ] as const
                ).map(([key, label]) => (
                  <button
                    key={key}
                    type="button"
                    aria-pressed={statusFilter === key}
                    onClick={() => {
                      setStatusFilter(key);
                      setSelectedDeviceIdx(0);
                    }}
                  >
                    {label}
                  </button>
                ))}
              </div>
              <kbd>Ctrl K · J/K · Enter</kbd>
              <Button
                size="sm"
                variant="outline"
                onClick={() => {
                  window.location.href = "/api/v1/devices/export";
                }}
              >
                导出 CSV
              </Button>
            </div>
            {canAdd && selectedIds.size > 0 && (
              <div className="filter-bar border-t">
                <span className="text-sm font-medium">
                  已选 {selectedIds.size} 台设备
                </span>
                <select
                  className="policy"
                  aria-label="批量目标网域"
                  value={batchZone}
                  onChange={(e) => setBatchZone(e.target.value)}
                >
                  <option value="lan">内网 (lan)</option>
                  <option value="wan">公网 (wan)</option>
                  <option value="vpn">专网 (vpn)</option>
                  <option value="gatekeeper">网闸 (gatekeeper)</option>
                </select>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={batchBusy}
                  onClick={() => void runBatchConfig({ network_zone: batchZone })}
                >
                  批量设网域
                </Button>
                <select
                  className="policy"
                  aria-label="批量传输模式"
                  value={batchRtp}
                  onChange={(e) => setBatchRtp(e.target.value)}
                >
                  <option value="udp">UDP</option>
                  <option value="tcp_passive">TCP 被动</option>
                  <option value="tcp_active">TCP 主动</option>
                </select>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={batchBusy}
                  onClick={() => void runBatchConfig({ rtp_mode: batchRtp })}
                >
                  批量设传输
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => setSelectedIds(new Set())}
                >
                  取消选择
                </Button>
              </div>
            )}
            {error && (
              <p role="alert">
                {error}，设备状态未更新。<button onClick={load}>重试</button>
              </p>
            )}
            {(!error || rows) && (
              <div className="scroll">
                <table>
                  <thead>
                    <tr>
                      {canAdd && (
                        <th style={{ width: 34 }}>
                          <input
                            type="checkbox"
                            aria-label="全选当前设备"
                            checked={
                              Boolean(results?.length) &&
                              results!.every((d) => selectedIds.has(d.id))
                            }
                            onChange={(e) => {
                              if (e.target.checked && results) {
                                setSelectedIds(new Set(results.map((d) => d.id)));
                              } else {
                                setSelectedIds(new Set());
                              }
                            }}
                          />
                        </th>
                      )}
                      <th>设备名称</th>
                      <th>国标编号</th>
                      <th>登记时间</th>
                      <th>接入状态</th>
                      <th>目录同步</th>
                      <th>操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {!rows
                      ? [1, 2, 3].map((i) => (
                          <tr key={i}>
                            {(canAdd ? [1, 2, 3, 4, 5, 6, 7] : [1, 2, 3, 4, 5, 6]).map(
                              (j) => (
                                <td key={j}>
                                  <div className="skeleton" />
                                </td>
                              ),
                            )}
                          </tr>
                        ))
                      : results?.map((d, idx) => (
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
                                      if (e.target.checked) next.add(d.id);
                                      else next.delete(d.id);
                                      return next;
                                    });
                                  }}
                                />
                              </td>
                            )}
                            <td>
                              <Cctv size={16} />
                              {d.name}
                            </td>
                            <td>
                              <button
                                type="button"
                                className="copy-id mono"
                                title="复制国标编号"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void copyDeviceId(d.id);
                                }}
                              >
                                {d.id}
                                {copiedId === d.id ? (
                                  <Check size={13} />
                                ) : (
                                  <Copy size={13} />
                                )}
                              </button>
                            </td>
                            <td>
                              {new Date(
                                d.created.replace(" ", "T") + "Z",
                              ).toLocaleString("zh-CN", { hour12: false })}
                            </td>
                            <td>
                              <Status status={d.status} /> {d.transport}
                            </td>
                            <td>{phases[d.sync]}</td>
                            <td>
                              <div className="ov-row-actions">
                                <Button
                                  variant="outline"
                                  size="sm"
                                  disabled={
                                    !canAdd ||
                                    d.status !== "online" ||
                                    ["queued", "syncing"].includes(d.sync)
                                  }
                                  onClick={() => sync(d.id)}
                                >
                                  同步目录
                                </Button>
                                <Button
                                  variant="outline"
                                  size="sm"
                                  onClick={() => setDiagDeviceId(d.id)}
                                >
                                  <FileText size={14} />
                                  详情/信令
                                </Button>
                              </div>
                            </td>
                          </tr>
                        ))}
                  </tbody>
                </table>
              </div>
            )}
            {!error && results?.length === 0 && (
              <div className="empty">
                <Server />
                {rows?.length ? "未找到匹配设备" : "暂无可见设备档案"}
                {!rows?.length && (
                  <span>
                    {canAdd
                      ? "先登记设备，再在 SIP 设置中配置接入密码。"
                      : "请联系管理员为您所在角色分配设备或通道范围。"}
                  </span>
                )}
                {(rows?.length || canAdd) && (
                  <Button
                    variant="outline"
                    onClick={
                      rows?.length
                        ? () => {
                            search("");
                            setStatusFilter("all");
                          }
                        : open
                    }
                  >
                    {rows?.length ? "清空筛选" : "登记第一台设备"}
                  </Button>
                )}
              </div>
            )}
            <footer>共 {results?.length ?? "—"} 台设备</footer>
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
                void load();
              }}
            />
          )}
        </Suspense>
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
          activeDeviceId={diagDevice?.id ?? results?.[selectedDeviceIdx]?.id ?? ""}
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
        <dialog ref={modal} aria-label="添加设备">
          <form
            onSubmit={async (e) => {
              e.preventDefault();
              const form = e.currentTarget;
              try {
                await api("devices", Object.fromEntries(new FormData(form)));
                modal.current?.close();
                form.reset();
                load();
              } catch (err) {
                warn((err as Error).message);
              }
            }}
          >
            <div className="row">
              <h1>添加设备</h1>
              <button
                type="button"
                aria-label="关闭"
                onClick={() => modal.current?.close()}
              >
                <X />
              </button>
            </div>
            <label>
              设备名称
              <Input
                name="name"
                required
                maxLength={80}
                placeholder="例如，北门入口"
              />
            </label>
            <label>
              国标编号
              <Input
                name="id"
                inputMode="numeric"
                pattern="[0-9]{20}"
                required
                maxLength={20}
                placeholder="20 位数字"
              />
            </label>
            {issue && <p role="alert">{issue}</p>}
            <Button className="mt-6 w-full">保存设备</Button>
          </form>
        </dialog>
      </main>
      </div>
      <CommandPalette
        open={cmdkOpen}
        pages={navItems}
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
              <strong className="flex-1 text-sm">键盘快捷键</strong>
              <button
                type="button"
                aria-label="关闭快捷键帮助"
                onClick={() => setHelpOpen(false)}
              >
                <X size={16} />
              </button>
            </div>
            <div className="p-4 flex flex-col gap-2 text-xs">
              {[
                ["Ctrl / ⌘ K", "打开全局搜索命令面板（跳转页面/设备/起播通道）"],
                ["J / K", "在设备列表中下移 / 上移选中行"],
                ["Enter", "打开当前选中设备的详情与 SIP 诊断抽屉"],
                ["双击视频画面", "实时监控墙放大单画面，再次双击恢复原分屏布局"],
                ["Esc", "关闭当前弹窗或抽屉"],
                ["?", "打开 / 关闭此快捷键帮助"],
              ].map(([k, desc]) => (
                <div key={k} className="flex items-center justify-between gap-4 py-1 border-b">
                  <kbd className="mono px-1.5 py-0.5 border rounded">{k}</kbd>
                  <span className="text-muted-foreground">{desc}</span>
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
      <div className="empty">
        无法连接管理服务
        <Button onClick={() => location.reload()}>重新连接</Button>
      </div>
    );
  return !me ? (
    <div className="empty">正在读取平台配置…</div>
  ) : me.user ? (
    <Devices
      user={me.user}
      permissions={
        me.permissions ?? ["device:list", "live:play"]
      }
    />
  ) : (
    <Access setup={me.setup} />
  );
}
createRoot(document.getElementById("root")!).render(<App />);
