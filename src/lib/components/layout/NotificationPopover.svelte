<script lang="ts">
	import { goto } from '$app/navigation';
	import { AlertTriangle, CheckCircle2, ChevronRight, Cpu, RefreshCw, ServerOff } from 'lucide-svelte';
	import { devRadarStore, type RadarTab } from '$lib/stores/devRadar.svelte';
	import { engineStore } from '$lib/stores/engine.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface Props {
		open: boolean;
		triggerEl: HTMLElement | null;
		onClose: () => void;
	}

	interface NotificationItem {
		id: string;
		kind: 'engine' | 'conflict' | 'orphan';
		title: string;
		detail: string;
		route: string;
		tab: RadarTab | null;
		badge: string;
	}

	let { open, triggerEl, onClose }: Props = $props();

	let panelEl = $state<HTMLDivElement | null>(null);

	const items = $derived.by<NotificationItem[]>(() => {
		const list: NotificationItem[] = [];

		if (engineStore.cliWakeNotice) {
			list.push({
				id: 'cli-wake-notice',
				kind: 'engine',
				title: 'Woken by docker CLI',
				detail: 'keel-wsl woke on demand from sleep for an incoming CLI request',
				route: '/settings',
				tab: null,
				badge: 'Wake'
			});
		}

		if (!engineStore.engineOnline) {
			if (engineStore.engineState === 'sleeping') {
				list.push({
					id: 'engine-sleeping',
					kind: 'engine',
					title: 'Engine Sleeping',
					detail: 'keel-wsl RAM released · Pipe stays listening and auto-wakes on docker CLI calls',
					route: '/settings',
					tab: null,
					badge: 'Sleep'
				});
			} else if (engineStore.engineState === 'waking') {
				list.push({
					id: 'engine-waking',
					kind: 'engine',
					title: 'Waking Engine...',
					detail: 'Starting keel-wsl and dockerd for incoming request',
					route: '/settings',
					tab: null,
					badge: 'Wake'
				});
			} else {
				list.push({
					id: 'engine-offline',
					kind: 'engine',
					title: 'Docker Engine Offline',
					detail: 'WSL2 engine is stopped · Open Settings to start or reconnect',
					route: '/settings',
					tab: null,
					badge: 'Engine'
				});
			}
		}

		const report = devRadarStore.report;
		if (report) {
			const conflictsByPort = new Map<number, string[]>();
			for (const entry of report.ports) {
				if (!entry.conflict) continue;
				const names = conflictsByPort.get(entry.localPort) ?? [];
				if (!names.includes(entry.processName)) {
					names.push(entry.processName);
				}
				conflictsByPort.set(entry.localPort, names);
			}

			for (const [port, names] of conflictsByPort.entries()) {
				list.push({
					id: `conflict-${port}`,
					kind: 'conflict',
					title: `Port :${port} conflict`,
					detail: names.length > 0 ? names.join(' vs ') : 'Multiple processes bound to port',
					route: '/dev-radar',
					tab: 'ports',
					badge: 'Port'
				});
			}

			for (const proc of report.mcpProcesses) {
				if (!proc.orphaned) continue;
				list.push({
					id: `orphan-${proc.pid}`,
					kind: 'orphan',
					title: `Orphaned ${proc.name}`,
					detail: `PID ${proc.pid} · ${Math.round(proc.memoryMb)} MB RAM`,
					route: '/dev-radar',
					tab: 'mcp',
					badge: 'MCP'
				});
			}
		} else if (engineStore.activeAlerts > 0) {
			list.push({
				id: 'radar-pending-alerts',
				kind: 'conflict',
				title: `${engineStore.activeAlerts} Dev Radar alert${engineStore.activeAlerts === 1 ? '' : 's'}`,
				detail: devRadarStore.scanning
					? 'Scanning active ports and MCP processes...'
					: 'Open Dev Radar to inspect conflicts and orphans',
				route: '/dev-radar',
				tab: 'ports',
				badge: 'Radar'
			});
		}

		return list;
	});

	function navigateToItem(item: NotificationItem): void {
		if (item.tab) {
			devRadarStore.activeTab = item.tab;
		}
		onClose();
		void goto(item.route);
	}

	function openDevRadar(): void {
		onClose();
		void goto('/dev-radar');
	}

	$effect(() => {
		if (!open) return;

		if (!devRadarStore.report && !devRadarStore.scanning) {
			void devRadarStore.scan(false);
		}

		const unregister = navStore.registerOverlay(
			'statusbar-notifications',
			OVERLAY_PRIORITY.POPOVER,
			onClose
		);

		const onPointerDown = (event: PointerEvent): void => {
			const target = event.target as Node | null;
			if (!target) return;
			if (panelEl?.contains(target)) return;
			if (triggerEl?.contains(target)) return;
			onClose();
		};

		window.addEventListener('pointerdown', onPointerDown, true);

		return () => {
			unregister();
			window.removeEventListener('pointerdown', onPointerDown, true);
		};
	});
</script>

{#if open}
	<div
		bind:this={panelEl}
		role="dialog"
		aria-label="Notifications preview"
		class="k-modal fixed right-3 bottom-[32px] z-50 flex w-[340px] max-w-[calc(100vw-24px)] flex-col overflow-hidden"
	>
		<div class="flex items-center justify-between gap-2 border-b border-[var(--k-border)] px-3.5 py-2.5">
			<div class="flex items-center gap-2">
				<span class="text-[12.5px] font-semibold text-[var(--k-text)]">Notifications</span>
				<span
					class="inline-flex h-[18px] min-w-[18px] items-center justify-center rounded-full px-1.5 text-[10.5px] font-semibold tabular-nums {items.length >
					0
						? 'bg-[var(--k-paused-bg)] text-[var(--k-paused)]'
						: 'bg-[var(--k-surface-hover)] text-[var(--k-muted)]'}"
				>
					{items.length}
				</span>
			</div>
			<button
				type="button"
				aria-label="Refresh alerts"
				disabled={devRadarStore.scanning}
				onclick={() => void devRadarStore.scan(true)}
				class="inline-flex h-6 w-6 items-center justify-center rounded-[6px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] disabled:opacity-50"
				title="Scan Dev Radar"
			>
				<RefreshCw size={12} class={devRadarStore.scanning ? 'animate-spin' : ''} />
			</button>
		</div>

		<div class="k-vscroll max-h-[280px] overflow-y-auto divide-y divide-[var(--k-border)]">
			{#if items.length > 0}
				{#each items as item (item.id)}
					<button
						type="button"
						onclick={() => navigateToItem(item)}
						class="flex w-full items-center justify-between gap-2.5 px-3.5 py-2.5 text-left transition-colors hover:bg-[var(--k-surface-hover)]"
					>
						<div class="flex min-w-0 items-start gap-2.5">
							<span
								class="mt-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded-[6px] bg-[var(--k-paused-bg)] text-[var(--k-paused)]"
							>
								{#if item.kind === 'engine'}
									<ServerOff size={13} />
								{:else if item.kind === 'orphan'}
									<Cpu size={13} />
								{:else}
									<AlertTriangle size={13} />
								{/if}
							</span>
							<div class="min-w-0">
								<div class="flex items-center gap-1.5">
									<span class="truncate text-[12px] font-semibold text-[var(--k-text)]">
										{item.title}
									</span>
									<span
										class="shrink-0 rounded-[4px] bg-[var(--k-surface-sub)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--k-muted)]"
									>
										{item.badge}
									</span>
								</div>
								<div class="truncate text-[11px] text-[var(--k-muted)]">{item.detail}</div>
							</div>
						</div>
						<ChevronRight size={13} class="shrink-0 text-[var(--k-muted)]" />
					</button>
				{/each}
			{:else}
				<div class="flex items-center gap-2.5 px-3.5 py-4">
					<span
						class="flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-[var(--k-running-bg)] text-[var(--k-running)]"
					>
						<CheckCircle2 size={14} />
					</span>
					<div class="min-w-0">
						<div class="text-[12px] font-semibold text-[var(--k-text)]">All clear</div>
						<div class="text-[11px] text-[var(--k-muted)]">
							No port conflicts or orphaned MCP processes.
						</div>
					</div>
				</div>
			{/if}
		</div>

		<div class="flex items-center justify-between border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-3.5 py-2">
			<span class="text-[11px] text-[var(--k-muted)]">
				{devRadarStore.scanning ? 'Scanning Dev Radar...' : `Last scan: ${devRadarStore.lastScanLabel}`}
			</span>
			<button
				type="button"
				onclick={openDevRadar}
				class="inline-flex items-center gap-1 text-[11.5px] font-medium text-[var(--k-text)] transition-colors hover:underline"
			>
				<span>Open Dev Radar</span>
				<ChevronRight size={12} />
			</button>
		</div>
	</div>
{/if}
