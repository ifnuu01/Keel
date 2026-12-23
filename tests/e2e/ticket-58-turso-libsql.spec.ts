import { expect, test } from '@playwright/test';

test.describe('TKT-KEEL-58: Turso / libSQL Engine & Studio Support', () => {
	test('ConnectionModal configures Turso / libSQL (:8080, auth token, no username) and Studio renders libSQL tables & SQL console', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.addInitScript(() => {
			const savedInputs: Record<string, unknown>[] = [];
			const executedQueries: Record<string, unknown>[] = [];
			Object.defineProperty(window, '__keelLibsqlSaved', { get: () => savedInputs });
			Object.defineProperty(window, '__keelLibsqlExecuted', { get: () => executedQueries });

			const cols = [
				{
					name: 'id',
					dataType: 'INTEGER',
					nullable: false,
					isPrimaryKey: true,
					defaultValue: null
				},
				{
					name: 'email',
					dataType: 'TEXT',
					nullable: false,
					isPrimaryKey: false,
					defaultValue: null
				}
			];

			const connections: Record<string, unknown>[] = [
				{
					id: 'docker:keel-turso',
					name: 'keel-turso',
					engine: 'libsql',
					source: 'docker',
					host: '127.0.0.1',
					port: 8080,
					database: 'main',
					username: '',
					containerId: 'cid-turso-58',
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
								wslUsedMb: 410,
								wslLimitMb: 4096,
								cpuPct: 1.5,
								diskUsedGb: 0.6,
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
								connectionId: String(args?.connectionId ?? 'docker:keel-turso'),
								healthy: true,
								reconnected: false,
								code: 'DB_HEALTHY',
								message: 'Database connection is healthy.'
							};
						case 'db_sql_list_databases':
							return ['main'];
						case 'db_list_tables':
							return [{ schema: 'main', name: 'users', rowEstimate: 2, hasPrimaryKey: true }];
						case 'db_get_table_structure':
							return cols;
						case 'db_query_rows':
							return {
								schema: 'main',
								table: 'users',
								columns: cols,
								rows: [
									{ id: 1, email: 'ada@turso.local' },
									{ id: 2, email: 'grace@turso.local' }
								],
								totalCount: 2,
								limit: 50,
								offset: 0,
								hasPrimaryKey: true
							};
						case 'db_save_manual_connection': {
							const input = (args?.input ?? {}) as Record<string, unknown>;
							savedInputs.push(input);
							const profile = {
								id: 'manual:turso-cloud',
								name: input.name ?? 'turso-cloud',
								engine: input.engine ?? 'libsql',
								source: 'manual',
								host: input.host ?? '127.0.0.1',
								port: input.port ?? 8080,
								database: input.database ?? 'main',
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
								activeDb: 'main',
								switchedDatabase: false,
								columns: ['version'],
								rows: [['3.45.1-libsql']],
								truncated: false,
								rowLimit: 500,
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
										columns: ['version'],
										rows: [['3.45.1-libsql']],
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

		// 1. Engine badge and seeded rows for libsql container
		await expect(page.getByText('Turso / libSQL').first()).toBeVisible();
		await expect(page.getByText('ada@turso.local')).toBeVisible();
		await expect(page.getByText('grace@turso.local')).toBeVisible();

		// 2. Create Database is disabled for libsql with clear explanation title
		const createDbBtn = page.locator('button[aria-label="Create database"]');
		await expect(createDbBtn).toBeDisabled();
		await expect(createDbBtn).toHaveAttribute(
			'title',
			/Turso \/ libSQL instances expose a single main database/
		);

		// 3. Create Table modal supports libsql via SQLite dialect
		const createTableBtn = page.locator('button[aria-label="Create table"]');
		await expect(createTableBtn).toBeEnabled();
		await createTableBtn.click();
		const tableModal = page.locator('[role="dialog"]').filter({ hasText: 'Create Table' });
		await expect(tableModal).toBeVisible();
		await tableModal.locator('button[aria-label="Close modal"]').click();

		// 4. ConnectionModal -> select Turso / libSQL, verify :8080 default, no Username, Auth Token label
		await page.locator('button[aria-label="Add manual database connection"]').click();
		const connModal = page.locator('[role="dialog"]').filter({ hasText: 'Add Database Connection' });
		await expect(connModal).toBeVisible();

		await connModal.locator('#ac-label').fill('turso-staging');
		await connModal.locator('button[aria-label="Database engine"]').click();
		await page.getByRole('option', { name: 'Turso / libSQL' }).click();

		await expect(connModal.locator('#ac-port')).toHaveValue('8080');
		await expect(connModal.locator('#ac-db')).toHaveValue('main');

		const hostAuthSummary = connModal.locator('summary');
		await hostAuthSummary.click();
		await expect(connModal.locator('#ac-user')).toHaveCount(0);
		await expect(connModal.getByText('Auth Token (optional for local sqld)')).toBeVisible();

		await connModal.locator('#ac-host').fill('my-db.turso.io');
		await connModal.getByRole('button', { name: 'Save & Connect' }).click();

		const saved = await page.evaluate(
			() => (window as unknown as { __keelLibsqlSaved: Record<string, unknown>[] }).__keelLibsqlSaved
		);
		expect(saved.length).toBe(1);
		expect(saved[0]?.engine).toBe('libsql');
		expect(saved[0]?.port).toBe(8080);
		expect(saved[0]?.username).toBe('');

		// 5. Switch to SQL Console tab and run a query
		await page.getByRole('radio', { name: 'SQL Console' }).click();
		const runBtn = page.getByRole('button', { name: 'Run Query' });
		await expect(runBtn).toBeVisible();
		await runBtn.click();

		const executed = await page.evaluate(
			() =>
				(window as unknown as { __keelLibsqlExecuted: Record<string, unknown>[] })
					.__keelLibsqlExecuted
		);
		expect(executed.length).toBe(1);
		expect(pageErrors).toEqual([]);
	});
});
