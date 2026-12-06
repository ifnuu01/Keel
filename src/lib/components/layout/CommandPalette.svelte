<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { Search, X } from 'lucide-svelte';
	import { engineStore } from '$lib/stores/engine.svelte';
	import {
		getRouteMeta,
		NAV_ROUTES,
		navStore,
		OVERLAY_PRIORITY,
		resolveRouteId
	} from '$lib/stores/navigation.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';

	interface PaletteEntry {
		id: string;
		title: string;
		subtitle: string;
		dot?: string;
		run: () => void;
	}

	let query = $state<string>('');
	let activeIndex = $state<number>(0);
	let inputEl = $state<HTMLInputElement | null>(null);
	let itemEls: Array<HTMLButtonElement | null> = [];

	const currentRouteId = $derived(resolveRouteId(page.url.pathname));
	const currentMeta = $derived(getRouteMeta(currentRouteId));
	const currentFilter = $derived(navStore.getPageFilter(currentRouteId));

	function resolveResourceDot(badge?: string): string | undefined {
		if (!badge) return undefined;
		const normalized = badge.toLowerCase();
		if (
			normalized === 'running' ||
			normalized === 'in use' ||
			normalized === 'healthy' ||
			normalized === 'active'
		) {
			return 'bg-[var(--k-running)]';
		}
		if (normalized === 'paused' || normalized === 'conflict' || normalized === 'warning') {
			return 'bg-[var(--k-paused)]';
		}
		if (normalized === 'exited' || normalized === 'stopped' || normalized === 'unused') {
			return 'bg-[var(--k-text-muted)] opacity-45';
		}
		return undefined;
	}

	const entries = $derived.by<PaletteEntry[]>(() => {
		const q = query.trim().toLowerCase();
		const rawQ = query.trim();
		const list: PaletteEntry[] = [];

		// 1. Filter current page action (replaces per-page search bars)
		if (currentMeta.filterable) {
			if (rawQ.length > 0) {
				list.push({
					id: `filter-${currentRouteId}`,
					title: `Filter ${currentMeta.label} by "${rawQ}"`,
					subtitle: 'List Filter',
					run: () => {
						navStore.setPageFilter(currentRouteId, rawQ);
						navStore.closeCmdk();
					}
				});
			} else if (currentFilter) {
				list.push({
					id: `clear-filter-${currentRouteId}`,
					title: `Clear ${currentMeta.label} filter ("${currentFilter}")`,
					subtitle: 'List Filter',
					run: () => {
						navStore.clearPageFilter(currentRouteId);
						navStore.closeCmdk();
					}
				});
			}
		}

		// 2. Registered live resources (containers, networks, ports, DB objects)
		for (const res of navStore.allResources) {
			const hay = `${res.title} ${res.subtitle} ${res.group} ${(res.keywords ?? []).join(' ')}`.toLowerCase();
			if (!q || hay.includes(q)) {
				list.push({
					id: `res-${res.id}`,
					title: res.title,
					subtitle: res.subtitle,
					dot: resolveResourceDot(res.badge),
					run: () => {
						navStore.closeCmdk();
						if (res.onSelect) {
							res.onSelect();
						} else {
							const meta = getRouteMeta(res.route);
							void goto(meta.href);
						}
					}
				});
			}
		}

		// 3. Navigation routes (preserves "Navigation" label for E2E & quick jump)
		for (const route of NAV_ROUTES) {
			const hay = `${route.label} ${route.description} ${route.keywords.join(' ')}`.toLowerCase();
			if (!q || hay.includes(q)) {
				list.push({
					id: `route-${route.id}`,
					title: route.label,
					subtitle: route.id === currentRouteId ? 'Navigation · Current' : 'Navigation',
					run: () => {
						navStore.closeCmdk();
						void goto(route.href);
					}
				});
			}
		}

		// 4. Quick actions
		const actions: PaletteEntry[] = [
			{
				id: 'action-toggle-sidebar',
				title: `${navStore.sidebarCollapsed ? 'Expand' : 'Collapse'} Sidebar (Ctrl+B)`,
				subtitle: 'Layout',
				run: () => {
					navStore.toggleSidebar();
					navStore.closeCmdk();
				}
			},
			{
				id: 'action-toggle-theme',
				title: themeStore.isDark ? 'Switch to Light Mode' : 'Switch to Dark Mode',
				subtitle: 'Appearance',
				run: () => {
					themeStore.toggle();
					navStore.closeCmdk();
				}
			},
			{
				id: 'action-reconnect-engine',
				title: 'Reconnect Docker Engine',
				subtitle: 'Action',
				run: () => {
					navStore.closeCmdk();
					void engineStore.reconnect();
				}
			}
		];

		for (const act of actions) {
			const hay = `${act.title} ${act.subtitle}`.toLowerCase();
			if (!q || hay.includes(q)) {
				list.push(act);
			}
		}

		return list;
	});

	$effect(() => {
		if (!navStore.cmdkOpen) return;
		query = '';
		activeIndex = 0;
		const unregister = navStore.registerOverlay(
			'command-palette',
			OVERLAY_PRIORITY.CMDK,
			() => navStore.closeCmdk()
		);
		queueMicrotask(() => {
			inputEl?.focus();
		});
		return unregister;
	});

	$effect(() => {
		if (activeIndex >= entries.length) {
			activeIndex = Math.max(0, entries.length - 1);
		}
	});

	function moveSelection(delta: number): void {
		if (entries.length === 0) return;
		activeIndex = (activeIndex + delta + entries.length) % entries.length;
		itemEls[activeIndex]?.scrollIntoView({ block: 'nearest' });
	}

	function handleKeydown(event: KeyboardEvent): void {
		if (event.key === 'ArrowDown') {
			event.preventDefault();
			moveSelection(1);
		} else if (event.key === 'ArrowUp') {
			event.preventDefault();
			moveSelection(-1);
		} else if (event.key === 'Enter') {
			event.preventDefault();
			const selected = entries[activeIndex];
			if (selected) selected.run();
		}
	}

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget) {
			navStore.closeCmdk();
		}
	}
</script>

{#if navStore.cmdkOpen}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div
		id="command-palette-backdrop"
		class="k-modal-backdrop z-[85] items-start justify-center px-4 pt-[12vh]"
		onclick={handleBackdropClick}
	>
		<div
			role="dialog"
			aria-modal="true"
			aria-label="Global Command Palette"
			class="k-modal flex max-h-[68vh] w-full max-w-[510px] flex-col overflow-hidden"
		>
			<!-- Search Input Row -->
			<div class="flex items-center gap-2.5 border-b border-[var(--k-border)] px-4 py-3">
				<Search size={14} class="shrink-0 text-[var(--k-text-muted)]" />
				<input
					bind:this={inputEl}
					bind:value={query}
					type="text"
					placeholder="Jump to container, page, or run action..."
					class="w-full min-w-0 bg-transparent text-[13px] text-[var(--k-text-primary)] placeholder:text-[var(--k-text-muted)] focus:outline-none"
					oninput={() => {
						activeIndex = 0;
					}}
					onkeydown={handleKeydown}
				/>
				{#if query}
					<button
						type="button"
						aria-label="Clear search query"
						class="flex h-5 w-5 shrink-0 items-center justify-center rounded text-[var(--k-text-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text-primary)]"
						onclick={() => {
							query = '';
							activeIndex = 0;
							inputEl?.focus();
						}}
					>
						<X size={13} />
					</button>
				{/if}
				<span
					class="shrink-0 rounded border border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-1.5 py-0.5 text-[11px] text-[var(--k-text-muted)]"
				>
					Esc
				</span>
			</div>

			<!-- Flat Crisp Results List -->
			<div
				id="cmd-list"
				class="k-vscroll max-h-[320px] flex-1 space-y-0.5 overflow-x-hidden overflow-y-auto p-1.5"
				role="listbox"
				aria-label="Command results"
			>
				{#if entries.length === 0}
					<div class="px-3 py-4 text-center text-[12.5px] text-[var(--k-text-muted)]">
						No matching commands.
					</div>
				{:else}
					{#each entries as entry, idx (entry.id)}
						{@const selected = idx === activeIndex}
						<button
							bind:this={itemEls[idx]}
							type="button"
							role="option"
							aria-selected={selected}
							class="flex w-full min-w-0 items-center justify-between gap-3 overflow-hidden rounded-[7px] px-3 py-2 text-left text-[13px] transition-colors {selected
								? 'bg-[var(--k-row-selected)] font-medium text-[var(--k-text-primary)]'
								: 'text-[var(--k-text-primary)] hover:bg-[var(--k-surface-hover)]'}"
							onmouseenter={() => {
								activeIndex = idx;
							}}
							onclick={() => entry.run()}
						>
							<span class="flex min-w-0 flex-1 items-center gap-2.5">
								{#if entry.dot}
									<span class="h-2 w-2 shrink-0 rounded-full {entry.dot}" aria-hidden="true"></span>
								{/if}
								<span class="truncate" title={entry.title}>{entry.title}</span>
							</span>
							<span
								class="max-w-[46%] min-w-0 shrink truncate text-right text-[11.5px] text-[var(--k-text-muted)]"
								title={entry.subtitle}
							>
								{entry.subtitle}
							</span>
						</button>
					{/each}
				{/if}
			</div>
		</div>
	</div>
{/if}
