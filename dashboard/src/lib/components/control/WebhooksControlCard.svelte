<!-- dashboard/src/lib/components/control/WebhooksControlCard.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { apiDelete, apiGet, apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { parseTagList, validateWebhookEnvName } from '$lib/utils/control_helpers';

	interface WebhookRow {
		id: string;
		url: string;
		events: string[];
		token_env?: string | null;
		signing_key_env?: string | null;
		allow_plaintext?: boolean;
		timeout_s?: number;
		cooldown_ms?: number;
	}

	interface WebhooksResponse {
		webhooks: WebhookRow[];
		delivered: number;
		failed: number;
	}

	let hooks = $state<WebhookRow[]>([]);
	let delivered = $state(0);
	let failed = $state(0);
	let loading = $state(false);
	let busy = $state(false);
	let msg = $state<{ text: string; isError: boolean } | null>(null);

	let newId = $state('');
	let newUrl = $state('');
	let newEvents = $state('');
	let newTokenEnv = $state('');
	let newSigningEnv = $state('');
	let allowPlaintext = $state(false);
	let timeoutS = $state('5');
	let cooldownMs = $state('250');

	async function loadWebhooks(): Promise<void> {
		loading = true;
		const res = await apiGet<WebhooksResponse>('/admin/webhooks');
		loading = false;
		if (res.ok) {
			hooks = res.data.webhooks ?? [];
			delivered = res.data.delivered ?? 0;
			failed = res.data.failed ?? 0;
		} else {
			msg = { text: res.message, isError: true };
		}
	}

	async function addWebhook(ev: SubmitEvent): Promise<void> {
		ev.preventDefault();
		msg = null;
		const id = newId.trim();
		const url = newUrl.trim();
		if (!id || !url) {
			msg = { text: 'Webhook id and target URL are required.', isError: true };
			return;
		}
		const tokCheck = validateWebhookEnvName(newTokenEnv);
		if (!tokCheck.ok) {
			msg = { text: `token_env: ${tokCheck.error}`, isError: true };
			return;
		}
		const sigCheck = validateWebhookEnvName(newSigningEnv);
		if (!sigCheck.ok) {
			msg = { text: `signing_key_env: ${sigCheck.error}`, isError: true };
			return;
		}
		busy = true;
		const res = await apiPost<{ added: string }>('/admin/webhooks', {
			id,
			url,
			events: parseTagList(newEvents),
			token_env: newTokenEnv.trim() || undefined,
			signing_key_env: newSigningEnv.trim() || undefined,
			allow_plaintext: allowPlaintext,
			timeout_s: Number(timeoutS) || 5,
			cooldown_ms: Number(cooldownMs) || 250
		});
		busy = false;
		if (res.ok) {
			newId = '';
			newUrl = '';
			newEvents = '';
			newTokenEnv = '';
			newSigningEnv = '';
			msg = { text: `Registered runtime webhook ${res.data.added}.`, isError: false };
			await loadWebhooks();
		} else {
			msg = { text: res.message, isError: true };
		}
	}

	async function deleteWebhook(id: string): Promise<void> {
		busy = true;
		msg = null;
		const res = await apiDelete<{ removed: boolean }>(`/admin/webhooks/${encodeURIComponent(id)}`);
		busy = false;
		if (res.ok) {
			msg = { text: `Removed webhook ${id}.`, isError: false };
			await loadWebhooks();
		} else {
			msg = { text: res.message, isError: true };
		}
	}

	onMount(() => {
		void loadWebhooks();
	});
</script>

<CollapsibleCard
	id="ctrl-sys-webhooks"
	title="Outbound Event Webhooks (/admin/webhooks)"
	countBadge={`${hooks.length} active`}
>
	{#snippet headerActions()}
		<span class="badge badge-sm border-success/40 bg-success/15 font-mono text-[11px] text-success tabular-nums">
			{delivered} delivered
		</span>
		<span
			class="badge badge-sm font-mono text-[11px] tabular-nums {failed > 0
				? 'border-error/45 bg-error/15 text-error'
				: 'border-base-300 bg-base-200 text-base-content/65'}"
		>
			{failed} failed
		</span>
		<button type="button" disabled={loading} class="btn btn-ghost btn-xs" onclick={loadWebhooks}>
			Refresh
		</button>
	{/snippet}

	{#if msg}
		<div
			class="mb-3 rounded-md border px-3 py-2 text-xs {msg.isError
				? 'border-error/45 bg-error/15 text-error'
				: 'border-success/40 bg-success/10 text-success'}"
		>
			{msg.text}
		</div>
	{/if}

	{#if hooks.length > 0}
		<div class="mb-3 overflow-x-auto rounded-lg border border-base-300 bg-base-100">
			<table class="table table-xs w-full">
				<thead>
					<tr>
						<th>id</th>
						<th>url</th>
						<th>events</th>
						<th>auth env vars</th>
						<th class="text-right">action</th>
					</tr>
				</thead>
				<tbody>
					{#each hooks as h (h.id)}
						<tr>
							<td class="font-mono font-semibold">{h.id}</td>
							<td class="font-mono text-[11px] break-all">{h.url}</td>
							<td class="font-mono text-[11px]">
								{h.events?.length ? h.events.join(', ') : '* (all events)'}
							</td>
							<td class="font-mono text-[11px] text-base-content/70">
								{[h.token_env, h.signing_key_env].filter(Boolean).join(', ') || 'none'}
							</td>
							<td class="text-right">
								<button
									type="button"
									disabled={busy}
									class="btn btn-outline btn-error btn-xs"
									onclick={() => void deleteWebhook(h.id)}
								>
									Delete
								</button>
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{:else}
		<p class="mb-3 text-xs text-base-content/60">No active static or runtime webhooks configured.</p>
	{/if}

	<form onsubmit={addWebhook} class="grid grid-cols-1 gap-2.5 rounded-lg border border-base-300 bg-base-100 p-3 text-xs sm:grid-cols-2 lg:grid-cols-3">
		<label class="flex flex-col gap-1">
			<span class="font-medium text-base-content/80">Webhook ID</span>
			<input type="text" bind:value={newId} placeholder="ci-notify" class="input input-bordered input-xs font-mono text-xs" />
		</label>
		<label class="flex flex-col gap-1 sm:col-span-2">
			<span class="font-medium text-base-content/80">Target URL (loopback or in webhook_allowed_hosts)</span>
			<input type="text" bind:value={newUrl} placeholder="http://127.0.0.1:9000/events" class="input input-bordered input-xs font-mono text-xs" />
		</label>
		<label class="flex flex-col gap-1">
			<span class="font-medium text-base-content/80">Event Filter (comma-separated, empty = all)</span>
			<input type="text" bind:value={newEvents} placeholder="slot.*, gateway.reloaded" class="input input-bordered input-xs font-mono text-xs" />
		</label>
		<label class="flex flex-col gap-1">
			<span class="font-medium text-base-content/80">Bearer Token Env (LOCAILITY_WEBHOOK_*)</span>
			<input type="text" bind:value={newTokenEnv} placeholder="LOCAILITY_WEBHOOK_CI_TOKEN" class="input input-bordered input-xs font-mono text-xs" />
		</label>
		<label class="flex flex-col gap-1">
			<span class="font-medium text-base-content/80">HMAC Signing Env (LOCAILITY_WEBHOOK_*)</span>
			<input type="text" bind:value={newSigningEnv} placeholder="LOCAILITY_WEBHOOK_CI_KEY" class="input input-bordered input-xs font-mono text-xs" />
		</label>
		<div class="flex flex-wrap items-center justify-between gap-3 sm:col-span-2 lg:col-span-3">
			<div class="flex flex-wrap items-center gap-3">
				<label class="inline-flex items-center gap-1.5">
					<input type="checkbox" bind:checked={allowPlaintext} class="checkbox checkbox-xs" />
					<span>Allow plaintext HTTP</span>
				</label>
				<label class="inline-flex items-center gap-1">
					<span class="text-base-content/70">Timeout (s):</span>
					<input type="number" min="0.5" max="120" step="0.5" bind:value={timeoutS} class="input input-bordered input-xs w-20 font-mono text-xs" />
				</label>
				<label class="inline-flex items-center gap-1">
					<span class="text-base-content/70">Cooldown (ms):</span>
					<input type="number" min="0" step="50" bind:value={cooldownMs} class="input input-bordered input-xs w-20 font-mono text-xs" />
				</label>
			</div>
			<button type="submit" disabled={busy} class="btn btn-primary btn-xs">
				+ Add Runtime Webhook
			</button>
		</div>
	</form>
</CollapsibleCard>
