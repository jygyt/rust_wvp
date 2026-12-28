import { useCallback, useMemo, useState } from "react";
import { buildQuery } from "@/api/client";

export type PaginationOptions = {
  initialPageSize?: number;
  initialStatus?: string;
  initialZone?: string;
};

export function usePagination(options: PaginationOptions = {}) {
  const {
    initialPageSize = 25,
    initialStatus = "all",
    initialZone = "all",
  } = options;
  const [page, setPage] = useState(1);
  const [pageSize, setPageSizeState] = useState(initialPageSize);
  const [q, setQState] = useState("");
  const [status, setStatusState] = useState(initialStatus);
  const [zone, setZoneState] = useState(initialZone);

  const setQ = useCallback((value: string) => {
    setQState(value);
    setPage(1);
  }, []);

  const setStatus = useCallback((value: string) => {
    setStatusState(value);
    setPage(1);
  }, []);

  const setZone = useCallback((value: string) => {
    setZoneState(value);
    setPage(1);
  }, []);

  const setPageSize = useCallback((size: number) => {
    setPageSizeState(size);
    setPage(1);
  }, []);

  const resetFilters = useCallback(() => {
    setQState("");
    setStatusState("all");
    setZoneState("all");
    setPage(1);
  }, []);

  const queryString = useMemo(
    () =>
      buildQuery({
        page,
        page_size: pageSize,
        q: q.trim(),
        status: status === "all" ? undefined : status,
        network_zone: zone === "all" ? undefined : zone,
      }),
    [page, pageSize, q, status, zone],
  );

  return {
    page,
    pageSize,
    q,
    status,
    zone,
    setPage,
    setPageSize,
    setQ,
    setStatus,
    setZone,
    resetFilters,
    queryString,
  };
}
