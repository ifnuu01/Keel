import { expect, test } from '@playwright/test';

test.describe('SQL Console Query History, Snippets & EXPLAIN', () => {
	test('records execution history, searches, saves/inserts/edits/deletes snippets, and runs EXPLAIN', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.addInitScript(() => {
			const mockConn = {
				id: 'docker:pg-test',
				name: 'test_postgres',
				engine: 'postgres',
				source: 'docker',
				host: '127.0.0.1',
				port: 5432,
				database: 'app_db',
				username: 'postgres',
				containerId: 'cid-pg',
				containerRunning: true,
				hasPassword: false,
				sslMode: 'prefer',
				caCertPath: null
			};

			const history: Array<Record<string, unknown>> = [];
			let snippets: Array<Record<string, unknown>> = [];
			let seq = 1;

			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string, args: Record<string, unknown> = {}) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return { wslMemoryGb: 4, minimizeToTray: true, launchAtLogin: false, cliShimEnabled: true };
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
							return ['app_db', 'postgres'];
						case 'db_list_tables':
							return [{ schema: 'public', name: 'users', rowEstimate: 4, hasPrimaryKey: true }];
						case 'db_sql_set_tab_database':
							return { tabId: String(args.tabId ?? 'tab-1'), connId: mockConn.id, dbName: 'app_db' };
						case 'db_sql_execute': {
							const req = (args.request ?? {}) as { tabId?: string; sql?: string; dbName?: string | null };
							const sql = String(req.sql ?? '');
							const resp = {
								tabId: req.tabId ?? 'tab-1',
								activeDb: req.dbName ?? 'app_db',
								switchedDatabase: false,
								columns: ['id', 'email'],
								rows: [[1, 'rina@acme.dev'], [2, 'dimas@acme.dev']],
								truncated: false,
								rowLimit: 1000,
								affectedRows: null,
								durationMs: 12,
								message: '2 row(s) returned.',
								error: null,
								requiresConfirmation: false,
								destructiveWarning: null
							};
							history.unshift({
								id: `qh-${seq++}`,
								connectionId: mockConn.id,
								dbName: resp.activeDb,
								sql,
								sqlTruncated: false,
								durationMs: resp.durationMs,
								status: 'success',
								rowCount: 2,
								affectedRows: null,
								error: null,
								executedAtMs: Date.now()
							});
							return resp;
						}
						case 'db_sql_list_history': {
							const q = String(args.search ?? '').trim().toLowerCase();
							if (!q) return [...history];
							return history.filter((e) => String(e.sql).toLowerCase().includes(q));
						}
						case 'db_sql_delete_history_entry': {
							const id = String(args.entryId ?? '');
							const idx = history.findIndex((e) => e.id === id);
							if (idx >= 0) history.splice(idx, 1);
							return idx >= 0;
						}
						case 'db_sql_clear_history': {
							const count = history.length;
							history.length = 0;
							return count;
						}
						case 'db_sql_list_snippets': {
							const q = String(args.search ?? '').trim().toLowerCase();
							if (!q) return [...snippets];
							return snippets.filter(
								(s) =>
									String(s.name).toLowerCase().includes(q) ||
									String(s.sql).toLowerCase().includes(q)
							);
						}
						case 'db_sql_save_snippet': {
							const input = (args.input ?? {}) as {
								id?: string | null;
								name: string;
								sql: string;
								description?: string | null;
							};
							const id = input.id?.trim() || `snip-${seq++}`;
							const now = Date.now();
							const item = {
								id,
								name: input.name.trim(),
								sql: input.sql.trim(),
								description: input.description ?? null,
								connectionId: null,
								engine: 'postgres',
								createdAtMs: now,
								updatedAtMs: now
							};
							const idx = snippets.findIndex((s) => s.id === id);
							if (idx >= 0) {
								snippets[idx] = item;
							} else {
								snippets = [item, ...snippets];
							}
							return item;
						}
						case 'db_sql_delete_snippet': {
							const id = String(args.snippetId ?? '');
							const before = snippets.length;
							snippets = snippets.filter((s) => s.id !== id);
							return snippets.length !== before;
						}
						case 'db_sql_explain': {
							const req = (args.request ?? {}) as {
								tabId?: string;
								dbName?: string | null;
								sql?: string;
								mode?: 'plan' | 'analyze';
								confirmedDestructive?: boolean;
							};
							const parts = String(req.sql ?? '')
								.split(';')
								.map((s) => s.trim())
								.filter(Boolean);
							const target = parts[parts.length - 1] ?? '';
							const mode = req.mode ?? 'plan';
							const notice =
								parts.length > 1
									? `Multiple statements found (${parts.length}); explaining the last statement only.`
									: null;
							if (mode === 'analyze' && !req.confirmedDestructive && /\bDELETE\b/i.test(target)) {
								return {
									tabId: req.tabId ?? 'tab-1',
									activeDb: req.dbName ?? 'app_db',
									engine: 'postgres',
									mode,
									explainedSql: `EXPLAIN ANALYZE ${target}`,
									targetStatement: target,
									columns: [],
									rows: [],
									planLines: [],
									durationMs: 1,
									notice,
									error: null,
									requiresConfirmation: true,
									destructiveWarning: {
										kind: 'unfilteredDelete',
										reason: 'EXPLAIN ANALYZE executes this DELETE statement and modifies data.',
										statementPreview: target
									}
								};
							}
							const planLines = [
								'Seq Scan on public.users  (cost=0.00..10.40 rows=100 width=64)'
							];
							return {
								tabId: req.tabId ?? 'tab-1',
								activeDb: req.dbName ?? 'app_db',
								engine: 'postgres',
								mode,
								explainedSql: `EXPLAIN ${target}`,
								targetStatement: target,
								columns: ['QUERY PLAN'],
								rows: planLines.map((l) => [l]),
								planLines,
								durationMs: 4,
								notice,
								error: null,
								requiresConfirmation: false,
								destructiveWarning: null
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

		await page.setViewportSize({ width: 1360, height: 860 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		// Switch to SQL Console tab
		const sqlConsoleTab = page.getByRole('radio', { name: 'SQL Console' });
		await expect(sqlConsoleTab).toBeVisible();
		await sqlConsoleTab.click();
		await expect(sqlConsoleTab).toHaveAttribute('aria-checked', 'true');

		const editor = page.getByLabel('SQL query editor');
		await expect(editor).toBeVisible();

		// Execute a query so it is recorded in history
		await editor.fill('SELECT id, email FROM public.users ORDER BY id ASC;');
		await page.getByRole('button', { name: 'Run Query' }).click();
		await expect(page.getByText(/2 rows returned/i)).toBeVisible();

		// Open History & Snippets drawer
		await page.getByRole('button', { name: 'History' }).click();
		const drawer = page.locator('aside[aria-label="SQL History and Snippets"]');
		await expect(drawer).toBeVisible();

		// Verify recorded entry appears in History and can be searched and loaded
		await expect(drawer).toContainText('SELECT id, email FROM public.users');
		const historySearch = drawer.getByLabel('Search query history');
		await historySearch.fill('public.users');
		await expect(drawer).toContainText('SELECT id, email FROM public.users');

		// Clear editor, then click Load on history item
		await page.getByRole('button', { name: 'Clear', exact: true }).click();
		await expect(editor).toHaveValue('');
		await drawer.getByRole('button', { name: 'Load' }).first().click();
		await expect(editor).toHaveValue(/SELECT id, email FROM public\.users/);

		// Switch to Snippets tab, save a new snippet, edit, insert, and delete
		await drawer.getByRole('tab', { name: /Snippets/i }).click();
		await drawer.getByRole('button', { name: /Save Snippet/i }).click();
		await drawer.getByLabel('Snippet name').fill('Active Users Lookup');
		await drawer.getByLabel('Snippet description').fill('Find active users quickly');
		await drawer.getByLabel('Snippet SQL').fill('SELECT id, full_name FROM public.users WHERE mfa_enabled = true;');
		await drawer.getByRole('button', { name: 'Save', exact: true }).click();

		await expect(drawer).toContainText('Active Users Lookup');

		// Edit snippet
		await drawer.getByRole('button', { name: 'Edit snippet Active Users Lookup' }).click();
		await drawer.getByLabel('Snippet name').fill('Active MFA Users');
		await drawer.getByRole('button', { name: 'Update', exact: true }).click();
		await expect(drawer).toContainText('Active MFA Users');

		// Insert snippet into editor
		await page.getByRole('button', { name: 'Clear', exact: true }).click();
		await drawer.getByRole('button', { name: 'Insert' }).first().click();
		await expect(editor).toHaveValue(/WHERE mfa_enabled = true/);

		// Delete snippet via confirm dialog
		await drawer.getByRole('button', { name: 'Delete snippet Active MFA Users' }).click();
		const deleteDialog = page.locator('.k-modal[role="alertdialog"]');
		await expect(deleteDialog).toBeVisible();
		await deleteDialog.getByRole('button', { name: 'Delete', exact: true }).click();
		await expect(drawer).not.toContainText('Active MFA Users');

		// Clear history via confirm dialog
		await drawer.getByRole('tab', { name: /History/i }).click();
		await historySearch.fill('');
		await drawer.getByRole('button', { name: /Clear history/i }).click();
		const clearDialog = page.locator('.k-modal[role="alertdialog"]');
		await expect(clearDialog).toBeVisible();
		await clearDialog.getByRole('button', { name: 'Clear History', exact: true }).click();
		await expect(drawer).toContainText(/Run a query to record it/i);

		// Run EXPLAIN on multi-statement input and verify notice + plan output
		await editor.fill('SELECT 1; SELECT id, email FROM public.users ORDER BY id ASC;');
		await page.getByRole('button', { name: 'Explain', exact: true }).click();
		await expect(page.getByText('Execution Plan')).toBeVisible();
		await expect(
			page.getByText(/Multiple statements found \(2\); explaining the last statement only\./i)
		).toBeVisible();
		await expect(page.getByText(/Seq Scan on public\.users/i)).toBeVisible();

		// EXPLAIN ANALYZE on DML requires confirmation
		await editor.fill('DELETE FROM public.users WHERE id = 999;');
		await page.getByRole('button', { name: 'Explain', exact: true }).click();
		await expect(page.getByText('Execution Plan')).toBeVisible();
		await page.getByRole('button', { name: 'Analyze', exact: true }).click();
		const analyzeDialog = page.locator('.k-modal[role="alertdialog"]');
		await expect(analyzeDialog).toBeVisible();
		await expect(analyzeDialog).toContainText('Confirm EXPLAIN ANALYZE');
		await analyzeDialog.getByRole('button', { name: 'Cancel', exact: true }).click();

		expect(pageErrors).toEqual([]);
	});

	test('renders Databases route cleanly in non-Tauri preview mode without crash', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/databases', { waitUntil: 'networkidle' });
		await expect(page.getByRole('heading', { name: 'Databases', exact: true })).toBeVisible();
		expect(pageErrors).toEqual([]);
	});
});
