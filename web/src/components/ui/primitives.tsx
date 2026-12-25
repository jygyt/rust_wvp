import type { ReactNode } from "react";
import { AlertTriangle, CheckCircle2, Info, RefreshCw, X } from "lucide-react";
import { Button } from "@/components/ui/button";

export function PageHeader({
  title,
  subtitle,
  badge,
  actions,
}: {
  title: string;
  subtitle?: ReactNode;
  badge?: ReactNode;
  actions?: ReactNode;
}) {
  return (
    <header className="page-header">
      <div className="page-header-copy">
        <div className="page-header-title-row">
          <h1>{title}</h1>
          {badge}
        </div>
        {subtitle && <p className="page-header-sub">{subtitle}</p>}
      </div>
      {actions && <div className="page-header-actions">{actions}</div>}
    </header>
  );
}

export function Banner({
  variant = "info",
  children,
  onRetry,
  onDismiss,
  className = "",
}: {
  variant?: "error" | "success" | "warning" | "info";
  children: ReactNode;
  onRetry?: () => void;
  onDismiss?: () => void;
  className?: string;
}) {
  const Icon =
    variant === "error" || variant === "warning"
      ? AlertTriangle
      : variant === "success"
        ? CheckCircle2
        : Info;
  return (
    <div
      className={`ui-banner ${variant} ${className}`.trim()}
      role={variant === "error" || variant === "warning" ? "alert" : "status"}
    >
      <Icon size={15} />
      <div className="ui-banner-body">{children}</div>
      {(onRetry || onDismiss) && (
        <div className="ui-banner-actions">
          {onRetry && (
            <Button type="button" size="sm" variant="outline" onClick={onRetry}>
              <RefreshCw size={12} />
              重试
            </Button>
          )}
          {onDismiss && (
            <button
              type="button"
              className="icon-btn"
              aria-label="关闭提示"
              onClick={onDismiss}
            >
              <X size={14} />
            </button>
          )}
        </div>
      )}
    </div>
  );
}

export function EmptyState({
  icon,
  title,
  description,
  action,
  compact = false,
}: {
  icon?: ReactNode;
  title: string;
  description?: ReactNode;
  action?: ReactNode;
  compact?: boolean;
}) {
  return (
    <div className={`empty${compact ? " ov-empty" : ""}`}>
      {icon && <div className="empty-icon">{icon}</div>}
      <div className="empty-title">{title}</div>
      {description && <div className="empty-desc">{description}</div>}
      {action && <div className="empty-action">{action}</div>}
    </div>
  );
}

export function TableSkeleton({
  cols,
  rows = 4,
}: {
  cols: number;
  rows?: number;
}) {
  return (
    <>
      {Array.from({ length: rows }, (_, r) => (
        <tr key={r}>
          {Array.from({ length: cols }, (_, c) => (
            <td key={c}>
              <div
                className="skeleton"
                style={{
                  width: c === 0 ? "72%" : c === cols - 1 ? "64px" : "86%",
                  animationDelay: `${r * 80}ms`,
                }}
              />
            </td>
          ))}
        </tr>
      ))}
    </>
  );
}
