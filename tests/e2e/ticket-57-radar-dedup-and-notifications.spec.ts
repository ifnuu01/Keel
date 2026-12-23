import { expect, test } from '@playwright/test';

test.describe('TKT-KEEL-57: StatusBar Notification Popover & Dev Radar Conflict Peer Label', () => {
	test('StatusBar displays numeric alert count, opens notification preview popover, navigates to conflict/MCP tabs, and shows peer conflict name', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.addInitScript(() => {
			const report = {
				scannedAt: Date.now(),
				wslOnline: true,
				ports: [
					{
						pid: 0,
						processName: 'keel-postgres',
						source: 'docker',
						localAddress: '0.0.0.0',
						localPort: 5432,
						protocol: 'tcp',
						command: 'postgres:16-alpine',
						isWebService: false,
						isProtected: false,
						conflict: true,
						containerId: 'cid-pg-57',
						processStartTime: null
					},
					{
						pid: 4120,
						processName: 'postgres.exe',
						source: 'host',
						localAddress: '127.0.0.1',
						localPort: 5432,
						protocol: 'tcp',
						command: 'C:\\Program Files\\PostgreSQL\\16\\bin\\postgres.exe',
						isWebService: false,
						isProtected: false,
						conflict: true,
						containerId: null,
						processStartTime: 133840120000000000
					}
				],
				services: [],
				mcpProcesses: [
					{
						pid: 7742,
						ppid: 1,
						name: 'mcp-orphan.exe',
						command: 'mcp-server-filesystem --stdio',
						memoryMb: 92.4,
						orphaned: true,
						processStartTime: 133840120000000001
					}
				],
				conflictCount: 1,
				orphanCount: 1,
				orphanRamMb: 92.4
			};

			(
				window as unknown as { __TAURI_EVENT_PLUGIN_INTERNALS__: unknown }
			).__TAURI_EVENT_PLUGIN_INTERNALS__ = {
				unregisterListener: () => {}
			};

			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return {
								theme: 'light',
								minimizeToTray: true,
								trayCloseBehavior: 'destroy-webview',
								launchAtLogin: false,
								cliShimEnabled: false,
								wslMemoryGb: 4,
								engineMode: 'keel-isolated',
								idleSleepMinutes: null,
								onboardingResumePending: false
							};
						case 'get_engine_status':
							return {
								connected: true,
								activePipe: '//./pipe/keel_docker_engine',
								endpoint: '//./pipe/keel_docker_engine',
								wslDistro: 'keel-wsl',
								message: null
							};
						case 'get_telemetry_snapshot':
							return {
								engineOnline: true,
								keelRamMb: 40,
								wslUsedMb: 380,
								wslLimitMb: 4096,
								cpuPct: 1.2,
								diskUsedGb: 0.5,
								reclaimableMb: 0,
								activeAlerts: 2,
								sampledAt: Date.now(),
								runningContainers: 1,
								totalContainers: 1
							};
						case 'list_containers':
							return [];
						case 'list_compose_stacks':
							return [];
						case 'scan_dev_radar':
							return report;
						case 'plugin:event|listen':
							return 1;
						case 'plugin:event|unlisten':
							return null;
						default:
							return null;
					}
				},
				transformCallback: () => 1,
				unregisterCallback: () => {}
			};
		});

		await page.setViewportSize({ width: 1240, height: 820 });
		await page.goto('/containers', { waitUntil: 'networkidle' });

		// 1. Numeric alert count badge replaces plain orange dot
		const alertCountBadge = page.getByTestId('statusbar-alert-count');
		await expect(alertCountBadge).toBeVisible();
		await expect(alertCountBadge).toHaveText('2');

		// 2. Clicking Notifications opens preview popover without immediately navigating away
		const notifBtn = page.getByRole('button', { name: 'Notifications' });
		await notifBtn.click();
		await expect(page).toHaveURL(/\/containers/);

		const popover = page.getByRole('dialog', { name: 'Notifications preview' });
		await expect(popover).toBeVisible();
		await expect(popover.getByText('Port :5432 conflict')).toBeVisible();
		await expect(popover.getByText('keel-postgres vs postgres.exe')).toBeVisible();
		await expect(popover.getByText('Orphaned mcp-orphan.exe')).toBeVisible();

		// 3. Escape closes the popover cleanly via navStore OVERLAY_PRIORITY
		await page.keyboard.press('Escape');
		await expect(popover).toBeHidden();

		// 4. Re-open and click port conflict item -> navigates to /dev-radar and shows real peer name
		await notifBtn.click();
		await expect(popover).toBeVisible();
		await popover.getByRole('button', { name: /Port :5432 conflict/i }).click();

		await expect(popover).toBeHidden();
		await expect(page).toHaveURL(/\/dev-radar/);
		await expect(page.getByText('Conflict with postgres.exe')).toBeVisible();
		await expect(page.getByText('Conflict with keel-postgres')).toHaveCount(1);

		// Docker container row must NOT say "Conflict with keel-postgres"
		const dockerRow = page.locator('div').filter({ hasText: 'PID c:cid-pg' }).first();
		await expect(dockerRow).toContainText('Conflict with postgres.exe');

		expect(pageErrors).toEqual([]);
	});
});
