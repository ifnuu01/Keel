<script lang="ts">
	import {
		Box,
		ChevronDown,
		ChevronRight,
		FileText,
		Plus,
		RotateCw,
		Square,
		Terminal,
		Trash2
	} from 'lucide-svelte';
	import EmptyState from '$lib/components/shared/EmptyState.svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import type { ContainerState, ContainerSummary } from '$lib/ipc/contracts';
	import { containersStore } from '$lib/stores/containers.svelte';
	import { engineStore, formatContainerUsage } from '$lib/stores/engine.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';

	const visibleCount = $derived(containersStore.filteredContainers.length);
	const selectedCount = $derived(containersStore.visibleSelectedBulkIds.length);
	const online = $derived(engineStore.engineOnline);
	const bulkBusy = $derived(containersStore.isBusy('bulk'));
	const activeQuery = $derived(navStore.getPageFilter('containers'));

	function statusDotClass(state: ContainerState): string {
		if (state === 'running') return 'bg-[var(--k-running)]';
		if (state === 'paused' || state === 'restarting') return 'bg-[var(--k-paused)]';
		if (state === 'dead') return 'bg-[var(--k-danger)]';
		return 'bg-[var(--k-muted)] opacity-45';
	}

	function formatPortsText(ctr: ContainerSummary): string {
		const mapped = ctr.ports.filter((p) => p.hostPort !== null);
		if (mapped.length === 0) return '';
		return mapped
			.map((p) => (p.hostPort === p.containerPort ? `${p.hostPort}` : `${p.hostPort}:${p.containerPort}`))
			.join(', ');
	}

	function handleRowKeydown(event: KeyboardEvent, ctr: ContainerSummary): void {
		if (event.key === 'Enter' || event.key === ' ') {
			event.preventDefault();
			void containersStore.selectContainer(ctr.id);
		}
	}

	function handleRowDoubleClick(ctr: ContainerSummary): void {
		containersStore.setInspectorCollapsed(false);
		void containersStore.selectContainer(ctr.id);
	}
</script>

{#if containersStore.containers.length > 0}
	<!-- Bulk Selection & Action Bar -->
	<div
		class="flex flex-wrap items-center justify-between gap-2.5 rounded-[11px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-5 py-2.5"
	>
		<label
			class="-my-2.5 -ml-5 inline-flex cursor-pointer items-center gap-3 self-stretch rounded-l-[11px] py-2.5 pr-4 pl-5 transition-colors select-none hover:bg-[var(--k-surface-hover)]/45"
		>
			<input
				type="checkbox"
				class="k-check"
				class:is-partial={selectedCount > 0 && !containersStore.allVisibleSelected}
				checked={containersStore.allVisibleSelected}
				indeterminate={selectedCount > 0 && !containersStore.allVisibleSelected}
				disabled={visibleCount === 0}
				aria-label="Toggle select all containers"
				onchange={() => containersStore.toggleSelectAllVisible()}
			/>
			<span
				class="text-[12.5px] tabular-nums {selectedCount > 0
					? 'font-semibold text-[var(--k-text)]'
					: 'font-medium text-[var(--k-muted)]'}"
			>
				{selectedCount > 0 ? `${selectedCount} selected` : `Select all (${visibleCount})`}
			</span>
		</label>

		<div class="flex shrink-0 items-center gap-2">
			<button
				type="button"
				class="k-btn btn-calm px-3 py-1 text-[12px] disabled:pointer-events-none disabled:opacity-40"
				disabled={!online || selectedCount === 0 || bulkBusy}
				onclick={() => void containersStore.bulkAction('start')}
			>
				Start
			</button>
			<button
				type="button"
				class="k-btn btn-calm px-3 py-1 text-[12px] disabled:pointer-events-none disabled:opacity-40"
				disabled={!online || selectedCount === 0 || bulkBusy}
				onclick={() => void containersStore.bulkAction('stop')}
			>
				Stop
			</button>
			<button
				type="button"
				class="k-btn btn-danger px-3 py-1 text-[12px] disabled:pointer-events-none disabled:opacity-40"
				disabled={!online || selectedCount === 0 || bulkBusy}
				onclick={() => void containersStore.bulkAction('remove')}
			>
				Remove{selectedCount > 0 ? ` (${selectedCount})` : ''}
			</button>
		</div>
	</div>
{/if}

<div class="space-y-5 pt-1">
	{#if (!containersStore.hasLoaded || containersStore.loading) && containersStore.containers.length === 0}
		<SkeletonRows variant="container-groups" rows={3} />
	{:else if containersStore.groups.length === 0}
		<div class="k-card">
			<EmptyState
				compact={true}
				title={containersStore.containers.length > 0 ? 'No matching containers' : 'No containers yet'}
				description={containersStore.containers.length > 0
					? 'Try clearing your filter or search query.'
					: 'Create a container or launch a Compose stack to manage it here.'}
			>
				{#snippet icon()}
					<Box size={20} />
				{/snippet}
				{#snippet actions()}
					{#if activeQuery || containersStore.statusFilter !== 'all'}
						<button
							type="button"
							class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
							onclick={() => containersStore.resetFilters()}
						>
							Reset Filters
						</button>
					{:else}
						<button
							type="button"
							class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
							disabled={!online}
							onclick={() => containersStore.openNewContainerModal()}
						>
							<Plus size={14} />
							New Container
						</button>
					{/if}
				{/snippet}
			</EmptyState>
		</div>
	{:else}
		{#each containersStore.groups as group (group.key)}
			{@const collapsed = containersStore.isGroupCollapsed(group.key)}
			{@const groupBusy = group.project ? containersStore.isBusy(`compose:${group.project}`) : false}
			<section class="space-y-2.5">
				<!-- Group Header -->
				<div class="flex flex-wrap items-center justify-between gap-2 px-1">
					<button
						type="button"
						class="group/hdr inline-flex items-center text-[11px] font-semibold tracking-wider text-[var(--k-muted)] uppercase transition-colors hover:text-[var(--k-text)]"
						title={collapsed ? 'Expand group' : 'Collapse group'}
						aria-expanded={!collapsed}
						onclick={() => containersStore.toggleGroupCollapsed(group.key)}
					>
						{#if collapsed}
							<ChevronRight size={12} class="mr-1.5 shrink-0" />
						{:else}
							<ChevronDown
								size={12}
								class="mr-0 w-0 shrink-0 overflow-hidden opacity-0 transition-all group-hover/hdr:mr-1.5 group-hover/hdr:w-3 group-hover/hdr:opacity-100"
							/>
						{/if}
						<span>
							{group.kind === 'compose' ? `COMPOSE · ${group.title.toUpperCase()}` : 'STANDALONE'}
						</span>
						{#if collapsed}
							<span class="ml-1.5 font-medium tracking-normal normal-case opacity-75">
								({group.totalCount})
							</span>
						{/if}
					</button>

					{#if group.kind === 'compose' && group.project}
						{@const proj = group.project}
						<div class="k-seg-group">
							<button
								type="button"
								class="px-2.5 py-1 text-[11.5px] font-medium transition-colors hover:bg-[var(--k-surface-hover)] disabled:opacity-45"
								disabled={!online || groupBusy}
								onclick={() => void containersStore.runComposeGroupAction(proj, 'startAll')}
							>
								Start
							</button>
							<button
								type="button"
								class="px-2.5 py-1 text-[11.5px] font-medium transition-colors hover:bg-[var(--k-surface-hover)] disabled:opacity-45"
								disabled={!online || groupBusy}
								onclick={() => void containersStore.runComposeGroupAction(proj, 'stopAll')}
							>
								Stop
							</button>
							<button
								type="button"
								class="px-2.5 py-1 text-[11.5px] font-medium transition-colors hover:bg-[var(--k-surface-hover)] disabled:opacity-45"
								disabled={!online || groupBusy}
								onclick={() => void containersStore.runComposeGroupAction(proj, 'restartAll')}
							>
								Rebuild
							</button>
							<button
								type="button"
								class="px-2.5 py-1 text-[11.5px] font-medium transition-colors hover:bg-[var(--k-surface-hover)] disabled:opacity-45"
								disabled={groupBusy}
								onclick={() => containersStore.openComposeLogs(proj)}
							>
								Logs
							</button>
							<button
								type="button"
								class="px-2.5 py-1 text-[11.5px] font-medium text-[var(--k-danger)] transition-colors hover:bg-[var(--k-danger-bg)] disabled:opacity-45"
								disabled={!online || groupBusy}
								onclick={() => void containersStore.composeDown(proj)}
							>
								Down
							</button>
						</div>
					{/if}
				</div>

				<!-- Group Card & Rows -->
				{#if !collapsed}
					<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden">
						{#each group.containers as ctr (ctr.id)}
							{@const isSelected = containersStore.selectedId === ctr.id}
							{@const isChecked = containersStore.selectedBulkIds.includes(ctr.id)}
							{@const rowBusy = containersStore.isBusy(ctr.id)}
							{@const portDisplay = formatPortsText(ctr)}
							{@const isRun = ctr.state === 'running'}
							{@const usageText = formatContainerUsage(engineStore.containerUsage(ctr.id))}
							{@const isPaused = ctr.state === 'paused'}
							<div
								role="button"
								tabindex="0"
								class="group relative flex cursor-pointer items-center justify-between gap-3 px-5 py-4 transition-colors {isSelected
									? 'bg-[var(--k-row-selected)]'
									: 'hover:bg-[var(--k-surface-hover)]/65'}"
								onclick={() => void containersStore.selectContainer(ctr.id)}
								ondblclick={() => handleRowDoubleClick(ctr)}
								onkeydown={(e) => handleRowKeydown(e, ctr)}
							>
								<div class="flex min-w-0 flex-1 items-center self-stretch">
									<!-- svelte-ignore a11y_click_events_have_key_events -->
									<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
									<label
										onclick={(e) => e.stopPropagation()}
										class="-my-4 -ml-5 flex cursor-pointer items-center self-stretch pr-3.5 pl-5 transition-colors hover:bg-[var(--k-surface-hover)]/45"
										aria-label="Select {ctr.name}"
									>
										<input
											type="checkbox"
											class="k-check"
											checked={isChecked}
											onchange={() => containersStore.toggleBulkId(ctr.id)}
										/>
									</label>

									<div class="flex min-w-0 flex-1 items-center gap-3">
										<span
											class="h-[7px] w-[7px] shrink-0 rounded-full {statusDotClass(ctr.state)}"
											title={ctr.state}
										></span>
										<div class="min-w-0">
											<div class="flex items-center gap-2">
												<span class="truncate text-[13.5px] font-semibold text-[var(--k-text)]">
													{ctr.name}
												</span>
												{#if isPaused}
													<span
														class="shrink-0 rounded-[5px] bg-[var(--k-paused-bg)] px-1.5 py-0.5 text-[10.5px] font-medium text-[var(--k-paused)]"
													>
														Paused
													</span>
												{/if}
											</div>
											<div
												class="mt-1 flex flex-wrap items-center gap-1.5 text-[12px] text-[var(--k-muted)] tabular-nums"
											>
												<span class="truncate">{ctr.image}</span>
												{#if portDisplay}
													<span
														class="font-keel-code rounded-[5px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-1.5 py-0.5 text-[11px]"
													>
														{portDisplay}
													</span>
												{/if}
												{#if isRun && usageText}
													<span title="CPU and memory in use now">{usageText}</span>
												{/if}
											</div>
										</div>
									</div>
								</div>

								<!-- Hover-Reveal Secondary Actions + Primary Lifecycle Button -->
								<!-- svelte-ignore a11y_click_events_have_key_events -->
								<!-- svelte-ignore a11y_no_static_element_interactions -->
								<div
									class="relative flex shrink-0 items-center"
									onclick={(e) => e.stopPropagation()}
								>
									<div
										class="absolute top-1/2 right-full mr-1.5 flex -translate-y-1/2 items-center gap-1 rounded-[8px] bg-[var(--k-surface-solid)]/95 px-1 py-0.5 opacity-0 shadow-sm transition-opacity duration-150 group-focus-within:opacity-100 group-hover:opacity-100"
									>
										{#if isRun}
											<button
												type="button"
												class="btn-calm h-7 w-7 !p-0"
												title="Restart {ctr.name}"
												aria-label="Restart {ctr.name}"
												disabled={!online || rowBusy}
												onclick={() => void containersStore.restartContainer(ctr)}
											>
												<RotateCw size={12} />
											</button>
											<button
												type="button"
												class="btn-calm h-7 w-7 !p-0"
												title="Logs for {ctr.name}"
												aria-label="Logs for {ctr.name}"
												onclick={() => containersStore.openLogs(ctr)}
											>
												<FileText size={12} />
											</button>
											<button
												type="button"
												class="btn-calm h-7 w-7 !p-0"
												title="Terminal for {ctr.name}"
												aria-label="Terminal for {ctr.name}"
												onclick={() => containersStore.openTerminal(ctr)}
											>
												<Terminal size={12} />
											</button>
										{:else if isPaused}
											<button
												type="button"
												class="btn-calm h-7 w-7 !p-0"
												title="Stop {ctr.name}"
												aria-label="Stop {ctr.name}"
												disabled={!online || rowBusy}
												onclick={() => void containersStore.stopContainer(ctr)}
											>
												<Square size={11} />
											</button>
											<button
												type="button"
												class="btn-calm h-7 w-7 !p-0"
												title="Logs for {ctr.name}"
												aria-label="Logs for {ctr.name}"
												onclick={() => containersStore.openLogs(ctr)}
											>
												<FileText size={12} />
											</button>
										{:else}
											<button
												type="button"
												class="btn-calm h-7 w-7 !p-0"
												title="Logs for {ctr.name}"
												aria-label="Logs for {ctr.name}"
												onclick={() => containersStore.openLogs(ctr)}
											>
												<FileText size={12} />
											</button>
											<button
												type="button"
												class="btn-danger h-7 w-7 !p-0"
												title="Remove {ctr.name}"
												aria-label="Remove {ctr.name}"
												disabled={!online || rowBusy}
												onclick={() => void containersStore.removeContainer(ctr)}
											>
												<Trash2 size={12} />
											</button>
										{/if}
									</div>

									{#if isRun}
										<button
											type="button"
											class="k-btn btn-stop px-3.5 py-1.5 text-[12.5px]"
											disabled={!online || rowBusy}
											onclick={() => void containersStore.stopContainer(ctr)}
										>
											Stop
										</button>
									{:else if isPaused}
										<button
											type="button"
											class="k-btn btn-start px-3.5 py-1.5 text-[12.5px]"
											disabled={!online || rowBusy}
											onclick={() => void containersStore.unpauseContainer(ctr)}
										>
											Resume
										</button>
									{:else}
										<button
											type="button"
											class="k-btn btn-start px-3.5 py-1.5 text-[12.5px]"
											disabled={!online || rowBusy}
											onclick={() => void containersStore.startContainer(ctr)}
										>
											Start
										</button>
									{/if}
								</div>
							</div>
						{/each}
					</div>
				{/if}
			</section>
		{/each}
	{/if}
</div>
