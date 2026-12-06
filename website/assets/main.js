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
})();
