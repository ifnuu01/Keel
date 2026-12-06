(() => {
	const THEME_KEY = 'keel-site-theme';
	const root = document.documentElement;

	function getPreferredTheme() {
		try {
			const saved = window.localStorage.getItem(THEME_KEY);
			if (saved === 'light' || saved === 'dark') return saved;
		} catch {
			// Ignore storage restrictions
		}
		return window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches
			? 'dark'
			: 'light';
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

		document.querySelectorAll('[data-theme-choice]').forEach((btn) => {
			const choice = btn.getAttribute('data-theme-choice');
			btn.setAttribute('aria-pressed', String(choice === theme));
		});

		document.querySelectorAll('img[data-src-light][data-src-dark]').forEach((img) => {
			const nextSrc = isDark
				? img.getAttribute('data-src-dark')
				: img.getAttribute('data-src-light');
			if (nextSrc && img.getAttribute('src') !== nextSrc) {
				img.setAttribute('src', nextSrc);
			}
		});
	}

	function setTheme(theme) {
		try {
			window.localStorage.setItem(THEME_KEY, theme);
		} catch {
			// Ignore storage restrictions
		}
		applyTheme(theme);
	}

	// Sync UI on load
	applyTheme(root.classList.contains('dark') ? 'dark' : getPreferredTheme());

	document.querySelectorAll('[data-theme-toggle]').forEach((btn) => {
		btn.addEventListener('click', () => {
			const next = root.classList.contains('dark') ? 'light' : 'dark';
			setTheme(next);
		});
	});

	document.querySelectorAll('[data-theme-choice]').forEach((btn) => {
		btn.addEventListener('click', () => {
			const choice = btn.getAttribute('data-theme-choice');
			if (choice === 'light' || choice === 'dark') setTheme(choice);
		});
	});

	// Sticky header hairline border on scroll
	const header = document.querySelector('[data-site-header]');
	if (header) {
		const updateScroll = () => {
			header.classList.toggle('is-scrolled', window.scrollY > 8);
		};
		updateScroll();
		window.addEventListener('scroll', updateScroll, { passive: true });
	}

	// Mobile drawer menu with Escape and focus restore
	const menuBtn = document.querySelector('[data-mobile-menu-btn]');
	const drawer = document.querySelector('[data-mobile-drawer]');
	if (menuBtn && drawer) {
		const setOpen = (open) => {
			drawer.classList.toggle('is-open', open);
			drawer.setAttribute('aria-hidden', String(!open));
			menuBtn.setAttribute('aria-expanded', String(open));
			if (!open) menuBtn.focus();
		};

		menuBtn.addEventListener('click', () => {
			const isOpen = drawer.classList.contains('is-open');
			setOpen(!isOpen);
		});

		drawer.querySelectorAll('a').forEach((link) => {
			link.addEventListener('click', () => {
				drawer.classList.remove('is-open');
				drawer.setAttribute('aria-hidden', 'true');
				menuBtn.setAttribute('aria-expanded', 'false');
			});
		});

		window.addEventListener('keydown', (e) => {
			if (e.key === 'Escape' && drawer.classList.contains('is-open')) {
				setOpen(false);
			}
		});
	}

	// Tabbed App Window Video Showcase
	const CLIPS = {
		containers: {
			src: './assets/media/containers-demo.webm',
			poster: './assets/media/containers-poster.png',
			label: 'keel.exe · Containers & Exec CLI',
			caption:
				'Inspect running Alpine WSL2 containers, open an interactive PTY terminal, and run docker ps cleanly via Keel Named Pipe bridge.'
		},
		databases: {
			src: './assets/media/databases-demo.webm',
			poster: './assets/media/databases-poster.png',
			label: 'keel.exe · 7-Engine Database Studio',
			caption:
				'Browse MongoDB store_db in default JSON cards, run mongosh queries with one-click templates, and switch to Redis db0 instantaneously.'
		},
		radar: {
			src: './assets/media/radar-logs-demo.webm',
			poster: './assets/media/radar-logs-poster.png',
			label: 'keel.exe · Dev Radar & Bounded Logs',
			caption:
				'Spot port collisions between host Windows tools and Docker containers, then stream structured container logs capped cleanly at 1,000 lines.'
		}
	};

	const videoEl = document.querySelector('[data-demo-video]');
	const playBtn = document.querySelector('[data-playback-toggle]');
	const windowTitleEl = document.querySelector('[data-window-title]');
	const captionEl = document.querySelector('[data-showcase-caption]');
	const tabButtons = Array.from(document.querySelectorAll('[data-demo-tab]'));
	const reducedMotion =
		window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
	let userPaused = reducedMotion;

	function updatePlayButton(playing) {
		if (!playBtn) return;
		playBtn.setAttribute('aria-pressed', String(!playing));
		playBtn.textContent = playing ? 'Pause' : 'Play';
	}

	function selectDemoTab(key) {
		const clip = CLIPS[key];
		if (!clip || !videoEl) return;

		tabButtons.forEach((btn) => {
			btn.setAttribute('aria-selected', String(btn.getAttribute('data-demo-tab') === key));
		});

		if (windowTitleEl) windowTitleEl.textContent = clip.label;
		if (captionEl) captionEl.textContent = clip.caption;

		videoEl.setAttribute('poster', clip.poster);
		if (videoEl.getAttribute('src') !== clip.src) {
			videoEl.setAttribute('src', clip.src);
			videoEl.load();
		}

		if (!userPaused) {
			const playPromise = videoEl.play();
			if (playPromise && typeof playPromise.catch === 'function') {
				playPromise.catch(() => {
					updatePlayButton(false);
				});
			}
			updatePlayButton(true);
		} else {
			videoEl.pause();
			updatePlayButton(false);
		}
	}

	if (videoEl && tabButtons.length > 0) {
		tabButtons.forEach((btn, idx) => {
			btn.addEventListener('click', () => {
				const key = btn.getAttribute('data-demo-tab');
				if (key) selectDemoTab(key);
			});
			btn.addEventListener('keydown', (e) => {
				if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
					e.preventDefault();
					const delta = e.key === 'ArrowRight' ? 1 : -1;
					const nextBtn = tabButtons[(idx + delta + tabButtons.length) % tabButtons.length];
					nextBtn.focus();
					const key = nextBtn.getAttribute('data-demo-tab');
					if (key) selectDemoTab(key);
				}
			});
		});

		if (playBtn) {
			playBtn.addEventListener('click', () => {
				if (videoEl.paused) {
					userPaused = false;
					const p = videoEl.play();
					if (p && typeof p.catch === 'function') p.catch(() => {});
					updatePlayButton(true);
				} else {
					userPaused = true;
					videoEl.pause();
					updatePlayButton(false);
				}
			});
		}

		if ('IntersectionObserver' in window) {
			const observer = new IntersectionObserver(
				(entries) => {
					for (const entry of entries) {
						if (!entry.isIntersecting) {
							videoEl.pause();
						} else if (!userPaused && videoEl.paused) {
							const p = videoEl.play();
							if (p && typeof p.catch === 'function') p.catch(() => {});
						}
					}
				},
				{ threshold: 0.2 }
			);
			observer.observe(videoEl);
		}

		updatePlayButton(!userPaused);
	}

	// Dynamic SVG Cubic Bezier Wires for Top-to-Bottom Bridgeplay Node Graph
	const graphStage = document.querySelector('[data-node-graph]');
	const wiresSvg = document.querySelector('[data-node-wires]');
	const WIRE_EDGES = [
		{ from: 'cli-out', to: 'keel-in', active: true },
		{ from: 'ide-out', to: 'keel-in', active: false },
		{ from: 'keel-out-left', to: 'pipe-in', active: true },
		{ from: 'keel-out-mid', to: 'studio-in', active: true },
		{ from: 'keel-out-right', to: 'radar-in', active: false },
		{ from: 'pipe-out', to: 'wsl-in', active: true },
		{ from: 'studio-out', to: 'dbs-in', active: true },
		{ from: 'radar-out', to: 'wsl-in', active: false }
	];

	function drawWires() {
		if (!graphStage || !wiresSvg) return;
		if (window.innerWidth <= 860) {
			wiresSvg.innerHTML = '';
			return;
		}
		const stageRect = graphStage.getBoundingClientRect();
		if (stageRect.width === 0 || stageRect.height === 0) return;

		wiresSvg.setAttribute('viewBox', `0 0 ${stageRect.width} ${stageRect.height}`);
		wiresSvg.setAttribute('width', String(stageRect.width));
		wiresSvg.setAttribute('height', String(stageRect.height));

		const markup = [];
		for (const edge of WIRE_EDGES) {
			const fromEl = graphStage.querySelector(`[data-port="${edge.from}"]`);
			const toEl = graphStage.querySelector(`[data-port="${edge.to}"]`);
			if (!fromEl || !toEl) continue;

			const fRect = fromEl.getBoundingClientRect();
			const tRect = toEl.getBoundingClientRect();
			const x1 = fRect.left - stageRect.left + fRect.width / 2;
			const y1 = fRect.top - stageRect.top + fRect.height / 2;
			const x2 = tRect.left - stageRect.left + tRect.width / 2;
			const y2 = tRect.top - stageRect.top + tRect.height / 2;
			const dy = Math.max(24, (y2 - y1) * 0.52);

			const d = `M ${x1.toFixed(1)} ${y1.toFixed(1)} C ${x1.toFixed(1)} ${(y1 + dy).toFixed(1)}, ${x2.toFixed(1)} ${(y2 - dy).toFixed(1)}, ${x2.toFixed(1)} ${y2.toFixed(1)}`;
			markup.push(`<path class="wire-base" d="${d}" />`);
			if (edge.active) {
				markup.push(`<path class="wire-pulse" d="${d}" />`);
			}
		}
		wiresSvg.innerHTML = markup.join('');
	}

	if (graphStage && wiresSvg) {
		requestAnimationFrame(drawWires);
		window.addEventListener('resize', drawWires);
		if ('ResizeObserver' in window) {
			const ro = new ResizeObserver(drawWires);
			ro.observe(graphStage);
		}
		if (document.fonts && document.fonts.ready) {
			document.fonts.ready.then(drawWires).catch(() => {});
		}
	}
})();
