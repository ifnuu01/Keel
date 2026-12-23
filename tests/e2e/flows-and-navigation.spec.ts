import { expect, test } from '@playwright/test';

test.describe('Core Flows, Keyboard Navigation & Cross-Route Seams', () => {
	test('Ctrl+K Command Palette opens, filters, navigates, and closes on Escape', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/containers', { waitUntil: 'networkidle' });

		// Open Command Palette via Ctrl+K
		await page.keyboard.press('Control+k');
		const paletteDialog = page.locator('[role="dialog"]').filter({ hasText: 'Navigation' });
		await expect(paletteDialog).toBeVisible();

		// Escape closes Command Palette cleanly
		await page.keyboard.press('Escape');
		await expect(paletteDialog).toBeHidden();

		// Re-open, filter for Networks, and navigate with Enter
		await page.keyboard.press('Control+k');
		await expect(paletteDialog).toBeVisible();
		const paletteInput = paletteDialog.locator('input');
		await paletteInput.fill('Networks');
		const networksOption = paletteDialog.getByRole('option', { name: /^Networks/i }).first();
		await expect(networksOption).toBeVisible();
		await networksOption.click();

		await expect(page).toHaveURL(/\/networks$/);
		await expect(page.getByRole('heading', { name: 'Networks' })).toBeVisible();
		expect(pageErrors).toEqual([]);
	});

	test('Ctrl+B toggles 60px Icon-Rail and persists state', async ({ page }) => {
		await page.setViewportSize({ width: 1240, height: 800 });
		await page.addInitScript(() => {
			window.localStorage.setItem('keel.sidebar.collapsed', '0');
		});
		await page.goto('/containers', { waitUntil: 'networkidle' });

		const sidebar = page.locator('aside[aria-label="Primary navigation"]');
		await expect(sidebar).toBeVisible();
		expect((await sidebar.boundingBox())!.width).toBeGreaterThan(180);

		await page.keyboard.press('Control+b');
		await expect
			.poll(async () => (await sidebar.boundingBox())?.width ?? 999)
			.toBeLessThanOrEqual(64);

		const persisted = await page.evaluate(() =>
			window.localStorage.getItem('keel.sidebar.collapsed')
		);
		expect(persisted).toBe('1');

		await page.keyboard.press('Control+b');
		await expect
			.poll(async () => (await sidebar.boundingBox())?.width ?? 0)
			.toBeGreaterThan(180);
	});

	test('Settings theme segmented control switches data-theme between Light and Dark', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1240, height: 800 });
		await page.addInitScript(() => {
			window.localStorage.setItem('keel.theme', 'light');
		});
		await page.goto('/settings', { waitUntil: 'networkidle' });

		await expect
			.poll(() => page.evaluate(() => document.documentElement.dataset.theme))
			.toBe('light');

		const darkBtn = page.getByRole('radio', { name: 'Dark' });
		const lightBtn = page.getByRole('radio', { name: 'Light' });

		await darkBtn.click();
		await expect
			.poll(() => page.evaluate(() => document.documentElement.dataset.theme))
			.toBe('dark');

		await lightBtn.click();
		await expect
			.poll(() => page.evaluate(() => document.documentElement.dataset.theme))
			.toBe('light');
	});

	test('Builds route displays IDE-style bottom build output drawer with horizontal splitter', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/builds', { waitUntil: 'networkidle' });

		await expect(page.getByRole('heading', { name: 'Builds' })).toBeVisible();

		// Horizontal splitter (.k-h-splitter) divides top history from bottom drawer (NOT a right sidebar)
		const splitter = page.locator('[role="separator"].k-h-splitter');
		await expect(splitter).toBeVisible();
		await expect(splitter).toHaveAttribute('aria-orientation', 'horizontal');

		const splitterBox = await splitter.boundingBox();
		expect(splitterBox).not.toBeNull();
		// A horizontal splitter spans wide horizontally and is thin vertically
		expect(splitterBox!.width).toBeGreaterThan(300);
		expect(splitterBox!.height).toBeLessThanOrEqual(16);

		// Bottom drawer edge chevron collapses to a bottom edge strip and restores
		const drawerToggle = page.getByRole('button', { name: /Hide Build Output bottom drawer/i });
		await splitter.hover();
		await drawerToggle.click();
		await expect(splitter).toBeHidden();

		const collapsedRail = page.getByTestId('collapsed-edge-rail');
		await expect(collapsedRail).toBeVisible();
		await collapsedRail.hover();
		const reopenToggle = page.getByRole('button', { name: /Show Build Output bottom drawer/i });
		await reopenToggle.click();
		await expect(splitter).toBeVisible();

		// Switch Build Output dock from Bottom -> Right and back to Bottom
		const dockRightBtn = page.getByRole('button', { name: /Dock Build Output to Right/i });
		await dockRightBtn.click();
		const rightSplitter = page.locator('[role="separator"].k-splitter');
		await expect(rightSplitter).toBeVisible();

		const dockBottomBtn = page.getByRole('button', { name: /Dock Build Output to Bottom/i });
		await dockBottomBtn.click();
		await expect(splitter).toBeVisible();
	});

	test('/containers?runImage=...&name=... prefills NewContainerModal and closes on Escape', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/containers?runImage=postgres:16-alpine&name=test-pg', {
			waitUntil: 'networkidle'
		});

		const modal = page.locator('.k-modal[role="dialog"]');
		await expect(modal).toBeVisible();
		await expect(modal.getByRole('heading', { name: 'New Container' })).toBeVisible();

		const imageInput = modal.getByPlaceholder('e.g. postgres:16-alpine');
		const nameInput = modal.getByPlaceholder('Optional (auto-generated)');
		await expect(imageInput).toHaveValue('postgres:16-alpine');
		await expect(nameInput).toHaveValue('test-pg');

		await page.keyboard.press('Escape');
		await expect(modal).toBeHidden();
	});

	test('keel:open-container-logs and keel:open-container-terminal open solid .k-modal dialogs and close cleanly on Escape', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/containers', { waitUntil: 'networkidle' });

		// 1. Trigger keel:open-container-logs
		await page.evaluate(() => {
			window.dispatchEvent(
				new CustomEvent('keel:open-container-logs', {
					detail: {
						kind: 'logs',
						containerId: 'c-api-01',
						containerName: 'keel-api',
						requestedAt: Date.now()
					},
					cancelable: true
				})
			);
		});

		const logsModal = page.locator('.k-modal[role="dialog"]');
		await expect(logsModal).toBeVisible();
		await expect(logsModal).toContainText('keel-api');

		// Close LogsModal on Escape
		await page.keyboard.press('Escape');
		await expect(logsModal).toBeHidden();

		// 2. Trigger keel:open-container-terminal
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

		const terminalModal = page.locator('.k-modal[role="dialog"]');
		await expect(terminalModal).toBeVisible();
		await expect(terminalModal).toContainText('keel-api');

		// Ensure focus is outside .xterm so Escape closes the modal cleanly
		await page.evaluate(() => {
			if (document.activeElement instanceof HTMLElement) {
				document.activeElement.blur();
			}
		});
		await page.keyboard.press('Escape');
		await expect(terminalModal).toBeHidden();

		expect(pageErrors).toEqual([]);
	});

	test('Databases and Dev Radar render cleanly with tab & keyboard controls', async ({ page }) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.setViewportSize({ width: 1240, height: 800 });

		// Databases route: Tables -> SQL Console tab switch + Add Connection modal keyboard Escape
		await page.goto('/databases', { waitUntil: 'networkidle' });
		await expect(page.getByRole('heading', { name: 'Databases', exact: true })).toBeVisible();

		const tablesTab = page.getByRole('radio', { name: 'Tables' });
		const sqlConsoleTab = page.getByRole('radio', { name: 'SQL Console' });
		await expect(tablesTab).toBeVisible();
		await expect(sqlConsoleTab).toBeVisible();
		await sqlConsoleTab.click();
		await expect(sqlConsoleTab).toHaveAttribute('aria-checked', 'true');
		await tablesTab.click();
		await expect(tablesTab).toHaveAttribute('aria-checked', 'true');

		const addConnBtn = page.getByRole('button', { name: /Add manual database connection/i });
		await addConnBtn.click();
		const connModal = page.locator('.k-modal[role="dialog"]');
		await expect(connModal).toBeVisible();

		// SSL / TLS Mode dropdown & optional CA Certificate Path toggle cleanly
		const sslBtn = connModal.getByRole('combobox', { name: 'SSL mode' });
		await expect(sslBtn).toBeVisible();
		await expect(connModal.locator('#ac-ca-cert')).toBeVisible();
		await sslBtn.click();
		const verifyFullOpt = page.getByRole('option', { name: /Verify Full/i });
		await expect(verifyFullOpt).toBeVisible();
		await verifyFullOpt.click();
		await connModal.locator('#ac-ca-cert').fill('C:\\certs\\rds-ca.pem');

		// Switching SSL mode to Disable hides CA cert path; saving preserves SSL settings on edit
		await sslBtn.click();
		await page.getByRole('option', { name: /Disable/i }).click();
		await expect(connModal.locator('#ac-ca-cert')).toBeHidden();

		await sslBtn.click();
		await page.getByRole('option', { name: /Require/i }).click();
		await expect(connModal.locator('#ac-ca-cert')).toBeVisible();

		await page.keyboard.press('Escape');
		await expect(connModal).toBeHidden();

		// Dev Radar route: Active Ports -> Dev Services -> AI & MCP tabs
		await page.goto('/dev-radar', { waitUntil: 'networkidle' });
		await expect(page.getByRole('heading', { name: 'Dev Radar' })).toBeVisible();

		const servicesTab = page.getByRole('radio', { name: /Dev Services/i });
		const mcpTab = page.getByRole('radio', { name: /AI & MCP/i });
		const portsTab = page.getByRole('radio', { name: /Active Ports/i });

		await expect(portsTab).toBeVisible();
		await servicesTab.click();
		await expect(servicesTab).toHaveAttribute('aria-checked', 'true');

		await mcpTab.click();
		await expect(mcpTab).toHaveAttribute('aria-checked', 'true');

		await portsTab.click();
		await expect(portsTab).toHaveAttribute('aria-checked', 'true');

		expect(pageErrors).toEqual([]);
	});

	test('Containers inspector supports edge chevron collapse/expand and Right <-> Bottom dock switch', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/containers', { waitUntil: 'networkidle' });

		const rightSplitter = page.locator('[role="separator"].k-splitter');
		await expect(rightSplitter).toBeVisible();

		// Collapse via edge chevron button
		await rightSplitter.hover();
		await page.getByRole('button', { name: /Hide Inspector/i }).click();
		await expect(rightSplitter).toBeHidden();

		const rail = page.getByTestId('collapsed-edge-rail');
		await expect(rail).toBeVisible();
		await rail.hover();
		await page.getByRole('button', { name: /Show Inspector/i }).click();
		await expect(rightSplitter).toBeVisible();

		// Switch dock Right -> Bottom -> Right
		await page.getByRole('button', { name: /Dock Inspector to Bottom/i }).click();
		const bottomSplitter = page.locator('[role="separator"].k-h-splitter');
		await expect(bottomSplitter).toBeVisible();

		await page.getByRole('button', { name: /Dock Inspector to Right/i }).click();
		await expect(rightSplitter).toBeVisible();
	});

	test('Databases SQL Console supports edge collapse, result maximize/restore, and vertical scrolling', async ({
		page
	}) => {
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
				hasPassword: false
			};
			const rows = Array.from({ length: 30 }, (_, i) => [`user_${i + 1}`, `user${i + 1}@example.com`, i + 1]);
			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return { wslMemoryGb: 4, minimizeToTray: true, launchAtLogin: false, cliShimEnabled: true };
						case 'get_engine_status':
							return { connected: true, activePipe: 'http://127.0.0.1:23750', endpoint: 'http://127.0.0.1:23750', wslDistro: 'Ubuntu', message: null };
						case 'get_telemetry_snapshot':
							return { engineOnline: true, keelRamMb: 42, wslUsedMb: 512, wslLimitMb: 4096, cpuPct: 1.5, diskUsedGb: 0.7, reclaimableMb: 0, activeAlerts: 0, sampledAt: Date.now(), runningContainers: 1, totalContainers: 1 };
						case 'db_list_connections':
							return [mockConn];
						case 'db_connect':
						case 'db_switch_database':
							return mockConn;
						case 'db_sql_list_databases':
							return ['app_db', 'postgres'];
						case 'db_list_tables':
							return [{ schema: 'public', name: 'users', rowEstimate: 30, hasPrimaryKey: true }];
						case 'db_query_rows':
							return {
								columns: [{ name: 'username', dataType: 'text', isPrimaryKey: true, nullable: false }],
								rows: [['user_1']],
								totalCount: 30,
								hasPrimaryKey: true
							};
						case 'db_sql_set_tab_database':
							return { tabId: 'tab-1', connectionId: mockConn.id, dbName: 'app_db' };
						case 'db_sql_execute':
							return {
								columns: ['username', 'email', 'id'],
								rows,
								affectedRows: null,
								durationMs: 14,
								message: null,
								switchedDatabase: null,
								destructiveWarning: null
							};
						default:
							return null;
					}
				},
				transformCallback: () => 1,
				unregisterCallback: () => {}
			};
		});

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		await page.getByRole('radio', { name: 'SQL Console' }).click();
		const runBtn = page.getByRole('button', { name: /Run Query/i });
		await expect(runBtn).toBeVisible();
		await runBtn.click();

		// Verify result grid actually renders 30 rows inside a scrollable container (scrollHeight > clientHeight)
		await expect(page.getByText('30 rows returned')).toBeVisible();
		const resultScroll = page.locator('.k-split-secondary .k-vscroll').last();
		const scrollMetrics = await resultScroll.evaluate((el) => ({
			scrollHeight: el.scrollHeight,
			clientHeight: el.clientHeight
		}));
		expect(scrollMetrics.scrollHeight).toBeGreaterThan(scrollMetrics.clientHeight);

		// Maximize Result panel full-height to top like IDE terminal, then restore
		const maxBtn = page.getByRole('button', { name: /Maximize Result Panel/i });
		await maxBtn.click();

		const restoreBtn = page.getByRole('button', { name: /Restore Result Panel/i });
		await expect(restoreBtn).toBeVisible();
		await expect(page.locator('[role="separator"].k-h-splitter')).toBeHidden();

		await restoreBtn.click();
		const hSplitter = page.locator('[role="separator"].k-h-splitter');
		await expect(hSplitter).toBeVisible();

		// Collapse and reopen Result panel via edge rail
		await hSplitter.hover();
		await page.getByRole('button', { name: /Hide Query Result/i }).click();
		await expect(hSplitter).toBeHidden();

		const expandResultBtn = page.getByRole('button', { name: /Show Query Result/i });
		await expandResultBtn.click();
		await expect(hSplitter).toBeVisible();
	});

	test('One-click Onboarding Wizard supports 3-step flow and UAC enablement recovery', async ({
		page
	}) => {
		await page.addInitScript(() => {
			let wslReady = false;
			let wslEnableCalls = 0;

			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return {
								theme: 'dark',
								wslMemoryGb: 4,
								minimizeToTray: true,
								launchAtLogin: false,
								cliShimEnabled: true,
								engineMode: 'auto',
								onboardingResumePending: true
							};
						case 'get_engine_status':
							return {
								connected: false,
								activePipe: '',
								endpoint: '',
								wslDistro: null,
								message: 'Docker Engine is offline'
							};
						case 'get_telemetry_snapshot':
							return {
								engineOnline: false,
								keelRamMb: 28,
								wslUsedMb: 0,
								wslLimitMb: 4096,
								cpuPct: 0,
								diskUsedGb: 0,
								reclaimableMb: 0,
								activeAlerts: 0,
								sampledAt: Date.now(),
								runningContainers: 0,
								totalContainers: 0
							};
						case 'get_wsl_status':
							return {
								wslInstalled: wslReady,
								distroExists: false,
								distroRunning: false,
								distroName: 'keel-wsl',
								vhdxPath: null,
								vhdxSizeBytes: null,
								memoryLimitGb: 4,
								swapGb: 2,
								autoMemoryReclaim: 'gradual',
								sparseVhd: true,
								dnsTunneling: true,
								autoProxy: true,
								guiApplications: true,
								cliShimInstalled: true
							};
						case 'check_wsl_prerequisites':
							return wslReady
								? {
										wslInstalled: true,
										wsl2Ready: true,
										virtualizationEnabled: true,
										kernelReady: true,
										distroExists: false,
										distroRunning: false,
										issues: []
									}
								: {
										wslInstalled: false,
										wsl2Ready: false,
										virtualizationEnabled: false,
										kernelReady: false,
										distroExists: false,
										distroRunning: false,
										issues: [
											{
												code: 'WSL_NOT_INSTALLED',
												title: 'WSL2 is not installed',
												description: 'wsl.exe not found',
												fixHint: 'Run wsl --install --no-distribution',
												fixCommand: 'wsl --install --no-distribution'
											}
										]
									};
						case 'enable_wsl2_elevated':
							wslEnableCalls += 1;
							if (wslEnableCalls === 1) {
								return {
									outcome: 'userCancelled',
									message: 'Administrator permission (UAC) was cancelled.',
									onboardingResumePending: true,
									prerequisites: {
										wslInstalled: false,
										wsl2Ready: false,
										virtualizationEnabled: false,
										kernelReady: false,
										distroExists: false,
										distroRunning: false,
										issues: [
											{
												code: 'WSL_NOT_INSTALLED',
												title: 'WSL2 is not installed',
												description: 'wsl.exe not found',
												fixHint: 'Run wsl --install --no-distribution',
												fixCommand: 'wsl --install --no-distribution'
											}
										]
									}
								};
							}
							wslReady = true;
							return {
								outcome: 'alreadyEnabled',
								message: 'WSL2 prerequisites are already enabled and ready on this machine.',
								onboardingResumePending: false,
								prerequisites: {
									wslInstalled: true,
									wsl2Ready: true,
									virtualizationEnabled: true,
									kernelReady: true,
									distroExists: false,
									distroRunning: false,
									issues: []
								}
							};
						case 'provision_keel_wsl':
							return {
								wslInstalled: true,
								distroExists: true,
								distroRunning: true,
								distroName: 'keel-wsl',
								vhdxPath: 'C:\\Users\\dev\\AppData\\Local\\Keel\\wsl\\ext4.vhdx',
								vhdxSizeBytes: 1024 * 1024 * 128,
								memoryLimitGb: 6,
								swapGb: 2,
								autoMemoryReclaim: 'gradual',
								sparseVhd: true,
								dnsTunneling: true,
								autoProxy: true,
								guiApplications: false,
								cliShimInstalled: true
							};
						case 'setup_docker_context_keel':
							return {
								contextName: 'keel',
								host: 'npipe:////./pipe/keel_docker_engine',
								created: true,
								activated: true,
								message: "Created and activated Docker context 'keel'."
							};
						case 'start_engine':
							return {
								connected: true,
								activePipe: 'npipe:////./pipe/keel_docker_engine',
								endpoint: 'http://127.0.0.1:23750',
								wslDistro: 'keel-wsl',
								message: null
							};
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

		const dialog = page.getByRole('dialog', { name: /Keel One-Click Engine Setup/i });
		await expect(dialog).toBeVisible();
		await expect(dialog.getByText('1. System Check')).toBeVisible();
		await expect(dialog.getByText('2. Engine Setup')).toBeVisible();
		await expect(dialog.getByText('3. Ready')).toBeVisible();
		await expect(dialog.getByText('Resumed after Windows restart')).toBeVisible();

		// First UAC click -> calm UserCancelled feedback
		await dialog.getByRole('button', { name: /Enable WSL2 Automatically/i }).first().click();
		await expect(dialog.getByText('UAC Permission Cancelled')).toBeVisible();

		// Retry UAC click -> becomes ready
		await dialog.getByRole('button', { name: /Enable WSL2 Automatically/i }).first().click();
		const continueBtn = dialog.getByRole('button', { name: /Continue/i });
		await expect(continueBtn).toBeEnabled();
		await continueBtn.click();

		// Step 2: Engine Setup
		await expect(dialog.getByText('Engine Isolation Mode')).toBeVisible();
		await expect(dialog.getByText('WSL2 Swap Size')).toBeVisible();
		await dialog.getByRole('button', { name: /Install & Start Engine/i }).click();

		// Step 3: Ready
		await expect(dialog.getByText('keel-wsl Engine is Ready')).toBeVisible();
		await dialog.getByRole('button', { name: /Launch Keel/i }).click();
		await expect(dialog).toBeHidden();
	});

	test('Databases Structure inspector displays indexes, foreign keys with click-jump, constraints, and DDL', async ({
		page
	}) => {
		await page.addInitScript(() => {
			const mockConn = {
				id: 'docker:pg-inspect',
				name: 'inspect_postgres',
				engine: 'postgres',
				source: 'docker',
				host: '127.0.0.1',
				port: 5432,
				database: 'app_db',
				username: 'postgres',
				containerId: 'cid-pg',
				containerRunning: true,
				hasPassword: false
			};
			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string, args?: Record<string, unknown>) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return { wslMemoryGb: 4, minimizeToTray: true, launchAtLogin: false, cliShimEnabled: true };
						case 'get_engine_status':
							return { connected: true, activePipe: 'http://127.0.0.1:23750', endpoint: 'http://127.0.0.1:23750', wslDistro: 'Ubuntu', message: null };
						case 'get_telemetry_snapshot':
							return { engineOnline: true, keelRamMb: 42, wslUsedMb: 512, wslLimitMb: 4096, cpuPct: 1.5, diskUsedGb: 0.7, reclaimableMb: 0, activeAlerts: 0, sampledAt: Date.now(), runningContainers: 1, totalContainers: 1 };
						case 'db_list_connections':
							return [mockConn];
						case 'db_connect':
							return mockConn;
						case 'db_sql_list_databases':
							return ['app_db'];
						case 'db_list_tables':
							return [
								{ schema: 'public', name: 'orders', rowEstimate: 2, hasPrimaryKey: true },
								{ schema: 'auth', name: 'users', rowEstimate: 5, hasPrimaryKey: true }
							];
						case 'db_query_rows': {
							const req = args?.request as { schema?: string; table?: string } | undefined;
							if (req?.table === 'users') {
								return {
									schema: 'auth',
									table: 'users',
									columns: [{ name: 'id', dataType: 'bigint', isPrimaryKey: true, nullable: false, defaultValue: null }],
									rows: [{ id: 1 }],
									totalCount: 1,
									limit: 50,
									offset: 0,
									hasPrimaryKey: true
								};
							}
							return {
								schema: 'public',
								table: 'orders',
								columns: [
									{ name: 'id', dataType: 'bigint', isPrimaryKey: true, nullable: false, defaultValue: null },
									{ name: 'user_id', dataType: 'bigint', isPrimaryKey: false, nullable: false, defaultValue: null }
								],
								rows: [{ id: 10, user_id: 1 }],
								totalCount: 1,
								limit: 50,
								offset: 0,
								hasPrimaryKey: true
							};
						}
						case 'db_inspect_table_structure': {
							const table = String(args?.table ?? 'orders');
							if (table === 'users') {
								return {
									schema: 'auth',
									table: 'users',
									engine: 'postgres',
									columns: [{ name: 'id', dataType: 'bigint', isPrimaryKey: true, nullable: false, defaultValue: null }],
									indexes: [
										{ name: 'users_pkey', columns: ['id'], isUnique: true, isPrimary: true, method: 'btree', predicate: null, definition: null }
									],
									foreignKeys: [],
									constraints: [
										{ name: 'users_pkey', kind: { kind: 'primaryKey' }, columns: ['id'], expression: 'PRIMARY KEY (id)' }
									],
									ddl: 'CREATE TABLE "auth"."users" (\n    "id" bigint NOT NULL,\n    PRIMARY KEY ("id")\n);',
									truncated: false
								};
							}
							return {
								schema: 'public',
								table: 'orders',
								engine: 'postgres',
								columns: [
									{ name: 'id', dataType: 'bigint', isPrimaryKey: true, nullable: false, defaultValue: null },
									{ name: 'user_id', dataType: 'bigint', isPrimaryKey: false, nullable: false, defaultValue: null }
								],
								indexes: [
									{ name: 'orders_pkey', columns: ['id'], isUnique: true, isPrimary: true, method: 'btree', predicate: null, definition: null },
									{ name: 'idx_orders_lower_ref', columns: ['lower(ref_code)'], isUnique: false, isPrimary: false, method: 'btree', predicate: 'archived_at IS NULL', definition: null }
								],
								foreignKeys: [
									{
										name: 'fk_orders_user',
										columns: ['user_id'],
										referencedSchema: 'auth',
										referencedTable: 'users',
										referencedColumns: ['id'],
										onDelete: 'CASCADE',
										onUpdate: 'NO ACTION'
									}
								],
								constraints: [
									{ name: 'chk_user_pos', kind: { kind: 'check' }, columns: ['user_id'], expression: 'CHECK (user_id > 0)' }
								],
								ddl: 'CREATE TABLE "public"."orders" (\n    "id" bigint NOT NULL,\n    "user_id" bigint NOT NULL\n);',
								truncated: false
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

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		await page.getByRole('radio', { name: 'Structure' }).click();
		await expect(page.getByText('public.orders · Structure')).toBeVisible();
		await expect(page.getByText('idx_orders_lower_ref')).toBeVisible();
		await expect(page.getByText('lower(ref_code)')).toBeVisible();
		await expect(page.getByText('fk_orders_user')).toBeVisible();
		await expect(page.getByText('chk_user_pos')).toBeVisible();
		await expect(page.getByRole('button', { name: 'Copy DDL' })).toBeVisible();

		// Click FK reference to jump to auth.users
		await page.getByRole('button', { name: /auth\.users\(id\)/i }).click();
		await expect(page.getByText('auth.users · Structure')).toBeVisible();
		await expect(page.getByText('No foreign keys defined on this table.')).toBeVisible();
	});

	test('Databases Redis browser renders zset/stream previews, MATCH filter, and Load more pagination', async ({
		page
	}) => {
		await page.addInitScript(() => {
			const mockRedis = {
				id: 'docker:redis-test',
				name: 'test_redis',
				engine: 'redis',
				source: 'docker',
				host: '127.0.0.1',
				port: 6379,
				database: '0',
				username: '',
				containerId: 'cid-redis',
				containerRunning: true,
				hasPassword: false
			};
			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string, args?: Record<string, unknown>) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return { wslMemoryGb: 4, minimizeToTray: true, launchAtLogin: false, cliShimEnabled: true };
						case 'get_engine_status':
							return { connected: true, activePipe: 'http://127.0.0.1:23750', endpoint: 'http://127.0.0.1:23750', wslDistro: 'Ubuntu', message: null };
						case 'get_telemetry_snapshot':
							return { engineOnline: true, keelRamMb: 42, wslUsedMb: 512, wslLimitMb: 4096, cpuPct: 1.5, diskUsedGb: 0.7, reclaimableMb: 0, activeAlerts: 0, sampledAt: Date.now(), runningContainers: 1, totalContainers: 1 };
						case 'db_list_connections':
							return [mockRedis];
						case 'db_connect':
							return mockRedis;
						case 'db_sql_list_databases':
							return ['0'];
						case 'db_list_tables':
							return [{ schema: 'redis', name: 'keys', rowEstimate: 3, hasPrimaryKey: true }];
						case 'db_scan_redis_keys': {
							const req = (args?.request ?? {}) as { pattern?: string | null; cursor?: number };
							if (req.pattern === 'stream:*') {
								return {
									keys: [
										{
											key: 'stream:orders',
											keyType: { kind: 'stream' },
											valuePreview: '[{"id":"1700-0","fields":{"status":"paid"}}] … (1 of 250 entries)',
											ttl: -1,
											truncated: true
										}
									],
									nextCursor: 0,
									hasMore: false,
									totalDbsize: 3
								};
							}
							if ((req.cursor ?? 0) === 0) {
								return {
									keys: [
										{
											key: 'leaderboard:global',
											keyType: { kind: 'zset' },
											valuePreview: '[{"member":"alice","score":"100"}] … (1 of 500 members)',
											ttl: -1,
											truncated: true
										}
									],
									nextCursor: 42,
									hasMore: true,
									totalDbsize: 3
								};
							}
							return {
								keys: [
									{
										key: 'stream:orders',
										keyType: { kind: 'stream' },
										valuePreview: '[{"id":"1700-0","fields":{"status":"paid"}}]',
										ttl: -1,
										truncated: false
									}
								],
								nextCursor: 0,
								hasMore: false,
								totalDbsize: 3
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

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		await expect(page.getByText('leaderboard:global')).toBeVisible();
		await expect(page.getByText('Loaded 1 key of 3 · Page size 50')).toBeVisible();

		const loadMoreBtn = page.getByRole('button', { name: 'Load more' });
		await expect(loadMoreBtn).toBeVisible();
		await loadMoreBtn.click();

		await expect(page.getByText('stream:orders')).toBeVisible();
		await expect(page.getByText('Loaded 2 keys of 3 · Page size 50')).toBeVisible();
		await expect(page.getByText('End of keyspace')).toBeVisible();

		const matchInput = page.getByRole('textbox', { name: 'WHERE filter' });
		await matchInput.fill('stream:*');
		await matchInput.press('Enter');
		await expect(page.getByText('Loaded 1 key of 3 · Page size 50')).toBeVisible();
		await expect(page.getByText('leaderboard:global')).toBeHidden();
	});

	test('Databases DDL modals support Create/Drop Database, Create/Truncate/Drop Table with typed confirmation, and system guards', async ({
		page
	}) => {
		const pageErrors: Error[] = [];
		page.on('pageerror', (err) => pageErrors.push(err));

		await page.addInitScript(() => {
			const pgConn = {
				id: 'docker:pg-ddl',
				name: 'ddl_postgres',
				engine: 'postgres',
				source: 'docker',
				host: '127.0.0.1',
				port: 5432,
				database: 'app_db',
				username: 'postgres',
				containerId: 'cid-pg-ddl',
				containerRunning: true,
				hasPassword: false,
				sslMode: 'prefer',
				caCertPath: null
			};
			const sqliteConn = {
				id: 'manual:sqlite-ddl',
				name: 'local_sqlite',
				engine: 'sqlite',
				source: 'manual',
				host: 'localhost',
				port: 0,
				database: ':memory:',
				username: '',
				containerId: null,
				containerRunning: true,
				hasPassword: false,
				sslMode: 'disable',
				caCertPath: null
			};

			let activeDb = 'app_db';
			let databases = ['app_db', 'postgres'];
			const tablesByDb: Record<string, Array<{ schema: string; name: string; rowEstimate: number; hasPrimaryKey: boolean }>> = {
				app_db: [{ schema: 'public', name: 'users', rowEstimate: 2, hasPrimaryKey: true }],
				postgres: []
			};

			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string, args?: Record<string, unknown>) => {
					switch (cmd) {
						case 'list_active_builds':
							return [];
						case 'get_app_config':
							return { wslMemoryGb: 4, minimizeToTray: true, launchAtLogin: false, cliShimEnabled: true };
						case 'get_engine_status':
							return { connected: true, activePipe: 'http://127.0.0.1:23750', endpoint: 'http://127.0.0.1:23750', wslDistro: 'Ubuntu', message: null };
						case 'get_telemetry_snapshot':
							return { engineOnline: true, keelRamMb: 42, wslUsedMb: 512, wslLimitMb: 4096, cpuPct: 1.5, diskUsedGb: 0.7, reclaimableMb: 0, activeAlerts: 0, sampledAt: Date.now(), runningContainers: 1, totalContainers: 1 };
						case 'db_list_connections':
							return [pgConn, sqliteConn];
						case 'db_connect': {
							const cid = String(args?.connectionId ?? '');
							return cid === sqliteConn.id ? sqliteConn : { ...pgConn, database: activeDb };
						}
						case 'db_switch_database':
							activeDb = String(args?.database ?? 'app_db');
							return { ...pgConn, database: activeDb };
						case 'db_sql_list_databases':
							return databases;
						case 'db_list_tables':
							return tablesByDb[activeDb] ?? [];
						case 'db_query_rows': {
							const req = (args?.request ?? {}) as { schema?: string; table?: string };
							const tbl = tablesByDb[activeDb]?.find((t) => t.name === req.table);
							return {
								schema: req.schema ?? 'public',
								table: req.table ?? 'users',
								columns: [{ name: 'id', dataType: 'bigint', isPrimaryKey: true, nullable: false, defaultValue: null }],
								rows: tbl && tbl.rowEstimate > 0 ? [{ id: 1 }] : [],
								totalCount: tbl?.rowEstimate ?? 0,
								limit: 50,
								offset: 0,
								hasPrimaryKey: true
							};
						}
						case 'db_create_database': {
							const req = args?.request as { databaseName: string };
							databases = [...databases, req.databaseName];
							tablesByDb[req.databaseName] = [];
							return { statement: `CREATE DATABASE "${req.databaseName}";`, message: `Created database '${req.databaseName}'.` };
						}
						case 'db_create_table': {
							const req = args?.request as { schema?: string; tableName: string };
							const list = tablesByDb[activeDb] ?? [];
							tablesByDb[activeDb] = [
								...list,
								{ schema: req.schema || 'public', name: req.tableName, rowEstimate: 0, hasPrimaryKey: true }
							];
							return { statement: `CREATE TABLE "${req.tableName}" (...);`, message: `Created table '${req.tableName}'.` };
						}
						case 'db_truncate_table': {
							const req = args?.request as { tableName: string };
							tablesByDb[activeDb] = (tablesByDb[activeDb] ?? []).map((t) =>
								t.name === req.tableName ? { ...t, rowEstimate: 0 } : t
							);
							return { statement: `TRUNCATE TABLE "${req.tableName}" RESTART IDENTITY;`, message: `Truncated table '${req.tableName}'.` };
						}
						case 'db_drop_table': {
							const req = args?.request as { tableName: string };
							tablesByDb[activeDb] = (tablesByDb[activeDb] ?? []).filter((t) => t.name !== req.tableName);
							return { statement: `DROP TABLE "${req.tableName}";`, message: `Dropped table '${req.tableName}'.` };
						}
						case 'db_drop_database': {
							const req = args?.request as { databaseName: string };
							databases = databases.filter((d) => d !== req.databaseName);
							const next = activeDb === req.databaseName ? 'postgres' : null;
							if (next) activeDb = next;
							return { statement: `DROP DATABASE "${req.databaseName}";`, message: `Dropped database '${req.databaseName}'.`, nextActiveDatabase: next };
						}
						default:
							return null;
					}
				},
				transformCallback: () => 1,
				unregisterCallback: () => {}
			};
		});

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		// 1. Create Database modal -> creates analytics_db and auto-selects it
		await page.getByRole('button', { name: 'Create database' }).click();
		const createDbModal = page.locator('.k-modal[role="dialog"]');
		await expect(createDbModal).toBeVisible();
		await createDbModal.locator('#create-db-name').fill('analytics_db');
		await createDbModal.getByRole('button', { name: 'Create Database' }).click();
		await expect(createDbModal).toBeHidden();

		// 2. Create Table modal -> structured column builder -> creates orders and auto-selects it
		await page.getByRole('button', { name: 'Create table' }).click();
		const createTableModal = page.locator('.k-modal[role="dialog"]');
		await expect(createTableModal).toBeVisible();
		await createTableModal.locator('#create-table-name').fill('orders');
		await createTableModal.getByRole('button', { name: 'Add Column' }).click();
		await createTableModal.getByLabel('Column 2 name').fill('status');
		await createTableModal.getByRole('button', { name: 'Create Table' }).click();
		await expect(createTableModal).toBeHidden();
		await expect(page.getByRole('button', { name: /orders/i }).first()).toBeVisible();

		// 3. Truncate Table explicit confirmation
		await page.getByRole('button', { name: 'Truncate table orders' }).click();
		const confirmModal = page.locator('.k-modal[role="alertdialog"]');
		await expect(confirmModal).toBeVisible();
		await expect(confirmModal).toContainText('TRUNCATE TABLE "public"."orders" RESTART IDENTITY;');
		await confirmModal.getByRole('button', { name: 'Truncate Table' }).click();
		await expect(confirmModal).toBeHidden();

		// 4. Drop Table requires exact typed table name
		await page.getByRole('button', { name: 'Drop table orders' }).click();
		await expect(confirmModal).toBeVisible();
		const dropTableBtn = confirmModal.getByRole('button', { name: 'Drop Table' });
		await expect(dropTableBtn).toBeDisabled();
		await confirmModal.locator('#ddl-confirm-input').fill('wrong_name');
		await expect(dropTableBtn).toBeDisabled();
		await confirmModal.locator('#ddl-confirm-input').fill('orders');
		await expect(dropTableBtn).toBeEnabled();
		await dropTableBtn.click();
		await expect(confirmModal).toBeHidden();
		await expect(page.getByRole('button', { name: 'Drop table orders' })).toBeHidden();

		// 5. Drop Database requires exact typed DB name -> switches to postgres, where Drop Database is disabled
		await page.getByRole('button', { name: 'Drop database' }).click();
		await expect(confirmModal).toBeVisible();
		const dropDbBtn = confirmModal.getByRole('button', { name: 'Drop Database' });
		await expect(dropDbBtn).toBeDisabled();
		await confirmModal.locator('#ddl-confirm-input').fill('analytics_db');
		await expect(dropDbBtn).toBeEnabled();
		await dropDbBtn.click();
		await expect(confirmModal).toBeHidden();
		await expect(page.getByRole('button', { name: 'Drop database' })).toBeDisabled();

		// 6. Switching to SQLite disables Create/Drop Database with clear reason
		await page.getByRole('combobox', { name: 'Database connection' }).click();
		await page.getByRole('option', { name: /local_sqlite/i }).click();
		await expect(page.getByRole('button', { name: 'Create database' })).toBeDisabled();
		await expect(page.getByRole('button', { name: 'Drop database' })).toBeDisabled();

		expect(pageErrors).toEqual([]);
	});
});