(() => {
	const THEME_KEY = 'keel-site-theme';
	const root = document.documentElement;

	const NAV_GROUPS = [
		{
			title: 'Getting Started',
			pages: ['introduction', 'installation', 'quick-start']
		},
		{
			title: 'Architecture & Runtime',
			pages: ['architecture', 'memory-disk']
		},
		{
			title: 'Containers & Diagnostics',
			pages: ['containers', 'terminal-logs', 'images-volumes', 'dev-radar']
		},
		{
			title: 'Database Studio',
			pages: ['databases', 'sql-databases', 'mongodb-redis']
		},
		{
			title: 'Reference & Troubleshooting',
			pages: ['settings-cli', 'troubleshooting']
		}
	];

	const CHART_FOOTPRINT = `
		<div class="docs-chart-card">
			<div class="docs-chart-title">Resource footprint comparison on Windows 10/11</div>
			<svg viewBox="0 0 640 165" width="100%" role="img" aria-label="Bar chart comparing idle memory and setup installer size between Keel and Docker Desktop">
				<text x="0" y="20" fill="currentColor" font-size="12" font-weight="600">Idle desktop app RAM (MB)</text>
				<text x="0" y="45" fill="currentColor" opacity="0.72" font-size="11.5">Keel (~45 MB)</text>
				<rect x="195" y="33" width="24" height="14" rx="7" fill="currentColor" />
				<text x="0" y="70" fill="currentColor" opacity="0.72" font-size="11.5">Docker Desktop (~900 MB+)</text>
				<rect x="195" y="58" width="430" height="14" rx="7" fill="currentColor" opacity="0.22" />

				<text x="0" y="106" fill="currentColor" font-size="12" font-weight="600">Windows setup installer size (MB)</text>
				<text x="0" y="131" fill="currentColor" opacity="0.72" font-size="11.5">Keel Setup (4.97 MB)</text>
				<rect x="195" y="119" width="16" height="14" rx="7" fill="currentColor" />
				<text x="0" y="156" fill="currentColor" opacity="0.72" font-size="11.5">Docker Desktop (~500 MB+)</text>
				<rect x="195" y="144" width="340" height="14" rx="7" fill="currentColor" opacity="0.22" />
			</svg>
			<div class="docs-chart-sub">Keel uses WebView2 directly instead of bundling a separate Electron Chromium process.</div>
		</div>
	`;

	const CHART_ARCHITECTURE = `
		<div class="docs-chart-card">
			<div class="docs-chart-title">Keel Windows execution &amp; isolation layers</div>
			<svg viewBox="0 0 680 185" width="100%" role="img" aria-label="Diagram showing Windows Host connecting to Keel Host Bridge and Isolated Alpine WSL2">
				<rect x="10" y="20" width="185" height="140" rx="10" fill="none" stroke="currentColor" stroke-opacity="0.24" />
				<text x="26" y="46" fill="currentColor" font-size="12.5" font-weight="700">1. Windows Host</text>
				<text x="26" y="72" fill="currentColor" opacity="0.75" font-size="11.5">PowerShell / CMD CLI</text>
				<text x="26" y="96" fill="currentColor" opacity="0.75" font-size="11.5">Local Apps &amp; IDEs</text>
				<text x="26" y="120" fill="currentColor" opacity="0.75" font-size="11.5">Windows Filesystem</text>

				<path d="M 195 90 L 245 90" stroke="currentColor" stroke-width="1.6" />
				<rect x="245" y="20" width="190" height="140" rx="10" fill="none" stroke="currentColor" stroke-opacity="0.45" />
				<text x="261" y="46" fill="currentColor" font-size="12.5" font-weight="700">2. Keel Runtime</text>
				<text x="261" y="72" fill="currentColor" opacity="0.75" font-size="11.5">//./pipe/docker_engine</text>
				<text x="261" y="96" fill="currentColor" opacity="0.75" font-size="11.5">Host &amp; WSL Port Bridge</text>
				<text x="261" y="120" fill="currentColor" opacity="0.75" font-size="11.5">.wslconfig + Idle Sleep</text>

				<path d="M 435 90 L 485 90" stroke="currentColor" stroke-width="1.6" />
				<rect x="485" y="20" width="185" height="140" rx="10" fill="none" stroke="currentColor" stroke-opacity="0.24" />
				<text x="501" y="46" fill="currentColor" font-size="12.5" font-weight="700">3. Alpine (keel-wsl)</text>
				<text x="501" y="72" fill="currentColor" opacity="0.75" font-size="11.5">Isolated Linux Distro</text>
				<text x="501" y="96" fill="currentColor" opacity="0.75" font-size="11.5">Docker Engine (dockerd)</text>
				<text x="501" y="120" fill="currentColor" opacity="0.75" font-size="11.5">Containers &amp; VHDX Disk</text>
			</svg>
		</div>
	`;

	const CHART_MEMORY = `
		<div class="docs-chart-card">
			<div class="docs-chart-title">Hardware-tiered .wslconfig RAM allocation presets</div>
			<svg viewBox="0 0 640 130" width="100%" role="img" aria-label="Chart of default WSL2 memory cap presets relative to host RAM">
				<text x="0" y="26" fill="currentColor" font-size="11.5">8 GB Host RAM</text>
				<rect x="135" y="15" width="110" height="14" rx="7" fill="currentColor" />
				<text x="255" y="26" fill="currentColor" opacity="0.75" font-size="11.5">2 GB WSL cap</text>

				<text x="0" y="64" fill="currentColor" font-size="11.5">16 GB Host RAM</text>
				<rect x="135" y="53" width="220" height="14" rx="7" fill="currentColor" />
				<text x="365" y="64" fill="currentColor" opacity="0.75" font-size="11.5">4 GB WSL cap</text>

				<text x="0" y="102" fill="currentColor" font-size="11.5">32 GB+ Host RAM</text>
				<rect x="135" y="91" width="350" height="14" rx="7" fill="currentColor" />
				<text x="495" y="102" fill="currentColor" opacity="0.75" font-size="11.5">6 - 8 GB WSL cap</text>
			</svg>
			<div class="docs-chart-sub">Paired with autoMemoryReclaim=gradual so unused pages return to Windows when containers stop.</div>
		</div>
	`;

	function shot(name, alt, caption) {
		return `
			<figure class="docs-shot-card">
				<img
					src="./assets/${name}-light.png"
					data-src-light="./assets/${name}-light.png"
					data-src-dark="./assets/${name}-dark.png"
					alt="${alt}"
				/>
				<figcaption class="docs-shot-cap">${caption}</figcaption>
			</figure>
		`;
	}

	const PAGES = {
		introduction: {
			group: 'Getting Started',
			title: 'Introduction',
			lead: 'Keel is a lightweight container and database workbench built specifically for Windows 10 and Windows 11.',
			html: `
				<h2 id="what-is-keel">What is Keel?</h2>
				<p>Keel runs Docker workloads inside an isolated Alpine Linux WSL2 distribution named <code>keel-wsl</code>, exposes the standard Windows Named Pipe for Docker CLI compatibility, and bundles everyday developer diagnostics alongside a multi-engine database client.</p>
				<ul>
					<li><strong>Isolated container runtime:</strong> Existing Ubuntu or Debian WSL distributions stay untouched.</li>
					<li><strong>Standard CLI workflow:</strong> Keep using <code>docker</code> and <code>docker compose</code> in PowerShell or CMD.</li>
					<li><strong>Dev Radar &amp; Logs:</strong> Detect host vs container port collisions and inspect bounded container logs with low memory overhead.</li>
					<li><strong>Built-in Database Studio:</strong> Connect automatically to running database containers or manual connections.</li>
				</ul>
				${CHART_FOOTPRINT}
				<h2 id="how-docs-organized">How these docs are organized</h2>
				<p>Use the left sidebar or press <code>Ctrl K</code> anywhere to jump between installation guides, runtime internals, container workflows, and database studio references.</p>
			`
		},
		installation: {
			group: 'Getting Started',
			title: 'Installation',
			lead: 'Download the Windows installer that suits your setup and complete the first-run runtime check.',
			html: `
				<h2 id="system-requirements">System requirements</h2>
				<ul>
					<li>Windows 10 (version 2004+) or Windows 11 (64-bit x64).</li>
					<li>Hardware virtualization enabled in BIOS/UEFI with WSL2 support.</li>
					<li>Microsoft Edge WebView2 Runtime (pre-installed on Windows 11 and modern Windows 10).</li>
				</ul>
				<h2 id="installer-formats">Installer formats (v0.1.0)</h2>
				<div class="docs-table-wrap">
					<table class="docs-table">
						<thead>
							<tr><th>Package</th><th>Size</th><th>Recommended for</th></tr>
						</thead>
						<tbody>
							<tr><td><code>Keel_0.1.0_x64-setup.exe</code></td><td>4.97 MB</td><td>Fast per-user Windows installation</td></tr>
							<tr><td><code>Keel_0.1.0_x64_en-US.msi</code></td><td>7.18 MB</td><td>Managed enterprise or MSI deployments</td></tr>
							<tr><td><code>keel.exe</code></td><td>13.4 MB</td><td>Portable direct execution without installer</td></tr>
						</tbody>
					</table>
				</div>
				<h2 id="onboarding-wizard">First-run Onboarding Wizard</h2>
				<p>When launching Keel for the first time, the Onboarding Wizard checks WSL2 availability, configures the <code>keel-wsl</code> Alpine runtime, and enables the Windows CLI shim automatically.</p>
			`
		},
		'quick-start': {
			group: 'Getting Started',
			title: 'Quick Start',
			lead: 'Verify your Docker CLI bridge and launch your first local container in under two minutes.',
			html: `
				<h2 id="verify-cli">1. Verify the Docker CLI bridge</h2>
				<p>Open Windows Terminal, PowerShell, or CMD and verify that <code>docker</code> communicates cleanly through Keel:</p>
				<pre data-code-lang="powershell"><code>docker version
docker ps</code></pre>
				<h2 id="run-sample-stack">2. Launch a database container</h2>
				<p>Start a local PostgreSQL or MongoDB container as usual. Keel displays the container live in the <strong>Containers</strong> view and surfaces the database inside <strong>Databases</strong> automatically:</p>
				<pre data-code-lang="powershell"><code>docker run -d --name keel-mongo -p 27017:27017 mongo:7</code></pre>
				<div class="docs-callout"><strong>Tip:</strong> If port <code>5432</code> or <code>27017</code> is already occupied by a Windows process, open <strong>Dev Radar</strong> to inspect the peer process and remap cleanly.</div>
			`
		},
		architecture: {
			group: 'Architecture & Runtime',
			title: 'How Keel Works on Windows',
			lead: 'Understand how Keel bridges Windows developer tools to an isolated Alpine WSL2 engine.',
			html: `
				<h2 id="execution-layers">Execution layers</h2>
				<p>Keel avoids modifying your primary WSL development environment. Instead, all Docker daemon workloads run inside a dedicated headless Alpine Linux distribution (<code>keel-wsl</code>).</p>
				${CHART_ARCHITECTURE}
				<h2 id="named-pipe-bridge">Windows Named Pipe bridge</h2>
				<p>CLI tools such as <code>docker</code> and <code>docker compose</code> expect a Windows Named Pipe at <code>//./pipe/docker_engine</code>. Keel listens on that pipe on the Windows host and streams requests directly into <code>dockerd</code> inside <code>keel-wsl</code>.</p>
				<h2 id="localhost-forwarding">Localhost port &amp; filesystem access</h2>
				<p>Published container ports bind cleanly on <code>127.0.0.1</code> so Windows browsers, Node/Rust/Go backends, and GUI clients connect with zero manual IP configuration.</p>
			`
		},
		'memory-disk': {
			group: 'Architecture & Runtime',
			title: 'Memory, Idle Sleep & VHDX',
			lead: 'Control how much RAM and disk space your WSL2 container engine uses.',
			html: `
				<h2 id="wslconfig-presets">Hardware-tiered .wslconfig limits</h2>
				<p>Unmanaged WSL2 distributions can claim up to 50% of host RAM by default. In <strong>Settings</strong>, Keel calculates recommended memory caps (<code>2 GB</code>, <code>4 GB</code>, <code>6 GB</code>, or <code>8 GB</code>) based on your machine RAM and configures <code>autoMemoryReclaim=gradual</code> so idle Linux pages return to Windows.</p>
				${CHART_MEMORY}
				<h2 id="idle-sleep">Automatic Idle Sleep</h2>
				<p>Configure an idle grace window (such as <code>10</code>, <code>30</code>, or <code>60</code> minutes). When zero containers are running across the configured interval, Keel gracefully shuts down <code>keel-wsl</code> so background VM memory drops to zero until needed again.</p>
				<h2 id="vhdx-compact">One-click VHDX compaction</h2>
				<p>After removing large images or build caches, WSL virtual disks (<code>ext4.vhdx</code>) do not always shrink automatically on Windows. Trigger <strong>Compact VHDX</strong> in Settings to reclaim unused virtual disk blocks back to NTFS.</p>
			`
		},
		containers: {
			group: 'Containers & Diagnostics',
			title: 'Containers & Compose',
			lead: 'Manage standalone containers and Compose stacks with clean lifecycle actions.',
			html: `
				<h2 id="container-list">Grouped views &amp; bulk actions</h2>
				<p>Containers are grouped automatically by Docker Compose project or shown under <strong>Standalone</strong>. Hover any row for quick actions (Restart, Logs, Terminal) or select multiple rows for bulk Start, Stop, or Remove operations.</p>
				${shot('containers', 'Keel Containers view listing running containers in clean layout', 'Containers view showing Compose grouping, live port badges, and status telemetry.')}
				<h2 id="compose-edit">Compose Up &amp; Edit-Recreate</h2>
				<p>Use <strong>Compose Up</strong> to launch stacks from a <code>docker-compose.yml</code> directory, or inspect a running container to edit environment variables, port bindings, and recreate the instance safely.</p>
			`
		},
		'terminal-logs': {
			group: 'Containers & Diagnostics',
			title: 'Terminal (PTY) & Bounded Logs',
			lead: 'Attach an interactive container shell or inspect noisy log streams without UI lag.',
			html: `
				<h2 id="pty-terminal">Interactive PTY terminal</h2>
				<p>Click the inline Terminal icon on any running container to launch an attached PTY session with support for <code>sh</code> and <code>bash</code>, resize synchronization, copy, and clear actions.</p>
				<h2 id="bounded-logs">1,000-line ring buffer logs</h2>
				<p>Heavy log bursts (such as 100k+ rapid database or build lines) are throttled into 50ms UI ticks and stored in a bounded <strong>1,000-line ring buffer</strong> so the window stays responsive. MongoDB structured JSON logs (<code>"s":"I"|"W"|"E"|"F"</code>) are parsed automatically into Info, Warn, and Error severity filters.</p>
				${shot('logs', 'Keel bounded log viewer displaying filtered MongoDB logs', 'Bounded log viewer with severity tabs, text filter, Follow mode, and Copy.')}
			`
		},
		'images-volumes': {
			group: 'Containers & Diagnostics',
			title: 'Images, Volumes, Builds & Networks',
			lead: 'Inspect local artifacts, prune unused layers, and manage registry logins.',
			html: `
				<h2 id="images-builds">Images &amp; Builds</h2>
				<p>Pull images by tag, push images to configured registries using stored Registry Profiles, build directly from a Dockerfile context, and clean up dangling build cache layers.</p>
				<h2 id="volumes-networks">Volumes &amp; Networks</h2>
				<p>Inspect persistent Docker volumes and bridge/custom networks alongside container attachment details and safe prune actions.</p>
			`
		},
		'dev-radar': {
			group: 'Containers & Diagnostics',
			title: 'Dev Radar & Port Conflicts',
			lead: 'See every listening socket across Windows, WSL2, and Docker in one place.',
			html: `
				<h2 id="unified-scanner">Cross-boundary socket scanner</h2>
				<p>Port conflicts on Windows often happen silently when a local Windows process and a Docker container both target the same port (such as <code>:5433</code> or <code>:3000</code>). Dev Radar scans Windows PIDs, WSL2 listeners, and Docker port bindings together and deduplicates them clearly.</p>
				${shot('dev-radar', 'Keel Dev Radar showing Windows vs Docker port conflict on :5433', 'Dev Radar highlighting a :5433 conflict between Docker container neon and Windows process vite-proxy.')}
				<h2 id="one-click-remap">One-click port remap</h2>
				<p>When a conflict is detected, Dev Radar identifies the colliding peer process and suggests an available port so you can remap the container binding without digging through <code>netstat</code>.</p>
			`
		},
		databases: {
			group: 'Database Studio',
			title: 'Overview & Auto-Discovery',
			lead: 'Inspect tables, collections, and keys across local databases with zero separate GUI setup.',
			html: `
				<h2 id="auto-discovery">Zero-config container discovery</h2>
				<p>Whenever supported database containers start (PostgreSQL, MySQL, MariaDB, SQLite, Turso/libSQL, MongoDB, or Redis), Keel detects them automatically, checks container health/ports, and prepares connection pools with instant database switching.</p>
				${shot('databases', 'Keel Database Studio inspecting MongoDB store_db.products JSON documents', 'Database Studio rendering structured MongoDB JSON document cards alongside collection navigation.')}
			`
		},
		'sql-databases': {
			group: 'Database Studio',
			title: 'SQL Databases',
			lead: 'Run queries, browse schemas, and import data across PostgreSQL, MySQL, MariaDB, SQLite, and Turso.',
			html: `
				<h2 id="supported-sql">Supported SQL engines</h2>
				<p>Keel natively connects via async drivers to <strong>PostgreSQL</strong>, <strong>MySQL</strong>, <strong>MariaDB</strong>, local <strong>SQLite</strong> files, and <strong>Turso / libSQL</strong> (Hrana v2).</p>
				<ul>
					<li><strong>Schema Inspector &amp; Table Browser:</strong> View columns, types, primary keys, and paginated table rows.</li>
					<li><strong>Multi-tab Query Console:</strong> Write SQL with schema-aware autocomplete, query history, saved snippets, and EXPLAIN plan inspection.</li>
					<li><strong>DDL &amp; Bulk Import:</strong> Create databases/tables and stream CSV or SQL dumps cleanly.</li>
				</ul>
			`
		},
		'mongodb-redis': {
			group: 'Database Studio',
			title: 'MongoDB & Redis',
			lead: 'Explore documents with hybrid mongosh syntax and inspect Redis keys across db0 through db15.',
			html: `
				<h2 id="mongodb-hybrid">MongoDB hybrid console &amp; JSON cards</h2>
				<p>Browse MongoDB collections in structured JSON cards by default, or switch to the Query Console to execute familiar <code>mongosh</code> expressions:</p>
				<pre data-code-lang="javascript"><code>db.products.find({ category: "software" }).limit(25)</code></pre>
				<p>For local Docker MongoDB and Redis containers, Keel uses local-first plaintext probing so connections establish reliably without TLS handshake stalls.</p>
				<h2 id="redis-scanner">Redis key scanner (db0 - db15)</h2>
				<p>Switch Redis logical databases (<code>0</code> through <code>15</code>) cleanly, scan keys without blocking, and inspect string, hash, list, set, and zset previews alongside TTL state.</p>
			`
		},
		'settings-cli': {
			group: 'Reference & Troubleshooting',
			title: 'Settings & CLI Shim',
			lead: 'Configure WSL2 memory presets, Docker CLI shim integration, and registry credentials.',
			html: `
				<h2 id="cli-shim">Docker CLI shim</h2>
				<p>Keel exposes Docker API requests over Windows Named Pipe (<code>//./pipe/docker_engine</code>) so existing scripts, IDE integrations, and terminal commands require zero flags or socket overrides.</p>
				<h2 id="registry-profiles">Registry profiles</h2>
				<p>Authenticate to Docker Hub, GitHub Container Registry (<code>ghcr.io</code>), or private registries via Settings to authorize image pulls and pushes securely.</p>
			`
		},
		troubleshooting: {
			group: 'Reference & Troubleshooting',
			title: 'Troubleshooting',
			lead: 'Common solutions for WSL2 initialization, virtualization checks, and port collisions.',
			html: `
				<h2 id="wsl2-prereqs">WSL2 or virtualization not detected</h2>
				<p>Ensure Windows Subsystem for Linux and Virtual Machine Platform features are installed, then reboot and re-run the check:</p>
				<pre data-code-lang="powershell"><code>wsl --status
wsl --set-default-version 2</code></pre>
				<h2 id="port-already-in-use">Port already allocated errors</h2>
				<p>If container creation fails with a port binding error, open <strong>Dev Radar</strong> in Keel to see whether a Windows host process or another WSL listener holds the socket, then remap the container host port.</p>
				<h2 id="disk-space-reclaim">Reclaiming disk space after deleting images</h2>
				<p>After removing unused images or build caches, open <strong>Settings</strong> and click <strong>Compact VHDX</strong> to shrink <code>keel-wsl</code> virtual storage back to NTFS.</p>
			`
		}
	};

	const ALL_ORDER = NAV_GROUPS.flatMap((g) => g.pages);

	function getTheme() {
		try {
			const saved = localStorage.getItem(THEME_KEY);
			if (saved === 'light' || saved === 'dark') return saved;
		} catch {}
		return window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
	}

	function applyTheme(theme) {
		const isDark = theme === 'dark';
		root.classList.toggle('dark', isDark);
		root.dataset.theme = theme;
		document.querySelectorAll('[data-theme-toggle]').forEach((btn) => {
			btn.setAttribute('aria-pressed', String(isDark));
			btn.setAttribute('title', isDark ? 'Switch to Light mode' : 'Switch to Dark mode');
			const sun = btn.querySelector('[data-icon-sun]');
			const moon = btn.querySelector('[data-icon-moon]');
			if (sun && moon) {
				sun.style.display = isDark ? 'block' : 'none';
				moon.style.display = isDark ? 'none' : 'block';
			}
		});
		syncImagesForTheme(isDark);
	}

	function syncImagesForTheme(isDark = root.classList.contains('dark')) {
		document.querySelectorAll('img[data-src-light][data-src-dark]').forEach((img) => {
			const nextSrc = isDark ? img.getAttribute('data-src-dark') : img.getAttribute('data-src-light');
			if (nextSrc && img.getAttribute('src') !== nextSrc) {
				img.setAttribute('src', nextSrc);
			}
		});
	}

	applyTheme(root.classList.contains('dark') ? 'dark' : getTheme());

	document.querySelectorAll('[data-theme-toggle]').forEach((btn) => {
		btn.addEventListener('click', () => {
			const next = root.classList.contains('dark') ? 'light' : 'dark';
			try {
				localStorage.setItem(THEME_KEY, next);
			} catch {}
			applyTheme(next);
		});
	});

	// Build Left Sidebar Nav
	const navContainer = document.querySelector('[data-docs-nav]');
	if (navContainer) {
		navContainer.innerHTML = NAV_GROUPS.map(
			(grp) => `
			<div class="docs-group" data-docs-group>
				<button type="button" class="docs-group-btn" aria-expanded="true">
					<span>${grp.title}</span>
					<svg class="docs-group-chevron" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
						<polyline points="6 9 12 15 18 9" />
					</svg>
				</button>
				<ul class="docs-group-list">
					${grp.pages
						.map((slug) => {
							const p = PAGES[slug];
							return `<li><a class="docs-nav-link" href="#${slug}" data-doc-slug="${slug}">${p.title}</a></li>`;
						})
						.join('')}
				</ul>
			</div>
		`
		).join('');

		navContainer.querySelectorAll('.docs-group-btn').forEach((btn) => {
			btn.addEventListener('click', () => {
				const groupEl = btn.closest('[data-docs-group]');
				if (!groupEl) return;
				const collapsed = groupEl.classList.toggle('is-collapsed');
				btn.setAttribute('aria-expanded', String(!collapsed));
			});
		});
	}

	const breadcrumbEl = document.querySelector('[data-docs-breadcrumb]');
	const articleEl = document.querySelector('[data-docs-article]');
	const pagerEl = document.querySelector('[data-docs-pager]');
	const tocEl = document.querySelector('[data-docs-toc]');
	const sidebarEl = document.querySelector('[data-docs-sidebar]');
	const backdropEl = document.querySelector('[data-docs-backdrop]');
	const mobileBtn = document.querySelector('[data-docs-mobile-nav-btn]');

	function closeMobileSidebar() {
		if (!sidebarEl || !backdropEl || !mobileBtn) return;
		sidebarEl.classList.remove('is-open');
		backdropEl.classList.remove('is-open');
		mobileBtn.setAttribute('aria-expanded', 'false');
	}

	if (mobileBtn && sidebarEl && backdropEl) {
		mobileBtn.addEventListener('click', () => {
			const open = sidebarEl.classList.toggle('is-open');
			backdropEl.classList.toggle('is-open', open);
			mobileBtn.setAttribute('aria-expanded', String(open));
		});
		backdropEl.addEventListener('click', closeMobileSidebar);
	}

	let currentSlug = 'introduction';

	function renderPage(slug, { pushHash = false, scrollTop = true } = {}) {
		const targetSlug = PAGES[slug] ? slug : 'introduction';
		currentSlug = targetSlug;
		const page = PAGES[targetSlug];

		if (pushHash && window.location.hash !== `#${targetSlug}`) {
			history.pushState(null, '', `#${targetSlug}`);
		}

		document.title = `${page.title} - Keel Docs`;
		if (breadcrumbEl) breadcrumbEl.textContent = page.group;

		// Enhance code blocks with copy button wrapper
		const idx = ALL_ORDER.indexOf(targetSlug);
		const nextSlug = idx >= 0 && idx < ALL_ORDER.length - 1 ? ALL_ORDER[idx + 1] : null;
		const prevSlug = idx > 0 ? ALL_ORDER[idx - 1] : null;

		const nextCardHtml = nextSlug
			? `
			<a class="docs-next-card" href="#${nextSlug}" data-doc-slug="${nextSlug}">
				<div>
					<div class="docs-next-title">Next: ${PAGES[nextSlug].title}</div>
					<div class="docs-next-desc">${PAGES[nextSlug].lead}</div>
				</div>
				<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
					<polyline points="9 18 15 12 9 6" />
				</svg>
			</a>
		`
			: '';

		if (articleEl) {
			articleEl.innerHTML = `<h1>${page.title}</h1><p class="docs-lead">${page.lead}</p>${page.html}${nextCardHtml}`;

			articleEl.querySelectorAll('pre').forEach((pre) => {
				const lang = pre.getAttribute('data-code-lang') || 'code';
				const rawText = pre.textContent || '';
				const wrap = document.createElement('div');
				wrap.className = 'docs-pre-wrap';
				wrap.innerHTML = `<div class="docs-pre-head"><span>${lang}</span><button type="button" class="docs-copy-code">Copy</button></div>`;
				pre.parentNode.insertBefore(wrap, pre);
				wrap.appendChild(pre);

				const copyBtn = wrap.querySelector('.docs-copy-code');
				copyBtn.addEventListener('click', () => {
					if (navigator.clipboard && navigator.clipboard.writeText) {
						navigator.clipboard.writeText(rawText.trim()).catch(() => {});
					}
					copyBtn.textContent = 'Copied';
					setTimeout(() => {
						copyBtn.textContent = 'Copy';
					}, 1400);
				});
			});

			syncImagesForTheme();
		}

		// Update Pager
		if (pagerEl) {
			pagerEl.innerHTML = `
				${
					prevSlug
						? `<a class="docs-pager-link" href="#${prevSlug}" data-doc-slug="${prevSlug}">
								<span class="docs-pager-dir">Previous</span>
								<span class="docs-pager-name">${PAGES[prevSlug].title}</span>
							</a>`
						: '<span></span>'
				}
				${
					nextSlug
						? `<a class="docs-pager-link is-next" href="#${nextSlug}" data-doc-slug="${nextSlug}">
								<span class="docs-pager-dir">Next</span>
								<span class="docs-pager-name">${PAGES[nextSlug].title}</span>
							</a>`
						: ''
				}
			`;
		}

		// Sync sidebar active state
		document.querySelectorAll('[data-docs-nav] .docs-nav-link').forEach((a) => {
			const match = a.getAttribute('data-doc-slug') === targetSlug;
			a.classList.toggle('is-active', match);
			if (match) {
				const grp = a.closest('[data-docs-group]');
				if (grp) {
					grp.classList.remove('is-collapsed');
					grp.querySelector('.docs-group-btn')?.setAttribute('aria-expanded', 'true');
				}
			}
		});

		// Build right "On this page" TOC
		if (tocEl && articleEl) {
			const headings = Array.from(articleEl.querySelectorAll('h2[id]'));
			tocEl.innerHTML = headings
				.map(
					(h, i) =>
						`<a class="docs-toc-link${i === 0 ? ' is-active' : ''}" href="#${h.id}" data-toc-id="${h.id}">${h.textContent}</a>`
				)
				.join('');
			tocEl.querySelectorAll('a[data-toc-id]').forEach((link) => {
				link.addEventListener('click', (e) => {
					e.preventDefault();
					const id = link.getAttribute('data-toc-id');
					const target = id ? document.getElementById(id) : null;
					if (target) target.scrollIntoView({ behavior: 'smooth' });
				});
			});
		}

		closeMobileSidebar();
		if (scrollTop) window.scrollTo({ top: 0, behavior: 'auto' });
	}

	// Copy Page Markdown Action
	const copyPageBtn = document.querySelector('[data-copy-page]');
	const copyPageLabel = document.querySelector('[data-copy-page-label]');
	if (copyPageBtn && copyPageLabel) {
		copyPageBtn.addEventListener('click', () => {
			const page = PAGES[currentSlug];
			const tmp = document.createElement('div');
			tmp.innerHTML = page.html;
			const plain = `# ${page.title}\n\n${page.lead}\n\n${tmp.textContent.replace(/\s+\n/g, '\n').trim()}`;
			if (navigator.clipboard && navigator.clipboard.writeText) {
				navigator.clipboard.writeText(plain).catch(() => {});
			}
			copyPageLabel.textContent = 'Copied';
			setTimeout(() => {
				copyPageLabel.textContent = 'Copy page';
			}, 1500);
		});
	}

	// Delegate doc link navigation
	document.addEventListener('click', (e) => {
		const link = e.target.closest('a[data-doc-slug]');
		if (!link) return;
		e.preventDefault();
		const slug = link.getAttribute('data-doc-slug');
		if (slug) renderPage(slug, { pushHash: true, scrollTop: true });
	});

	// Dynamic TOC scrollspy
	window.addEventListener(
		'scroll',
		() => {
			if (!articleEl || !tocEl) return;
			const headings = Array.from(articleEl.querySelectorAll('h2[id]'));
			if (headings.length === 0) return;
			let activeId = headings[0].id;
			for (const h of headings) {
				if (h.getBoundingClientRect().top <= 120) {
					activeId = h.id;
				}
			}
			tocEl.querySelectorAll('a[data-toc-id]').forEach((a) => {
				a.classList.toggle('is-active', a.getAttribute('data-toc-id') === activeId);
			});
		},
		{ passive: true }
	);

	// Client-side Search Index & Modal (Ctrl+K)
	const SEARCH_INDEX = ALL_ORDER.map((slug) => {
		const p = PAGES[slug];
		const tmp = document.createElement('div');
		tmp.innerHTML = p.html;
		const plain = `${p.title} ${p.lead} ${tmp.textContent}`.replace(/\s+/g, ' ').trim();
		return {
			slug,
			group: p.group,
			title: p.title,
			lead: p.lead,
			plain,
			lower: plain.toLowerCase(),
			titleLower: p.title.toLowerCase(),
			leadLower: p.lead.toLowerCase(),
		};
	});

	const searchModal = document.querySelector('[data-search-modal]');
	const searchInput = document.querySelector('[data-search-input]');
	const searchResults = document.querySelector('[data-search-results]');
	let activeMatches = [];
	let selectedIdx = 0;

	function renderSearchResults(query) {
		if (!searchResults) return;
		const q = query.trim().toLowerCase();
		activeMatches = q
			? SEARCH_INDEX
				.filter((item) => item.lower.includes(q))
				.sort((a, b) => {
					const score = (it) =>
						(it.titleLower.includes(q) ? 3 : 0) +
						(it.leadLower.includes(q) ? 2 : 0) +
						1;
					return score(b) - score(a);
				})
			: SEARCH_INDEX.slice(0, 7);
		selectedIdx = 0;

		if (activeMatches.length === 0) {
			searchResults.innerHTML = `<div class="search-empty">No matching guides for "${query.replace(/[<>&"]/g, '')}".</div>`;
			return;
		}

		searchResults.innerHTML = activeMatches
			.map(
				(item, idx) => `
			<button type="button" class="search-result-item${idx === 0 ? ' is-selected' : ''}" data-search-slug="${item.slug}" role="option">
				<span class="search-result-group">${item.group}</span>
				<span class="search-result-title">${item.title}</span>
				<span class="search-result-snippet">${item.lead}</span>
			</button>
		`
			)
			.join('');
	}

	function openSearch() {
		if (!searchModal || !searchInput) return;
		searchModal.hidden = false;
		searchInput.value = '';
		renderSearchResults('');
		searchInput.focus();
	}

	function closeSearch() {
		if (!searchModal) return;
		searchModal.hidden = true;
	}

	document.querySelectorAll('[data-search-open]').forEach((btn) => {
		btn.addEventListener('click', openSearch);
	});
	document.querySelectorAll('[data-search-close]').forEach((el) => {
		el.addEventListener('click', closeSearch);
	});

	if (searchInput && searchResults) {
		searchInput.addEventListener('input', () => renderSearchResults(searchInput.value));
		searchInput.addEventListener('keydown', (e) => {
			if (activeMatches.length === 0) return;
			if (e.key === 'ArrowDown') {
				e.preventDefault();
				selectedIdx = (selectedIdx + 1) % activeMatches.length;
			} else if (e.key === 'ArrowUp') {
				e.preventDefault();
				selectedIdx = (selectedIdx - 1 + activeMatches.length) % activeMatches.length;
			} else if (e.key === 'Enter') {
				e.preventDefault();
				const picked = activeMatches[selectedIdx];
				if (picked) {
					closeSearch();
					renderPage(picked.slug, { pushHash: true, scrollTop: true });
				}
				return;
			}
			searchResults.querySelectorAll('.search-result-item').forEach((el, i) => {
				el.classList.toggle('is-selected', i === selectedIdx);
			});
		});

		searchResults.addEventListener('click', (e) => {
			const itemBtn = e.target.closest('[data-search-slug]');
			if (!itemBtn) return;
			const slug = itemBtn.getAttribute('data-search-slug');
			closeSearch();
			if (slug) renderPage(slug, { pushHash: true, scrollTop: true });
		});
	}

	window.addEventListener('keydown', (e) => {
		if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
			e.preventDefault();
			if (searchModal && searchModal.hidden) openSearch();
			else closeSearch();
		} else if (e.key === 'Escape') {
			if (searchModal && !searchModal.hidden) closeSearch();
			else closeMobileSidebar();
		}
	});

	window.addEventListener('hashchange', () => {
		const slug = window.location.hash.replace('#', '');
		if (slug && PAGES[slug] && slug !== currentSlug) {
			renderPage(slug, { pushHash: false, scrollTop: true });
		}
	});

	const initialSlug = window.location.hash.replace('#', '') || 'introduction';
	renderPage(PAGES[initialSlug] ? initialSlug : 'introduction', { pushHash: false, scrollTop: false });
})();
