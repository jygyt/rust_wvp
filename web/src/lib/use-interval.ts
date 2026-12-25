import { useEffect, useRef } from "react";

/**
 * Runs a polling interval ONLY while the browser tab is visible, and triggers
 * an immediate refresh when the user returns to the tab.
 */
export function useVisibleInterval(
  callback: () => void,
  delayMs: number | null,
  refreshOnVisible = true,
) {
  const saved = useRef(callback);
  saved.current = callback;

  useEffect(() => {
    if (delayMs == null || delayMs <= 0) return;
    const timer = window.setInterval(() => {
      if (!document.hidden) {
        saved.current();
      }
    }, delayMs);
    const onVis = () => {
      if (refreshOnVisible && !document.hidden) {
        saved.current();
      }
    };
    document.addEventListener("visibilitychange", onVis);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVis);
    };
  }, [delayMs, refreshOnVisible]);
}
