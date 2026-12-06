<script lang="ts">
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { AlertTriangle, Filter, Moon, Play, RefreshCw, Search, Sun, X } from 'lucide-svelte';
	import { engineStore } from '$lib/stores/engine.svelte';
	import { getRouteMeta, navStore, resolveRouteId } from '$lib/stores/navigation.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';

	const currentRouteId = $derived(resolveRouteId(page.url.pathname));
	const currentMeta = $derived(getRouteMeta(currentRouteId));
	const activeFilter = $derived(navStore.getPageFilter(currentRouteId));
	let isMaximized = $state<boolean>(false);

	function isTauriRuntime(): boolean {
		return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
	}

	onMount(() => {
		if (!isTauriRuntime()) return;
		let active = true;
		let unlisten: (() => void) | null = null;

		void (async () => {
			try {
				const { getCurrentWindow } = await import('@tauri-apps/api/window');
				const appWindow = getCurrentWindow();
				const syncMaximized = async (): Promise<void> => {
					try {
						const maximized = await appWindow.isMaximized();
						if (active) {
							isMaximized = maximized;
						}
					} catch {
						// Ignore window state query failures outside desktop runtime
					}
				};
				await syncMaximized();
				unlisten = await appWindow.onResized(() => {
					void syncMaximized();
				});
			} catch {
				// Ignore listener setup errors outside desktop runtime
			}
		})();

		return () => {
			active = false;
			unlisten?.();
		};
	});

	async function handleMinimize(): Promise<void> {
		if (!isTauriRuntime()) return;
		const { getCurrentWindow } = await import('@tauri-apps/api/window');
		await getCurrentWindow().minimize();
	}

	async function handleToggleMaximize(): Promise<void> {
		if (!isTauriRuntime()) return;
		const { getCurrentWindow } = await import('@tauri-apps/api/window');
		const appWindow = getCurrentWindow();
		await appWindow.toggleMaximize();
		isMaximized = await appWindow.isMaximized();
	}

	async function handleCloseToTray(): Promise<void> {
		if (!isTauriRuntime()) {
			navStore.pushToast({
				tone: 'info',
				title: 'Close to tray',
				detail: 'Window hides to the Windows system tray in the desktop runtime.'
			});
			return;
		}
		const { getCurrentWindow } = await import('@tauri-apps/api/window');
		await getCurrentWindow().close();
	}

	async function handleStartEngine(): Promise<void> {
		await engineStore.startEngine();
	}
</script>

<header class="shrink-0 border-b border-[var(--k-border)] bg-[var(--k-surface-solid)]">
	<!-- Row 1: Unified Control & Global Search Bar (h-[64px] with Herd-style top breathing room) -->
	<div
		class="flex h-[64px] items-start justify-between gap-3 pr-1 pl-4 select-none md:pl-10"
		data-tauri-drag-region
	>
		<div class="flex min-w-0 flex-1 items-center gap-2.5 pt-[18px]" data-tauri-drag-region>
			<button
				type="button"
				class="flex h-9 w-full max-w-[280px] min-w-0 items-center justify-between gap-3 rounded-full border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-4 text-[12.5px] text-[var(--k-text-muted)] transition-colors hover:border-[var(--k-border-strong)] hover:text-[var(--k-text-secondary)]"
				aria-label="Open global command palette (Ctrl+K)"
				onclick={() => navStore.openCmdk()}
			>
				<span class="flex items-center gap-2.5 truncate">
					<Search size={13.5} class="shrink-0" />
					<span class="truncate">Search</span>
				</span>
				<span class="hidden shrink-0 rounded border border-[var(--k-border)]/80 bg-[var(--k-surface)]/70 px-1.5 py-0.5 text-[10.5px] font-medium text-[var(--k-text-muted)] sm:inline">
					Ctrl K
				</span>
			</button>

			{#if activeFilter && currentMeta.filterable}
				<div
					class="flex h-[26px] max-w-[240px] items-center gap-1.5 rounded-full border border-[var(--k-border-strong)] bg-[var(--k-surface-solid)] px-2.5 text-[11.5px] text-[var(--k-text-primary)]"
				>
					<Filter size={11} class="shrink-0 text-[var(--k-text-secondary)]" />
					<span class="truncate">
						<span class="text-[var(--k-text-muted)]">{currentMeta.label}:</span>
						{activeFilter}
					</span>
					<button
						type="button"
						aria-label="Clear {currentMeta.label} filter"
						class="flex h-4 w-4 shrink-0 items-center justify-center rounded-full text-[var(--k-text-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text-primary)]"
						onclick={() => navStore.clearPageFilter(currentRouteId)}
					>
						<X size={11} />
					</button>
				</div>
			{/if}
		</div>

		<div class="flex shrink-0 items-start pt-0 self-start">
			<button
				id="theme-icon-btn"
				type="button"
				class="flex h-8 w-8 items-center justify-center rounded-[6px] text-[var(--k-text-muted)] transition-colors hover:bg-[var(--k-win-hover)] hover:text-[var(--k-text-primary)]"
				title={themeStore.isDark ? 'Switch to Light theme' : 'Switch to Dark theme'}
				aria-label={themeStore.isDark ? 'Switch to Light theme' : 'Switch to Dark theme'}
				onclick={() => themeStore.toggle()}
			>
				{#if themeStore.isDark}
					<Sun size={15} />
				{:else}
					<Moon size={15} />
				{/if}
			</button>

			<div class="flex items-center">
				<button
					type="button"
					class="flex h-8 w-10 items-center justify-center text-[var(--k-text-muted)] transition-colors hover:bg-[var(--k-win-hover)] hover:text-[var(--k-text-primary)]"
					title="Minimize"
					aria-label="Minimize"
					onclick={handleMinimize}
				>
					<svg width="11" height="11" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.3">
						<path d="M1.5 6h9" />
					</svg>
				</button>
				<button
					type="button"
					class="flex h-8 w-10 items-center justify-center text-[var(--k-text-muted)] transition-colors hover:bg-[var(--k-win-hover)] hover:text-[var(--k-text-primary)]"
					title={isMaximized ? 'Restore' : 'Maximize'}
					aria-label={isMaximized ? 'Restore' : 'Maximize'}
					onclick={handleToggleMaximize}
				>
					{#if isMaximized}
						<svg
							width="11"
							height="11"
							viewBox="0 0 12 12"
							fill="none"
							stroke="currentColor"
							stroke-width="1.2"
							stroke-linecap="round"
							stroke-linejoin="round"
						>
							<rect x="1.75" y="3.25" width="7" height="7" rx="1.2" />
							<path d="M3.75 3.25V2.45c0-.66.54-1.2 1.2-1.2h4.6c.66 0 1.2.54 1.2 1.2v4.6c0 .66-.54 1.2-1.2 1.2h-.8" />
						</svg>
					{:else}
						<svg width="10" height="10" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.2">
							<rect x="1.5" y="1.5" width="9" height="9" rx="1" />
						</svg>
					{/if}
				</button>
				<button
					type="button"
					class="flex h-8 w-10 items-center justify-center text-[var(--k-text-muted)] transition-colors hover:bg-[#E81123] hover:text-white"
					title="Close to System Tray"
					aria-label="Close"
					onclick={handleCloseToTray}
				>
					<svg
						width="11"
						height="11"
						viewBox="0 0 12 12"
						fill="none"
						stroke="currentColor"
						stroke-width="1.3"
						stroke-linecap="round"
					>
						<path d="M2 2l8 8M10 2l-8 8" />
					</svg>
				</button>
			</div>
		</div>
	</div>

	<!-- Row 2: Page Header Slot (portaled by PageHeader.svelte) -->
	<div
		id="keel-page-header-slot"
		class="flex flex-wrap items-end justify-between gap-4 px-6 pt-2 pb-5 md:px-10"
	></div>
</header>

<!-- Engine Offline Banner (directly under header) -->
{#if !engineStore.engineOnline}
	<div
		role="alert"
		class="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--k-warning)]/25 bg-[var(--k-warning-soft)] px-6 py-2 text-[12px] text-[var(--k-text-primary)] md:px-10"
	>
		<div class="flex min-w-0 items-center gap-2">
			<AlertTriangle size={14} class="shrink-0 text-[var(--k-warning)]" />
			<span class="truncate font-medium">Engine Offline</span>
			<span class="hidden truncate text-[var(--k-text-secondary)] sm:inline">
				{engineStore.lastError || 'Docker daemon is unreachable on local endpoints.'}
			</span>
		</div>
		<div class="flex shrink-0 items-center gap-2">
			<button
				type="button"
				data-testid="topbar-start-engine"
				disabled={engineStore.starting || engineStore.reconnecting}
				class="btn-primary h-7 shrink-0 px-2.5 text-[11.5px]"
				onclick={() => void handleStartEngine()}
			>
				<Play size={11} />
				<span>{engineStore.starting ? 'Starting...' : 'Start Engine'}</span>
			</button>
			<button
				type="button"
				data-testid="topbar-reconnect-engine"
				disabled={engineStore.starting || engineStore.reconnecting}
				class="btn-calm h-7 shrink-0 px-2.5 text-[11.5px]"
				onclick={() => void engineStore.reconnect()}
			>
				<RefreshCw size={12} class={engineStore.reconnecting ? 'animate-spin' : ''} />
				<span>{engineStore.reconnecting ? 'Reconnecting...' : 'Reconnect'}</span>
			</button>
		</div>
	</div>
{/if}
