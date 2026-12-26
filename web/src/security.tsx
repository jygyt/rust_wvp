import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { KeyRound, Plus, RefreshCw, Search, ShieldCheck, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Banner, PaginationBar, TableSkeleton } from "@/components/ui/primitives";
import { confirmAction } from "@/components/ui/confirm-dialog";

type CertInfo = {
  id: string;
  role: string;
  device_id: string;
  subject: string;
  issuer: string;
  serial: string;
  pub_hex: string;
  is_ca: boolean;
  not_before: number;
  not_after: number;
  valid_now: boolean;
  status: string;
  created: string;
};

type SecurityStatus = {
  provider: { lib_path: string; loaded: boolean; mode: string };
  root_ca: CertInfo | null;
  platform_cert: CertInfo | null;
  device_certs: CertInfo[];
  vkek_count: number;
  sgcc_resource_count: number;
};

type SgccResource = {
  id: string;
  res_code: string;
  parent_code: string;
  res_name: string;
  res_type: string;
  status: string;
  device_id: string;
  updated: string;
};

type SecDevice = {
  id: string;
  name: string;
  gb35114_enabled?: boolean;
  sgcc_b_enabled?: boolean;
};

const SAMPLE_SGCC_XML = `<?xml version="1.0" encoding="UTF-8"?>
<SIP_XML EventType="Push_Resource">
  <SubList Num="1">
    <Item Code="10010000001310000001" ParentCode="10010000002000000001" Name="1号变电站主变摄像机" Type="IPC" Status="ON" />
  </SubList>
</SIP_XML>`;

function fmtTs(ts: number | undefined): string {
  if (!ts) return "—";
  return new Date(ts * 1000).toLocaleDateString("zh-CN");
}

export function SecurityPanel({
  devices,
  canUsers,
  canAdd,
  onRefreshDevices,
}: {
  devices: SecDevice[];
  canUsers: boolean;
  canAdd: boolean;
  onRefreshDevices: () => void;
}) {
  const issueRef = useRef<HTMLDialogElement>(null);
  const [st, setSt] = useState<SecurityStatus | null>(null);
  const [resources, setResources] = useState<SgccResource[] | null>(null);
  const [err, setErr] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");

  const [devId, setDevId] = useState("");
  const [subject, setSubject] = useState("");
  const [ttlDays, setTtlDays] = useState("365");
  const [sgccXml, setSgccXml] = useState(SAMPLE_SGCC_XML);

  const [certPage, setCertPage] = useState(1);
  const [devQ, setDevQ] = useState("");
  const [devPage, setDevPage] = useState(1);
  const [resQ, setResQ] = useState("");
  const [resPage, setResPage] = useState(1);
  const secPageSize = 20;

  const pagedCerts = useMemo(
    () =>
      (st?.device_certs ?? []).slice(
        (certPage - 1) * secPageSize,
        certPage * secPageSize,
      ),
    [st, certPage],
  );
  const filteredSecDevices = useMemo(() => {
    const kw = devQ.trim().toLowerCase();
    if (!kw) return devices;
    return devices.filter((d) =>
      (d.name + d.id).toLowerCase().includes(kw),
    );
  }, [devices, devQ]);
  const pagedSecDevices = useMemo(
    () =>
      filteredSecDevices.slice(
        (devPage - 1) * secPageSize,
        devPage * secPageSize,
      ),
    [filteredSecDevices, devPage],
  );
  const filteredResources = useMemo(() => {
    const list = resources ?? [];
    const kw = resQ.trim().toLowerCase();
    if (!kw) return list;
    return list.filter((r) =>
      (r.res_code + r.res_name + r.parent_code + r.res_type)
        .toLowerCase()
        .includes(kw),
    );
  }, [resources, resQ]);
  const pagedResources = useMemo(
    () =>
      filteredResources.slice(
        (resPage - 1) * secPageSize,
        resPage * secPageSize,
      ),
    [filteredResources, resPage],
  );

  const load = useCallback(async () => {
    try {
      const [sRes, rRes] = await Promise.all([
        fetch("/api/v1/security/status"),
        fetch("/api/v1/security/sgcc-b/resources"),
      ]);
      if (!sRes.ok || !rRes.ok) throw Error("读取国密安全状态失败");
      setSt((await sRes.json()) as SecurityStatus);
      setResources((await rRes.json()) as SgccResource[]);
      setErr("");
    } catch (e) {
      setErr((e as Error).message);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function initCa() {
    if (
      st?.root_ca &&
      !(await confirmAction({
        title: "重新生成 SM2 根证书",
        description: "该操作会吊销当前根证书与平台证书，已签发设备的双向鉴权需重新签发。",
        confirmText: "确认重新生成",
        destructive: true,
      }))
    ) {
      return;
    }
    setBusy("ca");
    setErr("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/security/ca/init", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ subject: "CN=Rust-WVP-SM2-Root-CA", ttl_days: 3650 }),
      });
      if (!res.ok) throw Error("初始化国密 SM2 根证书失败");
      setNotice("已生成 SM2 根证书与平台证书（纯 Rust 软件国密引擎）。");
      await load();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy("");
    }
  }

  async function issueCert(e: React.FormEvent) {
    e.preventDefault();
    setBusy("issue");
    setErr("");
    setNotice("");
    try {
      const days = Math.max(1, Number(ttlDays) || 365);
      const res = await fetch("/api/v1/security/certs/issue", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          device_id: devId.trim(),
          subject: subject.trim(),
          ttl_secs: days * 86400,
        }),
      });
      if (!res.ok) {
        throw Error(res.status === 409 ? "请先初始化 SM2 根证书" : "签发设备证书失败");
      }
      const data = (await res.json()) as { cert: CertInfo };
      setDevId("");
      setSubject("");
      issueRef.current?.close();
      setNotice(`已签发设备证书，序列号 ${data.cert.serial}。`);
      await load();
    } catch (ex) {
      setErr((ex as Error).message);
    } finally {
      setBusy("");
    }
  }

  async function toggleDevice(
    id: string,
    field: "gb35114_enabled" | "sgcc_b_enabled",
    nextVal: boolean,
  ) {
    setBusy(`${id}:${field}`);
    setErr("");
    setNotice("");
    try {
      const res = await fetch(`/api/v1/security/devices/${id}/config`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ [field]: nextVal }),
      });
      if (!res.ok) throw Error("更新设备安全策略失败");
      setNotice(`已更新设备 ${id} 的 ${field === "gb35114_enabled" ? "GB 35114" : "国网 B 接口"}开关。`);
      onRefreshDevices();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy("");
    }
  }

  async function negotiateVkek(deviceId: string) {
    setBusy(`vkek:${deviceId}`);
    setErr("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/security/gb35114/vkek", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ device_id: deviceId, channel_id: "default" }),
      });
      if (!res.ok) throw Error("VKEK 协商失败，请确认已初始化平台证书");
      const data = (await res.json()) as { envelope: { key_version: number } };
      setNotice(`已为 ${deviceId} 协商生成 VKEK v${data.envelope.key_version}（SM4-CBC 封装 + SM2 签名）。`);
      await load();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy("");
    }
  }

  async function syncSgcc() {
    setBusy("sgcc");
    setErr("");
    setNotice("");
    try {
      const res = await fetch("/api/v1/security/sgcc-b/sync", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ xml: sgccXml }),
      });
      if (!res.ok) throw Error("国网 B 接口 XML 解析或同步失败");
      const data = (await res.json()) as { count: number };
      setNotice(`已同步 ${data.count} 条国网 B 接口资源。`);
      await load();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy("");
    }
  }

  return (
    <div className="panel">
      <div className="filter-bar">
        <span className="text-sm font-medium">
          GB 35114 A 级国密安全与国网 B 接口
        </span>
        <div className="flex-1" />
        <Button size="sm" variant="outline" onClick={() => void load()}>
          <RefreshCw size={13} />
          刷新
        </Button>
        {canUsers && (
          <>
            <Button
              size="sm"
              variant="outline"
              disabled={busy === "ca"}
              onClick={() => void initCa()}
            >
              <ShieldCheck size={14} />
              {st?.root_ca ? "轮换根证书" : "初始化 SM2 根证书"}
            </Button>
            <Button
              size="sm"
              disabled={!st?.root_ca}
              onClick={() => {
                setErr("");
                issueRef.current?.showModal();
              }}
            >
              <Plus size={14} />
              签发设备证书
            </Button>
          </>
        )}
      </div>

      {err && (
        <div className="px-4 pt-3">
          <Banner variant="error" onRetry={() => void load()} className="mb-0">
            {err}
          </Banner>
        </div>
      )}
      {notice && (
        <div className="px-4 pt-3">
          <Banner variant="success" onDismiss={() => setNotice("")} className="mb-0">
            {notice}
          </Banner>
        </div>
      )}

      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>证书 / 引擎对象</th>
              <th>主体 / 序列号</th>
              <th>状态</th>
              <th>有效期</th>
              <th className="num">计数 / 模式</th>
            </tr>
          </thead>
          <tbody>
            <tr>
              <td className="font-medium">国密密码引擎 (Provider)</td>
              <td className="mono">{st?.provider.lib_path || "纯 Rust 软件国密 SM2/SM3/SM4"}</td>
              <td>
                <span className="session-tag">
                  {st?.provider.mode === "hsm_plugin_available"
                    ? "硬件库就绪"
                    : "软件国密"}
                </span>
              </td>
              <td>—</td>
              <td className="mono num">
                VKEK {st?.vkek_count ?? "—"} · B接口 {st?.sgcc_resource_count ?? "—"}
              </td>
            </tr>
            <tr>
              <td className="font-medium">SM2 根证书 (CA)</td>
              <td className="mono">
                {st?.root_ca ? `${st.root_ca.subject} · ${st.root_ca.serial}` : "尚未初始化"}
              </td>
              <td>
                <span
                  className={
                    "presence " + (st?.root_ca?.valid_now ? "online" : "pending")
                  }
                >
                  {st?.root_ca ? (st.root_ca.valid_now ? "有效" : "已过期") : "未配置"}
                </span>
              </td>
              <td className="mono">
                {st?.root_ca
                  ? `${fmtTs(st.root_ca.not_before)} ~ ${fmtTs(st.root_ca.not_after)}`
                  : "—"}
              </td>
              <td className="mono num">CA</td>
            </tr>
            <tr>
              <td className="font-medium">平台签名证书</td>
              <td className="mono">
                {st?.platform_cert
                  ? `${st.platform_cert.subject} · ${st.platform_cert.serial}`
                  : "尚未初始化"}
              </td>
              <td>
                <span
                  className={
                    "presence " + (st?.platform_cert?.valid_now ? "online" : "pending")
                  }
                >
                  {st?.platform_cert
                    ? st.platform_cert.valid_now
                      ? "有效"
                      : "已过期"
                    : "未配置"}
                </span>
              </td>
              <td className="mono">
                {st?.platform_cert
                  ? `${fmtTs(st.platform_cert.not_before)} ~ ${fmtTs(st.platform_cert.not_after)}`
                  : "—"}
              </td>
              <td className="mono num">A级</td>
            </tr>
          </tbody>
        </table>
      </div>

      <div className="border-t px-4 py-2 text-sm font-medium">
        设备证书列表 ({st?.device_certs.length ?? "—"})
      </div>
      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>设备编号</th>
              <th>序列号</th>
              <th>状态</th>
              <th>有效期</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {!st ? (
              <TableSkeleton cols={5} rows={2} />
            ) : st.device_certs.length === 0 ? (
              <tr>
                <td colSpan={5} className="rec-empty-cell">
                  暂无已签发的设备国密证书。
                </td>
              </tr>
            ) : (
              pagedCerts.map((c) => (
                <tr key={c.id}>
                  <td className="mono">{c.device_id}</td>
                  <td className="mono">{c.serial}</td>
                  <td>
                    <span
                      className={"presence " + (c.valid_now ? "online" : "offline")}
                    >
                      {c.valid_now ? "有效" : "已过期"}
                    </span>
                  </td>
                  <td className="mono">
                    {fmtTs(c.not_before)} ~ {fmtTs(c.not_after)}
                  </td>
                  <td>
                    {canAdd && (
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={busy === `vkek:${c.device_id}`}
                        onClick={() => void negotiateVkek(c.device_id)}
                      >
                        <KeyRound size={12} />
                        协商 VKEK
                      </Button>
                    )}
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
      {st && st.device_certs.length > secPageSize && (
        <PaginationBar
          asFooter={false}
          total={st.device_certs.length}
          unit="张设备证书"
          page={certPage}
          pageSize={secPageSize}
          onPageChange={setCertPage}
        />
      )}

      <div className="border-t px-4 py-2 flex flex-wrap items-center justify-between gap-2">
        <span className="text-sm font-medium">
          设备级 GB 35114 / 国网 B 接口开关 ({filteredSecDevices.length}
          {devQ.trim() ? ` / ${devices.length}` : ""})
        </span>
        <div className="search-box">
          <Search size={14} />
          <Input
            aria-label="搜索国密开关设备"
            value={devQ}
            onChange={(e) => {
              setDevQ(e.target.value);
              setDevPage(1);
            }}
            placeholder="搜索设备名称或编号"
          />
        </div>
      </div>
      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>设备名称</th>
              <th>国标编号</th>
              <th>GB 35114 双向鉴权</th>
              <th>国网 B 接口</th>
            </tr>
          </thead>
          <tbody>
            {pagedSecDevices.length === 0 ? (
              <tr>
                <td colSpan={4} className="rec-empty-cell">
                  {devQ.trim() ? "未找到匹配国标设备。" : "暂无国标设备。"}
                </td>
              </tr>
            ) : (
              pagedSecDevices.map((d) => (
                <tr key={d.id}>
                  <td className="font-medium">{d.name}</td>
                  <td className="mono">{d.id}</td>
                  <td>
                    <Button
                      size="sm"
                      variant={d.gb35114_enabled ? "default" : "outline"}
                      disabled={!canAdd || busy === `${d.id}:gb35114_enabled`}
                      onClick={() =>
                        void toggleDevice(d.id, "gb35114_enabled", !d.gb35114_enabled)
                      }
                    >
                      {d.gb35114_enabled ? "已开启" : "已关闭"}
                    </Button>
                  </td>
                  <td>
                    <Button
                      size="sm"
                      variant={d.sgcc_b_enabled ? "default" : "outline"}
                      disabled={!canAdd || busy === `${d.id}:sgcc_b_enabled`}
                      onClick={() =>
                        void toggleDevice(d.id, "sgcc_b_enabled", !d.sgcc_b_enabled)
                      }
                    >
                      {d.sgcc_b_enabled ? "已开启" : "已关闭"}
                    </Button>
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
      {filteredSecDevices.length > secPageSize && (
        <PaginationBar
          asFooter={false}
          total={filteredSecDevices.length}
          unit="台国标设备"
          page={devPage}
          pageSize={secPageSize}
          onPageChange={setDevPage}
        />
      )}

      <div className="border-t px-4 py-3 flex flex-col gap-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-sm font-medium">
            国网 B 接口资源同步 ({resources ? filteredResources.length : "—"}
            {resQ.trim() && resources ? ` / ${resources.length}` : ""})
          </span>
          <div className="flex items-center gap-2 ml-auto">
            <div className="search-box">
              <Search size={14} />
              <Input
                aria-label="搜索国网 B 接口资源"
                value={resQ}
                onChange={(e) => {
                  setResQ(e.target.value);
                  setResPage(1);
                }}
                placeholder="搜索资源编码或名称"
              />
            </div>
            {canAdd && (
              <Button
                size="sm"
                variant="outline"
                disabled={busy === "sgcc"}
                onClick={() => void syncSgcc()}
              >
                解析并同步 XML
              </Button>
            )}
          </div>
        </div>
        <textarea
          aria-label="国网 B 接口资源 XML"
          className="policy mono w-full h-24 p-2 text-xs"
          value={sgccXml}
          onChange={(e) => setSgccXml(e.target.value)}
        />
      </div>
      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>资源编码</th>
              <th>资源名称</th>
              <th>类型</th>
              <th>状态</th>
              <th>上级编码</th>
            </tr>
          </thead>
          <tbody>
            {!resources ? (
              <TableSkeleton cols={5} rows={2} />
            ) : pagedResources.length === 0 ? (
              <tr>
                <td colSpan={5} className="rec-empty-cell">
                  {resQ.trim() ? "未找到匹配的国网 B 接口资源。" : "暂无国网 B 接口资源记录。"}
                </td>
              </tr>
            ) : (
              pagedResources.map((r) => (
                <tr key={r.id}>
                  <td className="mono">{r.res_code}</td>
                  <td>{r.res_name}</td>
                  <td>{r.res_type}</td>
                  <td>
                    <span className={"presence " + (r.status === "ON" ? "online" : "offline")}>
                      {r.status === "ON" ? "在线" : "离线"}
                    </span>
                  </td>
                  <td className="mono">{r.parent_code || "—"}</td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
      {resources && filteredResources.length > 0 && (
        <PaginationBar
          asFooter={false}
          total={filteredResources.length}
          unit="条国网 B 接口资源"
          page={resPage}
          pageSize={secPageSize}
          onPageChange={setResPage}
        />
      )}

      <dialog ref={issueRef} aria-labelledby="gm-issue-title">
        <form onSubmit={(e) => void issueCert(e)}>
          <div className="row">
            <h1 id="gm-issue-title">签发 SM2 设备证书</h1>
            <button
              type="button"
              className="icon-btn"
              aria-label="关闭弹窗"
              onClick={() => issueRef.current?.close()}
            >
              <X size={16} />
            </button>
          </div>
          <label>
            设备国标编号
            <Input
              required
              maxLength={64}
              value={devId}
              onChange={(e) => setDevId(e.target.value)}
              placeholder="34020000001320000001"
            />
          </label>
          <label>
            证书主体 DN（可选）
            <Input
              maxLength={120}
              value={subject}
              onChange={(e) => setSubject(e.target.value)}
              placeholder="留空自动使用 CN=设备编号"
            />
          </label>
          <label>
            有效天数
            <Input
              type="number"
              min={1}
              max={3650}
              value={ttlDays}
              onChange={(e) => setTtlDays(e.target.value)}
            />
          </label>
          <Button className="mt-6 w-full" disabled={busy === "issue"}>
            {busy === "issue" ? "签发中…" : "签发证书"}
          </Button>
        </form>
      </dialog>
    </div>
  );
}
