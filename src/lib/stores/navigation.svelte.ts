export type RouteId =
	| 'containers'
	| 'images'
	| 'volumes'
	| 'builds'
	| 'networks'
	| 'dev-radar'
	| 'databases'
	| 'settings';

export type RouteGroup = 'engine' | 'devtools' | 'footer';

export interface NavRouteMeta {
	id: RouteId;
	href: string;
	label: string;
	description: string;
	group: RouteGroup;
	filterable: boolean;
	keywords: string[];
}

export const NAV_ROUTES: readonly NavRouteMeta[] = [
	{
		id: 'containers',
		href: '/containers',
		label: 'Containers',
		description: 'Manage Docker containers and Compose stacks.',
		group: 'engine',
		filterable: true,
		keywords: ['docker', 'compose', 'stacks', 'running', 'services']
	},
	{
		id: 'images',
		href: '/images',
		label: 'Images',
		description: 'Inspect local container images and reclaim dangling layers.',
		group: 'engine',
		filterable: true,
		keywords: ['pull', 'tags', 'layers', 'dangling', 'prune']
	},
	{
		id: 'volumes',
		href: '/volumes',
		label: 'Volumes',
		description: 'Manage persistent Docker volumes and mountpoints.',
		group: 'engine',
		filterable: true,
		keywords: ['storage', 'disk', 'mounts', 'persistent']
	},
	{
		id: 'builds',
		href: '/builds',
		label: 'Builds',
		description: 'Review BuildKit history, cached steps, and build cache.',
		group: 'engine',
		filterable: true,
		keywords: ['buildkit', 'dockerfile', 'cache', 'history']
	},
	{
		id: 'networks',
		href: '/networks',
		label: 'Networks',
		description: 'Inspect bridge topologies, subnets, and attached endpoints.',
		group: 'engine',
		filterable: true,
		keywords: ['bridge', 'subnet', 'gateway', 'dns', 'topology']
	},
	{
		id: 'dev-radar',
		href: '/dev-radar',
		label: 'Dev Radar',
		description: 'Scan host, WSL2, and Docker ports, dev services, and AI/MCP processes.',
		group: 'devtools',
		filterable: true,
		keywords: ['ports', 'conflicts', 'mcp', 'orphans', 'localhost', 'scanner']
	},
	{
		id: 'databases',
		href: '/databases',
		label: 'Databases',
		description: 'Browse tables and run SQL queries against local database instances.',
		group: 'devtools',
		filterable: false,
		keywords: ['sql', 'postgres', 'mysql', 'redis', 'sqlite', 'tables']
	},
	{
		id: 'settings',
		href: '/settings',
		label: 'Settings',
		description: 'Configure appearance, startup, WSL2 resources, and container registries.',
		group: 'footer',
		filterable: false,
		keywords: ['theme', 'wsl2', 'vhdx', 'registry', 'preferences', 'tray']
	}
] as const;

export function getRouteMeta(id: RouteId): NavRouteMeta {
	const found = NAV_ROUTES.find((r) => r.id === id);
	return found ?? NAV_ROUTES[0]!;
}

export function resolveRouteId(pathname: string): RouteId {
	const normalized = pathname.replace(/\/+$/, '') || '/';
	if (normalized === '/' || normalized === '/containers') return 'containers';
	const match = NAV_ROUTES.find((r) => normalized === r.href || normalized.startsWith(`${r.href}/`));
	return match?.id ?? 'containers';
}

// ============================================================================
// Overlay Escape Priority Stack
// ConfirmDialog (40) > Logs/Exec Modal (30) > Form Modal (20) > Ctrl+K Palette (10)
// ============================================================================

export const OVERLAY_PRIORITY = {
	CMDK: 10,
	POPOVER: 15,
	FORM_MODAL: 20,
	LOGS_EXEC_MODAL: 30,
	CONFIRM_DIALOG: 40
} as const;

export interface OverlayEntry {
	id: string;
	priority: number;
	close: () => void;
}

// ============================================================================
// Command Palette Searchable Resources
// ============================================================================

export type CommandResourceGroup = 'container' | 'network' | 'port' | 'database';

export interface CommandResource {
	id: string;
	group: CommandResourceGroup;
	title: string;
	subtitle: string;
	route: RouteId;
	badge?: string;
	keywords?: string[];
	onSelect?: () => void;
}

// ============================================================================
// Toast & Confirm Types
// ============================================================================

export type ToastTone = 'info' | 'success' | 'warning' | 'danger';

export interface ToastItem {
	id: string;
	tone: ToastTone;
	title: string;
	detail?: string;
	durationMs: number;
}

export interface ConfirmOptions {
	title: string;
	message: string;
	confirmLabel?: string;
	cancelLabel?: string;
	danger?: boolean;
}

export interface PendingContainerAction {
	type: 'inspect' | 'edit-recreate';
	containerId: string;
	containerName?: string;
	remapFromPort?: number;
	remapToPort?: number;
}

export interface PendingRunImage {
	image: string;
	suggestedName: string;
}

interface ActiveConfirm extends ConfirmOptions {
	resolve: (accepted: boolean) => void;
}

const SIDEBAR_STORAGE_KEY = 'keel.sidebar.collapsed';
const MAX_VISIBLE_TOASTS = 3;

function createEmptyFilters(): Record<RouteId, string> {
	return {
		containers: '',
		images: '',
		volumes: '',
		builds: '',
		networks: '',
		'dev-radar': '',
		databases: '',
		settings: ''
	};
}

class NavigationStore {
	sidebarCollapsed = $state<boolean>(false);
	cmdkOpen = $state<boolean>(false);
	pageFilters = $state<Record<RouteId, string>>(createEmptyFilters());
	toasts = $state<ToastItem[]>([]);
	activeConfirm = $state<ActiveConfirm | null>(null);
	pendingContainerAction = $state<PendingContainerAction | null>(null);
	pendingRunImage = $state<PendingRunImage | null>(null);

	private resourceBuckets = $state<Record<string, CommandResource[]>>({});
	private overlays: OverlayEntry[] = [];
	private toastTimers = new Map<string, ReturnType<typeof setTimeout>>();
	private toastSeq = 0;

	allResources = $derived<CommandResource[]>(Object.values(this.resourceBuckets).flat());

	initSidebar(): void {
		if (typeof window === 'undefined') return;
		try {
			this.sidebarCollapsed = window.localStorage.getItem(SIDEBAR_STORAGE_KEY) === '1';
		} catch {
			this.sidebarCollapsed = false;
		}
	}

	setSidebarCollapsed(collapsed: boolean): void {
		this.sidebarCollapsed = collapsed;
		if (typeof window !== 'undefined') {
			try {
				window.localStorage.setItem(SIDEBAR_STORAGE_KEY, collapsed ? '1' : '0');
			} catch {
				// Ignore storage errors
			}
		}
	}

	toggleSidebar(): void {
		this.setSidebarCollapsed(!this.sidebarCollapsed);
	}

	openCmdk(): void {
		this.cmdkOpen = true;
	}

	closeCmdk(): void {
		this.cmdkOpen = false;
	}

	toggleCmdk(): void {
		this.cmdkOpen = !this.cmdkOpen;
	}

	getPageFilter(routeId: RouteId): string {
		return this.pageFilters[routeId] ?? '';
	}

	setPageFilter(routeId: RouteId, query: string): void {
		this.pageFilters = {
			...this.pageFilters,
			[routeId]: query.trim()
		};
	}

	clearPageFilter(routeId: RouteId): void {
		if (!this.pageFilters[routeId]) return;
		this.pageFilters = {
			...this.pageFilters,
			[routeId]: ''
		};
	}

	registerResources(bucketKey: string, items: CommandResource[]): void {
		this.resourceBuckets = {
			...this.resourceBuckets,
			[bucketKey]: items
		};
	}

	unregisterResources(bucketKey: string): void {
		const next = { ...this.resourceBuckets };
		delete next[bucketKey];
		this.resourceBuckets = next;
	}

	registerOverlay(id: string, priority: number, close: () => void): () => void {
		this.overlays = [...this.overlays.filter((item) => item.id !== id), { id, priority, close }];
		return () => {
			this.unregisterOverlay(id);
		};
	}

	unregisterOverlay(id: string): void {
		this.overlays = this.overlays.filter((item) => item.id !== id);
	}

	handleEscape(): boolean {
		if (this.overlays.length === 0) return false;
		let top: OverlayEntry | undefined;
		for (const entry of this.overlays) {
			if (!top || entry.priority >= top.priority) {
				top = entry;
			}
		}
		if (!top) return false;
		top.close();
		return true;
	}

	pushToast(input: {
		title: string;
		detail?: string;
		tone?: ToastTone;
		durationMs?: number;
	}): string {
		this.toastSeq += 1;
		const id = `toast-${this.toastSeq}`;
		const durationMs = input.durationMs ?? 3600;
		const item: ToastItem = {
			id,
			tone: input.tone ?? 'info',
			title: input.title,
			detail: input.detail,
			durationMs
		};

		const next = [...this.toasts, item];
		if (next.length > MAX_VISIBLE_TOASTS) {
			const dropped = next.slice(0, next.length - MAX_VISIBLE_TOASTS);
			for (const old of dropped) {
				const existingTimer = this.toastTimers.get(old.id);
				if (existingTimer) {
					clearTimeout(existingTimer);
					this.toastTimers.delete(old.id);
				}
			}
			this.toasts = next.slice(next.length - MAX_VISIBLE_TOASTS);
		} else {
			this.toasts = next;
		}

		if (durationMs > 0) {
			const timer = setTimeout(() => {
				this.dismissToast(id);
			}, durationMs);
			this.toastTimers.set(id, timer);
		}

		return id;
	}

	dismissToast(id: string): void {
		const timer = this.toastTimers.get(id);
		if (timer) {
			clearTimeout(timer);
			this.toastTimers.delete(id);
		}
		this.toasts = this.toasts.filter((t) => t.id !== id);
	}

	confirm(options: ConfirmOptions): Promise<boolean> {
		if (this.activeConfirm) {
			this.activeConfirm.resolve(false);
		}
		return new Promise<boolean>((resolve) => {
			this.activeConfirm = {
				...options,
				resolve
			};
		});
	}

	resolveConfirm(accepted: boolean): void {
		const current = this.activeConfirm;
		if (!current) return;
		this.activeConfirm = null;
		current.resolve(accepted);
	}

	requestContainerAction(action: PendingContainerAction): void {
		this.pendingContainerAction = action;
	}

	consumeContainerAction(): PendingContainerAction | null {
		const current = this.pendingContainerAction;
		this.pendingContainerAction = null;
		return current;
	}

	requestRunImage(image: string, suggestedName: string): void {
		this.pendingRunImage = { image, suggestedName };
	}

	consumeRunImage(): PendingRunImage | null {
		const current = this.pendingRunImage;
		this.pendingRunImage = null;
		return current;
	}
}

export const navStore = new NavigationStore();
