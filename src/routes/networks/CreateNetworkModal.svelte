<script lang="ts">
	import CustomDropdown, {
		type DropdownOption
	} from '$lib/components/shared/CustomDropdown.svelte';
	import type { CreateNetworkSpec } from '$lib/ipc/client';
	import { validateCidrClient } from '$lib/stores/buildsNetworks.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface Props {
		open: boolean;
		submitting?: boolean;
		existingNames?: string[];
		onClose: () => void;
		onSubmit: (spec: CreateNetworkSpec) => Promise<void> | void;
	}

	let {
		open,
		submitting = false,
		existingNames = [],
		onClose,
		onSubmit
	}: Props = $props();

	type NetworkDriver = 'bridge' | 'macvlan' | 'ipvlan';

	const driverOptions: readonly DropdownOption<NetworkDriver>[] = [
		{ value: 'bridge', label: 'bridge' },
		{ value: 'macvlan', label: 'macvlan' },
		{ value: 'ipvlan', label: 'ipvlan' }
	];

	let name = $state<string>('backend_mesh');
	let driver = $state<NetworkDriver>('bridge');
	let subnet = $state<string>('172.26.0.0/16');
	let submitError = $state<string | null>(null);
	let nameInputEl = $state<HTMLInputElement | null>(null);

	const cidrError = $derived<string | null>(validateCidrClient(subnet));

	$effect(() => {
		if (!open) return;
		name = 'backend_mesh';
		driver = 'bridge';
		subnet = '172.26.0.0/16';
		submitError = null;
		queueMicrotask(() => {
			nameInputEl?.focus();
		});
		return navStore.registerOverlay('create-network-modal', OVERLAY_PRIORITY.FORM_MODAL, onClose);
	});

	function deriveGateway(cidrValue: string): string | null {
		if (!cidrValue) return null;
		if (cidrValue.includes('.0/')) {
			return cidrValue.replace('.0/16', '.1').replace('.0/24', '.1');
		}
		return null;
	}

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		const sanitizedName = name.trim().replace(/\s+/g, '_');
		if (!sanitizedName) {
			submitError = 'Network name is required.';
			return;
		}
		if (['bridge', 'host', 'none'].includes(sanitizedName.toLowerCase())) {
			submitError = `'${sanitizedName}' is a reserved built-in Docker network name.`;
			return;
		}
		if (existingNames.some((n) => n.toLowerCase() === sanitizedName.toLowerCase())) {
			submitError = `Network "${sanitizedName}" already exists.`;
			return;
		}
		if (cidrError) {
			submitError = cidrError;
			return;
		}

		submitError = null;
		const resolvedSubnet = subnet.trim() || '172.26.0.0/16';
		await onSubmit({
			name: sanitizedName,
			driver,
			subnet: resolvedSubnet,
			gateway: deriveGateway(resolvedSubnet),
			internal: false,
			attachable: true
		});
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
			aria-labelledby="create-network-modal-title"
			class="k-modal flex max-h-[86vh] w-full max-w-[480px] flex-col overflow-hidden"
		>
			<form class="flex min-h-0 flex-1 flex-col overflow-hidden" onsubmit={handleSubmit}>
			<div class="flex items-start justify-between gap-3 border-b border-[var(--k-border)] px-5 py-4">
				<div>
					<h2
						id="create-network-modal-title"
						class="text-[15.5px] font-bold tracking-tight text-[var(--k-text-primary)]"
					>
						Create Network
					</h2>
					<p class="mt-0.5 text-[12.5px] leading-relaxed text-[var(--k-muted)]">
						Create an isolated bridge network for container DNS communication.
					</p>
				</div>
				<button
					type="button"
					aria-label="Close modal"
					disabled={submitting}
					class="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text-primary)]"
					onclick={onClose}
				>
					<svg
						width="12"
						height="12"
						viewBox="0 0 12 12"
						fill="none"
						stroke="currentColor"
						stroke-width="1.4"
						stroke-linecap="round"
					>
						<path d="M2 2l8 8M10 2l-8 8" />
					</svg>
				</button>
			</div>

			<div class="k-vscroll space-y-3.5 overflow-y-auto p-5 text-[12.5px]">
				<div class="space-y-1">
					<label for="net-name" class="block text-[11.5px] text-[var(--k-muted)]">
						Network Name
					</label>
					<input
						bind:this={nameInputEl}
						id="net-name"
						type="text"
						required
						bind:value={name}
						disabled={submitting}
						class="w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[var(--k-text-primary)] outline-none transition-colors focus:border-[var(--k-text)] disabled:opacity-60"
					/>
				</div>

				<div class="grid grid-cols-2 gap-3">
					<div class="space-y-1">
						<span class="block text-[11.5px] text-[var(--k-muted)]">
							Driver
						</span>
						<CustomDropdown
							options={driverOptions}
							bind:value={driver}
							ariaLabel="Network Driver"
							disabled={submitting}
							class="w-full"
						/>
					</div>

					<div class="space-y-1">
						<label for="net-subnet" class="block text-[11.5px] text-[var(--k-muted)]">
							Subnet CIDR
						</label>
						<input
							id="net-subnet"
							type="text"
							bind:value={subnet}
							disabled={submitting}
							class="font-keel-code w-full rounded-[7px] border bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text-primary)] outline-none transition-colors disabled:opacity-60 {cidrError
								? 'border-[var(--k-danger)]'
								: 'border-[var(--k-border-strong)] focus:border-[var(--k-text)]'}"
						/>
						{#if cidrError}
							<span class="block text-[11px] text-[var(--k-danger)]">{cidrError}</span>
						{/if}
					</div>
				</div>

				{#if submitError}
					<div
						role="alert"
						class="rounded-[7px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3 py-2 text-[12px] text-[var(--k-danger)]"
					>
						{submitError}
					</div>
				{/if}
			</div>

			<div class="flex items-center justify-end gap-2 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5 py-3.5">
				<button
					type="button"
					class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
					disabled={submitting}
					onclick={onClose}
				>
					Cancel
				</button>
				<button
					type="submit"
					class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
					disabled={submitting || Boolean(cidrError)}
				>
					{submitting ? 'Creating...' : 'Create Network'}
				</button>
			</div>
			</form>
		</div>
	</div>
{/if}
