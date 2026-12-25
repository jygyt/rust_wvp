import { useCallback, useEffect, useState } from "react";
import {
  Bot,
  Check,
  Send,
  Settings,
  ShieldAlert,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

import { Select } from "@/components/ui/select";
type Proposal = {
  id: string;
  tool_name: string;
  target_channel_id: string;
  summary: string;
  impact: string;
  status: string;
};

type ToolResult = {
  tool: string;
  jump: string;
  items: Record<string, unknown>[];
  findings?: string[];
};

type ChatEntry = {
  role: "user" | "assistant";
  text: string;
  results?: ToolResult[];
  proposals?: Proposal[];
};

export function AiDrawer({
  open,
  canConfig,
  activeTab = "",
  activeDeviceId = "",
  onClose,
  onNavigate,
}: {
  open: boolean;
  canConfig: boolean;
  activeTab?: string;
  activeDeviceId?: string;
  onClose: () => void;
  onNavigate: (tab: string) => void;
}) {
  const [mode, setMode] = useState<"chat" | "config">("chat");
  const [input, setInput] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const [messages, setMessages] = useState<ChatEntry[]>([
    {
      role: "assistant",
      text: "您好，我是 WVP 值守助手。可查询设备/通道/告警/录像；任何预览或云台控制操作均须经您二次确认后方可执行。",
    },
  ]);
  const [proposals, setProposals] = useState<Proposal[]>([]);

  const [provider, setProvider] = useState("local_rule");
  const [baseUrl, setBaseUrl] = useState("");
  const [model, setModel] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [hasKey, setHasKey] = useState(false);
  const [cfgNote, setCfgNote] = useState("");

  const loadSide = useCallback(async () => {
    try {
      const [pRes, cRes] = await Promise.all([
        fetch("/api/v1/ai/proposals"),
        fetch("/api/v1/ai/config"),
      ]);
      if (pRes.ok) setProposals((await pRes.json()) as Proposal[]);
      if (cRes.ok) {
        const c = (await cRes.json()) as {
          provider: string;
          base_url: string;
          model: string;
          has_api_key: boolean;
        };
        setProvider(c.provider);
        setBaseUrl(c.base_url);
        setModel(c.model);
        setHasKey(c.has_api_key);
      }
    } catch {
      /* ignore */
    }
  }, []);

  useEffect(() => {
    if (open) void loadSide();
  }, [open, loadSide]);

  if (!open) return null;

  async function askText(q: string) {
    const clean = q.trim();
    if (!clean) return;
    setBusy(true);
    setErr("");
    const history = messages.slice(-10).map((m) => ({
      role: m.role,
      content: m.text,
    }));
    setMessages((m) => [...m, { role: "user", text: clean }]);
    setInput("");
    try {
      const res = await fetch("/api/v1/ai/chat", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          message: clean,
          history,
          context: {
            active_tab: activeTab,
            device_id: activeDeviceId,
          },
        }),
      });
      if (!res.ok) {
        throw Error(res.status === 403 ? "无权限执行该查询或操作（403）" : "AI 助手请求失败");
      }
      const data = (await res.json()) as {
        reply: string;
        tool_results: ToolResult[];
        proposals: Proposal[];
      };
      setMessages((m) => [
        ...m,
        {
          role: "assistant",
          text: data.reply || "已处理完成。",
          results: data.tool_results,
          proposals: data.proposals,
        },
      ]);
      if (data.proposals.length > 0) {
        void loadSide();
      }
    } catch (ex) {
      setErr((ex as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function send(e: React.FormEvent) {
    e.preventDefault();
    await askText(input);
  }

  async function decide(id: string, action: "confirm" | "reject") {
    setBusy(true);
    setErr("");
    try {
      const res = await fetch(`/api/v1/ai/proposals/${id}/${action}`, {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: "{}",
      });
      if (!res.ok) {
        throw Error(res.status === 403 ? "权限不足，拒绝执行（403）" : "处理提案失败");
      }
      await loadSide();
    } catch (ex) {
      setErr((ex as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function saveConfig(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setErr("");
    setCfgNote("");
    try {
      const res = await fetch("/api/v1/ai/config", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          provider,
          base_url: baseUrl.trim(),
          model: model.trim(),
          api_key: apiKey,
          enabled: true,
        }),
      });
      if (!res.ok) throw Error("保存 AI 配置失败");
      setApiKey("");
      setCfgNote("已保存 AI 助手配置。");
      await loadSide();
    } catch (ex) {
      setErr((ex as Error).message);
    } finally {
      setBusy(false);
    }
  }

  const pending = proposals.filter((p) => p.status === "pending");

  return (
    <div
      className="ai-drawer-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="AI 智能值守助手"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="ai-drawer">
        <div className="drawer-head">
          <div className="flex items-center gap-2.5">
            <span className="inline-flex size-8 items-center justify-center rounded-md bg-[var(--primary-soft)] text-[var(--primary)]">
              <Bot size={16} />
            </span>
            <div>
              <h1>AI 值守助手</h1>
              <small>继承同角色权限 · 控制动作需二次确认</small>
            </div>
          </div>
          <div className="flex items-center gap-1">
            {canConfig && (
              <button
                type="button"
                className="icon-btn"
                aria-label="AI 配置"
                title={mode === "chat" ? "模型接入配置" : "返回对话"}
                onClick={() => setMode((m) => (m === "chat" ? "config" : "chat"))}
              >
                <Settings size={15} />
              </button>
            )}
            <button
              type="button"
              className="icon-btn"
              aria-label="关闭 AI 助手"
              title="关闭 (Esc)"
              onClick={onClose}
            >
              <X size={16} />
            </button>
          </div>
        </div>

        {err && (
          <p className="drawer-err mx-4 mt-3" role="alert">
            {err}
          </p>
        )}

        {mode === "config" ? (
          <form
            className="ai-drawer-form p-4 flex flex-col gap-3"
            onSubmit={(e) => void saveConfig(e)}
          >
          <label>
            模型接入模式
            <Select
              className="policy w-full mt-1"
              value={provider}
              onChange={(e) => setProvider(e.target.value)}
            >
              <option value="local_rule">离线本地值守规则（无需外网）</option>
              <option value="openai_compat">OpenAI 兼容 HTTP API</option>
              <option value="gemini">Gemini HTTP API</option>
            </Select>
          </label>
          {provider !== "local_rule" && (
            <>
              <label>
                API 基地址
                <Input
                  value={baseUrl}
                  onChange={(e) => setBaseUrl(e.target.value)}
                  placeholder="http://127.0.0.1:8000/v1"
                />
              </label>
              <label>
                模型名称
                <Input
                  value={model}
                  onChange={(e) => setModel(e.target.value)}
                  placeholder="gpt-4o-mini / gemini-2.0-flash"
                />
              </label>
              <label>
                API 密钥（留空保留已保存密钥{hasKey ? " · 已配置" : ""}）
                <Input
                  type="password"
                  value={apiKey}
                  onChange={(e) => setApiKey(e.target.value)}
                  placeholder="••••••••"
                />
              </label>
            </>
          )}
          {cfgNote && (
            <p className="drawer-note" role="status">
              {cfgNote}
            </p>
          )}
          <Button type="submit" disabled={busy}>
            保存配置
          </Button>
        </form>
      ) : (
        <>
          <div className="flex-1 overflow-y-auto p-3 flex flex-col gap-2">
            <div className="flex flex-wrap gap-1.5 pb-1">
              {[
                activeDeviceId ? "诊断当前设备" : "排查离线设备",
                "查看在线设备",
                "查看最新告警",
                "查看通道列表",
              ].map((prompt) => (
                <Button
                  key={prompt}
                  size="sm"
                  variant="outline"
                  disabled={busy}
                  onClick={() => void askText(prompt)}
                >
                  {prompt}
                </Button>
              ))}
            </div>
            {pending.map((p) => (
              <div
                key={p.id}
                className="border rounded-md p-2.5 text-xs flex flex-col gap-1.5"
                style={{ borderColor: "var(--warning)" }}
              >
                <div className="flex items-center gap-1.5 font-medium">
                  <ShieldAlert size={14} />
                  待确认操作：{p.summary}
                </div>
                <div className="text-muted-foreground">{p.impact}</div>
                <div className="flex gap-2 mt-1">
                  <Button
                    size="sm"
                    disabled={busy}
                    onClick={() => void decide(p.id, "confirm")}
                  >
                    <Check size={12} />
                    确认执行
                  </Button>
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={busy}
                    onClick={() => void decide(p.id, "reject")}
                  >
                    取消
                  </Button>
                </div>
              </div>
            ))}

            {messages.map((m, idx) => (
              <div
                key={idx}
                className="border rounded-md p-2.5 text-xs flex flex-col gap-1.5"
                style={{
                  borderColor: "var(--border)",
                  background: m.role === "user" ? "var(--bg)" : "transparent",
                }}
              >
                <div className="font-medium text-muted-foreground">
                  {m.role === "user" ? "我" : "AI 助手"}
                </div>
                <div>{m.text}</div>
                {m.results?.map((r, ri) => (
                  <div key={ri} className="mt-1 flex flex-col gap-1">
                    <div className="flex items-center justify-between">
                      <span className="mono">{r.tool} ({r.items.length})</span>
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => {
                          onNavigate(r.jump);
                          onClose();
                        }}
                      >
                        前往页面
                      </Button>
                    </div>
                    {r.findings && r.findings.length > 0 && (
                      <ul className="list-disc pl-4 text-xs flex flex-col gap-0.5">
                        {r.findings.map((f, fi) => (
                          <li key={fi}>{f}</li>
                        ))}
                      </ul>
                    )}
                  </div>
                ))}
              </div>
            ))}
          </div>

          <form
            className="border-t p-3 flex gap-2"
            onSubmit={(e) => void send(e)}
          >
            <Input
              aria-label="向 AI 助手提问"
              value={input}
              onChange={(e) => setInput(e.target.value)}
              placeholder="例如：查看在线设备或最新告警"
            />
            <Button type="submit" disabled={busy} aria-label="发送">
              <Send size={14} />
            </Button>
          </form>
        </>
      )}
      </div>
    </div>
  );
}
