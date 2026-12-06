<script lang="ts">
	import { goto } from '$app/navigation';
	import { onMount } from 'svelte';
	import { AlertCircle, Network, Plus, RefreshCw } from 'lucide-svelte';
	import PageHeader from '$lib/components/layout/PageHeader.svelte';
	import EmptyState from '$lib/components/shared/EmptyState.svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import { keelClient, type CreateNetworkSpec } from '$lib/ipc/client';
	import type { ContainerState, NetworkEndpoint, NetworkSummary } from '$lib/ipc/contracts';
	import { buildsNetworksStore } from '$lib/stores/buildsNetworks.svelte';
	import { containersStore } from '$lib/stores/containers.svelte';
	import { engineStore } from '$lib/stores/engine.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';
	import CreateNetworkModal from './CreateNetworkModal.svelte';

	let createModalOpen = $state<boolean>(false);
	let selectedIds = $state<string[]>([]);
	let containerStates = $state<Record<string, ContainerState>>({});

	function isTauriRuntime(): boolean {
		return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
	}

	async function loadNetworksAndEndpoints(): Promise<void> {
		await buildsNetworksStore.loadNetworks();
		if (isTauriRuntime()) {
			try {
				const list = await keelClient.listContainers(true);
				const nextMap: Record<string, ContainerState> = {};
				for (const c of list) {
					nextMap[c.id] = c.state;
				}
				containerStates = nextMap;
			} catch {
				// Non-fatal: dot defaults gracefully when container list is unavailable
			}
		} else {
			const nextMap: Record<string, ContainerState> = {};
			for (const c of containersStore.containers) {
				nextMap[c.id] = c.state;
			}
			containerStates = nextMap;
		}
	}

	onMount(() => {
		void loadNetworksAndEndpoints();
	});

	const activeQuery = $derived(navStore.getPageFilter('networks'));
	const normalizedQuery = $derived(activeQuery.trim().toLowerCase());
	const online = $derived(engineStore.engineOnline);

	const filteredNetworks = $derived.by(() => {
		return buildsNetworksStore.networks.filter((net) => {
			if (!normalizedQuery) return true;
			const attachedNames = net.endpoints.map((ep) => ep.containerName).join(' ');
			return `${net.name} ${net.driver} ${net.subnet ?? ''} ${attachedNames}`
				.toLowerCase()
				.includes(normalizedQuery);
		});
	});

	const unusedNetCount = $derived(
		buildsNetworksStore.networks.filter((n) => !n.isBuiltIn && n.endpoints.length === 0).length
	);
	const visibleIds = $derived(filteredNetworks.map((n) => n.id));
	const selIds = $derived(
		selectedIds.filter((id) => buildsNetworksStore.networks.some((n) => n.id === id))
	);
	const allSelected = $derived(
		visibleIds.length > 0 && visibleIds.every((id) => selIds.includes(id))
	);
	const isPartial = $derived(selIds.length > 0 && !allSelected);

	function statusDot(endpoint: NetworkEndpoint): string {
		const st = containerStates[endpoint.containerId];
		if (st === 'running') return 'bg-[var(--k-running)]';
		if (st === 'paused') return 'bg-[var(--k-paused)]';
		if (st) return 'bg-[var(--k-muted)] opacity-45';
		return 'bg-[var(--k-running)]';
	}

	function toggleSelect(id: string): void {
		if (selIds.includes(id)) {
			selectedIds = selIds.filter((item) => item !== id);
		} else {
			selectedIds = [...selIds, id];
		}
	}

	function toggleSelectAll(): void {
		const anySelected = visibleIds.some((id) => selIds.includes(id));
		if (anySelected) {
			selectedIds = selIds.filter((id) => !visibleIds.includes(id));
		} else {
			selectedIds = [...new Set([...selIds, ...visibleIds])];
		}
	}

	function jumpToContainerInspector(endpoint: NetworkEndpoint): void {
		navStore.requestContainerAction({
			type: 'inspect',
			containerId: endpoint.containerId,
			containerName: endpoint.containerName
		});
		void goto('/containers');
	}

	async function handleCreateNetwork(spec: CreateNetworkSpec): Promise<void> {
		const created = await buildsNetworksStore.createNetwork(spec);
		if (created) {
			createModalOpen = false;
		}
	}

	async function handleRemoveSingle(network: NetworkSummary): Promise<void> {
		if (network.isBuiltIn) {
			navStore.pushToast({
				tone: 'danger',
				title: `Cannot remove built-in network "${network.name}"`,
				detail: 'Docker requires bridge, host, and none networks.'
			});
			return;
		}
		if (network.endpoints.length > 0) {
			navStore.pushToast({
				tone: 'danger',
				title: `409 Conflict: network "${network.name}" has active endpoints (${network.endpoints.map((ep) => ep.containerName).join(', ')})`
			});
			return;
		}
		const accepted = await navStore.confirm({
			title: `Remove network ${network.name}?`,
			message: `Subnet ${network.subnet ?? '-'} will be deleted from Docker Engine.`,
			confirmLabel: 'Confirm',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		const removed = await buildsNetworksStore.removeNetwork(network);
		if (removed) {
			selectedIds = selIds.filter((id) => id !== network.id);
		}
	}

	async function handleBulkRemove(): Promise<void> {
		if (selIds.length === 0) return;
		const blocked = buildsNetworksStore.networks.filter(
			(n) => selIds.includes(n.id) && (n.isBuiltIn || n.endpoints.length > 0)
		);
		const removable = buildsNetworksStore.networks.filter(
			(n) => selIds.includes(n.id) && !n.isBuiltIn && n.endpoints.length === 0
		);
		if (removable.length === 0) {
			navStore.pushToast({
				tone: 'danger',
				title: `Selected networks are built-in or still attached (${blocked.map((b) => b.name).join(', ')})`
			});
			return;
		}

		const accepted = await navStore.confirm({
			title: `Remove ${removable.length} network${removable.length > 1 ? 's' : ''}?`,
			message: blocked.length
				? `${blocked.length} built-in/in-use network(s) will be safely skipped.`
				: 'All selected custom networks are currently unused.',
			confirmLabel: 'Confirm',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		await buildsNetworksStore.removeNetworksBulk(removable.map((n) => n.id));
		selectedIds = [];
	}

	async function handlePruneUnused(): Promise<void> {
		const unused = buildsNetworksStore.networks.filter(
			(n) => !n.isBuiltIn && n.endpoints.length === 0
		);
		if (unused.length === 0) {
			navStore.pushToast({
				tone: 'info',
				title: 'No unused custom networks to prune'
			});
			return;
		}

		const accepted = await navStore.confirm({
			title: `Prune ${unused.length} unused network${unused.length > 1 ? 's' : ''}?`,
			message:
				'Built-in networks (bridge, host, none) and networks attached to containers are always skipped.',
			confirmLabel: 'Confirm',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		await buildsNetworksStore.pruneUnusedNetworks();
		selectedIds = [];
	}
</script>

<PageHeader title="Networks" description="Bridge subnets and container network endpoints.">
	{#snippet actions()}
		<div class="flex items-center gap-2">
			<button
				type="button"
				disabled={!online}
				class="k-btn btn-primary h-8 px-3.5 text-[12.5px]"
				onclick={() => (createModalOpen = true)}
			>
				+ Create Network
			</button>
			<button
				type="button"
				disabled={unusedNetCount === 0 || buildsNetworksStore.pruningNetworks || !online}
				class="k-btn btn-danger h-8 px-3 text-[12.5px] disabled:opacity-40"
				onclick={() => void handlePruneUnused()}
			>
				{buildsNetworksStore.pruningNetworks
					? 'Pruning...'
					: `Prune Unused (${unusedNetCount})`}
			</button>
		</div>
	{/snippet}
</PageHeader>

<div class="k-vscroll min-w-0 flex-1 space-y-5 overflow-y-auto px-6 py-7 md:px-10">
	{#if activeQuery}
		<div class="flex items-center justify-between gap-2 px-1">
			<span
				class="inline-flex items-center gap-1.5 rounded-full border border-[var(--k-border)] bg-[var(--k-surface)] px-2.5 py-1 text-[11.5px] text-[var(--k-muted)]"
			>
				Filter: <span class="font-medium text-[var(--k-text)]">{activeQuery}</span>
				<button
					type="button"
					aria-label="Clear filter"
					class="ml-0.5 hover:text-[var(--k-text)]"
					onclick={() => navStore.clearPageFilter('networks')}
				>
					&times;
				</button>
			</span>
		</div>
	{/if}

	{#if buildsNetworksStore.lastNetworksError}
		<div
			class="flex items-center justify-between gap-2 rounded-[10px] border border-[var(--k-border)] bg-[var(--k-paused-bg)] px-4 py-2.5 text-[12px] text-[var(--k-paused)]"
		>
			<div class="flex items-center gap-2">
				<AlertCircle size={14} />
				<span>{buildsNetworksStore.lastNetworksError}</span>
			</div>
			<button
				type="button"
				class="k-btn btn-calm px-2.5 py-1 text-[11.5px]"
				onclick={() => void loadNetworksAndEndpoints()}
			>
				<RefreshCw size={12} />
				Retry
			</button>
		</div>
	{/if}

	{#if (!buildsNetworksStore.hasLoadedNetworks || buildsNetworksStore.loadingNetworks) && buildsNetworksStore.networks.length === 0}
		<SkeletonRows variant="table" rows={5} columns={5} />
	{:else if buildsNetworksStore.networks.length > 0 || activeQuery}
		<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden">
			<div class="flex items-center justify-between gap-3 bg-[var(--k-surface-sub)] px-5 py-2.5">
				<label
					class="-my-2.5 -ml-5 inline-flex cursor-pointer select-none items-center gap-3 self-stretch py-2.5 pr-4 pl-5 transition-colors hover:bg-[var(--k-surface-hover)]/45"
				>
					<input
						type="checkbox"
						class="k-check"
						class:is-partial={isPartial}
						checked={allSelected}
						onchange={toggleSelectAll}
						aria-label="Toggle select all networks"
					/>
					<span
						class="tabular-nums text-[12px] {selIds.length
							? 'font-semibold text-[var(--k-text)]'
							: 'font-medium text-[var(--k-muted)]'}"
					>
						{selIds.length ? `${selIds.length} selected` : `Select all (${visibleIds.length})`}
					</span>
				</label>
				<button
					type="button"
					disabled={selIds.length === 0 || !online}
					class="k-btn btn-danger px-3 py-1 text-[12px] disabled:pointer-events-none disabled:opacity-40"
					onclick={() => void handleBulkRemove()}
				>
					Remove{selIds.length ? ` (${selIds.length})` : ''}
				</button>
			</div>

			{#if filteredNetworks.length > 0}
				{#each filteredNetworks as net (net.id)}
					{@const isChecked = selIds.includes(net.id)}
					{@const blocked = net.isBuiltIn || net.endpoints.length > 0}
					<!-- svelte-ignore a11y_click_events_have_key_events -->
					<!-- svelte-ignore a11y_no_static_element_interactions -->
					<div
						onclick={() => toggleSelect(net.id)}
						class="flex cursor-pointer flex-wrap items-center justify-between gap-3 px-5 py-4 transition-colors hover:bg-[var(--k-surface-sub)] {isChecked
							? 'bg-[var(--k-row-selected)]'
							: ''}"
					>
						<div class="flex min-w-0 flex-1 items-center self-stretch">
							<!-- svelte-ignore a11y_click_events_have_key_events -->
							<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
							<label
								onclick={(e) => e.stopPropagation()}
								class="-my-4 -ml-5 flex cursor-pointer items-center self-stretch pr-3 pl-5 transition-colors hover:bg-[var(--k-surface-hover)]/45"
								aria-label="Select network {net.name}"
							>
								<input
									type="checkbox"
									class="k-check"
									checked={isChecked}
									onchange={() => toggleSelect(net.id)}
								/>
							</label>
							<div class="min-w-0 flex-1 space-y-1">
								<div class="flex flex-wrap items-center gap-2">
									<span class="text-[13.5px] font-semibold">{net.name}</span>
									<span
										class="rounded-[5px] bg-[var(--k-surface-hover)] px-2 py-0.5 text-[11px] font-medium text-[var(--k-muted)]"
									>
										{net.driver}
									</span>
									{#if net.isBuiltIn}
										<span
											class="rounded-[5px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-2 py-0.5 text-[11px] font-medium text-[var(--k-muted)]"
										>
											Built-in
										</span>
									{:else if net.endpoints.length > 0}
										<span
											class="rounded-[5px] bg-[var(--k-running-bg)] px-2 py-0.5 text-[11px] font-medium text-[var(--k-running)]"
										>
											In Use · {net.endpoints.length}
										</span>
									{:else}
										<span
											class="rounded-[5px] bg-[var(--k-surface-hover)] px-2 py-0.5 text-[11px] font-medium text-[var(--k-muted)]"
										>
											Unused
										</span>
									{/if}
								</div>
								<div class="tabular-nums flex flex-wrap items-center gap-2 text-[12px] text-[var(--k-muted)]">
									<span>Subnet <span class="font-keel-code">{net.subnet ?? '-'}</span></span>
									<span>·</span>
									<span>Gateway <span class="font-keel-code">{net.gateway ?? '-'}</span></span>
								</div>
								{#if net.endpoints.length > 0}
									<div class="flex flex-wrap items-center gap-1.5 pt-1">
										{#each net.endpoints as ep (ep.containerId)}
											<button
												type="button"
												onclick={(e) => {
													e.stopPropagation();
													jumpToContainerInspector(ep);
												}}
												class="inline-flex items-center gap-1.5 rounded-[5px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-2 py-0.5 text-[11px] font-medium text-[var(--k-text)] transition-colors hover:border-[var(--k-border-strong)]"
											>
												<span class="h-1.5 w-1.5 rounded-full {statusDot(ep)}"></span>
												{ep.containerName}
											</button>
										{/each}
									</div>
								{/if}
							</div>
						</div>
						<button
							type="button"
							disabled={!online}
							onclick={(e) => {
								e.stopPropagation();
								void handleRemoveSingle(net);
							}}
							class="k-btn {blocked ? 'btn-calm opacity-75' : 'btn-danger'} px-3 py-1.5 text-[12.5px]"
						>
							Remove
						</button>
					</div>
				{/each}
			{:else}
				<EmptyState
					compact={true}
					title="No matching networks"
					description="Try clearing your search filter or create a new bridge network."
				>
					{#snippet icon()}
						<Network size={20} />
					{/snippet}
					{#snippet actions()}
						{#if activeQuery}
							<button
								type="button"
								class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
								onclick={() => navStore.clearPageFilter('networks')}
							>
								Clear Filter
							</button>
						{/if}
					{/snippet}
				</EmptyState>
			{/if}
		</div>
	{:else}
		<div class="k-card">
			<EmptyState
				compact={true}
				title={online ? 'No Docker networks found' : 'Docker Engine is offline'}
				description={online
					? 'Create a custom bridge network to isolate container-to-container traffic.'
					: 'Start or reconnect the Docker Engine to inspect Docker networks.'}
			>
				{#snippet icon()}
					<Network size={20} />
				{/snippet}
				{#snippet actions()}
					{#if online}
						<button
							type="button"
							class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
							onclick={() => (createModalOpen = true)}
						>
							<Plus size={14} />
							Create Network
						</button>
					{:else}
						<button
							type="button"
							class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
							onclick={() => void buildsNetworksStore.loadNetworks()}
						>
							<RefreshCw size={13} />
							Retry
						</button>
					{/if}
				{/snippet}
			</EmptyState>
		</div>
	{/if}
</div>

<CreateNetworkModal
	open={createModalOpen}
	submitting={buildsNetworksStore.creatingNetwork}
	existingNames={buildsNetworksStore.networks.map((n) => n.name)}
	onClose={() => (createModalOpen = false)}
	onSubmit={handleCreateNetwork}
/>
