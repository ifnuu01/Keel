(() => {
	const STORAGE_KEY = 'keel.theme';
	let pref = 'system';
	try {
		const stored = window.localStorage.getItem(STORAGE_KEY);
		if (stored === 'light' || stored === 'dark' || stored === 'system') {
			pref = stored;
		}
	} catch {
		pref = 'system';
	}

	const prefersDark =
		typeof window.matchMedia === 'function' &&
		window.matchMedia('(prefers-color-scheme: dark)').matches;
	const resolved = pref === 'system' ? (prefersDark ? 'dark' : 'light') : pref;

	const root = document.documentElement;
	root.classList.toggle('dark', resolved === 'dark');
	root.dataset.theme = resolved;
	root.dataset.themePreference = pref;
	root.style.colorScheme = resolved;
})();
