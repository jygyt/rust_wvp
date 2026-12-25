import * as React from "react";
import { Check, ChevronDown } from "lucide-react";
import { cn } from "@/lib/utils";
import "./select.css";

export interface SelectOptionItem {
  value: string;
  label: string;
  disabled?: boolean;
  group?: string;
}

export interface SelectChangeEvent {
  target: { value: string; name?: string };
  currentTarget: {
    value: string;
    name?: string;
    form: HTMLFormElement | null;
  };
}

export interface SelectProps {
  value?: string | number;
  defaultValue?: string | number;
  onChange?: (event: SelectChangeEvent) => void;
  onValueChange?: (value: string) => void;
  name?: string;
  id?: string;
  disabled?: boolean;
  required?: boolean;
  className?: string;
  style?: React.CSSProperties;
  placeholder?: string;
  "aria-label"?: string;
  "aria-labelledby"?: string;
  children?: React.ReactNode;
}

function nodeToText(node: React.ReactNode): string {
  if (node == null || typeof node === "boolean") return "";
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(nodeToText).join("");
  if (React.isValidElement<{ children?: React.ReactNode }>(node)) {
    return nodeToText(node.props.children);
  }
  return "";
}

function extractOptions(
  children: React.ReactNode,
  group?: string,
): SelectOptionItem[] {
  const out: SelectOptionItem[] = [];
  React.Children.forEach(children, (child) => {
    if (!React.isValidElement(child)) return;
    if (child.type === React.Fragment) {
      const fragProps = child.props as { children?: React.ReactNode };
      out.push(...extractOptions(fragProps.children, group));
      return;
    }
    if (child.type === "optgroup") {
      const gProps = child.props as {
        label?: string;
        children?: React.ReactNode;
      };
      out.push(...extractOptions(gProps.children, gProps.label));
      return;
    }
    if (child.type === "option") {
      const oProps = child.props as {
        value?: string | number;
        disabled?: boolean;
        children?: React.ReactNode;
      };
      const label = nodeToText(oProps.children).replace(/\s+/g, " ").trim();
      const val =
        oProps.value !== undefined ? String(oProps.value) : label;
      out.push({
        value: val,
        label: label || val,
        disabled: Boolean(oProps.disabled),
        group,
      });
    }
  });
  return out;
}

export function Select({
  value,
  defaultValue,
  onChange,
  onValueChange,
  name,
  id,
  disabled = false,
  className,
  style,
  placeholder,
  "aria-label": ariaLabel,
  "aria-labelledby": ariaLabelledBy,
  children,
}: SelectProps) {
  const options = React.useMemo(() => extractOptions(children), [children]);
  const isControlled = value !== undefined;
  const [innerValue, setInnerValue] = React.useState<string>(() => {
    if (defaultValue !== undefined) return String(defaultValue);
    return options.find((o) => !o.disabled)?.value ?? options[0]?.value ?? "";
  });

  // Sync uncontrolled default selection when options populate asynchronously.
  React.useEffect(() => {
    if (isControlled) return;
    if (options.length === 0) return;
    if (!options.some((o) => o.value === innerValue)) {
      setInnerValue(
        options.find((o) => !o.disabled)?.value ?? options[0]?.value ?? "",
      );
    }
  }, [isControlled, options, innerValue]);

  const currentValue = isControlled ? String(value) : innerValue;
  const selectedOption = options.find((o) => o.value === currentValue);
  const displayLabel =
    selectedOption?.label ?? placeholder ?? (options[0]?.label || "—");

  const [open, setOpen] = React.useState(false);
  const [highlightIdx, setHighlightIdx] = React.useState(-1);
  const [menuStyle, setMenuStyle] = React.useState<React.CSSProperties>({});
  const triggerRef = React.useRef<HTMLButtonElement | null>(null);
  const menuRef = React.useRef<HTMLDivElement | null>(null);
  const listboxId = React.useId();

  const updatePosition = React.useCallback(() => {
    const trigger = triggerRef.current;
    if (!trigger) return;
    const rect = trigger.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const spaceBelow = Math.max(0, vh - rect.bottom - 10);
    const spaceAbove = Math.max(0, rect.top - 10);
    const estHeight = Math.min(280, Math.max(44, options.length * 34 + 12));
    const openUp = spaceBelow < Math.min(estHeight, 160) && spaceAbove > spaceBelow;
    const maxHeight = Math.max(
      100,
      Math.min(280, openUp ? spaceAbove : spaceBelow),
    );
    const minWidth = Math.max(120, Math.round(rect.width));
    const maxWidth = Math.max(minWidth, Math.min(vw - 16, 420));
    const left = Math.max(8, Math.min(rect.left, vw - minWidth - 8));

    setMenuStyle({
      left,
      minWidth,
      maxWidth,
      maxHeight,
      ...(openUp
        ? { bottom: Math.round(vh - rect.top + 4), top: "auto" }
        : { top: Math.round(rect.bottom + 4), bottom: "auto" }),
    });
  }, [options.length]);

  const closeMenu = React.useCallback((returnFocus = false) => {
    setOpen(false);
    if (returnFocus) {
      triggerRef.current?.focus();
    }
  }, []);

  const commitValue = React.useCallback(
    (nextVal: string) => {
      if (!isControlled) setInnerValue(nextVal);
      const form = triggerRef.current?.closest("form") ?? null;
      if (nextVal !== currentValue) {
        onValueChange?.(nextVal);
        onChange?.({
          target: { value: nextVal, name },
          currentTarget: { value: nextVal, name, form },
        });
      }
      closeMenu(true);
    },
    [isControlled, currentValue, onValueChange, onChange, name, closeMenu],
  );

  // Manage Top-Layer Popover API lifecycle and viewport tracking.
  React.useLayoutEffect(() => {
    const menu = menuRef.current as
      | (HTMLDivElement & { showPopover?: () => void; hidePopover?: () => void })
      | null;
    if (!menu) return;
    if (open) {
      updatePosition();
      try {
        if (!menu.matches(":popover-open")) {
          menu.showPopover?.();
        }
      } catch {
        // Fallback: fixed positioning with z-index still works cleanly.
      }
      const selectedIdx = options.findIndex(
        (o) => o.value === currentValue && !o.disabled,
      );
      const initialIdx =
        selectedIdx >= 0
          ? selectedIdx
          : options.findIndex((o) => !o.disabled);
      setHighlightIdx(initialIdx);
      requestAnimationFrame(() => {
        const activeBtn = menu.querySelector<HTMLElement>(
          `[data-option-index="${initialIdx}"]`,
        );
        activeBtn?.scrollIntoView({ block: "nearest" });
      });
    } else {
      try {
        if (menu.matches(":popover-open")) {
          menu.hidePopover?.();
        }
      } catch {
        // ignore
      }
    }
  }, [open, updatePosition, options, currentValue]);

  React.useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (
        triggerRef.current?.contains(target) ||
        menuRef.current?.contains(target)
      ) {
        return;
      }
      closeMenu(false);
    };
    const onScrollOrResize = (e: Event) => {
      const target = e.target as Node | null;
      if (target && menuRef.current?.contains(target)) return;
      const trigger = triggerRef.current;
      if (!trigger) {
        closeMenu(false);
        return;
      }
      const rect = trigger.getBoundingClientRect();
      if (rect.bottom < 0 || rect.top > window.innerHeight) {
        closeMenu(false);
      } else {
        updatePosition();
      }
    };
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("scroll", onScrollOrResize, true);
    window.addEventListener("resize", onScrollOrResize);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("scroll", onScrollOrResize, true);
      window.removeEventListener("resize", onScrollOrResize);
    };
  }, [open, closeMenu, updatePosition]);

  // Cleanup popover on unmount
  React.useEffect(() => {
    const menu = menuRef.current as
      | (HTMLDivElement & { hidePopover?: () => void })
      | null;
    return () => {
      try {
        if (menu?.matches(":popover-open")) menu.hidePopover?.();
      } catch {
        // ignore
      }
    };
  }, []);

  const moveHighlight = (delta: number) => {
    if (options.length === 0) return;
    let idx = highlightIdx;
    for (let step = 0; step < options.length; step++) {
      idx = (idx + delta + options.length) % options.length;
      if (!options[idx].disabled) {
        setHighlightIdx(idx);
        const btn = menuRef.current?.querySelector<HTMLElement>(
          `[data-option-index="${idx}"]`,
        );
        btn?.scrollIntoView({ block: "nearest" });
        return;
      }
    }
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLButtonElement>) => {
    if (disabled) return;
    if (!open) {
      if (
        e.key === "ArrowDown" ||
        e.key === "ArrowUp" ||
        e.key === "Enter" ||
        e.key === " "
      ) {
        e.preventDefault();
        setOpen(true);
      }
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeMenu(true);
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      moveHighlight(1);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      moveHighlight(-1);
    } else if (e.key === "Home") {
      e.preventDefault();
      const first = options.findIndex((o) => !o.disabled);
      if (first >= 0) setHighlightIdx(first);
    } else if (e.key === "End") {
      e.preventDefault();
      for (let i = options.length - 1; i >= 0; i--) {
        if (!options[i].disabled) {
          setHighlightIdx(i);
          break;
        }
      }
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      const hit = options[highlightIdx];
      if (hit && !hit.disabled) commitValue(hit.value);
    } else if (e.key === "Tab") {
      closeMenu(false);
    }
  };

  let lastGroup: string | undefined;

  return (
    <div className={cn("wvp-select", className)} style={style}>
      {name && (
        <input
          type="hidden"
          name={name}
          value={currentValue}
          disabled={disabled}
        />
      )}
      <button
        ref={triggerRef}
        id={id}
        type="button"
        role="combobox"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={listboxId}
        aria-label={ariaLabel}
        aria-labelledby={ariaLabelledBy}
        disabled={disabled}
        className="wvp-select-trigger"
        onClick={() => {
          if (!disabled) setOpen((v) => !v);
        }}
        onKeyDown={handleKeyDown}
      >
        <span className="wvp-select-value">{displayLabel}</span>
        <ChevronDown
          size={15}
          aria-hidden="true"
          className={cn("wvp-select-chevron", open && "open")}
        />
      </button>

      <div
        ref={menuRef}
        id={listboxId}
        role="listbox"
        popover="manual"
        aria-label={ariaLabel}
        className={cn("wvp-select-menu", open && "open")}
        style={open ? menuStyle : undefined}
        onMouseDown={(e) => {
          // Keep focus from bouncing awkwardly while clicking options
          e.preventDefault();
        }}
      >
        {open &&
          (options.length > 0 ? (
            options.map((opt, idx) => {
              const showGroup = opt.group && opt.group !== lastGroup;
              lastGroup = opt.group;
              const isSelected = opt.value === currentValue;
              const isHighlighted = idx === highlightIdx;
              return (
                <React.Fragment key={`${opt.value}-${idx}`}>
                  {showGroup && (
                    <div className="wvp-select-group">{opt.group}</div>
                  )}
                  <button
                    type="button"
                    role="option"
                    aria-selected={isSelected}
                    disabled={opt.disabled}
                    data-option-index={idx}
                    data-highlighted={isHighlighted ? "true" : undefined}
                    className="wvp-select-option"
                    onMouseEnter={() => {
                      if (!opt.disabled) setHighlightIdx(idx);
                    }}
                    onClick={() => {
                      if (!opt.disabled) commitValue(opt.value);
                    }}
                  >
                    <span className="wvp-select-option-label">{opt.label}</span>
                    {isSelected && (
                      <Check
                        size={14}
                        aria-hidden="true"
                        className="wvp-select-check"
                      />
                    )}
                  </button>
                </React.Fragment>
              );
            })
          ) : (
            <div className="wvp-select-empty">暂无可选项</div>
          ))}
      </div>
    </div>
  );
}
