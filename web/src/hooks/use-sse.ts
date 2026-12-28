import { useEffect, useRef, useState } from "react";

export type SseStatus = "connecting" | "live" | "reconnecting";

export type SseHandlers = {
  enabled?: boolean;
  url?: string;
  onConnected?: (payload: { seq?: number }, isReconnect: boolean) => void;
  onResync?: () => void;
  onEvent?: (type: string, data: unknown) => void;
  eventTypes?: readonly string[];
};

const DEFAULT_EVENTS = [
  "device_changed",
  "catalog_changed",
  "alarm_created",
  "stream_ready",
  "auth_changed",
] as const;

export function useEventStream(handlers: SseHandlers): SseStatus {
  const { enabled = true, url = "/api/v1/events", eventTypes = DEFAULT_EVENTS } =
    handlers;
  const [status, setStatus] = useState<SseStatus>("connecting");
  const handlersRef = useRef(handlers);
  handlersRef.current = handlers;
  const hadDisconnectRef = useRef(false);

  useEffect(() => {
    if (!enabled || typeof EventSource === "undefined") return;
    const es = new EventSource(url);

    const onConnected = (ev: Event) => {
      setStatus("live");
      let parsed: { seq?: number } = {};
      try {
        parsed = JSON.parse((ev as MessageEvent).data) as { seq?: number };
      } catch {
        parsed = {};
      }
      const isReconnect = hadDisconnectRef.current;
      hadDisconnectRef.current = false;
      handlersRef.current.onConnected?.(parsed, isReconnect);
    };

    const onResync = () => {
      handlersRef.current.onResync?.();
    };

    es.addEventListener("connected", onConnected);
    es.addEventListener("resync", onResync);
    es.onerror = () => {
      hadDisconnectRef.current = true;
      setStatus("reconnecting");
    };

    const listeners: Array<[string, (ev: Event) => void]> = [];
    for (const type of eventTypes) {
      const fn = (ev: Event) => {
        try {
          const payload = JSON.parse((ev as MessageEvent).data) as unknown;
          handlersRef.current.onEvent?.(type, payload);
        } catch {
          // ignore malformed frames
        }
      };
      es.addEventListener(type, fn);
      listeners.push([type, fn]);
    }

    return () => {
      es.removeEventListener("connected", onConnected);
      es.removeEventListener("resync", onResync);
      for (const [type, fn] of listeners) {
        es.removeEventListener(type, fn);
      }
      es.close();
    };
  }, [enabled, url, eventTypes]);

  return status;
}
