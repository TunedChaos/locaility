<!-- dashboard/src/lib/components/overview/MonitorForensicsCard.svelte -->
<script lang="ts">
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { fmtClockTime, fmtFixed } from '$lib/utils/format';

	const mon = $derived(gatewayStore.monitor);
	const sample = $derived(mon?.latest_sample ?? null);
	const procs = $derived(sample?.top_procs ?? []);
	const events = $derived(mon?.events ?? []);
	const win = $derived(mon?.window ?? null);
	const windowSamples = $derived((win?.samples ?? []).slice(-30));
	const peak = $derived(win?.peak ?? null);
</script>

<CollapsibleCard
	id="monitor"
	title="Usage Monitor & Forensics"
	scopeId="monitor-scope"
	showScope={gatewayStore.hasRemoteNodes}
	scopeTitle="Hardware metrics from the local coordinator host"
>
	{#if gatewayStore.monitorError && !mon}
		<p class="text-xs text-base-content/60">unavailable</p>
	{:else if !sample}
		<p class="text-xs text-base-content/60">no samples yet</p>
	{:else}
		<div class="@container/monitor flex min-w-0 flex-col gap-3.5">
			<div id="monitor-stats" class="grid grid-cols-2 gap-2.5 sm:grid-cols-3 lg:grid-cols-6">
				<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
					<div class="v font-mono text-sm font-semibold tabular-nums">
						{fmtFixed(sample.cpu_pct, 0, '%')}
					</div>
					<div class="l text-[11px] text-base-content/60">cpu</div>
				</div>
				<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
					<div class="v font-mono text-sm font-semibold tabular-nums">
						{fmtFixed(sample.ram_used_gib, 1)} / {fmtFixed(sample.ram_total_gib, 1)}
					</div>
					<div class="l text-[11px] text-base-content/60">ram GiB</div>
				</div>
				<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
					<div class="v font-mono text-sm font-semibold tabular-nums">
						{fmtFixed(sample.swap_used_gib, 1)}
					</div>
					<div class="l text-[11px] text-base-content/60">swap GiB</div>
				</div>
				<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
					<div class="v font-mono text-sm font-semibold tabular-nums">
						{fmtFixed(sample.vram_used_gib, 1)} / {fmtFixed(sample.vram_total_gib, 1)}
					</div>
					<div class="l text-[11px] text-base-content/60">vram GiB</div>
				</div>
				<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
					<div class="v font-mono text-sm font-semibold tabular-nums">
						{fmtFixed(sample.gpu_util_pct, 0, '%')}
					</div>
					<div class="l text-[11px] text-base-content/60">gpu util</div>
				</div>
				<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
					<div class="v font-mono text-sm font-semibold tabular-nums">
						{fmtFixed(sample.gpu_power_w, 0, ' W')}
					</div>
					<div class="l text-[11px] text-base-content/60">gpu power</div>
				</div>
			</div>

			<div class="grid grid-cols-1 gap-3.5 @min-[880px]/monitor:grid-cols-12">
				{#if procs.length > 0}
					<div id="monitor-procs" class="min-w-0 overflow-x-auto @min-[880px]/monitor:col-span-5">
						<table class="table table-xs w-full">
							<thead>
								<tr class="text-[11px] text-base-content/60 uppercase">
									<th>top processes</th>
									<th class="text-right">pid</th>
									<th class="text-right">rss</th>
								</tr>
							</thead>
							<tbody>
								{#each procs as p, idx (idx)}
									<tr>
										<td class="font-mono text-xs">{p.name}</td>
										<td class="text-right font-mono text-xs tabular-nums">
											{p.pid ?? '-'}
										</td>
										<td class="text-right font-mono text-xs tabular-nums">
											{fmtFixed(p.rss_mib, 0, ' MiB')}
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{/if}

				<div
					id="monitor-events"
					class="min-w-0 overflow-x-auto {procs.length > 0
						? '@min-[880px]/monitor:col-span-7'
						: '@min-[880px]/monitor:col-span-12'}"
				>
					<table class="table table-xs w-full">
						<thead>
							<tr class="text-[11px] text-base-content/60 uppercase">
								<th>recent events</th>
								<th>kind</th>
								<th>process</th>
								<th>summary</th>
							</tr>
						</thead>
						<tbody>
							{#if events.length === 0}
								<tr>
									<td colspan="4" class="text-xs text-base-content/55">
										no events recorded
									</td>
								</tr>
							{:else}
								{#each events as ev, idx (`${ev.ts}-${idx}`)}
									<tr class={gatewayStore.monitorSelectedTs === ev.ts ? 'bg-info/10' : ''}>
										<td>
											<button
												type="button"
												class="mon-event btn btn-ghost btn-xs h-auto min-h-0 px-1.5 py-0.5 font-mono text-xs text-info underline"
												data-ts={ev.ts}
												onclick={() => gatewayStore.pinMonitorEvent(ev.ts)}
											>
												{fmtClockTime(ev.ts, '1h')}
											</button>
										</td>
										<td class="font-mono text-xs">{ev.kind}</td>
										<td class="font-mono text-xs [overflow-wrap:anywhere]">
											{ev.process || '-'}{ev.pid ? ` (${ev.pid})` : ''}
										</td>
										<td class="text-xs text-base-content/70 [overflow-wrap:anywhere]">{ev.summary}</td>
									</tr>
								{/each}
							{/if}
						</tbody>
					</table>
				</div>
			</div>

			{#if win}
				<div id="monitor-forensics" class="flex flex-col gap-2">
					<div class="flex flex-wrap items-center justify-between gap-2 text-xs text-base-content/65">
						<span class="font-mono">
							window {fmtClockTime(win.from, '1h')} - {fmtClockTime(win.to, '1h')} | peaks: ram {fmtFixed(
								peak?.max_ram_used_gib,
								1
							)} GiB, swap {fmtFixed(peak?.max_swap_used_gib, 1)} GiB, vram {fmtFixed(
								peak?.max_vram_used_gib,
								1
							)} GiB, cpu {fmtFixed(peak?.max_cpu_pct, 0, '%')}, gpu {fmtFixed(
								peak?.max_gpu_power_w,
								0,
								' W'
							)}
						</span>
						{#if gatewayStore.monitorSelectedTs !== null}
							<button
								type="button"
								class="mon-latest btn btn-outline btn-xs"
								onclick={() => gatewayStore.pinMonitorEvent(null)}
							>
								follow latest event
							</button>
						{/if}
					</div>

					<div class="max-h-56 overflow-x-auto overflow-y-auto rounded-md border border-base-300/70">
						<table class="table table-xs table-pin-rows w-full">
							<thead>
								<tr class="bg-base-200 text-[11px] text-base-content/60 uppercase">
									<th>time</th>
									<th class="text-right">cpu</th>
									<th class="text-right">ram GiB</th>
									<th class="text-right">vram GiB</th>
									<th class="text-right">gpu</th>
								</tr>
							</thead>
							<tbody>
								{#if windowSamples.length === 0}
									<tr>
										<td colspan="5" class="text-xs text-base-content/55">
											no samples in window
										</td>
									</tr>
								{:else}
									{#each windowSamples as row (row.ts)}
										<tr>
											<td class="font-mono text-xs tabular-nums">
												{fmtClockTime(row.ts, '1h')}
											</td>
											<td class="text-right font-mono text-xs tabular-nums">
												{fmtFixed(row.cpu_pct, 0, '%')}
											</td>
											<td class="text-right font-mono text-xs tabular-nums">
												{fmtFixed(row.ram_used_gib, 1)}
											</td>
											<td class="text-right font-mono text-xs tabular-nums">
												{fmtFixed(row.vram_used_gib, 1)}
											</td>
											<td class="text-right font-mono text-xs tabular-nums">
												{fmtFixed(row.gpu_power_w, 0, ' W')}
											</td>
										</tr>
									{/each}
								{/if}
							</tbody>
						</table>
					</div>
				</div>
			{/if}
		</div>
	{/if}
</CollapsibleCard>
