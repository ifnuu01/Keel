import fs from 'node:fs';
import path from 'node:path';
import { expect, test } from '@playwright/test';

const BUILD_DIR = path.resolve(process.cwd(), 'build');
const FORBIDDEN_MARKERS = ['__KEEL_MOCK_FIXTURES_v1__', 'keel_sample_secret_9812'];

function collectFiles(dir: string): string[] {
	if (!fs.existsSync(dir)) return [];
	const out: string[] = [];
	for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
		const full = path.join(dir, entry.name);
		if (entry.isDirectory()) {
			out.push(...collectFiles(full));
		} else if (/\.(js|mjs|html|css|json)$/i.test(entry.name)) {
			out.push(full);
		}
	}
	return out;
}

test.describe('Mock IPC Production Build Safety', () => {
	test('default production build contains no mock fixture marker strings', () => {
		const files = collectFiles(BUILD_DIR);
		expect(files.length, 'Expected build/ output to exist before E2E').toBeGreaterThan(0);

		for (const file of files) {
			const content = fs.readFileSync(file, 'utf8');
			for (const marker of FORBIDDEN_MARKERS) {
				expect(
					content.includes(marker),
					`Production bundle ${path.relative(BUILD_DIR, file)} must not contain ${marker}`
				).toBe(false);
			}
		}
	});

	test('?mock=1 does not install __TAURI_INTERNALS__ in default production build', async ({
		page
	}) => {
		await page.goto('/containers?mock=1', { waitUntil: 'networkidle' });
		const hasTauriInternals = await page.evaluate(() => '__TAURI_INTERNALS__' in window);
		expect(hasTauriInternals).toBe(false);
	});
});
