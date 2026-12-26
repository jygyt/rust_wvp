import { useCallback, useEffect, useRef, useState } from "react";

export interface VirtualWindow {
  containerRef: React.RefObject<HTMLDivElement | null>;
  startIndex: number;
  endIndex: number;
  topSpacer: number;
  bottomSpacer: number;
  onScroll: () => void;
}

/**
 * Lightweight, zero-dependency row virtualizer designed for native `<table>`
 * views with sticky `<thead>` and top/bottom spacer `<tr>` rows so table column
 * widths never misalign while rendering only the visible window.
 */
export function useVirtualSlice(
  count: number,
  rowHeight = 44,
  overscan = 6,
): VirtualWindow {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportH, setViewportH] = useState(560);

  const measure = useCallback(() => {
    const el = containerRef.current;
    if (!el) return;
    setScrollTop(el.scrollTop);
    const h = el.clientHeight;
    if (h > 0) setViewportH(h);
  }, []);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [measure, count]);

  const safeCount = Math.max(0, count);
  // Keep small lists non-virtualized so trivial tables have zero extra DOM overhead.
  if (safeCount <= 30) {
    return {
      containerRef,
      startIndex: 0,
      endIndex: safeCount,
      topSpacer: 0,
      bottomSpacer: 0,
      onScroll: measure,
    };
  }

  const visibleRows = Math.max(8, Math.ceil(viewportH / rowHeight));
  const rawStart = Math.floor(scrollTop / rowHeight) - overscan;
  const startIndex = Math.max(0, Math.min(safeCount, rawStart));
  const endIndex = Math.min(safeCount, startIndex + visibleRows + overscan * 2);
  const topSpacer = startIndex * rowHeight;
  const bottomSpacer = Math.max(0, (safeCount - endIndex) * rowHeight);

  return {
    containerRef,
    startIndex,
    endIndex,
    topSpacer,
    bottomSpacer,
    onScroll: measure,
  };
}
