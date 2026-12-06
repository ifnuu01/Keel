import type { ThemePreference } from '$lib/ipc/contracts';

export type ResolvedTheme = 'light' | 'dark';

const STORAGE_KEY = 'keel.theme';

function isThemePreference(value: string | null): value is ThemePreference {
	return value === 'light' || value === 'dark' || value === 'system';
}

class ThemeStore {
	preference = $state<ThemePreference>('system');
	private systemPrefersDark = $state<boolean>(false);

	resolved = $derived<ResolvedTheme>(
		this.preference === 'system'
			? this.systemPrefersDark
				? 'dark'
				: 'light'
			: this.preference
	);

	isDark = $derived<boolean>(this.resolved === 'dark');

	private applyToDom(resolved: ResolvedTheme, pref: ThemePreference): void {
		if (typeof document === 'undefined') return;
		const root = document.documentElement;
		root.classList.toggle('dark', resolved === 'dark');
		root.dataset.theme = resolved;
		root.dataset.themePreference = pref;
		root.style.colorScheme = resolved;
	}

	init(): () => void {
		if (typeof window === 'undefined') {
			return () => {};
		}

		try {
			const stored = window.localStorage.getItem(STORAGE_KEY);
			if (isThemePreference(stored)) {
				this.preference = stored;
			}
		} catch {
			// Ignore storage errors in restricted contexts
		}

		const mq =
			typeof window.matchMedia === 'function'
				? window.matchMedia('(prefers-color-scheme: dark)')
				: null;

		this.systemPrefersDark = mq?.matches ?? false;
		this.applyToDom(this.resolved, this.preference);

		if (!mq) {
			return () => {};
		}

		const onMediaChange = (event: MediaQueryListEvent): void => {
			this.systemPrefersDark = event.matches;
			this.applyToDom(this.resolved, this.preference);
		};

		mq.addEventListener('change', onMediaChange);
		return () => {
			mq.removeEventListener('change', onMediaChange);
		};
	}

	setPreference(next: ThemePreference): void {
		this.preference = next;
		if (typeof window !== 'undefined') {
			try {
				window.localStorage.setItem(STORAGE_KEY, next);
			} catch {
				// Ignore storage errors
			}
		}
		this.applyToDom(this.resolved, next);
	}

	toggle(): void {
		this.setPreference(this.isDark ? 'light' : 'dark');
	}
}

export const themeStore = new ThemeStore();
