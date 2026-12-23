import { test, expect } from '@playwright/test';

test.describe('TKT-KEEL-61: Empty MongoDB Skeleton Fix & Redis DB Dropdown UX', () => {
	test('switching to empty MongoDB admin DB clears skeletons and renders empty state', async ({
		page
	}) => {
		const pageErrors: string[] = [];
		page.on('pageerror', (err) => pageErrors.push(err.message));

		await page.addInitScript(() => {
			let currentDb = 'store_db';
			const profile = () => ({
				id: 'docker:keel-mongo',
				name: 'keel-mongo',
				engine: 'mongodb',
				source: 'docker',
				host: '127.0.0.1',
				port: 27017,
				database: currentDb,
				username: '',
				containerId: 'cid-mongo',
				containerRunning: true,
				hasPassword: false,
				sslMode: 'prefer'
			});

			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string, args?: Record<string, unknown>) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return {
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
								wslDistro: 'keel-wsl',
								message: null
							};
						case 'get_telemetry_snapshot':
							return {
								engineOnline: true,
								keelRamMb: 44,
								wslUsedMb: 512,
								wslLimitMb: 4096,
								cpuPct: 2.0,
								diskUsedGb: 3.0,
								reclaimableMb: 0,
								activeAlerts: 0,
								sampledAt: Date.now(),
								runningContainers: 1,
								totalContainers: 1
							};
						case 'db_list_connections':
							return [profile()];
						case 'db_connect':
							return profile();
						case 'db_sql_list_databases':
							return ['admin', 'config', 'store_db'];
						case 'db_switch_database':
							currentDb = String(args?.database ?? 'store_db');
							return profile();
						case 'db_list_tables':
							if (currentDb === 'store_db') {
								return [{ schema: 'store_db', name: 'products', rowEstimate: 1, hasPrimaryKey: true }];
							}
							return [];
						case 'db_query_rows':
							return {
								schema: 'store_db',
								table: 'products',
								columns: [
									{ name: '_id', dataType: 'objectId', nullable: false, isPrimaryKey: true },
									{ name: 'sku', dataType: 'string', nullable: true, isPrimaryKey: false }
								],
								rows: [{ _id: '6b151c2e', sku: 'KEEL-PRO-01' }],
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

		await expect(page.getByText('KEEL-PRO-01')).toBeVisible();

		// Reveal system DBs and switch to empty "admin" database (0 collections)
		await page.getByRole('button', { name: 'System DBs' }).click();
		await page.locator('button[aria-label="Database name"]').click();
		await page.getByRole('option', { name: 'admin (system)' }).click();

		// Must NOT remain stuck in skeleton rows; must display clear empty state copy
		await expect(page.getByText('No collections found.')).toBeVisible();
		await expect(page.getByText('No collections in this database')).toBeVisible();
		await expect(page.locator('.animate-pulse')).toHaveCount(0);
		expect(pageErrors).toEqual([]);
	});

	test('Redis DB dropdown omits (server · no db), formats db0..db15 with key counts, and switches cleanly', async ({
		page
	}) => {
		const pageErrors: string[] = [];
		page.on('pageerror', (err) => pageErrors.push(err.message));

		await page.addInitScript(() => {
			let currentDb = '0';
			const profile = () => ({
				id: 'docker:keel-redis',
				name: 'keel-redis',
				engine: 'redis',
				source: 'docker',
				host: '127.0.0.1',
				port: 6379,
				database: currentDb,
				username: '',
				containerId: 'cid-redis',
				containerRunning: true,
				hasPassword: false,
				sslMode: 'prefer'
			});

			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string, args?: Record<string, unknown>) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return {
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
								wslDistro: 'keel-wsl',
								message: null
							};
						case 'get_telemetry_snapshot':
							return {
								engineOnline: true,
								keelRamMb: 44,
								wslUsedMb: 512,
								wslLimitMb: 4096,
								cpuPct: 2.0,
								diskUsedGb: 3.0,
								reclaimableMb: 0,
								activeAlerts: 0,
								sampledAt: Date.now(),
								runningContainers: 1,
								totalContainers: 1
							};
						case 'db_list_connections':
							return [profile()];
						case 'db_connect':
							return profile();
						case 'db_sql_list_databases':
							return Array.from({ length: 16 }, (_, idx) => String(idx));
						case 'db_switch_database':
							currentDb = String(args?.database ?? '0');
							return profile();
						case 'db_list_tables': {
							const count = currentDb === '0' ? 6 : 0;
							return [{ schema: 'redis', name: 'keys', rowEstimate: count, hasPrimaryKey: true }];
						}
						case 'db_scan_redis_keys': {
							if (currentDb === '0') {
								return {
									keys: [
										{
											key: 'user:102',
											keyType: { kind: 'hash' },
											valuePreview: '{"name":"Alya"}',
											ttl: -1,
											truncated: false
										}
									],
									nextCursor: 0,
									hasMore: false,
									totalDbsize: 6
								};
							}
							return {
								keys: [],
								nextCursor: 0,
								hasMore: false,
								totalDbsize: 0
							};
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

		await page.setViewportSize({ width: 1280, height: 860 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		await expect(page.getByText('user:102')).toBeVisible();

		await page.locator('button[aria-label="Database name"]').click();
		await expect(page.getByRole('option', { name: '(server · no db)' })).toHaveCount(0);
		await expect(page.getByRole('option', { name: 'db0 (6 keys)' })).toBeVisible();
		await expect(page.getByRole('option', { name: 'db1', exact: true })).toBeVisible();
		await expect(page.getByRole('option', { name: 'db15', exact: true })).toBeVisible();

		await page.getByRole('option', { name: 'db1', exact: true }).click();
		await expect(page.locator('button[aria-label="Database name"]')).toContainText('db1 (0 keys)');
		await expect(page.locator('.animate-pulse')).toHaveCount(0);
		expect(pageErrors).toEqual([]);
	});
});
