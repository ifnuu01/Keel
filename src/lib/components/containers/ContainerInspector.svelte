<script lang="ts">
	import {
		Check,
		Copy,
		ExternalLink,
		PanelBottom,
		PanelRight,
		Pencil,
		SlidersHorizontal,
		X
	} from 'lucide-svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import type { ContainerState } from '$lib/ipc/contracts';
	import {
		containersStore,
		findPrimaryHttpUrl,
		isDatabaseStudioContainer,
		isNtfsBindMount,
		isSensitiveEnvVar
	} from '$lib/stores/containers.svelte';
	import { engineStore, formatContainerUsage } from '$lib/stores/engine.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';

	let editingName = $state<boolean>(false);
	let draftName = $state<string>('');
	let savingName = $state<boolean>(false);
	let revealSecrets = $state<boolean>(false);
	let nameInputEl = $state<HTMLInputElement | null>(null);

	const summary = $derived(containersStore.selectedContainer);
	const detail = $derived(containersStore.selectedDetail);
	const usageText = $derived(
		formatContainerUsage(summary ? engineStore.containerUsage(summary.id) : null)
	);
	const online = $derived(engineStore.engineOnline);
	const busy = $derived(summary ? containersStore.isBusy(summary.id) : false);
	const isDb = $derived(summary ? isDatabaseStudioContainer(summary) : false);
	const primaryPort = $derived(
		summary?.ports.find((p) => p.hostPort !== null)?.hostPort ?? null
	);
	const primaryHttpUrl = $derived(summary ? findPrimaryHttpUrl(summary) : null);

	const portSummaryText = $derived.by(() => {
		if (!summary || summary.ports.length === 0) return 'None';
		return summary.ports
			.map((p) =>
				p.hostPort !== null ? `${p.hostPort} -> ${p.containerPort}` : `${p.containerPort}`
			)
			.join(', ');
	});

	const primaryNetwork = $derived(summary?.networks[0] ?? 'none');
	const hasNavigableNetwork = $derived(
		Boolean(primaryNetwork && !primaryNetwork.startsWith('none'))
	);

	const primaryMount = $derived(detail?.mounts[0] ?? null);
	const primaryMountNtfs = $derived(primaryMount ? isNtfsBindMount(primaryMount) : false);
	const mountTooltip = $derived.by(() => {
		if (!detail || detail.mounts.length === 0) return 'No persistent volume mounted';
		return detail.mounts
			.map((m) => `${m.source} -> ${m.destination} (${m.mountType}${m.readOnly ? ', ro' : ''})`)
			.join('\n');
	});

	// Reset inline rename & secret reveal whenever selected container changes
	$effect(() => {
		const id = containersStore.selectedId;
		void id;
		editingName = false;
		savingName = false;
		revealSecrets = false;
	});

	function beginRename(): void {
		if (!summary || !online || busy) return;
		draftName = summary.name;
		editingName = true;
		queueMicrotask(() => {
			nameInputEl?.focus();
			nameInputEl?.select();
		});
	}

	function cancelRename(): void {
		editingName = false;
		draftName = '';
	}

	async function commitRename(): Promise<void> {
		if (!summary || savingName) return;
		const trimmed = draftName.trim();
		if (!trimmed || trimmed === summary.name) {
			editingName = false;
			return;
		}
		savingName = true;
		try {
			const ok = await containersStore.renameContainer(summary, trimmed);
			if (ok) {
				editingName = false;
			}
		} finally {
			savingName = false;
		}
	}

	function handleRenameKeydown(event: KeyboardEvent): void {
		if (event.key === 'Enter') {
			event.preventDefault();
			void commitRename();
		} else if (event.key === 'Escape') {
			event.preventDefault();
			event.stopPropagation();
			cancelRename();
		}
	}

	function stateBadgeClass(state: ContainerState): string {
		if (state === 'running') return 'bg-[var(--k-running-bg)] text-[var(--k-running)]';
		if (state === 'paused' || state === 'restarting') {
			return 'bg-[var(--k-paused-bg)] text-[var(--k-paused)]';
		}
		if (state === 'dead') return 'bg-[var(--k-danger-bg)] text-[var(--k-danger)]';
		return 'bg-[var(--k-surface-hover)] text-[var(--k-muted)]';
	}

	async function copyText(text: string, title: string, detailText?: string): Promise<void> {
		try {
			if (typeof navigator !== 'undefined' && navigator.clipboard) {
				await navigator.clipboard.writeText(text);
			}
			navStore.pushToast({
				tone: 'info',
				title,
				detail: detailText
			});
		} catch {
			// Ignore clipboard errors
		}
	}
</script>

<aside
	id="container-right-pane"
	class="k-vscroll h-full w-full overflow-y-auto bg-[var(--k-surface-solid)] px-6 py-6"
>
	{#if (!containersStore.hasLoaded || containersStore.loadingDetail) && !summary && !detail}
		<SkeletonRows variant="inspector" rows={6} />
	{:else if !summary}
		<div class="flex h-full min-h-[200px] flex-col items-center justify-center gap-2 text-center">
			<div class="text-[13px] font-medium text-[var(--k-text)]">No container selected</div>
			<p class="max-w-[240px] text-[12px] text-[var(--k-muted)]">
				Select a container from the list to inspect configuration, mounts, and environment variables.
			</p>
		</div>
	{:else}
		{@const isRun = summary.state === 'running'}
		{@const isPaused = summary.state === 'paused'}
		<div class="space-y-6">
			<!-- Title & Unified Quick Actions -->
			<div class="space-y-3.5">
				<div class="flex items-center justify-between gap-2">
					<h2 class="truncate text-[16.5px] font-bold tracking-[-0.02em] text-[var(--k-text)]">
						{summary.name}
					</h2>
					<div class="flex shrink-0 items-center gap-1.5">
						<span
							class="rounded-[6px] px-2 py-0.5 text-[11px] font-medium {stateBadgeClass(
								summary.state
							)}"
						>
							{summary.state}
						</span>
						<button
							type="button"
							title={containersStore.inspectorDock === 'right'
								? 'Dock Inspector to Bottom'
								: 'Dock Inspector to Right'}
							aria-label={containersStore.inspectorDock === 'right'
								? 'Dock Inspector to Bottom'
								: 'Dock Inspector to Right'}
							onclick={() => containersStore.toggleInspectorDock()}
							class="flex h-[26px] w-[26px] items-center justify-center rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface)] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
						>
							{#if containersStore.inspectorDock === 'right'}
								<PanelBottom size={13} strokeWidth={1.8} />
							{:else}
								<PanelRight size={13} strokeWidth={1.8} />
							{/if}
						</button>
					</div>
				</div>

				{#if isDb}
					<div class="flex items-center gap-2">
						<button
							type="button"
							class="k-btn btn-primary h-8 flex-1 text-[12px]"
							onclick={() => void containersStore.openInDatabases(summary)}
						>
							Open in Databases
						</button>
						<button
							type="button"
							class="k-btn btn-calm h-8 px-3 text-[12px]"
							onclick={() => void containersStore.copyDbUrl(summary, detail)}
						>
							Copy URL
						</button>
					</div>
				{:else if primaryPort !== null}
					<button
						type="button"
						class="k-btn btn-primary h-8 w-full text-[12px]"
						disabled={!isRun}
						onclick={() =>
							void containersStore.openInBrowser(
								primaryHttpUrl ?? `http://localhost:${primaryPort}`
							)}
					>
						Open Browser (:{primaryPort})
					</button>
				{/if}

				<div class="k-seg-group w-full">
					<button
						type="button"
						class="h-8 flex-1 text-[11.5px] font-medium transition-colors hover:bg-[var(--k-surface-hover)] disabled:opacity-45"
						disabled={!isRun}
						onclick={() => containersStore.openTerminal(summary)}
					>
						Terminal
					</button>
					<button
						type="button"
						class="h-8 flex-1 text-[11.5px] font-medium transition-colors hover:bg-[var(--k-surface-hover)]"
						onclick={() => containersStore.openLogs(summary)}
					>
						Logs
					</button>
					{#if isRun || isPaused}
						<button
							type="button"
							class="h-8 flex-1 text-[11.5px] font-medium transition-colors hover:bg-[var(--k-surface-hover)] disabled:opacity-45"
							disabled={!online || busy}
							onclick={() =>
								void (isPaused
									? containersStore.unpauseContainer(summary)
									: containersStore.pauseContainer(summary))}
						>
							{isPaused ? 'Resume' : 'Pause'}
						</button>
					{:else}
						<button
							type="button"
							class="h-8 flex-1 text-[11.5px] font-medium transition-colors hover:bg-[var(--k-surface-hover)] disabled:opacity-45"
							disabled={!online || busy}
							onclick={() => void containersStore.startContainer(summary)}
						>
							Start
						</button>
					{/if}
					<button
						type="button"
						class="h-8 flex-1 text-[11.5px] font-medium transition-colors hover:bg-[var(--k-surface-hover)] disabled:opacity-45"
						disabled={!online || busy}
						onclick={() => void containersStore.restartContainer(summary)}
					>
						Restart
					</button>
				</div>
			</div>

			<div
				class={containersStore.inspectorDock === 'bottom'
					? 'grid grid-cols-1 gap-6 border-t border-[var(--k-border)] pt-5 md:grid-cols-2'
					: 'space-y-6'}
			>
			<!-- Configuration -->
			<div
				class={containersStore.inspectorDock === 'bottom'
					? 'space-y-3'
					: 'space-y-3 border-t border-[var(--k-border)] pt-5'}
			>
				<div class="flex items-center justify-between gap-2">
					<span class="text-[11px] font-semibold tracking-wider text-[var(--k-muted)] uppercase">
						Configuration
					</span>
					<button
						type="button"
						title="Edit & Recreate container"
						aria-label="Edit & Recreate"
						class="inline-flex items-center gap-1.5 rounded-[5px] px-1.5 py-0.5 text-[11.5px] font-medium text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] disabled:opacity-45"
						disabled={!online || !detail || busy}
						onclick={() => containersStore.openEditRecreateModal(null)}
					>
						<SlidersHorizontal size={12} />
						<span>Edit</span>
					</button>
				</div>

				<div class="space-y-2.5 text-[12.5px]">
					<div class="flex items-center justify-between gap-3">
						<span
							class="shrink-0 text-[var(--k-muted)]"
							title={summary.composeProject ? 'Managed by Compose (live rename supported)' : undefined}
						>
							Name
						</span>
						{#if editingName}
							<div class="flex min-w-0 items-center gap-1">
								<input
									bind:this={nameInputEl}
									type="text"
									bind:value={draftName}
									disabled={savingName}
									aria-label="Container name"
									onkeydown={handleRenameKeydown}
									class="w-[144px] rounded-[6px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2 py-0.5 text-[12.5px] font-medium text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
								/>
								<button
									type="button"
									title="Save name"
									aria-label="Save name"
									disabled={savingName}
									onclick={() => void commitRename()}
									class="rounded-[5px] p-1 text-[var(--k-running)] transition-colors hover:bg-[var(--k-surface-hover)]"
								>
									<Check size={13} />
								</button>
								<button
									type="button"
									title="Cancel rename"
									aria-label="Cancel rename"
									disabled={savingName}
									onclick={cancelRename}
									class="rounded-[5px] p-1 text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
								>
									<X size={12} />
								</button>
							</div>
						{:else}
							<div class="flex min-w-0 items-center gap-1.5">
								<!-- svelte-ignore a11y_no_static_element_interactions -->
								<span
									ondblclick={beginRename}
									title={summary.composeProject
										? 'Double-click to rename (Compose managed)'
										: 'Double-click to rename'}
									class="cursor-text truncate font-medium text-[var(--k-text)]"
								>
									{summary.name}
								</span>
								<button
									type="button"
									title="Rename container"
									aria-label="Rename container"
									disabled={!online || busy}
									onclick={beginRename}
									class="shrink-0 rounded-[5px] p-1 text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] disabled:opacity-45"
								>
									<Pencil size={11.5} />
								</button>
							</div>
						{/if}
					</div>

					<div class="flex items-center justify-between gap-3">
						<span class="text-[var(--k-muted)]">Port</span>
						<span class="truncate text-[var(--k-muted)] tabular-nums">{portSummaryText}</span>
					</div>

					<div class="flex items-center justify-between gap-4">
						<span class="shrink-0 text-[var(--k-muted)]">Status</span>
						<span
							class="truncate tabular-nums {/exited \([1-9]/i.test(summary.status)
								? 'text-[var(--k-danger)]'
								: 'text-[var(--k-muted)]'}"
						>
							{summary.status}
						</span>
					</div>

					{#if isRun && usageText}
						<div class="flex items-center justify-between gap-4">
							<span class="shrink-0 text-[var(--k-muted)]">CPU / memory</span>
							<span class="truncate text-[var(--k-muted)] tabular-nums">{usageText}</span>
						</div>
					{/if}

					<div class="flex items-center justify-between gap-4">
						<span class="shrink-0 text-[var(--k-muted)]">Image</span>
						<span class="truncate text-[var(--k-muted)] tabular-nums" title={summary.image}>
							{summary.image}
						</span>
					</div>

					<div class="flex items-center justify-between gap-3">
						<span class="shrink-0 text-[var(--k-muted)]">Network</span>
						<div class="flex min-w-0 items-center gap-1.5">
							<button
								type="button"
								title="Copy network"
								onclick={() => void copyText(primaryNetwork, 'Copied network', primaryNetwork)}
								class="truncate text-[var(--k-muted)] tabular-nums hover:text-[var(--k-text)]"
							>
								{primaryNetwork}
							</button>
							{#if hasNavigableNetwork}
								<button
									type="button"
									title="Open in Networks"
									aria-label="Open in Networks"
									onclick={() => void containersStore.openNetworkInNetworks(primaryNetwork)}
									class="shrink-0 rounded-[5px] p-1 text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
								>
									<ExternalLink size={11} />
								</button>
							{/if}
						</div>
					</div>

					<div class="flex items-center justify-between gap-4">
						<span class="text-[var(--k-muted)]">Container ID</span>
						<button
							type="button"
							title="Copy container ID"
							onclick={() =>
								void copyText(summary.id, 'Copied ID', summary.id.slice(0, 12))}
							class="font-keel-code text-[12px] text-[var(--k-muted)] hover:text-[var(--k-text)]"
						>
							{summary.id.slice(0, 12)}
						</button>
					</div>

					<div class="flex items-center justify-between gap-3">
						<span class="shrink-0 text-[var(--k-muted)]">Data Volume</span>
						<div class="flex min-w-0 items-center gap-1.5">
							{#if primaryMountNtfs}
								<span
									title="Windows NTFS 9P bind mount is slower than ext4 volume"
									class="shrink-0 rounded bg-[var(--k-paused-bg)] px-1.5 py-0.5 text-[10px] font-semibold text-[var(--k-paused)]"
								>
									NTFS
								</span>
							{/if}
							<span title={mountTooltip} class="truncate text-[var(--k-muted)]">
								{primaryMount ? primaryMount.source : 'None'}
							</span>
							{#if primaryMount && primaryMountNtfs}
								<button
									type="button"
									class="k-btn btn-calm shrink-0 px-1.5 py-0.5 text-[11px]"
									onclick={() =>
										void copyText(
											primaryMount.source,
											'Copied host path',
											primaryMount.source.replace(/\\/g, '/')
										)}
								>
									Folder
								</button>
							{/if}
						</div>
					</div>
				</div>
			</div>

			<!-- Environment Variables -->
			<div
				class={containersStore.inspectorDock === 'bottom'
					? 'space-y-2.5'
					: 'space-y-2.5 border-t border-[var(--k-border)] pt-5'}
			>
				<div class="flex items-center justify-between">
					<span class="text-[11px] font-semibold tracking-wider text-[var(--k-muted)] uppercase">
						Environment Variables
					</span>
					<div class="flex items-center gap-1.5">
						<button
							type="button"
							class="px-1.5 py-0.5 text-[11.5px] font-medium text-[var(--k-muted)] hover:text-[var(--k-text)]"
							onclick={() => {
								revealSecrets = !revealSecrets;
							}}
						>
							{revealSecrets ? 'Hide' : 'Reveal'}
						</button>
						<button
							type="button"
							title="Copy environment variables"
							aria-label="Copy environment variables"
							disabled={!detail || detail.env.length === 0}
							onclick={() => detail && void containersStore.copyEnvBlock(detail.env)}
							class="btn-calm rounded-[6px] p-1.5"
						>
							<Copy size={12} />
						</button>
					</div>
				</div>
				<div class="k-inset-card p-3.5">
					{#if !detail || detail.env.length === 0}
						<div class="font-keel-code text-[11.5px] text-[var(--k-muted)]">
							No environment variables configured.
						</div>
					{:else}
						<div class="no-scrollbar font-keel-code overflow-x-auto text-[11.5px] leading-[1.7]">
							{#each detail.env as entry (entry.key)}
								{@const secret = isSensitiveEnvVar(entry)}
								<div class="whitespace-nowrap">
									<span class="font-medium text-[var(--k-text)]">{entry.key}</span><span
										class="text-[var(--k-muted)]">=</span
									><span class="text-[var(--k-muted)]"
										>{secret && !revealSecrets ? '••••••••••••' : entry.value}</span
									>
								</div>
							{/each}
						</div>
					{/if}
				</div>
			</div>
			</div>

			<!-- Danger Zone -->
			<div
				class="flex items-center justify-between border-t border-[var(--k-border)] pt-4 text-[12.5px]"
			>
				<span class="text-[var(--k-muted)]">Remove instance</span>
				<button
					type="button"
					title="Remove container"
					aria-label="Remove {summary.name}"
					disabled={!online || busy}
					onclick={() => void containersStore.removeContainer(summary)}
					class="k-btn btn-danger px-3 py-1 text-[12px]"
				>
					Remove
				</button>
			</div>
		</div>
	{/if}
</aside>
