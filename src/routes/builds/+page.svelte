<script lang="ts">
	import { goto } from '$app/navigation';
	import { onMount } from 'svelte';
	import { Hammer, PanelBottom, PanelRight, Plus } from 'lucide-svelte';
	import PageHeader from '$lib/components/layout/PageHeader.svelte';
	import EmptyState from '$lib/components/shared/EmptyState.svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import SplitPane from '$lib/components/shared/SplitPane.svelte';
	import { keelClient, normalizeKeelError, type ActiveBuildEntry, type BuildImageSpec } from '$lib/ipc/client';
	import type { BuildRecord, BuildStatus, WslStatus } from '$lib/ipc/contracts';
	import { buildsNetworksStore } from '$lib/stores/buildsNetworks.svelte';
	import { engineStore } from '$lib/stores/engine.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';
	import { restartWsl2WithConsent } from '$lib/utils/wsl';
	import BuildImageModal from './BuildImageModal.svelte';

	function isTauriRuntime(): boolean {
		return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
	}

	let wslStatus = $state<WslStatus | null>(null);
	let raisingMemory = $state<boolean>(false);

	type BuildsViewTab = 'active' | 'history' | 'cache';
	type BuildsDrawerDock = 'bottom' | 'right';
	type OutputViewMode = 'steps' | 'logs';

	const DRAWER_DOCK_STORAGE_KEY = 'keel.builds.drawerDock';
	const DRAWER_HEIGHT_STORAGE_KEY = 'keel.builds.bottomDrawerHeight';
	const DRAWER_WIDTH_STORAGE_KEY = 'keel.builds.rightDrawerWidth';
	const DRAWER_DEFAULT_HEIGHT = 250;
	const DRAWER_DEFAULT_WIDTH = 420;

	let activeTab = $state<BuildsViewTab>('history');
	let outputViewMode = $state<OutputViewMode>('steps');
	let selectedIds = $state<string[]>([]);
	let nowSec = $state<number>(Math.floor(Date.now() / 1000));
	let drawerCollapsed = $state<boolean>(false);
	let drawerDock = $state<BuildsDrawerDock>('bottom');
	let drawerHeight = $state<number>(DRAWER_DEFAULT_HEIGHT);
	let drawerWidth = $state<number>(DRAWER_DEFAULT_WIDTH);

	let buildModalOpen = $state<boolean>(false);
	let modalInitialTag = $state<string>('');
	let modalInitialContext = $state<string>('');
	let modalInitialDockerfile = $state<string>('Dockerfile');

	// Segmented control thumb measurement (matches prototype data-seg-id="builds-tab")
	let segTrackEl = $state<HTMLDivElement | null>(null);
	let segBtnActive = $state<HTMLButtonElement | null>(null);
	let segBtnHistory = $state<HTMLButtonElement | null>(null);
	let segBtnCache = $state<HTMLButtonElement | null>(null);
	let thumbLeft = $state<number>(0);
	let thumbWidth = $state<number>(0);
	let thumbReady = $state<boolean>(false);
	let thumbAnimated = $state<boolean>(false);

	onMount(() => {
		if (typeof window !== 'undefined') {
			try {
				const savedDock = window.localStorage.getItem(DRAWER_DOCK_STORAGE_KEY);
				if (savedDock === 'bottom' || savedDock === 'right') {
					drawerDock = savedDock;
				}
			} catch {
				// Ignore storage errors
			}
		}

		void buildsNetworksStore.loadBuildsAndCache();
		void buildsNetworksStore.loadActiveBuilds();
		if (isTauriRuntime()) {
			void keelClient
				.getWslStatus()
				.then((status) => {
					wslStatus = status;
				})
				.catch(() => {});
		}
		return buildsNetworksStore.subscribeBuildProgress();
	});

	$effect(() => {
		const shouldPoll = activeTab === 'active' || buildsNetworksStore.activeBuilds.length > 0;
		if (!shouldPoll) return;
		const activeIdSnapshot = activeTab === 'active' ? buildsNetworksStore.selectedBuildId : null;
		const pollTimer = setInterval(() => {
			void buildsNetworksStore.loadActiveBuilds(activeIdSnapshot);
		}, 2000);
		const tickTimer = setInterval(() => {
			nowSec = Math.floor(Date.now() / 1000);
		}, 1000);
		return () => {
			clearInterval(pollTimer);
			clearInterval(tickTimer);
		};
	});

	function toggleDrawerDock(): void {
		drawerDock = drawerDock === 'bottom' ? 'right' : 'bottom';
		if (typeof window !== 'undefined') {
			try {
				window.localStorage.setItem(DRAWER_DOCK_STORAGE_KEY, drawerDock);
			} catch {
				// Ignore storage errors
			}
		}
	}

	function measureSegThumb(): void {
		if (!segTrackEl) return;
		const btn =
			activeTab === 'active'
				? segBtnActive
				: activeTab === 'history'
					? segBtnHistory
					: segBtnCache;
		if (!btn) {
			thumbReady = false;
			return;
		}
		thumbLeft = btn.offsetLeft;
		thumbWidth = btn.offsetWidth;
		thumbReady = true;
	}

	$effect(() => {
		void activeTab;
		void buildsNetworksStore.builds.length;
		void buildsNetworksStore.activeBuilds.length;
		measureSegThumb();

		let rafId = 0;
		if (!thumbAnimated && typeof requestAnimationFrame !== 'undefined') {
			rafId = requestAnimationFrame(() => {
				measureSegThumb();
				thumbAnimated = true;
			});
		}

		if (!segTrackEl || typeof ResizeObserver === 'undefined') {
			return () => {
				if (rafId) cancelAnimationFrame(rafId);
			};
		}
		const observer = new ResizeObserver(() => measureSegThumb());
		observer.observe(segTrackEl);
		return () => {
			if (rafId) cancelAnimationFrame(rafId);
			observer.disconnect();
		};
	});

	const activeQuery = $derived(navStore.getPageFilter('builds'));
	const normalizedQuery = $derived(activeQuery.trim().toLowerCase());

	const filteredActiveBuilds = $derived.by(() => {
		if (!normalizedQuery) return buildsNetworksStore.activeBuilds;
		return buildsNetworksStore.activeBuilds.filter((b) =>
			`${b.tag} ${b.contextPath} ${b.dockerfile} ${b.source ?? ''}`.toLowerCase().includes(normalizedQuery)
		);
	});

	const filteredBuilds = $derived.by(() => {
		if (!normalizedQuery) return buildsNetworksStore.builds;
		return buildsNetworksStore.builds.filter((b) =>
			`${b.tag} ${b.contextPath} ${b.dockerfile} ${b.status}`.toLowerCase().includes(normalizedQuery)
		);
	});

	const filteredCache = $derived.by(() => {
		if (!normalizedQuery) return buildsNetworksStore.cacheEntries;
		return buildsNetworksStore.cacheEntries.filter((entry) =>
			`${entry.cacheType} ${entry.description} ${entry.id}`.toLowerCase().includes(normalizedQuery)
		);
	});

	const selectedBuild = $derived.by(() => {
		const current = buildsNetworksStore.selectedBuild;
		if (activeTab === 'active') {
			if (current && filteredActiveBuilds.some((b) => b.id === current.id)) {
				return current;
			}
			return filteredActiveBuilds[0] ?? null;
		}
		if (current && filteredBuilds.some((b) => b.id === current.id)) {
			return current;
		}
		return filteredBuilds[0] ?? null;
	});

	const selectedLogs = $derived(
		selectedBuild ? (buildsNetworksStore.buildLogs[selectedBuild.id] ?? []) : []
	);

	const visibleBuildIds = $derived(filteredBuilds.map((b) => b.id));
	const selIds = $derived(
		selectedIds.filter((id) => buildsNetworksStore.builds.some((b) => b.id === id))
	);
	const allSelected = $derived(
		visibleBuildIds.length > 0 && visibleBuildIds.every((id) => selIds.includes(id))
	);
	const isPartial = $derived(selIds.length > 0 && !allSelected);
	const loadingSelectedDetails = $derived(
		Boolean(selectedBuild && buildsNetworksStore.loadingBuildDetailsId === selectedBuild.id)
	);
	const effectiveOutputView = $derived<OutputViewMode>(
		outputViewMode === 'steps' && (selectedBuild?.steps.length ?? 0) === 0 && selectedLogs.length > 0
			? 'logs'
			: outputViewMode
	);

	function toggleSelect(id: string): void {
		if (selIds.includes(id)) {
			selectedIds = selIds.filter((item) => item !== id);
		} else {
			selectedIds = [...selIds, id];
		}
	}

	function toggleSelectAll(): void {
		const anySelected = visibleBuildIds.some((id) => selIds.includes(id));
		if (anySelected) {
			selectedIds = selIds.filter((id) => !visibleBuildIds.includes(id));
		} else {
			selectedIds = [...new Set([...selIds, ...visibleBuildIds])];
		}
	}

	async function handleRemoveSingleBuild(build: BuildRecord): Promise<void> {
		const accepted = await navStore.confirm({
			title: `Remove build record ${build.tag}?`,
			message:
				build.source === 'cli'
					? 'Hides this CLI BuildKit session from Keel history without removing Docker images or layer cache.'
					: 'Removes this UI build record and its captured output logs from Keel history.',
			confirmLabel: 'Remove',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;
		await buildsNetworksStore.deleteBuilds([build.id]);
		selectedIds = selectedIds.filter((id) => id !== build.id);
	}

	async function handleBulkRemoveBuilds(): Promise<void> {
		if (selIds.length === 0) return;
		const targets = [...selIds];
		const accepted = await navStore.confirm({
			title: `Remove ${targets.length} build record${targets.length > 1 ? 's' : ''}?`,
			message:
				'Clears the selected entries from Keel build history without deleting local images or BuildKit cache layers.',
			confirmLabel: 'Remove',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;
		await buildsNetworksStore.deleteBuilds(targets);
		const targetSet = new Set(targets);
		selectedIds = selectedIds.filter((id) => !targetSet.has(id));
	}

	const selectedBuildAuthError = $derived.by(() => {
		const msg = selectedBuild?.errorMessage?.toLowerCase() ?? '';
		return (
			msg.includes('unauthorized') ||
			msg.includes('authentication required') ||
			msg.includes('container registries')
		);
	});

	const selectedBuildOomError = $derived.by(() => {
		const msg = selectedBuild?.errorMessage?.toLowerCase() ?? '';
		return (
			msg.includes('exit code: 137') ||
			msg.includes('exit code: 134') ||
			msg.includes('out of memory') ||
			msg.includes('javascript heap') ||
			msg.includes('oomkilled') ||
			msg.endsWith('killed')
		);
	});

	const lowMemoryWarning = $derived.by(() => {
		if (!wslStatus?.recommended) return null;
		const rec = wslStatus.recommended;
		if (wslStatus.memoryLimitGb <= 2 && rec.hostRamGb >= 12) {
			return {
				currentGb: wslStatus.memoryLimitGb,
				recommendedGb: rec.memoryLimitGb
			};
		}
		return null;
	});

	async function handleRaiseWslMemory(targetGb: number): Promise<void> {
		if (raisingMemory) return;
		if (!isTauriRuntime() || !wslStatus) {
			void goto('/settings');
			return;
		}
		raisingMemory = true;
		try {
			await keelClient.updateWslConfig({
				memoryLimitGb: targetGb,
				swapGb: Math.max(wslStatus.swapGb, 4),
				autoMemoryReclaim: 'gradual',
				sparseVhd: wslStatus.sparseVhd,
				dnsTunneling: wslStatus.dnsTunneling,
				autoProxy: wslStatus.autoProxy,
				guiApplications: wslStatus.guiApplications
			});
			if (!(await restartWsl2WithConsent())) {
				wslStatus = await keelClient.getWslStatus();
				navStore.pushToast({
					tone: 'info',
					title: 'RAM limit saved, WSL2 not restarted',
					detail: `${targetGb} GB applies after the next WSL2 restart.`
				});
				return;
			}
			wslStatus = await keelClient.getWslStatus();
			engineStore.setWslMemoryLimitGb(targetGb);
			await engineStore.refresh();
			navStore.pushToast({
				tone: 'success',
				title: `WSL2 RAM limit raised to ${targetGb} GB`,
				detail: 'autoMemoryReclaim=gradual keeps idle memory low when builds finish.'
			});
		} catch (err: unknown) {
			navStore.pushToast({
				tone: 'warning',
				title: 'Could not update WSL2 RAM limit automatically',
				detail: normalizeKeelError(err).message
			});
		} finally {
			raisingMemory = false;
		}
	}

	function formatSizeMb(bytes: number): string {
		if (!Number.isFinite(bytes) || bytes <= 0) return '0 MB';
		const mb = bytes / (1024 * 1024);
		return mb >= 1024 ? `${(mb / 1024).toFixed(2)} GB` : `${Math.round(mb)} MB`;
	}

	function formatBuildDuration(ms: number): string {
		if (!Number.isFinite(ms) || ms <= 0) return '0.0s';
		return `${(ms / 1000).toFixed(1)}s`;
	}

	function formatRelativeTime(startedAt: number): string {
		const tsMs = startedAt > 1e12 ? startedAt : startedAt * 1000;
		const diffSec = Math.max(0, Math.floor((Date.now() - tsMs) / 1000));
		if (diffSec < 60) return 'Just now';
		const diffMin = Math.floor(diffSec / 60);
		if (diffMin < 60) return `${diffMin} min${diffMin === 1 ? '' : 's'} ago`;
		const diffHr = Math.floor(diffMin / 60);
		if (diffHr < 24) return `${diffHr} hour${diffHr === 1 ? '' : 's'} ago`;
		const diffDays = Math.floor(diffHr / 24);
		if (diffDays === 1) return 'Yesterday';
		return `${diffDays} days ago`;
	}

	function cachedPct(record: BuildRecord): number {
		if (record.steps.length > 0) {
			const cached = record.steps.filter((s) => s.cached).length;
			return Math.round((cached / record.steps.length) * 100);
		}
		if (typeof record.totalSteps === 'number' && record.totalSteps > 0) {
			const cached = Math.max(0, record.cachedSteps ?? 0);
			return Math.round((cached / record.totalSteps) * 100);
		}
		return 0;
	}

	function statusDotClass(status: BuildStatus): string {
		if (status === 'succeeded') return 'bg-[var(--k-running)]';
		if (status === 'running') return 'bg-[var(--k-paused)] animate-pulse';
		return 'bg-[var(--k-danger)]';
	}

	function statusSummaryWord(status: BuildStatus): string {
		if (status === 'succeeded') return 'Succeeded';
		if (status === 'running') return 'Running';
		if (status === 'cancelled') return 'Cancelled';
		return 'Failed';
	}

	function formatActiveElapsed(startedAt: number, currentSec: number): string {
		const diff = Math.max(0, currentSec - startedAt);
		if (diff < 60) return `${diff}s`;
		const mins = Math.floor(diff / 60);
		const secs = diff % 60;
		return `${mins}m ${secs}s`;
	}

	function handleSegKeydown(event: KeyboardEvent): void {
		const order: BuildsViewTab[] = ['active', 'history', 'cache'];
		const idx = order.indexOf(activeTab);
		if (event.key === 'ArrowRight') {
			event.preventDefault();
			activeTab = order[(idx + 1) % order.length]!;
		} else if (event.key === 'ArrowLeft') {
			event.preventDefault();
			activeTab = order[(idx - 1 + order.length) % order.length]!;
		} else {
			return;
		}
		if (activeTab === 'active') {
			segBtnActive?.focus();
			void buildsNetworksStore.loadActiveBuilds(selectedBuild?.id ?? null);
		} else if (activeTab === 'history') {
			segBtnHistory?.focus();
		} else {
			segBtnCache?.focus();
		}
	}

	async function handleCancelActiveBuild(b: ActiveBuildEntry): Promise<void> {
		const accepted = await navStore.confirm({
			title: `Cancel active build ${b.tag}?`,
			message: 'Stops the running Docker build stream and marks the History entry as Cancelled.',
			confirmLabel: 'Cancel Build',
			cancelLabel: 'Keep Running',
			danger: true
		});
		if (!accepted) return;
		await buildsNetworksStore.cancelBuild(b);
	}

	function openNewBuildModal(): void {
		modalInitialTag = '';
		modalInitialContext = '';
		modalInitialDockerfile = 'Dockerfile';
		buildModalOpen = true;
	}

	async function handleStartBuild(spec: BuildImageSpec): Promise<void> {
		buildModalOpen = false;
		activeTab = 'active';
		drawerCollapsed = false;
		const promise = buildsNetworksStore.startBuild(spec);
		setTimeout(() => void buildsNetworksStore.loadActiveBuilds(), 150);
		await promise;
		activeTab = 'history';
	}

	async function handleRebuild(record: BuildRecord): Promise<void> {
		if (record.source === 'cli' || record.contextPath.startsWith('CLI ')) {
			modalInitialTag = record.tag;
			modalInitialContext = '';
			modalInitialDockerfile = record.dockerfile || 'Dockerfile';
			buildModalOpen = true;
			return;
		}
		activeTab = 'history';
		drawerCollapsed = false;
		await buildsNetworksStore.startBuild({
			tag: record.tag,
			contextPath: record.contextPath,
			dockerfile: record.dockerfile,
			noCache: false,
			buildArgs: {}
		});
	}

	async function handleCopyLogs(): Promise<void> {
		if (!selectedBuild) return;
		const copyingLogs = effectiveOutputView === 'logs' || selectedBuild.steps.length === 0;
		const lines = copyingLogs
			? selectedLogs
			: selectedBuild.steps.map(
					(s) =>
						`#${s.index} [${s.cached ? 'CACHED' : formatBuildDuration(s.durationMs)}] ${s.command}`
				);
		if (lines.length === 0) {
			navStore.pushToast({
				tone: 'info',
				title: copyingLogs ? 'No build logs to copy' : 'No build steps to copy'
			});
			return;
		}
		try {
			await navigator.clipboard.writeText(lines.join('\n'));
			navStore.pushToast({
				tone: 'success',
				title: copyingLogs
					? `Copied ${lines.length} log lines`
					: `Copied ${selectedBuild.steps.length} build steps`
			});
		} catch {
			navStore.pushToast({
				tone: 'warning',
				title: 'Clipboard access unavailable'
			});
		}
	}

	async function handlePruneCache(): Promise<void> {
		const reclaimableEntries = buildsNetworksStore.cacheEntries.filter((entry) => !entry.inUse);
		if (reclaimableEntries.length === 0) {
			navStore.pushToast({
				tone: 'info',
				title: 'Build cache is already clean'
			});
			return;
		}
		const reclaimableText = formatSizeMb(buildsNetworksStore.reclaimableCacheBytes);
		const accepted = await navStore.confirm({
			title: `Prune ${reclaimableText} of BuildKit cache?`,
			message: `Removes ${reclaimableEntries.length} stale build cache entries while keeping active layer caches intact.`,
			confirmLabel: 'Confirm',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;
		await buildsNetworksStore.pruneCache(false);
	}
</script>

<PageHeader title="Builds" description="BuildKit history, layer timings, and builder cache.">
	{#snippet actions()}
		<div class="flex flex-wrap items-center gap-2">
			<div
				bind:this={segTrackEl}
				class="k-seg-track"
				role="radiogroup"
				aria-label="Builds view mode"
				data-seg-id="builds-tab"
			>
				{#if thumbReady && thumbWidth > 0}
					<span
						class="k-seg-thumb"
						class:is-animated={thumbAnimated}
						aria-hidden="true"
						style="left: 0; width: {thumbWidth}px; transform: translateX({thumbLeft}px);"
					></span>
				{/if}
				<button
					bind:this={segBtnActive}
					type="button"
					role="radio"
					aria-checked={activeTab === 'active'}
					tabindex={activeTab === 'active' ? 0 : -1}
					onclick={() => {
						activeTab = 'active';
						void buildsNetworksStore.loadActiveBuilds();
					}}
					onkeydown={handleSegKeydown}
					class="k-seg-item tabular-nums {activeTab === 'active' ? 'is-active' : ''}"
				>
					Active ({buildsNetworksStore.activeBuilds.length})
				</button>
				<button
					bind:this={segBtnHistory}
					type="button"
					role="radio"
					aria-checked={activeTab === 'history'}
					tabindex={activeTab === 'history' ? 0 : -1}
					onclick={() => (activeTab = 'history')}
					onkeydown={handleSegKeydown}
					class="k-seg-item tabular-nums {activeTab === 'history' ? 'is-active' : ''}"
				>
					History ({buildsNetworksStore.builds.length})
				</button>
				<button
					bind:this={segBtnCache}
					type="button"
					role="radio"
					aria-checked={activeTab === 'cache'}
					aria-label="BuildKit Cache"
					tabindex={activeTab === 'cache' ? 0 : -1}
					onclick={() => (activeTab = 'cache')}
					onkeydown={handleSegKeydown}
					class="k-seg-item {activeTab === 'cache' ? 'is-active' : ''}"
				>
					Build Cache
				</button>
			</div>

			<button
				type="button"
				onclick={openNewBuildModal}
				disabled={buildsNetworksStore.building}
				class="k-btn btn-primary h-8 px-3.5 text-[12.5px]"
			>
				+ Build Image
			</button>

			<button
				type="button"
				onclick={() => void handlePruneCache()}
				disabled={buildsNetworksStore.reclaimableCacheBytes === 0 || buildsNetworksStore.pruningCache}
				class="k-btn btn-danger h-8 px-3 text-[12.5px] disabled:opacity-40"
			>
				{buildsNetworksStore.pruningCache
					? 'Pruning...'
					: `Prune Cache (${formatSizeMb(buildsNetworksStore.reclaimableCacheBytes)})`}
			</button>
		</div>
	{/snippet}
</PageHeader>

{#if activeTab === 'cache'}
	<div class="k-vscroll flex-1 overflow-y-auto px-6 py-7 space-y-5 md:px-10">
		{#if activeQuery}
			<div class="flex items-center justify-between gap-2 px-1">
				<span class="inline-flex items-center gap-1.5 rounded-full border border-[var(--k-border)] bg-[var(--k-surface)] px-2.5 py-1 text-[11.5px] text-[var(--k-muted)]">
					Filter: <span class="font-medium text-[var(--k-text)]">{activeQuery}</span>
					<button
						type="button"
						onclick={() => navStore.clearPageFilter('builds')}
						class="ml-0.5 hover:text-[var(--k-text)]"
						aria-label="Clear filter"
					>
						&times;
					</button>
				</span>
			</div>
		{/if}

		{#if buildsNetworksStore.lastBuildsError}
			<div class="flex items-center justify-between gap-2 rounded-[10px] border border-[var(--k-warning)]/30 bg-[var(--k-warning-soft)] px-4 py-2.5 text-[12px] text-[var(--k-warning)]">
				<span>{buildsNetworksStore.lastBuildsError}</span>
				<button
					type="button"
					class="k-btn btn-calm h-7 px-2.5 text-[11.5px]"
					onclick={() => void buildsNetworksStore.loadBuildsAndCache()}
				>
					Retry
				</button>
			</div>
		{/if}

		<div class="flex flex-wrap items-center justify-between gap-3 rounded-[11px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-5 py-3.5">
			<div class="text-[12.5px]">
				<span class="font-semibold tabular-nums">{formatSizeMb(buildsNetworksStore.totalCacheBytes)}</span>
				BuildKit cache stored
				<span class="mx-1.5 text-[var(--k-muted)]">&middot;</span>
				<span class="font-medium tabular-nums text-[var(--k-text)]">{formatSizeMb(buildsNetworksStore.reclaimableCacheBytes)}</span>
				safely reclaimable
			</div>
			<button
				type="button"
				onclick={() => void handlePruneCache()}
				disabled={buildsNetworksStore.reclaimableCacheBytes === 0 || buildsNetworksStore.pruningCache}
				class="k-btn btn-danger px-3 py-1 text-[12px] disabled:opacity-40"
			>
				Prune Reclaimable Cache
			</button>
		</div>

		<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden">
			{#if (!buildsNetworksStore.hasLoadedBuilds || buildsNetworksStore.loadingBuilds) && filteredCache.length === 0}
				<SkeletonRows variant="list" rows={5} />
			{:else if filteredCache.length > 0}
				{#each filteredCache as entry (entry.id)}
					<div class="flex flex-wrap items-center justify-between gap-3 px-5 py-4 transition-colors hover:bg-[var(--k-surface-hover)]/55">
						<div class="min-w-0 flex-1">
							<div class="flex items-center gap-2">
								<span class="truncate text-[13.5px] font-semibold">{entry.description}</span>
								<span
									class="rounded-[5px] px-2 py-0.5 text-[10.5px] font-medium {!entry.inUse
										? 'bg-[var(--k-paused-bg)] text-[var(--k-paused)]'
										: 'bg-[var(--k-surface-hover)] text-[var(--k-muted)]'}"
								>
									{!entry.inUse ? 'Reclaimable' : 'Active'}
								</span>
							</div>
							<div class="mt-1 text-[12px] text-[var(--k-muted)]">
								{entry.cacheType} &middot; Last used {entry.lastUsedAt ?? '-'}
							</div>
						</div>
						<div class="text-[12.5px] font-medium tabular-nums">
							{formatSizeMb(entry.sizeBytes)}
						</div>
					</div>
				{/each}
			{:else}
				<EmptyState
					compact={true}
					title={activeQuery ? 'No matching BuildKit cache entries' : 'BuildKit cache is empty'}
					description={activeQuery
						? 'Try clearing your search filter to inspect all cache layers.'
						: 'BuildKit layer and mount cache entries will appear here after your first build.'}
				>
					{#snippet icon()}
						<Hammer size={20} />
					{/snippet}
					{#snippet actions()}
						{#if activeQuery}
							<button
								type="button"
								class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
								onclick={() => navStore.clearPageFilter('builds')}
							>
								Clear Filter
							</button>
						{/if}
					{/snippet}
				</EmptyState>
			{/if}
		</div>
	</div>
{:else}
	{#snippet buildsActivePrimary()}
		<div class="k-vscroll min-h-0 flex-1 space-y-5 overflow-y-auto px-6 py-6 md:px-10">
			<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden">
				{#if filteredActiveBuilds.length > 0}
					{#each filteredActiveBuilds as b (b.id)}
						{@const isSel = selectedBuild?.id === b.id}
						{@const total = b.totalSteps ?? b.steps.length}
						{@const doneCount = b.steps.filter((s) => s.status === 'succeeded' || s.cached).length}
						{@const isCancelling = buildsNetworksStore.cancellingBuildIds.includes(b.id)}
						<!-- svelte-ignore a11y_click_events_have_key_events -->
						<!-- svelte-ignore a11y_no_static_element_interactions -->
						<div
							onclick={() => void buildsNetworksStore.selectBuild(b.id)}
							ondblclick={() => {
								drawerCollapsed = false;
								void buildsNetworksStore.selectBuild(b.id);
							}}
							class="flex cursor-pointer flex-wrap items-center justify-between gap-4 px-5 py-4 transition-colors {isSel
								? 'bg-[var(--k-row-selected)]'
								: 'hover:bg-[var(--k-surface-hover)]/65'}"
						>
							<div class="min-w-0 flex-1 space-y-1.5">
								<div class="flex flex-wrap items-center gap-2">
									<span class="h-[7px] w-[7px] shrink-0 rounded-full {b.stale ? 'bg-[var(--k-warning)]' : 'bg-[var(--k-paused)] animate-pulse'}"></span>
									<span class="truncate text-[13.5px] font-semibold">{b.tag}</span>
									<span class="rounded-[5px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-1.5 py-0.5 text-[10.5px] font-semibold uppercase tracking-wide text-[var(--k-muted)]">
										{b.source === 'cli' ? 'CLI' : 'Keel'}
									</span>
									{#if total > 0}
										<span class="rounded-[5px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-1.5 py-0.5 text-[11px] tabular-nums text-[var(--k-muted)]">
											Step {doneCount}/{total} · {b.cachedSteps ?? 0} cached
										</span>
									{/if}
									{#if b.stale}
										<span class="rounded-[5px] bg-[var(--k-warning-soft)] px-1.5 py-0.5 text-[10.5px] font-medium text-[var(--k-warning)]">
											Stale (&gt;30m idle)
										</span>
									{/if}
								</div>
								{#if b.recentLogs.length > 0}
									<div class="font-keel-code truncate text-[11.5px] text-[var(--k-muted)]">
										{b.recentLogs[b.recentLogs.length - 1]}
									</div>
								{:else}
									<div class="truncate text-[12px] text-[var(--k-muted)]">
										{b.contextPath} &middot; {b.dockerfile}
									</div>
								{/if}
							</div>
							<div class="flex shrink-0 items-center gap-3">
								<div class="text-right tabular-nums">
									<div class="text-[12.5px] font-semibold">
										{formatActiveElapsed(b.startedAt, nowSec)}
									</div>
									<div class="mt-0.5 text-[11px] text-[var(--k-muted)]">
										{formatRelativeTime(b.startedAt)}
									</div>
								</div>
								{#if b.canCancel}
									<button
										type="button"
										disabled={isCancelling}
										onclick={(e) => {
											e.stopPropagation();
											void handleCancelActiveBuild(b);
										}}
										class="k-btn btn-danger h-7 px-2.5 text-[11.5px] disabled:opacity-45"
									>
										{isCancelling ? 'Cancelling...' : 'Cancel'}
									</button>
								{:else}
									<span class="text-[11px] text-[var(--k-muted)]">
										Started from the terminal: press Ctrl+C there
									</span>
								{/if}
							</div>
						</div>
					{/each}
				{:else}
					<EmptyState
						compact={true}
						title={activeQuery ? 'No matching active builds' : 'No builds running right now'}
						description={activeQuery
							? 'Try clearing your search filter.'
							: 'Builds started from Keel or the terminal (docker build / compose build) appear here live with steps, logs, and elapsed time.'}
					>
						{#snippet icon()}
							<Hammer size={20} />
						{/snippet}
						{#snippet actions()}
							{#if activeQuery}
								<button
									type="button"
									class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
									onclick={() => navStore.clearPageFilter('builds')}
								>
									Clear Filter
								</button>
							{:else}
								<button
									type="button"
									class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
									onclick={openNewBuildModal}
								>
									<Plus size={14} />
									New Build
								</button>
							{/if}
						{/snippet}
					</EmptyState>
				{/if}
			</div>
		</div>
	{/snippet}

	{#snippet buildsHistoryPrimary()}
		<div class="k-vscroll min-h-0 flex-1 space-y-5 overflow-y-auto px-6 py-6 md:px-10">
			{#if activeQuery}
				<div class="flex items-center justify-between gap-2 px-1">
					<span class="inline-flex items-center gap-1.5 rounded-full border border-[var(--k-border)] bg-[var(--k-surface)] px-2.5 py-1 text-[11.5px] text-[var(--k-muted)]">
						Filter: <span class="font-medium text-[var(--k-text)]">{activeQuery}</span>
						<button
							type="button"
							onclick={() => navStore.clearPageFilter('builds')}
							class="ml-0.5 hover:text-[var(--k-text)]"
							aria-label="Clear filter"
						>
							&times;
						</button>
					</span>
				</div>
			{/if}

			{#if lowMemoryWarning}
				<div class="flex flex-wrap items-center justify-between gap-3 rounded-[10px] border border-[var(--k-warning)]/35 bg-[var(--k-warning-soft)] px-4 py-3 text-[12px] text-[var(--k-warning)]">
					<span>
						WSL2 memory limit is currently <strong>{lowMemoryWarning.currentGb} GB</strong>. Large Node/TypeScript builds may fail with OOM (exit 137/134). Raising the burst limit keeps idle RAM low via <span class="font-keel-code">autoMemoryReclaim=gradual</span>.
					</span>
					<button
						type="button"
						disabled={raisingMemory}
						onclick={() => void handleRaiseWslMemory(lowMemoryWarning.recommendedGb)}
						class="k-btn btn-calm h-7 px-3 text-[11.5px]"
					>
						{raisingMemory
							? 'Applying...'
							: `Raise to ${lowMemoryWarning.recommendedGb} GB & Restart WSL2`}
					</button>
				</div>
			{/if}

			{#if buildsNetworksStore.lastBuildsError}
				<div class="flex items-center justify-between gap-2 rounded-[10px] border border-[var(--k-warning)]/30 bg-[var(--k-warning-soft)] px-4 py-2.5 text-[12px] text-[var(--k-warning)]">
					<span>{buildsNetworksStore.lastBuildsError}</span>
					<button
						type="button"
						class="k-btn btn-calm h-7 px-2.5 text-[11.5px]"
						onclick={() => void buildsNetworksStore.loadBuildsAndCache()}
					>
						Retry
					</button>
				</div>
			{/if}

			<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden">
				{#if (!buildsNetworksStore.hasLoadedBuilds || buildsNetworksStore.loadingBuilds) && filteredBuilds.length === 0}
					<SkeletonRows variant="list" rows={5} />
				{:else if buildsNetworksStore.builds.length > 0}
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
								aria-label="Toggle select all builds"
							/>
							<span
								class="tabular-nums text-[12px] {selIds.length
									? 'font-semibold text-[var(--k-text)]'
									: 'font-medium text-[var(--k-muted)]'}"
							>
								{selIds.length ? `${selIds.length} selected` : `Select all (${visibleBuildIds.length})`}
							</span>
						</label>
						<button
							type="button"
							disabled={selIds.length === 0 || buildsNetworksStore.deletingBuilds}
							class="k-btn btn-danger px-3 py-1 text-[12px] disabled:pointer-events-none disabled:opacity-40"
							onclick={() => void handleBulkRemoveBuilds()}
						>
							Remove{selIds.length ? ` (${selIds.length})` : ''}
						</button>
					</div>

					{#if filteredBuilds.length > 0}
						{#each filteredBuilds as b (b.id)}
							{@const isSel = selectedBuild?.id === b.id}
							{@const isChecked = selIds.includes(b.id)}
							<!-- svelte-ignore a11y_click_events_have_key_events -->
							<!-- svelte-ignore a11y_no_static_element_interactions -->
							<div
								onclick={() => void buildsNetworksStore.selectBuild(b.id)}
								ondblclick={() => {
									drawerCollapsed = false;
									void buildsNetworksStore.selectBuild(b.id);
								}}
								class="relative flex cursor-pointer items-center justify-between gap-4 px-5 py-4 transition-colors {isSel || isChecked
									? 'bg-[var(--k-row-selected)]'
									: 'hover:bg-[var(--k-surface-hover)]/65'}"
							>
								<div class="flex min-w-0 flex-1 items-center gap-3.5">
									<!-- svelte-ignore a11y_click_events_have_key_events -->
									<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
									<label
										onclick={(e) => e.stopPropagation()}
										class="-my-4 -ml-5 flex cursor-pointer items-center self-stretch pr-2 pl-5 transition-colors hover:bg-[var(--k-surface-hover)]/45"
										aria-label="Select build {b.tag}"
									>
										<input
											type="checkbox"
											class="k-check"
											checked={isChecked}
											onchange={() => toggleSelect(b.id)}
										/>
									</label>
									<span class="h-[7px] w-[7px] shrink-0 rounded-full {statusDotClass(b.status)}"></span>
									<div class="min-w-0">
										<div class="flex items-center gap-2">
											<span class="truncate text-[13.5px] font-semibold">{b.tag}</span>
											<span class="rounded-[5px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-1.5 py-0.5 text-[10.5px] font-semibold uppercase tracking-wide text-[var(--k-muted)]">
												{b.source === 'cli' ? 'CLI' : 'UI'}
											</span>
											<span class="rounded-[5px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-1.5 py-0.5 text-[11px] tabular-nums text-[var(--k-muted)]">
												{cachedPct(b)}% cached
											</span>
										</div>
										<div class="mt-1 truncate text-[12px] text-[var(--k-muted)]">
											{b.contextPath} &middot; {b.dockerfile}
										</div>
									</div>
								</div>
								<div class="flex shrink-0 items-center gap-3.5">
									<div class="text-right tabular-nums">
										<div class="text-[12.5px] font-semibold">{formatBuildDuration(b.durationMs)}</div>
										<div class="mt-0.5 text-[11px] text-[var(--k-muted)]">
											{formatRelativeTime(b.startedAt)}
										</div>
									</div>
									<button
										type="button"
										disabled={buildsNetworksStore.deletingBuilds}
										onclick={(e) => {
											e.stopPropagation();
											void handleRemoveSingleBuild(b);
										}}
										class="k-btn btn-danger h-7 px-2.5 text-[11.5px] disabled:pointer-events-none disabled:opacity-40"
									>
										Remove
									</button>
								</div>
							</div>
						{/each}
					{:else}
						<EmptyState
							compact={true}
							title="No matching build records"
							description="Try clearing your search filter to view recent builds."
						>
							{#snippet icon()}
								<Hammer size={20} />
							{/snippet}
							{#snippet actions()}
								<button
									type="button"
									class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
									onclick={() => navStore.clearPageFilter('builds')}
								>
									Clear Filter
								</button>
							{/snippet}
						</EmptyState>
					{/if}
				{:else}
					<EmptyState
						compact={true}
						title="No image builds yet"
						description="Build an image from a Dockerfile to stream logs and inspect layer cache usage."
					>
						{#snippet icon()}
							<Hammer size={20} />
						{/snippet}
						{#snippet actions()}
							<button
								type="button"
								class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
								onclick={() => (buildModalOpen = true)}
							>
								<Plus size={14} />
								New Build
							</button>
						{/snippet}
					</EmptyState>
				{/if}
			</div>
		</div>
	{/snippet}

	{#snippet buildOutputSecondary()}
		{#if selectedBuild}
			<section
				id="build-output-pane"
				class="flex h-full min-h-0 w-full flex-col bg-[var(--k-surface-solid)]"
			>
				<div class="flex h-10 shrink-0 items-center justify-between gap-3 border-b border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5">
					<div class="flex min-w-0 items-center gap-2.5">
						<span class="h-2 w-2 shrink-0 rounded-full {statusDotClass(selectedBuild.status)}"></span>
						<span class="shrink-0 text-[11px] font-semibold tracking-wider text-[var(--k-muted)] uppercase">
							Build Output
						</span>
						<span class="select-none text-[var(--k-border-strong)]">/</span>
						<span class="truncate text-[12.5px] font-semibold">{selectedBuild.tag}</span>
						<span class="hidden truncate text-[12px] tabular-nums text-[var(--k-muted)] sm:inline">
							&middot; {statusSummaryWord(selectedBuild.status)} in {formatBuildDuration(selectedBuild.durationMs)}
							&middot; {cachedPct(selectedBuild)}% cached &middot; {selectedBuild.dockerfile}
						</span>
					</div>
					<div class="flex shrink-0 items-center gap-1.5">
						<div class="inline-flex h-7 items-center rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface)] p-0.5 text-[11px]">
							<button
								type="button"
								onclick={() => (outputViewMode = 'steps')}
								class="rounded-[4px] px-2 py-0.5 tabular-nums transition-colors {effectiveOutputView === 'steps'
									? 'bg-[var(--k-surface-hover)] font-semibold text-[var(--k-text)]'
									: 'text-[var(--k-muted)] hover:text-[var(--k-text)]'}"
							>
								Steps ({selectedBuild.steps.length})
							</button>
							<button
								type="button"
								onclick={() => (outputViewMode = 'logs')}
								class="rounded-[4px] px-2 py-0.5 tabular-nums transition-colors {effectiveOutputView === 'logs'
									? 'bg-[var(--k-surface-hover)] font-semibold text-[var(--k-text)]'
									: 'text-[var(--k-muted)] hover:text-[var(--k-text)]'}"
							>
								Logs ({selectedLogs.length})
							</button>
						</div>
						<button
							type="button"
							onclick={() => void handleCopyLogs()}
							class="k-btn btn-calm h-7 px-2.5 text-[11.5px]"
						>
							{effectiveOutputView === 'logs' ? 'Copy Logs' : 'Copy Steps'}
						</button>
						<button
							type="button"
							disabled={buildsNetworksStore.building}
							onclick={() => void handleRebuild(selectedBuild)}
							class="k-btn btn-primary h-7 px-2.5 text-[11.5px]"
						>
							Rebuild
						</button>
						<button
							type="button"
							onclick={toggleDrawerDock}
							title={drawerDock === 'bottom'
								? 'Dock Build Output to Right'
								: 'Dock Build Output to Bottom'}
							aria-label={drawerDock === 'bottom'
								? 'Dock Build Output to Right'
								: 'Dock Build Output to Bottom'}
							class="flex h-7 w-7 items-center justify-center rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface)] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
						>
							{#if drawerDock === 'bottom'}
								<PanelRight size={13} strokeWidth={1.8} />
							{:else}
								<PanelBottom size={13} strokeWidth={1.8} />
							{/if}
						</button>
					</div>
				</div>

				<div class="k-vscroll font-keel-code flex-1 overflow-y-auto px-6 py-3 text-[12px]">
					{#if selectedBuild.errorMessage}
						<div class="mb-2.5 flex flex-wrap items-center justify-between gap-2 rounded-[8px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3.5 py-2 break-words text-[var(--k-danger)]">
							<span>{selectedBuild.errorMessage}</span>
							<div class="flex shrink-0 items-center gap-2">
								{#if selectedBuildAuthError}
									<button
										type="button"
										class="k-btn btn-calm h-7 px-2.5 text-[11.5px]"
										onclick={() => void goto('/settings')}
									>
										Sign In to Registry
									</button>
								{/if}
								{#if selectedBuildOomError}
									<button
										type="button"
										disabled={raisingMemory}
										class="k-btn btn-calm h-7 px-2.5 text-[11.5px]"
										onclick={() =>
											void handleRaiseWslMemory(
												Math.max(wslStatus?.recommended?.memoryLimitGb ?? 6, 6)
											)}
									>
										{raisingMemory ? 'Updating...' : 'Raise WSL2 RAM Limit'}
									</button>
								{/if}
							</div>
						</div>
					{/if}

					{#if loadingSelectedDetails && selectedBuild.steps.length === 0 && selectedLogs.length === 0}
						<div class="py-4 text-center font-sans text-[12px] text-[var(--k-muted)]">
							Loading BuildKit steps and output logs...
						</div>
					{:else if effectiveOutputView === 'steps'}
						{#if selectedBuild.steps.length > 0}
							<div class="divide-y divide-[var(--k-border)]/60">
								{#each selectedBuild.steps as step (step.index)}
									<div class="-mx-2 flex items-start justify-between gap-4 rounded-[6px] px-2 py-2 transition-colors hover:bg-[var(--k-surface-hover)]/50">
										<div class="flex min-w-0 items-start gap-3 leading-relaxed {step.status === 'failed' ? 'text-[var(--k-danger)]' : ''}">
											<span class="w-6 shrink-0 select-none tabular-nums text-[var(--k-muted)]">
												#{step.index}
											</span>
											<span class="min-w-0 break-words">{step.command}</span>
										</div>
										<div class="flex shrink-0 items-center gap-2 pt-0.5 tabular-nums">
											{#if step.cached}
												<span class="rounded bg-[var(--k-running-bg)] px-1.5 py-0.5 text-[10px] font-semibold uppercase text-[var(--k-running)]">
													Cached
												</span>
											{/if}
											<span class="w-10 text-right text-[11.5px] text-[var(--k-muted)]">
												{formatBuildDuration(step.durationMs)}
											</span>
										</div>
									</div>
								{/each}
							</div>
						{:else if selectedBuild.source === 'cli'}
							<div class="flex flex-wrap items-center justify-between gap-3 rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-4 py-3 font-sans text-[12px] text-[var(--k-muted)]">
								<div>
									CLI BuildKit record
									{#if selectedBuild.totalSteps}
										&middot; <span class="font-medium text-[var(--k-text)]">{selectedBuild.cachedSteps ?? 0}/{selectedBuild.totalSteps}</span> cached steps
									{/if}
									&middot; Detailed step trace blob is unavailable for this record; inspect layer cache in <strong>Build Cache</strong>.
								</div>
								{#if selectedBuild.status === 'succeeded'}
									<button
										type="button"
										class="k-btn btn-calm h-7 px-2.5 text-[11.5px]"
										onclick={() => void goto('/images')}
									>
										View Images
									</button>
								{/if}
							</div>
						{:else}
							<div class="py-4 text-center font-sans text-[12px] text-[var(--k-muted)]">
								No build steps captured.
							</div>
						{/if}
					{:else if selectedLogs.length > 0}
						<div class="space-y-1">
							{#each selectedLogs as line, idx (idx)}
								<div class="whitespace-pre-wrap break-all {line.startsWith('ERROR:') || line.includes('FATAL ERROR') ? 'text-[var(--k-danger)] font-semibold' : line.includes('CACHED') ? 'text-[var(--k-running)]' : ''}">
									{line}
								</div>
							{/each}
						</div>
					{:else}
						<div class="py-4 text-center font-sans text-[12px] text-[var(--k-muted)]">
							No stdout/stderr output captured (steps may have completed from BuildKit cache).
						</div>
					{/if}
				</div>
			</section>
		{/if}
	{/snippet}

	{#if drawerDock === 'bottom'}
		<SplitPane
			direction="vertical"
			secondarySide="end"
			bind:secondarySize={drawerHeight}
			minSize={170}
			maxSize={560}
			collapsible={true}
			showCollapsedRail={Boolean(selectedBuild)}
			collapsed={!selectedBuild || drawerCollapsed}
			onToggleCollapse={() => (drawerCollapsed = !drawerCollapsed)}
			collapseLabel="Hide Build Output bottom drawer"
			expandLabel="Show Build Output bottom drawer"
			storageKey={DRAWER_HEIGHT_STORAGE_KEY}
			primary={activeTab === 'active' ? buildsActivePrimary : buildsHistoryPrimary}
			secondary={buildOutputSecondary}
		/>
	{:else}
		<SplitPane
			direction="horizontal"
			secondarySide="end"
			bind:secondarySize={drawerWidth}
			minSize={300}
			maxSize={620}
			collapsible={true}
			showCollapsedRail={Boolean(selectedBuild)}
			collapsed={!selectedBuild || drawerCollapsed}
			onToggleCollapse={() => (drawerCollapsed = !drawerCollapsed)}
			collapseLabel="Hide Build Output right panel"
			expandLabel="Show Build Output right panel"
			storageKey={DRAWER_WIDTH_STORAGE_KEY}
			primary={activeTab === 'active' ? buildsActivePrimary : buildsHistoryPrimary}
			secondary={buildOutputSecondary}
		/>
	{/if}
{/if}

<BuildImageModal
	open={buildModalOpen}
	submitting={buildsNetworksStore.building}
	initialTag={modalInitialTag}
	initialContextPath={modalInitialContext}
	initialDockerfile={modalInitialDockerfile}
	onClose={() => (buildModalOpen = false)}
	onSubmit={handleStartBuild}
/>
