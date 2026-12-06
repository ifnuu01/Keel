<script lang="ts">
	import { goto } from '$app/navigation';
	import { onMount } from 'svelte';
	import { AlertCircle, RefreshCw, ShieldAlert, X } from 'lucide-svelte';
	import PageHeader from '$lib/components/layout/PageHeader.svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import type { ImageSummary } from '$lib/ipc/contracts';
	import { engineStore } from '$lib/stores/engine.svelte';
	import {
		formatReclaimedSpace,
		formatRelativeTimestamp,
		formatSizeCompact,
		imagesVolumesStore,
		parseRepoTag,
		suggestContainerName
	} from '$lib/stores/imagesVolumes.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';
	import PushImageModal from '$lib/components/images/PushImageModal.svelte';
	import PullImageModal from './PullImageModal.svelte';

	let pullModalOpen = $state<boolean>(false);
	let pushTargetImage = $state<ImageSummary | null>(null);
	let selectedIds = $state<string[]>([]);

	onMount(() => {
		void imagesVolumesStore.loadImages();
	});

	const activeQuery = $derived(navStore.getPageFilter('images'));
	const normalizedQuery = $derived(activeQuery.trim().toLowerCase());
	const online = $derived(engineStore.engineOnline);

	const filteredImages = $derived.by(() => {
		return imagesVolumesStore.images.filter((img) => {
			if (!normalizedQuery) return true;
			const parsed = parseRepoTag(img.repoTags[0], img.dangling);
			const shortId = shortImageId(img.id);
			const containers = imagesVolumesStore.getImageContainers(img.id);
			return (
				`${parsed.fullRef} ${shortId}`.toLowerCase().includes(normalizedQuery) ||
				containers.some((name) => name.toLowerCase().includes(normalizedQuery))
			);
		});
	});

	const danglingCount = $derived(imagesVolumesStore.danglingImages.length);
	const visibleIds = $derived(filteredImages.map((img) => img.id));
	const selIds = $derived(
		selectedIds.filter((id) => imagesVolumesStore.images.some((img) => img.id === id))
	);
	const allSelected = $derived(
		visibleIds.length > 0 && visibleIds.every((id) => selIds.includes(id))
	);
	const isPartial = $derived(selIds.length > 0 && !allSelected);

	function shortImageId(id: string): string {
		return id.replace(/^sha256:/, '').slice(0, 12);
	}

	function formatFullDate(epochInput: number): string {
		if (!Number.isFinite(epochInput) || epochInput <= 0) return 'Unknown date';
		const epochMs = epochInput > 1e11 ? epochInput : epochInput * 1000;
		return new Date(epochMs).toLocaleString();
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

	function handleRunImage(image: ImageSummary): void {
		const parsed = parseRepoTag(image.repoTags[0], image.dangling);
		const imageRef = parsed.isDangling ? shortImageId(image.id) : parsed.fullRef;
		const suggestedName = suggestContainerName(image);

		navStore.requestRunImage(imageRef, suggestedName);
		navStore.pushToast({
			tone: 'info',
			title: `Prefilled container for ${imageRef}`,
			detail: `Suggested name: ${suggestedName}`
		});

		const query = new URLSearchParams({
			runImage: imageRef,
			name: suggestedName
		});
		void goto(`/containers?${query.toString()}`);
	}

	async function handleRemoveSingle(image: ImageSummary): Promise<void> {
		if (image.inUse) {
			await imagesVolumesStore.removeImage(image);
			return;
		}

		const parsed = parseRepoTag(image.repoTags[0], image.dangling);
		const accepted = await navStore.confirm({
			title: `Remove image ${parsed.fullRef}?`,
			message: `Delete ${parsed.fullRef} (${formatSizeCompact(image.sizeBytes)}) from local Docker storage?`,
			confirmLabel: 'Remove Image',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		const removed = await imagesVolumesStore.removeImage(image);
		if (removed) {
			selectedIds = selIds.filter((id) => id !== image.id);
		}
	}

	async function handleBulkRemove(): Promise<void> {
		const chosen = imagesVolumesStore.images.filter((img) => selIds.includes(img.id));
		if (chosen.length === 0) return;

		const removable = chosen.filter((img) => !img.inUse);
		const lockedCount = chosen.length - removable.length;
		if (removable.length === 0) {
			navStore.pushToast({
				tone: 'danger',
				title: `409 Conflict: Selected image${chosen.length > 1 ? 's are' : ' is'} in use by active containers`
			});
			return;
		}

		const skipNote = lockedCount
			? ` ${lockedCount} in-use image${lockedCount > 1 ? 's' : ''} will be skipped.`
			: '';
		const accepted = await navStore.confirm({
			title: `Remove ${removable.length} Image${removable.length > 1 ? 's' : ''}?`,
			message: `Deletes unused selected OCI images and reclaims layer disk space.${skipNote}`,
			confirmLabel: 'Confirm',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		await imagesVolumesStore.removeImagesBulk(removable.map((img) => img.id));
		selectedIds = [];
	}

	async function handlePruneDangling(): Promise<void> {
		if (danglingCount === 0) return;
		const reclaimText = formatReclaimedSpace(imagesVolumesStore.danglingImageBytes);
		const accepted = await navStore.confirm({
			title: `Prune ${danglingCount} Dangling Image${danglingCount > 1 ? 's' : ''}?`,
			message: `Removes untagged intermediate layers and reclaims ~${reclaimText} of disk space.`,
			confirmLabel: 'Confirm',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		await imagesVolumesStore.pruneDanglingImages();
		selectedIds = selIds.filter((id) =>
			imagesVolumesStore.images.some((img) => img.id === id)
		);
	}
</script>

<PageHeader title="Images" description="Local OCI images and dangling layer cleanup.">
	{#snippet actions()}
		<div class="flex items-center gap-2">
			<button
				type="button"
				disabled={!online}
				class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
				onclick={() => (pullModalOpen = true)}
			>
				Pull Image
			</button>
			<button
				type="button"
				disabled={danglingCount === 0 || imagesVolumesStore.pruningImages || !online}
				class="k-btn btn-danger px-3.5 py-1.5 text-[12.5px] disabled:opacity-40"
				onclick={() => void handlePruneDangling()}
			>
				{imagesVolumesStore.pruningImages
					? 'Pruning...'
					: `Prune Dangling (${danglingCount})`}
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
					onclick={() => navStore.clearPageFilter('images')}
				>
					&times;
				</button>
			</span>
		</div>
	{/if}

	{#if imagesVolumesStore.blockingImageError}
		<div
			role="alert"
			class="flex items-center justify-between gap-2 rounded-[10px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-4 py-2.5 text-[12px] text-[var(--k-danger)]"
		>
			<div class="flex min-w-0 items-center gap-2">
				<ShieldAlert size={14} class="shrink-0" />
				<span class="truncate">
					<strong>409 Conflict:</strong> {imagesVolumesStore.blockingImageError.detail}
				</span>
			</div>
			<button
				type="button"
				aria-label="Dismiss conflict notice"
				class="rounded p-1 hover:bg-[var(--k-surface-hover)]"
				onclick={() => imagesVolumesStore.clearBlockingImageError()}
			>
				<X size={13} />
			</button>
		</div>
	{/if}

	{#if imagesVolumesStore.lastImagesError}
		<div
			class="flex items-center justify-between gap-2 rounded-[10px] border border-[var(--k-border)] bg-[var(--k-paused-bg)] px-4 py-2.5 text-[12px] text-[var(--k-paused)]"
		>
			<div class="flex items-center gap-2">
				<AlertCircle size={14} />
				<span>{imagesVolumesStore.lastImagesError}</span>
			</div>
			<button
				type="button"
				class="k-btn btn-calm px-2.5 py-1 text-[11.5px]"
				onclick={() => void imagesVolumesStore.loadImages(true)}
			>
				<RefreshCw size={12} />
				Retry
			</button>
		</div>
	{/if}

	{#if (!imagesVolumesStore.hasLoadedImages || imagesVolumesStore.loadingImages) && imagesVolumesStore.images.length === 0}
		<SkeletonRows variant="table" rows={6} columns={5} />
	{:else if imagesVolumesStore.images.length > 0}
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
						aria-label="Toggle select all images"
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

			{#if filteredImages.length > 0}
				{#each filteredImages as img (img.id)}
					{@const parsed = parseRepoTag(img.repoTags[0], img.dangling)}
					{@const blockers = imagesVolumesStore.getImageContainers(img.id)}
					{@const isChecked = selIds.includes(img.id)}
					{@const usedLabel = blockers.length > 0 ? `In Use · ${blockers.join(', ')}` : 'In Use'}
					<!-- svelte-ignore a11y_click_events_have_key_events -->
					<!-- svelte-ignore a11y_no_static_element_interactions -->
					<div
						onclick={() => toggleSelect(img.id)}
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
								aria-label="Select image {parsed.fullRef}"
							>
								<input
									type="checkbox"
									class="k-check"
									checked={isChecked}
									onchange={() => toggleSelect(img.id)}
								/>
							</label>
							<div class="min-w-0">
								<div class="flex flex-wrap items-center gap-2.5">
									<span class="truncate text-[13.5px] font-semibold">
										{parsed.fullRef}
									</span>
									{#if img.inUse}
										<span
											class="rounded-[6px] bg-[var(--k-running-bg)] px-2 py-0.5 text-[11px] font-medium text-[var(--k-running)]"
										>
											{usedLabel}
										</span>
									{/if}
									{#if parsed.isDangling}
										<span
											class="rounded-[6px] bg-[var(--k-paused-bg)] px-2 py-0.5 text-[11px] font-medium text-[var(--k-paused)]"
										>
											Dangling
										</span>
									{/if}
								</div>
								<div
									class="tabular-nums mt-0.5 text-[12px] text-[var(--k-muted)]"
									title={formatFullDate(img.createdAt)}
								>
									ID {shortImageId(img.id)} · {formatSizeCompact(img.sizeBytes)} · {formatRelativeTimestamp(
										img.createdAt
									)}
								</div>
							</div>
						</div>
						<!-- svelte-ignore a11y_click_events_have_key_events -->
						<!-- svelte-ignore a11y_no_static_element_interactions -->
						<div class="flex items-center gap-2" onclick={(e) => e.stopPropagation()}>
							{#if !parsed.isDangling}
								<button
									type="button"
									disabled={!online}
									class="k-btn btn-calm px-3 py-1.5 text-[12.5px]"
									onclick={() => (pushTargetImage = img)}
								>
									Push
								</button>
								<button
									type="button"
									disabled={!online}
									class="k-btn btn-calm px-3 py-1.5 text-[12.5px]"
									onclick={() => handleRunImage(img)}
								>
									Run
								</button>
							{/if}
							<button
								type="button"
								disabled={!online}
								class="k-btn {img.inUse ? 'btn-calm opacity-75' : 'btn-danger'} px-3 py-1.5 text-[12.5px]"
								onclick={() => void handleRemoveSingle(img)}
							>
								Remove
							</button>
						</div>
					</div>
				{/each}
			{:else}
				<div class="p-8 text-center text-[12.5px] text-[var(--k-muted)]">
					No images match "{activeQuery}".
				</div>
			{/if}
		</div>
	{:else}
		<div
			class="rounded-[10px] border border-[var(--k-border)] bg-[var(--k-surface)] p-8 text-center text-[13px] text-[var(--k-muted)]"
		>
			{online ? 'No local images.' : 'Docker Engine is offline. Reconnect to inspect local images.'}
		</div>
	{/if}
</div>

<PullImageModal open={pullModalOpen} onClose={() => (pullModalOpen = false)} />
<PushImageModal
	open={pushTargetImage !== null}
	image={pushTargetImage}
	onClose={() => (pushTargetImage = null)}
/>
