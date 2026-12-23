import { goto } from '$app/navigation';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
	keelClient,
	normalizeKeelError,
	type ComposeActionResult,
	type ComposeGroupAction,
	type ComposeUpSpec,
	type ContainerEditSpec,
	type CreateContainerSpec,
	type RecreateResult
} from '$lib/ipc/client';
import { isEngineResync } from '$lib/ipc/contracts';
import type {
	ContainerDetail,
	ContainerState,
	ContainerSummary,
	DockerDeltaEvent,
	EnvEntry,
	MountEntry,
	PortBinding
} from '$lib/ipc/contracts';
import { dbStore } from './databases.svelte';
import { devRadarStore } from './devRadar.svelte';
import { engineStore } from './engine.svelte';
import { navStore, type PendingContainerAction } from './navigation.svelte';
import { isSafeHttpUrl } from '$lib/utils/url';

export type ContainerStatusFilter = 'all' | 'running' | 'stopped';

export interface ContainerGroup {
	key: string;
	kind: 'compose' | 'standalone';
	project: string | null;
	title: string;
	containers: ContainerSummary[];
	runningCount: number;
	totalCount: number;
}

export interface PortRemapHint {
	fromPort: number;
	toPort: number;
}

export interface ContainerStreamRequest {
	kind: 'logs' | 'terminal';
	containerId: string;
	containerName: string;
	composeProject?: string | null;
	requestedAt: number;
}

export type StreamControllerHandler = (request: ContainerStreamRequest) => boolean | void;

export type DetectedDbKind = 'postgres' | 'mysql' | 'mariadb' | 'libsql' | 'redis' | 'mongodb' | null;

export type InspectorDock = 'right' | 'bottom';

const INSPECTOR_COLLAPSED_KEY = 'keel.pane.containers.inspector.collapsed';
const INSPECTOR_DOCK_KEY = 'keel.pane.containers.inspector.dock';
const COLLAPSED_GROUPS_KEY = 'keel.containers.groups.collapsed';
const SENSITIVE_ENV_PATTERN = /(PASSWORD|SECRET|TOKEN|KEY|URL)/i;
const NTFS_PATH_PATTERN = /^\/mnt\/[a-zA-Z]\//;
const WINDOWS_DRIVE_PATTERN = /^[a-zA-Z]:[\\/]/;

const NON_HTTP_PORTS = new Set<number>([
	22, 25, 53, 110, 143, 389, 445, 465, 587, 636, 993, 995, 1433, 1521, 2181, 3306, 3389, 4222,
	5432, 5672, 6379, 6432, 9042, 9092, 11211, 27017
]);

const HTTP_IMAGE_HINTS = [
	'nginx',
	'caddy',
	'traefik',
	'httpd',
	'apache',
	'node',
	'next',
	'vite',
	'svelte',
	'web',
	'api',
	'gateway',
	'frontend',
	'adminer',
	'grafana',
	'mailpit',
	'swagger',
	'storybook'
];

function isTauriRuntime(): boolean {
	return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export function isSensitiveEnvVar(entry: Pick<EnvEntry, 'key' | 'isSecret'>): boolean {
	return entry.isSecret || SENSITIVE_ENV_PATTERN.test(entry.key);
}

export function isNtfsBindMount(
	mount: Pick<MountEntry, 'mountType' | 'source' | 'isWindowsNtfsPath'>
): boolean {
	if (mount.mountType !== 'bind') return false;
	return (
		mount.isWindowsNtfsPath ||
		NTFS_PATH_PATTERN.test(mount.source) ||
		WINDOWS_DRIVE_PATTERN.test(mount.source)
	);
}

export function detectDbContainerKind(summary: ContainerSummary): DetectedDbKind {
	const haystack = `${summary.image} ${summary.name} ${summary.composeService ?? ''}`.toLowerCase();
	if (haystack.includes('postgres') || haystack.includes('pg-') || haystack.includes('postgis')) {
		return 'postgres';
	}
	if (haystack.includes('mariadb')) return 'mariadb';
	if (haystack.includes('mysql')) return 'mysql';
	if (haystack.includes('libsql') || haystack.includes('turso')) return 'libsql';
	if (haystack.includes('redis') || haystack.includes('valkey')) return 'redis';
	if (haystack.includes('mongo')) return 'mongodb';

	for (const port of summary.ports) {
		if (port.containerPort === 5432 || port.hostPort === 5432) return 'postgres';
		if (port.containerPort === 3306 || port.hostPort === 3306) return 'mysql';
		if (port.containerPort === 6379 || port.hostPort === 6379) return 'redis';
		if (port.containerPort === 27017 || port.hostPort === 27017) return 'mongodb';
	}
	return null;
}

export function isDatabaseStudioContainer(summary: ContainerSummary): boolean {
	const kind = detectDbContainerKind(summary);
	return kind === 'postgres' || kind === 'mysql' || kind === 'mariadb' || kind === 'libsql';
}

export function isHttpPortBinding(binding: PortBinding, image: string): boolean {
	if (binding.protocol.toLowerCase() !== 'tcp' || binding.hostPort === null) return false;
	if (NON_HTTP_PORTS.has(binding.containerPort) || NON_HTTP_PORTS.has(binding.hostPort)) {
		return false;
	}
	const cPort = binding.containerPort;
	const hPort = binding.hostPort;
	const commonWebPort =
		cPort === 80 ||
		cPort === 443 ||
		cPort === 3000 ||
		cPort === 3001 ||
		cPort === 4000 ||
		cPort === 4173 ||
		cPort === 5000 ||
		cPort === 5173 ||
		cPort === 8000 ||
		cPort === 8025 ||
		cPort === 8080 ||
		cPort === 8081 ||
		cPort === 8443 ||
		cPort === 8888 ||
		cPort === 9000 ||
		hPort === 80 ||
		hPort === 443 ||
		(hPort >= 3000 && hPort <= 3999) ||
		(hPort >= 5000 && hPort <= 5199) ||
		(hPort >= 8000 && hPort <= 8999);

	if (commonWebPort) return true;
	const lowerImage = image.toLowerCase();
	return HTTP_IMAGE_HINTS.some((hint) => lowerImage.includes(hint));
}

export function findPrimaryHttpUrl(summary: ContainerSummary): string | null {
	if (detectDbContainerKind(summary) !== null) return null;
	const match = summary.ports.find((p) => isHttpPortBinding(p, summary.image));
	if (!match || match.hostPort === null) return null;
	const scheme = match.containerPort === 443 || match.hostPort === 443 ? 'https' : 'http';
	const host =
		!match.hostIp || match.hostIp === '0.0.0.0' || match.hostIp === '::'
			? 'localhost'
			: match.hostIp;
	const defaultPort = (scheme === 'http' && match.hostPort === 80) || (scheme === 'https' && match.hostPort === 443);
	return defaultPort ? `${scheme}://${host}` : `${scheme}://${host}:${match.hostPort}`;
}

export function buildDbConnectionUrl(
	summary: ContainerSummary,
	detail: ContainerDetail | null,
	includeSecrets = true
): { url: string; displayLabel: string } | null {
	const dbKind = detectDbContainerKind(summary);
	if (!dbKind) return null;

	const envMap = new Map<string, string>();
	for (const entry of detail?.env ?? []) {
		envMap.set(entry.key.toUpperCase(), entry.value);
	}

	const hostPort =
		summary.ports.find((p) => p.hostPort !== null)?.hostPort ??
		(dbKind === 'postgres'
			? 5432
			: dbKind === 'libsql'
				? 8080
				: dbKind === 'redis'
					? 6379
					: dbKind === 'mongodb'
						? 27017
						: 3306);

	if (dbKind === 'libsql') {
		return {
			url: `http://localhost:${hostPort}`,
			displayLabel: `http://localhost:${hostPort}`
		};
	}

	if (dbKind === 'postgres') {
		const user = envMap.get('POSTGRES_USER') || 'postgres';
		const db = envMap.get('POSTGRES_DB') || user;
		const pass = includeSecrets ? envMap.get('POSTGRES_PASSWORD') : undefined;
		const auth = pass ? `${encodeURIComponent(user)}:${encodeURIComponent(pass)}` : encodeURIComponent(user);
		return {
			url: `postgresql://${auth}@localhost:${hostPort}/${encodeURIComponent(db)}`,
			displayLabel: `postgresql://${user}@localhost:${hostPort}/${db}`
		};
	}

	if (dbKind === 'mysql' || dbKind === 'mariadb') {
		const user = envMap.get('MYSQL_USER') || envMap.get('MARIADB_USER') || 'root';
		const db = envMap.get('MYSQL_DATABASE') || envMap.get('MARIADB_DATABASE') || '';
		const pass = includeSecrets
			? envMap.get('MYSQL_PASSWORD') ||
				envMap.get('MYSQL_ROOT_PASSWORD') ||
				envMap.get('MARIADB_PASSWORD') ||
				envMap.get('MARIADB_ROOT_PASSWORD')
			: undefined;
		const auth = pass ? `${encodeURIComponent(user)}:${encodeURIComponent(pass)}` : encodeURIComponent(user);
		return {
			url: `mysql://${auth}@localhost:${hostPort}${db ? `/${encodeURIComponent(db)}` : ''}`,
			displayLabel: `mysql://${user}@localhost:${hostPort}${db ? `/${db}` : ''}`
		};
	}

	if (dbKind === 'redis') {
		const pass = includeSecrets ? envMap.get('REDIS_PASSWORD') : undefined;
		const auth = pass ? `:${encodeURIComponent(pass)}@` : '';
		return {
			url: `redis://${auth}localhost:${hostPort}`,
			displayLabel: `redis://localhost:${hostPort}`
		};
	}

	return {
		url: `mongodb://localhost:${hostPort}`,
		displayLabel: `mongodb://localhost:${hostPort}`
	};
}

function createDemoDetails(): Record<string, ContainerDetail> {
	const now = Math.floor(Date.now() / 1000);
	const items: ContainerDetail[] = [
		{
			summary: {
				id: 'c-api-01',
				name: 'keel-api',
				image: 'keel-api:dev',
				state: 'running',
				status: 'Up 3 hours',
				composeProject: 'keel-stack',
				composeService: 'api',
				ports: [
					{ hostIp: '0.0.0.0', hostPort: 8080, containerPort: 8080, protocol: 'tcp' }
				],
				createdAt: now - 10800,
				cpuPct: 1.8,
				memoryMb: 128,
				networks: ['keel-stack_default']
			},
			command: ['node', 'dist/server.js'],
			restartPolicy: 'unless-stopped',
			env: [
				{ key: 'NODE_ENV', value: 'development', isSecret: false },
				{ key: 'PORT', value: '8080', isSecret: false },
				{ key: 'DATABASE_URL', value: 'postgresql://postgres@keel-postgres:5432/keel_dev', isSecret: false },
				{ key: 'JWT_SECRET', value: 'k33l_dev_jwt_signing_94f2a8c1', isSecret: true },
				{ key: 'STRIPE_API_KEY', value: 'sk_test_keel_51Nx92DemoKey', isSecret: true }
			],
			mounts: [
				{
					mountType: 'bind',
					source: '/mnt/c/dev/keel-api/src',
					destination: '/app/src',
					readOnly: false,
					isWindowsNtfsPath: true
				},
				{
					mountType: 'volume',
					source: 'keel_api_node_modules',
					destination: '/app/node_modules',
					readOnly: false,
					isWindowsNtfsPath: false
				}
			],
			labels: {
				'com.docker.compose.project': 'keel-stack',
				'com.docker.compose.service': 'api',
				'com.docker.compose.project.working_dir': 'C:\\dev\\keel-stack'
			}
		},
		{
			summary: {
				id: 'ctr-keel-pg-16',
				name: 'keel-postgres',
				image: 'postgres:16-alpine',
				state: 'running',
				status: 'Up 3 hours (healthy)',
				composeProject: 'keel-stack',
				composeService: 'postgres',
				ports: [
					{ hostIp: '0.0.0.0', hostPort: 5432, containerPort: 5432, protocol: 'tcp' }
				],
				createdAt: now - 10900,
				cpuPct: 0.7,
				memoryMb: 94,
				networks: ['keel-stack_default']
			},
			command: ['postgres', '-c', 'max_connections=120'],
			restartPolicy: 'unless-stopped',
			env: [
				{ key: 'POSTGRES_USER', value: 'postgres', isSecret: false },
				{ key: 'POSTGRES_DB', value: 'keel_dev', isSecret: false },
				{ key: 'POSTGRES_PASSWORD', value: 'keel_pg_local_dev_2026', isSecret: true }
			],
			mounts: [
				{
					mountType: 'volume',
					source: 'keel_pg_data',
					destination: '/var/lib/postgresql/data',
					readOnly: false,
					isWindowsNtfsPath: false
				}
			],
			labels: {
				'com.docker.compose.project': 'keel-stack',
				'com.docker.compose.service': 'postgres',
				'com.docker.compose.project.working_dir': 'C:\\dev\\keel-stack'
			}
		},
		{
			summary: {
				id: 'c-redis-01',
				name: 'keel-redis',
				image: 'redis:7-alpine',
				state: 'paused',
				status: 'Up 3 hours (Paused)',
				composeProject: 'keel-stack',
				composeService: 'redis',
				ports: [
					{ hostIp: '127.0.0.1', hostPort: 6379, containerPort: 6379, protocol: 'tcp' }
				],
				createdAt: now - 10950,
				cpuPct: 0.0,
				memoryMb: 18,
				networks: ['keel-stack_default', 'bridge']
			},
			command: ['redis-server', '--appendonly', 'yes'],
			restartPolicy: 'unless-stopped',
			env: [
				{ key: 'REDIS_PORT', value: '6379', isSecret: false },
				{ key: 'REDIS_PASSWORD', value: 'redis_local_cache_token', isSecret: true }
			],
			mounts: [
				{
					mountType: 'volume',
					source: 'keel_redis_data',
					destination: '/data',
					readOnly: false,
					isWindowsNtfsPath: false
				}
			],
			labels: {
				'com.docker.compose.project': 'keel-stack',
				'com.docker.compose.service': 'redis',
				'com.docker.compose.project.working_dir': 'C:\\dev\\keel-stack'
			}
		},
		{
			summary: {
				id: 'c-mailpit-01',
				name: 'mailpit-local',
				image: 'axllent/mailpit:latest',
				state: 'running',
				status: 'Up 52 minutes',
				composeProject: null,
				composeService: null,
				ports: [
					{ hostIp: '127.0.0.1', hostPort: 8025, containerPort: 8025, protocol: 'tcp' },
					{ hostIp: '127.0.0.1', hostPort: 1025, containerPort: 1025, protocol: 'tcp' }
				],
				createdAt: now - 3120,
				cpuPct: 0.2,
				memoryMb: 24,
				networks: ['bridge']
			},
			command: ['/mailpit'],
			restartPolicy: 'no',
			env: [
				{ key: 'MP_MAX_MESSAGES', value: '500', isSecret: false },
				{ key: 'MP_SMTP_AUTH_TOKEN', value: 'mp_dev_token_9910', isSecret: true }
			],
			mounts: [],
			labels: {}
		},
		{
			summary: {
				id: 'c-worker-01',
				name: 'pdf-worker',
				image: 'keel/pdf-worker:1.4',
				state: 'exited',
				status: 'Exited (0) 24 minutes ago',
				composeProject: null,
				composeService: null,
				ports: [],
				createdAt: now - 86400,
				cpuPct: null,
				memoryMb: null,
				networks: ['bridge']
			},
			command: ['python', '-m', 'worker.main'],
			restartPolicy: 'on-failure',
			env: [
				{ key: 'WORKER_CONCURRENCY', value: '2', isSecret: false },
				{ key: 'S3_SECRET_KEY', value: 'demo_s3_secret_4429', isSecret: true }
			],
			mounts: [
				{
					mountType: 'bind',
					source: '/mnt/d/exports/pdf-out',
					destination: '/data/out',
					readOnly: false,
					isWindowsNtfsPath: true
				}
			],
			labels: {}
		}
	];

	const map: Record<string, ContainerDetail> = {};
	for (const item of items) {
		map[item.summary.id] = item;
	}
	return map;
}

class ContainersStore {
	containers = $state<ContainerSummary[]>([]);
	selectedId = $state<string | null>(null);
	selectedDetail = $state<ContainerDetail | null>(null);
	loading = $state<boolean>(false);
	hasLoaded = $state<boolean>(false);
	loadingDetail = $state<boolean>(false);
	statusFilter = $state<ContainerStatusFilter>('all');
	selectedBulkIds = $state<string[]>([]);
	collapsedGroups = $state<Record<string, boolean>>({});
	inspectorCollapsed = $state<boolean>(false);
	inspectorDock = $state<InspectorDock>('right');
	inspectorWidth = $state<number>(360);
	inspectorHeight = $state<number>(280);

	// Modal state
	editRecreateOpen = $state<boolean>(false);
	editRecreateRemap = $state<PortRemapHint | null>(null);
	newContainerOpen = $state<boolean>(false);
	newContainerInitialImage = $state<string>('');
	newContainerInitialName = $state<string>('');
	composeUpOpen = $state<boolean>(false);
	submittingModal = $state<boolean>(false);

	// Shared Logs / Terminal seam ready for TKT-KEEL-07
	streamRequest = $state<ContainerStreamRequest | null>(null);
	private streamHandlers = new Set<StreamControllerHandler>();

	private busyKeys = $state<Record<string, boolean>>({});
	private previewDetails: Record<string, ContainerDetail> = createDemoDetails();
	private initialized = false;
	private deltaDebounceTimer: ReturnType<typeof setTimeout> | null = null;

	selectedContainer = $derived<ContainerSummary | null>(
		this.containers.find((c) => c.id === this.selectedId) ?? null
	);

	filteredContainers = $derived.by<ContainerSummary[]>(() => {
		const query = navStore.getPageFilter('containers').trim().toLowerCase();
		return this.containers.filter((c) => {
			if (this.statusFilter === 'running' && c.state !== 'running') {
				return false;
			}
			if (this.statusFilter === 'stopped' && c.state === 'running') {
				return false;
			}
			if (!query) return true;
			const portText = c.ports
				.map((p) =>
					p.hostPort !== null
						? p.hostPort === p.containerPort
							? `${p.hostPort}`
							: `${p.hostPort}:${p.containerPort}`
						: `${p.containerPort}`
				)
				.join(' ');
			const haystack =
				`${c.name} ${c.image} ${c.id} ${c.composeProject ?? ''} ${c.composeService ?? ''} ${c.state} ${portText}`.toLowerCase();
			return haystack.includes(query);
		});
	});

	groups = $derived.by<ContainerGroup[]>(() => {
		const composeMap = new Map<string, ContainerSummary[]>();
		const standalone: ContainerSummary[] = [];

		for (const ctr of this.filteredContainers) {
			if (ctr.composeProject) {
				const list = composeMap.get(ctr.composeProject) ?? [];
				list.push(ctr);
				composeMap.set(ctr.composeProject, list);
			} else {
				standalone.push(ctr);
			}
		}

		const result: ContainerGroup[] = [];
		for (const [project, list] of composeMap.entries()) {
			const runningCount = list.filter((c) => c.state === 'running').length;
			result.push({
				key: `compose:${project}`,
				kind: 'compose',
				project,
				title: project,
				containers: list,
				runningCount,
				totalCount: list.length
			});
		}

		if (standalone.length > 0) {
			result.push({
				key: 'standalone',
				kind: 'standalone',
				project: null,
				title: 'STANDALONE',
				containers: standalone,
				runningCount: standalone.filter((c) => c.state === 'running').length,
				totalCount: standalone.length
			});
		}

		return result;
	});

	runningCount = $derived<number>(
		this.containers.filter((c) => c.state === 'running').length
	);

	stoppedCount = $derived<number>(
		this.containers.filter((c) => c.state !== 'running').length
	);

	visibleSelectedBulkIds = $derived<string[]>(
		this.selectedBulkIds.filter((id) => this.filteredContainers.some((c) => c.id === id))
	);

	allVisibleSelected = $derived<boolean>(
		this.filteredContainers.length > 0 &&
			this.visibleSelectedBulkIds.length === this.filteredContainers.length
	);

	constructor() {
		this.hydrateUiPrefs();
	}

	private hydrateUiPrefs(): void {
		if (typeof window === 'undefined') return;
		try {
			this.inspectorCollapsed = window.localStorage.getItem(INSPECTOR_COLLAPSED_KEY) === '1';
			const savedDock = window.localStorage.getItem(INSPECTOR_DOCK_KEY);
			if (savedDock === 'right' || savedDock === 'bottom') {
				this.inspectorDock = savedDock;
			}
			const rawGroups = window.localStorage.getItem(COLLAPSED_GROUPS_KEY);
			if (rawGroups) {
				const parsed: unknown = JSON.parse(rawGroups);
				if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
					this.collapsedGroups = parsed as Record<string, boolean>;
				}
			}
		} catch {
			// Ignore storage errors
		}
	}

	setInspectorCollapsed(collapsed: boolean): void {
		this.inspectorCollapsed = collapsed;
		if (typeof window !== 'undefined') {
			try {
				window.localStorage.setItem(INSPECTOR_COLLAPSED_KEY, collapsed ? '1' : '0');
			} catch {
				// Ignore storage errors
			}
		}
	}

	toggleInspector(): void {
		this.setInspectorCollapsed(!this.inspectorCollapsed);
	}

	setInspectorDock(dock: InspectorDock): void {
		this.inspectorDock = dock;
		if (typeof window !== 'undefined') {
			try {
				window.localStorage.setItem(INSPECTOR_DOCK_KEY, dock);
			} catch {
				// Ignore storage errors
			}
		}
	}

	toggleInspectorDock(): void {
		this.setInspectorDock(this.inspectorDock === 'right' ? 'bottom' : 'right');
	}

	toggleGroupCollapsed(groupKey: string): void {
		const next = {
			...this.collapsedGroups,
			[groupKey]: !this.collapsedGroups[groupKey]
		};
		this.collapsedGroups = next;
		if (typeof window !== 'undefined') {
			try {
				window.localStorage.setItem(COLLAPSED_GROUPS_KEY, JSON.stringify(next));
			} catch {
				// Ignore storage errors
			}
		}
	}

	isGroupCollapsed(groupKey: string): boolean {
		return Boolean(this.collapsedGroups[groupKey]);
	}

	isBusy(key: string): boolean {
		return Boolean(this.busyKeys[key]);
	}

	private setBusy(key: string, busy: boolean): void {
		if (busy) {
			this.busyKeys = { ...this.busyKeys, [key]: true };
		} else {
			const next = { ...this.busyKeys };
			delete next[key];
			this.busyKeys = next;
		}
	}

	registerStreamController(handler: StreamControllerHandler): () => void {
		this.streamHandlers.add(handler);
		return () => {
			this.streamHandlers.delete(handler);
		};
	}

	openLogs(container: ContainerSummary): void {
		this.dispatchStreamRequest({
			kind: 'logs',
			containerId: container.id,
			containerName: container.name,
			composeProject: container.composeProject,
			requestedAt: Date.now()
		});
	}

	openComposeLogs(project: string): void {
		const first = this.containers.find((c) => c.composeProject === project);
		this.dispatchStreamRequest({
			kind: 'logs',
			containerId: first?.id ?? `compose:${project}`,
			containerName: `COMPOSE · ${project.toUpperCase()} Stack`,
			composeProject: project,
			requestedAt: Date.now()
		});
	}

	openTerminal(container: ContainerSummary): void {
		if (container.state !== 'running') {
			navStore.pushToast({
				tone: 'warning',
				title: 'Container is not running',
				detail: `Start ${container.name} before attaching an interactive terminal.`
			});
			return;
		}
		this.dispatchStreamRequest({
			kind: 'terminal',
			containerId: container.id,
			containerName: container.name,
			composeProject: container.composeProject,
			requestedAt: Date.now()
		});
	}

	clearStreamRequest(): void {
		this.streamRequest = null;
	}

	private dispatchStreamRequest(request: ContainerStreamRequest): void {
		this.streamRequest = request;
		let handled = false;
		for (const handler of this.streamHandlers) {
			if (handler(request) === true) {
				handled = true;
			}
		}

		if (typeof window !== 'undefined') {
			const eventName =
				request.kind === 'logs' ? 'keel:open-container-logs' : 'keel:open-container-terminal';
			const event = new CustomEvent<ContainerStreamRequest>(eventName, {
				detail: request,
				cancelable: true
			});
			const notCancelled = window.dispatchEvent(event);
			if (!notCancelled) {
				handled = true;
			}
		}

		if (!handled) {
			navStore.pushToast({
				tone: 'info',
				title:
					request.kind === 'logs'
						? `Logs requested for ${request.containerName}`
						: `Terminal requested for ${request.containerName}`,
				detail: 'Stream drawer seam dispatched (ready for TKT-KEEL-07 Logs/Exec modal).'
			});
		}
	}

	startDeltaListener(): () => void {
		if (!isTauriRuntime()) return () => {};
		let active = true;
		let unlisten: UnlistenFn | null = null;

		void listen<DockerDeltaEvent>('docker:delta-event', (event) => {
			if (!active) return;
			if (event.payload.entityType !== 'container' && !isEngineResync(event.payload)) return;
			if (this.deltaDebounceTimer) {
				clearTimeout(this.deltaDebounceTimer);
			}
			this.deltaDebounceTimer = setTimeout(() => {
				void this.refresh(true);
			}, 180);
		}).then((fn) => {
			if (active) {
				unlisten = fn;
			} else {
				fn();
			}
		});

		return () => {
			active = false;
			if (this.deltaDebounceTimer) {
				clearTimeout(this.deltaDebounceTimer);
				this.deltaDebounceTimer = null;
			}
			unlisten?.();
		};
	}

	async init(): Promise<void> {
		if (!this.initialized) {
			this.initialized = true;
			await this.refresh(false);
		} else {
			await this.refresh(true);
		}
	}

	async refresh(silent = false): Promise<void> {
		if (!silent) {
			this.loading = true;
		}
		try {
			let list: ContainerSummary[];
			if (isTauriRuntime()) {
				list = await keelClient.listContainers(true);
			} else {
				list = Object.values(this.previewDetails).map((d) => d.summary);
			}

			this.containers = list;
			const running = list.filter((c) => c.state === 'running').length;
			engineStore.setContainerCounts(running, list.length);
			this.syncCommandPaletteResources(list);

			// Prune bulk selection for removed containers
			const idSet = new Set(list.map((c) => c.id));
			this.selectedBulkIds = this.selectedBulkIds.filter((id) => idSet.has(id));

			// Ensure selected container remains valid or gracefully pick next available
			if (this.selectedId && idSet.has(this.selectedId)) {
				await this.loadDetail(this.selectedId, true);
			} else if (list.length > 0) {
				const fallback =
					list.find((c) => c.state === 'running' && isDatabaseStudioContainer(c)) ??
					list.find((c) => c.state === 'running') ??
					list[0]!;
				await this.selectContainer(fallback.id);
			} else {
				this.selectedId = null;
				this.selectedDetail = null;
			}
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			if (!silent && !(err.code === 'ENGINE_OFFLINE' && !engineStore.engineOnline)) {
				navStore.pushToast({
					tone: 'warning',
					title: 'Failed to load containers',
					detail: err.message
				});
			}
		} finally {
			this.hasLoaded = true;
			if (!silent) {
				this.loading = false;
			}
		}
	}

	private syncCommandPaletteResources(list: ContainerSummary[]): void {
		navStore.registerResources(
			'containers',
			list.map((ctr) => ({
				id: `ctr-${ctr.id}`,
				group: 'container' as const,
				title: ctr.name,
				subtitle: `${ctr.image}${ctr.composeProject ? ` · ${ctr.composeProject}` : ''}`,
				route: 'containers' as const,
				badge: ctr.state.charAt(0).toUpperCase() + ctr.state.slice(1),
				keywords: [
					ctr.image,
					ctr.composeProject ?? '',
					ctr.composeService ?? '',
					ctr.state,
					...ctr.ports.map((p) => String(p.hostPort ?? p.containerPort))
				],
				onSelect: () => {
					this.setInspectorCollapsed(false);
					void this.selectContainer(ctr.id);
				}
			}))
		);
	}

	async selectContainer(id: string | null): Promise<void> {
		if (!id) {
			this.selectedId = null;
			this.selectedDetail = null;
			return;
		}
		this.selectedId = id;
		await this.loadDetail(id, false);
	}

	async loadDetail(id: string, silent = false): Promise<void> {
		if (!silent) {
			this.loadingDetail = true;
		}
		try {
			if (isTauriRuntime()) {
				const detail = await keelClient.inspectContainer(id);
				if (this.selectedId === id) {
					this.selectedDetail = detail;
				}
			} else {
				const found = this.previewDetails[id] ?? null;
				if (this.selectedId === id) {
					this.selectedDetail = found ? structuredClone(found) : null;
				}
			}
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			if (!silent && this.selectedId === id) {
				navStore.pushToast({
					tone: 'warning',
					title: 'Could not inspect container',
					detail: err.message
				});
			}
		} finally {
			if (!silent) {
				this.loadingDetail = false;
			}
		}
	}

	async applyPendingAction(action: PendingContainerAction): Promise<void> {
		const target = this.containers.find(
			(c) =>
				c.id === action.containerId ||
				(action.containerName ? c.name === action.containerName : false)
		);
		if (!target) {
			navStore.pushToast({
				tone: 'warning',
				title: 'Container not found',
				detail: `Could not locate container ${action.containerName ?? action.containerId}.`
			});
			return;
		}

		this.setInspectorCollapsed(false);
		await this.selectContainer(target.id);

		if (action.type === 'edit-recreate') {
			const remap =
				action.remapFromPort && action.remapToPort
					? { fromPort: action.remapFromPort, toPort: action.remapToPort }
					: null;
			this.openEditRecreateModal(remap);
		}
	}

	toggleBulkId(id: string): void {
		if (this.selectedBulkIds.includes(id)) {
			this.selectedBulkIds = this.selectedBulkIds.filter((item) => item !== id);
		} else {
			this.selectedBulkIds = [...this.selectedBulkIds, id];
		}
	}

	toggleSelectAllVisible(): void {
		if (this.allVisibleSelected) {
			const visibleSet = new Set(this.filteredContainers.map((c) => c.id));
			this.selectedBulkIds = this.selectedBulkIds.filter((id) => !visibleSet.has(id));
		} else {
			const merged = new Set(this.selectedBulkIds);
			for (const c of this.filteredContainers) {
				merged.add(c.id);
			}
			this.selectedBulkIds = Array.from(merged);
		}
	}

	private updatePreviewState(id: string, state: ContainerState, status: string): void {
		const detail = this.previewDetails[id];
		if (!detail) return;
		const isRunning = state === 'running';
		detail.summary = {
			...detail.summary,
			state,
			status,
			cpuPct: isRunning ? (detail.summary.cpuPct ?? 0.6) : state === 'paused' ? 0 : null,
			memoryMb: isRunning || state === 'paused' ? (detail.summary.memoryMb ?? 48) : null
		};
	}

	private ensureOnline(): boolean {
		if (engineStore.engineOnline) return true;
		navStore.pushToast({
			tone: 'warning',
			title: 'Docker Engine is offline',
			detail: 'Reconnect to Docker Engine before mutating containers.'
		});
		return false;
	}

	async startContainer(container: ContainerSummary): Promise<void> {
		if (!this.ensureOnline()) return;
		this.setBusy(container.id, true);
		try {
			if (isTauriRuntime()) {
				await keelClient.startContainer(container.id);
			} else {
				this.updatePreviewState(container.id, 'running', 'Up less than a second');
			}
			await this.refresh(true);
			navStore.pushToast({
				tone: 'success',
				title: `Started ${container.name}`
			});
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to start ${container.name}`,
				detail: err.message
			});
		} finally {
			this.setBusy(container.id, false);
		}
	}

	async stopContainer(container: ContainerSummary): Promise<void> {
		if (!this.ensureOnline()) return;
		this.setBusy(container.id, true);
		try {
			if (isTauriRuntime()) {
				await keelClient.stopContainer(container.id);
			} else {
				this.updatePreviewState(container.id, 'exited', 'Exited (0) just now');
			}
			await this.refresh(true);
			navStore.pushToast({
				tone: 'info',
				title: `Stopped ${container.name}`
			});
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to stop ${container.name}`,
				detail: err.message
			});
		} finally {
			this.setBusy(container.id, false);
		}
	}

	async restartContainer(container: ContainerSummary): Promise<void> {
		if (!this.ensureOnline()) return;
		this.setBusy(container.id, true);
		try {
			if (isTauriRuntime()) {
				await keelClient.restartContainer(container.id);
			} else {
				this.updatePreviewState(container.id, 'running', 'Up less than a second');
			}
			await this.refresh(true);
			navStore.pushToast({
				tone: 'success',
				title: `Restarted ${container.name}`
			});
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to restart ${container.name}`,
				detail: err.message
			});
		} finally {
			this.setBusy(container.id, false);
		}
	}

	async pauseContainer(container: ContainerSummary): Promise<void> {
		if (!this.ensureOnline()) return;
		this.setBusy(container.id, true);
		try {
			if (isTauriRuntime()) {
				await keelClient.pauseContainer(container.id);
			} else {
				this.updatePreviewState(container.id, 'paused', 'Up (Paused)');
			}
			await this.refresh(true);
			navStore.pushToast({
				tone: 'info',
				title: `Paused ${container.name}`
			});
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to pause ${container.name}`,
				detail: err.message
			});
		} finally {
			this.setBusy(container.id, false);
		}
	}

	async unpauseContainer(container: ContainerSummary): Promise<void> {
		if (!this.ensureOnline()) return;
		this.setBusy(container.id, true);
		try {
			if (isTauriRuntime()) {
				await keelClient.unpauseContainer(container.id);
			} else {
				this.updatePreviewState(container.id, 'running', 'Up (Resumed)');
			}
			await this.refresh(true);
			navStore.pushToast({
				tone: 'success',
				title: `Resumed ${container.name}`
			});
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to resume ${container.name}`,
				detail: err.message
			});
		} finally {
			this.setBusy(container.id, false);
		}
	}

	async renameContainer(container: ContainerSummary, rawName: string): Promise<boolean> {
		if (!this.ensureOnline()) return false;
		const trimmed = rawName.trim().replace(/^\/+/, '');
		if (!trimmed) {
			navStore.pushToast({
				tone: 'warning',
				title: 'Invalid container name',
				detail: 'Container name cannot be empty.'
			});
			return false;
		}
		if (!/^[a-zA-Z0-9][a-zA-Z0-9_.-]*$/.test(trimmed)) {
			navStore.pushToast({
				tone: 'warning',
				title: 'Invalid container name',
				detail: 'Use letters, numbers, underscores, periods, or hyphens only.'
			});
			return false;
		}
		if (trimmed === container.name) return true;

		this.setBusy(container.id, true);
		try {
			if (isTauriRuntime()) {
				await keelClient.renameContainer(container.id, trimmed);
			} else {
				const detail = this.previewDetails[container.id];
				if (detail) {
					detail.summary = { ...detail.summary, name: trimmed };
				}
			}
			const preservedId = container.id;
			await this.refresh(true);
			if (this.containers.some((c) => c.id === preservedId)) {
				this.selectedId = preservedId;
				await this.loadDetail(preservedId, true);
			}
			navStore.pushToast({
				tone: 'success',
				title: `Renamed to ${trimmed}`
			});
			return true;
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to rename ${container.name}`,
				detail: err.message
			});
			return false;
		} finally {
			this.setBusy(container.id, false);
		}
	}

	async removeContainer(container: ContainerSummary): Promise<void> {
		if (!this.ensureOnline()) return;
		const isActive = container.state === 'running' || container.state === 'paused';
		const confirmed = await navStore.confirm({
			title: `Remove ${container.name}?`,
			message: isActive
				? `This container is currently ${container.state}. Removing it will force-stop and delete the container while preserving Named Volumes.`
				: 'This will permanently delete the container. Named Volumes will remain intact.',
			confirmLabel: 'Remove',
			danger: true
		});
		if (!confirmed) return;

		this.setBusy(container.id, true);
		try {
			const nextFallbackId = this.pickNextSelectionAfterDelete([container.id]);
			if (isTauriRuntime()) {
				await keelClient.removeContainer(container.id, isActive, false);
			} else {
				delete this.previewDetails[container.id];
			}
			if (this.selectedId === container.id) {
				this.selectedId = nextFallbackId;
				if (!nextFallbackId) {
					this.selectedDetail = null;
				}
			}
			await this.refresh(true);
			navStore.pushToast({
				tone: 'success',
				title: `Removed ${container.name}`
			});
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to remove ${container.name}`,
				detail: err.message
			});
		} finally {
			this.setBusy(container.id, false);
		}
	}

	private pickNextSelectionAfterDelete(deletingIds: string[]): string | null {
		const deletingSet = new Set(deletingIds);
		const currentIdx = this.containers.findIndex((c) => c.id === this.selectedId);
		const remaining = this.containers.filter((c) => !deletingSet.has(c.id));
		if (remaining.length === 0) return null;
		if (currentIdx >= 0) {
			const after = this.containers.slice(currentIdx + 1).find((c) => !deletingSet.has(c.id));
			if (after) return after.id;
		}
		return remaining[0]?.id ?? null;
	}

	async bulkAction(action: 'start' | 'stop' | 'remove'): Promise<void> {
		if (!this.ensureOnline()) return;
		const targets = this.containers.filter((c) => this.visibleSelectedBulkIds.includes(c.id));
		if (targets.length === 0) return;

		if (action === 'remove') {
			const confirmed = await navStore.confirm({
				title: `Remove ${targets.length} container${targets.length === 1 ? '' : 's'}?`,
				message:
					'Running containers will be force-stopped before removal. Named Volumes are preserved.',
				confirmLabel: `Remove (${targets.length})`,
				danger: true
			});
			if (!confirmed) return;
		}

		this.setBusy('bulk', true);
		let succeeded = 0;
		let failed = 0;
		const deletingIds = action === 'remove' ? targets.map((t) => t.id) : [];
		const nextFallbackId =
			action === 'remove' && this.selectedId && deletingIds.includes(this.selectedId)
				? this.pickNextSelectionAfterDelete(deletingIds)
				: this.selectedId;

		try {
			for (const ctr of targets) {
				try {
					if (action === 'start') {
						if (ctr.state === 'paused') {
							if (isTauriRuntime()) {
								await keelClient.unpauseContainer(ctr.id);
							} else {
								this.updatePreviewState(ctr.id, 'running', 'Up (Resumed)');
							}
						} else if (ctr.state !== 'running') {
							if (isTauriRuntime()) {
								await keelClient.startContainer(ctr.id);
							} else {
								this.updatePreviewState(ctr.id, 'running', 'Up less than a second');
							}
						}
					} else if (action === 'stop') {
						if (ctr.state === 'running' || ctr.state === 'paused') {
							if (isTauriRuntime()) {
								await keelClient.stopContainer(ctr.id);
							} else {
								this.updatePreviewState(ctr.id, 'exited', 'Exited (0) just now');
							}
						}
					} else {
						const force = ctr.state === 'running' || ctr.state === 'paused';
						if (isTauriRuntime()) {
							await keelClient.removeContainer(ctr.id, force, false);
						} else {
							delete this.previewDetails[ctr.id];
						}
					}
					succeeded += 1;
				} catch {
					failed += 1;
				}
			}

			if (action === 'remove') {
				this.selectedBulkIds = [];
				this.selectedId = nextFallbackId;
				if (!nextFallbackId) {
					this.selectedDetail = null;
				}
			}
			await this.refresh(true);

			const verb = action === 'start' ? 'Started' : action === 'stop' ? 'Stopped' : 'Removed';
			navStore.pushToast({
				tone: failed > 0 ? 'warning' : 'success',
				title: `${verb} ${succeeded} container${succeeded === 1 ? '' : 's'}`,
				detail: failed > 0 ? `${failed} container action(s) failed.` : undefined
			});
		} finally {
			this.setBusy('bulk', false);
		}
	}

	async runComposeGroupAction(project: string, action: ComposeGroupAction): Promise<void> {
		if (!this.ensureOnline()) return;
		const busyKey = `compose:${project}`;
		this.setBusy(busyKey, true);
		try {
			let result: ComposeActionResult;
			if (isTauriRuntime()) {
				result = await keelClient.composeGroupAction(project, action);
			} else {
				const members = Object.values(this.previewDetails).filter(
					(d) => d.summary.composeProject === project
				);
				for (const member of members) {
					if (action === 'startAll' || action === 'restartAll' || action === 'unpauseAll') {
						this.updatePreviewState(member.summary.id, 'running', 'Up less than a second');
					} else if (action === 'stopAll') {
						this.updatePreviewState(member.summary.id, 'exited', 'Exited (0) just now');
					} else if (action === 'pauseAll') {
						this.updatePreviewState(member.summary.id, 'paused', 'Up (Paused)');
					}
				}
				result = {
					project,
					action,
					succeeded: members.map((m) => m.summary.id),
					failed: []
				};
			}

			await this.refresh(true);
			const labelMap: Record<ComposeGroupAction, string> = {
				startAll: 'Started',
				stopAll: 'Stopped',
				restartAll: 'Rebuilt & restarted',
				pauseAll: 'Paused',
				unpauseAll: 'Resumed'
			};
			navStore.pushToast({
				tone: result.failed.length > 0 ? 'warning' : 'success',
				title: `${labelMap[action]} stack ${project}`,
				detail:
					result.failed.length > 0
						? `${result.succeeded.length} succeeded, ${result.failed.length} failed.`
						: `${result.succeeded.length} service(s) updated.`
			});
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: `Compose action failed for ${project}`,
				detail: err.message
			});
		} finally {
			this.setBusy(busyKey, false);
		}
	}

	async composeDown(project: string): Promise<void> {
		if (!this.ensureOnline()) return;
		const confirmed = await navStore.confirm({
			title: `Compose Down · ${project}?`,
			message:
				'This stops and removes all containers belonging to this Compose project. Named Volumes are preserved.',
			confirmLabel: 'Compose Down',
			danger: true
		});
		if (!confirmed) return;

		const busyKey = `compose:${project}`;
		this.setBusy(busyKey, true);
		try {
			const deletingIds = this.containers
				.filter((c) => c.composeProject === project)
				.map((c) => c.id);
			const nextFallbackId =
				this.selectedId && deletingIds.includes(this.selectedId)
					? this.pickNextSelectionAfterDelete(deletingIds)
					: this.selectedId;

			if (isTauriRuntime()) {
				await keelClient.composeDown(project, false);
			} else {
				for (const id of deletingIds) {
					delete this.previewDetails[id];
				}
			}

			this.selectedId = nextFallbackId;
			if (!nextFallbackId) {
				this.selectedDetail = null;
			}
			await this.refresh(true);
			navStore.pushToast({
				tone: 'success',
				title: `Compose stack ${project} torn down`,
				detail: `${deletingIds.length} service container(s) removed.`
			});
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: `Compose Down failed for ${project}`,
				detail: err.message
			});
		} finally {
			this.setBusy(busyKey, false);
		}
	}

	openEditRecreateModal(remap: PortRemapHint | null = null): void {
		if (!this.selectedDetail) return;
		this.editRecreateRemap = remap;
		this.editRecreateOpen = true;
	}

	closeEditRecreateModal(): void {
		this.editRecreateOpen = false;
		this.editRecreateRemap = null;
	}

	openNewContainerModal(initialImage = '', initialName = ''): void {
		this.newContainerInitialImage = initialImage;
		this.newContainerInitialName = initialName;
		this.newContainerOpen = true;
	}

	closeNewContainerModal(): void {
		this.newContainerOpen = false;
		this.newContainerInitialImage = '';
		this.newContainerInitialName = '';
	}

	openComposeUpModal(): void {
		this.composeUpOpen = true;
	}

	closeComposeUpModal(): void {
		this.composeUpOpen = false;
	}

	async submitEditRecreate(containerId: string, patch: ContainerEditSpec): Promise<boolean> {
		if (!this.ensureOnline()) return false;
		this.submittingModal = true;
		try {
			let result: RecreateResult;
			if (isTauriRuntime()) {
				result = await keelClient.editRecreateContainer(containerId, patch);
			} else {
				const existing = this.previewDetails[containerId];
				if (!existing) {
					throw new Error('Container not found.');
				}
				const newId = `ctr-${Math.random().toString(36).slice(2, 10)}`;
				const preservedVolumes = existing.mounts
					.filter((m) => m.mountType === 'volume')
					.map((m) => m.source);
				const updatedDetail: ContainerDetail = {
					...structuredClone(existing),
					summary: {
						...existing.summary,
						id: newId,
						name: patch.name?.trim() || existing.summary.name,
						image: patch.image?.trim() || existing.summary.image,
						ports: patch.ports ?? existing.summary.ports,
						state: 'running',
						status: 'Up less than a second (Recreated)'
					},
					command: patch.cmd ?? existing.command,
					env: patch.env ?? existing.env,
					restartPolicy: patch.restartPolicy ?? existing.restartPolicy
				};
				delete this.previewDetails[containerId];
				this.previewDetails[newId] = updatedDetail;
				result = {
					oldContainerId: containerId,
					newContainerId: newId,
					name: updatedDetail.summary.name,
					preservedVolumes,
					reattachedNetworks: updatedDetail.summary.networks
				};
			}

			this.closeEditRecreateModal();
			this.selectedId = result.newContainerId;
			await this.refresh(true);

			// Re-link matching Database Studio & Dev Radar entries in the background
			void dbStore.refreshConnections(false);
			void devRadarStore.scan(true);

			const volumeNote =
				result.preservedVolumes.length > 0
					? ` Preserved ${result.preservedVolumes.length} Named Volume${result.preservedVolumes.length === 1 ? '' : 's'}.`
					: '';
			navStore.pushToast({
				tone: 'success',
				title: `Recreated ${result.name}`,
				detail: `Re-linked Databases & Dev Radar.${volumeNote}`
			});
			return true;
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: 'Edit & Recreate failed',
				detail: err.message
			});
			return false;
		} finally {
			this.submittingModal = false;
		}
	}

	async submitCreateContainer(spec: CreateContainerSpec): Promise<boolean> {
		if (!this.ensureOnline()) return false;
		this.submittingModal = true;
		try {
			let createdId: string;
			if (isTauriRuntime()) {
				createdId = await keelClient.createContainer(spec);
				await keelClient.startContainer(createdId);
			} else {
				createdId = `ctr-${Math.random().toString(36).slice(2, 10)}`;
				const name =
					spec.name?.trim() ||
					spec.image
						.split(':')[0]
						?.split('/')
						.pop()
						?.replace(/[^a-zA-Z0-9_.-]/g, '-') ||
					createdId;
				this.previewDetails[createdId] = {
					summary: {
						id: createdId,
						name,
						image: spec.image,
						state: 'running',
						status: 'Up less than a second',
						composeProject: null,
						composeService: null,
						ports: spec.ports,
						createdAt: Math.floor(Date.now() / 1000),
						cpuPct: 0.4,
						memoryMb: 36,
						networks: spec.networks.length > 0 ? spec.networks : ['bridge']
					},
					command: spec.cmd ?? [],
					restartPolicy: spec.restartPolicy || 'no',
					env: spec.env,
					mounts: spec.mounts,
					labels: spec.labels
				};
			}

			this.closeNewContainerModal();
			this.selectedId = createdId;
			await this.refresh(true);
			void dbStore.refreshConnections(false);
			navStore.pushToast({
				tone: 'success',
				title: `Created & started ${spec.name?.trim() || spec.image}`
			});
			return true;
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to create container',
				detail: err.message
			});
			return false;
		} finally {
			this.submittingModal = false;
		}
	}

	async submitComposeUp(spec: ComposeUpSpec, buildImages: boolean): Promise<boolean> {
		if (!this.ensureOnline()) return false;
		this.submittingModal = true;
		try {
			let result: ComposeActionResult;
			if (isTauriRuntime()) {
				result = await keelClient.composeUp(spec);
			} else {
				const createdIds: string[] = [];
				for (const svc of spec.services) {
					const id = `ctr-${Math.random().toString(36).slice(2, 10)}`;
					const svcName = svc.name?.trim() || `service-${createdIds.length + 1}`;
					this.previewDetails[id] = {
						summary: {
							id,
							name: `${spec.project}-${svcName}`,
							image: svc.image,
							state: 'running',
							status: buildImages ? 'Up less than a second (Built)' : 'Up less than a second',
							composeProject: spec.project,
							composeService: svcName,
							ports: svc.ports,
							createdAt: Math.floor(Date.now() / 1000),
							cpuPct: 0.5,
							memoryMb: 42,
							networks: svc.networks.length > 0 ? svc.networks : [`${spec.project}_default`]
						},
						command: svc.cmd ?? [],
						restartPolicy: svc.restartPolicy || 'unless-stopped',
						env: svc.env,
						mounts: svc.mounts,
						labels: {
							...svc.labels,
							'com.docker.compose.project': spec.project,
							'com.docker.compose.service': svcName,
							...(spec.workingDir ? { 'com.docker.compose.project.working_dir': spec.workingDir } : {})
						}
					};
					createdIds.push(id);
				}
				result = {
					project: spec.project,
					action: buildImages ? 'up --build' : 'up',
					succeeded: createdIds,
					failed: []
				};
			}

			this.closeComposeUpModal();
			if (result.succeeded[0]) {
				this.selectedId = result.succeeded[0];
			}
			await this.refresh(true);
			navStore.pushToast({
				tone: result.failed.length > 0 ? 'warning' : 'success',
				title: `Compose Up · ${spec.project}`,
				detail: `${result.succeeded.length} service(s) started${buildImages ? ' with --build' : ''}.`
			});
			return true;
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: `Compose Up failed for ${spec.project}`,
				detail: err.message
			});
			return false;
		} finally {
			this.submittingModal = false;
		}
	}

	async openInBrowser(url: string): Promise<void> {
		const trimmed = url.trim();
		if (!isSafeHttpUrl(trimmed)) {
			navStore.pushToast({
				tone: 'warning',
				title: 'Blocked unsafe URL',
				detail: 'Only HTTP/HTTPS URLs can be opened in the browser.'
			});
			return;
		}
		try {
			if (isTauriRuntime()) {
				await keelClient.openRadarUrl(trimmed);
			} else if (typeof window !== 'undefined') {
				window.open(trimmed, '_blank', 'noopener,noreferrer');
			}
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'warning',
				title: 'Could not open browser',
				detail: err.message
			});
		}
	}

	resetFilters(): void {
		this.statusFilter = 'all';
		navStore.clearPageFilter('containers');
	}

	async openNetworkInNetworks(networkName: string): Promise<void> {
		const trimmed = networkName.trim();
		if (trimmed) {
			navStore.setPageFilter('networks', trimmed);
		}
		await goto('/networks');
	}

	async openInDatabases(container: ContainerSummary): Promise<void> {
		await dbStore.refreshConnections(false);
		const match = dbStore.connections.find(
			(conn) =>
				conn.containerId === container.id ||
				conn.name.toLowerCase() === container.name.toLowerCase() ||
				container.ports.some((p) => p.hostPort !== null && p.hostPort === conn.port)
		);
		if (match) {
			await dbStore.selectConnection(match.id);
		}
		await goto('/databases');
		if (!match) {
			navStore.pushToast({
				tone: 'info',
				title: `Opened Databases for ${container.name}`,
				detail: 'Select or add the matching connection in Database Studio.'
			});
		}
	}

	async copyDbUrl(container: ContainerSummary, detail: ContainerDetail | null): Promise<void> {
		const info = buildDbConnectionUrl(container, detail, true);
		if (!info) return;
		try {
			if (typeof navigator !== 'undefined' && navigator.clipboard) {
				await navigator.clipboard.writeText(info.url);
			}
			// Never include raw passwords/secrets in toast messages
			navStore.pushToast({
				tone: 'success',
				title: 'Copied connection URL',
				detail: info.displayLabel
			});
		} catch {
			navStore.pushToast({
				tone: 'warning',
				title: 'Clipboard unavailable',
				detail: 'Could not copy connection URL to clipboard.'
			});
		}
	}

	async copyEnvBlock(env: readonly EnvEntry[]): Promise<void> {
		if (env.length === 0) return;
		const payload = env.map((e) => `${e.key}=${e.value}`).join('\n');
		try {
			if (typeof navigator !== 'undefined' && navigator.clipboard) {
				await navigator.clipboard.writeText(payload);
			}
			// Secret-free toast: key count ONLY — NEVER log or display raw secret strings
			navStore.pushToast({
				tone: 'success',
				title: `Copied ${env.length} environment variable${env.length === 1 ? '' : 's'}`,
				detail: 'Clipboard populated securely without exposing secret values.'
			});
		} catch {
			navStore.pushToast({
				tone: 'warning',
				title: 'Clipboard unavailable',
				detail: 'Could not copy environment variables.'
			});
		}
	}
}

export const containersStore = new ContainersStore();
