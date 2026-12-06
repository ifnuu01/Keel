<script lang="ts">
	import { Eye, EyeOff } from 'lucide-svelte';
	import type { RegistryLoginInput } from '$lib/ipc/client';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface Props {
		open: boolean;
		submitting?: boolean;
		initialHost?: string;
		onClose: () => void;
		onSubmit: (input: RegistryLoginInput) => Promise<void> | void;
	}

	let {
		open,
		submitting = false,
		initialHost = '',
		onClose,
		onSubmit
	}: Props = $props();

	let serverAddress = $state<string>('ghcr.io');
	let username = $state<string>('');
	let secret = $state<string>('');
	let showSecret = $state<boolean>(false);
	let validationError = $state<string | null>(null);
	let hostInputEl = $state<HTMLInputElement | null>(null);

	$effect(() => {
		if (!open) return;
		serverAddress = initialHost.trim() || 'ghcr.io';
		username = '';
		secret = '';
		showSecret = false;
		validationError = null;
		const rafId =
			typeof requestAnimationFrame !== 'undefined'
				? requestAnimationFrame(() => hostInputEl?.focus())
				: 0;
		const unregister = navStore.registerOverlay(
			'registry-login-modal',
			OVERLAY_PRIORITY.FORM_MODAL,
			() => {
				if (!submitting) onClose();
			}
		);
		return () => {
			if (rafId && typeof cancelAnimationFrame !== 'undefined') {
				cancelAnimationFrame(rafId);
			}
			unregister();
		};
	});

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		const trimmedServer = serverAddress.trim();
		const trimmedUser = username.trim();
		const trimmedSecret = secret.trim();

		if (!trimmedServer) {
			validationError = 'Registry host is required.';
			return;
		}
		if (/\s/.test(trimmedServer)) {
			validationError = 'Registry host cannot contain whitespace.';
			return;
		}
		if (!trimmedUser) {
			validationError = 'Username is required.';
			return;
		}
		if (!trimmedSecret) {
			validationError = 'Personal Access Token / Password is required.';
			return;
		}

		validationError = null;
		const payload: RegistryLoginInput = {
			serverAddress: trimmedServer,
			username: trimmedUser,
			secret: trimmedSecret,
			label: null
		};
		// Clear secret from component state immediately upon handoff
		secret = '';
		showSecret = false;
		await onSubmit(payload);
	}

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget && !submitting) {
			onClose();
		}
	}
</script>

{#if open}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="k-modal-backdrop px-4" onclick={handleBackdropClick}>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="registry-login-modal-title"
			class="k-modal flex max-h-[86vh] w-full max-w-[480px] flex-col overflow-hidden"
		>
			<form onsubmit={handleSubmit} class="flex min-h-0 flex-1 flex-col">
			<div class="flex items-start justify-between gap-3 border-b border-[var(--k-border)] px-5 py-4">
				<div>
					<h2 id="registry-login-modal-title" class="text-[15.5px] font-bold tracking-tight">
						Sign In to Container Registry
					</h2>
					<p class="mt-0.5 text-[12.5px] leading-relaxed text-[var(--k-muted)]">
						Credentials are stored securely inside Windows Credential Manager (never plaintext).
					</p>
				</div>
				<button
					type="button"
					onclick={onClose}
					disabled={submitting}
					class="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					aria-label="Close modal"
				>
					<svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round">
						<path d="M2 2l8 8M10 2l-8 8" />
					</svg>
				</button>
			</div>

			<div class="k-vscroll space-y-3.5 overflow-y-auto p-5 text-[12.5px]">
				<div class="space-y-1">
					<label for="reg-host" class="block text-[11.5px] text-[var(--k-muted)]">
						Registry Host
					</label>
					<input
						bind:this={hostInputEl}
						id="reg-host"
						type="text"
						required
						bind:value={serverAddress}
						placeholder="ghcr.io"
						disabled={submitting}
						class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] outline-none focus:border-[var(--k-text)]"
					/>
				</div>

				<div class="space-y-1">
					<label for="reg-user" class="block text-[11.5px] text-[var(--k-muted)]">
						Username
					</label>
					<input
						id="reg-user"
						type="text"
						required
						autocomplete="username"
						bind:value={username}
						placeholder="rivol"
						disabled={submitting}
						class="w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 outline-none focus:border-[var(--k-text)]"
					/>
				</div>

				<div class="space-y-1">
					<label for="reg-token" class="block text-[11.5px] text-[var(--k-muted)]">
						Personal Access Token / Password
					</label>
					<div class="relative flex items-center">
						<input
							id="reg-token"
							type={showSecret ? 'text' : 'password'}
							required
							autocomplete="current-password"
							bind:value={secret}
							placeholder="ghp_... or dckr_pat_..."
							disabled={submitting}
							class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] py-1.5 pr-9 pl-2.5 text-[12px] outline-none focus:border-[var(--k-text)]"
						/>
						<button
							type="button"
							aria-label={showSecret ? 'Hide token' : 'Show token'}
							onclick={() => (showSecret = !showSecret)}
							class="absolute right-2 flex h-6 w-6 items-center justify-center rounded text-[var(--k-muted)] hover:text-[var(--k-text)]"
						>
							{#if showSecret}
								<EyeOff size={14} />
							{:else}
								<Eye size={14} />
							{/if}
						</button>
					</div>
				</div>

				{#if validationError}
					<div
						role="alert"
						class="rounded-[8px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3 py-2 text-[12px] text-[var(--k-danger)]"
					>
						{validationError}
					</div>
				{/if}
			</div>

			<div class="flex items-center justify-end gap-2 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5 py-3.5">
				<button
					type="button"
					onclick={onClose}
					disabled={submitting}
					class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
				>
					Cancel
				</button>
				<button
					type="submit"
					disabled={submitting}
					class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
				>
					{submitting ? 'Saving...' : 'Sign In'}
				</button>
			</div>
			</form>
		</div>
	</div>
{/if}
