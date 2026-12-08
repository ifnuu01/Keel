<script lang="ts">
	import { goto } from '$app/navigation';
	import { Bell } from 'lucide-svelte';
	import NotificationPopover from '$lib/components/layout/NotificationPopover.svelte';
	import { devRadarStore } from '$lib/stores/devRadar.svelte';
	import { engineStore } from '$lib/stores/engine.svelte';

	let notificationsOpen = $state<boolean>(false);
	let notifBtnEl = $state<HTMLButtonElement | null>(null);

	const alertCount = $derived<number>(
		Math.max(engineStore.activeAlerts, devRadarStore.totalAlerts) +
			(engineStore.engineOnline ||
			engineStore.engineState === 'sleeping' ||
			engineStore.engineState === 'waking'
				? 0
				: 1) +
			(engineStore.cliWakeNotice ? 1 : 0)
	);
	const alertBadgeText = $derived<string>(alertCount > 99 ? '99+' : String(alertCount));

	function formatSizeMb(mb: number): string {
		if (mb >= 1024) {
			return `${(mb / 1024).toFixed(1)} GB`;
		}
		return `${Math.round(mb)} MB`;
	}

	const cpuLabel = $derived(`${engineStore.cpuPct.toFixed(2)}%`);
	const wslRamLabel = $derived(formatSizeMb(engineStore.wslUsedMb));
	const wslLimitLabel = $derived(
		engineStore.wslLimitMb > 0
			? formatSizeMb(engineStore.wslLimitMb)
			: `${engineStore.wslMemoryLimitGb}.0 GB`
	);
	const engineStatusLabel = $derived.by(() => {
		if (engineStore.engineState === 'running' || engineStore.engineOnline) return 'Docker Engine';
		if (engineStore.engineState === 'sleeping') return 'Sleeping';
		if (engineStore.engineState === 'waking') return 'Waking...';
		return 'Engine Offline';
	});
	const engineDotClass = $derived.by(() => {
		if (engineStore.engineState === 'running' || engineStore.engineOnline) return 'bg-[var(--k-success)]';
		if (engineStore.engineState === 'sleeping') return 'bg-[var(--k-muted)]';
		if (engineStore.engineState === 'waking') return 'bg-[var(--k-warning)] animate-pulse';
		return 'bg-[var(--k-warning)]';
	});
	const engineTooltip = $derived.by(() => {
		if (engineStore.engineOnline) {
			return `Connected via ${engineStore.activeEndpoint ?? '//./pipe/keel_docker_engine'}`;
		}
		if (engineStore.engineState === 'sleeping') {
			return 'keel-wsl sleeping — CLI Named Pipe stays open and wakes automatically on demand';
		}
		if (engineStore.engineState === 'waking') {
			return 'Waking keel-wsl Docker Engine...';
		}
		return 'Docker Engine / WSL2 stopped (click Settings to start)';
	});
	const containersRamLabel = $derived(formatSizeMb(engineStore.containersRamMb));
	const wslMemoryHigh = $derived(
		engineStore.engineOnline &&
			engineStore.wslLimitMb > 0 &&
			engineStore.wslUsedMb / engineStore.wslLimitMb >= 0.88
	);
	const wslTooltip = $derived(
		`${
			engineStore.wslDistro
				? `WSL2 VM (${engineStore.wslDistro}): ${wslRamLabel} / ${wslLimitLabel} limit · Containers: ${containersRamLabel}`
				: `WSL2 VM: ${wslRamLabel} / ${wslLimitLabel} limit · Containers: ${containersRamLabel}`
		}${wslMemoryHigh ? ' · Memory pressure ≥88% (consider raising WSL2 RAM limit in Settings)' : ''}`
	);
</script>

<footer
	id="keel-statusbar"
	aria-label="System telemetry status bar"
	class="relative z-20 flex h-[26px] shrink-0 items-center justify-between gap-3 overflow-hidden border-t border-[var(--k-border)] bg-[var(--k-sidebar)] px-3 text-[11.5px] whitespace-nowrap text-[var(--k-text-muted)] select-none"
>
	<!-- Left Cluster: Engine State, Running Count, Keel RAM -->
	<div class="flex min-w-0 items-center gap-3">
		<button
			type="button"
			onclick={() => void goto('/settings')}
			title={engineTooltip}
			class="inline-flex items-center gap-1.5 transition-colors hover:text-[var(--k-text-primary)]"
		>
			<span
				class="h-1.5 w-1.5 shrink-0 rounded-full {engineDotClass}"
				aria-hidden="true"
			></span>
			<span>{engineStatusLabel}</span>
		</button>

		<button
			type="button"
			onclick={() => void goto('/containers')}
			title="Active local containers"
			class="inline-flex items-center gap-1 tabular-nums transition-colors hover:text-[var(--k-text-primary)]"
		>
			<span>{engineStore.runningContainers}/{engineStore.totalContainers} running</span>
		</button>

		<button
			type="button"
			onclick={() => void goto('/settings')}
			title="Keel UI RAM: {Math.round(engineStore.keelRamMb)} MB active · <15 MB in tray"
			class="hidden items-center gap-1 border-l border-[var(--k-border)] pl-3 tabular-nums transition-colors hover:text-[var(--k-text-primary)] sm:inline-flex"
		>
			<span>
				Keel <span class="font-medium text-[var(--k-text-primary)]">{Math.round(engineStore.keelRamMb)} MB</span>
			</span>
		</button>
	</div>

	<!-- Right Cluster: RAM, CPU, Disk, Reclaimable, Dev Radar Bell -->
	<div class="flex items-center gap-3.5 tabular-nums">
		<button
			type="button"
			onclick={() => void goto('/settings')}
			title={wslTooltip}
			class="hidden items-center gap-1 transition-colors hover:text-[var(--k-text-primary)] sm:inline-flex {wslMemoryHigh
				? 'text-[var(--k-warning)]'
				: ''}"
		>
			RAM
			<span class="font-medium {wslMemoryHigh ? 'text-[var(--k-warning)]' : 'text-[var(--k-text-primary)]'}">
				{wslRamLabel}
			</span>
		</button>

		<span
			title="Host & WSL2 CPU usage"
			class="hidden cursor-default items-center gap-1 transition-colors hover:text-[var(--k-text-primary)] sm:inline-flex"
		>
			CPU <span class="font-medium text-[var(--k-text-primary)]">{cpuLabel}</span>
		</span>

		<button
			type="button"
			onclick={() => void goto('/builds')}
			title="Docker virtual disk usage"
			class="hidden items-center gap-1 transition-colors hover:text-[var(--k-text-primary)] md:inline-flex"
		>
			Disk <span class="font-medium text-[var(--k-text-primary)]">{engineStore.diskUsedGb.toFixed(1)} GB</span>
		</button>

		<button
			type="button"
			onclick={() => void goto('/builds')}
			title="Reclaimable space (dangling images, unused volumes, and BuildKit cache)"
			class="transition-colors hover:text-[var(--k-text-primary)]"
		>
			Reclaimable <span class="font-medium text-[var(--k-text-primary)]">{formatSizeMb(engineStore.reclaimableMb)}</span>
		</button>

		<button
			bind:this={notifBtnEl}
			type="button"
			onclick={() => {
				notificationsOpen = !notificationsOpen;
			}}
			title={alertCount > 0
				? `${alertCount} active alert(s) · Click to preview notifications`
				: 'No active alerts · Click to preview'}
			aria-label="Notifications"
			aria-expanded={notificationsOpen}
			aria-haspopup="dialog"
			class="inline-flex items-center gap-1 rounded-[5px] px-1.5 py-0.5 transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text-primary)] {alertCount >
			0
				? 'text-[var(--k-text-primary)]'
				: ''}"
		>
			<Bell size={13} strokeWidth={1.9} />
			{#if alertCount > 0}
				<span
					data-testid="statusbar-alert-count"
					class="inline-flex h-[15px] min-w-[16px] items-center justify-center rounded-full bg-[var(--k-paused-bg)] px-1 text-[10px] font-semibold leading-none text-[var(--k-paused)] tabular-nums"
				>
					{alertBadgeText}
				</span>
			{/if}
		</button>
	</div>
</footer>

<NotificationPopover
	open={notificationsOpen}
	triggerEl={notifBtnEl}
	onClose={() => (notificationsOpen = false)}
/>
