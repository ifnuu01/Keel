import { test, expect } from '@playwright/test';

test.describe('TKT-KEEL-62: MongoDB Shell Console, Default JSON View & Bulk Checkbox Hitbox', () => {
	test('defaults Collections to JSON, provides wide bulk-select hit areas, and renders MongoDB-native Query Console', async ({
		page
	}) => {
		const pageErrors: string[] = [];
		page.on('pageerror', (err) => pageErrors.push(err.message));

		await page.addInitScript(() => {
			const executed: Record<string, unknown>[] = [];
			(window as unknown as { __keelTkt62Executed?: Record<string, unknown>[] }).__keelTkt62Executed =
				executed;

			const conn = {
				id: 'docker:keel-mongo',
				name: 'keel-mongo',
				engine: 'mongodb',
				source: 'docker',
				host: '127.0.0.1',
				port: 27017,
				database: 'store_db',
				username: '',
				containerId: 'cid-mongo',
				containerRunning: true,
				hasPassword: false,
				sslMode: 'prefer'
			};

			const cols = [
				{ name: '_id', dataType: 'objectId', nullable: false, isPrimaryKey: true },
				{ name: 'sku', dataType: 'string', nullable: true, isPrimaryKey: false },
				{ name: 'tags', dataType: 'array', nullable: true, isPrimaryKey: false }
			];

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
								keelRamMb: 45,
								wslUsedMb: 512,
								wslLimitMb: 4096,
								cpuPct: 2.0,
								diskUsedGb: 3.1,
								reclaimableMb: 0,
								activeAlerts: 0,
								sampledAt: Date.now(),
								runningContainers: 1,
								totalContainers: 1
							};
						case 'db_list_connections':
							return [conn];
						case 'db_connect':
						case 'db_switch_database':
							return conn;
						case 'db_sql_list_databases':
							return ['store_db', 'admin', 'local'];
						case 'db_list_tables':
							return [{ schema: 'store_db', name: 'products', rowEstimate: 2, hasPrimaryKey: true }];
						case 'db_get_table_structure':
							return cols;
						case 'db_query_rows':
							return {
								schema: 'store_db',
								table: 'products',
								columns: cols,
								rows: [
									{
										_id: '6600a1b2c3d4e5f600000001',
										sku: 'KEEL-PRO-01',
										tags: JSON.stringify(['docker', 'wsl2'])
									},
									{
										_id: '6600a1b2c3d4e5f600000002',
										sku: 'KEEL-SSD-02',
										tags: JSON.stringify(['storage'])
									}
								],
								totalCount: 2,
								limit: 50,
								offset: 0,
								hasPrimaryKey: true
							};
						case 'db_sql_list_history':
						case 'db_sql_list_snippets':
							return [];
						case 'db_sql_execute': {
							const req = (args?.request ?? {}) as Record<string, unknown>;
							executed.push(req);
							return {
								tabId: req.tabId ?? 'tab-1',
								activeDb: 'store_db',
								switchedDatabase: false,
								columns: ['_id', 'sku'],
								rows: [['6600a1b2c3d4e5f600000001', 'KEEL-PRO-01']],
								truncated: false,
								rowLimit: 1000,
								affectedRows: null,
								durationMs: 4,
								message: null,
								error: null,
								requiresConfirmation: false,
								destructiveWarning: null,
								results: [
									{
										statementIndex: 0,
										statementPreview: String(req.sql ?? ''),
										columns: ['_id', 'sku'],
										rows: [['6600a1b2c3d4e5f600000001', 'KEEL-PRO-01']],
										truncated: false,
										affectedRows: null,
										durationMs: 4,
										message: null
									}
								],
								resultsTruncated: false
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

		// 1. Default view for MongoDB Collections is JSON (not Table)
		await expect(page.getByRole('radio', { name: 'JSON', exact: true })).toHaveAttribute(
			'aria-checked',
			'true'
		);
		await expect(page.getByText('"docker"')).toBeVisible();

		// 2. Clicking the wide #1 badge label in JSON card selects the document cleanly
		await page.getByText('#1', { exact: true }).click();
		await expect(page.getByText('1 document selected')).toBeVisible();

		// Switch to Table view and click the checkbox label edge for row 2
		await page.getByRole('radio', { name: 'Table', exact: true }).click();
		await page.locator('label[title="Select row 2"]').click({ position: { x: 4, y: 16 } });
		await expect(page.getByText('2 documents selected')).toBeVisible();

		// 3. MongoDB Query Console: mongosh starter, no SQL Format/Import, docs limit, and Quick Templates
		await page.getByRole('radio', { name: 'Query Console' }).click();
		const editor = page.locator('textarea[aria-label="MongoDB query editor"]');
		await expect(editor).toHaveValue(/db\.products\.find\(\{\}\)\.limit\(25\)/);
		await expect(page.getByRole('button', { name: 'Format JSON' })).toBeVisible();
		await expect(page.getByRole('button', { name: 'Format SQL' })).toHaveCount(0);
		await expect(page.getByRole('button', { name: 'Import' })).toHaveCount(0);
		await expect(page.locator('button[aria-label="Result row limit"]')).toContainText('1,000 docs');

		// Clearing shows MongoDB placeholder instead of "-- Write SQL..."
		await page.getByRole('button', { name: 'Clear', exact: true }).click();
		await expect(editor).toHaveAttribute('placeholder', /db\.products\.find/);

		// Quick Template "Aggregate" inserts mongosh aggregate pipeline and executes it
		await page.getByRole('button', { name: 'Aggregate', exact: true }).click();
		await expect(editor).toHaveValue(/db\.products\.aggregate/);
		await page.getByRole('button', { name: 'Run Query' }).click();

		const executed = await page.evaluate(
			() => (window as unknown as { __keelTkt62Executed: Record<string, unknown>[] }).__keelTkt62Executed
		);
		expect(executed.length).toBe(1);
		expect(String(executed[0]?.sql ?? '')).toContain('db.products.aggregate');
		expect(pageErrors).toEqual([]);
	});
});
