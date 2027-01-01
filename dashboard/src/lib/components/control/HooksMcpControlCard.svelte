<!-- dashboard/src/lib/components/control/HooksMcpControlCard.svelte -->
<script lang="ts">
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';

	export interface PlatformCheckRow {
		platform: string;
		detected: boolean;
		check?: { status?: string; path?: string; error?: string };
	}

	export interface HookAuditFinding {
		code: string;
		platform: string;
		path: string;
		message: string;
	}

	export interface HooksMcpAuditReport {
		ok?: boolean;
		findings?: HookAuditFinding[];
		reload_reminder?: string;
	}

	let {
		hooks = [],
		mcpClients = [],
		audit = null,
		companionBridgeCount = 0,
		busy = false,
		onRunAction
	}: {
		hooks?: readonly PlatformCheckRow[];
		mcpClients?: readonly PlatformCheckRow[];
		audit?: HooksMcpAuditReport | null;
		companionBridgeCount?: number;
		busy?: boolean;
		onRunAction: (title: string, body: Record<string, unknown>, refreshAfter?: boolean) => void;
	} = $props();

	let acpSafe = $state(false);

	function entryStatus(row: PlatformCheckRow): string {
		return row.check?.status ?? (row.detected ? 'detected' : 'not_detected');
	}

	function statusBadgeClass(st: string | undefined, detected: boolean): string {
		if (st === 'ok' || st === 'installed') return 'border-success/40 bg-success/15 text-success';
		if (st === 'error') return 'border-error/45 bg-error/15 text-error';
		if (detected && st && st !== 'not_detected') {
			return 'border-warning/45 bg-warning/15 text-warning';
		}
		return 'border-base-300 bg-base-200 text-base-content/65';
	}
</script>

<CollapsibleCard
	id="ctrl-sys-hooks-mcp"
	title="Lifecycle Hooks (5 Platforms) &amp; MCP Client Visibility (7 Platforms)"
	countBadge={audit?.ok === false ? `${audit.findings?.length ?? 0} warning(s)` : 'audited'}
>
	{#snippet headerActions()}
		<label class="inline-flex items-center gap-1.5 text-[11px] text-base-content/75">
			<input type="checkbox" bind:checked={acpSafe} class="checkbox checkbox-xs" />
			<span class="font-mono">ACP-safe (--acp)</span>
		</label>
		<button
			type="button"
			disabled={busy}
			class="btn btn-outline btn-xs"
			onclick={() => onRunAction('Self-Audit Hooks & MCP', { action: 'hooks_audit', dry_run: true }, false)}
		>
			Audit Hooks &amp; MCP
		</button>
		<button
			type="button"
			disabled={busy}
			class="btn btn-outline btn-xs"
			onclick={() =>
				onRunAction('Install Detected Lifecycle Hooks', { action: 'hooks_install', dry_run: false })}
		>
			Install Detected Hooks
		</button>
		<button
			type="button"
			disabled={busy}
			class="btn btn-primary btn-xs"
			onclick={() =>
				onRunAction('Install Detected MCP Configs', {
					action: 'mcp_install',
					acp: acpSafe,
					dry_run: false
				})}
		>
			Install Detected MCP
		</button>
	{/snippet}

	<div class="flex min-w-0 flex-col gap-3">
		{#if companionBridgeCount > 0}
			<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-200/45 px-3 py-1.5 text-[11px] text-base-content/75">
				<span class="min-w-0 [overflow-wrap:anywhere]">
					Looking for 3D/DCC (Blender, Maya, 3ds Max, Houdini), CAD/EDA, Game Engine, GIS, or Reverse-Engineering MCP bridges?
				</span>
				<a href="#card-ctrl-sys-companion-bridges" class="link link-primary shrink-0 font-mono font-semibold">
					Jump to Companion Bridges ({companionBridgeCount})
				</a>
			</div>
		{/if}
		{#if audit?.reload_reminder}
			<div
				class="min-w-0 rounded-lg border px-3 py-2 text-xs [overflow-wrap:anywhere] {audit.ok === false
					? 'border-warning/45 bg-warning/15 text-warning'
					: 'border-info/35 bg-info/10 text-base-content/80'}"
			>
				<div class="font-medium">{audit.reload_reminder}</div>
				{#if (audit.findings ?? []).length > 0}
					<ul class="mt-1.5 list-disc pl-4 text-[11px]">
						{#each audit.findings ?? [] as f (`${f.platform}-${f.code}-${f.path}`)}
							<li class="[overflow-wrap:anywhere]">
								<span class="font-mono font-semibold">{f.platform}:{f.code}</span> - {f.message}
							</li>
						{/each}
					</ul>
				{/if}
			</div>
		{/if}

		<div class="grid grid-cols-1 gap-4 lg:grid-cols-2">
			<div class="min-w-0 rounded-lg border border-base-300 bg-base-100 p-3">
				<div class="mb-2 font-semibold text-base-content">
					Lifecycle Hook Adapters (claude, antigravity, cursor, gemini, generic)
				</div>
				<div class="flex flex-col gap-2">
					{#each hooks as h (h.platform)}
						<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 border-b border-base-300/60 pb-2 last:border-b-0 last:pb-0">
							<div class="flex min-w-0 flex-col gap-0.5">
								<div class="flex flex-wrap items-center gap-1.5">
									<span class="font-mono font-medium">{h.platform}</span>
									<span class="badge badge-xs border font-mono {statusBadgeClass(entryStatus(h), h.detected)}">
										{entryStatus(h)}
									</span>
								</div>
								{#if h.check?.path}
									<span class="font-mono text-[11px] text-base-content/55 [overflow-wrap:anywhere]">
										{h.check.path}
									</span>
								{/if}
							</div>
							<div class="flex flex-wrap items-center gap-1">
								<button
									type="button"
									disabled={busy}
									class="btn btn-outline btn-xs"
									onclick={() =>
										onRunAction(
											`Check ${h.platform} hooks`,
											{ action: 'hooks_check', platform: h.platform, dry_run: true },
											false
										)}
								>
									Check
								</button>
								<button
									type="button"
									disabled={busy}
									class="btn btn-primary btn-xs"
									onclick={() =>
										onRunAction(`Install ${h.platform} hooks`, {
											action: 'hooks_install',
											platform: h.platform,
											dry_run: false
										})}
								>
									Install
								</button>
								<button
									type="button"
									disabled={busy}
									class="btn btn-ghost btn-xs text-error"
									onclick={() =>
										onRunAction(`Remove ${h.platform} hooks`, {
											action: 'hooks_remove',
											platform: h.platform,
											dry_run: false
										})}
								>
									Remove
								</button>
							</div>
						</div>
					{/each}
				</div>
			</div>

			<div class="min-w-0 rounded-lg border border-base-300 bg-base-100 p-3">
				<div class="mb-2 font-semibold text-base-content">
					MCP Server Visibility (antigravity, claude, cursor, gemini, codex, opencode, copilot)
				</div>
				<div class="flex flex-col gap-2">
					{#each mcpClients as m (m.platform)}
						<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 border-b border-base-300/60 pb-2 last:border-b-0 last:pb-0">
							<div class="flex min-w-0 flex-col gap-0.5">
								<div class="flex flex-wrap items-center gap-1.5">
									<span class="font-mono font-medium">{m.platform}</span>
									<span class="badge badge-xs border font-mono {statusBadgeClass(entryStatus(m), m.detected)}">
										{entryStatus(m)}
									</span>
								</div>
								{#if m.check?.path}
									<span class="font-mono text-[11px] text-base-content/55 [overflow-wrap:anywhere]">
										{m.check.path}
									</span>
								{/if}
							</div>
							<div class="flex flex-wrap items-center gap-1">
								<button
									type="button"
									disabled={busy}
									class="btn btn-outline btn-xs"
									onclick={() =>
										onRunAction(
											`Check ${m.platform} MCP config`,
											{ action: 'mcp_check', platform: m.platform, acp: acpSafe, dry_run: true },
											false
										)}
								>
									Check
								</button>
								<button
									type="button"
									disabled={busy}
									class="btn btn-primary btn-xs"
									onclick={() =>
										onRunAction(`Install ${m.platform} MCP config`, {
											action: 'mcp_install',
											platform: m.platform,
											acp: acpSafe,
											dry_run: false
										})}
								>
									Install
								</button>
								<button
									type="button"
									disabled={busy}
									class="btn btn-ghost btn-xs text-error"
									onclick={() =>
										onRunAction(`Remove ${m.platform} MCP config`, {
											action: 'mcp_remove',
											platform: m.platform,
											acp: acpSafe,
											dry_run: false
										})}
								>
									Remove
								</button>
							</div>
						</div>
					{/each}
				</div>
			</div>
		</div>
	</div>
</CollapsibleCard>
