import { expect, test } from '@playwright/test';

test.describe('TKT-KEEL-56: Adaptive Settings & SQL Preview Copy', () => {
	test('Settings syncs memory from .wslconfig, shows hardware recommendation, and defaults WSLg off', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.addInitScript(() => {
			const wslUpdates: Record<string, unknown>[] = [];
			Object.defineProperty(window, '__keelWslUpdates', {
				get: () => wslUpdates
			});

			let wslStatus = {
				wslInstalled: true,
				distroExists: true,
				distroRunning: true,
				distroName: 'keel-wsl',
				vhdxPath: 'C:\\Users\\demo\\AppData\\Local\\Keel\\ext4.vhdx',
				vhdxSizeBytes: 512 * 1024 * 1024,
				memoryLimitGb: 6,
				swapGb: 2,
				autoMemoryReclaim: 'gradual',
				sparseVhd: true,
				dnsTunneling: true,
				autoProxy: true,
				guiApplications: false,
				cliShimInstalled: false,
				wslconfigExists: true,
				recommended: {
					hostRamGb: 16,
					availableDiskGb: 120,
					memoryLimitGb: 4,
					swapGb: 4,
					autoMemoryReclaim: 'gradual',
					guiApplications: false,
					memoryOptionsGb: [2, 4, 6, 8],
					rationale:
						'Detected 16 GB host RAM: 4 GB WSL2 RAM, 4 GB swap, headless mode (WSLg off).'
				}
			};

			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string, args?: Record<string, unknown>) => {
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
						case 'get_wsl_status':
							return wslStatus;
						case 'get_wsl_recommended_profile':
							return wslStatus.recommended;
						case 'get_cli_shim_status':
							return {
								installed: false,
								shimDir: 'C:\\Users\\demo\\AppData\\Local\\Keel\\bin',
								inUserPath: false,
								dockerShimExists: false,
								composeShimExists: false,
								pipeAlias: '//./pipe/docker_engine',
								pipeAvailable: true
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
								wslLimitMb: 6144,
								cpuPct: 1.2,
								diskUsedGb: 0.5,
								reclaimableMb: 0,
								activeAlerts: 0,
								sampledAt: Date.now(),
								runningContainers: 1,
								totalContainers: 1
							};
						case 'get_docker_daemon_config':
							return { insecureRegistries: [], registryMirrors: [], customCaHosts: [] };
						case 'registry_list_profiles':
							return [];
						case 'update_wsl_config': {
							const upd = (args?.update ?? {}) as Record<string, unknown>;
							wslUpdates.push(upd);
							wslStatus = { ...wslStatus, ...upd };
							return upd;
						}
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

		await page.setViewportSize({ width: 1240, height: 860 });
		await page.goto('/settings', { waitUntil: 'networkidle' });

		// Single source of truth: 6 GB from .wslconfig wins over stale 4 GB in config.json
		await expect(page.getByText('memory=6GB')).toBeVisible();

		// Hardware badge & Use Recommended button visible
		await expect(page.getByText('Host: 16 GB RAM')).toBeVisible();
		const useRecommendedBtn = page.getByRole('button', { name: 'Use Recommended' });
		await expect(useRecommendedBtn).toBeVisible();

		// Linux GUI Apps (WSLg) defaults to false (off)
		await expect(page.getByText('guiApplications=false')).toBeVisible();
		const wslgToggle = page.getByRole('switch', { name: 'Linux GUI Apps (WSLg)' });
		await expect(wslgToggle).toHaveAttribute('aria-checked', 'false');

		// Clicking Use Recommended updates RAM to 4 GB, swap to 4 GB, and keeps WSLg false
		await useRecommendedBtn.click();
		await expect(page.getByText('memory=4GB')).toBeVisible();
		await expect(page.getByText('swap=4GB')).toBeVisible();

		const updates = await page.evaluate(
			() => (window as unknown as { __keelWslUpdates: Record<string, unknown>[] }).__keelWslUpdates
		);
		expect(updates.length).toBe(1);
		expect(updates[0]?.memoryLimitGb).toBe(4);
		expect(updates[0]?.swapGb).toBe(4);
		expect(updates[0]?.guiApplications).toBe(false);

		expect(pageErrors).toEqual([]);
	});

	test('Databases SQL Preview modals provide working Copy SQL buttons', async ({ page }) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.addInitScript(() => {
			const copiedTexts: string[] = [];
			Object.defineProperty(window, '__keelSqlCopiedTexts', {
				get: () => copiedTexts
			});
			Object.defineProperty(navigator, 'clipboard', {
				configurable: true,
				value: {
					writeText: async (text: string) => {
						copiedTexts.push(text);
					},
					readText: async () => copiedTexts[copiedTexts.length - 1] ?? ''
				}
			});

			const pgConn = {
				id: 'docker:pg-56',
				name: 'neon',
				engine: 'postgres',
				source: 'docker',
				host: '127.0.0.1',
				port: 5432,
				database: 'neon',
				username: 'postgres',
				containerId: 'cid-pg-56',
				containerRunning: true,
				hasPassword: false,
				sslMode: 'disable',
				caCertPath: null
			};

			const cols = [
				{
					name: 'id',
					dataType: 'bigint',
					nullable: false,
					isPrimaryKey: true,
					defaultValue: "nextval('users_id_seq')"
				}
			];

			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return {
								theme: 'light',
								wslMemoryGb: 4,
								minimizeToTray: true,
								launchAtLogin: false,
								cliShimEnabled: false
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
								activeAlerts: 0,
								sampledAt: Date.now(),
								runningContainers: 1,
								totalContainers: 1
							};
						case 'db_list_connections':
							return [pgConn];
						case 'db_connect':
						case 'db_switch_database':
							return pgConn;
						case 'db_sql_list_databases':
							return ['neon'];
						case 'db_list_tables':
							return [{ schema: 'public', name: 'users', rowEstimate: 1, hasPrimaryKey: true }];
						case 'db_get_table_structure':
							return cols;
						case 'db_query_rows':
							return {
								schema: 'public',
								table: 'users',
								columns: cols,
								rows: [{ id: 1 }],
								totalCount: 1,
								limit: 50,
								offset: 0,
								hasPrimaryKey: true
							};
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

		await page.setViewportSize({ width: 1240, height: 860 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		// 1. Create Database Modal SQL Preview copy
		const createDbBtn = page.locator('button[aria-label="Create database"]');
		await expect(createDbBtn).toBeVisible();
		await expect(createDbBtn).toBeEnabled();
		await createDbBtn.click();

		const dbModal = page.locator('[role="dialog"]').filter({ hasText: 'Create Database' });
		await expect(dbModal).toBeVisible();
		await dbModal.locator('#create-db-name').fill('analytics_db');
		const dbCopyBtn = dbModal.locator('button[aria-label="Copy SQL preview"]');
		await expect(dbCopyBtn).toBeVisible();
		await dbCopyBtn.click();
		await expect(dbCopyBtn).toContainText('Copied');
		await dbModal.locator('button[aria-label="Close modal"]').click();

		// 2. Create Table Modal SQL Preview copy
		const createTableBtn = page.locator('button[aria-label="Create table"]');
		await expect(createTableBtn).toBeVisible();
		await expect(createTableBtn).toBeEnabled();
		await createTableBtn.click();

		const tableModal = page.locator('[role="dialog"]').filter({ hasText: 'Create Table' });
		await expect(tableModal).toBeVisible();
		const tableCopyBtn = tableModal.locator('button[aria-label="Copy SQL preview"]');
		await expect(tableCopyBtn).toBeVisible();
		await tableCopyBtn.click();
		await expect(tableCopyBtn).toContainText('Copied');
		await tableModal.locator('button[aria-label="Close modal"]').click();

		const copied = await page.evaluate(
			() => (window as unknown as { __keelSqlCopiedTexts: string[] }).__keelSqlCopiedTexts
		);
		expect(copied.length).toBe(2);
		expect(copied[0]).toContain('CREATE DATABASE');
		expect(copied[0]).toContain('analytics_db');
		expect(copied[1]).toContain('CREATE TABLE');

		expect(pageErrors).toEqual([]);
	});
});
