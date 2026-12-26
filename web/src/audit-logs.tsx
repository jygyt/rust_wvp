import { useCallback, useEffect, useRef, useState } from "react";
import { RefreshCw, Search, ShieldCheck, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Banner,
  EmptyState,
  PaginationBar,
  TableSkeleton,
} from "@/components/ui/primitives";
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
  // 认证与权限
  "auth.login": "账户登录",
  "auth.logout": "退出登录",
  "auth.password.change": "自助修改密码",
  "auth.password.upgraded": "旧密码自动升级",
  "rbac.role.save": "保存角色",
  "rbac.role.delete": "删除角色",
  "rbac.user.create": "创建账户",
  "rbac.user.update": "更新权限/状态",
  "rbac.user.kick": "强制踢下线",
  // 国标设备与通道
  "device.add": "登记国标设备",
  "device.delete": "删除国标设备",
  "device.config.save": "修改设备传输策略",
  "device.batch_config": "批量更新设备配置",
  "device.info.sync": "同步设备信息",
  "device.catalog.subscribe": "订阅目录变更",
  "device.alarm.subscribe": "订阅设备告警",
  "device.position.subscribe": "订阅设备定位",
  "channel.manual.add": "手工补充通道",
  "channel.gb.update": "编辑通道国标属性",
  "sip.config.save": "保存 SIP 配置",
  // ONVIF / JT808 / 厂商网关
  "onvif.discover": "ONVIF 设备发现",
  "onvif.device.add": "接入 ONVIF 摄像机",
  "onvif.device.delete": "删除 ONVIF 摄像机",
  "onvif.device.sync_time": "ONVIF 校时",
  "onvif.device.reboot": "ONVIF 重启设备",
  "onvif.device.reset": "ONVIF 恢复出厂",
  "onvif.ptz": "ONVIF 云台控制",
  "onvif.imaging": "ONVIF 图像参数",
  "jt808.terminal.add": "新增部标 808 终端",
  "jt808.terminal.update": "更新部标 808 终端",
  "jt808.terminal.delete": "删除部标 808 终端",
  "vendor.gateway.add": "新增厂商网关",
  "vendor.gateway.delete": "删除厂商网关",
  "vendor.gateway.restart": "重启厂商网关进程",
  "vendor.gateway.crash_test": "厂商隔离演练",
  "vendor.gateway.sync": "同步厂商设备目录",
  "vendor.ptz": "厂商云台控制",
  "vendor.playback": "厂商录像回放",
  // 云台、对讲、转码、监控墙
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
  "talk.stop": "结束语音对讲",
  "live.revoke": "断开观看者",
  "live.transcode.h264": "触发 H.265 转码",
  "wall.preset.save": "保存监控墙预案",
  "wall.preset.restore": "恢复监控墙预案",
  "wall.preset.delete": "删除监控墙预案",
  "share.create": "创建分享链接",
  "share.revoke": "撤销分享链接",
  // 录像与存储归档
  "record.playback.start": "发起录像回放",
  "record.playback.control": "回放流控(INFO)",
  "record.playback.stop": "停止录像回放",
  "record.download.start": "创建录像下载",
  "record.download.cancel": "取消录像下载",
  "record.plan.save": "保存云端录像计划",
  "record.cleanup": "云端录像自动清理",
  "record.s3.config": "保存 S3 归档配置",
  "record.s3.cleanup": "S3 归档自动清理",
  // 推拉流与媒体节点
  "stream.proxy.add": "新增拉流代理",
  "stream.proxy.update": "更新拉流代理",
  "stream.proxy.start": "启动拉流代理",
  "stream.proxy.stop": "停止拉流代理",
  "stream.proxy.delete": "删除拉流代理",
  "stream.push.add": "新增推流通道",
  "stream.push.update": "更新推流通道",
  "stream.push.reveal": "查看推流密钥",
  "stream.push.rotate": "轮换推流密钥",
  "stream.push.delete": "删除推流通道",
  "media.node.add": "新增媒体节点",
  "media.node.update": "更新媒体节点",
  "media.node.delete": "删除媒体节点",
  "media.node.apply_config": "下发节点基线配置",
  // 国标级联
  "cascade.platform.add": "新增上级平台",
  "cascade.platform.update": "更新上级平台",
  "cascade.platform.delete": "删除上级平台",
  "cascade.platform.reconnect": "级联重新注册",
  "cascade.catalog.push": "推送级联目录",
  "cascade.channels.save": "保存级联通道授权",
  "cascade.channel.delete": "移除级联通道映射",
  "cascade.session.stop": "断开级联推流",
  "cascade.ptz.forward": "上级级联云台透传",
  "cascade.talk.forward": "上级级联语音透传",
  // 告警、地图、运维、备份与国密
  "alarm.confirm": "确认告警",
  "alarm.resolve": "标记告警已解决",
  "map.config.save": "保存电子地图配置",
  "ops.task.run": "执行批量运维任务",
  "system.backup": "创建在线备份快照",
  "system.backup.verify": "执行备份恢复演练",
  "security.ca.init": "初始化国密 SM2 根证书",
  "security.cert.issue": "签发国密设备证书",
  "security.device.config": "修改设备国密开关",
  "security.gb35114.verify": "GB 35114 双向鉴权",
  "security.vkek.negotiate": "协商国密 VKEK",
  "security.sgcc_b.sync": "同步国网 B 接口资源",
  // GB2022 扩展与 AI 助手
  "gb2022.query": "GB2022 能力查询",
  "gb2022.ptz_precise": "GB2022 精准云台",
  "gb2022.snapshot": "GB2022 图像抓拍",
  "gb2022.encode.save": "GB2022 编码参数",
  "gb2022.osd.save": "GB2022 OSD 配置",
  "gb2022.mask.save": "GB2022 隐私遮挡",
  "gb2022.flip.save": "GB2022 画面翻转",
  "gb2022.ops.query": "GB2022 运维查询",
  "gb2022.ops.smart_track": "GB2022 智能跟踪",
  "gb2022.ops.sd_manage": "GB2022 存储卡管理",
  "gb2022.ops.upgrade": "GB2022 固件升级",
  "gb2022.ops.record_config": "GB2022 录像策略",
  "gb2022.ops.alarm_config": "GB2022 告警布防",
  "ai.config.update": "更新 AI 助手配置",
  "ai.chat": "AI 助手对话",
  "ai.proposal.created": "AI 生成操作提案",
  "ai.proposal.confirm": "确认执行 AI 提案",
  "ai.proposal.reject": "驳回 AI 提案",
  "ai.tool.execute": "AI 执行受控工具",
  "ai.tool.denied": "AI 越权调用拦截",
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
  const [total, setTotal] = useState<number | null>(null);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(50);
  const [q, setQ] = useState("");
  const [action, setAction] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [updated, setUpdated] = useState("");
  const reqSeq = useRef(0);

  const load = useCallback(async () => {
    const seq = ++reqSeq.current;
    setBusy(true);
    try {
      const params = new URLSearchParams({
        page: String(page),
        page_size: String(pageSize),
      });
      if (q.trim()) params.set("q", q.trim());
      if (action) params.set("action", action);
      const res = await fetch(`/api/v1/audit-logs?${params.toString()}`);
      if (!res.ok) {
        if (res.status === 401) location.reload();
        throw Error(
          res.status === 403 ? "没有查看审计日志的权限" : "无法读取审计日志",
        );
      }
      const data = (await res.json()) as
        | AuditRow[]
        | { items: AuditRow[]; total: number; page: number; page_size: number };
      if (seq !== reqSeq.current) return;
      if (Array.isArray(data)) {
        setRows(data);
        setTotal(data.length);
      } else {
        setRows(data.items);
        setTotal(data.total);
      }
      setError("");
      setUpdated(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      if (seq === reqSeq.current) setError((e as Error).message);
    } finally {
      if (seq === reqSeq.current) setBusy(false);
    }
  }, [page, pageSize, q, action]);

  useEffect(() => {
    void load();
  }, [load]);

  const hasFilter = Boolean(q.trim() || action);

  return (
    <div className="panel audit-panel">
      <div className="audit-toolbar">
        <div className="audit-search">
          <Search size={15} />
          <Input
            aria-label="搜索审计日志"
            placeholder="搜索操作者、目标对象、动作代码或详情…"
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setPage(1);
            }}
          />
        </div>
        <Select
          className="policy"
          aria-label="按动作筛选"
          value={action}
          onChange={(e) => {
            setAction(e.target.value);
            setPage(1);
          }}
        >
          <option value="">全部敏感动作</option>
          {Object.entries(ACTION_LABELS).map(([code, label]) => (
            <option key={code} value={code}>
              {label} ({code})
            </option>
          ))}
        </Select>
        {hasFilter && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              setQ("");
              setAction("");
              setPage(1);
            }}
          >
            <X size={14} />
            清空筛选
          </Button>
        )}
        <Button
          variant="outline"
          size="sm"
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
              ? "可清空关键词或动作筛选条件查看全部日志。"
              : "登录、权限调整、设备登记与控制动作都会自动归档在此。"
          }
          action={
            hasFilter ? (
              <Button
                variant="outline"
                size="sm"
                onClick={() => {
                  setQ("");
                  setAction("");
                  setPage(1);
                }}
              >
                清空筛选
              </Button>
            ) : undefined
          }
        />
      )}

      <PaginationBar
        total={total}
        unit="条审计记录"
        page={page}
        pageSize={pageSize}
        onPageChange={setPage}
        onPageSizeChange={(sz) => {
          setPageSize(sz);
          setPage(1);
        }}
        extra={updated ? `· ${updated} 更新` : undefined}
      />
    </div>
  );
}
