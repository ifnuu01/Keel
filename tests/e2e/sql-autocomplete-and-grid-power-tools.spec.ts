import { expect, test } from '@playwright/test';

test.describe('TKT-KEEL-48: SQL Autocomplete, Multi-Result Tabs & Data Grid Power Tools', () => {
	test.beforeEach(async ({ page }) => {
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

			const mockConn = {
				id: 'docker:pg-48',
				name: 'keel_pg_48',
				engine: 'postgres',
				source: 'docker',
				host: '127.0.0.1',
				port: 5432,
				database: 'app_db',
				username: 'postgres',
				containerId: 'cid-pg-48',
				containerRunning: true,
				hasPassword: false,
				sslMode: 'prefer',
				caCertPath: null
			};

			const usersCols = [
				{
					name: 'id',
					dataType: 'bigint',
					nullable: false,
					isPrimaryKey: true,
					defaultValue: "nextval('users_id_seq')"
				},
				{ name: 'email', dataType: 'text', nullable: false, isPrimaryKey: false, defaultValue: null },
				{
					name: 'full_name',
					dataType: 'text',
					nullable: false,
					isPrimaryKey: false,
					defaultValue: null
				},
				{ name: 'notes', dataType: 'text', nullable: true, isPrimaryKey: false, defaultValue: null }
			];
			let usersRows: Record<string, string | number | boolean | null>[] = [
				{ id: 1, email: 'alice@keel.dev', full_name: "Alice O'Brien\nLine 2", notes: null },
				{ id: 2, email: 'bob@keel.dev', full_name: 'Bob Builder', notes: 'active' },
				{ id: 3, email: 'carol@keel.dev', full_name: 'Carol Vance', notes: 'reviewer' }
			];

			const auditCols = [
				{ name: 'event', dataType: 'text', nullable: false, isPrimaryKey: false, defaultValue: null },
				{ name: 'payload', dataType: 'text', nullable: true, isPrimaryKey: false, defaultValue: null }
			];
			const auditRows: Record<string, string | number | boolean | null>[] = [
				{ event: 'boot', payload: 'ok' }
			];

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
							return [mockConn];
						case 'db_connect':
						case 'db_switch_database':
							return mockConn;
						case 'db_sql_list_databases':
							return ['app_db'];
						case 'db_list_tables':
							return [
								{
									schema: 'public',
									name: 'users',
									rowEstimate: usersRows.length,
									hasPrimaryKey: true
								},
								{
									schema: 'public',
									name: 'audit_log',
									rowEstimate: auditRows.length,
									hasPrimaryKey: false
								}
							];
						case 'db_get_table_structure': {
							const table = String(args?.table ?? '');
							return table === 'audit_log' ? auditCols : usersCols;
						}
						case 'db_query_rows': {
							const req = args?.request as { table?: string } | undefined;
							if (req?.table === 'audit_log') {
								return {
									schema: 'public',
									table: 'audit_log',
									columns: auditCols,
									rows: auditRows,
									totalCount: auditRows.length,
									limit: 50,
									offset: 0,
									hasPrimaryKey: false
								};
							}
							return {
								schema: 'public',
								table: 'users',
								columns: usersCols,
								rows: usersRows,
								totalCount: usersRows.length,
								limit: 50,
								offset: 0,
								hasPrimaryKey: true
							};
						}
						case 'db_insert_row': {
							const req = args?.request as {
								table: string;
								values: Record<string, string | number | boolean | null>;
							};
							if (req.table === 'users') {
								const nextId =
									usersRows.reduce((m, r) => Math.max(m, Number(r.id ?? 0)), 0) + 1;
								usersRows = [...usersRows, { id: nextId, ...req.values }];
							}
							return 1;
						}
						case 'db_delete_rows_bulk': {
							const req = args?.request as {
								table: string;
								rows: Record<string, string | number | boolean | null>[];
							};
							if (req.table === 'audit_log') {
								throw { code: 'DB_NO_PRIMARY_KEY', message: 'Table has no primary key.' };
							}
							const before = usersRows.length;
							const idsToDelete = new Set(req.rows.map((r) => r.id));
							usersRows = usersRows.filter((r) => !idsToDelete.has(r.id));
							return before - usersRows.length;
						}
						case 'db_sql_set_tab_database':
							return { tabId: 'tab-1', connId: mockConn.id, dbName: 'app_db' };
						case 'db_sql_execute': {
							const req = args?.request as { tabId: string; sql: string };
							const stmts = req.sql
								.split(';')
								.map((s) => s.trim())
								.filter(Boolean);
							const allResults = stmts.map((stmt, idx) => {
								if (/audit_log/i.test(stmt)) {
									return {
										statementIndex: idx + 1,
										statementPreview: stmt,
										columns: ['event', 'payload'],
										rows: auditRows.map((r) => [r.event, r.payload]),
										truncated: false,
										affectedRows: null,
										durationMs: 4,
										message: '1 row(s) returned.'
									};
								}
								return {
									statementIndex: idx + 1,
									statementPreview: stmt,
									columns: ['id', 'email'],
									rows: usersRows.map((r) => [r.id, r.email]),
									truncated: false,
									affectedRows: null,
									durationMs: 5,
									message: `${usersRows.length} row(s) returned.`
								};
							});
							const capped = allResults.slice(0, 10);
							const last = capped[capped.length - 1] ?? {
								columns: [],
								rows: [],
								truncated: false,
								affectedRows: 0,
								message: 'Done'
							};
							return {
								tabId: req.tabId,
								activeDb: 'app_db',
								switchedDatabase: false,
								columns: last.columns,
								rows: last.rows,
								truncated: last.truncated,
								rowLimit: 1000,
								affectedRows: last.affectedRows,
								durationMs: 9,
								message: last.message,
								error: null,
								requiresConfirmation: false,
								destructiveWarning: null,
								results: capped,
								resultsTruncated: allResults.length > 10
							};
						}
						default:
							return null;
					}
				},
				transformCallback: () => 1,
				unregisterCallback: () => {}
			};
		});
	});

	test('DataGrid supports Copy JSON, Copy INSERT escaping, Duplicate Row, Bulk Delete, no-PK guard, and column resize', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.setViewportSize({ width: 1280, height: 820 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		// Row 1 is auto-selected in RowInspector
		await expect(page.getByText('alice@keel.dev')).toBeVisible();
		await expect(page.getByRole('button', { name: 'Copy JSON' })).toBeVisible();
		await expect(page.getByRole('button', { name: 'Copy INSERT' })).toBeVisible();
		await expect(page.getByRole('button', { name: 'Duplicate' })).toBeVisible();

		// 1. Copy JSON & verify valid JSON payload
		await page.getByRole('button', { name: 'Copy JSON' }).click();
		const copiedJson = await page.evaluate(() => {
			const list = (window as unknown as { __keelCopiedTexts: string[] }).__keelCopiedTexts;
			return list[list.length - 1] ?? '';
		});
		const parsed = JSON.parse(copiedJson) as Record<string, unknown>;
		expect(parsed.id).toBe(1);
		expect(parsed.email).toBe('alice@keel.dev');
		expect(parsed.full_name).toBe("Alice O'Brien\nLine 2");
		expect(parsed.notes).toBeNull();

		// 2. Copy INSERT & verify single-quote escaping ('O''Brien') and NULL
		await page.getByRole('button', { name: 'Copy INSERT' }).click();
		const copiedInsert = await page.evaluate(() => {
			const list = (window as unknown as { __keelCopiedTexts: string[] }).__keelCopiedTexts;
			return list[list.length - 1] ?? '';
		});
		expect(copiedInsert).toContain('INSERT INTO "public"."users"');
		expect(copiedInsert).toContain("'Alice O''Brien\nLine 2'");
		expect(copiedInsert).toContain('NULL');

		// 3. Duplicate Row opens New Row mode with PK cleared & fields copied
		await page.getByRole('button', { name: 'Duplicate' }).click();
		const inspector = page.locator('#db-right-pane');
		await expect(inspector.getByText('New Row')).toBeVisible();
		await expect(inspector.locator('#draft-email')).toHaveValue('alice@keel.dev');
		await inspector.locator('#draft-email').fill('alice.clone@keel.dev');
		await inspector.getByRole('button', { name: 'Insert Row' }).click();
		await expect(page.getByText('alice.clone@keel.dev')).toBeVisible();

		// 4. Column Resize drag changes <th> width without triggering sort
		const emailTh = page.locator('th[data-col-name="email"]');
		const initialBox = await emailTh.boundingBox();
		expect(initialBox).not.toBeNull();
		const resizeHandle = page.getByRole('button', { name: 'Resize email column' });
		const handleBox = await resizeHandle.boundingBox();
		expect(handleBox).not.toBeNull();
		await page.mouse.move(handleBox!.x + handleBox!.width / 2, handleBox!.y + handleBox!.height / 2);
		await page.mouse.down();
		await page.mouse.move(
			handleBox!.x + handleBox!.width / 2 + 80,
			handleBox!.y + handleBox!.height / 2
		);
		await page.mouse.up();
		const resizedBox = await emailTh.boundingBox();
		expect(resizedBox!.width).toBeGreaterThan(initialBox!.width + 40);

		// 5. Checkbox multi-select + Bulk Delete (2 rows)
		await page.getByRole('checkbox', { name: 'Select row 2' }).check();
		await page.getByRole('checkbox', { name: 'Select row 3' }).check();
		const bulkBtn = page.getByRole('button', { name: 'Delete Selected (2)' });
		await expect(bulkBtn).toBeVisible();
		await bulkBtn.click();

		const confirmDialog = page.locator('.k-modal[role="alertdialog"]');
		await expect(confirmDialog).toBeVisible();
		await confirmDialog.getByRole('button', { name: 'Delete Selected (2)' }).click();

		await expect(page.getByText('bob@keel.dev')).toBeHidden();
		await expect(page.getByText('carol@keel.dev')).toBeHidden();
		await expect(page.getByText('alice@keel.dev')).toBeVisible();

		// 6. Table without Primary Key hides bulk-select checkboxes & shows read-only badge
		await page.getByRole('button', { name: /^audit_log\b/i }).click();
		await expect(page.getByText('Read-only: no PK')).toBeVisible();
		await expect(page.getByRole('checkbox', { name: 'Select all rows on page' })).toHaveCount(0);

		expect(pageErrors).toEqual([]);
	});

	test('SQL Console supports schema-aware autocomplete and bounded multi-result tabs', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.setViewportSize({ width: 1280, height: 820 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		await page.getByRole('radio', { name: 'SQL Console' }).click();
		const editor = page.getByRole('textbox', { name: 'SQL query editor' });
		await expect(editor).toBeVisible();

		// 1. Autocomplete on typing & Ctrl+Space + ArrowDown + Enter + Esc
		await editor.click();
		await editor.fill('SELECT em');
		await editor.press('End');
		// Trigger Ctrl+Space explicitly to verify shortcut & popup
		await editor.press('Control+Space');

		const listbox = page.getByRole('listbox', { name: 'SQL autocomplete suggestions' });
		await expect(listbox).toBeVisible();
		await expect(listbox.getByRole('option', { name: /email/i })).toBeVisible();

		// Accept suggestion with Tab
		await editor.press('Tab');
		await expect(editor).toHaveValue('SELECT email');
		await expect(listbox).toBeHidden();

		// Type FROM u and verify table suggestion + Escape dismissal
		await editor.type(' FROM us');
		await expect(listbox).toBeVisible();
		await expect(listbox.getByRole('option', { name: /users/i })).toBeVisible();
		await editor.press('Escape');
		await expect(listbox).toBeHidden();

		// 2. Multi-result tabs: run 2 SELECT statements -> Result 1 & Result 2 tabs
		await editor.fill('SELECT id, email FROM users;\nSELECT event, payload FROM audit_log;');
		await page.getByRole('button', { name: /Run Query/i }).click();

		const tab1 = page.getByRole('tab', { name: /Result 1/i });
		const tab2 = page.getByRole('tab', { name: /Result 2/i });
		await expect(tab1).toBeVisible();
		await expect(tab2).toBeVisible();
		await expect(page.getByText('alice@keel.dev')).toBeVisible();

		await tab2.click();
		await expect(tab2).toHaveAttribute('aria-selected', 'true');
		await expect(page.getByText('boot')).toBeVisible();

		// 3. Multi-result cap at 10 when running 12 SELECT statements
		const twelve = Array.from({ length: 12 }, (_, i) => `SELECT ${i + 1} FROM users;`).join('\n');
		await editor.fill(twelve);
		await page.getByRole('button', { name: /Run Query/i }).click();

		await expect(page.getByRole('tab', { name: /Result 10/i })).toBeVisible();
		await expect(page.getByRole('tab', { name: /Result 11/i })).toHaveCount(0);
		await expect(page.getByText('Capped at 10 result sets')).toBeVisible();

		expect(pageErrors).toEqual([]);
	});
});
