import { expect, test } from '@playwright/test';

test.describe('TKT-KEEL-59: MongoDB Document Engine & Consistent UI', () => {
	test('ConnectionModal, Collections/Query Console tabs, Create Collection, DataGrid FILTER, RowInspector & Query Console work seamlessly for MongoDB', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.addInitScript(() => {
			const savedInputs: Record<string, unknown>[] = [];
			const executedQueries: Record<string, unknown>[] = [];
			const createdCollections: Record<string, unknown>[] = [];
			const copiedTexts: string[] = [];

			Object.defineProperty(window, '__keelMongoSaved', { get: () => savedInputs });
			Object.defineProperty(window, '__keelMongoExecuted', { get: () => executedQueries });
			Object.defineProperty(window, '__keelMongoCreatedCol', { get: () => createdCollections });
			Object.defineProperty(window, '__keelMongoCopied', { get: () => copiedTexts });

			Object.defineProperty(navigator, 'clipboard', {
				configurable: true,
				value: {
					writeText: async (text: string) => {
						copiedTexts.push(text);
					},
					readText: async () => copiedTexts[copiedTexts.length - 1] ?? ''
				}
			});

			const cols = [
				{
					name: '_id',
					dataType: 'objectId',
					nullable: false,
					isPrimaryKey: true,
					defaultValue: null
				},
				{
					name: 'sku',
					dataType: 'string',
					nullable: false,
					isPrimaryKey: false,
					defaultValue: null
				},
				{
					name: 'category',
					dataType: 'string',
					nullable: true,
					isPrimaryKey: false,
					defaultValue: null
				},
				{
					name: 'price',
					dataType: 'double',
					nullable: true,
					isPrimaryKey: false,
					defaultValue: null
				}
			];

			const connections: Record<string, unknown>[] = [
				{
					id: 'docker:keel-mongo',
					name: 'keel-mongo',
					engine: 'mongodb',
					source: 'docker',
					host: '127.0.0.1',
					port: 27017,
					database: 'store_db',
					username: '',
					containerId: 'cid-mongo-59',
					containerRunning: true,
					hasPassword: false,
					sslMode: 'disable',
					caCertPath: null
				}
			];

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
								wslUsedMb: 420,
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
							return connections;
						case 'db_connect':
						case 'db_switch_database': {
							const cid = String(args?.connectionId ?? connections[0]?.id);
							return connections.find((c) => c.id === cid) ?? connections[0];
						}
						case 'db_check_health':
							return {
								connectionId: String(args?.connectionId ?? 'docker:keel-mongo'),
								healthy: true,
								reconnected: false,
								code: 'DB_HEALTHY',
								message: 'Database connection is healthy.'
							};
						case 'db_sql_list_databases':
							return ['store_db', 'admin', 'local'];
						case 'db_list_tables':
							return [
								{ schema: 'store_db', name: 'products', rowEstimate: 2, hasPrimaryKey: true },
								{ schema: 'store_db', name: 'reviews', rowEstimate: 4, hasPrimaryKey: true }
							];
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
										category: 'hardware',
										price: 199.5
									}
								],
								totalCount: 1,
								limit: 50,
								offset: 0,
								hasPrimaryKey: true
							};
						case 'db_create_table': {
							const req = (args?.request ?? {}) as Record<string, unknown>;
							createdCollections.push(req);
							return {
								statement: `db.createCollection(${JSON.stringify(req.tableName ?? 'logs')});`,
								message: `Created collection '${String(req.tableName ?? 'logs')}'.`
							};
						}
						case 'db_save_manual_connection': {
							const input = (args?.input ?? {}) as Record<string, unknown>;
							savedInputs.push(input);
							const profile = {
								id: 'manual:mongo-staging',
								name: input.name ?? 'mongo-staging',
								engine: input.engine ?? 'mongodb',
								source: 'manual',
								host: input.host ?? '127.0.0.1',
								port: input.port ?? 27017,
								database: input.database ?? 'admin',
								username: input.username ?? '',
								containerId: null,
								containerRunning: true,
								hasPassword: Boolean(input.password),
								sslMode: input.sslMode ?? 'prefer',
								caCertPath: input.caCertPath ?? null
							};
							connections.push(profile);
							return profile;
						}
						case 'db_sql_list_history':
						case 'db_sql_list_snippets':
							return [];
						case 'db_sql_execute': {
							const req = (args?.request ?? {}) as Record<string, unknown>;
							executedQueries.push(req);
							return {
								tabId: req.tabId ?? 'tab-1',
								activeDb: 'store_db',
								switchedDatabase: false,
								columns: ['_id', 'sku'],
								rows: [['6600a1b2c3d4e5f600000001', 'KEEL-PRO-01']],
								truncated: false,
								rowLimit: 500,
								affectedRows: null,
								durationMs: 5,
								message: null,
								error: null,
								requiresConfirmation: false,
								destructiveWarning: null,
								results: [
									{
										statementIndex: 0,
										statementPreview: '{"collection":"products","find":{}}',
										columns: ['_id', 'sku'],
										rows: [['6600a1b2c3d4e5f600000001', 'KEEL-PRO-01']],
										truncated: false,
										affectedRows: null,
										durationMs: 5,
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

		// 1. Consistent Collections / Query Console labels and MongoDB badge
		await expect(page.getByRole('radio', { name: 'Collections' })).toBeVisible();
		await expect(page.getByRole('radio', { name: 'Query Console' })).toBeVisible();
		await expect(page.getByText('MongoDB').first()).toBeVisible();

		// 2. DataGrid shows FILTER label and JSON filter placeholder
		const filterInput = page.locator('input[aria-label="WHERE filter"]');
		await expect(filterInput).toHaveAttribute('placeholder', /JSON filter/);
		await expect(page.getByText('KEEL-PRO-01')).toBeVisible();

		// 3. Selecting a document opens RowInspector: Copy JSON visible, Copy INSERT hidden
		await page.getByText('KEEL-PRO-01').click();
		await expect(page.getByRole('button', { name: 'Copy JSON' })).toBeVisible();
		await expect(page.getByRole('button', { name: 'Copy INSERT' })).toHaveCount(0);

		// 4. Create Collection modal hides SQL column builder and copies Mongo command preview
		const createColBtn = page.locator('button[aria-label="Create collection"]');
		await expect(createColBtn).toBeVisible();
		await createColBtn.click();
		const colModal = page.locator('[role="dialog"]').filter({ hasText: 'Create Collection' });
		await expect(colModal).toBeVisible();
		await expect(colModal.getByRole('button', { name: 'Add Column' })).toHaveCount(0);
		await colModal.locator('#create-table-name').fill('audit_events');
		await colModal.locator('button[aria-label="Copy SQL preview"]').click();
		const copied = await page.evaluate(
			() => (window as unknown as { __keelMongoCopied: string[] }).__keelMongoCopied
		);
		expect(copied[0]).toContain('db.createCollection("audit_events");');
		await colModal.getByRole('button', { name: 'Create Collection' }).click();

		// 5. ConnectionModal MongoDB preset defaults to :27017 & admin
		await page.locator('button[aria-label="Add manual database connection"]').click();
		const connModal = page.locator('[role="dialog"]').filter({ hasText: 'Add Database Connection' });
		await expect(connModal).toBeVisible();
		await connModal.locator('#ac-label').fill('mongo-local');
		await connModal.locator('button[aria-label="Database engine"]').click();
		await page.getByRole('option', { name: 'MongoDB' }).click();
		await expect(connModal.locator('#ac-port')).toHaveValue('27017');
		await expect(connModal.locator('#ac-db')).toHaveValue('admin');
		await connModal.getByRole('button', { name: 'Save & Connect' }).click();

		const saved = await page.evaluate(
			() => (window as unknown as { __keelMongoSaved: Record<string, unknown>[] }).__keelMongoSaved
		);
		expect(saved[0]?.engine).toBe('mongodb');
		expect(saved[0]?.port).toBe(27017);

		// 6. Query Console hides Explain and executes JSON command
		await page.getByRole('radio', { name: 'Query Console' }).click();
		await expect(page.getByRole('button', { name: 'Explain' })).toHaveCount(0);
		await page.getByRole('button', { name: 'Run Query' }).click();

		const executed = await page.evaluate(
			() =>
				(window as unknown as { __keelMongoExecuted: Record<string, unknown>[] }).__keelMongoExecuted
		);
		expect(executed.length).toBe(1);
		expect(pageErrors).toEqual([]);
	});
});
