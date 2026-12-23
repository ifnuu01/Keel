import { expect, test, type Page } from "@playwright/test";

async function installStub(page: Page): Promise<Error[]> {
  const pageErrors: Error[] = [];
  page.on("pageerror", (err) => pageErrors.push(err));
  await page.addInitScript(() => {
    const calls: { cmd: string; args?: Record<string, unknown> }[] = [];
    Object.defineProperty(window, "__keelCalls", { get: () => calls });

    const engine = {
      connected: true,
      activePipe: "//./pipe/keel_docker_engine",
      endpoint: "//./pipe/keel_docker_engine",
      wslDistro: "keel-wsl",
      message: null,
    };
    const outdated = {
      alpine: "3.21.3",
      docker: "27.3.1-r5",
      containerd: "2.0.0-r5",
      runc: "1.2.2-r5",
      updateAvailable: true,
    };
    const conn = {
      id: "c1",
      name: "Shop",
      engine: "postgres",
      source: "manual",
      host: "127.0.0.1",
      port: 5432,
      database: "shop",
      username: "demo",
      containerId: null,
      containerRunning: false,
      hasPassword: false,
      sslMode: "disable",
      caCertPath: null,
    };
    const cols = [
      {
        name: "id",
        dataType: "bigint",
        nullable: false,
        isPrimaryKey: true,
        defaultValue: null,
      },
      {
        name: "label",
        dataType: "text",
        nullable: true,
        isPrimaryKey: false,
        defaultValue: null,
      },
    ];

    (
      window as unknown as { __TAURI_INTERNALS__: unknown }
    ).__TAURI_INTERNALS__ = {
      invoke: async (cmd: string, args?: Record<string, unknown>) => {
        calls.push({ cmd, args });
        switch (cmd) {
          case "list_active_builds":
          case "registry_list_profiles":
            return [];
          case "get_app_config":
            return {
              theme: "light",
              minimizeToTray: true,
              trayCloseBehavior: "destroy-webview",
              launchAtLogin: false,
              cliShimEnabled: false,
              wslMemoryGb: 4,
              engineMode: "keel-isolated",
              idleSleepMinutes: null,
              onboardingResumePending: false,
            };
          case "get_engine_status":
            return engine;
          case "sleep_engine":
            return { ...engine, connected: false };
          case "get_telemetry_snapshot":
            return {
              engineOnline: true,
              keelRamMb: 40,
              wslUsedMb: 380,
              wslLimitMb: 4096,
              cpuPct: 1,
              diskUsedGb: 0.5,
              reclaimableMb: 0,
              activeAlerts: 0,
              sampledAt: Date.now(),
              runningContainers: 2,
              totalContainers: 3,
            };
          case "get_docker_daemon_config":
            return {
              insecureRegistries: [],
              registryMirrors: [],
              customCaHosts: [],
            };
          case "get_engine_package_versions":
            return outdated;
          case "upgrade_engine_packages":
            return {
              alpine: "3.22.8",
              docker: "28.3.3-r5",
              containerd: "2.1.5-r2",
              runc: "1.3.7-r0",
              updateAvailable: false,
            };
          case "db_list_connections":
            return [conn];
          case "db_connect":
            return conn;
          case "db_sql_list_databases":
            return ["shop"];
          case "db_list_tables":
            return [
              {
                schema: "public",
                name: "orders",
                rowEstimate: 1,
                hasPrimaryKey: true,
              },
            ];
          case "db_get_table_structure":
            return cols;
          case "db_query_rows":
            return {
              schema: "public",
              table: "orders",
              columns: cols,
              rows: [{ id: "9007199254740993", label: "first" }],
              totalCount: 1,
              limit: 50,
              offset: 0,
              hasPrimaryKey: true,
            };
          case "db_update_row":
            return 0;
          default:
            return null;
        }
      },
      transformCallback: () => 1,
      unregisterCallback: () => {},
    };
  });
  await page.setViewportSize({ width: 1280, height: 860 });
  return pageErrors;
}

async function callsTo(
  page: Page,
  cmd: string,
): Promise<{ args?: Record<string, unknown> }[]> {
  return page.evaluate(
    (name) =>
      (
        window as unknown as {
          __keelCalls: { cmd: string; args?: Record<string, unknown> }[];
        }
      ).__keelCalls.filter((c) => c.cmd === name),
    cmd,
  );
}

test.describe("TKT-KEEL-92: confirmations before stopping work, exact row edits", () => {
  test("Sleep asks first while containers run and does nothing when declined", async ({
    page,
  }) => {
    const pageErrors = await installStub(page);
    await page.goto("/settings", { waitUntil: "networkidle" });

    const dialog = page.locator('.k-modal[role="alertdialog"]');
    await page.getByRole("button", { name: /^Sleep/ }).click();
    await expect(dialog).toContainText("Sleep with 2 running containers?");
    await dialog.getByRole("button", { name: "Keep Running" }).click();
    await expect(dialog).toBeHidden();
    expect(await callsTo(page, "sleep_engine")).toHaveLength(0);

    await page.getByRole("button", { name: /^Sleep/ }).click();
    await dialog
      .getByRole("button", { name: "Stop Containers & Sleep" })
      .click();
    await expect
      .poll(async () => (await callsTo(page, "sleep_engine")).length)
      .toBe(1);
    expect(pageErrors).toEqual([]);
  });

  test("Engine update asks first, then shows the new versions", async ({
    page,
  }) => {
    const pageErrors = await installStub(page);
    await page.goto("/settings", { waitUntil: "networkidle" });

    await expect(page.getByText("Docker 27.3.1-r5")).toBeVisible();
    await page.getByRole("button", { name: "Update Engine" }).click();
    expect(await callsTo(page, "upgrade_engine_packages")).toHaveLength(0);
    await page.getByRole("button", { name: "Update & Restart Engine" }).click();
    await expect(
      page.getByRole("button", { name: "Check for Fixes" }),
    ).toBeVisible();
    await expect(page.getByText("Engine packages updated")).toBeVisible();
    expect(await callsTo(page, "upgrade_engine_packages")).toHaveLength(1);
    expect(pageErrors).toEqual([]);
  });

  test("Saving a row keeps a 64-bit key exact and reports when no row matched", async ({
    page,
  }) => {
    const pageErrors = await installStub(page);
    await page.goto("/databases", { waitUntil: "networkidle" });

    await expect(page.getByText("9007199254740993").first()).toBeVisible();
    await page.locator("#db-row-form input").last().fill("second");
    await page.getByRole("button", { name: "Save Row" }).click();
    await expect(page.getByText("No row was updated")).toBeVisible();
    await expect(page.getByText("Row saved")).toHaveCount(0);

    const [update] = await callsTo(page, "db_update_row");
    expect(JSON.stringify(update?.args)).toContain('"9007199254740993"');
    expect(pageErrors).toEqual([]);
  });
});
