// dashboard/src/lib/utils/section_jump.ts
import { tick } from 'svelte';
import { goto } from '$app/navigation';
import { resolve } from '$app/paths';
import { collapseStore } from '$lib/stores/collapse.svelte';
import {
	expandChainForSection,
	isKnownSectionId,
	type JumpTarget
} from '$lib/utils/nav_catalog';

let activeHighlightEl: HTMLElement | null = null;
let highlightTimer: ReturnType<typeof setTimeout> | null = null;

function applyTemporaryHighlight(el: HTMLElement): void {
	if (highlightTimer !== null) {
		clearTimeout(highlightTimer);
		highlightTimer = null;
	}
	if (activeHighlightEl && activeHighlightEl !== el) {
		activeHighlightEl.classList.remove('card-jump-highlight');
	}
	activeHighlightEl = el;
	el.classList.add('card-jump-highlight');
	highlightTimer = setTimeout(() => {
		el.classList.remove('card-jump-highlight');
		if (activeHighlightEl === el) {
			activeHighlightEl = null;
		}
		highlightTimer = null;
	}, 1300);
}

export async function focusAndScrollSection(sectionId: string): Promise<boolean> {
	if (typeof document === 'undefined' || !isKnownSectionId(sectionId)) {
		return false;
	}
	const chain = expandChainForSection(sectionId);
	if (chain.length > 0) {
		collapseStore.setManyCollapsed(chain, false);
	}
	await tick();

	let targetEl: HTMLElement | null = null;
	for (let attempt = 0; attempt < 10; attempt += 1) {
		const candidate = document.querySelector(`[data-section-id="${sectionId}"]`);
		if (candidate instanceof HTMLElement) {
			targetEl = candidate;
			break;
		}
		await new Promise((r) => setTimeout(r, 35));
	}

	if (!targetEl) return false;

	targetEl.scrollIntoView({ behavior: 'smooth', block: 'start' });
	applyTemporaryHighlight(targetEl);
	return true;
}

export async function navigateToJumpTarget(target: JumpTarget): Promise<void> {
	const baseHref = resolve(target.route);
	const query = target.controlTab ? `?tab=${encodeURIComponent(target.controlTab)}` : '';
	const hash = target.sectionId ? `#${encodeURIComponent(target.sectionId)}` : '';
	const dest = `${baseHref}${query}${hash}`;

	await goto(dest, { reset: !target.sectionId });
	if (target.sectionId) {
		await focusAndScrollSection(target.sectionId);
	} else if (typeof window !== 'undefined') {
		window.scrollTo({ top: 0, behavior: 'smooth' });
	}
}

export function trapFocusKeydown(e: KeyboardEvent, container: HTMLElement | null): void {
	if (e.key !== 'Tab' || !container) return;
	const focusable = Array.from(
		container.querySelectorAll<HTMLElement>(
			'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'
		)
	).filter((el) => el.offsetParent !== null);
	if (focusable.length === 0) return;

	const first = focusable[0];
	const last = focusable[focusable.length - 1];
	const active = document.activeElement;
	if (e.shiftKey) {
		if (active === first || !container.contains(active)) {
			e.preventDefault();
			last.focus();
		}
	} else if (active === last || !container.contains(active)) {
		e.preventDefault();
		first.focus();
	}
}
