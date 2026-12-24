<script lang="ts">
	import { goto } from '$app/navigation';
	import { onMount } from 'svelte';
	import { AlertCircle, ChevronDown, ChevronRight, RefreshCw, ShieldAlert, X } from 'lucide-svelte';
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
	let expandedTagIds = $state<string[]>([]);
	let multiTagTarget = $state<ImageSummary | null>(null);
	let multiTagSelected = $state<string[]>([]);
	let removingTags = $state<boolean>(false);
	let inUseTarget = $state<{ image: ImageSummary; blockers: string[] } | null>(null);

	function isTagsExpanded(id: string): boolean {
		return expandedTagIds.includes(id);
	}

	function toggleExpandTags(id: string): void {
		expandedTagIds = isTagsExpanded(id)
			? expandedTagIds.filter((item) => item !== id)
			: [...expandedTagIds, id];
	}

	function openMultiTagDialog(image: ImageSummary): void {
		const validTags = image.repoTags.filter((t) => t.trim() && t !== '<none>');
		multiTagTarget = image;
		multiTagSelected = [...validTags];
	}

	function toggleMultiTagSelection(tag: string): void {
		multiTagSelected = multiTagSelected.includes(tag)
			? multiTagSelected.filter((t) => t !== tag)
			: [...multiTagSelected, tag];
	}

	async function confirmMultiTagRemoval(): Promise<void> {
		if (!multiTagTarget || multiTagSelected.length === 0 || removingTags) return;
		removingTags = true;
		try {
			const target = multiTagTarget;
			const tagsToRemove = [...multiTagSelected];
			const res = await imagesVolumesStore.removeImageTags(target, tagsToRemove);
			if (res.ok) {
				if (res.removedImage) {
					selectedIds = selectedIds.filter((id) => id !== target.id);
				}
				multiTagTarget = null;
				multiTagSelected = [];
			}
		} finally {
			removingTags = false;
		}
	}

	async function confirmForceRemoveInUse(): Promise<void> {
		if (!inUseTarget) return;
		const { image, blockers } = inUseTarget;
		const parsed = parseRepoTag(image.repoTags[0], image.dangling);
		const containerList = blockers.length > 0 ? blockers.join(', ') : 'attached containers';
		const accepted = await navStore.confirm({
			title: `Force remove ${parsed.fullRef}?`,
			message: `Container(s) using this image: ${containerList}. Force removing untags/deletes references while container metadata remains broken until removed.`,
			confirmLabel: 'Force Remove',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		const outcome = await imagesVolumesStore.removeImage(image, true);
		if (outcome === 'removed') {
			selectedIds = selectedIds.filter((id) => id !== image.id);
			inUseTarget = null;
		}
	}

	onMount(() => {
		void imagesVolumesStore.loadImages();
		return imagesVolumesStore.startDeltaListener('images');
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
		const blockers = imagesVolumesStore.getImageContainers(image.id);
		if (image.inUse || blockers.length > 0) {
			inUseTarget = { image, blockers };
			return;
		}

		if (!image.dangling && image.repoTags.length > 1) {
			openMultiTagDialog(image);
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

		const outcome = await imagesVolumesStore.removeImage(image, false);
		if (outcome === 'removed') {
			selectedIds = selIds.filter((id) => id !== image.id);
		} else if (outcome === 'multi-tagged') {
			openMultiTagDialog(image);
		} else if (outcome === 'in-use') {
			inUseTarget = { image, blockers: imagesVolumesStore.getImageContainers(image.id) };
		}
	}

	async function handleBulkRemove(): Promise<void> {
		const chosen = imagesVolumesStore.images.filter((img) => selIds.includes(img.id));
		if (chosen.length === 0) return;

		const removable = chosen.filter(
			(img) => !img.inUse && imagesVolumesStore.getImageContainers(img.id).length === 0
		);
		const lockedCount = chosen.length - removable.length;
		if (removable.length === 0) {
			navStore.pushToast({
				tone: 'danger',
				title: `409 Conflict: Selected image${chosen.length > 1 ? 's are' : ' is'} in use by active containers`
			});
			return;
		}

		const multiCount = removable.filter((img) => !img.dangling && img.repoTags.length > 1).length;
		const multiNote =
			multiCount > 0
				? ` All tags on ${multiCount} multi-tagged image${multiCount > 1 ? 's' : ''} will be untagged.`
				: '';
		const skipNote = lockedCount
			? ` ${lockedCount} in-use image${lockedCount > 1 ? 's' : ''} will be skipped.`
			: '';
		const accepted = await navStore.confirm({
			title: `Remove ${removable.length} Image${removable.length > 1 ? 's' : ''}?`,
			message: `Deletes unused selected OCI images and reclaims layer disk space.${multiNote}${skipNote}`,
			confirmLabel: 'Confirm',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		const res = await imagesVolumesStore.removeImagesBulk(chosen.map((img) => img.id));
		const removedSet = new Set(res.removedIds);
		selectedIds = selIds.filter((id) => !removedSet.has(id));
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
									{#if !parsed.isDangling && img.repoTags.length > 1}
										<button
											type="button"
											onclick={(e) => {
												e.stopPropagation();
												toggleExpandTags(img.id);
											}}
											class="inline-flex items-center gap-1 rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-2 py-0.5 text-[11px] font-medium text-[var(--k-text)] transition-colors hover:bg-[var(--k-surface-hover)]"
											title="Show all {img.repoTags.length} repository tags"
										>
											{#if isTagsExpanded(img.id)}
												<ChevronDown size={11} />
											{:else}
												<ChevronRight size={11} />
											{/if}
											{img.repoTags.length} tags
										</button>
									{/if}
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
								{#if !parsed.isDangling && img.repoTags.length > 1 && isTagsExpanded(img.id)}
									<div class="mt-2 flex flex-col gap-1 border-l-2 border-[var(--k-border)] pl-3">
										{#each img.repoTags as repoTag (repoTag)}
											<span class="font-keel-code truncate text-[11.5px] text-[var(--k-muted)]">
												{repoTag}
											</span>
										{/each}
									</div>
								{/if}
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

{#if multiTagTarget}
	<div
		role="dialog"
		aria-modal="true"
		aria-label="Remove repository tags"
		class="fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4"
	>
		<div class="k-modal w-full max-w-[480px] overflow-hidden">
			<div class="flex items-center justify-between border-b border-[var(--k-border)] px-5 py-3.5">
				<h2 class="text-[14px] font-semibold text-[var(--k-text)]">
					Remove Multi-Tagged Image
				</h2>
				<button
					type="button"
					onclick={() => (multiTagTarget = null)}
					class="rounded-[6px] p-1 text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					aria-label="Close"
				>
					<X size={14} />
				</button>
			</div>
			<div class="space-y-3 px-5 py-4 text-[12.5px]">
				<p class="text-[var(--k-muted)]">
					Image <span class="font-keel-code text-[var(--k-text)]">{shortImageId(multiTagTarget.id)}</span>
					has {multiTagTarget.repoTags.length} tags. Untagging every selected tag deletes the image cleanly once the final tag is removed.
				</p>
				<div class="k-vscroll max-h-[220px] divide-y divide-[var(--k-border)] overflow-y-auto rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)]">
					{#each multiTagTarget.repoTags as repoTag (repoTag)}
						<label class="flex cursor-pointer items-center gap-2.5 px-3 py-2 hover:bg-[var(--k-surface-hover)]/60">
							<input
								type="checkbox"
								class="k-check"
								checked={multiTagSelected.includes(repoTag)}
								onchange={() => toggleMultiTagSelection(repoTag)}
							/>
							<span class="font-keel-code truncate text-[12px] text-[var(--k-text)]">{repoTag}</span>
						</label>
					{/each}
				</div>
			</div>
			<div class="flex items-center justify-end gap-2 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5 py-3">
				<button
					type="button"
					class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
					onclick={() => (multiTagTarget = null)}
				>
					Cancel
				</button>
				<button
					type="button"
					disabled={multiTagSelected.length === 0 || removingTags}
					class="k-btn btn-danger px-3.5 py-1.5 text-[12.5px] disabled:pointer-events-none disabled:opacity-45"
					onclick={() => void confirmMultiTagRemoval()}
				>
					{removingTags ? 'Removing...' : `Remove ${multiTagSelected.length} tag${multiTagSelected.length === 1 ? '' : 's'}`}
				</button>
			</div>
		</div>
	</div>
{/if}

{#if inUseTarget}
	<div
		role="dialog"
		aria-modal="true"
		aria-label="Image in use by containers"
		class="fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4"
	>
		<div class="k-modal w-full max-w-[460px] overflow-hidden">
			<div class="flex items-center justify-between border-b border-[var(--k-border)] px-5 py-3.5">
				<h2 class="text-[14px] font-semibold text-[var(--k-text)]">
					Image In Use
				</h2>
				<button
					type="button"
					onclick={() => (inUseTarget = null)}
					class="rounded-[6px] p-1 text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					aria-label="Close"
				>
					<X size={14} />
				</button>
			</div>
			<div class="space-y-3 px-5 py-4 text-[12.5px]">
				<p class="text-[var(--k-muted)]">
					Cannot safely remove <span class="font-keel-code text-[var(--k-text)]">{shortImageId(inUseTarget.image.id)}</span>
					while attached to existing container(s). Remove those containers first:
				</p>
				<div class="flex flex-wrap gap-1.5 rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] p-3">
					{#if inUseTarget.blockers.length > 0}
						{#each inUseTarget.blockers as containerName (containerName)}
							<span class="font-keel-code rounded-[5px] bg-[var(--k-running-bg)] px-2 py-0.5 text-[11.5px] font-medium text-[var(--k-running)]">
								{containerName}
							</span>
						{/each}
					{:else}
						<span class="text-[12px] text-[var(--k-muted)]">One or more local containers reference this image.</span>
					{/if}
				</div>
			</div>
			<div class="flex items-center justify-between gap-2 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5 py-3">
				<button
					type="button"
					class="k-btn btn-danger px-3 py-1.5 text-[12px]"
					onclick={() => void confirmForceRemoveInUse()}
				>
					Force remove
				</button>
				<div class="flex items-center gap-2">
					<button
						type="button"
						class="k-btn btn-calm px-3 py-1.5 text-[12px]"
						onclick={() => (inUseTarget = null)}
					>
						Close
					</button>
					<button
						type="button"
						disabled
						class="k-btn btn-primary px-3 py-1.5 text-[12px] opacity-40"
					>
						Remove
					</button>
				</div>
			</div>
		</div>
	</div>
{/if}
