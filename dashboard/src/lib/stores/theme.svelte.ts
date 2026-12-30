// dashboard/src/lib/stores/theme.svelte.ts
export const THEME_STORAGE_KEY = 'locaility.dashboard.theme';

export const CURATED_THEMES = [
	'locaility-dark',
	'locaility-light',
	'night',
	'dracula',
	'nord',
	'corporate',
	'dark',
	'light'
] as const;

export type DashboardTheme = (typeof CURATED_THEMES)[number];

function isCuratedTheme(val: string | null | undefined): val is DashboardTheme {
	return Boolean(val && (CURATED_THEMES as readonly string[]).includes(val));
}

class ThemeStore {
	readonly themes = CURATED_THEMES;
	current = $state<DashboardTheme>('locaility-dark');

	constructor() {
		if (typeof window !== 'undefined') {
			this.init();
		}
	}

	init(): void {
		if (typeof window === 'undefined') return;
		let initial: DashboardTheme = 'locaility-dark';
		try {
			const saved = localStorage.getItem(THEME_STORAGE_KEY);
			if (isCuratedTheme(saved)) {
				initial = saved;
			}
		} catch {
			// Ignore storage errors in restricted environments.
		}
		this.current = initial;
		this.applyDomTheme(initial);
	}

	setTheme(next: string): void {
		const valid: DashboardTheme = isCuratedTheme(next) ? next : 'locaility-dark';
		this.current = valid;
		this.applyDomTheme(valid);
		if (typeof window !== 'undefined') {
			try {
				localStorage.setItem(THEME_STORAGE_KEY, valid);
			} catch {
				// Ignore storage errors.
			}
		}
	}

	private applyDomTheme(theme: DashboardTheme): void {
		if (typeof document !== 'undefined' && document.documentElement) {
			document.documentElement.setAttribute('data-theme', theme);
		}
	}
}

export const themeStore = new ThemeStore();
