import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
	keelClient,
	normalizeKeelError,
	type ActiveBuildEntry,
	type BuildCachePruneResult,
	type BuildImageSpec,
	type BuildProgressEvent,
	type BulkNetworkRemoveResult,
	type CreateNetworkSpec,
	type NetworkPruneResult,
	type RegistryLoginInput
} from '$lib/ipc/client';

const MAX_BUILD_LOG_RING = 1000;

function capBuildLogLines(lines: string[]): string[] {
	return lines.length > MAX_BUILD_LOG_RING ? lines.slice(lines.length - MAX_BUILD_LOG_RING) : lines;
}
import { isEngineResync } from '$lib/ipc/contracts';
import type {
	BuildKitCacheEntry,
	BuildRecord,
	BuildStep,
	DockerDeltaEvent,
	NetworkSummary,
	RegistryProfile
} from '$lib/ipc/contracts';
import { engineStore } from './engine.svelte';
import { navStore } from './navigation.svelte';

function isTauriRuntime(): boolean {
	return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

const BUILT_IN_NETWORKS = new Set(['bridge', 'host', 'none']);

/** Backend event names for live builds (TKT-KEEL-86). */
const ACTIVE_BUILDS_CHANGED_EVENT = 'keel://active-builds-changed';
const CLI_BUILD_PROGRESS_EVENT = 'keel://cli-build-progress';
/** Only used while the BuildKit gRPC stream is down (history.db fallback via wsl.exe). */
const ACTIVE_FALLBACK_POLL_MS = 10_000;
const ACTIVE_RECENT_LOG_TAIL = 4;

/** `keel://active-builds-changed`: global trigger for the `Active (N)` badge + sidebar pulse. */
export interface ActiveBuildsChangedEvent {
	reason: 'connected' | 'disconnected' | 'started' | 'completed' | 'deleted';
	buildId: string | null;
	source: 'ui' | 'cli' | null;
	activeCount: number;
	streamConnected: boolean;
	record: BuildRecord | null;
}

/** `keel://cli-build-progress`: throttled live BuildKit `Status` update for one CLI build. */
export interface CliBuildProgressEvent {
	buildId: string;
	steps: BuildStep[];
	lines: string[];
	cachedSteps: number;
	totalSteps: number;
	lastActivityAt: number;
}

function upsertStep(steps: BuildStep[], step: BuildStep): BuildStep[] {
	const next = [...steps];
	const pos = next.findIndex((s) => s.index === step.index);
	if (pos >= 0) {
		next[pos] = step;
	} else {
		next.push(step);
	}
	return next;
}

export function validateCidrClient(cidr: string): string | null {
	const trimmed = cidr.trim();
	if (!trimmed) return null;
	const parts = trimmed.split('/');
	if (parts.length !== 2 || !parts[0] || !parts[1]) {
		return 'Expected CIDR format like 172.28.0.0/16 or fd00:1234::/64.';
	}
	const [ipPart, prefixPart] = parts;
	if (!/^\d+$/.test(prefixPart)) {
		return 'CIDR prefix must be a whole number.';
	}
	const prefix = Number(prefixPart);
	const ipv4Match = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(ipPart);
	if (ipv4Match) {
		for (let i = 1; i <= 4; i += 1) {
			const octet = Number(ipv4Match[i]);
			if (octet < 0 || octet > 255) {
				return `IPv4 octet '${ipv4Match[i]}' must be between 0 and 255.`;
			}
		}
		if (prefix < 0 || prefix > 32) {
			return 'IPv4 CIDR prefix must be between /0 and /32.';
		}
		return null;
	}
	if (ipPart.includes(':') && /^[0-9a-fA-F:]+$/.test(ipPart)) {
		if (prefix < 0 || prefix > 128) {
			return 'IPv6 CIDR prefix must be between /0 and /128.';
		}
		return null;
	}
	return 'Invalid IP address in CIDR subnet.';
}

export function validateIpClient(ip: string): string | null {
	const trimmed = ip.trim();
	if (!trimmed) return null;
	const ipv4Match = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(trimmed);
	if (ipv4Match) {
		for (let i = 1; i <= 4; i += 1) {
			const octet = Number(ipv4Match[i]);
			if (octet < 0 || octet > 255) {
				return `IPv4 octet '${ipv4Match[i]}' must be between 0 and 255.`;
			}
		}
		return null;
	}
	if (trimmed.includes(':') && /^[0-9a-fA-F:]+$/.test(trimmed)) {
		return null;
	}
	return 'Invalid IP address.';
}

export function formatBytes(bytes: number): string {
	if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
	const units = ['B', 'KB', 'MB', 'GB', 'TB'];
	let value = bytes;
	let unitIdx = 0;
	while (value >= 1024 && unitIdx < units.length - 1) {
		value /= 1024;
		unitIdx += 1;
	}
	return `${value >= 100 || unitIdx === 0 ? value.toFixed(0) : value.toFixed(1)} ${units[unitIdx]}`;
}

export function formatDurationMs(ms: number): string {
	if (!Number.isFinite(ms) || ms <= 0) return '0.0s';
	if (ms < 1000) return `${Math.round(ms)}ms`;
	if (ms < 60_000) return `${(ms / 1000).toFixed(2)}s`;
	const mins = Math.floor(ms / 60_000);
	const secs = ((ms % 60_000) / 1000).toFixed(1);
	return `${mins}m ${secs}s`;
}

const DEMO_BUILDS: BuildRecord[] = [
	{
		id: 'bld-1042',
		tag: 'keel-api:dev',
		contextPath: 'C:\\dev\\keel-api',
		dockerfile: 'Dockerfile',
		status: 'succeeded',
		startedAt: Math.floor(Date.now() / 1000) - 420,
		durationMs: 4180,
		errorMessage: null,
		steps: [
			{
				index: 1,
				command: '[internal] load build definition from Dockerfile',
				cached: false,
				durationMs: 45,
				status: 'succeeded'
			},
			{
				index: 2,
				command: '[builder 1/4] FROM docker.io/library/node:20-alpine',
				cached: true,
				durationMs: 0,
				status: 'succeeded'
			},
			{
				index: 3,
				command: '[builder 2/4] COPY package.json package-lock.json ./',
				cached: true,
				durationMs: 0,
				status: 'succeeded'
			},
			{
				index: 4,
				command: '[builder 3/4] RUN --mount=type=cache,target=/root/.npm npm ci',
				cached: false,
				durationMs: 2840,
				status: 'succeeded'
			},
			{
				index: 5,
				command: '[builder 4/4] RUN npm run build',
				cached: false,
				durationMs: 1295,
				status: 'succeeded'
			}
		]
	},
	{
		id: 'bld-1041',
		tag: 'keel-worker:staging',
		contextPath: 'C:\\dev\\keel-worker',
		dockerfile: 'Dockerfile.prod',
		status: 'failed',
		startedAt: Math.floor(Date.now() / 1000) - 1960,
		durationMs: 890,
		errorMessage: "Dockerfile not found at 'C:\\dev\\keel-worker\\Dockerfile.prod'.",
		steps: [
			{
				index: 1,
				command: '[internal] load build definition from Dockerfile.prod',
				cached: false,
				durationMs: 890,
				status: 'failed'
			}
		]
	}
];

const DEMO_BUILD_LOGS: Record<string, string[]> = {
	'bld-1042': [
		'#0 transferring context: 42 file(s) (184320 bytes)',
		'#1 [internal] load build definition from Dockerfile',
		'#1 DONE 0.05s',
		'#2 [builder 1/4] FROM docker.io/library/node:20-alpine',
		'#2 CACHED',
		'#3 [builder 2/4] COPY package.json package-lock.json ./',
		'#3 CACHED',
		'#4 [builder 3/4] RUN --mount=type=cache,target=/root/.npm npm ci',
		'#4 added 312 packages in 2.6s',
		'#4 DONE 2.84s',
		'#5 [builder 4/4] RUN npm run build',
		'#5 dist/server.js 48.2 kB | built in 1.29s',
		'#5 DONE 1.30s',
		'Build succeeded in 4.18s'
	],
	'bld-1041': [
		"ERROR: Dockerfile not found at 'C:\\dev\\keel-worker\\Dockerfile.prod'.",
		'Build failed.'
	]
};

const DEMO_CACHE: BuildKitCacheEntry[] = [
	{
		id: 'bk-cache-01',
		cacheType: 'exec.cachemount',
		description: 'mount /root/.npm (npm package cache)',
		sizeBytes: 312 * 1024 * 1024,
		inUse: false,
		lastUsedAt: '2026-12-02T11:45:00Z'
	},
	{
		id: 'bk-cache-02',
		cacheType: 'regular',
		description: 'RUN npm run build (intermediate layer)',
		sizeBytes: 148 * 1024 * 1024,
		inUse: true,
		lastUsedAt: '2026-12-02T12:12:00Z'
	},
	{
		id: 'bk-cache-03',
		cacheType: 'source.local',
		description: 'local context C:\\dev\\keel-api',
		sizeBytes: 64 * 1024 * 1024,
		inUse: false,
		lastUsedAt: '2026-12-02T10:20:00Z'
	}
];

const DEMO_NETWORKS: NetworkSummary[] = [
	{
		id: 'net-bridge-0001',
		name: 'bridge',
		driver: 'bridge',
		scope: 'local',
		subnet: '172.17.0.0/16',
		gateway: '172.17.0.1',
		isBuiltIn: true,
		endpoints: [
			{
				containerId: 'c-redis-01',
				containerName: 'redis-cache',
				ipv4Address: '172.17.0.2'
			}
		]
	},
	{
		id: 'net-host-0002',
		name: 'host',
		driver: 'host',
		scope: 'local',
		subnet: null,
		gateway: null,
		isBuiltIn: true,
		endpoints: []
	},
	{
		id: 'net-none-0003',
		name: 'none',
		driver: 'null',
		scope: 'local',
		subnet: null,
		gateway: null,
		isBuiltIn: true,
		endpoints: []
	},
	{
		id: 'net-compose-0004',
		name: 'keel-stack_default',
		driver: 'bridge',
		scope: 'local',
		subnet: '172.24.0.0/16',
		gateway: '172.24.0.1',
		isBuiltIn: false,
		endpoints: [
			{
				containerId: 'c-api-01',
				containerName: 'keel-api',
				ipv4Address: '172.24.0.2'
			},
			{
				containerId: 'c-pg-01',
				containerName: 'postgres-main',
				ipv4Address: '172.24.0.3'
			}
		]
	},
	{
		id: 'net-unused-0005',
		name: 'staging-sandbox',
		driver: 'bridge',
		scope: 'local',
		subnet: '172.29.0.0/16',
		gateway: '172.29.0.1',
		isBuiltIn: false,
		endpoints: []
	}
];

const DEMO_REGISTRIES: RegistryProfile[] = [
	{
		id: 'reg-hub',
		serverAddress: 'docker.io',
		username: 'rivol',
		label: 'Docker Hub',
		hasStoredSecret: true
	},
	{
		id: 'reg-ghcr',
		serverAddress: 'ghcr.io',
		username: '',
		label: 'GitHub Container Registry',
		hasStoredSecret: false
	}
];

class BuildsNetworksStore {
	builds = $state<BuildRecord[]>([]);
	activeBuilds = $state<ActiveBuildEntry[]>([]);
	buildLogs = $state<Record<string, string[]>>({});
	selectedBuildId = $state<string | null>(null);
	cancellingBuildIds = $state<string[]>([]);
	cacheEntries = $state<BuildKitCacheEntry[]>([]);
	networks = $state<NetworkSummary[]>([]);
	registries = $state<RegistryProfile[]>([]);

	loadingBuilds = $state<boolean>(false);
	loadingBuildDetailsId = $state<string | null>(null);
	hasLoadedBuilds = $state<boolean>(false);
	building = $state<boolean>(false);
	deletingBuilds = $state<boolean>(false);
	pruningCache = $state<boolean>(false);
	loadingNetworks = $state<boolean>(false);
	hasLoadedNetworks = $state<boolean>(false);
	creatingNetwork = $state<boolean>(false);
	pruningNetworks = $state<boolean>(false);
	loadingRegistries = $state<boolean>(false);
	hasLoadedRegistries = $state<boolean>(false);
	savingRegistry = $state<boolean>(false);

	/** `true` while the backend BuildKit `ListenBuildHistory` gRPC stream is open. */
	buildStreamConnected = $state<boolean>(false);

	lastBuildsError = $state<string | null>(null);
	lastNetworksError = $state<string | null>(null);

	private initializedDemo = false;
	private loadedDetailsIds = new Set<string>();
	private pendingLogBatches = new Map<string, string[]>();
	private logFlushHandle: ReturnType<typeof requestAnimationFrame> | ReturnType<typeof setTimeout> | null =
		null;
	private logFlushUsesRaf = false;
	/** Set while `startImageBuild` is in flight so the new UI build gets auto-selected. */
	private pendingUiBuildSelect = false;

	selectedBuild = $derived<BuildRecord | null>(
		this.activeBuilds.find((b) => b.id === this.selectedBuildId) ??
			this.builds.find((b) => b.id === this.selectedBuildId) ??
			this.builds[0] ??
			this.activeBuilds[0] ??
			null
	);

	selectedBuildLogs = $derived<string[]>(
		this.selectedBuild ? (this.buildLogs[this.selectedBuild.id] ?? []) : []
	);

	totalCacheBytes = $derived<number>(
		this.cacheEntries.reduce((acc, entry) => acc + entry.sizeBytes, 0)
	);

	reclaimableCacheBytes = $derived<number>(
		this.cacheEntries
			.filter((entry) => !entry.inUse)
			.reduce((acc, entry) => acc + entry.sizeBytes, 0)
	);

	private ensureDemoSeeded(): void {
		if (this.initializedDemo || isTauriRuntime()) return;
		this.initializedDemo = true;
		this.builds = structuredClone(DEMO_BUILDS);
		this.buildLogs = structuredClone(DEMO_BUILD_LOGS);
		this.selectedBuildId = this.builds[0]?.id ?? null;
		this.cacheEntries = structuredClone(DEMO_CACHE);
		this.networks = structuredClone(DEMO_NETWORKS);
		this.registries = structuredClone(DEMO_REGISTRIES);
		this.hasLoadedBuilds = true;
		this.hasLoadedNetworks = true;
		this.hasLoadedRegistries = true;
		this.syncNetworkResources();
	}

	private syncNetworkResources(): void {
		navStore.registerResources(
			'networks',
			this.networks.map((net) => ({
				id: `net-${net.id}`,
				group: 'network',
				title: net.name,
				subtitle: `${net.driver} • ${net.subnet ?? 'auto subnet'} • ${net.endpoints.length} attached`,
				route: 'networks',
				badge: net.isBuiltIn ? 'built-in' : net.driver,
				keywords: [net.name, net.driver, net.subnet ?? '', ...net.endpoints.map((e) => e.containerName)]
			}))
		);
	}

	private mergeBuildLogSnapshot(snapshot: string[], streamed: string[]): string[] {
		if (streamed.length === 0) return snapshot;
		if (snapshot.length === 0) return streamed;

		// Check if streamed lines are already wholly contained in the snapshot
		if (streamed.length <= snapshot.length) {
			for (let start = snapshot.length - streamed.length; start >= 0; start -= 1) {
				let allMatch = true;
				for (let j = 0; j < streamed.length; j += 1) {
					if (snapshot[start + j] !== streamed[j]) {
						allMatch = false;
						break;
					}
				}
				if (allMatch) {
					return snapshot;
				}
			}
		}

		// Find largest suffix-of-snapshot == prefix-of-streamed overlap
		const maxOverlap = Math.min(snapshot.length, streamed.length);
		for (let overlap = maxOverlap; overlap >= 1; overlap -= 1) {
			let matches = true;
			const offset = snapshot.length - overlap;
			for (let j = 0; j < overlap; j += 1) {
				if (snapshot[offset + j] !== streamed[j]) {
					matches = false;
					break;
				}
			}
			if (matches) {
				return snapshot.concat(streamed.slice(overlap));
			}
		}

		return snapshot.concat(streamed);
	}

	private applyBuildLogSnapshot(buildId: string, snapshot: string[]): void {
		const queued = this.pendingLogBatches.get(buildId) ?? [];
		this.pendingLogBatches.delete(buildId);
		const existing = this.buildLogs[buildId] ?? [];
		const streamed = queued.length > 0 ? existing.concat(queued) : existing;
		const merged = this.mergeBuildLogSnapshot(snapshot, streamed);
		this.buildLogs = {
			...this.buildLogs,
			[buildId]: capBuildLogLines(merged)
		};
	}

	private flushPendingBuildLogs = (): void => {
		this.logFlushHandle = null;
		this.logFlushUsesRaf = false;
		if (this.pendingLogBatches.size === 0) return;

		const nextBuildLogs = { ...this.buildLogs };
		for (const [buildId, queued] of this.pendingLogBatches) {
			if (queued.length === 0) continue;
			const existing = nextBuildLogs[buildId] ?? [];
			nextBuildLogs[buildId] = capBuildLogLines(existing.concat(queued));
		}
		this.pendingLogBatches.clear();
		this.buildLogs = nextBuildLogs;
	};

	private scheduleLogFlush(): void {
		if (this.logFlushHandle !== null) return;
		if (typeof requestAnimationFrame !== 'undefined') {
			this.logFlushUsesRaf = true;
			this.logFlushHandle = requestAnimationFrame(this.flushPendingBuildLogs);
		} else {
			this.logFlushUsesRaf = false;
			this.logFlushHandle = setTimeout(this.flushPendingBuildLogs, 16);
		}
	}

	private queueBuildLogLines(buildId: string, lines: string[]): void {
		if (lines.length === 0) return;
		const queue = this.pendingLogBatches.get(buildId);
		if (queue) {
			queue.push(...lines);
			if (queue.length > MAX_BUILD_LOG_RING) {
				queue.splice(0, queue.length - MAX_BUILD_LOG_RING);
			}
		} else {
			this.pendingLogBatches.set(buildId, capBuildLogLines([...lines]));
		}
		this.scheduleLogFlush();
	}

	/** Selects a freshly started UI build so the Steps | Logs drawer follows it live. */
	private claimPendingUiBuild(buildId: string): void {
		if (!this.pendingUiBuildSelect) return;
		if (this.builds.some((b) => b.id === buildId)) return;
		this.pendingUiBuildSelect = false;
		this.selectedBuildId = buildId;
	}

	/** Applies a live CLI `Status` update; returns `false` when the build is not listed yet. */
	private applyCliBuildProgress(payload: CliBuildProgressEvent): boolean {
		this.queueBuildLogLines(payload.buildId, payload.lines);
		const idx = this.activeBuilds.findIndex((b) => b.id === payload.buildId);
		if (idx < 0) return false;
		const target = this.activeBuilds[idx]!;
		const next = [...this.activeBuilds];
		next[idx] = {
			...target,
			steps: payload.steps.length > 0 ? payload.steps : target.steps,
			cachedSteps: payload.cachedSteps,
			totalSteps: payload.totalSteps,
			lastActivityAt: payload.lastActivityAt,
			stale: false,
			recentLogs:
				payload.lines.length > 0
					? [...target.recentLogs, ...payload.lines].slice(-ACTIVE_RECENT_LOG_TAIL)
					: target.recentLogs
		};
		this.activeBuilds = next;
		return true;
	}

	/** Moves a finished build out of Active and (for CLI) straight into History. */
	private applyBuildCompleted(payload: ActiveBuildsChangedEvent): void {
		const id = payload.buildId;
		if (!id) return;
		this.activeBuilds = this.activeBuilds.filter((b) => b.id !== id);
		if (payload.source !== 'cli' || !payload.record) return;
		const existing = this.builds.find((b) => b.id === id);
		const steps = payload.record.steps.length > 0 ? payload.record.steps : (existing?.steps ?? []);
		this.builds = [{ ...payload.record, steps }, ...this.builds.filter((b) => b.id !== id)];
		this.loadedDetailsIds.delete(id);
		if (this.selectedBuildId === id) {
			void this.hydrateBuildDetails(id);
		}
	}

	/**
	 * Global (layout-level) live-build subscription: keeps `activeBuilds` (badge + sidebar pulse)
	 * current on every page, event-driven while the BuildKit gRPC stream is up and with a slow
	 * `history.db` poll only while it is down.
	 */
	subscribeActiveBuildsGlobal(): () => void {
		if (!isTauriRuntime()) return () => {};
		let disposed = false;
		const unlisteners: UnlistenFn[] = [];
		let activeTimer: ReturnType<typeof setTimeout> | null = null;
		let historyTimer: ReturnType<typeof setTimeout> | null = null;

		const scheduleActiveRefresh = (): void => {
			if (activeTimer) return;
			activeTimer = setTimeout(() => {
				activeTimer = null;
				if (!disposed) void this.loadActiveBuilds();
			}, 120);
		};
		const scheduleHistoryRefresh = (): void => {
			if (historyTimer) clearTimeout(historyTimer);
			historyTimer = setTimeout(() => {
				historyTimer = null;
				if (!disposed && this.hasLoadedBuilds) void this.loadBuildsAndCache();
			}, 400);
		};
		const track = (pending: Promise<UnlistenFn>): void => {
			void pending
				.then((fn) => {
					if (disposed) {
						fn();
					} else {
						unlisteners.push(fn);
					}
				})
				.catch(() => {});
		};

		track(
			listen<ActiveBuildsChangedEvent>(ACTIVE_BUILDS_CHANGED_EVENT, (event) => {
				if (disposed) return;
				const payload = event.payload;
				this.buildStreamConnected = payload.streamConnected;
				if (payload.reason === 'started' && payload.source === 'ui' && payload.buildId) {
					this.claimPendingUiBuild(payload.buildId);
				}
				if (payload.reason === 'completed') {
					this.applyBuildCompleted(payload);
					if (payload.source === 'cli') scheduleHistoryRefresh();
				}
				scheduleActiveRefresh();
			})
		);
		track(
			listen<CliBuildProgressEvent>(CLI_BUILD_PROGRESS_EVENT, (event) => {
				if (disposed) return;
				if (!this.applyCliBuildProgress(event.payload)) scheduleActiveRefresh();
			})
		);

		void this.loadActiveBuilds();
		const fallbackPoll = setInterval(() => {
			if (disposed || this.buildStreamConnected || engineStore.engineState !== 'running') return;
			void this.loadActiveBuilds();
		}, ACTIVE_FALLBACK_POLL_MS);

		return () => {
			disposed = true;
			if (activeTimer) clearTimeout(activeTimer);
			if (historyTimer) clearTimeout(historyTimer);
			clearInterval(fallbackPoll);
			for (const fn of unlisteners) fn();
			unlisteners.length = 0;
		};
	}

	private cancelScheduledLogFlush(): void {
		if (this.logFlushHandle !== null) {
			if (this.logFlushUsesRaf && typeof cancelAnimationFrame !== 'undefined') {
				cancelAnimationFrame(this.logFlushHandle as number);
			} else {
				clearTimeout(this.logFlushHandle as ReturnType<typeof setTimeout>);
			}
			this.logFlushHandle = null;
			this.logFlushUsesRaf = false;
		}
		this.pendingLogBatches.clear();
	}

	private async hydrateBuildDetails(buildId: string): Promise<void> {
		if (!isTauriRuntime()) return;
		if (this.pendingLogBatches.has(buildId)) return;
		const existing = this.builds.find((b) => b.id === buildId);
		const alreadyHasSteps = Boolean(existing && existing.steps.length > 0);
		if (this.loadedDetailsIds.has(buildId) && (alreadyHasSteps || existing?.source !== 'cli') && this.buildLogs[buildId]) {
			return;
		}
		this.loadingBuildDetailsId = buildId;
		try {
			const details = await keelClient.getBuildDetails(buildId);
			if (details.steps.length > 0) {
				const idx = this.builds.findIndex((b) => b.id === buildId);
				if (idx >= 0 && this.builds[idx]!.steps.length === 0) {
					const nextBuilds = [...this.builds];
					nextBuilds[idx] = { ...nextBuilds[idx]!, steps: details.steps };
					this.builds = nextBuilds;
				}
			}
			if (details.logs.length > 0 || !(buildId in this.buildLogs)) {
				this.applyBuildLogSnapshot(buildId, details.logs);
			}
			this.loadedDetailsIds.add(buildId);
		} catch {
			// Non-fatal: details/logs may not exist for older builds
		} finally {
			if (this.loadingBuildDetailsId === buildId) {
				this.loadingBuildDetailsId = null;
			}
		}
	}

	async loadBuildsAndCache(): Promise<void> {
		this.ensureDemoSeeded();
		if (!isTauriRuntime()) return;

		this.loadingBuilds = true;
		this.lastBuildsError = null;
		try {
			const previousStepsById = new Map<string, BuildRecord['steps']>(
				this.builds.filter((b) => b.steps.length > 0).map((b) => [b.id, b.steps])
			);
			const [builds, cache] = await Promise.all([
				keelClient.listBuilds(),
				keelClient.listBuildkitCache()
			]);
			this.builds = builds.map((b) => {
				if (b.steps.length === 0) {
					const cached = previousStepsById.get(b.id);
					if (cached) return { ...b, steps: cached };
				}
				return b;
			});
			this.cacheEntries = cache;
			if (!builds.some((b) => b.id === this.selectedBuildId)) {
				this.selectedBuildId = builds[0]?.id ?? null;
			}
			if (this.selectedBuildId) {
				await this.hydrateBuildDetails(this.selectedBuildId);
			}
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			this.lastBuildsError = normalized.message;
		} finally {
			this.hasLoadedBuilds = true;
			this.loadingBuilds = false;
		}
	}

	async loadActiveBuilds(selectedActiveId?: string | null): Promise<void> {
		if (!isTauriRuntime()) return;
		const previousIds = new Set(this.activeBuilds.map((b) => b.id));
		try {
			const nextActive = await keelClient.listActiveBuilds();
			this.activeBuilds = nextActive;

			const activeSet = new Set(nextActive.map((b) => b.id));
			let finishedAny = false;
			for (const prevId of previousIds) {
				if (!activeSet.has(prevId)) {
					finishedAny = true;
					this.loadedDetailsIds.delete(prevId);
				}
			}

			for (const entry of nextActive) {
				if (entry.recentLogs.length > 0 && !this.pendingLogBatches.has(entry.id)) {
					const existing = this.buildLogs[entry.id] ?? [];
					if (existing.length === 0) {
						this.applyBuildLogSnapshot(entry.id, entry.recentLogs);
					}
				}
			}

			const targetId = selectedActiveId ?? this.selectedBuildId;
			if (targetId && activeSet.has(targetId) && !this.pendingLogBatches.has(targetId)) {
				const details = await keelClient.getBuildDetails(targetId).catch(() => null);
				if (details) {
					if (details.steps.length > 0) {
						this.activeBuilds = this.activeBuilds.map((b) =>
							b.id === targetId ? { ...b, steps: details.steps } : b
						);
					}
					if (details.logs.length > 0) {
						this.applyBuildLogSnapshot(targetId, details.logs);
					}
				}
			}

			if (finishedAny) {
				await this.loadBuildsAndCache();
			}
		} catch {
			// Non-fatal while polling active builds
		}
	}

	async cancelBuild(build: ActiveBuildEntry): Promise<boolean> {
		if (!build.canCancel || build.source === 'cli') {
			navStore.pushToast({
				tone: 'info',
				title: 'CLI build running in terminal',
				detail: 'Started from the terminal: press Ctrl+C there.'
			});
			return false;
		}
		if (this.cancellingBuildIds.includes(build.id)) return false;
		this.cancellingBuildIds = [...this.cancellingBuildIds, build.id];
		try {
			if (!isTauriRuntime()) {
				this.activeBuilds = this.activeBuilds.filter((b) => b.id !== build.id);
				return true;
			}
			await keelClient.cancelBuild(build.id);
			navStore.pushToast({
				tone: 'info',
				title: `Cancelling build ${build.tag}`,
				detail: 'Waiting for BuildKit stream to finalize.'
			});
			await this.loadActiveBuilds();
			return true;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'warning',
				title: 'Could not cancel build',
				detail: normalized.message
			});
			return false;
		} finally {
			this.cancellingBuildIds = this.cancellingBuildIds.filter((id) => id !== build.id);
		}
	}

	async selectBuild(buildId: string): Promise<void> {
		this.selectedBuildId = buildId;
		await this.hydrateBuildDetails(buildId);
	}

	async deleteBuilds(buildIds: string[]): Promise<number> {
		const ids = [...new Set(buildIds.map((id) => id.trim()).filter(Boolean))];
		if (ids.length === 0) return 0;

		this.deletingBuilds = true;
		try {
			const removedCount = isTauriRuntime() ? await keelClient.deleteBuilds(ids) : ids.length;
			const idSet = new Set(ids);
			this.builds = this.builds.filter((b) => !idSet.has(b.id));
			const nextLogs = { ...this.buildLogs };
			for (const id of ids) {
				delete nextLogs[id];
				this.loadedDetailsIds.delete(id);
			}
			this.buildLogs = nextLogs;
			if (this.selectedBuildId && idSet.has(this.selectedBuildId)) {
				this.selectedBuildId = this.builds[0]?.id ?? null;
				if (this.selectedBuildId) {
					void this.hydrateBuildDetails(this.selectedBuildId);
				}
			}
			navStore.pushToast({
				tone: 'success',
				title: `Removed ${removedCount} build record${removedCount === 1 ? '' : 's'}`
			});
			return removedCount;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to remove build history',
				detail: normalized.message
			});
			return 0;
		} finally {
			this.deletingBuilds = false;
		}
	}

	subscribeBuildProgress(): () => void {
		if (!isTauriRuntime()) return () => {};
		let unlisten: UnlistenFn | null = null;
		let unlistenDelta: UnlistenFn | null = null;
		let deltaTimer: ReturnType<typeof setTimeout> | null = null;
		let disposed = false;

		void listen<DockerDeltaEvent>('docker:delta-event', (event) => {
			if (disposed) return;
			const t = event.payload.entityType;
			if (t !== 'builder' && t !== 'image' && !isEngineResync(event.payload)) return;
			if (deltaTimer) clearTimeout(deltaTimer);
			deltaTimer = setTimeout(() => {
				if (!disposed) {
					void this.loadBuildsAndCache();
					void this.loadActiveBuilds();
				}
			}, 450);
		})
			.then((fn) => {
				if (disposed) {
					fn();
				} else {
					unlistenDelta = fn;
				}
			})
			.catch(() => {});

		void listen<BuildProgressEvent>('keel://build-progress', (event) => {
			if (disposed) return;
			const payload = event.payload;
			this.claimPendingUiBuild(payload.buildId);
			if (payload.line) {
				this.queueBuildLogLines(payload.buildId, [payload.line]);
			}

			const step = payload.step;
			if (step) {
				const activeIdx = this.activeBuilds.findIndex((b) => b.id === payload.buildId);
				if (activeIdx >= 0) {
					const target = this.activeBuilds[activeIdx]!;
					const steps = upsertStep(target.steps, step);
					const nextActive = [...this.activeBuilds];
					nextActive[activeIdx] = {
						...target,
						status: payload.status,
						steps,
						cachedSteps: steps.filter((s) => s.cached).length,
						totalSteps: steps.length,
						lastActivityAt: Math.floor(Date.now() / 1000)
					};
					this.activeBuilds = nextActive;
				}

				const idx = this.builds.findIndex((b) => b.id === payload.buildId);
				if (idx >= 0) {
					const target = this.builds[idx]!;
					const updated: BuildRecord = {
						...target,
						status: payload.status,
						steps: upsertStep(target.steps, step)
					};
					const nextBuilds = [...this.builds];
					nextBuilds[idx] = updated;
					this.builds = nextBuilds;
				}
			}
		})
			.then((fn) => {
				if (disposed) {
					fn();
				} else {
					unlisten = fn;
				}
			})
			.catch(() => {});

		return () => {
			disposed = true;
			if (deltaTimer) clearTimeout(deltaTimer);
			this.cancelScheduledLogFlush();
			unlisten?.();
			unlistenDelta?.();
		};
	}

	async startBuild(spec: BuildImageSpec): Promise<BuildRecord | null> {
		this.ensureDemoSeeded();
		this.building = true;
		try {
			if (!isTauriRuntime()) {
				const id = `bld-${Date.now().toString(36)}`;
				const dockerfile = spec.dockerfile?.trim() || 'Dockerfile';
				const record: BuildRecord = {
					id,
					tag: spec.tag.trim(),
					contextPath: spec.contextPath.trim(),
					dockerfile,
					status: 'succeeded',
					startedAt: Math.floor(Date.now() / 1000),
					durationMs: spec.noCache ? 3420 : 1180,
					errorMessage: null,
					steps: [
						{
							index: 1,
							command: `[internal] load build definition from ${dockerfile}`,
							cached: false,
							durationMs: 40,
							status: 'succeeded'
						},
						{
							index: 2,
							command: '[builder 1/3] COPY package.json ./',
							cached: !spec.noCache,
							durationMs: spec.noCache ? 190 : 0,
							status: 'succeeded'
						},
						{
							index: 3,
							command: '[builder 2/3] RUN npm ci',
							cached: !spec.noCache,
							durationMs: spec.noCache ? 2150 : 0,
							status: 'succeeded'
						},
						{
							index: 4,
							command: '[builder 3/3] RUN npm run build',
							cached: false,
							durationMs: 1040,
							status: 'succeeded'
						}
					]
				};
				this.builds = [record, ...this.builds];
				this.buildLogs = {
					...this.buildLogs,
					[id]: [
						`#0 transferring context from ${record.contextPath}`,
						`#1 [internal] load build definition from ${dockerfile}`,
						'#1 DONE 0.04s',
						'#2 [builder 1/3] COPY package.json ./',
						spec.noCache ? '#2 DONE 0.19s' : '#2 CACHED',
						'#3 [builder 2/3] RUN npm ci',
						spec.noCache ? '#3 DONE 2.15s' : '#3 CACHED',
						'#4 [builder 3/3] RUN npm run build',
						'#4 DONE 1.04s',
						`Build succeeded for ${record.tag}`
					]
				};
				this.selectedBuildId = id;
				navStore.pushToast({
					tone: 'success',
					title: `Built ${record.tag}`,
					detail: `Completed in ${formatDurationMs(record.durationMs)}.`
				});
				return record;
			}

			this.pendingUiBuildSelect = true;
			const record = await keelClient.startImageBuild(spec);
			this.pendingUiBuildSelect = false;
			this.activeBuilds = this.activeBuilds.filter((b) => b.id !== record.id);
			this.builds = [record, ...this.builds.filter((b) => b.id !== record.id)];
			this.selectedBuildId = record.id;
			const logs = await keelClient.getBuildLogs(record.id);
			this.applyBuildLogSnapshot(record.id, logs);

			if (record.status === 'succeeded') {
				navStore.pushToast({
					tone: 'success',
					title: `Built ${record.tag}`,
					detail: `Image added to local Images (${formatDurationMs(record.durationMs)}).`
				});
			} else if (record.status === 'cancelled') {
				navStore.pushToast({
					tone: 'info',
					title: `Build cancelled: ${record.tag}`,
					detail: `Stopped after ${formatDurationMs(record.durationMs)}.`
				});
			} else {
				const isAuthErr =
					record.errorMessage?.toLowerCase().includes('authentication required') ||
					record.errorMessage?.toLowerCase().includes('unauthorized');
				navStore.pushToast({
					tone: 'danger',
					title: isAuthErr ? 'Registry authentication required' : `Build failed: ${record.tag}`,
					detail: isAuthErr
						? 'Open Settings -> Container Registries to sign in.'
						: (record.errorMessage ?? 'Inspect build output for details.')
				});
			}

			// Refresh cache entries after build
			void this.refreshCacheOnly();
			return record;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title:
					normalized.code === 'REGISTRY_UNAUTHORIZED'
						? 'Registry authentication required'
						: 'Build failed to start',
				detail: normalized.message
			});
			return null;
		} finally {
			this.pendingUiBuildSelect = false;
			this.building = false;
		}
	}

	private async refreshCacheOnly(): Promise<void> {
		if (!isTauriRuntime()) return;
		try {
			this.cacheEntries = await keelClient.listBuildkitCache();
		} catch {
			// Ignore secondary refresh error
		}
	}

	async pruneCache(all = false): Promise<BuildCachePruneResult | null> {
		this.ensureDemoSeeded();
		this.pruningCache = true;
		try {
			let result: BuildCachePruneResult;
			if (!isTauriRuntime()) {
				const removed = all
					? this.cacheEntries
					: this.cacheEntries.filter((entry) => !entry.inUse);
				const reclaimed = removed.reduce((sum, item) => sum + item.sizeBytes, 0);
				this.cacheEntries = all ? [] : this.cacheEntries.filter((entry) => entry.inUse);
				result = {
					cachesDeleted: removed.length,
					spaceReclaimedBytes: reclaimed
				};
			} else {
				result = await keelClient.pruneBuildkitCache(all);
				this.cacheEntries = await keelClient.listBuildkitCache();
				await engineStore.refresh();
			}

			if (result.spaceReclaimedBytes > 0 && !isTauriRuntime()) {
				const reclaimedMb = result.spaceReclaimedBytes / (1024 * 1024);
				engineStore.telemetry = {
					...engineStore.telemetry,
					reclaimableMb: Math.max(0, engineStore.telemetry.reclaimableMb - reclaimedMb),
					diskUsedGb: Math.max(0, engineStore.telemetry.diskUsedGb - reclaimedMb / 1024)
				};
			}

			navStore.pushToast({
				tone: 'success',
				title: 'BuildKit cache pruned',
				detail: `Removed ${result.cachesDeleted} entries and freed ${formatBytes(result.spaceReclaimedBytes)}.`
			});
			return result;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to prune BuildKit cache',
				detail: normalized.message
			});
			return null;
		} finally {
			this.pruningCache = false;
		}
	}

	async loadNetworks(): Promise<void> {
		this.ensureDemoSeeded();
		if (!isTauriRuntime()) {
			this.syncNetworkResources();
			return;
		}

		this.loadingNetworks = true;
		this.lastNetworksError = null;
		try {
			this.networks = await keelClient.listNetworks();
			this.syncNetworkResources();
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			this.lastNetworksError = normalized.message;
		} finally {
			this.hasLoadedNetworks = true;
			this.loadingNetworks = false;
		}
	}

	async createNetwork(spec: CreateNetworkSpec): Promise<NetworkSummary | null> {
		this.ensureDemoSeeded();
		this.creatingNetwork = true;
		try {
			let created: NetworkSummary;
			if (!isTauriRuntime()) {
				created = {
					id: `net-${Date.now().toString(36)}`,
					name: spec.name.trim(),
					driver: spec.driver.trim().toLowerCase(),
					scope: 'local',
					subnet: spec.subnet?.trim() || '172.31.0.0/16',
					gateway: spec.gateway?.trim() || '172.31.0.1',
					isBuiltIn: false,
					endpoints: []
				};
				this.networks = [...this.networks, created];
				this.syncNetworkResources();
			} else {
				created = await keelClient.createNetwork(spec);
				this.networks = [...this.networks, created];
				this.syncNetworkResources();
			}

			navStore.pushToast({
				tone: 'success',
				title: `Created network ${created.name}`,
				detail: `${created.driver}${created.subnet ? ` (${created.subnet})` : ''}`
			});
			return created;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to create network',
				detail: normalized.message
			});
			return null;
		} finally {
			this.creatingNetwork = false;
		}
	}

	async removeNetwork(network: NetworkSummary): Promise<boolean> {
		this.ensureDemoSeeded();
		if (network.isBuiltIn || BUILT_IN_NETWORKS.has(network.name.toLowerCase())) {
			navStore.pushToast({
				tone: 'warning',
				title: `Built-in network '${network.name}' is protected`,
				detail: 'Docker requires bridge, host, and none networks.'
			});
			return false;
		}

		if (network.endpoints.length > 0) {
			const attached = network.endpoints.map((ep) => ep.containerName).join(', ');
			navStore.pushToast({
				tone: 'danger',
				title: `Network '${network.name}' is in use (409)`,
				detail: `Attached containers: ${attached}`
			});
			return false;
		}

		try {
			if (!isTauriRuntime()) {
				this.networks = this.networks.filter((n) => n.id !== network.id);
				this.syncNetworkResources();
			} else {
				await keelClient.removeNetwork(network.id);
				this.networks = this.networks.filter((n) => n.id !== network.id);
				this.syncNetworkResources();
			}
			navStore.pushToast({
				tone: 'success',
				title: `Removed network ${network.name}`
			});
			return true;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title:
					normalized.code === 'NETWORK_IN_USE'
						? `Network '${network.name}' is in use`
						: `Failed to remove '${network.name}'`,
				detail: normalized.message
			});
			return false;
		}
	}

	async removeNetworksBulk(networkIds: string[]): Promise<BulkNetworkRemoveResult> {
		this.ensureDemoSeeded();
		if (networkIds.length === 0) {
			return { removedIds: [], failures: [] };
		}

		if (!isTauriRuntime()) {
			const removedIds: string[] = [];
			const failures: BulkNetworkRemoveResult['failures'] = [];
			for (const id of networkIds) {
				const target = this.networks.find((n) => n.id === id);
				if (!target) continue;
				if (target.isBuiltIn || BUILT_IN_NETWORKS.has(target.name.toLowerCase())) {
					failures.push({
						networkId: id,
						code: 'BUILTIN_NETWORK_PROTECTED',
						message: `Built-in network '${target.name}' cannot be deleted.`
					});
					continue;
				}
				if (target.endpoints.length > 0) {
					const names = target.endpoints.map((e) => e.containerName).join(', ');
					failures.push({
						networkId: id,
						code: 'NETWORK_IN_USE',
						message: `Network '${target.name}' has active containers: ${names}`
					});
					continue;
				}
				removedIds.push(id);
			}
			const removedSet = new Set(removedIds);
			this.networks = this.networks.filter((n) => !removedSet.has(n.id));
			this.syncNetworkResources();

			if (removedIds.length > 0) {
				navStore.pushToast({
					tone: failures.length > 0 ? 'warning' : 'success',
					title: `Removed ${removedIds.length} network(s)`,
					detail:
						failures.length > 0
							? `${failures.length} protected or active network(s) skipped.`
							: undefined
				});
			} else if (failures[0]) {
				navStore.pushToast({
					tone: 'danger',
					title: 'Unable to remove selected networks',
					detail: failures[0].message
				});
			}
			return { removedIds, failures };
		}

		try {
			const result = await keelClient.removeNetworksBulk(networkIds);
			const removedSet = new Set(result.removedIds);
			this.networks = this.networks.filter((n) => !removedSet.has(n.id));
			this.syncNetworkResources();
			if (result.removedIds.length > 0) {
				navStore.pushToast({
					tone: result.failures.length > 0 ? 'warning' : 'success',
					title: `Removed ${result.removedIds.length} network(s)`,
					detail:
						result.failures.length > 0
							? `${result.failures.length} protected/active network(s) skipped.`
							: undefined
				});
			} else if (result.failures[0]) {
				navStore.pushToast({
					tone: 'danger',
					title: 'Protected or active networks skipped',
					detail: result.failures[0].message
				});
			}
			return result;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Bulk network removal failed',
				detail: normalized.message
			});
			return { removedIds: [], failures: [] };
		}
	}

	async pruneUnusedNetworks(): Promise<NetworkPruneResult | null> {
		this.ensureDemoSeeded();
		this.pruningNetworks = true;
		try {
			let result: NetworkPruneResult;
			if (!isTauriRuntime()) {
				const unused = this.networks.filter(
					(n) => !n.isBuiltIn && n.endpoints.length === 0
				);
				const names = unused.map((n) => n.name);
				const idSet = new Set(unused.map((n) => n.id));
				this.networks = this.networks.filter((n) => !idSet.has(n.id));
				this.syncNetworkResources();
				result = { networksDeleted: names };
			} else {
				result = await keelClient.pruneUnusedNetworks();
				this.networks = await keelClient.listNetworks();
				this.syncNetworkResources();
			}

			navStore.pushToast({
				tone: 'success',
				title: 'Unused networks pruned',
				detail:
					result.networksDeleted.length > 0
						? `Removed ${result.networksDeleted.length} network(s): ${result.networksDeleted.join(', ')}`
						: 'No unused networks found.'
			});
			return result;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to prune networks',
				detail: normalized.message
			});
			return null;
		} finally {
			this.pruningNetworks = false;
		}
	}

	async loadRegistries(): Promise<void> {
		this.ensureDemoSeeded();
		if (!isTauriRuntime()) return;
		this.loadingRegistries = true;
		try {
			this.registries = await keelClient.registryListProfiles();
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'warning',
				title: 'Could not load registry profiles',
				detail: normalized.message
			});
		} finally {
			this.hasLoadedRegistries = true;
			this.loadingRegistries = false;
		}
	}

	async loginRegistry(input: RegistryLoginInput): Promise<RegistryProfile | null> {
		this.ensureDemoSeeded();
		this.savingRegistry = true;
		try {
			let profile: RegistryProfile;
			if (!isTauriRuntime()) {
				const normalizedServer =
					input.serverAddress.trim().toLowerCase() === 'docker.io'
						? 'docker.io'
						: input.serverAddress.trim().toLowerCase();
				const label =
					input.label?.trim() ||
					(normalizedServer.includes('docker.io')
						? 'Docker Hub'
						: normalizedServer === 'ghcr.io'
							? 'GitHub Container Registry'
							: normalizedServer);
				const existing = this.registries.find(
					(r) => r.serverAddress.toLowerCase() === normalizedServer
				);
				profile = {
					id: existing?.id ?? `reg-${Date.now().toString(36)}`,
					serverAddress: normalizedServer,
					username: input.username.trim(),
					label: existing?.label ?? label,
					hasStoredSecret: true
				};
				this.registries = existing
					? this.registries.map((r) => (r.id === existing.id ? profile : r))
					: [...this.registries, profile];
			} else {
				profile = await keelClient.registryLogin(input);
				const match = this.registries.find(
					(r) =>
						r.id === profile.id ||
						r.serverAddress.toLowerCase() === profile.serverAddress.toLowerCase()
				);
				const merged =
					match &&
					!input.label &&
					profile.label.toLowerCase() === profile.serverAddress.toLowerCase()
						? { ...profile, label: match.label }
						: profile;
				this.registries = match
					? this.registries.map((r) => (r.id === match.id ? merged : r))
					: [...this.registries, merged];
			}

			// NEVER include secret/PAT in toast notifications
			navStore.pushToast({
				tone: 'success',
				title: `Signed in to ${profile.label}`,
				detail: `Credentials for ${profile.username} stored in Windows Credential Manager.`
			});
			return profile;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Registry sign-in failed',
				detail: normalized.message
			});
			return null;
		} finally {
			this.savingRegistry = false;
		}
	}

	async logoutRegistry(profile: RegistryProfile): Promise<boolean> {
		this.ensureDemoSeeded();
		try {
			if (isTauriRuntime()) {
				await keelClient.registryLogout(profile.id);
			}
			const serverLower = profile.serverAddress.toLowerCase();
			const isDefaultRegistry =
				serverLower === 'docker.io' ||
				serverLower === 'https://index.docker.io/v1/' ||
				serverLower === 'ghcr.io';
			this.registries = isDefaultRegistry
				? this.registries.map((r) =>
						r.id === profile.id ? { ...r, username: '', hasStoredSecret: false } : r
					)
				: this.registries.filter((r) => r.id !== profile.id);
			navStore.pushToast({
				tone: 'info',
				title: `Signed out of ${profile.label}`,
				detail: 'Credential removed from Windows Credential Manager.'
			});
			return true;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to remove registry credential',
				detail: normalized.message
			});
			return false;
		}
	}
}

export const buildsNetworksStore = new BuildsNetworksStore();
