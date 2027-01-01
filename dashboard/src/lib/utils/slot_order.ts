// dashboard/src/lib/utils/slot_order.ts
// Priority sorting for local-* / worker-* slots and nodes, plus UUID formatting and clipboard copy.

export function prefixPriorityGroup(name: string): number {
	const t = (name ?? '').trim().toLowerCase();
	if (t === 'local' || t.startsWith('local-')) return 0;
	if (t === 'worker' || t.startsWith('worker-')) return 1;
	return 2;
}

export function deviceTierRank(device?: string | null): number {
	switch ((device ?? '').trim().toLowerCase()) {
		case 'gpu':
			return 0;
		case 'hybrid':
			return 1;
		case 'cpu':
			return 2;
		case 'nvme':
		case 'disk':
			return 3;
		default:
			return 0;
	}
}

function isAsciiDigit(ch: number): boolean {
	return ch >= 48 && ch <= 57;
}

function stripLeadingZeros(s: string): string {
	let idx = 0;
	while (idx < s.length && s.charCodeAt(idx) === 48) {
		idx += 1;
	}
	return s.slice(idx);
}

/**
 * Case-insensitive natural alphanumeric comparator matching Rust `slot_identity::natural_case_cmp`.
 */
export function naturalCaseCmp(a: string, b: string): number {
	let i = 0;
	let j = 0;
	while (i < a.length && j < b.length) {
		const ca = a.charCodeAt(i);
		const cb = b.charCodeAt(j);
		if (isAsciiDigit(ca) && isAsciiDigit(cb)) {
			let ie = i;
			while (ie < a.length && isAsciiDigit(a.charCodeAt(ie))) ie += 1;
			let je = j;
			while (je < b.length && isAsciiDigit(b.charCodeAt(je))) je += 1;

			const ar = stripLeadingZeros(a.slice(i, ie));
			const br = stripLeadingZeros(b.slice(j, je));
			if (ar.length !== br.length) return ar.length - br.length;
			if (ar !== br) return ar < br ? -1 : 1;
			const rawDiff = ie - i - (je - j);
			if (rawDiff !== 0) return rawDiff;
			i = ie;
			j = je;
		} else {
			const la = a[i].toLowerCase();
			const lb = b[j].toLowerCase();
			if (la !== lb) return la < lb ? -1 : 1;
			i += 1;
			j += 1;
		}
	}
	if (i < a.length && j >= b.length) return 1;
	if (i >= a.length && j < b.length) return -1;
	if (a === b) return 0;
	return a < b ? -1 : 1;
}

export function compareSlotPriority(
	aName: string,
	aDev?: string | null,
	bName = '',
	bDev?: string | null,
	aNode?: string | null,
	bNode?: string | null
): number {
	const ga = prefixPriorityGroup(aName);
	const gb = prefixPriorityGroup(bName);
	if (ga !== gb) return ga - gb;

	const na = prefixPriorityGroup(aNode || 'local');
	const nb = prefixPriorityGroup(bNode || 'local');
	if (na !== nb) return na - nb;

	const da = deviceTierRank(aDev);
	const db = deviceTierRank(bDev);
	if (da !== db) return da - db;

	return naturalCaseCmp(aName ?? '', bName ?? '');
}

export function compareNodePriority(aName: string, bName: string): number {
	const ga = prefixPriorityGroup(aName);
	const gb = prefixPriorityGroup(bName);
	if (ga !== gb) return ga - gb;
	return naturalCaseCmp(aName ?? '', bName ?? '');
}

export function sortSlotsPriority<
	T extends {
		name: string;
		node?: string | null;
		device?: string | null;
		execution_mode?: string | null;
	}
>(slots: readonly T[]): T[] {
	return [...slots].sort((a, b) =>
		compareSlotPriority(
			a.name,
			a.device || a.execution_mode,
			b.name,
			b.device || b.execution_mode,
			a.node,
			b.node
		)
	);
}

export function sortNodesPriority<T extends { name: string }>(nodes: readonly T[]): T[] {
	return [...nodes].sort((a, b) => compareNodePriority(a.name, b.name));
}

export function shortUuid(uuid?: string | null): string {
	const clean = (uuid ?? '').trim();
	return clean.length <= 8 ? clean : clean.slice(0, 8);
}

export async function copyTextToClipboard(text: string): Promise<boolean> {
	if (!text || typeof window === 'undefined') return false;
	try {
		if (navigator?.clipboard?.writeText) {
			await navigator.clipboard.writeText(text);
			return true;
		}
	} catch {
		// Fall back to temporary textarea selection for non-HTTPS LAN origins.
	}
	if (typeof document === 'undefined') return false;
	try {
		const el = document.createElement('textarea');
		el.value = text;
		el.setAttribute('readonly', 'true');
		el.style.position = 'fixed';
		el.style.top = '-9999px';
		el.style.left = '-9999px';
		document.body.appendChild(el);
		el.select();
		const ok = document.execCommand('copy');
		document.body.removeChild(el);
		return ok;
	} catch {
		return false;
	}
}
