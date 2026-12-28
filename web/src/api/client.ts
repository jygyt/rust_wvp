export class ApiError extends Error {
  readonly status: number;
  readonly path: string;
  readonly body: unknown;

  constructor(status: number, message: string, path: string, body?: unknown) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.path = path;
    this.body = body;
  }
}

export type ApiRequestOptions = {
  method?: "GET" | "POST" | "PUT" | "DELETE";
  data?: unknown;
  signal?: AbortSignal;
  statusMessages?: Partial<Record<number, string>>;
  reloadOnUnauthorized?: boolean;
};

const DEFAULT_STATUS_MESSAGES: Record<number, string> = {
  400: "请求参数格式有误，请检查输入",
  401: "登录状态已失效，请重新登录",
  403: "没有当前操作的权限",
  404: "目标资源不存在，请刷新后重试",
  409: "资源冲突或已存在",
  422: "无法处理的请求内容",
  429: "操作过于频繁，请稍后再试",
  502: "上游设备或媒体节点响应异常",
  503: "服务暂不可用，请检查运行状态",
};

export function buildQuery(
  params: Record<string, string | number | boolean | null | undefined>,
): string {
  const qs = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value === undefined || value === null) continue;
    const str = String(value).trim();
    if (!str) continue;
    qs.set(key, str);
  }
  const encoded = qs.toString();
  return encoded ? `?${encoded}` : "";
}

export async function apiRequest<T>(
  path: string,
  options: ApiRequestOptions = {},
): Promise<T> {
  const normalized = path.replace(/^\/+/, "");
  const method = options.method ?? (options.data !== undefined ? "POST" : "GET");
  const init: RequestInit = {
    method,
    signal: options.signal,
  };
  if (method !== "GET" || options.data !== undefined) {
    init.headers = { "X-WVP": "1", "Content-Type": "application/json" };
    if (options.data !== undefined) {
      init.body = JSON.stringify(options.data);
    }
  }
  const res = await fetch("/api/v1/" + normalized, init);
  if (!res.ok) {
    const shouldReload =
      options.reloadOnUnauthorized ?? normalized !== "login";
    if (res.status === 401 && shouldReload) {
      location.reload();
    }
    let body: unknown = null;
    try {
      const text = await res.text();
      body = text ? JSON.parse(text) : null;
    } catch {
      body = null;
    }
    const serverMessage =
      body &&
      typeof body === "object" &&
      "error" in body &&
      typeof (body as { error?: unknown }).error === "string"
        ? (body as { error: string }).error
        : undefined;
    const message =
      serverMessage ||
      options.statusMessages?.[res.status] ||
      DEFAULT_STATUS_MESSAGES[res.status] ||
      `请求失败 (HTTP ${res.status})`;
    throw new ApiError(res.status, message, normalized, body);
  }
  if (res.status === 204) return undefined as T;
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

export function apiGet<T>(
  path: string,
  params?: Record<string, string | number | boolean | null | undefined>,
  options?: Omit<ApiRequestOptions, "method" | "data">,
): Promise<T> {
  const suffix = params ? buildQuery(params) : "";
  return apiRequest<T>(`${path}${suffix}`, { ...options, method: "GET" });
}

export function apiPost<T>(
  path: string,
  data: unknown = {},
  options?: Omit<ApiRequestOptions, "method" | "data">,
): Promise<T> {
  return apiRequest<T>(path, { ...options, method: "POST", data });
}
