<!-- dashboard/src/lib/components/control/PreferencesPanel.svelte -->
<script lang="ts">
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import type { SetupOptionItem } from '$lib/types/control';
	import {
		effectivePrefString,
		prefChoiceLabel,
		prefChoiceSummary,
		prefStatusExplanation,
		uniquePrefChoices
	} from '$lib/utils/control_helpers';

	const preferences = $derived(controlStore.serverState?.preferences ?? []);
	const setupOptions = $derived(controlStore.serverState?.setup_options ?? []);

	const unansweredCount = $derived(preferences.filter((p) => p.status !== 'answered').length);
	const unseenCount = $derived(setupOptions.filter((o) => !o.seen).length);

	function effectiveOptionValue(opt: SetupOptionItem): string {
		if (Object.prototype.hasOwnProperty.call(controlStore.draftSetup, opt.id)) {
			return controlStore.draftSetup[opt.id];
		}
		if (opt.current !== null && opt.current !== undefined) return String(opt.current);
		return opt.default !== null && opt.default !== undefined ? String(opt.default) : '';
	}

	const prefRows = $derived(
		preferences.map((pref) => {
			const val = effectivePrefString(pref, controlStore.draftPrefs);
			return {
				pref,
				val,
				choices: uniquePrefChoices(pref),
				selectedSummary: prefChoiceSummary(pref, val)
			};
		})
	);

	const optionRows = $derived(
		setupOptions.map((opt) => ({
			opt,
			val: effectiveOptionValue(opt)
		}))
	);

	function prefStatusClass(status: string): string {
		if (status === 'answered') return 'border-success/40 bg-success/15 text-success';
		if (status === 'defaulted') return 'border-warning/45 bg-warning/15 text-warning';
		return 'border-info/45 bg-info/15 text-info';
	}
</script>

<div class="flex min-w-0 flex-col gap-4">
	<CollapsibleCard
		id="ctrl-preferences"
		title="Saved Operator Preferences (locaility configure)"
		countBadge={`${preferences.length} keys`}
	>
		{#snippet headerActions()}
			{#if unansweredCount > 0}
				<span class="badge badge-sm border-warning/45 bg-warning/15 font-mono text-[11px] text-warning">
					{unansweredCount} unanswered
				</span>
			{/if}
			<button
				type="button"
				title="Accept the current suggested defaults for all settings you have not chosen yet. You can change any of them later."
				disabled={controlStore.submitting || unansweredCount === 0}
				class="btn btn-outline btn-xs"
				onclick={() => void controlStore.keepDefaultsImmediate()}
			>
				Keep Defaults for Unanswered
			</button>
		{/snippet}

		{#if prefRows.length === 0}
			<p class="text-xs text-base-content/60">
				{controlStore.loading ? 'Loading preferences...' : 'No preferences reported by gateway.'}
			</p>
		{:else}
			<div class="mb-3 rounded-lg border border-base-300 bg-base-200/55 p-3 text-xs leading-relaxed text-base-content/80">
				<p class="font-semibold text-base-content">Plain-English guide: AI agents vs project folders</p>
				<p class="mt-1">
					<span class="font-medium text-base-content">Individual AI agents and bots</span> controls AI systems
					that spin up separate named assistants, bots, scheduled automations, or orchestrated agents with
					their own memory or persona (such as Grok Bot, OpenClaw, Letta, Hermes Agent, or Google Antigravity
					Orchestrator).
					<span class="font-medium text-base-content">Project and folder workspaces</span> controls coding
					tools working inside code folders on this computer (such as Claude Code, Codex, Cursor, opencode,
					Grok Build, or Antigravity inside a repository). Tools that do both follow the folder setting inside
					a project and the individual-agent setting for standalone or scheduled runs.
				</p>
			</div>

			<div class="grid min-w-0 grid-cols-1 gap-3 md:grid-cols-2">
				{#each prefRows as row (row.pref.id)}
					<div class="flex min-w-0 flex-col justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-3 text-xs">
						<div class="flex min-w-0 flex-col gap-1">
							<div class="flex min-w-0 flex-wrap items-center justify-between gap-1.5">
								<span class="min-w-0 font-semibold text-base-content [overflow-wrap:anywhere]">{row.pref.label}</span>
								<div class="flex flex-wrap items-center gap-1">
									<span
										title={prefStatusExplanation(row.pref.status)}
										class="badge badge-xs border font-mono {prefStatusClass(row.pref.status)}"
									>
										{row.pref.status}
									</span>
									<FieldTierBadge path={row.pref.path} />
								</div>
							</div>
							<p class="text-[11px] leading-relaxed text-base-content/65 [overflow-wrap:anywhere]">{row.pref.description}</p>
						</div>

						<div class="flex min-w-0 flex-col gap-1.5 pt-1">
							<div class="flex min-w-0 flex-wrap items-center justify-between gap-2">
								<span class="min-w-0 font-mono text-[11px] text-base-content/55 [overflow-wrap:anywhere]">
									{row.pref.id} (default: {prefChoiceLabel(row.pref, row.pref.default)})
								</span>

								{#if row.pref.kind === 'enum' && row.choices.length > 0}
									{#if row.choices.length <= 3}
										<div class="inline-flex overflow-hidden rounded-md border border-base-300 bg-base-200">
											{#each row.choices as choice (choice)}
												<button
													type="button"
													title={prefChoiceSummary(row.pref, choice) || choice}
													aria-pressed={row.val === choice}
													class="px-2.5 py-1 text-xs {row.val === choice
														? 'bg-primary font-medium text-primary-content'
														: 'text-base-content/75 hover:bg-base-300/60'}"
													onclick={() => controlStore.setPref(row.pref.id, choice)}
												>
													{prefChoiceLabel(row.pref, choice)}
												</button>
											{/each}
										</div>
									{:else}
										<select
											aria-label={row.pref.label}
											value={row.val}
											onchange={(e) => controlStore.setPref(row.pref.id, e.currentTarget.value)}
											class="select select-bordered select-xs text-xs"
										>
											{#each row.choices as choice (choice)}
												<option value={choice}>{prefChoiceLabel(row.pref, choice)}</option>
											{/each}
										</select>
									{/if}
								{:else if row.pref.kind === 'number'}
									<input
										type="number"
										min="0"
										step="0.5"
										aria-label={row.pref.label}
										value={row.val}
										oninput={(e) => controlStore.setPref(row.pref.id, e.currentTarget.value.trim())}
										class="input input-bordered input-xs w-28 font-mono text-xs tabular-nums"
									/>
								{:else}
									<input
										type="text"
										aria-label={row.pref.label}
										placeholder={row.pref.default || '02:00-08:00'}
										value={row.val}
										oninput={(e) => controlStore.setPref(row.pref.id, e.currentTarget.value.trim())}
										class="input input-bordered input-xs w-36 font-mono text-xs tabular-nums"
									/>
								{/if}
							</div>

							{#if row.selectedSummary}
								<p class="rounded bg-base-200/70 px-2 py-1 text-[11px] leading-snug text-base-content/75 [overflow-wrap:anywhere]">
									<span class="font-medium text-base-content">What this means:</span>
									{row.selectedSummary}.
								</p>
							{/if}
						</div>
					</div>
				{/each}
			</div>
		{/if}
	</CollapsibleCard>

	<CollapsibleCard
		id="ctrl-setup-options"
		title="Progressive Setup Options (locaility setup)"
		countBadge={unseenCount > 0 ? `${unseenCount} new` : `${setupOptions.length} options`}
	>
		{#snippet headerActions()}
			{#if unseenCount > 0}
				<span class="badge badge-sm border-accent/45 bg-accent/15 font-mono text-[11px] font-semibold text-accent">
					{unseenCount} unseen
				</span>
			{/if}
			<button
				type="button"
				disabled={controlStore.submitting || unseenCount === 0}
				class="btn btn-outline btn-xs"
				onclick={() => void controlStore.acknowledgeAllOptionsImmediate()}
			>
				Acknowledge All Unseen
			</button>
		{/snippet}

		{#if optionRows.length === 0}
			<p class="text-xs text-base-content/60">
				{controlStore.loading ? 'Loading setup options...' : 'No progressive setup options found.'}
			</p>
		{:else}
			<div class="grid min-w-0 grid-cols-1 gap-3 md:grid-cols-2">
				{#each optionRows as row (row.opt.id)}
					<div
						class="flex min-w-0 flex-col justify-between gap-2 rounded-lg border p-3 text-xs {!row.opt.seen
							? 'border-accent/55 bg-accent/5'
							: 'border-base-300 bg-base-100'}"
					>
						<div class="flex min-w-0 flex-col gap-1">
							<div class="flex min-w-0 flex-wrap items-center justify-between gap-1.5">
								<div class="flex min-w-0 flex-wrap items-center gap-1.5">
									<span class="min-w-0 font-semibold text-base-content [overflow-wrap:anywhere]">{row.opt.label}</span>
									{#if !row.opt.seen}
										<span class="badge badge-xs border-accent/55 bg-accent/20 font-mono font-semibold text-accent">
											New
										</span>
									{/if}
									<span class="badge badge-ghost badge-xs font-mono text-[10px]">
										v{row.opt.introduced_in}
									</span>
								</div>
								<FieldTierBadge path={row.opt.path} />
							</div>
							<p class="text-[11px] leading-relaxed text-base-content/65 [overflow-wrap:anywhere]">{row.opt.description}</p>
						</div>

						<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 pt-1">
							<span class="min-w-0 font-mono text-[11px] text-base-content/55 [overflow-wrap:anywhere]">
								{row.opt.path} (default: {String(row.opt.default)})
							</span>

							{#if row.opt.kind === 'bool'}
								<label class="inline-flex cursor-pointer items-center gap-2">
									<input
										type="checkbox"
										class="toggle toggle-primary toggle-xs"
										checked={row.val === 'true'}
										onchange={(e) =>
											controlStore.setSetup(row.opt.id, e.currentTarget.checked ? 'true' : 'false')}
									/>
									<span class="font-mono text-xs">{row.val === 'true' ? 'true' : 'false'}</span>
								</label>
							{:else if row.opt.kind === 'enum' && row.opt.choices && row.opt.choices.length > 0}
								<select
									aria-label={row.opt.label}
									value={row.val}
									onchange={(e) => controlStore.setSetup(row.opt.id, e.currentTarget.value)}
									class="select select-bordered select-xs font-mono text-xs"
								>
									{#each row.opt.choices as choice (choice)}
										<option value={choice}>{choice}</option>
									{/each}
								</select>
							{:else}
								<input
									type="number"
									min="0"
									step={row.opt.kind === 'float' ? '0.1' : '1'}
									aria-label={row.opt.label}
									value={row.val}
									oninput={(e) => controlStore.setSetup(row.opt.id, e.currentTarget.value.trim())}
									class="input input-bordered input-xs w-28 font-mono text-xs tabular-nums"
								/>
							{/if}
						</div>
					</div>
				{/each}
			</div>
		{/if}
	</CollapsibleCard>
</div>
