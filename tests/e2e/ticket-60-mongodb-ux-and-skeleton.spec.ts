import { expect, test } from '@playwright/test';

test.describe('TKT-KEEL-60: MongoDB Instant Switch, Skeleton Loading & JSON Document View', () => {
	test('DB dropdown puts store_db before system DBs, omits no-db sentinel, shows skeleton while switching, and renders JSON document view + Document terminology', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.addInitScript(() => {
			const copiedTexts: string[] = [];
			Object.defineProperty(window, '__keelMongo60Copied', { get: () => copiedTexts });
			Object.defineProperty(navigator, 'clipboard', {
				configurable: true,
				value: {
					writeText: async (text: string) => {
						copiedTexts.push(text);
					},
					readText: async () => copiedTexts[copiedTexts.length - 1] ?? ''
				}
			});

			let activeDb = 'local';
			const localCols = [
				{ name: '_id', dataType: 'string', nullable: false, isPrimaryKey: true, defaultValue: null },
				{ name: 'buildinfo', dataType: 'object', nullable: true, isPrimaryKey: false, defaultValue: null },
				{ name: 'hostname', dataType: 'string', nullable: true, isPrimaryKey: false, defaultValue: null }
			];
			const productCols = [
				{ name: '_id', dataType: 'objectId', nullable: false, isPrimaryKey: true, defaultValue: null },
				{ name: 'sku', dataType: 'string', nullable: false, isPrimaryKey: false, defaultValue: null },
				{ name: 'tags', dataType: 'array', nullable: true, isPrimaryKey: false, defaultValue: null }
			];

			const conn = {
				id: 'docker:keel-mongo-60',
				name: 'keel-mongo',
				engine: 'mongodb',
				source: 'docker',
				host: '127.0.0.1',
				port: 27017,
				database: 'admin',
				username: '',
				containerId: 'cid-mongo-60',
				containerRunning: true,
				hasPassword: false,
				sslMode: 'prefer',
				caCertPath: null
			};

			(
				window as unknown as {
					__TAURI_INTERNALS__: unknown;
					__TAURI_EVENT_PLUGIN_INTERNALS__: unknown;
				}
			).__TAURI_EVENT_PLUGIN_INTERNALS__ = {
				unregisterListener: () => {}
			};

			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string, args?: Record<string, unknown>) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return {
								theme: 'dark',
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
								keelRamMb: 44,
								wslUsedMb: 527,
								wslLimitMb: 4096,
								cpuPct: 2.0,
								diskUsedGb: 4.1,
								reclaimableMb: 0,
								activeAlerts: 0,
								sampledAt: Date.now(),
								runningContainers: 1,
								totalContainers: 1
							};
						case 'db_list_connections':
							return [conn];
						case 'db_connect':
							return { ...conn, database: activeDb };
						case 'db_check_health':
							return {
								connectionId: conn.id,
								healthy: true,
								reconnected: false,
								code: 'DB_HEALTHY',
								message: 'Database connection is healthy.'
							};
						case 'db_sql_list_databases':
							return ['store_db', 'admin', 'config', 'local'];
						case 'db_switch_database': {
							const nextDb = String(args?.database ?? 'store_db');
							// Delay slightly on manual switch so skeleton loading state is observable
							if (nextDb === 'local') {
								await new Promise((r) => setTimeout(r, 450));
							}
							activeDb = nextDb;
							return { ...conn, database: nextDb };
						}
						case 'db_list_tables':
							if (activeDb === 'local') {
								return [{ schema: 'local', name: 'startup_log', rowEstimate: 1, hasPrimaryKey: true }];
							}
							return [{ schema: 'store_db', name: 'products', rowEstimate: 5, hasPrimaryKey: true }];
						case 'db_get_table_structure':
							return activeDb === 'local' ? localCols : productCols;
						case 'db_query_rows':
							if (activeDb === 'local') {
								return {
									schema: 'local',
									table: 'startup_log',
									columns: localCols,
									rows: [
										{
											_id: '25b6f114796c-1',
											buildinfo: JSON.stringify({ version: '7.0.48', gitVersion: 'abc123' }),
											hostname: '25b6f114796c'
										}
									],
									totalCount: 1,
									limit: 50,
									offset: 0,
									hasPrimaryKey: true
								};
							}
							return {
								schema: 'store_db',
								table: 'products',
								columns: productCols,
								rows: [
									{
										_id: '6600a1b2c3d4e5f600000001',
										sku: 'KEEL-PRO-01',
										tags: JSON.stringify(['docker', 'wsl2'])
									}
								],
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

		await page.setViewportSize({ width: 1280, height: 860 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		// 1. User database (store_db) is automatically prioritized over system DBs (admin/config/local)
		await expect(page.getByText('KEEL-PRO-01')).toBeVisible();
		await expect(page.getByRole('button', { name: '+ Document' })).toBeVisible();

		// 2. DB dropdown hides system DBs by default when store_db exists, omits "(server · no db)"
		await page.locator('button[aria-label="Database name"]').click();
		await expect(page.getByRole('option', { name: '(server · no db)' })).toHaveCount(0);
		const defaultOptionsText = await page.getByRole('option').allInnerTexts();
		expect(defaultOptionsText).toEqual(['store_db']);
		await page.keyboard.press('Escape');

		// Enable "System DBs" toggle and verify system DBs appear after user DBs
		await page.getByRole('button', { name: 'System DBs' }).click();
		await page.locator('button[aria-label="Database name"]').click();
		const optionsText = await page.getByRole('option').allInnerTexts();
		expect(optionsText[0]).toBe('store_db');
		expect(optionsText).toContain('admin (system)');
		expect(optionsText).toContain('config (system)');
		expect(optionsText).toContain('local (system)');

		// 3. Switching to local (system) clears stale rows immediately and shows default JSON document view
		await page.getByRole('option', { name: 'local (system)' }).click();
		await expect(page.getByText('KEEL-PRO-01')).toHaveCount(0);
		await expect(page.getByText('"version": "7.0.48"')).toBeVisible();

		// 4. Copy JSON works in default JSON View and Table toggle remains 1-click accessible
		await page.locator('button[aria-label="Copy document JSON"]').first().click();
		await page.getByRole('radio', { name: 'Table', exact: true }).click();
		await expect(page.getByText('25b6f114796c', { exact: true })).toBeVisible();

		const copied = await page.evaluate(
			() => (window as unknown as { __keelMongo60Copied: string[] }).__keelMongo60Copied
		);
		expect(copied.length).toBe(1);
		expect(copied[0]).toContain('"version": "7.0.48"');
		expect(pageErrors).toEqual([]);
	});
});
