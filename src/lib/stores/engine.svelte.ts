import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
	ENGINE_STATUS_EVENT,
	keelClient,
	normalizeKeelError,
	type EngineLifecycleState,
	type EngineStatus
} from '$lib/ipc/client';
import type { ContainerUsage, TelemetrySnapshot } from '$lib/ipc/contracts';
import { navStore } from './navigation.svelte';

function isTauriRuntime(): boolean {
	return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function isMockMode(): boolean {
	if (typeof window === 'undefined') return false;
	const param = new URLSearchParams(window.location.search).get('mock')?.trim().toLowerCase();
	if (
		param === '1' ||
		param === 'true' ||
		param === 'populated' ||
		param === 'offline' ||
		param === 'empty'
	) {
		return true;
	}
	return import.meta.env.VITE_KEEL_MOCK === '1' && !isTauriRuntime();
}

const OFFLINE_ZERO_SNAPSHOT: TelemetrySnapshot = {
	engineOnline: false,
	keelRamMb: 0,
	wslUsedMb: 0,
	wslLimitMb: 4096,
	cpuPct: 0,
	diskUsedGb: 0,
	reclaimableMb: 0,
	activeAlerts: 0,
	sampledAt: 0,
	runningContainers: 0,
	totalContainers: 0,
	activeEndpoint: null,
	wslDistro: null,
	containersRamMb: 0
};

const PREVIEW_DEFAULT_SNAPSHOT: TelemetrySnapshot = {
	engineOnline: true,
	keelRamMb: 36,
	wslUsedMb: 1420,
	wslLimitMb: 4096,
	cpuPct: 3.4,
	diskUsedGb: 12.8,
	reclaimableMb: 640,
	activeAlerts: 1,
	sampledAt: Date.now(),
	runningContainers: 3,
	totalContainers: 5,
	activeEndpoint: '//./pipe/keel_docker_engine',
	wslDistro: 'keel-wsl',
	containersRamMb: 486
};

const usePreviewDefaults = isMockMode() || !isTauriRuntime();

/** `1.8% · 212 MB`, leaving out what has not been measured yet. */
export function formatContainerUsage(usage: ContainerUsage | null): string {
	if (!usage) return '';
	const parts: string[] = [];
	if (usage.cpuPct !== null) parts.push(`${usage.cpuPct.toFixed(1)}%`);
	if (usage.memoryMb !== null) {
		parts.push(
			usage.memoryMb >= 1024
				? `${(usage.memoryMb / 1024).toFixed(1)} GB`
				: `${Math.round(usage.memoryMb)} MB`
		);
	}
	return parts.join(' · ');
}

class EngineStore {
	telemetry = $state<TelemetrySnapshot>(
		usePreviewDefaults ? { ...PREVIEW_DEFAULT_SNAPSHOT } : { ...OFFLINE_ZERO_SNAPSHOT }
	);
	runningContainers = $state<number>(usePreviewDefaults ? 3 : 0);
	totalContainers = $state<number>(usePreviewDefaults ? 5 : 0);
	reconnecting = $state<boolean>(false);
	starting = $state<boolean>(false);
	lastError = $state<string | null>(null);
	wslMemoryLimitGb = $state<number>(4);
	engineState = $state<EngineLifecycleState>(usePreviewDefaults ? 'running' : 'stopped');
	cliWakeNotice = $state<{ message: string; at: number } | null>(null);

	engineOnline = $derived<boolean>(this.telemetry.engineOnline);
	keelRamMb = $derived<number>(this.telemetry.keelRamMb);
	wslUsedMb = $derived<number>(this.telemetry.wslUsedMb);
	wslLimitMb = $derived<number>(this.telemetry.wslLimitMb);
	cpuPct = $derived<number>(this.telemetry.cpuPct);
	diskUsedGb = $derived<number>(this.telemetry.diskUsedGb);
	reclaimableMb = $derived<number>(this.telemetry.reclaimableMb);
	activeAlerts = $derived<number>(this.telemetry.activeAlerts);
	activeEndpoint = $derived<string | null>(this.telemetry.activeEndpoint ?? null);
	wslDistro = $derived<string | null>(this.telemetry.wslDistro ?? null);
	containersRamMb = $derived<number>(this.telemetry.containersRamMb ?? 0);
	private usageById = $derived(
		new Map((this.telemetry.containerUsage ?? []).map((usage) => [usage.id, usage]))
	);

	containerUsage(id: string): ContainerUsage | null {
		return this.usageById.get(id) ?? null;
	}

	applySnapshot(snap: TelemetrySnapshot): void {
		this.telemetry = snap;
		if (!snap.engineOnline) {
			this.runningContainers = 0;
			this.totalContainers = 0;
			if (this.engineState === 'running') {
				this.engineState = 'stopped';
			}
		} else {
			this.engineState = 'running';
			if (typeof snap.runningContainers === 'number') {
				this.runningContainers = Math.max(0, Math.floor(snap.runningContainers));
			}
			if (typeof snap.totalContainers === 'number') {
				this.totalContainers = Math.max(0, Math.floor(snap.totalContainers));
			}
		}
		this.lastError = null;
	}

	applyEngineStatus(status: EngineStatus): void {
		const nextState: EngineLifecycleState =
			status.state ?? (status.connected ? 'running' : 'stopped');
		this.engineState = nextState;
		this.telemetry = {
			...this.telemetry,
			engineOnline: status.connected,
			activeEndpoint: status.connected
				? status.endpoint || status.activePipe || this.telemetry.activeEndpoint || null
				: null,
			wslDistro: status.wslDistro ?? this.telemetry.wslDistro ?? null,
			sampledAt: Date.now()
		};
		if (nextState === 'sleeping' || nextState === 'stopped') {
			this.cliWakeNotice = null;
		}
		if (status.wokenByCli && nextState === 'running') {
			this.cliWakeNotice = {
				message: 'Woken by docker CLI',
				at: Date.now()
			};
		}
		if (!status.connected) {
			this.runningContainers = 0;
			this.totalContainers = 0;
			if (nextState === 'stopped' && status.message) {
				this.lastError = status.message;
			} else {
				this.lastError = null;
			}
		} else {
			this.lastError = null;
		}
	}

	dismissCliWakeNotice(): void {
		this.cliWakeNotice = null;
	}

	async refresh(): Promise<void> {
		if (!isTauriRuntime()) {
			return;
		}
		try {
			const snap = await keelClient.getTelemetrySnapshot();
			this.applySnapshot(snap);
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			this.lastError = normalized.message;
			this.telemetry = {
				...this.telemetry,
				engineOnline: false,
				runningContainers: 0,
				totalContainers: 0,
				activeEndpoint: null,
				sampledAt: Date.now()
			};
			this.runningContainers = 0;
			this.totalContainers = 0;
		}
	}

	init(intervalMs = 5000): () => void {
		if (typeof window === 'undefined' || !isTauriRuntime()) {
			return () => {};
		}

		let active = true;
		let unlistenTelemetry: UnlistenFn | null = null;
		let unlistenEngineStatus: UnlistenFn | null = null;

		void listen<TelemetrySnapshot>('telemetry:snapshot', (event) => {
			if (!active || !event.payload) return;
			this.applySnapshot(event.payload);
		})
			.then((fn) => {
				if (active) {
					unlistenTelemetry = fn;
				} else {
					fn();
				}
			})
			.catch(() => {});

		void listen<EngineStatus>(ENGINE_STATUS_EVENT, (event) => {
			if (!active || !event.payload) return;
			this.applyEngineStatus(event.payload);
			if (event.payload.connected) {
				void this.refresh();
			}
		})
			.then((fn) => {
				if (active) {
					unlistenEngineStatus = fn;
				} else {
					fn();
				}
			})
			.catch(() => {});

		void keelClient
			.getEngineStatus()
			.then((status) => {
				if (active && status) this.applyEngineStatus(status);
			})
			.catch(() => {});
		void this.refresh();
		const handle = window.setInterval(() => {
			void this.refresh();
		}, intervalMs);

		return () => {
			active = false;
			window.clearInterval(handle);
			unlistenTelemetry?.();
			unlistenEngineStatus?.();
		};
	}

	startPolling(intervalMs = 5000): () => void {
		return this.init(intervalMs);
	}

	async startEngine(): Promise<void> {
		if (this.starting || this.reconnecting) return;
		this.starting = true;
		try {
			if (isTauriRuntime()) {
				try {
					const status = await keelClient.startEngine();
					this.telemetry = {
						...this.telemetry,
						engineOnline: status.connected,
						activeEndpoint: status.connected
							? status.endpoint || status.activePipe || null
							: null,
						wslDistro: status.wslDistro ?? this.telemetry.wslDistro ?? null,
						sampledAt: Date.now()
					};
					if (status.connected) {
						this.lastError = null;
						await this.refresh();
						const endpoint =
							this.telemetry.activeEndpoint ?? (status.endpoint || status.activePipe);
						const distroNote = status.wslDistro ? ` via ${status.wslDistro}` : '';
						navStore.pushToast({
							tone: 'success',
							title: 'Docker Engine started',
							detail: `Connected${distroNote} (${endpoint}).`
						});
					} else {
						this.runningContainers = 0;
						this.totalContainers = 0;
						this.lastError = status.message ?? 'Verify WSL2 distro status and retry.';
						navStore.pushToast({
							tone: 'warning',
							title: 'Docker Engine still offline',
							detail: this.lastError
						});
					}
				} catch (err: unknown) {
					const normalized = normalizeKeelError(err);
					this.lastError = normalized.message;
					this.telemetry = {
						...this.telemetry,
						engineOnline: false,
						runningContainers: 0,
						totalContainers: 0,
						activeEndpoint: null,
						sampledAt: Date.now()
					};
					this.runningContainers = 0;
					this.totalContainers = 0;
					navStore.pushToast({
						tone: 'warning',
						title: 'Failed to start Docker Engine',
						detail: normalized.message
					});
				}
			} else {
				this.telemetry = {
					...this.telemetry,
					engineOnline: true,
					sampledAt: Date.now()
				};
				this.lastError = null;
				navStore.pushToast({
					tone: 'success',
					title: 'Docker Engine started',
					detail: 'Daemon is healthy.'
				});
			}
		} finally {
			this.starting = false;
		}
	}

	async reconnect(): Promise<void> {
		if (this.reconnecting || this.starting) return;
		this.reconnecting = true;
		try {
			if (isTauriRuntime()) {
				try {
					const snap = await keelClient.reconnectEngine();
					this.applySnapshot(snap);
				} catch (err: unknown) {
					const normalized = normalizeKeelError(err);
					this.lastError = normalized.message;
					this.telemetry = {
						...this.telemetry,
						engineOnline: false,
						runningContainers: 0,
						totalContainers: 0,
						activeEndpoint: null,
						sampledAt: Date.now()
					};
					this.runningContainers = 0;
					this.totalContainers = 0;
				}
			} else {
				this.telemetry = {
					...this.telemetry,
					engineOnline: true,
					sampledAt: Date.now()
				};
				this.lastError = null;
			}

			if (this.telemetry.engineOnline) {
				const endpoint = this.telemetry.activeEndpoint ?? '//./pipe/docker_engine';
				navStore.pushToast({
					tone: 'success',
					title: 'Docker Engine connected',
					detail: `Daemon pipe ${endpoint} is healthy.`
				});
			} else {
				navStore.pushToast({
					tone: 'warning',
					title: 'Docker Engine still offline',
					detail: this.lastError ?? 'Verify WSL2 distro status and retry.'
				});
			}
		} finally {
			this.reconnecting = false;
		}
	}

	simulateOffline(): void {
		this.telemetry = {
			...this.telemetry,
			engineOnline: false,
			runningContainers: 0,
			totalContainers: 0,
			activeEndpoint: null,
			sampledAt: Date.now()
		};
		this.runningContainers = 0;
		this.totalContainers = 0;
		navStore.pushToast({
			tone: 'warning',
			title: 'Docker Engine offline',
			detail: 'Use Reconnect in the top banner to restore connection.'
		});
	}

	setContainerCounts(running: number, total: number): void {
		this.runningContainers = running;
		this.totalContainers = total;
	}

	setWslMemoryLimitGb(gb: number): void {
		this.wslMemoryLimitGb = gb;
		this.telemetry = {
			...this.telemetry,
			wslLimitMb: gb * 1024
		};
	}

	setActiveAlerts(count: number): void {
		const normalized = Math.max(0, Math.floor(count));
		if (this.telemetry.activeAlerts === normalized) return;
		this.telemetry = {
			...this.telemetry,
			activeAlerts: normalized
		};
	}

	reduceReclaimableBytes(reclaimedBytes: number): void {
		if (!Number.isFinite(reclaimedBytes) || reclaimedBytes <= 0) return;
		const reclaimedMb = reclaimedBytes / (1024 * 1024);
		this.telemetry = {
			...this.telemetry,
			reclaimableMb: Math.max(0, Math.round(this.telemetry.reclaimableMb - reclaimedMb)),
			sampledAt: Date.now()
		};
	}
}

export const engineStore = new EngineStore();
