import fs from 'node:fs';
import { defineConfig } from '@playwright/test';

const MSEDGE_PATH = 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe';
const CHROME_PATH = 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe';

function resolveBrowserChannel(): 'msedge' | 'chrome' | undefined {
	if (process.platform === 'win32') {
		if (fs.existsSync(MSEDGE_PATH)) return 'msedge';
		if (fs.existsSync(CHROME_PATH)) return 'chrome';
	}
	return undefined;
}

const channel = resolveBrowserChannel();

export default defineConfig({
	testDir: './tests/e2e',
	fullyParallel: true,
	forbidOnly: !!process.env.CI,
	retries: process.env.CI ? 1 : 0,
	workers: process.env.CI ? 2 : 4,
	timeout: 45_000,
	expect: {
		timeout: 8_000
	},
	reporter: [['list']],
	use: {
		baseURL: 'http://127.0.0.1:4173',
		trace: 'on-first-retry',
		...(channel ? { channel } : {})
	},
	webServer: {
		command: 'npm run preview -- --host 127.0.0.1 --port 4173 --strictPort',
		url: 'http://127.0.0.1:4173',
		reuseExistingServer: !process.env.CI,
		timeout: 60_000
	}
});
