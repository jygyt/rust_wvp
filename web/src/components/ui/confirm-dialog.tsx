import { useEffect, useRef, useState } from "react";
import { AlertTriangle, HelpCircle, X } from "lucide-react";
import { Button } from "@/components/ui/button";

export interface ConfirmOptions {
  title: string;
  description?: string;
  confirmText?: string;
  cancelText?: string;
  destructive?: boolean;
}

type PendingConfirm = ConfirmOptions & {
  resolve: (accepted: boolean) => void;
};

type Listener = (req: PendingConfirm | null) => void;

const queue: PendingConfirm[] = [];
let activeReq: PendingConfirm | null = null;
const listeners = new Set<Listener>();

function emit() {
  for (const fn of listeners) fn(activeReq);
}

function advance() {
  activeReq = queue.shift() ?? null;
  emit();
}

/**
 * Displays a styled Dense Dashboard Top-Layer confirmation modal and resolves to
 * `true` if confirmed or `false` if cancelled / dismissed via Esc or backdrop.
 */
export function confirmAction(
  opts: ConfirmOptions | string,
): Promise<boolean> {
  const normalized: ConfirmOptions =
    typeof opts === "string" ? { title: opts } : opts;
  return new Promise<boolean>((resolve) => {
    const item: PendingConfirm = { ...normalized, resolve };
    if (!activeReq) {
      activeReq = item;
      emit();
    } else {
      queue.push(item);
    }
  });
}

export function ConfirmDialogHost() {
  const [req, setReq] = useState<PendingConfirm | null>(activeReq);
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    listeners.add(setReq);
    setReq(activeReq);
    return () => {
      listeners.delete(setReq);
    };
  }, []);

  useEffect(() => {
    const el = dialogRef.current;
    if (!el) return;
    if (req) {
      if (!el.open) el.showModal();
    } else if (el.open) {
      el.close();
    }
  }, [req]);

  function finish(accepted: boolean) {
    const cur = activeReq;
    if (!cur) return;
    cur.resolve(accepted);
    advance();
  }

  return (
    <dialog
      ref={dialogRef}
      className="confirm-dialog"
      aria-labelledby="confirm-dialog-title"
      onCancel={(e) => {
        e.preventDefault();
        finish(false);
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget) finish(false);
      }}
    >
      {req && (
        <div className="confirm-dialog-body">
          <div className="confirm-dialog-head">
            <span
              className={
                "confirm-dialog-icon " +
                (req.destructive ? "destructive" : "info")
              }
              aria-hidden="true"
            >
              {req.destructive ? (
                <AlertTriangle size={18} />
              ) : (
                <HelpCircle size={18} />
              )}
            </span>
            <div className="confirm-dialog-copy">
              <h2 id="confirm-dialog-title">{req.title}</h2>
              {req.description && <p>{req.description}</p>}
            </div>
            <button
              type="button"
              className="icon-btn"
              aria-label="关闭确认弹窗"
              onClick={() => finish(false)}
            >
              <X size={16} />
            </button>
          </div>
          <div className="confirm-dialog-actions">
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => finish(false)}
            >
              {req.cancelText ?? "取消"}
            </Button>
            <Button
              type="button"
              variant={req.destructive ? "destructive" : "default"}
              size="sm"
              autoFocus
              onClick={() => finish(true)}
            >
              {req.confirmText ?? (req.destructive ? "确认执行" : "确认")}
            </Button>
          </div>
        </div>
      )}
    </dialog>
  );
}
