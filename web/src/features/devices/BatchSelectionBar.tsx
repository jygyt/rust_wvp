import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";

export function BatchSelectionBar({
  selectedCount,
  visibleCount,
  batchZone,
  batchRtp,
  batchBusy,
  onBatchZoneChange,
  onBatchRtpChange,
  onApplyZone,
  onApplyRtp,
  onBatchCatalogSync,
  onBatchSubscribeAlarm,
  onKeepVisibleOnly,
  onClearAll,
}: {
  selectedCount: number;
  visibleCount: number;
  batchZone: string;
  batchRtp: string;
  batchBusy: boolean;
  onBatchZoneChange: (zone: string) => void;
  onBatchRtpChange: (rtp: string) => void;
  onApplyZone: () => void;
  onApplyRtp: () => void;
  onBatchCatalogSync: () => void;
  onBatchSubscribeAlarm: () => void;
  onKeepVisibleOnly: () => void;
  onClearAll: () => void;
}) {
  if (selectedCount === 0) return null;
  const hiddenCount = Math.max(0, selectedCount - visibleCount);

  return (
    <div className="batch-bar" role="region" aria-label="批量设备操作">
      <strong className="font-medium text-foreground">
        已选 {selectedCount} 台设备
      </strong>
      {hiddenCount > 0 && (
        <span className="text-xs text-[var(--warning)]" data-testid="hidden-selection-warning">
          含当前页/筛选外 {hiddenCount} 台（批量操作将覆盖全部 {selectedCount} 台）
        </span>
      )}
      {hiddenCount > 0 && visibleCount > 0 && (
        <Button size="sm" variant="outline" onClick={onKeepVisibleOnly}>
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
        onChange={(e) => onBatchZoneChange(e.target.value)}
      />
      <Button
        size="sm"
        variant="outline"
        disabled={batchBusy}
        onClick={onApplyZone}
      >
        应用网域
      </Button>
      <Select
        className="policy text-xs"
        aria-label="批量 RTP 模式"
        value={batchRtp}
        onChange={(e) => onBatchRtpChange(e.target.value)}
      >
        <option value="udp">UDP</option>
        <option value="tcp_passive">TCP 被动</option>
        <option value="tcp_active">TCP 主动</option>
      </Select>
      <Button
        size="sm"
        variant="outline"
        disabled={batchBusy}
        onClick={onApplyRtp}
      >
        应用传输
      </Button>
      <Button
        size="sm"
        variant="outline"
        disabled={batchBusy}
        onClick={onBatchCatalogSync}
      >
        批量同步目录
      </Button>
      <Button
        size="sm"
        variant="outline"
        disabled={batchBusy}
        onClick={onBatchSubscribeAlarm}
      >
        批量订阅告警
      </Button>
      <Button size="sm" variant="ghost" onClick={onClearAll}>
        清空全部选择
      </Button>
    </div>
  );
}
