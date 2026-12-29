import fs from "node:fs";
import path from "node:path";
import { expect, test, type Page } from "@playwright/test";

type RuntimeInfo = {
  baseUrl: string;
  zlmA: string;
  zlmB: string;
  onvifXaddr: string;
};

function readRuntime(): RuntimeInfo {
  const raw = fs.readFileSync(
    path.resolve(process.cwd(), ".e2e-runtime.json"),
    "utf8",
  );
  return JSON.parse(raw) as RuntimeInfo;
}

const ADMIN_PASS = "E2E-Admin-Strong-12345";

async function loginAs(page: Page, username: string, password: string) {
  await page.goto("/");
  await page.locator('input[type="text"], input:not([type])').first().fill(username);
  await page.locator('input[type="password"]').first().fill(password);
  await page.getByRole("button", { name: /登录|立即登录/ }).click();
  await expect(page.getByRole("navigation").first()).toBeVisible();
}

async function navClick(page: Page, label: string) {
  await page
    .getByRole("complementary", { name: "主导航" })
    .getByRole("button", { name: label, exact: true })
    .click();
}

test.describe.serial("Rust WVP Browser Regression Suite", () => {
  test("1. Admin setup, light/dark theme tokens, and responsive Dense Dashboard layout", async ({
    page,
  }) => {
    await page.goto("/");

    // First-time admin setup flow.
    await expect(page.locator('input[type="password"]').first()).toBeVisible();
    const pwInputs = page.locator('input[type="password"]');
    const pwCount = await pwInputs.count();
    for (let i = 0; i < pwCount; i++) {
      await pwInputs.nth(i).fill(ADMIN_PASS);
    }
    await page.getByRole("button", { name: /创建|设置|初始化|登录/ }).click();
    await expect(page.getByRole("heading", { name: /运行概览/ })).toBeVisible();

    // Theme switching: light -> dark -> verify CSS semantic tokens + persistence across reload.
    await page.getByRole("button", { name: "浅色" }).click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
    const lightBg = await page.evaluate(() =>
      getComputedStyle(document.documentElement).getPropertyValue("--background").trim(),
    );

    await page.getByRole("button", { name: "深色" }).click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
    const darkBg = await page.evaluate(() =>
      getComputedStyle(document.documentElement).getPropertyValue("--background").trim(),
    );
    expect(lightBg).not.toEqual(darkBg);

    await page.reload();
    await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");

    // Responsive breakpoints check: 1440, 1024, 390px -> zero horizontal document overflow.
    for (const vp of [
      { width: 1440, height: 900 },
      { width: 1024, height: 768 },
      { width: 390, height: 844 },
    ]) {
      await page.setViewportSize(vp);
      const overflow = await page.evaluate(
        () => document.documentElement.scrollWidth - window.innerWidth,
      );
      expect(overflow, `horizontal overflow at ${vp.width}px`).toBeLessThanOrEqual(2);
    }
    await page.setViewportSize({ width: 1440, height: 900 });
  });

  test("S3 selection ignores stale responses and failed loads cannot be saved", async ({ page }, info) => {
    await loginAs(page, "admin", ADMIN_PASS);
    await page.getByRole("button", { name: /计划录像/ }).first().click();
    const targets = ["default", "east", "west"].map((id) => ({
      id, enabled: true, endpoint: `https://${id}.example.invalid`, bucket: id, record_count: 0,
    }));
    let failEast = false;
    let release!: () => void;
    const waiting = new Promise<void>((resolve) => { release = resolve; });
    await page.route("**/cloud-records/s3/config?*", async (route) => {
      const id = new URL(route.request().url()).searchParams.get("id");
      if (id === "east") {
        if (failEast) return route.fulfill({ status: 503 });
        await waiting;
      }
      const target = targets.find((t) => t.id === id);
      await route.fulfill({ json: { ...target, targets, routes: [], access_key: "demo",
        prefix: "record/", remote_retention_days: 30, path_style: true } });
    });
    await page.getByRole("button", { name: "存储与归档" }).click();
    const east = page.getByRole("button", { name: /east/ }).first();
    await east.click();
    await expect(page.getByText("正在加载 east 的配置…")).toBeVisible();
    await page.getByRole("button", { name: /west/ }).first().click();
    release();
    const endpoint = page.getByLabel(/内网 Endpoint 地址/);
    await expect(endpoint).toHaveValue("https://west.example.invalid");
    for (const theme of ["浅色","深色"]) {
      await page.getByRole("button", { name: theme + "主题", exact: true }).click();
      for (const width of [1440,1280,1024,390]) {
        await page.setViewportSize({width,height:900});
        await expect(endpoint).toHaveValue("https://west.example.invalid");
        const header = page.locator(".rec-box-head").filter({hasText:"S3 / MinIO"});
        expect(await header.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(2);
        await page.screenshot({path:info.outputPath(`s3-${theme}-${width}.png`)});
        expect(await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)).toBeLessThanOrEqual(2);
      }
      await page.setViewportSize({width:1440,height:900});
    }
    failEast = true;
    await east.click();
    await expect(page.getByRole("button", {name:"重新加载 east"})).toBeVisible();
    await expect(page.getByRole("button", {name:"保存节点配置"})).toHaveCount(0);
    failEast = false;
    await page.getByRole("button", {name:"重新加载 east"}).press("Enter");
    await expect(endpoint).toHaveValue("https://east.example.invalid");
  });

  test("Storage operations: capacity, stale data, responsive alerts and plan drill-down", async ({ page }, info) => {
    await loginAs(page, "admin", ADMIN_PASS);
    await page.getByRole("button", { name: /计划录像/ }).first().click();
    const panel = page.getByRole("region", { name: "存储运维" });
    await expect(panel.getByText("当前没有处于录制时段的计划")).toBeVisible();
    const id = "34020000001320000001";
    let fail = false;
    await page.route("**/api/v1/cloud-records/storage", async (route) => {
      if (fail) return route.fulfill({ status: 503 });
      await route.fulfill({ json: {
        disk: { status: "warning", total_bytes: 1024 ** 4, available_bytes: 80 * 1024 ** 3 },
        watermark_bytes: 10 * 1024 ** 3, total_bytes: 8 * 1024 ** 3, usage_percent: 80,
        record_count: 207, last_cleanup: null, cleanup_failed: 1, alert: false,
        recording: { enabled_plans: 42, active: 31, due: 32, missing: 2, stale: 1, not_recording: 1,
          missing_channels: [
            { channel_id: id, name: "东区地下停车场北侧出入口高清全景摄像机", reason: "segment_timeout", last_end: 1710010200 },
            { channel_id: "34020000001320000002", name: "西门监控", reason: "not_recording", last_end: null },
          ] },
      } });
    });
    const refresh = panel.getByRole("button", { name: "刷新", exact: true });
    await refresh.click();
    await expect(panel.getByText("分片超时", { exact: true })).toBeVisible();
    for (const theme of ["浅色", "深色"]) {
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.getByRole("button", { name: theme + "主题", exact: true }).click();
      for (const width of [1440, 1280, 1024, 390]) {
        await page.setViewportSize({ width, height: 900 });
        await expect(panel.getByText(id)).toBeVisible();
        expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBeLessThanOrEqual(2);
        await page.screenshot({path: info.outputPath("storage-" + theme + "-" + width + ".png"), fullPage: true});
      }
    }
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.setViewportSize({ width: 720, height: 450 });
    await expect(panel.getByText(id)).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBeLessThanOrEqual(2);
    await page.setViewportSize({ width: 1440, height: 900 });
    fail = true;
    await refresh.click();
    await expect(panel.getByText(/刷新失败/)).toBeVisible();
    await expect(panel.getByText(id)).toBeVisible();
    fail = false;
    await panel.getByRole("button", { name: /重试/ }).click();
    await expect(panel.getByText(/刷新失败/)).toHaveCount(0);
    await panel.getByRole("textbox").fill(id);
    await panel.getByRole("button", { name: "查看计划" }).press("Enter");
    await expect(page.getByLabel("搜索录像计划通道")).toHaveValue(id);
  });

  test("2. Multi-node ZLM scheduling, maintenance draining, consecutive-failure degradation, and sessions modal", async ({
    page,
  }) => {
    const rt = readRuntime();
    await loginAs(page, "admin", ADMIN_PASS);

    // Navigate to Media Nodes.
    await navClick(page, "媒体节点");
    await expect(page.getByRole("region", { name: "媒体节点管理" })).toBeVisible();

    // Register node-a (zone-a) and node-b (zone-b, fail_threshold=3) via API within session cookie,
    // then verify full UI interaction.
    for (const cfg of [
      { id: "node-a", name: "A区主力ZLM", url: rt.zlmA, zone: "zone-a" },
      { id: "node-b", name: "B区边缘ZLM", url: rt.zlmB, zone: "zone-b" },
    ]) {
      const status = await page.evaluate(async (c) => {
        const res = await fetch("/api/v1/media/nodes", {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: JSON.stringify({
            id: c.id,
            name: c.name,
            url: c.url,
            secret: "e2e-zlm-secret-123",
            allow_plain_http: true,
            rtp_ip: "127.0.0.1",
            rtp_port_min: 30000,
            rtp_port_max: 30500,
            max_streams: 100,
            weight: 100,
            fail_threshold: 3,
            network_zone: c.zone,
            enabled: true,
          }),
        });
        return res.status;
      }, cfg);
      expect(status).toBe(201);
    }

    // Probe all nodes via UI button -> both show 在线.
    await page.getByRole("button", { name: "全量探测" }).click();
    await expect(page.getByText("A区主力ZLM")).toBeVisible();
    await expect(page.getByText("B区边缘ZLM")).toBeVisible();
    await expect(page.getByText(/全量探测完成：在线 2/)).toBeVisible();

    // Put node-b into maintenance mode via UI -> confirms status 维护模式 and avoids node-b on route resolve.
    const rowB = page.locator("tr", { hasText: "B区边缘ZLM" });
    await rowB.getByRole("button", { name: "维护" }).click();
    await page.getByRole("button", { name: "进入维护" }).click();
    await expect(rowB.getByText("维护模式").first()).toBeVisible();

    // Route simulator for zone-b must avoid maintenance node-b and fall back to node-a.
    await page
      .getByRole("group", { name: "出口路由试算网域" })
      .getByRole("button", { name: "zone-b" })
      .click();
    await expect(page.getByText(/调度命中：A区主力ZLM/)).toBeVisible();
    await expect(page.getByText("（跨区回退）")).toBeVisible();

    // Exit maintenance mode on node-b -> returns to 在线.
    await rowB.getByRole("button", { name: "退出维护" }).click();
    await page.getByRole("button", { name: "退出维护" }).last().click();
    await expect(rowB.getByText("在线").first()).toBeVisible();

    // Open per-node running sessions modal.
    await rowB.getByRole("button", { name: "会话" }).click();
    await expect(page.getByRole("heading", { name: /节点运行会话/ })).toBeVisible();
    await expect(page.getByText("当前节点暂无运行中的业务会话")).toBeVisible();
    await page.getByRole("button", { name: "关闭会话窗口" }).click();

    // Simulate node-b outage -> 1st probe enters 降级/告警 · 失败 1/3 (NOT offline); 3rd probe enters 离线失联.
    await fetch(`${rt.zlmB}/__mock/down`, {
      method: "POST",
      body: JSON.stringify({ down: true }),
    });
    await rowB.getByRole("button", { name: "探测" }).click();
    await expect(rowB.getByText(/失败 1\/3/).first()).toBeVisible();
    await rowB.getByRole("button", { name: "探测" }).click();
    await expect(rowB.getByText(/失败 2\/3/).first()).toBeVisible();
    await rowB.getByRole("button", { name: "探测" }).click();
    await expect(rowB.getByText("离线失联").first()).toBeVisible();

    // Recover node-b -> next probe auto-recovers back to 在线!
    await fetch(`${rt.zlmB}/__mock/down`, {
      method: "POST",
      body: JSON.stringify({ down: false }),
    });
    await rowB.getByRole("button", { name: "探测" }).click();
    await expect(rowB.getByText("在线").first()).toBeVisible();
  });

  test("3. ONVIF multi-zone relay, 4-stage diagnosis, immediate list refresh, and pure-ONVIF onboarding", async ({
    page,
  }) => {
    const rt = readRuntime();
    await loginAs(page, "admin", ADMIN_PASS);

    // Open Devices -> ONVIF tab (leave it open to test immediate refresh on enroll!).
    await navClick(page, "设备接入");
    await page.getByRole("button", { name: /ONVIF 摄像机/ }).click();
    await page.getByRole("button", { name: "ONVIF 发现与接入" }).first().click();

    const dlg = page.locator("dialog[open]");
    await expect(dlg.getByText("ONVIF 多网段发现、诊断与接入")).toBeVisible();

    // Save a discovery relay for zone-b.
    await dlg.locator("#onvif-target").fill("127.0.0.1:13702");
    await dlg.getByLabel("目标网络区域", { exact: true }).fill("zone-b");
    await dlg.getByRole("button", { name: "保存代理" }).click();
    await dlg.getByPlaceholder(/代理名称/).fill("B区机房代理");
    await dlg.getByRole("button", { name: "确认保存" }).click();
    await expect(dlg.getByRole("button", { name: /^B区机房代理/ })).toBeVisible();

    // Fill mock ONVIF XAddr + credentials and run 4-stage connectivity diagnosis.
    await dlg.getByPlaceholder("http://192.168.1.50/onvif/device_service").fill(rt.onvifXaddr);
    await dlg.getByPlaceholder(/例如：B区东门球机/).fill("B区走廊ONVIF");
    await dlg.getByRole("button", { name: "分步连通性诊断" }).click();
    await expect(dlg.getByText("1. 发现可达性：")).toBeVisible();
    await expect(dlg.getByText("2. ONVIF 登录与取流：")).toBeVisible();
    await expect(dlg.getByText(/已匹配区域「zone-b」/)).toBeVisible();
    await expect(dlg.getByText("4. ZLM RTSP 拉流与出图：")).toBeVisible();

    // Enroll ONVIF camera -> dialog closes and already-open ONVIF table refreshes immediately!
    await dlg.getByRole("button", { name: "连接并接入" }).click();
    await expect(page.getByText("B区走廊ONVIF", { exact: true })).toBeVisible();
    await expect(page.locator("tr", { hasText: "B区走廊ONVIF" }).getByText("zone-b")).toBeVisible();

    // Pure ONVIF onboarding wizard must complete Steps 1-4 (4 / 5) without GB SIP enabled!
    await navClick(page, "运行概览");
    await expect(page.getByText("已完成 4 / 5")).toBeVisible();
    await expect(page.getByText(/纯 ONVIF \/ 非国标免 SIP/)).toBeVisible();
  });

  test("4. Cross-page batch selection scope warning and RBAC cross-account isolation", async ({
    page,
    browser,
  }) => {
    await loginAs(page, "admin", ADMIN_PASS);

    // Seed 28 GB devices via API so page 1 has 25 and page 2 has 3.
    const seeded = await page.evaluate(async () => {
      for (let i = 1; i <= 28; i++) {
        const id = `34020000001320${String(i).padStart(6, "0")}`;
        const r = await fetch("/api/v1/devices", {
          method: "POST",
          headers: { "X-WVP": "1", "Content-Type": "application/json" },
          body: JSON.stringify({ id, name: `测试国标设备-${String(i).padStart(2, "0")}` }),
        });
        if (!r.ok && r.status !== 409) return r.status;
      }
      return 200;
    });
    expect(seeded).toBe(200);

    // Open GB Devices list, switch to 25/page so 28 devices span 2 pages,
    // select 2 devices on Page 1, navigate to Page 2, select 1 device.
    await navClick(page, "设备接入");
    await page.getByRole("button", { name: /国标 GB\/T 28181/ }).click();
    await page.getByRole("combobox", { name: "每页条数" }).click();
    await page.getByRole("option", { name: "25 条/页" }).click();
    const checkboxes = page.locator('tbody input[type="checkbox"]');
    await expect(checkboxes.first()).toBeVisible();
    await checkboxes.nth(0).check();
    await checkboxes.nth(1).check();
    await expect(page.getByText("已选 2 台设备")).toBeVisible();

    await page.getByRole("button", { name: "下一页" }).click();
    await expect(page.getByTestId("hidden-selection-warning")).toContainText("含当前页/筛选外 2 台");
    await page.locator('tbody input[type="checkbox"]').nth(0).check();
    await expect(page.getByText("已选 3 台设备")).toBeVisible();

    // Trim selection to current page only.
    await page.getByRole("button", { name: "仅保留本页 (1)" }).click();
    await expect(page.getByText("已选 1 台设备")).toBeVisible();
    await expect(page.getByTestId("hidden-selection-warning")).toHaveCount(0);

    // Create restricted role & user scoped ONLY to device #1 (device:list only, no device:add / user:manage).
    const setupRbac = await page.evaluate(async () => {
      const r1 = await fetch("/api/v1/roles", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          name: "e2e_viewer",
          description: "受限查看员",
          actions: ["device:list"],
          scopes: ["device:34020000001320000001"],
        }),
      });
      if (!r1.ok) return `role:${r1.status}`;
      const r2 = await fetch("/api/v1/users", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          username: "op_e2e",
          password: "Operator-E2E-Pass-123",
          roles: ["e2e_viewer"],
        }),
      });
      return r2.ok ? "ok" : `user:${r2.status}`;
    });
    expect(setupRbac).toBe("ok");

    // Sign in as restricted user in a completely isolated browser context.
    const ctx2 = await browser.newContext();
    const page2 = await ctx2.newPage();
    await loginAs(page2, "op_e2e", "Operator-E2E-Pass-123");

    // Admin-only navigation items must NOT be shown.
    await expect(page2.getByRole("button", { name: /访问权限/ })).toHaveCount(0);
    await expect(page2.getByRole("button", { name: /审计日志/ })).toHaveCount(0);

    // Scoped device list shows ONLY device #1 and hides "添加国标设备".
    await navClick(page2, "设备接入");
    await expect(page2.getByText("测试国标设备-01")).toBeVisible();
    await expect(page2.getByText("测试国标设备-02")).toHaveCount(0);
    await expect(page2.getByRole("button", { name: "添加国标设备" })).toHaveCount(0);

    // Direct privileged API call must return 403 Forbidden.
    const forbiddenStatus = await page2.evaluate(async () => {
      const res = await fetch("/api/v1/media/nodes", {
        method: "POST",
        headers: { "X-WVP": "1", "Content-Type": "application/json" },
        body: JSON.stringify({
          id: "unauth-node",
          name: "越权节点",
          url: "http://127.0.0.1:9999",
          secret: "x",
          allow_plain_http: true,
        }),
      });
      return res.status;
    });
    expect(forbiddenStatus).toBe(403);
    await ctx2.close();
  });
});
