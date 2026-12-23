import { expect, test } from '@playwright/test';

const DISALLOWED_BLUE_COLORS = [
	'rgb(91, 140, 255)',
	'rgb(59, 130, 246)',
	'rgb(37, 99, 235)',
	'rgb(96, 165, 250)',
	'rgba(37, 99, 235, 0.1)',
	'rgba(96, 165, 250, 0.14)'
];

test.describe('TKT-KEEL-24 UI Polish — Padding, Neutral Icons, Cursors & Offline Banner', () => {
	test('Logo & Search have top breathing room while top-right controls stay flush at top edge', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/containers', { waitUntil: 'networkidle' });

		const brandRow = page.locator('#sidebar-brand-row');
		const brandLink = page.locator('#sidebar-brand-row a[aria-label="Keel home"]');
		const searchBtn = page.getByRole('button', { name: /Open global command palette/i });
		const themeBtn = page.locator('#theme-icon-btn');
		const minimizeBtn = page.getByRole('button', { name: 'Minimize' });
		const maximizeBtn = page.getByRole('button', { name: 'Maximize' });
		const closeBtn = page.getByRole('button', { name: 'Close' });

		await expect(brandRow).toBeVisible();
		await expect(brandLink).toBeVisible();
		await expect(searchBtn).toBeVisible();
		await expect(themeBtn).toBeVisible();
		await expect(closeBtn).toBeVisible();

		const brandRowBox = await brandRow.boundingBox();
		const brandBox = await brandLink.boundingBox();
		const searchBox = await searchBtn.boundingBox();
		const themeBox = await themeBtn.boundingBox();
		const minBox = await minimizeBtn.boundingBox();
		const maxBox = await maximizeBtn.boundingBox();
		const closeBox = await closeBtn.boundingBox();

		expect(brandRowBox).not.toBeNull();
		expect(brandBox).not.toBeNull();
		expect(searchBox).not.toBeNull();
		expect(themeBox).not.toBeNull();
		expect(minBox).not.toBeNull();
		expect(maxBox).not.toBeNull();
		expect(closeBox).not.toBeNull();

		// Both top strips match 64px height and give Logo + Search Herd-style top breathing room (>= 18px)
		expect(Math.round(brandRowBox!.height)).toBe(64);
		expect(brandBox!.y).toBeGreaterThanOrEqual(18);
		expect(searchBox!.y).toBeGreaterThanOrEqual(18);

		// Logo and Search pill align vertically
		const brandCenterY = brandBox!.y + brandBox!.height / 2;
		const searchCenterY = searchBox!.y + searchBox!.height / 2;
		expect(Math.abs(brandCenterY - searchCenterY)).toBeLessThanOrEqual(4);

		// Top-right action controls remain flush at the top edge (y <= 2)
		expect(themeBox!.y).toBeLessThanOrEqual(2);
		expect(minBox!.y).toBeLessThanOrEqual(2);
		expect(maxBox!.y).toBeLessThanOrEqual(2);
		expect(closeBox!.y).toBeLessThanOrEqual(2);
	});

	test('Interactive controls use pointer cursor, disabled buttons use not-allowed, and Start Engine works', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/containers', { waitUntil: 'networkidle' });

		const composeUpBtn = page.getByRole('button', { name: 'Compose Up' });
		const newContainerBtn = page.getByRole('button', { name: 'New Container' });
		const navContainers = page.locator('#keel-sidebar nav a[href="/containers"]');
		const navDatabases = page.locator('#keel-sidebar nav a[href="/databases"]');
		const searchBtn = page.getByRole('button', { name: /Open global command palette/i });
		const themeBtn = page.locator('#theme-icon-btn');
		const closeBtn = page.getByRole('button', { name: 'Close' });
		const dragRegion = page.locator('header [data-tauri-drag-region]').first();

		for (const locator of [
			composeUpBtn,
			newContainerBtn,
			navContainers,
			navDatabases,
			searchBtn,
			themeBtn,
			closeBtn
		]) {
			await expect(locator).toBeVisible();
			const cursor = await locator.evaluate((el) => getComputedStyle(el).cursor);
			expect(cursor).toBe('pointer');
		}

		const dragCursor = await dragRegion.evaluate((el) => getComputedStyle(el).cursor);
		expect(dragCursor).toBe('grab');

		// Simulate offline via Settings so we verify Topbar Start Engine + disabled button cursors
		await page.locator('#keel-sidebar a[href="/settings"]').click();
		await expect(page).toHaveURL(/\/settings$/);

		const simulateOfflineBtn = page.getByRole('button', { name: /Simulate Offline/i });
		await expect(simulateOfflineBtn).toBeVisible();
		await simulateOfflineBtn.click();

		const startEngineBtn = page.getByTestId('topbar-start-engine');
		const reconnectBtn = page.getByTestId('topbar-reconnect-engine');
		await expect(startEngineBtn).toBeVisible();
		await expect(reconnectBtn).toBeVisible();

		// Navigate back to /containers via sidebar to preserve offline state and check :disabled cursor
		await navContainers.click();
		await expect(page).toHaveURL(/\/containers$/);
		await expect(composeUpBtn).toBeDisabled();
		const disabledCursor = await composeUpBtn.evaluate((el) => getComputedStyle(el).cursor);
		expect(disabledCursor).toBe('not-allowed');

		// Clicking Start Engine in the single offline banner restores online state
		await startEngineBtn.click();
		await expect(startEngineBtn).toBeHidden();
		await expect(composeUpBtn).toBeEnabled();
	});

	test('Databases empty-state icon box and Dev Radar badges use calm monochrome neutral colors', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		const emptyHeading = page.getByRole('heading', {
			name: /No databases discovered yet|Select a database to start browsing/i
		});
		await expect(emptyHeading).toBeVisible();

		// Empty-state icon container immediately precedes the text wrapper in the empty-state flex column
		const iconBox = emptyHeading.locator('xpath=../preceding-sibling::span[1]');
		await expect(iconBox).toBeVisible();

		const styles = await iconBox.evaluate((el) => {
			const cs = getComputedStyle(el);
			return {
				backgroundColor: cs.backgroundColor,
				color: cs.color,
				borderTopWidth: cs.borderTopWidth
			};
		});

		expect(styles.borderTopWidth).toBe('1px');
		expect(DISALLOWED_BLUE_COLORS).not.toContain(styles.backgroundColor);
		expect(DISALLOWED_BLUE_COLORS).not.toContain(styles.color);

		// Also check Dev Radar has zero bright blue icon boxes
		await page.goto('/dev-radar', { waitUntil: 'networkidle' });
		const blueElements = await page.evaluate((disallowed) => {
			const nodes = Array.from(document.querySelectorAll('main span, main div'));
			return nodes
				.filter((el) => {
					const cs = getComputedStyle(el);
					return disallowed.includes(cs.backgroundColor) || disallowed.includes(cs.color);
				})
				.map((el) => el.outerHTML.slice(0, 120));
		}, DISALLOWED_BLUE_COLORS);
		expect(blueElements).toEqual([]);
	});

	test('Root viewport stays scroll-locked and SQL Console gutter matches exact line count', async ({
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
							return [{ schema: 'public', name: 'categories', rowEstimate: 18, hasPrimaryKey: true }];
						case 'db_query_rows':
							return {
								columns: [{ name: 'id', dataType: 'uuid', isPrimaryKey: true, nullable: false }],
								rows: [['c1000000-0001']],
								totalCount: 18,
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

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto('/databases', { waitUntil: 'networkidle' });

		const overflowState = await page.evaluate(() => ({
			htmlOverflow: getComputedStyle(document.documentElement).overflow,
			bodyOverflow: getComputedStyle(document.body).overflow,
			docScrollTop: document.documentElement.scrollTop
		}));
		expect(overflowState.htmlOverflow).toBe('hidden');
		expect(overflowState.bodyOverflow).toBe('hidden');
		expect(overflowState.docScrollTop).toBe(0);

		const sqlConsoleTab = page.getByRole('radio', { name: 'SQL Console' });
		await sqlConsoleTab.click();
		await expect(sqlConsoleTab).toHaveAttribute('aria-checked', 'true');

		const editor = page.getByRole('textbox', { name: 'SQL query editor' });
		await expect(editor).toBeVisible();
		await editor.fill('-- comment\nSELECT 1;');

		await expect(page.locator('.k-sql-gutter-line')).toHaveCount(2);
		const gutterTexts = await page.locator('.k-sql-gutter-line').allTextContents();
		expect(gutterTexts).toEqual(['1', '2']);

		// Ensure StatusBar stays flush at bottom of viewport and window never scrolled
		const footerBox = await page.locator('#keel-statusbar').boundingBox();
		expect(footerBox).not.toBeNull();
		expect(Math.round(footerBox!.y + footerBox!.height)).toBe(800);
		expect(await page.evaluate(() => document.documentElement.scrollTop)).toBe(0);
	});
});
