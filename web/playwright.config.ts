import fs from "node:fs";
import { defineConfig } from "@playwright/test";

const port = Number(process.env.WVP_E2E_PORT || "18190");
const baseURL = process.env.WVP_E2E_BASE_URL || `http://127.0.0.1:${port}`;

function resolveBrowserChannel(): "chrome" | "msedge" | undefined {
  if (process.env.CI || process.env.PLAYWRIGHT_USE_BUNDLED === "1") {
    return undefined;
  }
  if (process.platform === "win32") {
    if (fs.existsSync("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe")) {
      return "chrome";
    }
    if (fs.existsSync("C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe")) {
      return "msedge";
    }
  }
  return undefined;
}

export default defineConfig({
  testDir: "./e2e",
  fullyParallel: false,
  workers: 1,
  retries: process.env.CI ? 1 : 0,
  timeout: 45_000,
  expect: { timeout: 10_000 },
  reporter: process.env.CI ? [["github"], ["list"]] : [["list"]],
  use: {
    baseURL,
    browserName: "chromium",
    channel: resolveBrowserChannel(),
    headless: true,
    viewport: { width: 1440, height: 900 },
    trace: "on-first-retry",
  },
  webServer: process.env.WVP_E2E_BASE_URL
    ? undefined
    : {
        command: "node e2e/harness.mjs",
        url: `${baseURL}/healthz`,
        reuseExistingServer: false,
        timeout: 30_000,
      },
});
