// dashboard/src/lib/stores/collapse.svelte.ts
export const COLLAPSE_STORAGE_KEY = 'locaility.dashboard.collapsed';

function readInitialMap(): Record<string, boolean> {
	if (typeof window === 'undefined') return {};
	try {
		const raw = localStorage.getItem(COLLAPSE_STORAGE_KEY);
		if (!raw) return {};
		const parsed: unknown = JSON.parse(raw);
		if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
			const out: Record<string, boolean> = {};
			for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
				out[k] = Boolean(v);
			}
			return out;
		}
	} catch {
		// Ignore malformed storage state.
	}
	return {};
}

class CollapseStore {
	collapsedMap = $state<Record<string, boolean>>(readInitialMap());

	isCollapsed(id: string, defaultOpen = true): boolean {
		if (Object.prototype.hasOwnProperty.call(this.collapsedMap, id)) {
			return Boolean(this.collapsedMap[id]);
		}
		return !defaultOpen;
	}

	toggleCollapse(id: string, defaultOpen = true): void {
		const next = !this.isCollapsed(id, defaultOpen);
		this.setCollapsed(id, next);
	}

	setCollapsed(id: string, collapsed: boolean): void {
		this.collapsedMap = {
			...this.collapsedMap,
			[id]: collapsed
		};
		this.persist();
	}

	resetAll(): void {
		this.collapsedMap = {};
		if (typeof window !== 'undefined') {
			try {
				localStorage.removeItem(COLLAPSE_STORAGE_KEY);
			} catch {
				// Ignore storage errors.
			}
		}
	}

	private persist(): void {
		if (typeof window === 'undefined') return;
		try {
			localStorage.setItem(COLLAPSE_STORAGE_KEY, JSON.stringify(this.collapsedMap));
		} catch {
			// Ignore storage errors.
		}
	}
}

export const collapseStore = new CollapseStore();

export function isCollapsed(id: string, defaultOpen = true): boolean {
	return collapseStore.isCollapsed(id, defaultOpen);
}

export function toggleCollapse(id: string, defaultOpen = true): void {
	collapseStore.toggleCollapse(id, defaultOpen);
}
