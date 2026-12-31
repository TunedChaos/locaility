<!-- dashboard/src/lib/components/shell/QuickJumpModal.svelte -->
<script lang="ts">
	import { tick } from 'svelte';
	import NavIcon from '$lib/components/shell/NavIcon.svelte';
	import {
		searchJumpTargets,
		type JumpTarget,
		type PrimaryRouteKey
	} from '$lib/utils/nav_catalog';
	import { navigateToJumpTarget } from '$lib/utils/section_jump';

	let {
		open = false,
		onClose
	}: {
		open: boolean;
		onClose: () => void;
	} = $props();

	let query = $state('');
	let selectedIndex = $state(0);
	let inputEl = $state<HTMLInputElement | null>(null);

	const results = $derived(searchJumpTargets(query, 20));

	$effect(() => {
		if (!open) return;
		query = '';
		selectedIndex = 0;
		void tick().then(() => {
			inputEl?.focus();
		});
	});

	$effect(() => {
		const count = results.length;
		if (selectedIndex >= count) {
			selectedIndex = Math.max(0, count - 1);
		}
	});

	function iconForTarget(t: JumpTarget): PrimaryRouteKey {
		switch (t.route) {
			case '/live':
				return 'live';
			case '/nodes':
				return 'nodes';
			case '/models':
				return 'models';
			case '/energy':
				return 'energy';
			case '/control':
				return 'control';
			default:
				return 'overview';
		}
	}

	function kindLabel(kind: JumpTarget['kind']): string {
		switch (kind) {
			case 'page':
				return 'View';
			case 'control-tab':
				return 'Control Tab';
			default:
				return 'Section';
		}
	}

	async function selectTarget(target: JumpTarget): Promise<void> {
		onClose();
		await navigateToJumpTarget(target);
	}

	function handleKeydown(e: KeyboardEvent): void {
		if (!open) return;
		if (e.key === 'Escape') {
			e.preventDefault();
			e.stopPropagation();
			onClose();
			return;
		}
		if (e.key === 'ArrowDown') {
			e.preventDefault();
			if (results.length > 0) {
				selectedIndex = (selectedIndex + 1) % results.length;
			}
			return;
		}
		if (e.key === 'ArrowUp') {
			e.preventDefault();
			if (results.length > 0) {
				selectedIndex = (selectedIndex - 1 + results.length) % results.length;
			}
			return;
		}
		if (e.key === 'Enter') {
			const picked = results[selectedIndex];
			if (picked) {
				e.preventDefault();
				void selectTarget(picked);
			}
		}
	}
</script>

<svelte:window onkeydown={handleKeydown} />

{#if open}
	<div
		data-testid="quick-jump-modal"
		role="dialog"
		aria-modal="true"
		aria-label="Quick jump to pages and settings"
		class="fixed inset-0 z-50 flex items-start justify-center px-3 pt-14 sm:pt-20"
	>
		<button
			type="button"
			aria-label="Close quick jump"
			data-testid="quick-jump-backdrop"
			class="fixed inset-0 bg-black/55 backdrop-blur-[1px]"
			onclick={onClose}
		></button>

		<div class="relative z-10 flex max-h-[75vh] w-full max-w-xl min-w-0 flex-col overflow-hidden rounded-xl border border-base-300 bg-base-200 shadow-2xl">
			<div class="flex items-center gap-2.5 border-b border-base-300 px-3.5 py-2.5">
				<NavIcon name="search" class="h-4 w-4 text-base-content/60" />
				<input
					bind:this={inputEl}
					bind:value={query}
					type="text"
					autocomplete="off"
					data-testid="quick-jump-input"
					placeholder="Jump to page, Control Panel tab, card, or setting (e.g. ups, ewma, kwh, hooks)..."
					class="min-w-0 flex-1 bg-transparent text-xs text-base-content placeholder:text-base-content/45 focus:outline-none sm:text-sm"
				/>
				<button
					type="button"
					aria-label="Close quick jump dialog"
					class="btn btn-ghost btn-xs px-1.5 text-xs text-base-content/60"
					onclick={onClose}
				>
					Esc
				</button>
			</div>

			<div class="min-w-0 flex-1 overflow-y-auto p-2">
				{#if results.length === 0}
					<div class="py-8 text-center text-xs text-base-content/60">
						No matching dashboard pages, cards, or settings for "{query}".
					</div>
				{:else}
					<ul role="listbox" aria-label="Jump destinations" class="flex flex-col gap-0.5">
						{#each results as item, idx (item.id)}
							<li>
								<button
									type="button"
									role="option"
									aria-selected={idx === selectedIndex}
									data-testid="quick-jump-option"
									data-jump-id={item.id}
									onmouseenter={() => (selectedIndex = idx)}
									onclick={() => void selectTarget(item)}
									class="flex w-full min-w-0 items-center justify-between gap-2.5 rounded-lg px-3 py-2 text-left text-xs transition-colors {idx ===
									selectedIndex
										? 'bg-primary/15 text-primary ring-1 ring-primary/35'
										: 'text-base-content/85 hover:bg-base-300/60'}"
								>
									<span class="flex min-w-0 items-center gap-2.5">
										<NavIcon name={iconForTarget(item)} class="h-4 w-4 shrink-0" />
										<span class="flex min-w-0 flex-col">
											<span class="font-medium [overflow-wrap:anywhere]">{item.label}</span>
											<span class="text-[11px] text-base-content/55 [overflow-wrap:anywhere]">
												{item.subtitle}
											</span>
										</span>
									</span>
									<span class="badge badge-ghost badge-xs shrink-0 font-mono text-[10px]">
										{kindLabel(item.kind)}
									</span>
								</button>
							</li>
						{/each}
					</ul>
				{/if}
			</div>

			<div class="hidden items-center justify-between border-t border-base-300/80 px-3.5 py-1.5 text-[11px] text-base-content/55 sm:flex">
				<span>Arrow keys to select, Enter to jump</span>
				<span>Ctrl+K / Cmd+K to toggle</span>
			</div>
		</div>
	</div>
{/if}
