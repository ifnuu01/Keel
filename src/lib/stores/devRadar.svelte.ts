import { goto } from '$app/navigation';
import {
	keelClient,
	normalizeKeelError,
	type KillRadarProcessRequest
} from '$lib/ipc/client';
import type {
	DevRadarReport,
	RadarMcpProcess,
	RadarPortEntry,
	RadarServiceEntry,
	RadarSource
} from '$lib/ipc/contracts';
import { engineStore } from './engine.svelte';
import { navStore, type CommandResource } from './navigation.svelte';
import { isSafeHttpUrl } from '$lib/utils/url';

export type RadarTab = 'ports' | 'services' | 'mcp';
export type RadarSourceFilter = 'all' | RadarSource;

const LIVE_REFRESH_INTERVAL_MS = 3000;

function isTauriRuntime(): boolean {
	return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function createPreviewReport(): DevRadarReport {
	return {
		scannedAt: Date.now(),
		wslOnline: true,
		ports: [
			{
				pid: 0,
				processName: 'keel-postgres',
				source: 'docker',
				localAddress: '0.0.0.0',
				localPort: 5432,
				protocol: 'tcp',
				command: 'postgres:16-alpine',
				isWebService: false,
				isProtected: false,
				conflict: true,
				containerId: 'ctr-keel-pg-16',
				processStartTime: null
			},
			{
				pid: 4120,
				processName: 'postgres.exe',
				source: 'host',
				localAddress: '127.0.0.1',
				localPort: 5432,
				protocol: 'tcp',
				command: 'C:\\Program Files\\PostgreSQL\\16\\bin\\postgres.exe',
				isWebService: false,
				isProtected: false,
				conflict: true,
				containerId: null,
				processStartTime: 133840120000000000
			},
			{
				pid: 9412,
				processName: 'node.exe',
				source: 'host',
				localAddress: '127.0.0.1',
				localPort: 5173,
				protocol: 'tcp',
				command: 'node node_modules/vite/bin/vite.js --port 5173',
				isWebService: true,
				isProtected: false,
				conflict: false,
				containerId: null,
				processStartTime: 133840125500000000
			},
			{
				pid: 2410,
				processName: 'uvicorn',
				source: 'wsl2',
				localAddress: '127.0.0.1',
				localPort: 8000,
				protocol: 'tcp',
				command: 'python3 -m uvicorn app.main:app --port 8000',
				isWebService: true,
				isProtected: false,
				conflict: false,
				containerId: null,
				processStartTime: null
			},
			{
				pid: 0,
				processName: 'keel-redis',
				source: 'docker',
				localAddress: '0.0.0.0',
				localPort: 6379,
				protocol: 'tcp',
				command: 'redis:7-alpine',
				isWebService: false,
				isProtected: false,
				conflict: false,
				containerId: 'ctr-keel-redis-7',
				processStartTime: null
			},
			{
				pid: 4,
				processName: 'System (Protected)',
				source: 'host',
				localAddress: '0.0.0.0',
				localPort: 445,
				protocol: 'tcp',
				command: 'System (Protected)',
				isWebService: false,
				isProtected: true,
				conflict: false,
				containerId: null,
				processStartTime: null
			}
		],
		services: [
			{
				pid: 9412,
				name: 'node.exe',
				framework: 'Vite',
				port: 5173,
				memoryMb: 124.6,
				url: 'http://localhost:5173',
				source: 'host',
				processStartTime: 133840125500000000
			},
			{
				pid: 2410,
				name: 'uvicorn',
				framework: 'FastAPI',
				port: 8000,
				memoryMb: 86.2,
				url: 'http://localhost:8000',
				source: 'wsl2',
				processStartTime: null
			}
		],
		mcpProcesses: [
			{
				pid: 14820,
				ppid: 99999,
				name: 'node.exe',
				command:
					'C:\\Program Files\\nodejs\\node.exe C:\\Users\\dev\\AppData\\Local\\npm-cache\\_npx\\chrome-devtools-mcp\\build\\index.js --headless',
				memoryMb: 168.4,
				orphaned: true,
				processStartTime: 133840100000000000
			},
			{
				pid: 15104,
				ppid: 88888,
				name: 'python.exe',
				command: 'C:\\Python312\\python.exe -m fastmcp server.py',
				memoryMb: 92.1,
				orphaned: true,
				processStartTime: 133840110000000000
			},
			{
				pid: 16112,
				ppid: 3200,
				name: 'agy.exe',
				command: 'C:\\Users\\dev\\.antigravity\\bin\\agy.exe --hub --session active',
				memoryMb: 112.8,
				orphaned: false,
				processStartTime: 133840128000000000
			},
			{
				pid: 16200,
				ppid: 3200,
				name: 'node.exe',
				command: 'npx -y @modelcontextprotocol/server-filesystem C:\\workspace',
				memoryMb: 74.0,
				orphaned: false,
				processStartTime: 133840130000000000
			},
			{
				pid: 16480,
				ppid: 3200,
				name: 'ollama.exe',
				command: 'C:\\Users\\dev\\AppData\\Local\\Programs\\Ollama\\ollama.exe serve',
				memoryMb: 640.0,
				orphaned: false,
				processStartTime: 133840135000000000
			}
		],
		conflictCount: 1,
		orphanCount: 2,
		orphanRamMb: 260.5
	};
}

class DevRadarStore {
	report = $state<DevRadarReport | null>(null);
	scanning = $state<boolean>(false);
	hasScanned = $state<boolean>(false);
	error = $state<string | null>(null);
	activeTab = $state<RadarTab>('ports');
	sourceFilter = $state<RadarSourceFilter>('all');
	liveActive = $state<boolean>(false);
	pausedByVisibility = $state<boolean>(false);
	busyKeys = $state<string[]>([]);
	lastScanLabel = $state<string>('Just now');
	containerPortMap = $state<Record<number, { id: string; name: string }>>({});

	private previewState: DevRadarReport = createPreviewReport();
	private pollHandle: ReturnType<typeof setInterval> | null = null;
	private mounted = false;

	ports = $derived<RadarPortEntry[]>(this.report?.ports ?? []);
	services = $derived<RadarServiceEntry[]>(this.report?.services ?? []);
	mcpProcesses = $derived<RadarMcpProcess[]>(this.report?.mcpProcesses ?? []);
	wslOnline = $derived<boolean>(this.report?.wslOnline ?? true);
	conflictCount = $derived<number>(this.report?.conflictCount ?? 0);
	orphanCount = $derived<number>(this.report?.orphanCount ?? 0);
	orphanRamMb = $derived<number>(this.report?.orphanRamMb ?? 0);
	totalAlerts = $derived<number>(this.conflictCount + this.orphanCount);

	isBusy(key: string): boolean {
		return this.busyKeys.includes(key);
	}

	private setBusy(key: string, busy: boolean): void {
		if (busy) {
			if (!this.busyKeys.includes(key)) {
				this.busyKeys = [...this.busyKeys, key];
			}
		} else {
			this.busyKeys = this.busyKeys.filter((k) => k !== key);
		}
	}

	/**
	 * Suggests the next available host port for a conflicted Docker port (e.g., 5432 -> 5433).
	 */
	suggestRemapPort(port: number): number {
		const occupied = new Set(this.ports.map((p) => p.localPort));
		let candidate = port + 1;
		while (occupied.has(candidate) && candidate < 65535) {
			candidate += 1;
		}
		return candidate;
	}

	/**
	 * Mounts the 3-second real-time auto-refresh session ONLY while Dev Radar is mounted and visible.
	 * Immediately pauses at 0% CPU when hidden (`document.hidden`) or unmounted.
	 */
	startLiveSession(): () => void {
		this.mounted = true;

		const stopTimer = (): void => {
			if (this.pollHandle !== null) {
				clearInterval(this.pollHandle);
				this.pollHandle = null;
			}
			this.liveActive = false;
		};

		const startTimer = (): void => {
			if (!this.mounted || typeof document === 'undefined' || document.hidden) {
				stopTimer();
				this.pausedByVisibility = typeof document !== 'undefined' && document.hidden;
				return;
			}
			this.pausedByVisibility = false;
			this.liveActive = true;
			void this.scan(false);
			if (this.pollHandle === null) {
				this.pollHandle = setInterval(() => {
					if (!this.mounted || document.hidden) {
						stopTimer();
						this.pausedByVisibility = true;
						return;
					}
					void this.scan(false);
				}, LIVE_REFRESH_INTERVAL_MS);
			}
		};

		const handleVisibilityChange = (): void => {
			if (!this.mounted) return;
			if (document.hidden) {
				stopTimer();
				this.pausedByVisibility = true;
			} else {
				startTimer();
			}
		};

		if (typeof document !== 'undefined') {
			document.addEventListener('visibilitychange', handleVisibilityChange);
		}

		startTimer();

		return () => {
			this.mounted = false;
			stopTimer();
			this.pausedByVisibility = false;
			if (typeof document !== 'undefined') {
				document.removeEventListener('visibilitychange', handleVisibilityChange);
			}
		};
	}

	async scan(manual = true): Promise<void> {
		if (this.scanning) return;
		this.scanning = true;
		const startedAt = typeof performance !== 'undefined' ? performance.now() : Date.now();

		try {
			let nextReport: DevRadarReport;
			if (isTauriRuntime()) {
				nextReport = await keelClient.scanDevRadar();
			} else {
				nextReport = {
					...this.previewState,
					scannedAt: Date.now()
				};
			}

			const portMap: Record<number, { id: string; name: string }> = {};
			for (const entry of nextReport.ports) {
				if (entry.source === 'docker' && entry.containerId) {
					portMap[entry.localPort] = { id: entry.containerId, name: entry.processName };
				}
			}
			try {
				const containers = await keelClient.listContainers(true);
				for (const c of containers) {
					for (const pm of c.ports) {
						if (pm.hostPort) {
							portMap[pm.hostPort] = { id: c.id, name: c.name };
						}
					}
				}
			} catch {
				// Best-effort container port mapping; never fail radar scan
			}

			this.report = nextReport;
			this.containerPortMap = portMap;
			this.error = null;
			engineStore.setActiveAlerts(nextReport.conflictCount + nextReport.orphanCount);
			this.syncCommandPaletteResources(nextReport);

			if (manual) {
				try {
					this.lastScanLabel = new Date(nextReport.scannedAt).toLocaleTimeString([], {
						hour: '2-digit',
						minute: '2-digit',
						second: '2-digit'
					});
				} catch {
					this.lastScanLabel = 'Just now';
				}
				const elapsedMs = Math.max(
					1,
					Math.round((typeof performance !== 'undefined' ? performance.now() : Date.now()) - startedAt)
				);
				navStore.pushToast({
					tone: 'success',
					title: `Scanned ports and local processes in ${elapsedMs} ms`
				});
			}
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			this.error = normalized.message;
			if (manual) {
				navStore.pushToast({
					tone: 'danger',
					title: 'Dev Radar scan failed',
					detail: normalized.message
				});
			}
		} finally {
			this.hasScanned = true;
			this.scanning = false;
		}
	}

	getConflictingContainer(port: number): { id: string; name: string } | null {
		for (const p of this.ports) {
			if (p.localPort === port && p.source === 'docker' && p.containerId) {
				return { id: p.containerId, name: p.processName };
			}
		}
		return this.containerPortMap[port] ?? null;
	}

	getConflictPeerName(entry: RadarPortEntry): string | null {
		for (const other of this.ports) {
			if (other.localPort !== entry.localPort) continue;
			const sameOwner =
				other.source === entry.source &&
				other.containerId === entry.containerId &&
				other.pid === entry.pid;
			if (!sameOwner) {
				return other.processName;
			}
		}
		const mapped = this.containerPortMap[entry.localPort];
		if (mapped && mapped.id !== entry.containerId) {
			return mapped.name;
		}
		return null;
	}

	private syncCommandPaletteResources(report: DevRadarReport): void {
		const resources: CommandResource[] = report.ports.slice(0, 30).map((entry) => ({
			id: `radar-port-${entry.source}-${entry.localPort}-${entry.pid}-${entry.containerId ?? ''}`,
			group: 'port',
			title: `:${entry.localPort} · ${entry.processName}`,
			subtitle: `${entry.source.toUpperCase()} · ${entry.command}`,
			route: 'dev-radar',
			badge: entry.conflict ? 'Conflict' : entry.source.toUpperCase(),
			keywords: [String(entry.localPort), entry.processName, entry.source, entry.command],
			onSelect: () => {
				this.activeTab = 'ports';
				navStore.setPageFilter('dev-radar', String(entry.localPort));
			}
		}));
		navStore.registerResources('dev-radar-ports', resources);
	}

	async killProcess(
		pid: number,
		exeName: string,
		source: RadarSource,
		processStartTime: number | null,
		label?: string
	): Promise<void> {
		if (source === 'docker') {
			navStore.pushToast({
				tone: 'warning',
				title: 'Use Docker container controls',
				detail: 'Docker-owned ports cannot be terminated with OS kill.'
			});
			return;
		}

		const accepted = await navStore.confirm({
			title: `Terminate ${label ?? exeName}?`,
			message: `Keel will re-verify PID ${pid} (${exeName}) before terminating it. Unsaved work in this process may be lost.`,
			confirmLabel: 'Terminate Process',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		const key = `pid-${source}-${pid}`;
		this.setBusy(key, true);
		try {
			const req: KillRadarProcessRequest = {
				pid,
				expectedStartTime: processStartTime,
				expectedExeName: exeName,
				source
			};

			if (isTauriRuntime()) {
				await keelClient.killRadarProcess(req);
			} else {
				this.removePreviewPid(pid, source);
			}

			navStore.pushToast({
				tone: 'success',
				title: `Terminated ${exeName}`,
				detail: `PID ${pid} stopped cleanly.`
			});
			await this.scan(false);
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			if (normalized.code === 'PROCESS_CHANGED') {
				navStore.pushToast({
					tone: 'warning',
					title: 'PROCESS_CHANGED - Kill aborted',
					detail: normalized.message
				});
			} else {
				navStore.pushToast({
					tone: 'danger',
					title: `Failed to terminate PID ${pid}`,
					detail: normalized.detail ? `${normalized.message} (${normalized.detail})` : normalized.message
				});
			}
			await this.scan(false);
		} finally {
			this.setBusy(key, false);
		}
	}

	async killAllOrphans(): Promise<void> {
		const orphans = this.mcpProcesses.filter((m) => m.orphaned);
		if (orphans.length === 0) return;

		const accepted = await navStore.confirm({
			title: `Kill ${orphans.length} orphaned MCP ${orphans.length === 1 ? 'process' : 'processes'}?`,
			message: `This will re-verify each (PID, start time) and reclaim approximately ${this.orphanRamMb.toFixed(1)} MB of RAM.`,
			confirmLabel: `Kill ${orphans.length} Orphans`,
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		const key = 'bulk-orphans';
		this.setBusy(key, true);
		try {
			const targets: KillRadarProcessRequest[] = orphans.map((item) => ({
				pid: item.pid,
				expectedStartTime: item.processStartTime,
				expectedExeName: item.name,
				source: item.processStartTime !== null ? 'host' : 'wsl2'
			}));

			if (isTauriRuntime()) {
				const res = await keelClient.killRadarOrphans(targets);
				if (res.skippedChanged > 0) {
					navStore.pushToast({
						tone: 'warning',
						title: `Killed ${res.killedCount} orphan(s); ${res.skippedChanged} skipped (PROCESS_CHANGED)`,
						detail: 'Some PIDs changed between scan and termination and were safely skipped.'
					});
				} else if (res.failures.length > 0) {
					navStore.pushToast({
						tone: 'warning',
						title: `Killed ${res.killedCount} of ${orphans.length} orphans`,
						detail: res.failures[0]?.message
					});
				} else {
					navStore.pushToast({
						tone: 'success',
						title: `Cleaned up ${res.killedCount} orphaned MCP process(es)`,
						detail: `Reclaimed ~${this.orphanRamMb.toFixed(1)} MB RAM.`
					});
				}
			} else {
				const orphanPids = new Set(orphans.map((o) => o.pid));
				this.previewState = {
					...this.previewState,
					mcpProcesses: this.previewState.mcpProcesses.filter((m) => !orphanPids.has(m.pid)),
					orphanCount: 0,
					orphanRamMb: 0
				};
				navStore.pushToast({
					tone: 'success',
					title: `Cleaned up ${orphans.length} orphaned MCP process(es)`,
					detail: `Reclaimed ~${this.orphanRamMb.toFixed(1)} MB RAM.`
				});
			}

			await this.scan(false);
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Bulk orphan cleanup failed',
				detail: normalized.message
			});
		} finally {
			this.setBusy(key, false);
		}
	}

	async stopDockerContainer(entry: RadarPortEntry): Promise<void> {
		if (!entry.containerId) return;

		const accepted = await navStore.confirm({
			title: `Stop container ${entry.processName}?`,
			message: `Stops Docker container "${entry.processName}" gracefully via Docker Engine and releases port :${entry.localPort}.`,
			confirmLabel: 'Stop Container',
			cancelLabel: 'Cancel',
			danger: false
		});
		if (!accepted) return;

		const key = `ctr-${entry.containerId}`;
		this.setBusy(key, true);
		try {
			if (isTauriRuntime()) {
				await keelClient.stopRadarDockerContainer(entry.containerId);
			} else {
				this.removePreviewContainer(entry.containerId);
			}

			navStore.pushToast({
				tone: 'success',
				title: `Stopped ${entry.processName}`,
				detail: `Released Docker port :${entry.localPort}.`
			});
			await this.scan(false);
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to stop ${entry.processName}`,
				detail: normalized.message
			});
		} finally {
			this.setBusy(key, false);
		}
	}

	async openWebService(url: string): Promise<void> {
		const trimmed = url.trim();
		if (!isSafeHttpUrl(trimmed)) {
			navStore.pushToast({
				tone: 'warning',
				title: 'Blocked non-HTTP socket',
				detail: 'Only HTTP/HTTPS web services can be opened in the browser.'
			});
			return;
		}

		try {
			if (isTauriRuntime()) {
				await keelClient.openRadarUrl(trimmed);
			} else if (typeof window !== 'undefined') {
				window.open(trimmed, '_blank', 'noopener,noreferrer');
			}
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to open browser',
				detail: normalized.message
			});
		}
	}

	async inspectDockerContainer(entry: RadarPortEntry): Promise<void> {
		if (!entry.containerId) return;
		navStore.requestContainerAction({
			type: 'inspect',
			containerId: entry.containerId,
			containerName: entry.processName
		});
		await goto(`/containers?inspect=${encodeURIComponent(entry.containerId)}`);
	}

	async remapDockerConflict(entry: RadarPortEntry): Promise<void> {
		const target = entry.containerId
			? { id: entry.containerId, name: entry.processName }
			: this.getConflictingContainer(entry.localPort);
		if (!target) return;
		const nextPort = this.suggestRemapPort(entry.localPort);
		navStore.requestContainerAction({
			type: 'edit-recreate',
			containerId: target.id,
			containerName: target.name,
			remapFromPort: entry.localPort,
			remapToPort: nextPort
		});
		navStore.pushToast({
			tone: 'info',
			title: `Opening Edit & Recreate for ${target.name}`,
			detail: `Prefilled host port remap :${entry.localPort} -> :${nextPort}.`
		});
		await goto(
			`/containers?action=edit-recreate&containerId=${encodeURIComponent(target.id)}&remapFrom=${entry.localPort}&remapPort=${nextPort}`
		);
	}

	private removePreviewPid(pid: number, source: RadarSource): void {
		const nextPorts = this.previewState.ports.filter(
			(p) => !(p.pid === pid && p.source === source)
		);
		const portCounts = new Map<number, number>();
		for (const p of nextPorts) {
			portCounts.set(p.localPort, (portCounts.get(p.localPort) ?? 0) + 1);
		}
		const recalculatedPorts = nextPorts.map((p) => ({
			...p,
			conflict: (portCounts.get(p.localPort) ?? 0) > 1
		}));
		const conflictPorts = new Set(
			recalculatedPorts.filter((p) => p.conflict).map((p) => p.localPort)
		);
		const nextMcp = this.previewState.mcpProcesses.filter((m) => m.pid !== pid);
		const nextOrphans = nextMcp.filter((m) => m.orphaned);

		this.previewState = {
			...this.previewState,
			ports: recalculatedPorts,
			services: this.previewState.services.filter((s) => !(s.pid === pid && s.source === source)),
			mcpProcesses: nextMcp,
			conflictCount: conflictPorts.size,
			orphanCount: nextOrphans.length,
			orphanRamMb: Number(nextOrphans.reduce((acc, m) => acc + m.memoryMb, 0).toFixed(1))
		};
	}

	private removePreviewContainer(containerId: string): void {
		const nextPorts = this.previewState.ports.filter((p) => p.containerId !== containerId);
		const portCounts = new Map<number, number>();
		for (const p of nextPorts) {
			portCounts.set(p.localPort, (portCounts.get(p.localPort) ?? 0) + 1);
		}
		const recalculatedPorts = nextPorts.map((p) => ({
			...p,
			conflict: (portCounts.get(p.localPort) ?? 0) > 1
		}));
		const conflictPorts = new Set(
			recalculatedPorts.filter((p) => p.conflict).map((p) => p.localPort)
		);

		this.previewState = {
			...this.previewState,
			ports: recalculatedPorts,
			conflictCount: conflictPorts.size
		};
	}
}

export const devRadarStore = new DevRadarStore();
