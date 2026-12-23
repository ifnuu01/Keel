import { expect, test } from '@playwright/test';

test.describe('TKT-KEEL-55: Frontend Lifecycle, Race Guards & Hygiene', () => {
	test('MySQL Copy INSERT escapes backslashes and ConfirmDialog focuses Cancel on danger actions', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.addInitScript(() => {
			let copiedTexts: string[] = [];
			Object.defineProperty(window, '__keelCopiedTexts', {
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

			const mysqlConn = {
				id: 'docker:mysql-55',
				name: 'keel_mysql_55',
				engine: 'mysql',
				source: 'docker',
				host: '127.0.0.1',
				port: 3306,
				database: 'app_db',
				username: 'root',
				containerId: 'cid-mysql-55',
				containerRunning: true,
				hasPassword: false,
				sslMode: 'prefer',
				caCertPath: null
			};

			const cols = [
				{
					name: 'id',
					dataType: 'bigint',
					nullable: false,
					isPrimaryKey: true,
					defaultValue: 'auto_increment'
				},
				{ name: 'path', dataType: 'varchar(255)', nullable: false, isPrimaryKey: false, defaultValue: null },
				{ name: 'notes', dataType: 'text', nullable: true, isPrimaryKey: false, defaultValue: null }
			];

			const rows = [
				{ id: 1, path: "C:\\Users\\demo\\O'Reilly", notes: 'ok' }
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
								cliShimEnabled: true
							};
						case 'get_engine_status':
							return {
								connected: true,
								activePipe: 'http://127.0.0.1:23750',
								endpoint: 'http://127.0.0.1:23750',
								wslDistro: 'Ubuntu',
								message: null
							};
						case 'get_telemetry_snapshot':
							return {
								engineOnline: true,
								keelRamMb: 42,
								wslUsedMb: 512,
								wslLimitMb: 4096,
								cpuPct: 1.5,
								diskUsedGb: 0.7,
								reclaimableMb: 0,
								activeAlerts: 0,
								sampledAt: Date.now(),
								runningContainers: 1,
								totalContainers: 1
							};
						case 'db_list_connections':
							return [mysqlConn];
						case 'db_connect':
						case 'db_switch_database':
							return mysqlConn;
						case 'db_sql_list_databases':
							return ['app_db'];
						case 'db_list_tables':
							return [{ schema: 'app_db', name: 'paths', rowEstimate: 1, hasPrimaryKey: true }];
						case 'db_get_table_structure':
							return cols;
						case 'db_query_rows':
							return {
								schema: 'app_db',
								table: 'paths',
								columns: cols,
								rows,
								totalCount: 1,
								limit: 50,
								offset: 0,
								hasPrimaryKey: true
							};
						default:
							return null;
					}
				},
				transformCallback: () => 1,
				unregisterCallback: () => {}
			};
		});

		await page.setViewportSize({ width: 1280, height: 820 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		await expect(page.getByText("C:\\Users\\demo\\O'Reilly")).toBeVisible();

		// 1. Copy INSERT on MySQL escapes backslashes AND single quotes
		await page.getByRole('button', { name: 'Copy INSERT' }).click();
		const copiedInsert = await page.evaluate(() => {
			const list = (window as unknown as { __keelCopiedTexts: string[] }).__keelCopiedTexts;
			return list[list.length - 1] ?? '';
		});
		expect(copiedInsert).toContain('INSERT INTO `app_db`.`paths`');
		expect(copiedInsert).toContain("'C:\\\\Users\\\\demo\\\\O''Reilly'");

		// 2. Danger ConfirmDialog focuses Cancel button instead of Delete
		const inspector = page.locator('#db-right-pane');
		await inspector.getByRole('button', { name: 'Delete' }).click();
		const confirmModal = page.locator('#confirm-modal');
		await expect(confirmModal).toBeVisible();

		const cancelBtn = confirmModal.getByRole('button', { name: 'Cancel' });
		await expect(cancelBtn).toBeFocused();
		await confirmModal.getByRole('button', { name: 'Cancel' }).click();
		await expect(confirmModal).toBeHidden();

		// 3. Escape while Command Palette is open closes palette without discarding New Row draft
		await page.getByRole('button', { name: '+ Row' }).click();
		await expect(inspector.getByText('New Row')).toBeVisible();

		await page.keyboard.press('Control+k');
		const palette = page.locator('[role="dialog"]').filter({ hasText: 'Navigation' });
		await expect(palette).toBeVisible();

		await page.keyboard.press('Escape');
		await expect(palette).toBeHidden();
		await expect(inspector.getByText('New Row')).toBeVisible();

		expect(pageErrors).toEqual([]);
	});

	test('BuildImageModal defaults context path to empty string with placeholder', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/builds', { waitUntil: 'networkidle' });

		await page.getByRole('button', { name: /\+ Build Image/i }).click();
		const modal = page.locator('.k-modal[role="dialog"]');
		await expect(modal).toBeVisible();

		const ctxInput = modal.locator('#bld-ctx');
		await expect(ctxInput).toHaveValue('');
		await expect(ctxInput).toHaveAttribute('placeholder', /my-api/i);

		await page.keyboard.press('Escape');
		await expect(modal).toBeHidden();
		expect(pageErrors).toEqual([]);
	});

	test('ExecTerminalModal preserves active PTY session across theme switches', async ({
		page
	}) => {
		const pageErrors: string[] = [];
		page.on('pageerror', (err) => pageErrors.push(err.stack ?? err.message));

		await page.addInitScript(() => {
			window.localStorage.setItem('keel.theme', 'system');
			let execStartCalls = 0;
			let appConfigCalls = 0;
			Object.defineProperty(window, '__keelExecStartCalls', {
				get: () => execStartCalls
			});
			Object.defineProperty(window, '__keelAppConfigCalls', {
				get: () => appConfigCalls
			});

			const summary = {
				id: 'c-api-01',
				name: 'keel-api',
				image: 'node:22-alpine',
				state: 'running',
				status: 'Up 10 minutes',
				createdAt: Math.floor(Date.now() / 1000) - 600,
				ports: [],
				composeProject: null,
				composeService: null,
				cpuPct: 0.5,
				memoryMb: 64,
				networks: ['bridge']
			};

			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							appConfigCalls += 1;
							return {
								theme: 'light',
								wslMemoryGb: 4,
								minimizeToTray: true,
								launchAtLogin: false,
								cliShimEnabled: true
							};
						case 'get_engine_status':
							return {
								connected: true,
								activePipe: 'http://127.0.0.1:23750',
								endpoint: 'http://127.0.0.1:23750',
								wslDistro: 'Ubuntu',
								message: null
							};
						case 'get_telemetry_snapshot':
							return {
								engineOnline: true,
								keelRamMb: 42,
								wslUsedMb: 512,
								wslLimitMb: 4096,
								cpuPct: 1.5,
								diskUsedGb: 0.7,
								reclaimableMb: 0,
								activeAlerts: 0,
								sampledAt: Date.now(),
								runningContainers: 1,
								totalContainers: 1
							};
						case 'list_containers':
							return [summary];
						case 'inspect_container':
							return {
								summary,
								command: ['/bin/sh'],
								restartPolicy: 'no',
								env: [],
								mounts: [],
								labels: {}
							};
						case 'list_compose_stacks':
							return [];
						case 'start_exec_session':
							execStartCalls += 1;
							return { sessionId: `exec-session-${execStartCalls}` };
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

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/containers', { waitUntil: 'networkidle' });

		await page.evaluate(() => {
			window.dispatchEvent(
				new CustomEvent('keel:open-container-terminal', {
					detail: {
						kind: 'terminal',
						containerId: 'c-api-01',
						containerName: 'keel-api',
						requestedAt: Date.now()
					},
					cancelable: true
				})
			);
		});

		const modal = page.locator('.k-modal[role="dialog"]');
		await expect(modal).toBeVisible();
		await expect
			.poll(() =>
				page.evaluate(
					() => (window as unknown as { __keelExecStartCalls: number }).__keelExecStartCalls
				)
			)
			.toBe(1);

		// Toggle OS color scheme so themeStore.isDark flips reactively while terminal is open
		await page.emulateMedia({ colorScheme: 'dark' });
		await expect
			.poll(() => page.evaluate(() => document.documentElement.dataset.theme))
			.toBe('dark');

		await page.waitForTimeout(200);
		const callsAfter = await page.evaluate(() => ({
			exec: (window as unknown as { __keelExecStartCalls: number }).__keelExecStartCalls,
			cfg: (window as unknown as { __keelAppConfigCalls: number }).__keelAppConfigCalls
		}));
		expect(callsAfter.exec).toBe(1);
		expect(callsAfter.cfg).toBe(1);

		expect(pageErrors).toEqual([]);
	});
});
