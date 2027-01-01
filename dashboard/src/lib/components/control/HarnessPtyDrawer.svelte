<!-- dashboard/src/lib/components/control/HarnessPtyDrawer.svelte -->
<script lang="ts">
	import { onDestroy } from 'svelte';
	import { apiPost } from '$lib/api/client';
	import type { CatalogHarnessRow } from '$lib/components/control/HarnessControlCard.svelte';

	interface PromptState {
		kind: 'none' | 'ephemeral_sudo' | 'secret_token' | 'routine_safe' | 'user_choice_required';
		prompt_line?: string;
		suggested_secret_ref?: string | null;
		suggested_reply?: string;
		reason?: string;
	}

	interface PtySnapshot {
		session_id: string;
		harness_id: string;
		stage: string;
		status: 'running' | 'awaiting_input' | 'succeeded' | 'failed' | 'cancelled';
		prompt_state: PromptState;
		chunks: Array<{ seq: number; text: string }>;
		next_seq: number;
		exit_code?: number | null;
		wire_action?: string | null;
		error?: string | null;
	}

	let {
		target = null,
		storedSecrets = [],
		onClose,
		onInstalled
	}: {
		target: CatalogHarnessRow | null;
		storedSecrets?: Array<{ name: string; backend: string }>;
		onClose: () => void;
		onInstalled: () => void;
	} = $props();

	let sessionId = $state('');
	let status = $state<PtySnapshot['status'] | 'awaiting_license' | 'awaiting_prereqs' | 'starting'>('starting');
	let stage = $state('init');
	let licenseAccepted = $state(false);
	let promptState = $state<PromptState>({ kind: 'none' });
	let transcript = $state('');
	let sinceSeq = $state(0);
	let errorMsg = $state<string | null>(null);
	let wireAction = $state<string | null>(null);
	let lineInput = $state('');
	let oneTimeSecret = $state('');
	let selectedSecretRef = $state('');
	let sendingInput = $state(false);
	let pollTimer: ReturnType<typeof setInterval> | null = null;
	let launchedForId = $state('');

	function clearPoll(): void {
		if (pollTimer !== null) {
			clearInterval(pollTimer);
			pollTimer = null;
		}
	}

	function cancelBackendSessionFireAndForget(sid: string): void {
		if (!sid) return;
		void apiPost('/admin/control/system', {
			action: 'harness_pty_cancel',
			session_id: sid,
			dry_run: false
		});
	}

	onDestroy(() => {
		clearPoll();
		if (sessionId && (status === 'running' || status === 'awaiting_input')) {
			cancelBackendSessionFireAndForget(sessionId);
		}
	});

	function applySnapshot(snap: PtySnapshot): void {
		sessionId = snap.session_id;
		status = snap.status;
		stage = snap.stage;
		promptState = snap.prompt_state ?? { kind: 'none' };
		if (snap.chunks?.length) {
			transcript += snap.chunks.map((c) => c.text).join('');
		}
		sinceSeq = snap.next_seq;
		wireAction = snap.wire_action ?? null;
		if (snap.error) errorMsg = snap.error;
		if (
			snap.prompt_state?.kind === 'secret_token' &&
			snap.prompt_state.suggested_secret_ref &&
			!selectedSecretRef
		) {
			const match = storedSecrets.find((s) => s.name === snap.prompt_state.suggested_secret_ref);
			if (match) selectedSecretRef = match.name;
		}
		if (snap.status === 'succeeded' || snap.status === 'failed' || snap.status === 'cancelled') {
			clearPoll();
			if (snap.status === 'succeeded') onInstalled();
		}
	}

	async function pollOnce(): Promise<void> {
		if (!sessionId) return;
		const res = await apiPost<PtySnapshot>('/admin/control/system', {
			action: 'harness_pty_status',
			session_id: sessionId,
			since_seq: sinceSeq,
			dry_run: true
		});
		if (res.ok) {
			applySnapshot(res.data);
		} else {
			errorMsg = res.message;
			clearPoll();
		}
	}

	async function startPty(installPrereqs: boolean): Promise<void> {
		if (!target) return;
		clearPoll();
		status = 'starting';
		errorMsg = null;
		transcript = '';
		sinceSeq = 0;
		const res = await apiPost<PtySnapshot>('/admin/control/system', {
			action: 'harness_pty_start',
			harness: target.id,
			install_prereqs: installPrereqs,
			auto_answer_routine: true,
			accept_license: licenseAccepted,
			dry_run: false
		});
		if (!res.ok) {
			status = 'failed';
			errorMsg = res.message;
			return;
		}
		applySnapshot(res.data);
		if (res.data.status === 'running' || res.data.status === 'awaiting_input') {
			pollTimer = setInterval(() => void pollOnce(), 450);
		}
	}

	$effect(() => {
		const id = target?.id ?? '';
		if (!id) {
			clearPoll();
			if (sessionId && (status === 'running' || status === 'awaiting_input')) {
				cancelBackendSessionFireAndForget(sessionId);
			}
			sessionId = '';
			launchedForId = '';
			return;
		}
		if (id !== launchedForId) {
			if (sessionId && (status === 'running' || status === 'awaiting_input')) {
				cancelBackendSessionFireAndForget(sessionId);
			}
			launchedForId = id;
			sessionId = '';
			transcript = '';
			errorMsg = null;
			wireAction = null;
			licenseAccepted = Boolean(target?.consent_recorded);
			if (target?.requires_explicit_consent && !target?.consent_recorded) {
				status = 'awaiting_license';
			} else if ((target?.missing_prereqs?.length ?? 0) > 0) {
				status = 'awaiting_prereqs';
			} else {
				void startPty(false);
			}
		}
	});

	async function sendInput(payload: {
		input?: string;
		secret_ref?: string;
		ephemeral_secret?: boolean;
	}): Promise<void> {
		if (!sessionId || sendingInput) return;
		sendingInput = true;
		const res = await apiPost<PtySnapshot>('/admin/control/system', {
			action: 'harness_pty_input',
			session_id: sessionId,
			...payload,
			dry_run: false
		});
		sendingInput = false;
		lineInput = '';
		oneTimeSecret = '';
		if (res.ok) {
			void pollOnce();
		} else {
			errorMsg = res.message;
		}
	}

	async function cancelSession(): Promise<void> {
		if (!sessionId) {
			onClose();
			return;
		}
		clearPoll();
		await apiPost('/admin/control/system', {
			action: 'harness_pty_cancel',
			session_id: sessionId,
			dry_run: false
		});
		status = 'cancelled';
	}
	function handleClose(): void {
		if (sessionId && (status === 'running' || status === 'awaiting_input')) {
			cancelBackendSessionFireAndForget(sessionId);
		}
		clearPoll();
		sessionId = '';
		onClose();
	}
</script>

{#if target}
	<div
		data-testid="harness-pty-drawer"
		class="flex min-w-0 flex-col gap-2.5 rounded-lg border border-primary/45 bg-base-200/80 p-3 text-xs"
	>
		<div class="flex min-w-0 flex-wrap items-center justify-between gap-2">
			<div class="flex min-w-0 flex-wrap items-center gap-2">
				<span class="font-semibold text-base-content [overflow-wrap:anywhere]">
					Interactive Installer: {target.name} (<span class="font-mono">{target.id}</span>)
				</span>
				<span class="badge badge-xs border font-mono {status === 'succeeded' ? 'border-success/45 bg-success/15 text-success' : status === 'failed' ? 'border-error/45 bg-error/15 text-error' : 'border-info/45 bg-info/15 text-info'}">
					{status} ({stage})
				</span>
				{#if wireAction}
					<span class="badge badge-xs border border-success/45 bg-success/15 font-mono text-success">
						auto-wired ({wireAction})
					</span>
				{/if}
			</div>
			<div class="flex flex-wrap items-center gap-1.5">
				{#if status === 'running' || status === 'awaiting_input'}
					<button type="button" class="btn btn-outline btn-warning btn-xs" onclick={() => void cancelSession()}>
						Cancel Install
					</button>
				{/if}
				<button type="button" class="btn btn-ghost btn-xs" onclick={handleClose}>Close</button>
			</div>
		</div>

		{#if target.install_cmd}
			<div class="font-mono text-[11px] text-base-content/65 [overflow-wrap:anywhere]">
				command: {target.install_cmd}
			</div>
		{/if}

		{#if status === 'awaiting_license'}
			<div class="flex min-w-0 flex-col gap-2 rounded-md border border-warning/45 bg-warning/15 p-2.5">
				<div class="min-w-0 text-[11px] [overflow-wrap:anywhere]">
					<strong>Third-Party License &amp; Terms Acknowledgement Required:</strong>
					{target.name} (<span class="font-mono">{target.licensing?.spdx_id ?? 'Custom'}</span>,
					{target.licensing?.copyright_owner ?? 'Upstream Author'}) is fetched directly from upstream by your machine.
					{target.licensing?.tos_notice ?? 'Review and accept upstream license and Terms of Service before installing.'}
				</div>
				<div class="flex min-w-0 flex-wrap items-center justify-between gap-2">
					<label class="flex min-w-0 cursor-pointer items-center gap-2 text-[11px]">
						<input
							type="checkbox"
							data-testid="pty-accept-license-checkbox"
							bind:checked={licenseAccepted}
							class="checkbox checkbox-warning checkbox-xs"
						/>
						<span class="[overflow-wrap:anywhere]">I accept the upstream third-party license and Terms of Service</span>
					</label>
					<button
						type="button"
						data-testid="confirm-pty-license-btn"
						disabled={!licenseAccepted}
						class="btn btn-warning btn-xs"
						onclick={() => {
							if ((target?.missing_prereqs?.length ?? 0) > 0) {
								status = 'awaiting_prereqs';
							} else {
								void startPty(false);
							}
						}}
					>
						Continue Install
					</button>
				</div>
			</div>
		{:else if status === 'awaiting_prereqs'}
			<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-md border border-warning/45 bg-warning/15 p-2.5">
				<div class="min-w-0 text-[11px] [overflow-wrap:anywhere]">
					<strong>Stage 1 Prerequisite Consent Required:</strong> Missing runtime(s):
					<span class="font-mono">{target.missing_prereqs.join(', ')}</span>.
					Approve installing missing prerequisites and {target.name}?
				</div>
				<button
					type="button"
					data-testid="confirm-pty-prereqs-btn"
					class="btn btn-primary btn-xs"
					onclick={() => void startPty(true)}
				>
					Install Prerequisites + {target.name}
				</button>
			</div>
		{:else}
			<pre class="m-0 max-h-56 min-h-20 overflow-y-auto rounded-md border border-base-300 bg-base-100 p-2.5 font-mono text-[11px] whitespace-pre-wrap [overflow-wrap:anywhere]">{transcript || 'Starting interactive PTY session...'}</pre>

			{#if promptState.kind === 'ephemeral_sudo'}
				<div class="flex min-w-0 flex-col gap-1.5 rounded-md border border-warning/50 bg-warning/15 p-2.5">
					<div class="text-[11px] font-semibold text-warning [overflow-wrap:anywhere]">
						OS Sudo Password Prompt (Human-Only; Never Persisted or Exposed to Agents): {promptState.prompt_line}
					</div>
					<div class="flex min-w-0 flex-wrap items-center gap-2">
						<input
							type="password"
							bind:value={oneTimeSecret}
							placeholder="One-time sudo password"
							class="input input-bordered input-xs min-w-0 flex-1 font-mono"
						/>
						<button
							type="button"
							disabled={sendingInput || !oneTimeSecret}
							class="btn btn-warning btn-xs"
							onclick={() => void sendInput({ input: oneTimeSecret, ephemeral_secret: true })}
						>
							Send One-Time Password
						</button>
					</div>
				</div>
			{:else if promptState.kind === 'secret_token'}
				<div class="flex min-w-0 flex-col gap-1.5 rounded-md border border-info/45 bg-info/10 p-2.5">
					<div class="text-[11px] font-semibold [overflow-wrap:anywhere]">
						Credential Prompt Detected: {promptState.prompt_line}
					</div>
					<div class="flex min-w-0 flex-wrap items-center gap-2">
						{#if storedSecrets.length > 0}
							<select
								bind:value={selectedSecretRef}
								class="select select-bordered select-xs font-mono"
							>
								<option value="">Select stored secret_ref...</option>
								{#each storedSecrets as s (s.name)}
									<option value={s.name}>{s.name} ({s.backend})</option>
								{/each}
							</select>
							<button
								type="button"
								disabled={sendingInput || !selectedSecretRef}
								class="btn btn-primary btn-xs"
								onclick={() => void sendInput({ secret_ref: selectedSecretRef })}
							>
								Inject Blind Secret
							</button>
						{/if}
						<input
							type="password"
							bind:value={oneTimeSecret}
							placeholder="Or enter one-time hidden token"
							class="input input-bordered input-xs min-w-0 flex-1 font-mono"
						/>
						<button
							type="button"
							disabled={sendingInput || !oneTimeSecret}
							class="btn btn-outline btn-xs"
							onclick={() => void sendInput({ input: oneTimeSecret, ephemeral_secret: true })}
						>
							Send One-Time Token
						</button>
					</div>
				</div>
			{:else if status === 'running' || status === 'awaiting_input'}
				<div class="flex min-w-0 flex-wrap items-center gap-1.5">
					{#if promptState.prompt_line}
						<span class="w-full font-mono text-[11px] text-warning [overflow-wrap:anywhere]">
							Prompt: {promptState.prompt_line}
						</span>
					{/if}
					<button
						type="button"
						disabled={sendingInput}
						class="btn btn-outline btn-xs"
						onclick={() => void sendInput({ input: 'y' })}
					>
						Yes (y)
					</button>
					<button
						type="button"
						disabled={sendingInput}
						class="btn btn-outline btn-xs"
						onclick={() => void sendInput({ input: 'n' })}
					>
						No (n)
					</button>
					<input
						type="text"
						bind:value={lineInput}
						placeholder="Send custom installer input..."
						onkeydown={(e) => {
							if (e.key === 'Enter') void sendInput({ input: lineInput });
						}}
						class="input input-bordered input-xs min-w-0 flex-1 font-mono"
					/>
					<button
						type="button"
						disabled={sendingInput}
						class="btn btn-primary btn-xs"
						onclick={() => void sendInput({ input: lineInput })}
					>
						Send
					</button>
				</div>
			{/if}
		{/if}

		{#if errorMsg}
			<div class="rounded-md border border-error/45 bg-error/15 p-2 text-[11px] text-error [overflow-wrap:anywhere]">
				{errorMsg}
			</div>
		{/if}
	</div>
{/if}
