<!-- dashboard/src/lib/components/nodes/NodeWizardModal.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { WorkerNodeEntry } from '$lib/types/gateway';
	import { locksForNode } from '$lib/utils/view_helpers';

	let {
		open = false,
		editTarget = null,
		onClose,
		onSaved
	}: {
		open: boolean;
		editTarget?: WorkerNodeEntry | null;
		onClose: () => void;
		onSaved?: (msg: string) => void;
	} = $props();

	let provisionKind = $state<'url' | 'ssh'>('url');
	let name = $state('');
	let url = $state('');
	let tokenEnv = $state('');
	let sshTarget = $state('');
	let sshPort = $state('22');
	let workerPort = $state('18770');
	let advertiseHost = $state('');
	let serviceScope = $state<'user' | 'system' | 'none'>('user');
	let allowDownloads = $state(false);
	let allowPlaintext = $state(false);
	let fromSource = $state(false);
	let enabled = $state(true);
	let tagsText = $state('');
	let weight = $state('1');
	let priority = $state('0');

	let busy = $state(false);
	let errorMsg = $state<string | null>(null);
	let dryRunPreview = $state<Record<string, unknown> | null>(null);

	const isEdit = $derived(editTarget !== null);
	const editLocks = $derived(
		editTarget ? locksForNode(editTarget.name, gatewayStore.control.locks) : []
	);

	$effect(() => {
		if (!open) return;
		errorMsg = null;
		dryRunPreview = null;
		if (editTarget) {
			name = editTarget.name;
			url = editTarget.url || '';
			sshTarget = editTarget.ssh_target || '';
			sshPort = editTarget.ssh_port ? String(editTarget.ssh_port) : '22';
			serviceScope =
				editTarget.service_scope === 'system' || editTarget.service_scope === 'none'
					? editTarget.service_scope
					: 'user';
			enabled = editTarget.enabled !== false;
			allowPlaintext = editTarget.transport === 'http';
			tagsText = (editTarget.tags ?? []).join(', ');
			weight = String(editTarget.weight ?? 1);
			priority = String(editTarget.priority ?? 0);
		} else {
			provisionKind = 'url';
			name = '';
			url = '';
			tokenEnv = '';
			sshTarget = '';
			sshPort = '22';
			workerPort = '18770';
			advertiseHost = '';
			serviceScope = 'user';
			allowDownloads = false;
			allowPlaintext = false;
			fromSource = false;
			enabled = true;
			tagsText = '';
			weight = '1';
			priority = '0';
		}
	});

	function buildRequestBody(
		dryRun: boolean,
		mode: 'immediate' | 'stage_when_idle'
	): Record<string, unknown> | null {
		const cleanName = name.trim();
		if (!cleanName) {
			errorMsg = 'Node name is required.';
			return null;
		}
		const tags = tagsText.split(',').map((t) => t.trim()).filter(Boolean);
		const parsedWeight = Number(weight);
		const parsedPriority = Number(priority);
		if (!Number.isFinite(parsedWeight) || parsedWeight <= 0) {
			errorMsg = 'Weight must be a positive number.';
			return null;
		}
		if (!Number.isInteger(parsedPriority)) {
			errorMsg = 'Priority must be an integer.';
			return null;
		}
		if (isEdit) {
			return {
				action: 'edit',
				name: cleanName,
				url: url.trim() || undefined,
				ssh_target: sshTarget.trim() || undefined,
				enabled,
				allow_plaintext: allowPlaintext,
				tags,
				weight: parsedWeight,
				priority: parsedPriority,
				dry_run: dryRun,
				mode
			};
		}
		if (provisionKind === 'url') {
			if (!url.trim()) {
				errorMsg = 'Worker URL is required for URL pairing.';
				return null;
			}
			const cleanTokenEnv = tokenEnv.trim();
			if (cleanTokenEnv && !/^[A-Z_][A-Z0-9_]*$/i.test(cleanTokenEnv)) {
				errorMsg = 'token_env must be an environment variable name (never paste a raw token).';
				return null;
			}
			return {
				action: 'add',
				name: cleanName,
				url: url.trim(),
				token_env: cleanTokenEnv || undefined,
				allow_plaintext: allowPlaintext,
				tags,
				weight: parsedWeight,
				priority: parsedPriority,
				dry_run: dryRun,
				mode
			};
		}
		if (!sshTarget.trim()) {
			errorMsg = 'SSH target (user@host) is required for BatchMode SSH provisioning.';
			return null;
		}
		const pSsh = Number(sshPort);
		const pPort = Number(workerPort);
		return {
			action: 'add',
			name: cleanName,
			ssh_target: sshTarget.trim(),
			ssh_port: Number.isInteger(pSsh) && pSsh > 0 ? pSsh : 22,
			port: Number.isInteger(pPort) && pPort > 0 ? pPort : 18770,
			advertise_host: advertiseHost.trim() || undefined,
			service_scope: serviceScope,
			allow_downloads: allowDownloads,
			allow_plaintext: allowPlaintext,
			from_source: fromSource,
			tags,
			weight: parsedWeight,
			priority: parsedPriority,
			dry_run: dryRun,
			mode
		};
	}

	async function handlePreviewDryRun(): Promise<void> {
		errorMsg = null;
		const payload = buildRequestBody(true, 'immediate');
		if (!payload) return;
		busy = true;
		const res = await apiPost<Record<string, unknown>>('/admin/control/nodes', payload);
		busy = false;
		if (res.ok) dryRunPreview = res.data;
		else errorMsg = res.message;
	}

	async function handleApply(mode: 'immediate' | 'stage_when_idle'): Promise<void> {
		errorMsg = null;
		const payload = buildRequestBody(false, mode);
		if (!payload) return;
		busy = true;
		const res = await apiPost<Record<string, unknown>>('/admin/control/nodes', payload);
		busy = false;
		if (res.ok) {
			await Promise.all([gatewayStore.refreshCore(), controlStore.loadState()]);
			onSaved?.(
				res.data?.staged
					? `Staged ${isEdit ? 'node edit' : 'node addition'} (${name.trim()}) for idle window.`
					: `${isEdit ? 'Updated' : 'Added'} worker node ${name.trim()}.`
			);
			onClose();
		} else {
			errorMsg = res.message;
		}
	}
</script>

{#if open}
	<div
		class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
		role="dialog"
		aria-modal="true"
		aria-labelledby="node-wizard-title"
	>
		<div class="flex max-h-[90vh] w-full max-w-xl flex-col overflow-hidden rounded-xl border border-base-300 bg-base-200 shadow-xl">
			<div class="flex items-center justify-between border-b border-base-300 px-4 py-3">
				<h3 id="node-wizard-title" class="text-sm font-semibold text-base-content">
					{isEdit ? `Edit Worker Node: ${editTarget?.name}` : 'Add / Provision Worker Node'}
				</h3>
				<button type="button" class="btn btn-ghost btn-xs" onclick={onClose}>Close</button>
			</div>

			<div class="flex flex-col gap-3 overflow-y-auto p-4 text-xs">
				{#if isEdit && editLocks.length > 0}
					<div class="flex flex-wrap items-center gap-2 rounded-md border border-warning/40 bg-warning/10 p-2.5">
						<LockBadge locks={editLocks} />
						<span class="text-xs text-warning">Disabling or changing the URL while active can be staged for idle.</span>
					</div>
				{/if}

				{#if !isEdit}
					<div class="inline-flex overflow-hidden rounded-md border border-base-300 bg-base-100">
						<button
							type="button"
							aria-pressed={provisionKind === 'url'}
							class="flex-1 px-3 py-1.5 text-xs font-medium {provisionKind === 'url' ? 'bg-primary text-primary-content' : 'text-base-content/75 hover:bg-base-300/50'}"
							onclick={() => { provisionKind = 'url'; dryRunPreview = null; }}
						>
							Pair Existing URL
						</button>
						<button
							type="button"
							aria-pressed={provisionKind === 'ssh'}
							class="flex-1 border-l border-base-300 px-3 py-1.5 text-xs font-medium {provisionKind === 'ssh' ? 'bg-primary text-primary-content' : 'text-base-content/75 hover:bg-base-300/50'}"
							onclick={() => { provisionKind = 'ssh'; dryRunPreview = null; }}
						>
							BatchMode SSH Provision
						</button>
					</div>
				{/if}

				<div class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
					<label class="flex flex-col gap-1">
						<span class="font-medium text-base-content/80">Node Name</span>
						<input type="text" bind:value={name} readonly={isEdit} placeholder="worker-gpu" class="input input-bordered input-sm font-mono text-xs" />
					</label>

					{#if isEdit || provisionKind === 'url'}
						<label class="flex flex-col gap-1">
							<span class="font-medium text-base-content/80">Worker URL</span>
							<input type="text" bind:value={url} placeholder="https://worker.lan:18770" class="input input-bordered input-sm font-mono text-xs" />
						</label>
					{/if}

					{#if !isEdit && provisionKind === 'url'}
						<label class="flex flex-col gap-1 sm:col-span-2">
							<span class="font-medium text-base-content/80">Token Env Var Name (token_env)</span>
							<input type="text" bind:value={tokenEnv} placeholder="LOCAILITY_NODE_WORKER_GPU_TOKEN" class="input input-bordered input-sm font-mono text-xs" />
							<span class="text-[11px] text-base-content/60">Environment variable name in remote-node.env only. Never enter a raw secret token here. For Mode B cross-node sharding, allowlist this coordinator in worker node.allowed_coordinators (or run Authorize Sharding over SSH).</span>
						</label>
					{/if}

					{#if !isEdit && provisionKind === 'ssh'}
						<div class="rounded-md border border-info/35 bg-info/10 px-2.5 py-1.5 text-[11px] text-base-content/80 [overflow-wrap:anywhere] sm:col-span-2">
							BatchMode SSH provisioning automatically appends this coordinator UUID to worker <code class="font-mono">node.allowed_coordinators</code> so Mode B cross-node RPC sharding is authorized immediately.
						</div>
					{/if}

					{#if isEdit || provisionKind === 'ssh'}
						<label class="flex flex-col gap-1">
							<span class="font-medium text-base-content/80">SSH Target</span>
							<input type="text" bind:value={sshTarget} placeholder="ops@worker.lan" class="input input-bordered input-sm font-mono text-xs" />
						</label>
					{/if}

					{#if !isEdit && provisionKind === 'ssh'}
						<label class="flex flex-col gap-1">
							<span class="font-medium text-base-content/80">SSH Port</span>
							<input type="number" min="1" max="65535" bind:value={sshPort} class="input input-bordered input-sm font-mono text-xs" />
						</label>
						<label class="flex flex-col gap-1">
							<span class="font-medium text-base-content/80">Worker Listen Port</span>
							<input type="number" min="1" max="65535" bind:value={workerPort} class="input input-bordered input-sm font-mono text-xs" />
						</label>
						<label class="flex flex-col gap-1">
							<span class="font-medium text-base-content/80">Service Scope</span>
							<select bind:value={serviceScope} class="select select-bordered select-sm font-mono text-xs">
								<option value="user">user (systemd --user)</option>
								<option value="system">system</option>
								<option value="none">none</option>
							</select>
						</label>
						<label class="flex flex-col gap-1 sm:col-span-2">
							<span class="font-medium text-base-content/80">Advertise Host (optional)</span>
							<input type="text" bind:value={advertiseHost} placeholder="worker.lan" class="input input-bordered input-sm font-mono text-xs" />
						</label>
					{/if}

					<label class="flex flex-col gap-1 sm:col-span-2">
						<span class="font-medium text-base-content/80">Tags (comma-separated)</span>
						<input type="text" bind:value={tagsText} placeholder="gpu, fast" class="input input-bordered input-sm font-mono text-xs" />
					</label>
					<label class="flex flex-col gap-1">
						<span class="font-medium text-base-content/80">Routing Weight</span>
						<input type="number" step="0.1" min="0.1" bind:value={weight} class="input input-bordered input-sm font-mono text-xs" />
					</label>
					<label class="flex flex-col gap-1">
						<span class="font-medium text-base-content/80">Routing Priority</span>
						<input type="number" step="1" bind:value={priority} class="input input-bordered input-sm font-mono text-xs" />
					</label>
				</div>

				<div class="flex flex-wrap items-center gap-4 pt-1">
					{#if isEdit}
						<label class="inline-flex items-center gap-1.5">
							<input type="checkbox" bind:checked={enabled} class="checkbox checkbox-xs" />
							<span>Enabled for routing</span>
						</label>
					{/if}
					<label class="inline-flex items-center gap-1.5">
						<input type="checkbox" bind:checked={allowPlaintext} class="checkbox checkbox-xs" />
						<span>Allow HTTP plaintext transport (trusted LAN/WireGuard)</span>
					</label>
					{#if !isEdit && provisionKind === 'ssh'}
						<label class="inline-flex items-center gap-1.5">
							<input type="checkbox" bind:checked={allowDownloads} class="checkbox checkbox-xs" />
							<span>Allow remote model downloads</span>
						</label>
						<label class="inline-flex items-center gap-1.5">
							<input type="checkbox" bind:checked={fromSource} class="checkbox checkbox-xs" />
							<span>Compile from source</span>
						</label>
					{/if}
				</div>

				{#if errorMsg}
					<div class="rounded-md border border-error/45 bg-error/15 px-3 py-2 text-xs text-error">{errorMsg}</div>
				{/if}

				{#if dryRunPreview}
					<div class="rounded-md border border-info/40 bg-base-100 p-2.5">
						<div class="mb-1 font-semibold text-info">Dry-Run Preview</div>
						<pre class="m-0 max-h-40 overflow-auto font-mono text-[11px] leading-relaxed break-words whitespace-pre-wrap">{JSON.stringify(dryRunPreview, null, 2)}</pre>
					</div>
				{/if}
			</div>

			<div class="flex flex-wrap items-center justify-end gap-2 border-t border-base-300 px-4 py-3">
				<button type="button" disabled={busy} class="btn btn-outline btn-sm" onclick={handlePreviewDryRun}>
					Preview Dry-Run
				</button>
				{#if isEdit && editLocks.length > 0}
					<button type="button" disabled={busy} class="btn btn-warning btn-sm" onclick={() => handleApply('stage_when_idle')}>
						Stage for Idle
					</button>
				{/if}
				<button type="button" disabled={busy} class="btn btn-primary btn-sm" onclick={() => handleApply('immediate')}>
					{isEdit ? 'Apply Changes' : 'Apply & Register'}
				</button>
			</div>
		</div>
	</div>
{/if}
