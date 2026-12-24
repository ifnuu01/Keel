<script lang="ts">
	import { onMount } from 'svelte';
	import { AlertCircle, HardDrive, RefreshCw, ShieldAlert, X } from 'lucide-svelte';
	import PageHeader from '$lib/components/layout/PageHeader.svelte';
	import VolumeBackups from '$lib/components/volumes/VolumeBackups.svelte';
	import EmptyState from '$lib/components/shared/EmptyState.svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import type { VolumeSummary } from '$lib/ipc/contracts';
	import { engineStore } from '$lib/stores/engine.svelte';
	import {
		formatReclaimedSpace,
		formatSizeCompact,
		imagesVolumesStore
	} from '$lib/stores/imagesVolumes.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';
	import { volumeBackupsStore } from '$lib/stores/volumeBackups.svelte';

	let selectedNames = $state<string[]>([]);

	onMount(() => {
		void imagesVolumesStore.loadVolumes().then(() => imagesVolumesStore.loadVolumeSizes());
		void volumeBackupsStore.load();
		return imagesVolumesStore.startDeltaListener('volumes');
	});

	const activeQuery = $derived(navStore.getPageFilter('volumes'));
	const normalizedQuery = $derived(activeQuery.trim().toLowerCase());
	const online = $derived(engineStore.engineOnline);

	const filteredVolumes = $derived.by(() => {
		return imagesVolumesStore.volumes.filter((vol) => {
			if (!normalizedQuery) return true;
			const containers = imagesVolumesStore.getVolumeContainers(vol.name);
			return (
				`${vol.name} ${containers.join(' ')} ${vol.mountpoint}`
					.toLowerCase()
					.includes(normalizedQuery)
			);
		});
	});

	const unusedCount = $derived(imagesVolumesStore.unusedVolumes.length);
	const visibleIds = $derived(filteredVolumes.map((v) => v.name));
	const selIds = $derived(
		selectedNames.filter((name) => imagesVolumesStore.volumes.some((v) => v.name === name))
	);
	const allSelected = $derived(
		visibleIds.length > 0 && visibleIds.every((name) => selIds.includes(name))
	);
	const isPartial = $derived(selIds.length > 0 && !allSelected);

	function toggleSelect(name: string): void {
		if (selIds.includes(name)) {
			selectedNames = selIds.filter((item) => item !== name);
		} else {
			selectedNames = [...selIds, name];
		}
	}

	function toggleSelectAll(): void {
		const anySelected = visibleIds.some((name) => selIds.includes(name));
		if (anySelected) {
			selectedNames = selIds.filter((name) => !visibleIds.includes(name));
		} else {
			selectedNames = [...new Set([...selIds, ...visibleIds])];
		}
	}

	async function copyMountpoint(vol: VolumeSummary): Promise<void> {
		try {
			await navigator.clipboard.writeText(vol.mountpoint);
			navStore.pushToast({
				tone: 'info',
				title: 'Copied mountpoint',
				detail: vol.mountpoint,
				durationMs: 2200
			});
		} catch {
			navStore.pushToast({
				tone: 'warning',
				title: 'Clipboard unavailable',
				detail: vol.mountpoint
			});
		}
	}

	async function handleRemoveSingle(volume: VolumeSummary): Promise<void> {
		if (volume.inUse) {
			await imagesVolumesStore.removeVolume(volume);
			return;
		}

		const sizeLabel =
			volume.sizeBytes !== null ? ` (${formatSizeCompact(volume.sizeBytes)})` : '';
		const accepted = await navStore.confirm({
			title: `Remove volume '${volume.name}'?`,
			message: `Permanently delete unused volume '${volume.name}'${sizeLabel}? Stored data cannot be recovered.`,
			confirmLabel: 'Remove Volume',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		const removed = await imagesVolumesStore.removeVolume(volume);
		if (removed) {
			selectedNames = selIds.filter((item) => item !== volume.name);
		}
	}

	async function handleBulkRemove(): Promise<void> {
		const chosen = imagesVolumesStore.volumes.filter((v) => selIds.includes(v.name));
		if (chosen.length === 0) return;

		const removable = chosen.filter((v) => !v.inUse);
		const lockedCount = chosen.length - removable.length;
		if (removable.length === 0) {
			navStore.pushToast({
				tone: 'danger',
				title: `409 Conflict: Selected volume${chosen.length > 1 ? 's are' : ' is'} attached to containers`
			});
			return;
		}

		const skipNote = lockedCount
			? ` ${lockedCount} attached volume${lockedCount > 1 ? 's' : ''} will be skipped.`
			: '';
		const accepted = await navStore.confirm({
			title: `Remove ${removable.length} Volume${removable.length > 1 ? 's' : ''}?`,
			message: `Deletes unused selected volumes and their persistent ext4 data.${skipNote}`,
			confirmLabel: 'Confirm',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		await imagesVolumesStore.removeVolumesBulk(removable.map((v) => v.name));
		selectedNames = [];
	}

	async function handlePruneUnused(): Promise<void> {
		if (unusedCount === 0) return;
		const estimated =
			imagesVolumesStore.unusedVolumeBytes > 0
				? formatReclaimedSpace(imagesVolumesStore.unusedVolumeBytes)
				: '0 MB';

		const accepted = await navStore.confirm({
			title: `Prune ${unusedCount} Unused Volume${unusedCount > 1 ? 's' : ''}?`,
			message: `Deletes volumes not referenced by any container and reclaims ~${estimated}.`,
			confirmLabel: 'Confirm',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		await imagesVolumesStore.pruneUnusedVolumes();
		selectedNames = selIds.filter((name) =>
			imagesVolumesStore.volumes.some((v) => v.name === name)
		);
	}
</script>

<PageHeader title="Volumes" description="Persistent ext4 volumes for local containers.">
	{#snippet actions()}
		<button
			type="button"
			disabled={unusedCount === 0 || imagesVolumesStore.pruningVolumes || !online}
			class="k-btn btn-danger px-3.5 py-1.5 text-[12.5px] disabled:opacity-40"
			onclick={() => void handlePruneUnused()}
		>
			{imagesVolumesStore.pruningVolumes ? 'Pruning...' : `Prune Unused (${unusedCount})`}
		</button>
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
					onclick={() => navStore.clearPageFilter('volumes')}
				>
					&times;
				</button>
			</span>
		</div>
	{/if}

	{#if imagesVolumesStore.blockingVolumeError}
		<div
			role="alert"
			class="flex items-center justify-between gap-2 rounded-[10px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-4 py-2.5 text-[12px] text-[var(--k-danger)]"
		>
			<div class="flex min-w-0 items-center gap-2">
				<ShieldAlert size={14} class="shrink-0" />
				<span class="truncate">
					<strong>Protected Volume:</strong> {imagesVolumesStore.blockingVolumeError.detail}
				</span>
			</div>
			<button
				type="button"
				aria-label="Dismiss protected volume notice"
				class="rounded p-1 hover:bg-[var(--k-surface-hover)]"
				onclick={() => imagesVolumesStore.clearBlockingVolumeError()}
			>
				<X size={13} />
			</button>
		</div>
	{/if}

	{#if imagesVolumesStore.lastVolumesError}
		<div
			class="flex items-center justify-between gap-2 rounded-[10px] border border-[var(--k-border)] bg-[var(--k-paused-bg)] px-4 py-2.5 text-[12px] text-[var(--k-paused)]"
		>
			<div class="flex items-center gap-2">
				<AlertCircle size={14} />
				<span>{imagesVolumesStore.lastVolumesError}</span>
			</div>
			<button
				type="button"
				class="k-btn btn-calm px-2.5 py-1 text-[11.5px]"
				onclick={() => void imagesVolumesStore.loadVolumes(true)}
			>
				<RefreshCw size={12} />
				Retry
			</button>
		</div>
	{/if}

	{#if (!imagesVolumesStore.hasLoadedVolumes || imagesVolumesStore.loadingVolumes) && imagesVolumesStore.volumes.length === 0}
		<SkeletonRows variant="table" rows={5} columns={4} />
	{:else if imagesVolumesStore.volumes.length > 0}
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
						aria-label="Toggle select all volumes"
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

			{#if filteredVolumes.length > 0}
				{#each filteredVolumes as vol (vol.name)}
					{@const blockers = imagesVolumesStore.getVolumeContainers(vol.name)}
					{@const isChecked = selIds.includes(vol.name)}
					<!-- svelte-ignore a11y_click_events_have_key_events -->
					<!-- svelte-ignore a11y_no_static_element_interactions -->
					<div
						onclick={() => toggleSelect(vol.name)}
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
								aria-label="Select volume {vol.name}"
							>
								<input
									type="checkbox"
									class="k-check"
									checked={isChecked}
									onchange={() => toggleSelect(vol.name)}
								/>
							</label>
							<div class="min-w-0 flex-1">
								<div class="flex items-center gap-2.5">
									<span class="text-[13.5px] font-semibold">{vol.name}</span>
									{#if vol.inUse}
										<span
											class="rounded-[6px] bg-[var(--k-running-bg)] px-2 py-0.5 text-[11px] font-medium text-[var(--k-running)]"
										>
											{blockers.length > 0 ? `In Use · ${blockers.join(', ')}` : 'In Use'}
										</span>
									{:else}
										<span
											class="rounded-[6px] bg-[var(--k-surface-hover)] px-2 py-0.5 text-[11px] font-medium text-[var(--k-muted)]"
										>
											Unused
										</span>
									{/if}
								</div>
								<div class="tabular-nums mt-0.5 truncate text-[12px] text-[var(--k-muted)]">
									{vol.driver} · {vol.sizeBytes !== null ? formatSizeCompact(vol.sizeBytes) : '-'} ·
									<button
										type="button"
										onclick={(e) => {
											e.stopPropagation();
											void copyMountpoint(vol);
										}}
										title="Click to copy mountpoint"
										class="font-keel-code text-[11.5px] underline decoration-dotted hover:text-[var(--k-text)]"
									>
										{vol.mountpoint}
									</button>
								</div>
							</div>
						</div>
						<div class="flex items-center gap-2">
							<button
								type="button"
								disabled={!online || volumeBackupsStore.transfer !== null}
								onclick={(e) => {
									e.stopPropagation();
									void volumeBackupsStore.backup(vol.name);
								}}
								title={vol.inUse
									? 'Save a copy. Containers using it are paused while it is copied.'
									: 'Save a copy'}
								class="k-btn btn-calm px-3 py-1.5 text-[12.5px]"
							>
								Back Up
							</button>
							<button
								type="button"
								disabled={!online}
								onclick={(e) => {
									e.stopPropagation();
									void handleRemoveSingle(vol);
								}}
								class="k-btn {vol.inUse
									? 'btn-calm opacity-75'
									: 'btn-danger'} px-3 py-1.5 text-[12.5px]"
							>
								Remove
							</button>
						</div>
					</div>
				{/each}
			{:else}
				<EmptyState
					compact={true}
					title={`No volumes match "${activeQuery}"`}
					description="Try clearing your search query to see all Docker volumes."
				>
					{#snippet icon()}
						<HardDrive size={20} />
					{/snippet}
					{#snippet actions()}
						<button
							type="button"
							class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
							onclick={() => navStore.clearPageFilter('volumes')}
						>
							Clear Filter
						</button>
					{/snippet}
				</EmptyState>
			{/if}
		</div>
	{:else}
		<div class="k-card">
			<EmptyState
				compact={true}
				title={online ? 'No local volumes yet' : 'Docker Engine is offline'}
				description={online
					? 'Named volumes created by containers or Compose stacks will appear here.'
					: 'Start or reconnect the Docker Engine to inspect local volumes.'}
			>
				{#snippet icon()}
					<HardDrive size={20} />
				{/snippet}
				{#snippet actions()}
					<button
						type="button"
						class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
						onclick={() => void imagesVolumesStore.loadVolumes()}
					>
						<RefreshCw size={13} />
						Refresh
					</button>
				{/snippet}
			</EmptyState>
		</div>
	{/if}

	<VolumeBackups />
</div>
