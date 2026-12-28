import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const webDir = path.resolve(__dirname, "..");
const repoDir = path.resolve(webDir, "..");

const SERVER_PORT = Number(process.env.WVP_E2E_PORT || "18190");
const STATE_FILE = path.join(webDir, ".e2e-runtime.json");

function createMockZlm(zlmId) {
  let down = false;
  let streams = 0;
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const bodyStr = Buffer.concat(chunks).toString("utf8");
      if (req.url === "/__mock/down") {
        try {
          const parsed = JSON.parse(bodyStr || "{}");
          down = Boolean(parsed.down);
        } catch {
          down = !down;
        }
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ ok: true, down }));
        return;
      }
      if (down) {
        res.writeHead(503, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ code: -1, msg: "mock zlm down" }));
        return;
      }
      const method = (req.url || "").split("/").pop()?.split("?")[0] || "";
      let payload = { code: 0 };
      if (method === "getServerConfig") {
        payload = { code: 0, data: [{ "general.mediaServerId": zlmId }] };
      } else if (method === "getMediaList") {
        const list = Array.from({ length: streams }, (_, i) => ({
          vhost: "__defaultVhost__",
          app: "rtp",
          stream: `wvp_${i}`,
          bytesSpeed: 120000,
        }));
        payload = { code: 0, data: list };
      } else if (method === "listRtpServer") {
        payload = { code: 0, data: [] };
      } else if (method === "addStreamProxy") {
        streams += 1;
        payload = { code: 0, data: { key: `__defaultVhost__/rtp/${zlmId}_${streams}` } };
      } else if (method === "delStreamProxy") {
        streams = Math.max(0, streams - 1);
        payload = { code: 0, data: { flag: true } };
      } else if (method === "isMediaOnline") {
        payload = { code: 0, online: true };
      } else if (method === "getMediaInfo") {
        payload = {
          code: 0,
          online: true,
          tracks: [
            {
              codec_type: 0,
              codec_id_name: "H264",
              width: 1920,
              height: 1080,
              fps: 25,
            },
          ],
        };
      }
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify(payload));
    });
  });
  return new Promise((resolve, reject) => {
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolve({ server, port: addr.port, url: `http://127.0.0.1:${addr.port}` });
    });
  });
}

function createMockOnvif() {
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const body = Buffer.concat(chunks).toString("utf8");
      const addr = server.address();
      const ep = `http://127.0.0.1:${addr.port}/onvif/device_service`;
      let xml = `<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><Ok/></s:Body></s:Envelope>`;
      if (body.includes("GetSystemDateAndTime")) {
        xml = `<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetSystemDateAndTimeResponse><SystemDateAndTime><UTCDateTime><Time><Hour>12</Hour><Minute>0</Minute><Second>0</Second></Time><Date><Year>2026</Year><Month>12</Month><Day>28</Day></Date></UTCDateTime></SystemDateAndTime></GetSystemDateAndTimeResponse></s:Body></s:Envelope>`;
      } else if (body.includes("GetDeviceInformation")) {
        xml = `<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetDeviceInformationResponse><Manufacturer>E2ECam</Manufacturer><Model>IPC-ZoneB</Model><FirmwareVersion>V5.8</FirmwareVersion><SerialNumber>SN-E2E-01</SerialNumber><HardwareId>HW-1</HardwareId></GetDeviceInformationResponse></s:Body></s:Envelope>`;
      } else if (body.includes("GetCapabilities")) {
        xml = `<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetCapabilitiesResponse><Capabilities><Media><XAddr>${ep}</XAddr></Media><PTZ><XAddr>${ep}</XAddr></PTZ></Capabilities></GetCapabilitiesResponse></s:Body></s:Envelope>`;
      } else if (body.includes("GetProfiles")) {
        xml = `<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetProfilesResponse><Profiles token="p_main"><Name>Main</Name><VideoSourceConfiguration><SourceToken>vs1</SourceToken></VideoSourceConfiguration><VideoEncoderConfiguration><Encoding>H264</Encoding><Resolution><Width>1920</Width><Height>1080</Height></Resolution></VideoEncoderConfiguration></Profiles></GetProfilesResponse></s:Body></s:Envelope>`;
      } else if (body.includes("GetStreamUri")) {
        xml = `<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetStreamUriResponse><MediaUri><Uri>rtsp://127.0.0.1:554/e2e_stream</Uri></MediaUri></GetStreamUriResponse></s:Body></s:Envelope>`;
      }
      res.writeHead(200, { "Content-Type": "application/soap+xml; charset=utf-8" });
      res.end(xml);
    });
  });
  return new Promise((resolve, reject) => {
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolve({
        server,
        xaddr: `http://127.0.0.1:${addr.port}/onvif/device_service`,
      });
    });
  });
}

function findServerBinary() {
  const exe = process.platform === "win32" ? "wvp-server.exe" : "wvp-server";
  const candidates = [
    process.env.WVP_SERVER_BIN,
    path.join(repoDir, "target", "debug", exe),
    path.join(repoDir, "target", "release", exe),
  ].filter(Boolean);
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  throw new Error(
    `wvp-server binary not found; run 'cargo build --locked --bin wvp-server' first. Checked: ${candidates.join(", ")}`,
  );
}

async function waitHealthz(baseUrl) {
  for (let i = 0; i < 60; i++) {
    try {
      const res = await fetch(`${baseUrl}/healthz`);
      if (res.ok) return;
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error(`Timed out waiting for ${baseUrl}/healthz`);
}

async function main() {
  const bin = findServerBinary();
  const distDir = path.join(webDir, "dist");
  if (!fs.existsSync(path.join(distDir, "index.html"))) {
    throw new Error("web/dist/index.html missing; run 'pnpm --dir web build' first.");
  }

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "wvp-e2e-"));
  const linkWebDir = path.join(tmpDir, "web");
  fs.mkdirSync(linkWebDir, { recursive: true });
  fs.symlinkSync(
    distDir,
    path.join(linkWebDir, "dist"),
    process.platform === "win32" ? "junction" : "dir",
  );
  const dbPath = path.join(tmpDir, "e2e.db").replace(/\\/g, "/");
  const backupDir = path.join(tmpDir, "backups");
  fs.mkdirSync(backupDir, { recursive: true });

  const zlmA = await createMockZlm("zlm-e2e-a");
  const zlmB = await createMockZlm("zlm-e2e-b");
  const onvif = await createMockOnvif();

  const listen = `127.0.0.1:${SERVER_PORT}`;
  const baseUrl = `http://${listen}`;

  const child = spawn(bin, [], {
    cwd: tmpDir,
    env: {
      ...process.env,
      WVP_HTTP_LISTEN: listen,
      WVP_ALLOWED_HOSTS: `${listen},localhost:${SERVER_PORT}`,
      WVP_DATABASE_URL: `sqlite://${dbPath}?mode=rwc`,
      WVP_BACKUP_DIR: backupDir,
    },
    stdio: ["ignore", "pipe", "pipe"],
  });

  child.stderr.on("data", (d) => process.stderr.write(d));
  child.on("exit", (code) => {
    if (code !== null && code !== 0) {
      console.error(`wvp-server exited unexpectedly with code ${code}`);
    }
  });

  await waitHealthz(baseUrl);
  const runtimeInfo = {
    baseUrl,
    zlmA: zlmA.url,
    zlmB: zlmB.url,
    onvifXaddr: onvif.xaddr,
  };
  fs.writeFileSync(STATE_FILE, JSON.stringify(runtimeInfo, null, 2));
  console.log("WVP_E2E_READY", JSON.stringify(runtimeInfo));

  function shutdown() {
    try {
      child.kill("SIGTERM");
    } catch {
      /* ignore */
    }
    try {
      zlmA.server.close();
      zlmB.server.close();
      onvif.server.close();
    } catch {
      /* ignore */
    }
    try {
      fs.rmSync(STATE_FILE, { force: true });
      fs.rmSync(tmpDir, { recursive: true, force: true });
    } catch {
      /* ignore */
    }
    process.exit(0);
  }

  process.on("SIGINT", shutdown);
  process.on("SIGTERM", shutdown);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
