import { useCallback, useEffect, useState } from "react";
import { RefreshCw, Search, ShieldCheck, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Banner, EmptyState, TableSkeleton } from "@/components/ui/primitives";

import { Select } from "@/components/ui/select";
export type AuditRow = {
  id: number;
  actor: string;
  action: string;
  target: string;
  detail: string;
  created: string;
};

export const ACTION_LABELS: Record<string, string> = {
  "auth.login": "账户登录",
  "auth.logout": "退出登录",
  "auth.password.change": "自助修改密码",
  "auth.password.upgraded": "旧密码自动升级",
  "rbac.role.save": "保存角色",
  "rbac.role.delete": "删除角色",
  "rbac.user.create": "创建账户",
  "rbac.user.update": "更新权限/状态",
  "rbac.user.kick": "强制踢下线",
  "device.add": "登记设备",
  "device.delete": "删除国标设备",
  "device.config.save": "修改设备传输策略",
  "device.info.sync": "同步设备信息",
  "device.catalog.subscribe": "订阅目录",
  "channel.manual.add": "手工补充通道",
  "sip.config.save": "保存 SIP 配置",
  "ptz.control": "云台控制",
  "ptz.preset.query": "查询预置位",
  "ptz.preset.set": "设置预置位",
  "ptz.preset.call": "调用预置位",
  "ptz.preset.delete": "删除预置位",
  "ptz.preset.rename": "重命名预置位",
  "ptz.cruise.add": "添加巡航点",
  "ptz.cruise.delete": "删除巡航点",
  "ptz.cruise.speed": "设置巡航速度",
  "ptz.cruise.stay": "设置巡航停留",
  "ptz.cruise.start": "启动巡航",
  "ptz.cruise.stop": "停止巡航",
  "ptz.home": "设置看守位",
  "ptz.aux": "光圈/聚焦/雨刷控制",
  "talk.start": "发起语音对讲",
  "wall.preset.save": "保存监控墙预案",
  "wall.preset.restore": "恢复监控墙预案",
  "wall.preset.delete": "删除监控墙预案",
  "ops.task.run": "执行批量运维任务",
  "talk.stop": "结束语音对讲",
  "record.playback.start": "发起录像回放",
  "record.playback.control": "回放流控(INFO)",
  "record.playback.stop": "停止录像回放",
  "record.download.start": "创建录像下载",
  "record.download.cancel": "取消录像下载",
  "record.plan.save": "保存云端录像计划",
  "record.cleanup": "云端录像自动清理",
  "live.revoke": "断开观看者",
  "share.create": "创建分享链接",
  "share.revoke": "撤销分享链接",
};

export function formatAuditTime(raw: string) {
  const iso = raw.includes("T") ? raw : raw.replace(" ", "T") + "Z";
  const d = new Date(iso);
  return Number.isNaN(d.getTime())
    ? raw
    : d.toLocaleString("zh-CN", { hour12: false });
}

export function AuditLogs() {
  const [rows, setRows] = useState<AuditRow[]>();
  const [actor, setActor] = useState("");
  const [action, setAction] = useState("");
  const [limit, setLimit] = useState("100");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [updated, setUpdated] = useState("");

  const load = useCallback(async () => {
    setBusy(true);
    try {
      const params = new URLSearchParams();
      if (actor.trim()) params.set("actor", actor.trim());
      if (action) params.set("action", action);
      params.set("limit", limit);
      const res = await fetch(`/api/v1/audit-logs?${params.toString()}`);
      if (!res.ok) {
        if (res.status === 401) location.reload();
        throw Error(
          res.status === 403 ? "没有查看审计日志的权限" : "无法读取审计日志",
        );
      }
      setRows((await res.json()) as AuditRow[]);
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }, [actor, action, limit]);

  useEffect(() => {
    void load();
  }, [load]);

  const hasFilter = Boolean(actor.trim() || action);

  return (
    <div className="panel audit-panel">
      <div className="audit-toolbar">
        <div className="audit-search">
          <Search size={15} />
          <Input
            aria-label="按操作者筛选"
            placeholder="操作者账户（精确）"
            value={actor}
            onChange={(e) => setActor(e.target.value)}
          />
        </div>
        <Select
          className="policy"
          aria-label="按动作筛选"
          value={action}
          onChange={(e) => setAction(e.target.value)}
        >
          <option value="">全部敏感动作</option>
          {Object.entries(ACTION_LABELS).map(([code, label]) => (
            <option key={code} value={code}>
              {label} ({code})
            </option>
          ))}
        </Select>
        <Select
          className="policy"
          aria-label="查询条数"
          value={limit}
          onChange={(e) => setLimit(e.target.value)}
        >
          <option value="50">最近 50 条</option>
          <option value="100">最近 100 条</option>
          <option value="200">最近 200 条</option>
        </Select>
        {hasFilter && (
          <Button
            variant="outline"
            onClick={() => {
              setActor("");
              setAction("");
            }}
          >
            <X size={14} />
            清空筛选
          </Button>
        )}
        <Button
          variant="outline"
          disabled={busy}
          onClick={() => void load()}
        >
          <RefreshCw size={14} />
          刷新
        </Button>
      </div>

      {error && (
        <div className="px-4 pt-3">
          <Banner variant="error" onRetry={() => void load()} className="mb-0">
            {error}
            {updated ? `（保留 ${updated} 快照）` : ""}
          </Banner>
        </div>
      )}

      <div className="scroll audit-scroll">
        <table>
          <thead>
            <tr>
              <th>时间</th>
              <th>操作者</th>
              <th>动作</th>
              <th>目标对象</th>
              <th>详情摘要</th>
            </tr>
          </thead>
          <tbody>
            {!rows ? (
              <TableSkeleton cols={5} rows={5} />
            ) : (
              rows.map((row) => (
                <tr key={row.id}>
                  <td className="mono text-xs text-muted-foreground">
                    {formatAuditTime(row.created)}
                  </td>
                  <td className="font-medium">{row.actor}</td>
                  <td>
                    {ACTION_LABELS[row.action] ?? row.action}
                    <span className="session-tag mono">{row.action}</span>
                  </td>
                  <td className="mono text-xs text-muted-foreground">
                    {row.target}
                  </td>
                  <td className="text-xs text-muted-foreground">
                    {row.detail || "—"}
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>

      {rows && rows.length === 0 && (
        <EmptyState
          compact
          icon={<ShieldCheck size={20} />}
          title={hasFilter ? "没有符合筛选条件的审计记录" : "暂无审计记录"}
          description={
            hasFilter
              ? "可清空操作者或动作筛选条件查看全部日志。"
              : "登录、权限调整、设备登记与控制动作都会自动归档在此。"
          }
          action={
            hasFilter ? (
              <Button
                variant="outline"
                size="sm"
                onClick={() => {
                  setActor("");
                  setAction("");
                }}
              >
                清空筛选
              </Button>
            ) : undefined
          }
        />
      )}

      <footer>
        共 {rows?.length ?? "—"} 条审计记录
        {updated ? ` · ${updated} 更新` : ""}
      </footer>
    </div>
  );
}
