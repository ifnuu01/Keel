import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { chromium } from '@playwright/test';
import pixelmatch from 'pixelmatch';
import { PNG } from 'pngjs';

const ROOT = process.cwd();
const PARITY_DIR = path.resolve(ROOT, 'tickets/_parity');
const STATES_PATH = path.resolve(PARITY_DIR, 'states.json');
const REPORT_PATH = path.resolve(PARITY_DIR, 'REPORT.md');
const VIEWER_PATH = path.resolve(PARITY_DIR, 'index.html');

const DEV_PORT = 4174;
const DEV_ORIGIN = `http://127.0.0.1:${DEV_PORT}`;

const MSEDGE_PATH = 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe';
const CHROME_PATH = 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe';

function resolveChannel() {
	if (process.platform === 'win32') {
		if (fs.existsSync(MSEDGE_PATH)) return 'msedge';
		if (fs.existsSync(CHROME_PATH)) return 'chrome';
	}
	return undefined;
}

async function waitForServer(url, timeoutMs = 45_000) {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		try {
			const res = await fetch(url);
			if (res.ok) return;
		} catch {
			// Still starting
		}
		await new Promise((r) => setTimeout(r, 350));
	}
	throw new Error(`Timed out waiting for dev server at ${url}`);
}

function startDevServer() {
	const proc = spawn(
		'npx',
		['vite', 'dev', '--host', '127.0.0.1', '--port', String(DEV_PORT), '--strictPort'],
		{
			cwd: ROOT,
			shell: process.platform === 'win32',
			stdio: ['ignore', 'pipe', 'pipe']
		}
	);
	proc.stdout?.on('data', () => {});
	proc.stderr?.on('data', () => {});
	return proc;
}

function stopDevServer(proc) {
	if (!proc || proc.killed) return;
	if (process.platform === 'win32' && proc.pid) {
		spawn('taskkill', ['/pid', String(proc.pid), '/f', '/t'], { stdio: 'ignore' });
	} else {
		proc.kill('SIGTERM');
	}
}

function computePngDiff(protoPath, appPath, diffPath) {
	const protoPng = PNG.sync.read(fs.readFileSync(protoPath));
	const appPng = PNG.sync.read(fs.readFileSync(appPath));
	const width = Math.min(protoPng.width, appPng.width);
	const height = Math.min(protoPng.height, appPng.height);

	const crop = (src) => {
		if (src.width === width && src.height === height) return src.data;
		const out = Buffer.alloc(width * height * 4);
		for (let y = 0; y < height; y++) {
			src.data.copy(out, y * width * 4, y * src.width * 4, y * src.width * 4 + width * 4);
		}
		return out;
	};

	const diffPng = new PNG({ width, height });
	const diffPixels = pixelmatch(crop(protoPng), crop(appPng), diffPng.data, width, height, {
		threshold: 0.12
	});
	fs.writeFileSync(diffPath, PNG.sync.write(diffPng));

	const totalPixels = width * height;
	const diffRatio = totalPixels > 0 ? diffPixels / totalPixels : 0;
	return { width, height, diffPixels, totalPixels, diffRatio };
}

async function applyAppSteps(page, steps = []) {
	for (const step of steps) {
		if (step.action === 'wait') {
			await page.waitForTimeout(step.ms ?? 200);
		} else if (step.action === 'pressKey') {
			await page.keyboard.press(step.key);
		} else if (step.action === 'waitForSelector') {
			await page.locator(step.selector).first().waitFor({ state: 'visible', timeout: 5000 });
		} else if (step.action === 'clickSelector') {
			await page.locator(step.selector).first().click({ timeout: 5000 });
		} else if (step.action === 'clickRadio') {
			await page.getByRole('radio', { name: new RegExp(step.name, 'i') }).first().click({ timeout: 5000 });
		} else if (step.action === 'clickButton') {
			const exactBtn = page.getByRole('button', { name: step.name, exact: true }).first();
			if ((await exactBtn.count()) > 0) {
				await exactBtn.click({ timeout: 5000 });
			} else {
				await page.getByRole('button', { name: new RegExp(step.name, 'i') }).first().click({ timeout: 5000 });
			}
		}
	}
}

async function setupProtoState(page, protoUrl, { pageId, theme, sidebar, evalCode }) {
	await page.goto(protoUrl, { waitUntil: 'load' });
	await page.evaluate(
		({ pageId: pId, theme: t, sidebar: s }) => {
			if (typeof setTheme === 'function') setTheme(t);
			if (typeof toggleSidebarCollapse === 'function') toggleSidebarCollapse(s === 'collapsed');
			if (typeof navigate === 'function') navigate(pId);
		},
		{ pageId, theme, sidebar }
	);
	if (evalCode) {
		await page.evaluate((code) => {
			// eslint-disable-next-line no-eval
			eval(code);
		}, evalCode);
	}
	await page.waitForTimeout(160);
}

async function setupAppState(page, appUrl, { theme, sidebar, steps }) {
	await page.addInitScript(
		({ t, s }) => {
			window.localStorage.setItem('keel.theme', t);
			window.localStorage.setItem('keel.sidebar.collapsed', s === 'collapsed' ? '1' : '0');
		},
		{ t: theme, s: sidebar }
	);
	await page.goto(appUrl, { waitUntil: 'networkidle' });
	await page.waitForTimeout(200);
	if (steps && steps.length > 0) {
		await applyAppSteps(page, steps);
		await page.waitForTimeout(180);
	}
}

function renderReportMarkdown(results, generatedAt) {
	const sorted = [...results].sort((a, b) => b.diffRatio - a.diffRatio);
	const matrixCount = sorted.filter((r) => r.category === 'matrix').length;
	const interactiveCount = sorted.filter((r) => r.category === 'interactive').length;
	const avgDiff =
		sorted.length > 0
			? ((sorted.reduce((sum, r) => sum + r.diffRatio, 0) / sorted.length) * 100).toFixed(2)
			: '0.00';

	const lines = [
		'# Keel UI Parity Report (Prototype vs Real App)',
		'',
		`- **Generated at**: ${generatedAt}`,
		`- **Total states compared**: ${sorted.length} (${matrixCount} matrix + ${interactiveCount} interactive)`,
		`- **Mean pixel diff ratio**: ${avgDiff}%`,
		'- **Viewer**: Open `tickets/_parity/index.html` in a browser for side-by-side inspection.',
		'',
		'## States Sorted by Diff Ratio (Descending)',
		'',
		'| Rank | State ID | Category | Diff % | Diff Pixels | Resolution | Notes |',
		'| ---: | --- | --- | ---: | ---: | --- | --- |'
	];

	sorted.forEach((r, idx) => {
		const pct = (r.diffRatio * 100).toFixed(2) + '%';
		const res = r.width && r.height ? `${r.width}x${r.height}` : '-';
		const notes = r.error ? `ERROR: ${r.error.replace(/\|/g, '/')}` : r.label;
		lines.push(
			`| ${idx + 1} | \`${r.id}\` | ${r.category} | ${pct} | ${r.diffPixels} | ${res} | ${notes} |`
		);
	});

	lines.push('');
	return lines.join('\n');
}

function renderViewerHtml(results, generatedAt) {
	const sorted = [...results].sort((a, b) => b.diffRatio - a.diffRatio);
	const payload = JSON.stringify({ generatedAt, results: sorted });

	return `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>Keel UI Parity Viewer</title>
  <style>
    :root { color-scheme: dark; --bg: #0f1115; --panel: #171a21; --border: #272c36; --text: #e6e9ef; --muted: #9aa3b2; --accent: #3b82f6; }
    * { box-sizing: border-box; }
    body { margin: 0; font-family: system-ui, -apple-system, Segoe UI, Roboto, sans-serif; background: var(--bg); color: var(--text); }
    header { position: sticky; top: 0; z-index: 10; background: var(--panel); border-bottom: 1px solid var(--border); padding: 12px 20px; display: flex; flex-wrap: wrap; gap: 12px; align-items: center; justify-content: space-between; }
    h1 { margin: 0; font-size: 16px; }
    .controls { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
    input, select { background: var(--bg); color: var(--text); border: 1px solid var(--border); border-radius: 6px; padding: 6px 10px; font-size: 13px; }
    main { padding: 16px 20px; display: grid; gap: 18px; }
    .card { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 14px; }
    .card-head { display: flex; justify-content: space-between; align-items: center; gap: 12px; margin-bottom: 10px; flex-wrap: wrap; }
    .badge { font-size: 12px; font-weight: 600; padding: 3px 8px; border-radius: 999px; background: #262b36; }
    .badge.high { background: #7f1d1d; color: #fecaca; }
    .badge.mid { background: #78350f; color: #fde68a; }
    .badge.low { background: #14532d; color: #bbf7d0; }
    .grid { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 10px; }
    figure { margin: 0; background: #0b0d11; border: 1px solid var(--border); border-radius: 8px; overflow: hidden; }
    figcaption { font-size: 11px; color: var(--muted); padding: 6px 8px; border-bottom: 1px solid var(--border); }
    img { display: block; width: 100%; height: auto; }
    .muted { color: var(--muted); font-size: 12px; }
    .error { color: #fca5a5; font-size: 12px; margin-top: 6px; }
  </style>
</head>
<body>
  <header>
    <div>
      <h1>Keel UI Parity Viewer — Prototype vs Real App</h1>
      <div class="muted" id="meta"></div>
    </div>
    <div class="controls">
      <input id="search" type="search" placeholder="Filter by state ID or label..." />
      <select id="category">
        <option value="all">All categories</option>
        <option value="matrix">Matrix (8x2x2x2)</option>
        <option value="interactive">Interactive States</option>
      </select>
    </div>
  </header>
  <main id="list"></main>
  <script>
    const DATA = ${payload};
    const listEl = document.getElementById('list');
    const metaEl = document.getElementById('meta');
    const searchEl = document.getElementById('search');
    const catEl = document.getElementById('category');
    metaEl.textContent = 'Generated: ' + DATA.generatedAt + ' · States: ' + DATA.results.length;

    function badgeClass(ratio) {
      if (ratio >= 0.25) return 'high';
      if (ratio >= 0.08) return 'mid';
      return 'low';
    }

    function render() {
      const q = searchEl.value.trim().toLowerCase();
      const cat = catEl.value;
      const filtered = DATA.results.filter(r => {
        if (cat !== 'all' && r.category !== cat) return false;
        if (q && !r.id.toLowerCase().includes(q) && !r.label.toLowerCase().includes(q)) return false;
        return true;
      });
      if (!filtered.length) {
        listEl.innerHTML = '<p class="muted">No parity states match your filter. Run <code>npm run parity:shots</code> to generate screenshots.</p>';
        return;
      }
      listEl.innerHTML = filtered.map(r => {
        const pct = (r.diffRatio * 100).toFixed(2) + '%';
        return '<section class="card">' +
          '<div class="card-head">' +
            '<div><strong>' + r.label + '</strong> <span class="muted">(' + r.id + ')</span></div>' +
            '<span class="badge ' + badgeClass(r.diffRatio) + '">Diff: ' + pct + ' (' + r.diffPixels + ' px)</span>' +
          '</div>' +
          (r.error ? '<div class="error">Error: ' + r.error + '</div>' : '') +
          '<div class="grid">' +
            '<figure><figcaption>Prototype</figcaption><img loading="lazy" src="./' + r.protoFile + '" alt="Prototype ' + r.id + '" /></figure>' +
            '<figure><figcaption>Real App (?mock=1)</figcaption><img loading="lazy" src="./' + r.appFile + '" alt="App ' + r.id + '" /></figure>' +
            '<figure><figcaption>Pixel Diff</figcaption><img loading="lazy" src="./' + r.diffFile + '" alt="Diff ' + r.id + '" /></figure>' +
          '</div>' +
        '</section>';
      }).join('');
    }
    searchEl.addEventListener('input', render);
    catEl.addEventListener('change', render);
    render();
  </script>
</body>
</html>`;
}

async function run() {
	const statesConfig = JSON.parse(fs.readFileSync(STATES_PATH, 'utf8'));
	const protoUrl = pathToFileURL(statesConfig.prototypePath).href;

	const devProc = startDevServer();
	const channel = resolveChannel();
	let browser;

	try {
		await waitForServer(`${DEV_ORIGIN}/containers?mock=1`);
		browser = await chromium.launch({ headless: true, ...(channel ? { channel } : {}) });

		// Warm up Vite dev server dependency pre-bundling before timed matrix captures
		const warmupCtx = await browser.newContext({ viewport: { width: 1240, height: 800 } });
		try {
			const warmupPage = await warmupCtx.newPage();
			await warmupPage.goto(`${DEV_ORIGIN}/containers?mock=1`, {
				waitUntil: 'networkidle',
				timeout: 60_000
			});
		} finally {
			await warmupCtx.close();
		}

		const results = [];

		// 1. Matrix: 8 pages x 2 themes x 2 viewports x 2 sidebars
		for (const pageMeta of statesConfig.matrix.pages) {
			for (const theme of statesConfig.matrix.themes) {
				for (const vp of statesConfig.matrix.viewports) {
					for (const sidebar of statesConfig.matrix.sidebars) {
						const id = `${pageMeta.id}__${theme}__${vp.label}__${sidebar}`;
						const protoFile = `${id}__proto.png`;
						const appFile = `${id}__app.png`;
						const diffFile = `${id}__diff.png`;
						const protoPath = path.join(PARITY_DIR, protoFile);
						const appPath = path.join(PARITY_DIR, appFile);
						const diffPath = path.join(PARITY_DIR, diffFile);

						const ctx = await browser.newContext({ viewport: { width: vp.width, height: vp.height } });
						try {
							const pPage = await ctx.newPage();
							await setupProtoState(pPage, protoUrl, {
								pageId: pageMeta.protoPage,
								theme,
								sidebar
							});
							await pPage.screenshot({ path: protoPath, fullPage: false });

							const aPage = await ctx.newPage();
							await setupAppState(aPage, `${DEV_ORIGIN}${pageMeta.appRoute}`, {
								theme,
								sidebar
							});
							await aPage.screenshot({ path: appPath, fullPage: false });

							const diff = computePngDiff(protoPath, appPath, diffPath);
							results.push({
								id,
								category: 'matrix',
								label: `${pageMeta.id} · ${theme} · ${vp.label} · ${sidebar}`,
								protoFile,
								appFile,
								diffFile,
								...diff,
								error: null
							});
							console.log(`[matrix] ${id} -> ${(diff.diffRatio * 100).toFixed(2)}%`);
						} catch (err) {
							results.push({
								id,
								category: 'matrix',
								label: `${pageMeta.id} · ${theme} · ${vp.label} · ${sidebar}`,
								protoFile,
								appFile,
								diffFile,
								width: vp.width,
								height: vp.height,
								diffPixels: 0,
								totalPixels: vp.width * vp.height,
								diffRatio: 0,
								error: String(err instanceof Error ? err.message : err)
							});
							console.warn(`[matrix] ${id} ERROR:`, err);
						} finally {
							await ctx.close();
						}
					}
				}
			}
		}

		// 2. Interactive States
		for (const item of statesConfig.interactiveStates) {
			const protoFile = `${item.id}__proto.png`;
			const appFile = `${item.id}__app.png`;
			const diffFile = `${item.id}__diff.png`;
			const protoPath = path.join(PARITY_DIR, protoFile);
			const appPath = path.join(PARITY_DIR, appFile);
			const diffPath = path.join(PARITY_DIR, diffFile);

			const ctx = await browser.newContext({ viewport: { width: 1240, height: 800 } });
			try {
				const pPage = await ctx.newPage();
				await setupProtoState(pPage, protoUrl, {
					pageId: item.protoPage,
					theme: 'light',
					sidebar: 'expanded',
					evalCode: item.protoEval
				});
				await pPage.screenshot({ path: protoPath, fullPage: false });

				const aPage = await ctx.newPage();
				await setupAppState(aPage, `${DEV_ORIGIN}${item.appRoute}`, {
					theme: 'light',
					sidebar: 'expanded',
					steps: item.appSteps
				});
				await aPage.screenshot({ path: appPath, fullPage: false });

				const diff = computePngDiff(protoPath, appPath, diffPath);
				results.push({
					id: item.id,
					category: 'interactive',
					label: item.label,
					protoFile,
					appFile,
					diffFile,
					...diff,
					error: null
				});
				console.log(`[interactive] ${item.id} -> ${(diff.diffRatio * 100).toFixed(2)}%`);
			} catch (err) {
				results.push({
					id: item.id,
					category: 'interactive',
					label: item.label,
					protoFile,
					appFile,
					diffFile,
					width: 1240,
					height: 800,
					diffPixels: 0,
					totalPixels: 1240 * 800,
					diffRatio: 0,
					error: String(err instanceof Error ? err.message : err)
				});
				console.warn(`[interactive] ${item.id} ERROR:`, err);
			} finally {
				await ctx.close();
			}
		}

		const generatedAt = new Date().toISOString();
		fs.writeFileSync(REPORT_PATH, renderReportMarkdown(results, generatedAt), 'utf8');
		fs.writeFileSync(VIEWER_PATH, renderViewerHtml(results, generatedAt), 'utf8');
		console.log(`Parity run complete: ${results.length} states written to ${REPORT_PATH}`);
	} finally {
		if (browser) await browser.close();
		stopDevServer(devProc);
	}
}

run().catch((err) => {
	console.error(err);
	process.exitCode = 1;
});
