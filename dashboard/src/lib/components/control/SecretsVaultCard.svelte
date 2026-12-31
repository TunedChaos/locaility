<!-- dashboard/src/lib/components/control/SecretsVaultCard.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';

	export interface StoredSecretItem {
		name: string;
		backend: string;
		updated_at_epoch: number;
	}

	export interface SecretsSnapshot {
		backends?: {
			os_keyring_available?: boolean;
			os_keyring_tool?: string | null;
			preferred?: string;
			local_vault_path?: string;
		};
		items?: StoredSecretItem[];
	}

	let {
		secrets = null,
		onChanged
	}: {
		secrets: SecretsSnapshot | null;
		onChanged: () => void;
	} = $props();

	const PRESET_NAMES = ['HF_TOKEN', 'ARTIFICIAL_ANALYSIS_API_KEY', 'OPENROUTER_API_KEY'] as const;

	let secretName = $state('');
	let secretValue = $state('');
	let busy = $state(false);
	let msg = $state<{ text: string; isError: boolean } | null>(null);

	const items = $derived(secrets?.items ?? []);
	const keyringOk = $derived(Boolean(secrets?.backends?.os_keyring_available));
	const backendBadge = $derived(
		keyringOk
			? `OS Keyring (${secrets?.backends?.os_keyring_tool ?? 'active'})`
			: '0600 Local Vault Fallback'
	);

	async function saveSecret(): Promise<void> {
		const trimmedName = secretName.trim().toUpperCase();
		if (!trimmedName || !secretValue.trim()) {
			msg = { text: 'Enter both an uppercase secret name and a secret value.', isError: true };
			return;
		}
		busy = true;
		msg = null;
		const res = await apiPost<{ ok?: boolean }>('/admin/control/system', {
			action: 'secret_set',
			name: trimmedName,
			value: secretValue,
			dry_run: false
		});
		busy = false;
		secretValue = '';
		if (res.ok) {
			secretName = '';
			msg = { text: `Stored ${trimmedName} (write-only; value hidden).`, isError: false };
			onChanged();
		} else {
			msg = { text: res.message, isError: true };
		}
	}

	async function deleteSecret(name: string): Promise<void> {
		busy = true;
		msg = null;
		const res = await apiPost('/admin/control/system', {
			action: 'secret_delete',
			name,
			dry_run: false
		});
		busy = false;
		if (res.ok) {
			msg = { text: `Deleted ${name}.`, isError: false };
			onChanged();
		} else {
			msg = { text: res.message, isError: true };
		}
	}
</script>

<CollapsibleCard
	id="ctrl-sys-secrets"
	title="Blind Secrets Store (OS Keyring &amp; 0600 Vault)"
	countBadge={`${items.length} stored`}
>
	<div class="flex min-w-0 flex-col gap-3 text-xs">
		<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
			<div class="min-w-0 text-[11px] text-base-content/75 [overflow-wrap:anywhere]">
				Write-only credential vault for optional intelligence feeds and interactive harness installers. Values are never stored in <code class="font-mono">config.json</code>, never returned to browsers or AI agents, and OS <code class="font-mono">sudo</code> passwords are never persisted.
			</div>
			<span class="badge badge-xs border font-mono {keyringOk ? 'border-success/45 bg-success/15 text-success' : 'border-info/45 bg-info/15 text-info'}">
				{backendBadge}
			</span>
		</div>

		<div class="flex min-w-0 flex-wrap items-center gap-1.5">
			<span class="text-[11px] text-base-content/65">Quick names:</span>
			{#each PRESET_NAMES as preset (preset)}
				<button
					type="button"
					class="btn btn-outline btn-xs font-mono"
					onclick={() => (secretName = preset)}
				>
					{preset}
				</button>
			{/each}
		</div>

		<div class="grid min-w-0 grid-cols-1 gap-2 sm:grid-cols-12">
			<input
				type="text"
				data-testid="secret-name-input"
				bind:value={secretName}
				placeholder="SECRET_NAME (e.g. HF_TOKEN)"
				class="input input-bordered input-xs w-full min-w-0 font-mono sm:col-span-4"
			/>
			<input
				type="password"
				data-testid="secret-value-input"
				bind:value={secretValue}
				placeholder="Secret value (write-only, never shown again)"
				class="input input-bordered input-xs w-full min-w-0 font-mono sm:col-span-6"
			/>
			<button
				type="button"
				data-testid="secret-save-btn"
				disabled={busy}
				class="btn btn-primary btn-xs w-full sm:col-span-2"
				onclick={() => void saveSecret()}
			>
				{busy ? 'Saving...' : 'Save Secret'}
			</button>
		</div>

		{#if msg}
			<div class="rounded-md border px-2.5 py-1.5 text-[11px] [overflow-wrap:anywhere] {msg.isError ? 'border-error/45 bg-error/15 text-error' : 'border-success/40 bg-success/10 text-success'}">
				{msg.text}
			</div>
		{/if}

		{#if items.length > 0}
			<div class="overflow-x-auto rounded-lg border border-base-300 bg-base-100">
				<table class="table table-xs w-full">
					<thead>
						<tr>
							<th>secret_ref name</th>
							<th>backend</th>
							<th>actions</th>
						</tr>
					</thead>
					<tbody>
						{#each items as item (item.name)}
							<tr>
								<td class="font-mono font-semibold [overflow-wrap:anywhere]">{item.name}</td>
								<td><span class="badge badge-ghost badge-xs font-mono">{item.backend}</span></td>
								<td>
									<button
										type="button"
										disabled={busy}
										class="btn btn-ghost btn-xs text-error"
										onclick={() => void deleteSecret(item.name)}
									>
										Delete
									</button>
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	</div>
</CollapsibleCard>
