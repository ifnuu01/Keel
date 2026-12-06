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

	// Single Clean Notion Showcase Video Controls
	const videoEl = document.querySelector('[data-demo-video]');
	const playBtn = document.querySelector('[data-playback-toggle]');
	const reducedMotion =
		window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
	let userPaused = reducedMotion;

	function updatePlayButton(playing) {
		if (!playBtn) return;
		playBtn.setAttribute('aria-pressed', String(!playing));
		const label = playing ? 'Pause demo video' : 'Play demo video';
		playBtn.setAttribute('aria-label', label);
		playBtn.setAttribute('title', label);
		const pauseIcon = playBtn.querySelector('[data-icon-pause]');
		const playIcon = playBtn.querySelector('[data-icon-play]');
		if (pauseIcon && playIcon) {
			pauseIcon.style.display = playing ? 'block' : 'none';
			playIcon.style.display = playing ? 'none' : 'block';
		}
	}

	if (videoEl) {
		if (reducedMotion) {
			videoEl.pause();
		}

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

	// Monochrome Windows Execution Architecture Tree
	const treeStage = document.querySelector('[data-tree-stage]');
	const treeWires = document.querySelector('[data-tree-wires]');
	const TREE_EDGES = [
		['cli', 'bridge'],
		['cli', 'keel'],
		['apps', 'bridge'],
		['fs', 'keel'],
		['keel', 'alpine'],
		['keel', 'dockerd'],
		['bridge', 'dockerd'],
		['bridge', 'services'],
		['resource', 'alpine'],
		['resource', 'vhdx']
	];
	let activeNodeSet = new Set(['cli', 'keel', 'bridge', 'alpine', 'dockerd']);

	function computeActiveSet(nodeId) {
		const next = new Set([nodeId]);
		// Walk downstream edges
		let added = true;
		while (added) {
			added = false;
			for (const [from, to] of TREE_EDGES) {
				if (next.has(from) && !next.has(to)) {
					next.add(to);
					added = true;
				}
			}
		}
		// Walk upstream edges from the clicked node
		const upstream = new Set([nodeId]);
		let upAdded = true;
		while (upAdded) {
			upAdded = false;
			for (const [from, to] of TREE_EDGES) {
				if (upstream.has(to) && !upstream.has(from)) {
					upstream.add(from);
					next.add(from);
					upAdded = true;
				}
			}
		}
		return next;
	}

	function drawTreeWires() {
		if (!treeStage || !treeWires) return;
		if (window.innerWidth <= 860) {
			treeWires.innerHTML = '';
			return;
		}
		const stageRect = treeStage.getBoundingClientRect();
		if (stageRect.width === 0 || stageRect.height === 0) return;

		treeWires.setAttribute('viewBox', `0 0 ${stageRect.width} ${stageRect.height}`);
		treeWires.setAttribute('width', String(stageRect.width));
		treeWires.setAttribute('height', String(stageRect.height));

		const baseMarkup = [];
		const activeMarkup = [];
		for (const [fromId, toId] of TREE_EDGES) {
			const fromEl = treeStage.querySelector(`[data-tree-node="${fromId}"]`);
			const toEl = treeStage.querySelector(`[data-tree-node="${toId}"]`);
			if (!fromEl || !toEl) continue;

			const fRect = fromEl.getBoundingClientRect();
			const tRect = toEl.getBoundingClientRect();
			const x1 = fRect.right - stageRect.left;
			const y1 = fRect.top - stageRect.top + fRect.height / 2;
			const x2 = tRect.left - stageRect.left;
			const y2 = tRect.top - stageRect.top + tRect.height / 2;
			const dx = Math.max(24, (x2 - x1) * 0.5);
			const d = `M ${x1.toFixed(1)} ${y1.toFixed(1)} C ${(x1 + dx).toFixed(1)} ${y1.toFixed(1)}, ${(x2 - dx).toFixed(1)} ${y2.toFixed(1)}, ${x2.toFixed(1)} ${y2.toFixed(1)}`;
			const isActive = activeNodeSet.has(fromId) && activeNodeSet.has(toId);
			if (isActive) {
				activeMarkup.push(`<path class="tree-wire is-active" d="${d}" />`);
			} else {
				baseMarkup.push(`<path class="tree-wire" d="${d}" />`);
			}
		}
		treeWires.innerHTML = baseMarkup.join('') + activeMarkup.join('');
	}

	function setActiveTreeNode(nodeId) {
		if (!treeStage) return;
		activeNodeSet = computeActiveSet(nodeId);
		treeStage.querySelectorAll('[data-tree-node]').forEach((el) => {
			const id = el.getAttribute('data-tree-node');
			el.classList.toggle('is-active', Boolean(id && activeNodeSet.has(id)));
		});
		drawTreeWires();
	}

	if (treeStage && treeWires) {
		treeStage.querySelectorAll('[data-tree-node]').forEach((el) => {
			const id = el.getAttribute('data-tree-node');
			if (!id) return;
			el.addEventListener('click', () => setActiveTreeNode(id));
			el.addEventListener('mouseenter', () => setActiveTreeNode(id));
		});

		requestAnimationFrame(drawTreeWires);
		window.addEventListener('resize', drawTreeWires);
		if ('ResizeObserver' in window) {
			const ro = new ResizeObserver(drawTreeWires);
			ro.observe(treeStage);
		}
		if (document.fonts && document.fonts.ready) {
			document.fonts.ready.then(drawTreeWires).catch(() => {});
		}
	}
})();
