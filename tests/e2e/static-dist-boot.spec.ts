import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { expect, test } from '@playwright/test';

const BUILD_DIR = path.resolve(process.cwd(), 'build');
const INDEX_HTML = path.join(BUILD_DIR, 'index.html');
const CHUNKS_DIR = path.join(BUILD_DIR, '_app', 'immutable', 'chunks');
const TAURI_CONF = path.resolve(process.cwd(), 'src-tauri', 'tauri.conf.json');

const MIME_TYPES: Record<string, string> = {
	'.html': 'text/html; charset=utf-8',
	'.js': 'application/javascript; charset=utf-8',
	'.mjs': 'application/javascript; charset=utf-8',
	'.css': 'text/css; charset=utf-8',
	'.svg': 'image/svg+xml',
	'.png': 'image/png',
	'.ico': 'image/x-icon',
	'.json': 'application/json; charset=utf-8',
	'.woff2': 'font/woff2',
	'.wasm': 'application/wasm'
};

function extractSvelteKitHashes(content: string): string[] {
	const matches = content.match(/__sveltekit_[a-zA-Z0-9_]+/g) ?? [];
	return matches.filter((id) => id !== '__sveltekit_sw' && id !== '__sveltekit_dev');
}

function applyTauriInlineScriptHashes(csp: string, html: string): string {
	const scriptRegex = /<script\b(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/gi;
	const hashes: string[] = [];
	let match: RegExpExecArray | null;
	while ((match = scriptRegex.exec(html)) !== null) {
		const body = match[1] ?? '';
		if (body.length > 0) {
			const digest = crypto.createHash('sha256').update(body, 'utf8').digest('base64');
			hashes.push(`'sha256-${digest}'`);
		}
	}
	if (hashes.length === 0) {
		return csp;
	}
	return csp
		.split(';')
		.map((part) => {
			const trimmed = part.trim();
			if (trimmed.startsWith('script-src ')) {
				return `${trimmed} ${hashes.join(' ')}`;
			}
			return trimmed;
		})
		.join('; ');
}

function resolveMimeType(filePath: string): string {
	const ext = path.extname(filePath).toLowerCase();
	return MIME_TYPES[ext] ?? 'application/octet-stream';
}

test.describe('Static Dist Production Boot', () => {
	let server: http.Server | null = null;
	let baseUrl = '';

	test.beforeAll(async () => {
		const tauriConf = JSON.parse(fs.readFileSync(TAURI_CONF, 'utf8')) as {
			app?: { security?: { csp?: string } };
		};
		const rawCsp = tauriConf.app?.security?.csp ?? '';
		expect(rawCsp.trim().length, 'Expected CSP in src-tauri/tauri.conf.json').toBeGreaterThan(0);
		expect(rawCsp).not.toContain("script-src 'self' 'unsafe-inline'");

		const indexHtml = fs.existsSync(INDEX_HTML) ? fs.readFileSync(INDEX_HTML, 'utf8') : '';
		const csp = applyTauriInlineScriptHashes(rawCsp, indexHtml);

		server = http.createServer((req, res) => {
			let pathname = '/';
			try {
				pathname = decodeURIComponent(new URL(req.url ?? '/', 'http://127.0.0.1').pathname);
			} catch {
				res.writeHead(400, { 'Content-Security-Policy': csp });
				res.end('Bad Request');
				return;
			}

			const relPath = pathname.replace(/^\/+/, '') || 'index.html';
			const candidate = path.resolve(BUILD_DIR, relPath);
			const relativeToBuild = path.relative(BUILD_DIR, candidate);
			if (relativeToBuild.startsWith('..') || path.isAbsolute(relativeToBuild)) {
				res.writeHead(403, { 'Content-Security-Policy': csp });
				res.end('Forbidden');
				return;
			}

			let targetFile: string | null = null;
			if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) {
				targetFile = candidate;
			} else if (path.extname(candidate) === '' && fs.existsSync(INDEX_HTML)) {
				targetFile = INDEX_HTML;
			}

			if (!targetFile) {
				res.writeHead(404, {
					'Content-Type': 'text/plain; charset=utf-8',
					'Content-Security-Policy': csp
				});
				res.end('Not Found');
				return;
			}

			res.writeHead(200, {
				'Content-Type': resolveMimeType(targetFile),
				'Content-Security-Policy': csp
			});
			fs.createReadStream(targetFile).pipe(res);
		});

		await new Promise<void>((resolve, reject) => {
			server!.once('error', reject);
			server!.listen(0, '127.0.0.1', () => resolve());
		});

		const address = server.address();
		if (!address || typeof address === 'string') {
			throw new Error('Failed to resolve static server port');
		}
		baseUrl = `http://127.0.0.1:${address.port}`;
	});

	test.afterAll(async () => {
		if (!server) return;
		await new Promise<void>((resolve, reject) => {
			server!.close((err) => (err ? reject(err) : resolve()));
		});
		server = null;
	});

	test('build/index.html and build/_app/immutable/chunks/*.js share the exact same __sveltekit_<hash>', () => {
		expect(fs.existsSync(INDEX_HTML), 'Expected build/index.html to exist').toBe(true);
		expect(fs.existsSync(CHUNKS_DIR), 'Expected build/_app/immutable/chunks to exist').toBe(true);

		const indexHtml = fs.readFileSync(INDEX_HTML, 'utf8');
		expect(indexHtml).toContain('<script src="/theme-init.js"></script>');
		const indexHashes = [...new Set(extractSvelteKitHashes(indexHtml))];
		expect(indexHashes.length, 'Expected exactly one __sveltekit_<hash> in build/index.html').toBe(1);
		const indexHash = indexHashes[0]!;
		expect(indexHash.length).toBeGreaterThan('__sveltekit_'.length);

		const chunkFiles = fs
			.readdirSync(CHUNKS_DIR)
			.filter((name) => name.endsWith('.js'))
			.sort();
		expect(chunkFiles.length, 'Expected JS chunk files in build/_app/immutable/chunks').toBeGreaterThan(0);

		const matchedRefs: Array<{ file: string; hash: string }> = [];
		for (const fileName of chunkFiles) {
			const content = fs.readFileSync(path.join(CHUNKS_DIR, fileName), 'utf8');
			for (const hash of extractSvelteKitHashes(content)) {
				matchedRefs.push({ file: fileName, hash });
			}
		}

		expect(
			matchedRefs.length,
			'Expected at least one __sveltekit_<hash> reference in build/_app/immutable/chunks/*.js'
		).toBeGreaterThan(0);

		for (const ref of matchedRefs) {
			expect(
				ref.hash,
				`Chunk ${ref.file} references ${ref.hash}, expected ${indexHash} from build/index.html`
			).toBe(indexHash);
		}
	});

	test('plain static build boots cleanly under Tauri CSP with zero page/console errors', async ({
		page
	}) => {
		const pageErrors: string[] = [];
		const consoleErrors: string[] = [];
		page.on('pageerror', (err) => pageErrors.push(err.message));
		page.on('console', (msg) => {
			if (msg.type() === 'error') {
				consoleErrors.push(msg.text());
			}
		});

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto(`${baseUrl}/`, { waitUntil: 'networkidle' });

		await expect(page.locator('#keel-page-header-slot h1')).toHaveText('Containers');
		await expect(page.locator('aside[aria-label="Primary navigation"]')).toBeVisible();
		const bodyTextLength = await page.evaluate(() => document.body.innerText.trim().length);
		expect(bodyTextLength).toBeGreaterThan(50);

		expect(pageErrors).toEqual([]);
		expect(consoleErrors).toEqual([]);
	});

	test('static build boots cleanly when window.__TAURI_INTERNALS__ rejects with offline error', async ({
		page
	}) => {
		const pageErrors: string[] = [];
		const consoleErrors: string[] = [];
		page.on('pageerror', (err) => pageErrors.push(err.message));
		page.on('console', (msg) => {
			if (msg.type() === 'error') {
				consoleErrors.push(msg.text());
			}
		});

		await page.addInitScript(() => {
			let callbackId = 0;
			let listenerId = 0;
			const invokedCmds: string[] = [];
			(window as unknown as Record<string, unknown>).__keelStubInvokedCmds = invokedCmds;

			(window as unknown as Record<string, unknown>).__TAURI_EVENT_PLUGIN_INTERNALS__ = {
				unregisterListener: () => {}
			};

			(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
				transformCallback: () => ++callbackId,
				unregisterCallback: () => {},
				metadata: {
					currentWindow: { label: 'main' },
					currentWebview: { windowLabel: 'main', label: 'main' }
				},
				invoke: async (cmd: string) => {
					invokedCmds.push(cmd);
					if (cmd === 'plugin:event|listen') {
						return ++listenerId;
					}
					if (cmd === 'plugin:event|unlisten' || cmd.startsWith('plugin:window|')) {
						return null;
					}
					throw {
						code: 'ENGINE_OFFLINE',
						message: 'Docker daemon is offline',
						detail: null
					};
				}
			};
		});

		await page.setViewportSize({ width: 1240, height: 800 });
		await page.goto(`${baseUrl}/`, { waitUntil: 'networkidle' });

		await expect(page.locator('#keel-page-header-slot h1')).toHaveText('Containers');
		await expect(page.locator('aside[aria-label="Primary navigation"]')).toBeVisible();
		const bodyTextLength = await page.evaluate(() => document.body.innerText.trim().length);
		expect(bodyTextLength).toBeGreaterThan(50);

		const invokedCmds = await page.evaluate(
			() => (window as unknown as { __keelStubInvokedCmds?: string[] }).__keelStubInvokedCmds ?? []
		);
		expect(
			invokedCmds.includes('get_telemetry_snapshot') || invokedCmds.includes('list_containers')
		).toBe(true);

		expect(pageErrors).toEqual([]);
		expect(consoleErrors).toEqual([]);
	});
});
