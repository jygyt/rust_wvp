import { useRef, useState } from "react";
import { Settings2, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

type Config = {
  listen: string;
  tcp: boolean;
  realm: string;
  platform_id: string;
  running: boolean;
  configured: string[];
};
type Device = { id: string; name: string };
async function request<T>(data?: unknown): Promise<T> {
  const res = await fetch(
    "/api/v1/sip/config",
    data
      ? {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: JSON.stringify(data),
        }
      : {},
  );
  if (!res.ok)
    throw Error(
      (
        {
          400: "请检查监听地址、编号和设备密码",
          401: "请重新登录",
          403: "没有 SIP 设置权限",
          409: "监听地址不存在或端口已被占用",
          422: "无法读取现有 SIP 配置，请检查文件格式",
        } as Record<number, string>
      )[res.status] ?? "无法访问 SIP 配置",
    );
  return res.json();
}

export function SipSettings({
  devices,
  reload,
}: {
  devices: Device[];
  reload: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [config, set] = useState<Config>(),
    [busy, wait] = useState(false),
    [message, say] = useState(""),
    [error, fail] = useState("");
  async function open() {
    set(undefined);
    fail("");
    say("");
    ref.current?.showModal();
    wait(true);
    try {
      set(await request<Config>());
    } catch (e) {
      fail((e as Error).message);
    } finally {
      wait(false);
    }
  }
  async function save(form: HTMLFormElement) {
    if (!config) return;
    const data = new FormData(form);
    const id = String(data.get("device") || ""),
      password = String(data.get("password") || "");
    if (id && !password && !config.configured.includes(id)) {
      fail("首次配置该设备时请输入 SIP 密码");
      return;
    }
    wait(true);
    fail("");
    say("");
    try {
      const result = await request<{ restart: boolean }>({
        listen: data.get("listen"),
        platform_id: data.get("platform"),
        realm: data.get("realm"),
        tcp: data.has("tcp"),
        passwords: password && id ? { [id]: password } : {},
      });
      const field = form.elements.namedItem(
        "password",
      ) as HTMLInputElement | null;
      if (field) field.value = "";
      say(
        result.restart
          ? "已保存，重启 Rust 服务后生效。"
          : "已保存并启动 SIP 监听。",
      );
      set(await request<Config>());
      reload();
    } catch (e) {
      fail((e as Error).message);
    } finally {
      wait(false);
    }
  }
  return (
    <>
      <Button variant="outline" disabled={busy} onClick={open}>
        <Settings2 />
        SIP 设置
      </Button>
      <dialog ref={ref} className="sip-settings" aria-labelledby="sip-heading">
        <div className="row">
          <h1 id="sip-heading">SIP 接入设置</h1>
          <button aria-label="关闭" onClick={() => ref.current?.close()}>
            <X size={18} />
          </button>
        </div>
        {config ? (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void save(e.currentTarget);
            }}
          >
            <p>
              {config.running
                ? "监听中 · 修改后需要重启服务"
                : "尚未监听 · 首次保存将启动监听"}
            </p>
            <label>
              本机 IPv4 地址和端口
              <Input
                name="listen"
                required
                defaultValue={config.listen}
                placeholder="192.168.1.10:5060"
              />
            </label>
            <div className="flex gap-4 flex-wrap">
              <label className="grow">
                平台编号
                <Input
                  defaultValue={config.platform_id}
                  name="platform"
                  required
                  pattern="[0-9]{20}"
                  maxLength={20}
                />
              </label>
              <label>
                国标域
                <Input
                  defaultValue={config.realm}
                  name="realm"
                  required
                  pattern="[0-9]{10}"
                  maxLength={10}
                />
              </label>
            </div>
            <label className="flex! gap-2 items-center">
              <input type="checkbox" name="tcp" defaultChecked={config.tcp} />
              同时监听 TCP 和 UDP
            </label>
            <label>
              设备
              <select
                name="device"
                onChange={(e) => {
                  const field = e.currentTarget.form?.elements.namedItem(
                    "password",
                  ) as HTMLInputElement | null;
                  if (field) field.value = "";
                  say("");
                  fail("");
                }}
                disabled={!devices.length}
                className="block w-full mt-2 h-10 bg-background border rounded-md px-2"
              >
                {devices.map((d) => (
                  <option key={d.id} value={d.id}>
                    {d.name} · {d.id}{" "}
                    {config.configured.includes(d.id) ? "（已配置）" : ""}
                  </option>
                ))}
              </select>
            </label>
            {devices.length ? (
              <label>
                设备 SIP 密码
                <Input
                  type="password"
                  name="password"
                  autoComplete="new-password"
                  placeholder="留空保留原密码"
                  required={!config.configured.length}
                  maxLength={256}
                />
              </label>
            ) : (
              <p>请先在设备列表登记设备。</p>
            )}
            <p>只更新所选设备的密码。密码保存在本机 data/sip.json。</p>
            <Button
              className="w-full mt-5"
              disabled={busy || (!devices.length && !config.configured.length)}
            >
              {busy ? "正在保存…" : config.running ? "保存配置" : "保存并启动"}
            </Button>
          </form>
        ) : (
          busy && <p>正在读取配置…</p>
        )}
        {message && <p role="status">{message}</p>}
        {error && <p role="alert">{error}</p>}
      </dialog>
    </>
  );
}
