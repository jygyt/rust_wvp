import { useEffect, useMemo, useRef, useState } from "react";
import {
  CircleCheck,
  CircleOff,
  KeyRound,
  Plus,
  RefreshCw,
  Search,
  Shield,
  Trash2,
  Unplug,
  UserPlus,
  X,
} from "lucide-react";
import type { Channel } from "./catalog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Banner, EmptyState, PaginationBar } from "@/components/ui/primitives";

type DeviceItem = { id: string; name: string };
type RoleRow = {
  name: string;
  description: string;
  builtin: boolean;
  actions: string[];
  scopes: string[];
  users: string[];
};
type UserRow = {
  username: string;
  builtin: boolean;
  disabled: boolean;
  created: string;
  roles: string[];
  sessions: number;
};

const ACTION_META: readonly [string, string, string][] = [
  ["device:list", "查看设备与通道", "浏览已授权范围的设备状态与目录"],
  ["device:add", "登记与同步设备", "新增设备、手动同步目录与检测媒体节点"],
  ["live:play", "实时视频预览", "在已授权通道申请租约并拉流观看"],
  ["ptz:control", "云台与变焦控制", "对同一角色下已授权通道发送云台指令"],
  ["sip:configure", "SIP 接入设置", "需配合全局范围修改监听参数与设备密码"],
  ["user:manage", "访问权限管理", "需配合全局范围管理用户、角色与在线会话"],
];

const ACTION_LABELS = Object.fromEntries(
  ACTION_META.map(([code, label]) => [code, label]),
);

async function request<T>(path: string, data?: unknown): Promise<T> {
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
          400: "请检查名称格式、密码长度（至少 12 位）或授权范围",
          403: "没有权限执行此操作，或内置管理员不可修改",
          404: "目标用户或角色不存在",
          409: "该账户名称已存在",
        } as Record<number, string>
      )[res.status] ?? "权限服务请求失败",
    );
  }
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

function sameSet(a: string[], b: string[]) {
  if (a.length !== b.length) return false;
  const set = new Set(a);
  return b.every((x) => set.has(x));
}

export function AccessControl({
  currentUser,
  devices,
  channels,
}: {
  currentUser: string;
  devices: DeviceItem[];
  channels: Channel[];
}) {
  const [roles, setRoles] = useState<RoleRow[]>();
  const [users, setUsers] = useState<UserRow[]>();
  const [userTotal, setUserTotal] = useState<number | null>(null);
  const [userCounts, setUserCounts] = useState<{
    total: number;
    active: number;
    disabled: number;
  } | null>(null);
  const [userPage, setUserPage] = useState(1);
  const [userPageSize, setUserPageSize] = useState(25);
  const [userStatus, setUserStatus] = useState<"all" | "active" | "disabled">("all");
  const [allChannels, setAllChannels] = useState<Channel[]>(channels);
  const [selected, setSelected] = useState("administrator");
  const [creatingRole, setCreatingRole] = useState(false);
  const [draftName, setDraftName] = useState("");
  const [draftDesc, setDraftDesc] = useState("");
  const [draftActions, setDraftActions] = useState<string[]>([]);
  const [draftScopes, setDraftScopes] = useState<string[]>(["*"]);
  const [scopeFilter, setScopeFilter] = useState("");
  const [userFilter, setUserFilter] = useState("");
  const userReqSeq = useRef(0);

  const [busy, setBusy] = useState(false);
  const [savingRole, setSavingRole] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [stamp, setStamp] = useState("");

  const userModal = useRef<HTMLDialogElement>(null);
  const [editingUser, setEditingUser] = useState<UserRow | null>(null);
  const [formUsername, setFormUsername] = useState("");
  const [formPassword, setFormPassword] = useState("");
  const [formRoles, setFormRoles] = useState<string[]>([]);
  const [formDisabled, setFormDisabled] = useState(false);
  const [userIssue, setUserIssue] = useState("");
  const [savingUser, setSavingUser] = useState(false);

  useEffect(() => {
    if (channels.length) setAllChannels(channels);
  }, [channels]);

  async function loadUsersPage(
    p = userPage,
    ps = userPageSize,
    kw = userFilter,
    st = userStatus,
  ) {
    const seq = ++userReqSeq.current;
    const qs = new URLSearchParams({
      page: String(p),
      page_size: String(ps),
    });
    if (kw.trim()) qs.set("q", kw.trim());
    if (st !== "all") qs.set("status", st);
    const res = await request<
      | UserRow[]
      | {
          items: UserRow[];
          total: number;
          counts?: { total: number; active: number; disabled: number };
        }
    >("users?" + qs.toString());
    if (seq !== userReqSeq.current) return;
    if (Array.isArray(res)) {
      setUsers(res);
      setUserTotal(res.length);
    } else {
      setUsers(res.items);
      setUserTotal(res.total);
      if (res.counts) setUserCounts(res.counts);
    }
  }

  async function load(keepSelection = true) {
    setBusy(true);
    setError("");
    try {
      const [r, ch] = await Promise.all([
        request<RoleRow[]>("roles"),
        channels.length
          ? Promise.resolve(channels)
          : request<Channel[]>("channels").catch(() => []),
      ]);
      await loadUsersPage();
      setRoles(r);
      setAllChannels(ch);
      setStamp(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
      if (!keepSelection || (!creatingRole && !r.some((x) => x.name === selected))) {
        const first = r[0];
        if (first) applyRole(first);
      } else if (!creatingRole) {
        const found = r.find((x) => x.name === selected);
        if (found) applyRole(found);
      }
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  function applyRole(role: RoleRow) {
    setCreatingRole(false);
    setSelected(role.name);
    setDraftName(role.name);
    setDraftDesc(role.description);
    setDraftActions(role.actions);
    setDraftScopes(role.scopes.length ? role.scopes : []);
  }

  function startNewRole() {
    setCreatingRole(true);
    setSelected("");
    setDraftName("");
    setDraftDesc("");
    setDraftActions(["device:list", "live:play"]);
    setDraftScopes([]);
    setNotice("");
  }

  useEffect(() => {
    void load(false);
  }, []);

  useEffect(() => {
    void loadUsersPage(userPage, userPageSize, userFilter, userStatus).catch(
      (e) => setError((e as Error).message),
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [userPage, userPageSize, userFilter, userStatus]);

  const activeRole = creatingRole
    ? null
    : (roles?.find((r) => r.name === selected) ?? null);
  const locked = Boolean(activeRole?.builtin);
  const isGlobalScope = draftScopes.includes("*");

  const deviceNames = useMemo(
    () => new Map(devices.map((d) => [d.id, d.name])),
    [devices],
  );
  const channelMap = useMemo(
    () => new Map(allChannels.map((c) => [c.id, c])),
    [allChannels],
  );
  const channelsByDevice = useMemo(() => {
    const map = new Map<string, Channel[]>();
    for (const c of allChannels) {
      if (!map.has(c.device)) map.set(c.device, []);
      map.get(c.device)!.push(c);
    }
    return map;
  }, [allChannels]);

  function scopeLabel(s: string) {
    if (s === "*") return "全部设备与通道 (*)";
    if (s.startsWith("device:")) {
      const id = s.slice(7);
      const name = deviceNames.get(id);
      return name ? `整机 · ${name} (${id})` : `整机 · ${id}`;
    }
    const ch = channelMap.get(s);
    return ch ? `通道 · ${ch.name} (${ch.code})` : `通道 · ${s}`;
  }

  const baseActions = activeRole?.actions ?? [];
  const baseScopes = activeRole?.scopes ?? [];
  const addedActions = draftActions.filter((a) => !baseActions.includes(a));
  const removedActions = baseActions.filter((a) => !draftActions.includes(a));
  const addedScopes = draftScopes.filter((s) => !baseScopes.includes(s));
  const removedScopes = baseScopes.filter((s) => !draftScopes.includes(s));
  const descChanged =
    !creatingRole && activeRole
      ? draftDesc.trim() !== activeRole.description
      : Boolean(draftDesc.trim());
  const dirty =
    creatingRole ||
    descChanged ||
    !sameSet(draftActions, baseActions) ||
    !sameSet(draftScopes, baseScopes);

  const affectedUsers = activeRole?.users ?? [];
  const mayDisconnectLive =
    !creatingRole &&
    affectedUsers.length > 0 &&
    (removedActions.includes("live:play") || removedScopes.length > 0);

  async function saveRole() {
    if (locked) return;
    const name = draftName.trim();
    if (!name) {
      setError("请输入角色名称（2–32 个字符，不含空格）");
      return;
    }
    setSavingRole(true);
    setError("");
    setNotice("");
    try {
      await request("roles", {
        name,
        description: draftDesc.trim(),
        actions: draftActions,
        scopes: draftScopes,
      });
      setCreatingRole(false);
      setSelected(name);
      setNotice(
        affectedUsers.length
          ? `角色「${name}」已保存，已同步更新 ${affectedUsers.length} 个关联账户权限。`
          : `角色「${name}」已保存。`,
      );
      const r = await request<RoleRow[]>("roles");
      setRoles(r);
      await loadUsersPage();
      const saved = r.find((x) => x.name === name);
      if (saved) applyRole(saved);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setSavingRole(false);
    }
  }

  async function removeRole() {
    if (!activeRole || activeRole.builtin) return;
    setSavingRole(true);
    setError("");
    setNotice("");
    try {
      await request(`roles/${encodeURIComponent(activeRole.name)}/delete`, {});
      setNotice(`已删除角色「${activeRole.name}」并回收关联观看权限。`);
      await load(false);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setSavingRole(false);
    }
  }

  function openCreateUser() {
    setEditingUser(null);
    setFormUsername("");
    setFormPassword("");
    setFormRoles(
      roles?.find((r) => !r.builtin)?.name
        ? [roles.find((r) => !r.builtin)!.name]
        : [],
    );
    setFormDisabled(false);
    setUserIssue("");
    userModal.current?.showModal();
  }

  function openEditUser(u: UserRow) {
    setEditingUser(u);
    setFormUsername(u.username);
    setFormPassword("");
    setFormRoles(u.roles);
    setFormDisabled(u.disabled);
    setUserIssue("");
    userModal.current?.showModal();
  }

  async function submitUser(e: React.FormEvent) {
    e.preventDefault();
    setSavingUser(true);
    setUserIssue("");
    try {
      if (editingUser) {
        await request(`users/${encodeURIComponent(editingUser.username)}/access`, {
          roles: formRoles,
          disabled: formDisabled,
          password: formPassword || undefined,
        });
        setNotice(`已更新账户「${editingUser.username}」的访问权限。`);
      } else {
        await request("users", {
          username: formUsername.trim(),
          password: formPassword,
          roles: formRoles,
        });
        setNotice(`已创建账户「${formUsername.trim()}」。`);
      }
      userModal.current?.close();
      await load(true);
    } catch (err) {
      setUserIssue((err as Error).message);
    } finally {
      setSavingUser(false);
    }
  }

  async function kickAccount(u: UserRow) {
    setError("");
    setNotice("");
    try {
      const res = await request<{ revoked_leases: number }>(
        `users/${encodeURIComponent(u.username)}/kick`,
        {},
      );
      setNotice(
        `已将「${u.username}」踢下线，并断开 ${res.revoked_leases} 个实时观看租约。`,
      );
      await load(true);
    } catch (err) {
      setError((err as Error).message);
    }
  }

  const filteredDevices = devices.filter((d) => {
    const q = scopeFilter.trim().toLowerCase();
    if (!q) return true;
    if ((d.name + d.id).toLowerCase().includes(q)) return true;
    return (channelsByDevice.get(d.id) ?? []).some((c) =>
      (c.name + c.code).toLowerCase().includes(q),
    );
  });

  const filteredUsers = users;

  return (
    <div className="rbac-wrap">
      {notice && (
        <Banner variant="success" onDismiss={() => setNotice("")} className="mb-0">
          {notice}
        </Banner>
      )}
      {error && (
        <Banner variant="error" onRetry={() => void load(true)} className="mb-0">
          {error}
        </Banner>
      )}

      <div className="panel rbac-panel">
        <aside aria-label="角色列表">
          <div className="rbac-side-head">
            <span>角色列表 ({roles?.length ?? "—"})</span>
            <Button size="sm" variant="outline" onClick={startNewRole}>
              <Plus />
              新建角色
            </Button>
          </div>
          {!roles
            ? [1, 2].map((i) => <div key={i} className="skeleton my-2" />)
            : roles.map((r) => (
                <button
                  key={r.name}
                  type="button"
                  aria-pressed={!creatingRole && selected === r.name}
                  onClick={() => {
                    setNotice("");
                    applyRole(r);
                  }}
                >
                  <Shield size={15} />
                  <span>{r.name}</span>
                  {r.builtin && <em className="chip">内置</em>}
                  <b>{r.users.length}</b>
                </button>
              ))}
        </aside>

        <section className="rbac-editor">
          <div className="row rbac-head">
            <div className="rbac-fields">
              <label>
                角色标识
                <Input
                  value={draftName}
                  readOnly={!creatingRole}
                  onChange={(e) => setDraftName(e.target.value)}
                  maxLength={32}
                  placeholder="例如：east_operator"
                />
              </label>
              <label className="grow">
                职责说明
                <Input
                  value={draftDesc}
                  readOnly={locked}
                  onChange={(e) => setDraftDesc(e.target.value)}
                  maxLength={120}
                  placeholder="说明该角色的值守区域与职责"
                />
              </label>
            </div>
            <div className="flex items-center gap-2">
              <Button
                variant="outline"
                size="sm"
                disabled={busy}
                onClick={() => void load(true)}
              >
                <RefreshCw />
                刷新
              </Button>
              {activeRole && !activeRole.builtin && (
                <Button
                  variant="outline"
                  size="sm"
                  disabled={savingRole}
                  onClick={() => void removeRole()}
                >
                  <Trash2 />
                  删除角色
                </Button>
              )}
            </div>
          </div>

          <div className="rbac-columns">
            <div className="rbac-col">
              <h2>
                动作权限 <small>已选 {draftActions.length} 项</small>
              </h2>
              <p>同一角色下必须同时具备动作与目标范围才会放行，跨角色不会叠加放大。</p>
              <div className="rbac-list">
                {ACTION_META.map(([code, title, desc]) => {
                  const checked = draftActions.includes(code);
                  return (
                    <label key={code} className="rbac-check">
                      <input
                        type="checkbox"
                        disabled={locked}
                        checked={checked}
                        onChange={(e) =>
                          setDraftActions((prev) =>
                            e.target.checked
                              ? [...prev, code]
                              : prev.filter((x) => x !== code),
                          )
                        }
                      />
                      <div>
                        <div>
                          <strong>{title}</strong> <code>{code}</code>
                        </div>
                        <small>{desc}</small>
                      </div>
                    </label>
                  );
                })}
              </div>
            </div>

            <div className="rbac-col">
              <h2>
                设备与通道范围{" "}
                <small>{isGlobalScope ? "全局 *" : `${draftScopes.length} 项`}</small>
              </h2>
              <div className="rbac-scope-mode">
                <label className="rbac-check compact">
                  <input
                    type="radio"
                    name="scope-mode"
                    disabled={locked}
                    checked={isGlobalScope}
                    onChange={() => setDraftScopes(["*"])}
                  />
                  <span>全部设备与通道 (*)</span>
                </label>
                <label className="rbac-check compact">
                  <input
                    type="radio"
                    name="scope-mode"
                    disabled={locked}
                    checked={!isGlobalScope}
                    onChange={() =>
                      setDraftScopes((prev) => prev.filter((s) => s !== "*"))
                    }
                  />
                  <span>按设备或通道精细授权</span>
                </label>
              </div>

              {isGlobalScope ? (
                <div className="rbac-global-note">
                  该角色对当前及后续新增的全部设备与通道生效。`sip:configure` 与 `user:manage` 仅在全局范围下生效。
                </div>
              ) : (
                <>
                  <div className="rbac-search">
                    <Search size={15} />
                    <Input
                      aria-label="筛选授权设备或通道"
                      value={scopeFilter}
                      onChange={(e) => setScopeFilter(e.target.value)}
                      placeholder="筛选设备或通道名称、编号"
                    />
                  </div>
                  <div className="rbac-list rbac-scope-tree">
                    {!filteredDevices.length && (
                      <div className="empty py-6">
                        {devices.length
                          ? "没有匹配的设备或通道"
                          : "尚未登记设备，先添加设备并同步目录后再按通道分配范围。"}
                      </div>
                    )}
                    {filteredDevices.map((d) => {
                      const devToken = `device:${d.id}`;
                      const wholeDevice = draftScopes.includes(devToken);
                      const chList = channelsByDevice.get(d.id) ?? [];
                      return (
                        <div key={d.id} className="rbac-device-group">
                          <label className="rbac-check compact">
                            <input
                              type="checkbox"
                              disabled={locked}
                              checked={wholeDevice}
                              onChange={(e) =>
                                setDraftScopes((prev) => {
                                  const withoutChildren = prev.filter(
                                    (s) =>
                                      s !== "*" &&
                                      s !== devToken &&
                                      !chList.some((c) => c.id === s),
                                  );
                                  return e.target.checked
                                    ? [...withoutChildren, devToken]
                                    : withoutChildren;
                                })
                              }
                            />
                            <div>
                              <strong>{d.name}</strong> <code>整机 {d.id}</code>
                            </div>
                          </label>
                          {chList.length > 0 && (
                            <div className="rbac-channel-children">
                              {chList.map((c) => {
                                const checked =
                                  wholeDevice || draftScopes.includes(c.id);
                                return (
                                  <label key={c.id} className="rbac-check compact">
                                    <input
                                      type="checkbox"
                                      disabled={locked || wholeDevice}
                                      checked={checked}
                                      onChange={(e) =>
                                        setDraftScopes((prev) =>
                                          e.target.checked
                                            ? [
                                                ...prev.filter((s) => s !== "*"),
                                                c.id,
                                              ]
                                            : prev.filter((s) => s !== c.id),
                                        )
                                      }
                                    />
                                    <span>
                                      {c.name} <code>{c.code}</code>
                                    </span>
                                  </label>
                                );
                              })}
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                </>
              )}
            </div>
          </div>

          <div className="rbac-diff" role="status">
            {locked ? (
              <span>内置 `administrator` 角色固定拥有全部动作与全局 `*` 范围，不可修改或删除。</span>
            ) : (
              <>
                <div className="rbac-diff-lines">
                  <span>
                    <strong>受影响账户（{affectedUsers.length}）：</strong>
                    {creatingRole
                      ? "新建角色保存后可在下方分配给用户"
                      : affectedUsers.length
                        ? affectedUsers.join("、")
                        : "暂无关联账户"}
                  </span>
                  {dirty && (
                    <span>
                      <strong>本次变更：</strong>
                      {[
                        addedActions.length
                          ? `+动作[${addedActions.map((a) => ACTION_LABELS[a] ?? a).join("、")}]`
                          : "",
                        removedActions.length
                          ? `-动作[${removedActions.map((a) => ACTION_LABELS[a] ?? a).join("、")}]`
                          : "",
                        addedScopes.length
                          ? `+范围[${addedScopes.map(scopeLabel).join("、")}]`
                          : "",
                        removedScopes.length
                          ? `-范围[${removedScopes.map(scopeLabel).join("、")}]`
                          : "",
                        descChanged ? "更新职责说明" : "",
                      ]
                        .filter(Boolean)
                        .join("；") || "待填写角色信息"}
                    </span>
                  )}
                  {mayDisconnectLive && (
                    <span className="rbac-warn">
                      保存后将立即撤销受影响账户在移出范围上的实时观看租约并断开媒体连接。
                    </span>
                  )}
                </div>
                <div className="flex gap-2">
                  {!creatingRole && activeRole && dirty && (
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={savingRole}
                      onClick={() => applyRole(activeRole)}
                    >
                      还原
                    </Button>
                  )}
                  <Button
                    size="sm"
                    disabled={savingRole || !dirty}
                    onClick={() => void saveRole()}
                  >
                    {savingRole
                      ? "保存中…"
                      : creatingRole
                        ? "创建角色"
                        : "保存角色变更"}
                  </Button>
                </div>
              </>
            )}
          </div>
        </section>
      </div>

      <div className="panel">
        <div className="filter-bar">
          <div className="search-box">
            <Search size={15} />
            <Input
              aria-label="搜索用户账户"
              value={userFilter}
              onChange={(e) => {
                setUserFilter(e.target.value);
                setUserPage(1);
              }}
              placeholder="搜索账户名或角色"
            />
          </div>
          <div className="filter-chips" role="group" aria-label="账户状态">
            {(
              [
                ["all", "全部", userCounts?.total],
                ["active", "正常", userCounts?.active],
                ["disabled", "已禁用", userCounts?.disabled],
              ] as const
            ).map(([k, label, cnt]) => (
              <button
                key={k}
                type="button"
                aria-pressed={userStatus === k}
                onClick={() => {
                  setUserStatus(k);
                  setUserPage(1);
                }}
              >
                {label}
                {cnt !== undefined ? ` (${cnt})` : ""}
              </button>
            ))}
          </div>
          <span className="ml-auto text-xs text-muted-foreground">
            {stamp ? `${stamp} 更新` : ""}
          </span>
          <Button size="sm" onClick={openCreateUser}>
            <UserPlus />
            创建用户
          </Button>
        </div>
        <div className="scroll">
          <table>
            <thead>
              <tr>
                <th>账户名</th>
                <th>所属角色</th>
                <th>状态</th>
                <th className="num">在线会话</th>
                <th>创建时间</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {!users
                ? [1, 2].map((i) => (
                    <tr key={i}>
                      {[1, 2, 3, 4, 5, 6].map((j) => (
                        <td key={j}>
                          <div className="skeleton" />
                        </td>
                      ))}
                    </tr>
                  ))
                : filteredUsers?.map((u) => (
                    <tr key={u.username}>
                      <td className="mono">
                        {u.username}
                        {u.builtin && <em className="chip ml-2">内置</em>}
                        {u.username === currentUser && (
                          <em className="chip ml-1">当前</em>
                        )}
                      </td>
                      <td>
                        {u.roles.length ? (
                          <div className="flex flex-wrap gap-1">
                            {u.roles.map((r) => (
                              <span key={r} className="chip">
                                {r}
                              </span>
                            ))}
                          </div>
                        ) : (
                          <span className="text-muted-foreground">未分配角色</span>
                        )}
                      </td>
                      <td>
                        <span
                          className={
                            "presence " + (u.disabled ? "offline" : "online")
                          }
                        >
                          {u.disabled ? (
                            <CircleOff size={15} />
                          ) : (
                            <CircleCheck size={15} />
                          )}
                          {u.disabled ? "已禁用" : "正常"}
                        </span>
                      </td>
                      <td className="num">{u.sessions}</td>
                      <td className="mono">
                        {new Date(
                          u.created.replace(" ", "T") + "Z",
                        ).toLocaleString("zh-CN", { hour12: false })}
                      </td>
                      <td>
                        <div className="flex gap-2">
                          <Button
                            size="sm"
                            variant="outline"
                            onClick={() => openEditUser(u)}
                          >
                            <KeyRound />
                            配置权限
                          </Button>
                          {u.username !== currentUser && u.sessions > 0 && (
                            <Button
                              size="sm"
                              variant="outline"
                              onClick={() => void kickAccount(u)}
                            >
                              <Unplug />
                              踢下线
                            </Button>
                          )}
                        </div>
                      </td>
                    </tr>
                  ))}
            </tbody>
          </table>
        </div>
        {users && filteredUsers?.length === 0 && (
          <EmptyState
            compact
            title="未找到匹配账户"
            description="请调整搜索词或清空筛选查看全部系统账户。"
            action={
              <Button
                size="sm"
                variant="outline"
                onClick={() => {
                  setUserFilter("");
                  setUserStatus("all");
                  setUserPage(1);
                }}
              >
                清空筛选
              </Button>
            }
          />
        )}
        <PaginationBar
          total={userTotal}
          unit="个账户"
          page={userPage}
          pageSize={userPageSize}
          onPageChange={setUserPage}
          onPageSizeChange={(sz) => {
            setUserPageSize(sz);
            setUserPage(1);
          }}
        />
      </div>

      <dialog
        ref={userModal}
        className="sip-settings"
        aria-labelledby="user-modal-title"
      >
        <form onSubmit={(e) => void submitUser(e)}>
          <div className="row">
            <h1 id="user-modal-title">
              {editingUser
                ? `配置账户 · ${editingUser.username}`
                : "创建平台用户"}
            </h1>
            <button
              type="button"
              aria-label="关闭"
              onClick={() => userModal.current?.close()}
            >
              <X size={18} />
            </button>
          </div>

          {!editingUser && (
            <label>
              账户名（3–32 位小写字母、数字、下划线或连字符）
              <Input
                value={formUsername}
                onChange={(e) => setFormUsername(e.target.value)}
                pattern="[a-z0-9_-]{3,32}"
                minLength={3}
                maxLength={32}
                required
                placeholder="例如：operator_east"
              />
            </label>
          )}

          <label>
            {editingUser ? "重置密码（留空保持原密码）" : "初始登录密码"}
            <Input
              type="password"
              value={formPassword}
              onChange={(e) => setFormPassword(e.target.value)}
              minLength={12}
              maxLength={128}
              required={!editingUser}
              autoComplete="new-password"
              placeholder="至少 12 个字符"
            />
          </label>

          <div className="mt-5">
            <div className="font-medium mb-2">分配角色</div>
            <div className="rbac-list max-h-44 overflow-auto">
              {(roles ?? []).map((r) => {
                const lockedAdmin =
                  Boolean(editingUser?.builtin) && r.name === "administrator";
                const checked = formRoles.includes(r.name);
                return (
                  <label key={r.name} className="rbac-check compact">
                    <input
                      type="checkbox"
                      disabled={lockedAdmin}
                      checked={checked}
                      onChange={(e) =>
                        setFormRoles((prev) =>
                          e.target.checked
                            ? [...prev, r.name]
                            : prev.filter((x) => x !== r.name),
                        )
                      }
                    />
                    <div>
                      <strong>{r.name}</strong>{" "}
                      <small>{r.description || "无说明"}</small>
                    </div>
                  </label>
                );
              })}
            </div>
          </div>

          {editingUser && !editingUser.builtin && (
            <label className="rbac-check compact mt-4">
              <input
                type="checkbox"
                checked={formDisabled}
                onChange={(e) => setFormDisabled(e.target.checked)}
              />
              <span>禁用此账户（保存后立即踢出登录并断开全部实时视频流）</span>
            </label>
          )}

          {userIssue && <p role="alert">{userIssue}</p>}
          <Button disabled={savingUser} className="w-full mt-5">
            {savingUser
              ? "正在保存…"
              : editingUser
                ? "保存账户配置"
                : "创建账户"}
          </Button>
        </form>
      </dialog>
    </div>
  );
}
