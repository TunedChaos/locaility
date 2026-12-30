<!-- dashboard/src/lib/components/charts/TimeSeriesChart.svelte -->
<script lang="ts">
	import { fmtClockTime, fmtNum } from '$lib/utils/format';

	export interface ChartSeries {
		name?: string;
		color: string;
		values: ReadonlyArray<number | null | undefined>;
		kind?: 'line' | 'stack';
	}

	export interface ChartDashedLine {
		value?: number | null;
		total?: number | null;
		level?: number | null;
		color: string;
		label?: string;
	}

	let {
		id = undefined,
		timestamps = [],
		range = '1h',
		series = [],
		dashed = [],
		unit = '',
		emptyMessage = ''
	}: {
		id?: string;
		timestamps?: readonly number[];
		range?: string;
		series?: readonly ChartSeries[];
		dashed?: readonly ChartDashedLine[];
		unit?: string;
		emptyMessage?: string;
	} = $props();

	let containerEl = $state<HTMLDivElement | null>(null);
	let containerWidth = $state(560);

	$effect(() => {
		const el = containerEl;
		if (!el || typeof window === 'undefined') return;
		const measure = () => {
			const w = el.clientWidth;
			if (w > 0) {
				containerWidth = Math.max(240, Math.round(w));
			}
		};
		measure();
		if (typeof ResizeObserver !== 'undefined') {
			const ro = new ResizeObserver(() => measure());
			ro.observe(el);
			return () => ro.disconnect();
		}
		window.addEventListener('resize', measure);
		return () => window.removeEventListener('resize', measure);
	});

	const PLOT_H = 220;
	const PAD_R = 10;
	const PAD_T = 10;
	const PAD_B = 28;
	const HEIGHT = PAD_T + PLOT_H + PAD_B;
	const Y_TICKS = 4;

	const geometry = $derived.by(() => {
		const W = Math.max(240, containerWidth);
		const n = timestamps.length;
		let rawMax = 0;

		for (const s of series) {
			if (s.kind === 'stack') continue;
			for (let i = 0; i < n; i += 1) {
				const v = s.values[i];
				if (v !== null && v !== undefined && Number.isFinite(v) && v > rawMax) {
					rawMax = v;
				}
			}
		}

		const stackSeries = series.filter((s) => s.kind === 'stack');
		if (stackSeries.length > 0) {
			for (let i = 0; i < n; i += 1) {
				let sum = 0;
				for (const s of stackSeries) {
					sum += s.values[i] ?? 0;
				}
				if (sum > rawMax) rawMax = sum;
			}
		}

		const resolvedDashed: Array<{ yLevel: number; color: string }> = [];
		for (const dl of dashed) {
			let lvl: number | null = null;
			if (dl.level !== null && dl.level !== undefined && Number.isFinite(dl.level)) {
				lvl = Math.max(0, dl.level);
			} else if (
				dl.value !== null &&
				dl.value !== undefined &&
				dl.total !== null &&
				dl.total !== undefined
			) {
				lvl = Math.max(0, dl.total - dl.value);
			}
			if (lvl !== null) {
				if (lvl > rawMax) rawMax = lvl;
				resolvedDashed.push({ yLevel: lvl, color: dl.color });
			}
		}

		const max = (rawMax <= 0 ? 1 : rawMax) * 1.1;
		const L = Math.max(46, Math.ceil(fmtNum(max).length * 7.5) + 14);
		const plotW = Math.max(40, W - L - PAD_R);

		const xOf = (i: number) => L + (n <= 1 ? plotW / 2 : ((i + 0.5) * plotW) / n);
		const yOf = (v: number) => PAD_T + PLOT_H * (1 - v / max);

		const yGrid = Array.from({ length: Y_TICKS + 1 }, (_, g) => {
			const val = (max * g) / Y_TICKS;
			const label = g === Y_TICKS && unit ? `${fmtNum(val)} ${unit}` : fmtNum(val);
			return { y: yOf(val), label };
		});

		const stackPaths: Array<{ d: string; color: string }> = [];
		if (stackSeries.length > 0 && n > 0) {
			const bw = Math.max(2, (plotW / Math.max(n, 1)) * 0.8);
			const base = new Array<number>(n).fill(0);
			for (const s of stackSeries) {
				let d = '';
				for (let i = 0; i < n; i += 1) {
					const v = s.values[i] ?? 0;
					if (v <= 0) continue;
					const y0 = yOf(base[i]);
					const y1 = yOf(base[i] + v);
					d += `M${(xOf(i) - bw / 2).toFixed(1)} ${y0.toFixed(1)}h${bw.toFixed(1)}V${y1.toFixed(1)}h${(-bw).toFixed(1)}Z`;
					base[i] += v;
				}
				if (d) {
					stackPaths.push({ d, color: s.color });
				}
			}
		}

		const lineShapes: Array<{
			d: string;
			color: string;
			dots: Array<{ cx: number; cy: number }>;
		}> = [];

		for (const s of series) {
			if (s.kind === 'stack') continue;
			let d = '';
			let pen = false;
			let lastI = -1;
			const dots: Array<{ cx: number; cy: number }> = [];

			for (let i = 0; i < n; i += 1) {
				const v = s.values[i];
				if (v === null || v === undefined || !Number.isFinite(v)) continue;
				d += `${pen ? 'L' : 'M'}${xOf(i).toFixed(1)} ${yOf(v).toFixed(1)}`;
				pen = true;
				lastI = i;
			}

			if (lastI >= 0) {
				const lastVal = s.values[lastI] as number;
				dots.push({ cx: xOf(lastI), cy: yOf(lastVal) });
			}

			for (let i = 0; i < n; i += 1) {
				const v = s.values[i];
				if (v === null || v === undefined || !Number.isFinite(v) || i === lastI) continue;
				const prev = i > 0 ? s.values[i - 1] : null;
				const next = i < n - 1 ? s.values[i + 1] : null;
				if ((prev === null || prev === undefined) && (next === null || next === undefined)) {
					dots.push({ cx: xOf(i), cy: yOf(v) });
				}
			}

			lineShapes.push({ d, color: s.color, dots });
		}

		const dashedLines = resolvedDashed.map((dl) => ({
			y: yOf(dl.yLevel),
			color: dl.color
		}));

		const xLabels: Array<{ x: number; text: string; anchor: 'start' | 'middle' | 'end' }> = [];
		if (n > 0) {
			const maxLabels = Math.max(2, Math.min(n, Math.floor(plotW / 95) + 1, 8));
			const placed: Array<{
				x: number;
				text: string;
				anchor: 'start' | 'middle' | 'end';
				x1: number;
			}> = [];
			for (let k = 0; k < maxLabels; k += 1) {
				const idx = maxLabels === 1 ? 0 : Math.round((k * (n - 1)) / (maxLabels - 1));
				const text = fmtClockTime(timestamps[idx], range);
				const tw = text.length * 7.3;
				let x0 = xOf(idx) - tw / 2;
				let anchor: 'start' | 'middle' | 'end' = 'middle';
				if (k === 0) {
					x0 = xOf(idx);
					anchor = 'start';
				} else if (k === maxLabels - 1) {
					x0 = xOf(idx) - tw;
					anchor = 'end';
				}
				const x1 = x0 + tw;
				if (placed.length > 0 && x0 < placed[placed.length - 1].x1 + 12) {
					if (k === maxLabels - 1 && placed.length > 1) {
						placed.pop();
					} else {
						continue;
					}
				}
				placed.push({ x: xOf(idx), text, anchor, x1 });
			}
			for (const p of placed) {
				xLabels.push({ x: p.x, text: p.text, anchor: p.anchor });
			}
		}

		return {
			W,
			L,
			yGrid,
			stackPaths,
			lineShapes,
			dashedLines,
			xLabels
		};
	});
</script>

<div {id} bind:this={containerEl} class="chart w-full min-w-0">
	{#if emptyMessage}
		<div
			class="flex min-h-40 items-center justify-center rounded-md border border-dashed border-base-300/80 px-4 py-8 text-center text-xs text-base-content/55"
		>
			{emptyMessage}
		</div>
	{:else}
		<svg
			width={geometry.W}
			height={HEIGHT}
			viewBox="0 0 {geometry.W} {HEIGHT}"
			role="img"
			class="block max-w-full text-base-content"
		>
			{#each geometry.yGrid as tick, idx (idx)}
				<line
					x1={geometry.L}
					x2={geometry.W - PAD_R}
					y1={tick.y.toFixed(1)}
					y2={tick.y.toFixed(1)}
					stroke="currentColor"
					stroke-opacity="0.14"
				/>
				<text
					x={geometry.L - 6}
					y={(tick.y + 4).toFixed(1)}
					fill="currentColor"
					fill-opacity="0.62"
					font-size="11"
					text-anchor="end"
				>
					{tick.label}
				</text>
			{/each}

			{#each geometry.stackPaths as sp, idx (idx)}
				<path d={sp.d} fill={sp.color} opacity="0.9" />
			{/each}

			{#each geometry.lineShapes as ls, idx (idx)}
				{#if ls.d}
					<path
						d={ls.d}
						fill="none"
						stroke={ls.color}
						stroke-width="2"
						vector-effect="non-scaling-stroke"
					/>
				{/if}
				{#each ls.dots as dot, dIdx (dIdx)}
					<circle
						cx={dot.cx.toFixed(1)}
						cy={dot.cy.toFixed(1)}
						r="3.5"
						fill={ls.color}
					/>
				{/each}
			{/each}

			{#each geometry.dashedLines as dl, idx (idx)}
				<line
					x1={geometry.L}
					x2={geometry.W - PAD_R}
					y1={dl.y.toFixed(1)}
					y2={dl.y.toFixed(1)}
					stroke={dl.color}
					stroke-width="2"
					stroke-dasharray="5 4"
					vector-effect="non-scaling-stroke"
				/>
			{/each}

			{#each geometry.xLabels as lb, idx (idx)}
				<text
					x={lb.x.toFixed(1)}
					y={HEIGHT - 7}
					fill="currentColor"
					fill-opacity="0.62"
					font-size="11"
					text-anchor={lb.anchor}
				>
					{lb.text}
				</text>
			{/each}
		</svg>
	{/if}
</div>
