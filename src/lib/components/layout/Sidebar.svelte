<script lang="ts">
	import { page } from '$app/state';
	import {
		Box,
		ChevronLeft,
		ChevronRight,
		Database,
		Hammer,
		HardDrive,
		Layers,
		Network,
		Radar,
		Settings
	} from 'lucide-svelte';
	import BrandMark from '$lib/components/shared/BrandMark.svelte';
	import { buildsNetworksStore } from '$lib/stores/buildsNetworks.svelte';
	import { engineStore } from '$lib/stores/engine.svelte';
	import {
		NAV_ROUTES,
		navStore,
		resolveRouteId,
		type NavRouteMeta,
		type RouteId
	} from '$lib/stores/navigation.svelte';

	const currentRouteId = $derived<RouteId>(resolveRouteId(page.url.pathname));
	const collapsed = $derived<boolean>(navStore.sidebarCollapsed);

	const engineRoutes = $derived(NAV_ROUTES.filter((r) => r.group === 'engine'));
	const devToolsRoutes = $derived(NAV_ROUTES.filter((r) => r.group === 'devtools'));
	const footerRoutes = $derived(NAV_ROUTES.filter((r) => r.group === 'footer'));

	let tooltipLabel = $state<string>('');
	let tooltipTop = $state<number>(0);
	let tooltipVisible = $state<boolean>(false);

	function getDynamicTip(route: NavRouteMeta): string {
		if (route.id === 'containers') {
			return `Containers (${engineStore.runningContainers}/${engineStore.totalContainers} running)`;
		}
		if (route.id === 'dev-radar' && engineStore.activeAlerts > 0) {
			const count = engineStore.activeAlerts;
			return `Dev Radar · ${count} alert${count > 1 ? 's' : ''}`;
		}
		return route.label;
	}

	function showRailTooltip(event: MouseEvent | FocusEvent, label: string): void {
		if (!collapsed) return;
		const el = event.currentTarget as HTMLElement | null;
		if (!el) return;
		const rect = el.getBoundingClientRect();
		tooltipLabel = label;
		tooltipTop = rect.top + rect.height / 2;
		tooltipVisible = true;
	}

	function hideRailTooltip(): void {
		tooltipVisible = false;
	}

	$effect(() => {
		if (!collapsed) {
			tooltipVisible = false;
		}
	});
</script>

{#snippet routeIcon(id: RouteId)}
	{@const iconSize = collapsed ? 16 : 15}
	{#if id === 'containers'}
		<Box size={iconSize} strokeWidth={1.8} class="shrink-0" />
	{:else if id === 'images'}
		<Layers size={iconSize} strokeWidth={1.8} class="shrink-0" />
	{:else if id === 'volumes'}
		<HardDrive size={iconSize} strokeWidth={1.8} class="shrink-0" />
	{:else if id === 'builds'}
		<Hammer size={iconSize} strokeWidth={1.8} class="shrink-0" />
	{:else if id === 'networks'}
		<Network size={iconSize} strokeWidth={1.8} class="shrink-0" />
	{:else if id === 'dev-radar'}
		<Radar size={iconSize} strokeWidth={1.8} class="shrink-0" />
	{:else if id === 'databases'}
		<Database size={iconSize} strokeWidth={1.8} class="shrink-0" />
	{:else}
		<Settings size={iconSize} strokeWidth={1.8} class="shrink-0" />
	{/if}
{/snippet}

{#snippet navItem(route: NavRouteMeta)}
	{@const active = currentRouteId === route.id}
	{@const hasRadarAlerts = route.id === 'dev-radar' && engineStore.activeAlerts > 0}
	{@const hasActiveBuilds = route.id === 'builds' && buildsNetworksStore.activeBuilds.length > 0}
	{@const tipText = getDynamicTip(route)}
	<a
		href={route.href}
		aria-current={active ? 'page' : undefined}
		aria-label={route.label}
		class="relative flex w-full items-center rounded-[8px] text-[13px] transition-all {collapsed
			? 'h-9 justify-center px-0'
			: 'gap-2.5 px-2.5 py-2'} {active
			? `bg-[var(--k-surface)] font-semibold text-[var(--k-text-primary)] shadow-[var(--k-pill-shadow)] ${collapsed ? 'border border-[var(--k-border)]/80' : ''}`
			: 'font-medium text-[var(--k-text-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text-primary)]'}"
		onmouseenter={(e) => showRailTooltip(e, tipText)}
		onmouseleave={hideRailTooltip}
		onfocus={(e) => showRailTooltip(e, tipText)}
		onblur={hideRailTooltip}
	>
		{@render routeIcon(route.id)}

		{#if !collapsed}
			<span class="truncate">{route.label}</span>
		{/if}

		{#if hasRadarAlerts}
			<span
				class="{collapsed
					? 'absolute top-1.5 right-2'
					: 'ml-auto'} h-1.5 w-1.5 shrink-0 rounded-full bg-[var(--k-warning)]"
				aria-hidden="true"
			></span>
		{:else if hasActiveBuilds}
			<span
				class="{collapsed
					? 'absolute top-1.5 right-2'
					: 'ml-auto'} h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-[var(--k-paused)]"
				aria-hidden="true"
			></span>
		{/if}
	</a>
{/snippet}

<aside
	id="keel-sidebar"
	aria-label="Primary navigation"
	class="relative flex h-full shrink-0 flex-col border-r border-[var(--k-border)] bg-[var(--k-sidebar)] pt-0 pb-3 select-none {collapsed
		? 'is-collapsed w-[60px] px-[7px]'
		: 'w-[196px] px-3.5 xl:w-[216px]'}"
>
	<!-- Floating Edge Collapse/Expand Handle -->
	<button
		id="sidebar-edge-btn"
		type="button"
		onclick={() => navStore.toggleSidebar()}
		aria-label="Toggle sidebar"
		title={collapsed ? 'Expand sidebar (Ctrl+B)' : 'Collapse sidebar (Ctrl+B)'}
		class="sidebar-edge-btn flex items-center justify-center hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text-primary)]"
	>
		{#if collapsed}
			<ChevronRight size={11} strokeWidth={2.2} />
		{:else}
			<ChevronLeft size={11} strokeWidth={2.2} />
		{/if}
	</button>

	<!-- Clean Level Brand Mark (Matches Topbar h-[64px] Herd-style breathing room, no bottom border) -->
	<div
		id="sidebar-brand-row"
		class="mb-2 flex h-[64px] shrink-0 items-start pt-[20px] {collapsed ? 'justify-center px-0' : 'px-2.5'}"
	>
		<a
			href="/containers"
			class="flex h-8 min-w-0 items-center gap-2.5 text-left text-[var(--k-text-primary)] no-underline"
			title="Keel"
			aria-label="Keel home"
			onmouseenter={(e) => showRailTooltip(e, 'Keel')}
			onmouseleave={hideRailTooltip}
		>
			<BrandMark size={21} class="shrink-0 text-[var(--k-text-primary)]" />
			{#if !collapsed}
				<span class="sidebar-label truncate text-[15px] font-bold tracking-tight">Keel</span>
			{/if}
		</a>
	</div>

	<!-- Primary Navigation (no uppercase group labels) -->
	<nav
		class="k-vscroll flex-1 space-y-3 overflow-x-hidden overflow-y-auto pr-0.5"
		aria-label="Primary navigation"
	>
		<div class="space-y-0.5">
			{#each engineRoutes as route (route.id)}
				{@render navItem(route)}
			{/each}
		</div>

		<div class="space-y-0.5 border-t border-[var(--k-border)]/80 pt-2.5">
			{#each devToolsRoutes as route (route.id)}
				{@render navItem(route)}
			{/each}
		</div>
	</nav>

	<!-- Pinned Settings Footer -->
	<div class="mt-2 shrink-0 border-t border-[var(--k-border)]/80 pt-2.5">
		{#each footerRoutes as route (route.id)}
			{@render navItem(route)}
		{/each}
	</div>
</aside>

<!-- Floating Icon-Rail Tooltip (never clipped by sidebar overflow) -->
{#if collapsed && tooltipVisible && tooltipLabel}
	<div
		id="rail-tooltip"
		role="tooltip"
		style="top: {tooltipTop}px; left: 68px; transform: translateY(-50%);"
	>
		{tooltipLabel}
	</div>
{/if}
