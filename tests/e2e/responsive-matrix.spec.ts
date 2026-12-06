import { expect, test, type Page } from '@playwright/test';

const ALL_ROUTES = [
	{ path: '/containers', title: 'Containers' },
	{ path: '/images', title: 'Images' },
	{ path: '/volumes', title: 'Volumes' },
	{ path: '/builds', title: 'Builds' },
	{ path: '/networks', title: 'Networks' },
	{ path: '/dev-radar', title: 'Dev Radar' },
	{ path: '/databases', title: 'Databases' },
	{ path: '/settings', title: 'Settings' }
] as const;

const VIEWPORTS = [
	{ name: '960x640 (min desktop)', width: 960, height: 640 },
	{ name: '1240x800 (default desktop)', width: 1240, height: 800 },
	{ name: '1920x1080 (full HD)', width: 1920, height: 1080 }
] as const;

const THEMES = ['light', 'dark'] as const;

async function assertLayoutInvariants(
	page: Page,
	contextLabel: string,
	expectedTheme: 'light' | 'dark'
): Promise<void> {
	await expect
		.poll(
			() => page.evaluate(() => document.documentElement.dataset.theme),
			{ message: `${contextLabel}: expected data-theme="${expectedTheme}"` }
		)
		.toBe(expectedTheme);

	// 1. Zero horizontal overflow
	const overflow = await page.evaluate(() => ({
		scrollWidth: document.documentElement.scrollWidth,
		innerWidth: window.innerWidth
	}));
	expect(
		overflow.scrollWidth,
		`${contextLabel}: horizontal overflow detected (scrollWidth=${overflow.scrollWidth}, innerWidth=${overflow.innerWidth})`
	).toBeLessThanOrEqual(overflow.innerWidth + 1);

	// 2. Single-line StatusBar (height <= 36px)
	const statusBar = page.locator('footer[aria-label="System telemetry status bar"]');
	await expect(statusBar, `${contextLabel}: StatusBar must be visible`).toBeVisible();
	const statusBox = await statusBar.boundingBox();
	expect(statusBox, `${contextLabel}: StatusBar boundingBox missing`).not.toBeNull();
	expect(
		statusBox!.height,
		`${contextLabel}: StatusBar wrapped to multiple lines (height=${statusBox!.height}px)`
	).toBeLessThanOrEqual(36);

	// 3. Zero native <select> elements in DOM
	const nativeSelectCount = await page.locator('select').count();
	expect(
		nativeSelectCount,
		`${contextLabel}: found ${nativeSelectCount} native <select> element(s)`
	).toBe(0);
}

test.describe('Responsive & Theme Matrix (8 routes x 3 viewports x Light/Dark x Expanded/Collapsed Rail)', () => {
	for (const viewport of VIEWPORTS) {
		for (const theme of THEMES) {
			test(`${viewport.name} · ${theme} theme · expanded & 60px collapsed Icon-Rail`, async ({
				page
			}) => {
				const pageErrors: Error[] = [];
				page.on('pageerror', (err) => pageErrors.push(err));

				await page.setViewportSize({ width: viewport.width, height: viewport.height });
				await page.addInitScript((initialTheme: string) => {
					window.localStorage.setItem('keel.theme', initialTheme);
					window.localStorage.setItem('keel.sidebar.collapsed', '0');
				}, theme);

				const sidebar = page.locator('aside[aria-label="Primary navigation"]');

				for (const route of ALL_ROUTES) {
					await page.goto(route.path, { waitUntil: 'networkidle' });
					await expect(sidebar).toBeVisible();

					// Ensure expanded state at start of each route check
					const initialWidth = (await sidebar.boundingBox())?.width ?? 0;
					if (initialWidth <= 70) {
						await page.keyboard.press('Control+b');
						await expect
							.poll(async () => (await sidebar.boundingBox())?.width ?? 0)
							.toBeGreaterThan(150);
					}

					// Assert exact expanded sidebar width (196px < xl, 216px >= xl)
					const expectedExpandedWidth = viewport.width >= 1280 ? 216 : 196;
					const expandedBox = await sidebar.boundingBox();
					expect(
						Math.round(expandedBox!.width),
						`${route.path} @ ${viewport.width}x${viewport.height}: expected expanded sidebar width ${expectedExpandedWidth}`
					).toBe(expectedExpandedWidth);

					// Assert no uppercase sidebar group labels
					await expect(sidebar.locator('.uppercase')).toHaveCount(0);

					// Assert PageHeader title present in #keel-page-header-slot
					const pageHeaderTitle = page.locator('#keel-page-header-slot h1');
					await expect(pageHeaderTitle).toBeVisible();
					await expect(pageHeaderTitle).toHaveText(route.title);

					await assertLayoutInvariants(
						page,
						`${route.path} @ ${viewport.width}x${viewport.height} [${theme}, expanded]`,
						theme
					);

					// Collapse sidebar to 60px Icon-Rail via Ctrl+B
					await page.keyboard.press('Control+b');
					await expect
						.poll(
							async () => Math.round((await sidebar.boundingBox())?.width ?? 999),
							{ message: `${route.path}: sidebar did not collapse to 60px Icon-Rail on Ctrl+B` }
						)
						.toBe(60);

					await assertLayoutInvariants(
						page,
						`${route.path} @ ${viewport.width}x${viewport.height} [${theme}, collapsed-60px]`,
						theme
					);

					// Restore expanded sidebar for next route
					await page.keyboard.press('Control+b');
					await expect
						.poll(async () => Math.round((await sidebar.boundingBox())?.width ?? 0))
						.toBe(expectedExpandedWidth);
				}

				expect(
					pageErrors.map((e) => e.message),
					`Uncaught pageerror(s) during ${viewport.name} [${theme}] sweep`
				).toEqual([]);
			});
		}
	}
});
