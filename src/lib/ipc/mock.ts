import { emit } from '@tauri-apps/api/event';
import { clearMocks, mockIPC, mockWindows } from '@tauri-apps/api/mocks';
import {
	CONTAINER_LOGS_EVENT,
	CONTAINER_LOGS_STATUS_EVENT,
	EXEC_OUTPUT_EVENT,
	EXEC_STATUS_EVENT,
	type BuildImageSpec,
	type ComposeActionResult,
	type ComposeGroupAction,
	type ComposeUpSpec,
	type ContainerEditSpec,
	type CreateContainerSpec,
	type CreateNetworkSpec,
	type DbBulkDeleteRowsRequest,
	type DbDeleteRowRequest,
	type DbExportCsvRequest,
	type DbInsertRowRequest,
	type DbRowQueryRequest,
	type DbUpdateRowRequest,
	type KillRadarProcessRequest,
	type LogLine,
	type ManualConnectionInput,
	type PruneOptions,
	type RecreateResult,
	type RegistryLoginInput
} from './client';
import type {
	VolumeBackup,
	AppConfig,
	BuildRecord,
	ContainerDetail,
	DbCellValue,
	DbConnectionProfile,
	DbTableStructure,
	NetworkSummary,
	RedisScanPage,
	RedisScanRequest,
	SaveSqlSnippetInput,
	SqlExecuteRequest,
	SqlExecuteResponse,
	SqlExplainRequest,
	SqlExplainResponse,
	SqlHistoryEntry,
	SqlSnippet,
	SqlStatementResult,
	WslConfigUpdate
} from './contracts';
import { splitSqlStatementsClient } from '$lib/utils/sql';
import {
	buildComposeStacks,
	createEmptyMockState,
	createOfflineMockState,
	createPopulatedMockState,
	listSchemaTables,
	queryDbRows,
	type MockState
} from './mockFixtures';

export type MockMode = '1' | 'offline' | 'empty';

let activeMode: MockMode | null = null;
let mockState: MockState | null = null;
let telemetryTimer: ReturnType<typeof setInterval> | null = null;
let sessionSeq = 1;
const activeLogSessions = new Map<string, string>();
const activeExecSessions = new Map<string, { containerId: string; shell: string }>();
let mockHistoryByConn = new Map<string, SqlHistoryEntry[]>();
let mockSnippets: SqlSnippet[] = [];

function nextId(prefix: string): string {
	const n = sessionSeq++;
	return `${prefix}-${n}`;
}

export function parseMockMode(raw: string | null | undefined): MockMode | null {
	if (!raw) return null;
	const v = raw.trim().toLowerCase();
	if (v === '1' || v === 'true' || v === 'populated') return '1';
	if (v === 'offline') return 'offline';
	if (v === 'empty') return 'empty';
	return null;
}

function createStateForMode(mode: MockMode): MockState {
	if (mode === 'offline') return createOfflineMockState();
	if (mode === 'empty') return createEmptyMockState();
	return createPopulatedMockState();
}

function safeEmit(event: string, payload: unknown): void {
	try {
		void emit(event, payload);
	} catch {
		// Ignore emit errors if mock was cleared
	}
}

function emitDelta(entityType: string, action: string, entityId: string): void {
	safeEmit('docker:delta-event', {
		entityType,
		action,
		entityId,
		timestamp: Date.now()
	});
}

function findContainer(state: MockState, idOrName: string): ContainerDetail | undefined {
	return state.containers.find(
		(c) => c.summary.id === idOrName || c.summary.name === idOrName
	);
}

function recordMockHistory(req: SqlExecuteRequest, resp: SqlExecuteResponse): void {
	const trimmed = req.sql.trim();
	if (!trimmed || resp.requiresConfirmation) return;
	const entry: SqlHistoryEntry = {
		id: nextId('qh'),
		connectionId: req.connectionId,
		dbName: resp.activeDb,
		sql: trimmed,
		sqlTruncated: false,
		durationMs: resp.durationMs,
		status: resp.error ? 'error' : 'success',
		rowCount: resp.columns.length > 0 ? resp.rows.length : null,
		affectedRows: resp.affectedRows,
		error: resp.error,
		executedAtMs: Date.now()
	};
	const existing = mockHistoryByConn.get(req.connectionId) ?? [];
	mockHistoryByConn.set(req.connectionId, [entry, ...existing].slice(0, 500));
}

function handleSqlExplain(state: MockState, req: SqlExplainRequest): SqlExplainResponse {
	const conn = state.db.connections.find((c) => c.id === req.connectionId);
	const engine = conn?.engine ?? 'postgres';
	const dbName = req.dbName ?? conn?.database ?? null;
	const mode = req.mode ?? 'plan';
	const parts = req.sql
		.split(';')
		.map((s) => s.trim())
		.filter((s) => s.length > 0);
	if (parts.length === 0) {
		throw { code: 'EXPLAIN_EMPTY_SQL', message: 'Write or select a SQL statement to explain.', detail: null };
	}
	const target = parts[parts.length - 1]!;
	const notice =
		parts.length > 1
			? `Multiple statements found (${parts.length}); explaining the last statement only.`
			: null;

	if (engine === 'redis' || engine === 'mongodb') {
		throw {
			code: 'EXPLAIN_UNSUPPORTED_ENGINE',
			message: 'EXPLAIN is only supported for PostgreSQL, MySQL, MariaDB, SQLite, and Turso / libSQL connections.',
			detail: null
		};
	}
	const isSqliteLike = engine === 'sqlite' || engine === 'libsql';
	if (isSqliteLike && mode === 'analyze') {
		throw {
			code: 'EXPLAIN_ANALYZE_UNSUPPORTED',
			message: `${engine === 'libsql' ? 'Turso / libSQL' : 'SQLite'} does not support EXPLAIN ANALYZE; use Explain Plan (EXPLAIN QUERY PLAN) instead.`,
			detail: null
		};
	}

	const explainedSql = isSqliteLike
		? `EXPLAIN QUERY PLAN ${target}`
		: mode === 'analyze'
				? engine === 'mariadb'
					? `ANALYZE ${target}`
					: `EXPLAIN ANALYZE ${target}`
				: `EXPLAIN ${target}`;

	if (
		mode === 'analyze' &&
		!req.confirmedDestructive &&
		/\b(INSERT|UPDATE|DELETE|DROP|TRUNCATE|ALTER|CREATE)\b/i.test(target)
	) {
		return {
			tabId: req.tabId,
			activeDb: dbName,
			engine,
			mode,
			explainedSql,
			targetStatement: target,
			columns: [],
			rows: [],
			planLines: [],
			durationMs: 1,
			notice,
			error: null,
			requiresConfirmation: true,
			destructiveWarning: {
				kind: /\bDROP\b/i.test(target)
					? 'drop'
					: /\bTRUNCATE\b/i.test(target)
						? 'truncate'
						: /\bDELETE\b/i.test(target)
							? 'unfilteredDelete'
							: 'unfilteredUpdate',
				reason: 'EXPLAIN ANALYZE executes this statement and modifies database state.',
				statementPreview: target.slice(0, 120)
			}
		};
	}

	if (isSqliteLike) {
		const rows: DbCellValue[][] = [[2, 0, 0, 'SCAN users']];
		return {
			tabId: req.tabId,
			activeDb: dbName,
			engine,
			mode,
			explainedSql,
			targetStatement: target,
			columns: ['id', 'parent', 'notused', 'detail'],
			rows,
			planLines: ['id: 2 | parent: 0 | notused: 0 | detail: SCAN users'],
			durationMs: 3,
			notice,
			error: null,
			requiresConfirmation: false,
			destructiveWarning: null
		};
	}

	const planLines =
		mode === 'analyze'
			? [
					'Sort  (cost=12.40..12.65 rows=100 width=64) (actual time=0.042..0.045 rows=4 loops=1)',
					'  Sort Key: id',
					'  ->  Seq Scan on public.users  (cost=0.00..10.40 rows=100 width=64) (actual time=0.011..0.014 rows=4 loops=1)',
					'Planning Time: 0.120 ms',
					'Execution Time: 0.088 ms'
				]
			: [
					'Sort  (cost=12.40..12.65 rows=100 width=64)',
					'  Sort Key: id',
					'  ->  Seq Scan on public.users  (cost=0.00..10.40 rows=100 width=64)'
				];

	return {
		tabId: req.tabId,
		activeDb: dbName,
		engine,
		mode,
		explainedSql,
		targetStatement: target,
		columns: ['QUERY PLAN'],
		rows: planLines.map((line) => [line]),
		planLines,
		durationMs: 4,
		notice,
		error: null,
		requiresConfirmation: false,
		destructiveWarning: null
	};
}

function handleSqlExecute(state: MockState, req: SqlExecuteRequest): SqlExecuteResponse {
	const rawSql = req.sql.trim();
	const upper = rawSql.toUpperCase();
	const dbName = req.dbName ?? state.db.connections.find((c) => c.id === req.connectionId)?.database ?? 'acme_dev';

	if (!req.confirmedDestructive) {
		if (/^\s*DROP\b/i.test(rawSql)) {
			return {
				tabId: req.tabId,
				activeDb: dbName,
				switchedDatabase: false,
				columns: [],
				rows: [],
				affectedRows: null,
				durationMs: 1,
				message: null,
				error: null,
				requiresConfirmation: true,
				destructiveWarning: {
					kind: 'drop',
					reason: 'DROP statement permanently removes schema objects.',
					statementPreview: rawSql.slice(0, 120)
				}
			};
		}
		if (/^\s*TRUNCATE\b/i.test(rawSql)) {
			return {
				tabId: req.tabId,
				activeDb: dbName,
				switchedDatabase: false,
				columns: [],
				rows: [],
				affectedRows: null,
				durationMs: 1,
				message: null,
				error: null,
				requiresConfirmation: true,
				destructiveWarning: {
					kind: 'truncate',
					reason: 'TRUNCATE removes all rows in the target table.',
					statementPreview: rawSql.slice(0, 120)
				}
			};
		}
		if (/^\s*DELETE\b/i.test(rawSql) && !/\bWHERE\b/i.test(rawSql)) {
			return {
				tabId: req.tabId,
				activeDb: dbName,
				switchedDatabase: false,
				columns: [],
				rows: [],
				affectedRows: null,
				durationMs: 1,
				message: null,
				error: null,
				requiresConfirmation: true,
				destructiveWarning: {
					kind: 'unfilteredDelete',
					reason: 'DELETE without WHERE will delete every row in the table.',
					statementPreview: rawSql.slice(0, 120)
				}
			};
		}
	}

	const tables = state.db.tablesByConnDb[req.connectionId]?.[dbName] ?? [];
	const stmts = splitSqlStatementsClient(rawSql);
	const results: SqlStatementResult[] = [];
	let resultsTruncated = false;
	let lastColumns: string[] = [];
	let lastRows: DbCellValue[][] = [];
	let lastAffected: number | null = null;
	let lastMessage: string | null = 'Statement executed (mock)';

	stmts.forEach((stmt, idx) => {
		const stmtUpper = stmt.trim().toUpperCase();
		let matchedTable = tables[0];
		for (const t of tables) {
			if (new RegExp(`\\b${t.name}\\b`, 'i').test(stmt)) {
				matchedTable = t;
				break;
			}
		}
		if (stmtUpper.startsWith('SELECT') && matchedTable) {
			const columns = matchedTable.columns.map((c) => c.name);
			const rows: DbCellValue[][] = matchedTable.rows.map((r) =>
				columns.map((col) => r[col] ?? null)
			);
			const msg = `${rows.length} row(s) returned`;
			if (results.length < 10) {
				results.push({
					statementIndex: idx + 1,
					statementPreview: stmt.replace(/\s+/g, ' ').slice(0, 120),
					columns,
					rows,
					truncated: false,
					affectedRows: null,
					durationMs: 6,
					message: msg
				});
			} else {
				resultsTruncated = true;
			}
			lastColumns = columns;
			lastRows = rows;
			lastAffected = rows.length;
			lastMessage = msg;
		} else {
			lastColumns = [];
			lastRows = [];
			lastAffected = 1;
			lastMessage = 'Statement executed (mock)';
		}
	});

	if (results.length > 0 || lastColumns.length > 0) {
		return {
			tabId: req.tabId,
			activeDb: dbName,
			switchedDatabase: false,
			columns: lastColumns,
			rows: lastRows,
			affectedRows: lastAffected,
			durationMs: 6,
			message: lastMessage,
			error: null,
			requiresConfirmation: false,
			destructiveWarning: null,
			results,
			resultsTruncated
		};
	}

	return {
		tabId: req.tabId,
		activeDb: dbName,
		switchedDatabase: false,
		columns: [],
		rows: [],
		affectedRows: 1,
		durationMs: 4,
		message: 'Statement executed (mock)',
		error: null,
		requiresConfirmation: false,
		destructiveWarning: null,
		results: [],
		resultsTruncated: false
	};
}

function handleCommand(cmd: string, args: Record<string, unknown> = {}): unknown {
	const state = mockState;
	if (!state) {
		throw { code: 'MOCK_UNINITIALIZED', message: 'Mock IPC state not initialized' };
	}

	// Ignore internal Tauri window plugin calls
	if (cmd.startsWith('plugin:window|')) {
		return null;
	}

	switch (cmd) {
		case 'get_app_info':
			return state.appInfo;
		case 'get_app_config':
			return state.appConfig;
		case 'update_app_config': {
			state.appConfig = { ...(args.config as AppConfig) };
			return state.appConfig;
		}
		case 'get_telemetry_snapshot':
			return { ...state.telemetry, sampledAt: Date.now() };
		case 'reconnect_engine': {
			state.telemetry = { ...state.telemetry, engineOnline: true, sampledAt: Date.now() };
			return state.telemetry;
		}
		case 'stop_engine': {
			state.telemetry = { ...state.telemetry, engineOnline: false, sampledAt: Date.now() };
			return {
				connected: false,
				activePipe: '',
				endpoint: '',
				wslDistro: null,
				message: 'Docker Engine stopped'
			};
		}

		// Containers
		case 'list_containers': {
			const all = Boolean(args.all ?? true);
			return state.containers
				.map((c) => c.summary)
				.filter((c) => (all ? true : c.state === 'running'));
		}
		case 'inspect_container': {
			const detail = findContainer(state, String(args.id ?? ''));
			if (!detail) {
				throw { code: 'NOT_FOUND', message: `Container ${String(args.id)} not found` };
			}
			return detail;
		}
		case 'create_container': {
			const spec = args.spec as CreateContainerSpec;
			const id = `mock-${Math.random().toString(16).slice(2, 14)}`;
			const detail: ContainerDetail = {
				summary: {
					id,
					name: spec.name || `keel-${id.slice(0, 6)}`,
					image: spec.image,
					state: 'running',
					status: 'Up 1 second',
					composeProject: spec.labels?.['com.docker.compose.project'] ?? null,
					composeService: spec.labels?.['com.docker.compose.service'] ?? null,
					ports: spec.ports ?? [],
					createdAt: Date.now(),
					cpuPct: 0.2,
					memoryMb: 24,
					networks: spec.networks.length ? spec.networks : ['bridge']
				},
				command: spec.cmd ?? [],
				restartPolicy: spec.restartPolicy ?? 'no',
				env: spec.env ?? [],
				mounts: spec.mounts ?? [],
				labels: spec.labels ?? {}
			};
			state.containers.unshift(detail);
			emitDelta('container', 'create', id);
			return id;
		}
		case 'start_container': {
			const c = findContainer(state, String(args.id ?? ''));
			if (c) {
				c.summary.state = 'running';
				c.summary.status = 'Up 1 second';
				c.summary.cpuPct = 0.5;
				c.summary.memoryMb = c.summary.memoryMb ?? 42;
				emitDelta('container', 'start', c.summary.id);
			}
			return null;
		}
		case 'stop_container': {
			const c = findContainer(state, String(args.id ?? ''));
			if (c) {
				c.summary.state = 'exited';
				c.summary.status = 'Exited (0) just now';
				c.summary.cpuPct = null;
				c.summary.memoryMb = null;
				emitDelta('container', 'stop', c.summary.id);
			}
			return null;
		}
		case 'restart_container': {
			const c = findContainer(state, String(args.id ?? ''));
			if (c) {
				c.summary.state = 'running';
				c.summary.status = 'Up 1 second';
				emitDelta('container', 'restart', c.summary.id);
			}
			return null;
		}
		case 'pause_container': {
			const c = findContainer(state, String(args.id ?? ''));
			if (c) {
				c.summary.state = 'paused';
				c.summary.status = 'Paused';
				emitDelta('container', 'pause', c.summary.id);
			}
			return null;
		}
		case 'unpause_container': {
			const c = findContainer(state, String(args.id ?? ''));
			if (c) {
				c.summary.state = 'running';
				c.summary.status = 'Up 3 hours';
				emitDelta('container', 'unpause', c.summary.id);
			}
			return null;
		}
		case 'rename_container': {
			const c = findContainer(state, String(args.id ?? ''));
			if (c) {
				c.summary.name = String(args.newName ?? c.summary.name);
				emitDelta('container', 'rename', c.summary.id);
			}
			return null;
		}
		case 'remove_container': {
			const id = String(args.id ?? '');
			state.containers = state.containers.filter(
				(c) => c.summary.id !== id && c.summary.name !== id
			);
			emitDelta('container', 'destroy', id);
			return null;
		}
		case 'edit_recreate_container': {
			const id = String(args.id ?? '');
			const patch = (args.patch ?? {}) as ContainerEditSpec;
			const c = findContainer(state, id);
			if (c) {
				if (patch.name) c.summary.name = patch.name;
				if (patch.image) c.summary.image = patch.image;
				if (patch.cmd) c.command = patch.cmd;
				if (patch.env) c.env = patch.env;
				if (patch.ports) c.summary.ports = patch.ports;
				if (patch.restartPolicy) c.restartPolicy = patch.restartPolicy;
				emitDelta('container', 'update', c.summary.id);
			}
			const result: RecreateResult = {
				oldContainerId: id,
				newContainerId: c?.summary.id ?? id,
				name: c?.summary.name ?? id,
				preservedVolumes: c?.mounts.map((m) => m.source) ?? [],
				reattachedNetworks: c?.summary.networks ?? []
			};
			return result;
		}

		// Compose
		case 'list_compose_stacks':
			return buildComposeStacks(state.containers);
		case 'compose_up': {
			const spec = args.spec as ComposeUpSpec;
			const succeeded: string[] = [];
			for (const svc of spec.services ?? []) {
				const id = handleCommand('create_container', {
					spec: {
						...svc,
						labels: {
							...(svc.labels ?? {}),
							'com.docker.compose.project': spec.project,
							'com.docker.compose.service': svc.name ?? svc.image
						}
					}
				}) as string;
				succeeded.push(id);
			}
			const res: ComposeActionResult = {
				project: spec.project,
				action: 'up',
				succeeded,
				failed: []
			};
			return res;
		}
		case 'compose_group_action': {
			const project = String(args.project ?? '');
			const action = args.action as ComposeGroupAction;
			const matching = state.containers.filter((c) => c.summary.composeProject === project);
			const succeeded: string[] = [];
			for (const c of matching) {
				if (action === 'startAll' || action === 'unpauseAll') {
					c.summary.state = 'running';
					c.summary.status = 'Up 1 minute';
				} else if (action === 'stopAll') {
					c.summary.state = 'exited';
					c.summary.status = 'Exited (0) just now';
				} else if (action === 'pauseAll') {
					c.summary.state = 'paused';
					c.summary.status = 'Paused';
				} else if (action === 'restartAll') {
					c.summary.state = 'running';
					c.summary.status = 'Up 1 second';
				}
				succeeded.push(c.summary.id);
			}
			emitDelta('compose', action, project);
			return { project, action, succeeded, failed: [] } satisfies ComposeActionResult;
		}
		case 'compose_down': {
			const project = String(args.project ?? '');
			const removed = state.containers
				.filter((c) => c.summary.composeProject === project)
				.map((c) => c.summary.id);
			state.containers = state.containers.filter((c) => c.summary.composeProject !== project);
			emitDelta('compose', 'down', project);
			return { project, action: 'down', succeeded: removed, failed: [] } satisfies ComposeActionResult;
		}

		// Images & Volumes
		case 'list_images':
			return state.images;
		case 'pull_image': {
			const image = String(args.image ?? 'alpine');
			const tag = String(args.tag ?? 'latest');
			const fullTag = `${image}:${tag}`;
			if (!state.images.some((i) => i.repoTags.includes(fullTag))) {
				state.images.unshift({
					id: `sha256:${Math.random().toString(16).slice(2, 14)}`,
					repoTags: [fullTag],
					sizeBytes: 64 * 1024 * 1024,
					createdAt: Date.now(),
					inUse: false,
					dangling: false
				});
			}
			return { image, tag, digest: 'sha256:mockdigest', eventsReceived: 3 };
		}
		case 'remove_image': {
			const imageId = String(args.imageId ?? '');
			state.images = state.images.filter((i) => i.id !== imageId);
			return [imageId];
		}
		case 'list_volumes':
			return state.volumes;
		case 'list_volume_backups':
			return { folder: 'C:\\Users\\you\\Keel Backups', backups: state.volumeBackups };
		case 'backup_volume': {
			const volumeName = String(args.volume);
			const createdAt = Math.floor(Date.now() / 1000);
			const backup: VolumeBackup = {
				fileName: `${volumeName}_${createdAt}.tar.gz`,
				volumeName,
				createdAt,
				sizeBytes: 12 * 1024 * 1024
			};
			state.volumeBackups = [backup, ...state.volumeBackups];
			return backup;
		}
		case 'restore_volume_backup': {
			const name = String(args.volume);
			if (state.volumes.some((v) => v.name === name)) {
				throw {
					code: 'VOLUME_EXISTS',
					message: `Volume '${name}' already exists`,
					detail: 'Keel never overwrites a volume.'
				};
			}
			state.volumes = [
				...state.volumes,
				{
					name,
					driver: 'local',
					mountpoint: `/var/lib/docker/volumes/${name}/_data`,
					sizeBytes: null,
					inUse: false,
					createdAt: new Date().toISOString()
				}
			];
			return null;
		}
		case 'cancel_volume_transfer':
			return true;
		case 'delete_volume_backup':
			state.volumeBackups = state.volumeBackups.filter((b) => b.fileName !== args.fileName);
			return null;
		case 'open_volume_backup_folder':
			return null;
		case 'export_diagnostics':
			return 'C:\\Users\\you\\Downloads\\keel-diagnostics.txt';
		case 'remove_volume': {
			const name = String(args.name ?? '');
			state.volumes = state.volumes.filter((v) => v.name !== name);
			return null;
		}
		case 'prune_reclaimable': {
			const opts = (args.options ?? {}) as Partial<PruneOptions>;
			let imagesDeleted = 0;
			let volumesDeleted = 0;
			let containersDeleted = 0;
			if (opts.pruneContainers) {
				const before = state.containers.length;
				state.containers = state.containers.filter((c) => c.summary.state !== 'exited');
				containersDeleted = before - state.containers.length;
			}
			if (opts.pruneImages || opts.pruneAllUnusedImages) {
				const before = state.images.length;
				state.images = state.images.filter((i) => i.inUse || (!opts.pruneAllUnusedImages && !i.dangling));
				imagesDeleted = before - state.images.length;
			}
			if (opts.pruneVolumes) {
				const before = state.volumes.length;
				state.volumes = state.volumes.filter((v) => v.inUse);
				volumesDeleted = before - state.volumes.length;
			}
			return {
				containersDeleted,
				imagesDeleted,
				volumesDeleted,
				spaceReclaimedBytes: (imagesDeleted * 250 + volumesDeleted * 300) * 1024 * 1024
			};
		}

		// WSL & Settings
		case 'get_wsl_status':
			return state.wslStatus;
		case 'get_wsl_recommended_profile':
			return (
				state.wslStatus.recommended ?? {
					hostRamGb: 16,
					availableDiskGb: 120,
					memoryLimitGb: 4,
					swapGb: 4,
					autoMemoryReclaim: 'gradual',
					guiApplications: false,
					memoryOptionsGb: [2, 4, 6, 8],
					rationale:
						'Detected 16 GB host RAM: 4 GB WSL2 RAM, 4 GB swap, headless mode (WSLg off).'
				}
			);
		case 'check_wsl_prerequisites':
			return state.wslPrereqs;
		case 'enable_wsl2_elevated':
			state.wslPrereqs = {
				...state.wslPrereqs,
				wslInstalled: true,
				wsl2Ready: true,
				virtualizationEnabled: true,
				kernelReady: true,
				issues: []
			};
			state.appConfig.onboardingResumePending = false;
			return {
				outcome: 'alreadyEnabled',
				message: 'WSL2 prerequisites are already enabled and ready on this machine.',
				onboardingResumePending: false,
				prerequisites: state.wslPrereqs
			};
		case 'update_wsl_config': {
			const upd = args.update as WslConfigUpdate;
			state.wslStatus.memoryLimitGb = upd.memoryLimitGb;
			state.wslStatus.swapGb = upd.swapGb;
			state.wslStatus.autoMemoryReclaim = upd.autoMemoryReclaim;
			state.wslStatus.sparseVhd = upd.sparseVhd;
			state.wslStatus.dnsTunneling = upd.dnsTunneling;
			state.wslStatus.autoProxy = upd.autoProxy;
			state.wslStatus.guiApplications = upd.guiApplications;
			return upd;
		}
		case 'setup_docker_context_keel': {
			const activate = args.activate !== false;
			return {
				contextName: 'keel',
				host: 'npipe:////./pipe/keel_docker_engine',
				created: true,
				activated: activate,
				message:
					"Created and activated Docker context 'keel' (npipe:////./pipe/keel_docker_engine)."
			};
		}
		case 'restart_wsl2':
			return {
				connected: true,
				activePipe: '//./pipe/keel_docker_engine',
				endpoint: '//./pipe/keel_docker_engine',
				wslDistro: 'keel-wsl',
				message: 'WSL2 restarted cleanly'
			};
		case 'provision_keel_wsl': {
			const req = (args.request ?? {}) as {
				memoryLimitGb?: number;
				swapGb?: number;
				autoMemoryReclaim?: 'disabled' | 'gradual' | 'dropcache';
				sparseVhd?: boolean;
				guiApplications?: boolean;
				enableCliShim?: boolean;
				engineMode?: 'keel-isolated' | 'auto';
			};
			state.wslStatus = {
				...state.wslStatus,
				distroExists: true,
				distroRunning: true,
				distroName: 'keel-wsl',
				memoryLimitGb: req.memoryLimitGb ?? state.wslStatus.memoryLimitGb,
				swapGb: req.swapGb ?? state.wslStatus.swapGb,
				autoMemoryReclaim: req.autoMemoryReclaim ?? state.wslStatus.autoMemoryReclaim,
				sparseVhd: req.sparseVhd ?? state.wslStatus.sparseVhd,
				guiApplications: req.guiApplications ?? false,
				cliShimInstalled: req.enableCliShim ?? state.wslStatus.cliShimInstalled
			};
			state.appConfig.onboardingResumePending = false;
			state.appConfig.wslMemoryGb = state.wslStatus.memoryLimitGb;
			state.appConfig.cliShimEnabled = state.wslStatus.cliShimInstalled;
			if (req.engineMode) {
				state.appConfig.engineMode = req.engineMode;
			}
			return state.wslStatus;
		}
		case 'compact_keel_vhdx':
			return {
				beforeBytes: state.wslStatus.vhdxSizeBytes ?? 12_800_000_000,
				afterBytes: 11_900_000_000,
				reclaimedBytes: 900_000_000,
				durationMs: 1420
			};
		case 'get_engine_package_versions':
			return { ...state.enginePackages };
		case 'upgrade_engine_packages':
			state.enginePackages = {
				alpine: '3.22.8',
				docker: '28.3.3-r7',
				containerd: '2.1.5-r5',
				runc: '1.3.7-r0',
				updateAvailable: false
			};
			return { ...state.enginePackages };
		case 'get_cli_shim_status':
			return state.cliShim;
		case 'set_cli_shim_enabled': {
			const enabled = Boolean(args.enabled);
			state.cliShim.installed = enabled;
			state.appConfig.cliShimEnabled = enabled;
			return state.cliShim;
		}

		// Dev Radar
		case 'scan_dev_radar':
			return { ...state.radar, scannedAt: Date.now() };
		case 'kill_radar_process': {
			const req = args.request as KillRadarProcessRequest;
			state.radar.ports = state.radar.ports.filter((p) => p.pid !== req.pid);
			state.radar.services = state.radar.services.filter((s) => s.pid !== req.pid);
			state.radar.mcpProcesses = state.radar.mcpProcesses.filter((m) => m.pid !== req.pid);
			return null;
		}
		case 'kill_radar_orphans': {
			const targets = (args.targets ?? []) as KillRadarProcessRequest[];
			const pids = new Set(targets.map((t) => t.pid));
			state.radar.mcpProcesses = state.radar.mcpProcesses.filter((m) => !pids.has(m.pid));
			state.radar.orphanCount = state.radar.mcpProcesses.filter((m) => m.orphaned).length;
			return { killedCount: targets.length, skippedChanged: 0, failures: [] };
		}
		case 'stop_radar_docker_container': {
			const id = String(args.containerId ?? '');
			handleCommand('stop_container', { id });
			return null;
		}
		case 'open_radar_url':
			return null;

		// Databases & SQL Console
		case 'db_list_connections':
			return state.db.connections;
		case 'db_set_read_only': {
			const idx = state.db.connections.findIndex((c) => c.id === args.connectionId);
			const current = state.db.connections[idx];
			if (!current) throw { code: 'DB_NOT_FOUND', message: 'Connection not found' };
			const updated = { ...current, readOnly: args.readOnly === true };
			state.db.connections[idx] = updated;
			return updated;
		}
		case 'db_save_manual_connection': {
			const input = args.input as ManualConnectionInput;
			const existingIdx = input.id
				? state.db.connections.findIndex((c) => c.id === input.id)
				: -1;
			const existing = existingIdx >= 0 ? state.db.connections[existingIdx] : undefined;
			const hasPassword =
				typeof input.password === 'string'
					? input.password.length > 0
					: (existing?.hasPassword ?? false);
			const profile: DbConnectionProfile = {
				id: input.id ?? nextId('manual-db'),
				name: input.name,
				engine: input.engine,
				source: 'manual',
				host: input.host,
				port: input.port,
				database: input.database,
				username: input.username,
				containerId: null,
				containerRunning: true,
				hasPassword,
				sslMode: input.engine === 'sqlite' ? 'disable' : (input.sslMode ?? 'prefer'),
				caCertPath: input.engine === 'sqlite' ? null : (input.caCertPath ?? null),
				readOnly: existing?.readOnly ?? false
			};
			if (existingIdx >= 0) {
				state.db.connections[existingIdx] = profile;
			} else {
				state.db.connections.push(profile);
			}
			return profile;
		}
		case 'db_check_health': {
			const cid = String(args.connectionId ?? '');
			const conn = state.db.connections.find((c) => c.id === cid);
			if (!conn) throw { code: 'DB_NOT_FOUND', message: `Connection ${cid} not found` };
			return {
				connectionId: cid,
				healthy: true,
				reconnected: false,
				code: 'DB_HEALTHY',
				message: 'Database connection is healthy.'
			};
		}
		case 'db_delete_manual_connection': {
			const cid = String(args.connectionId ?? '');
			state.db.connections = state.db.connections.filter((c) => c.id !== cid);
			return null;
		}
		case 'db_connect':
		case 'db_start_container_and_connect': {
			const cid = String(args.connectionId ?? '');
			const conn = state.db.connections.find((c) => c.id === cid);
			if (!conn) throw { code: 'NOT_FOUND', message: `Connection ${cid} not found` };
			conn.containerRunning = true;
			return conn;
		}
		case 'db_disconnect':
			return null;
		case 'db_switch_database': {
			const cid = String(args.connectionId ?? '');
			const dbName = String(args.database ?? '');
			const conn = state.db.connections.find((c) => c.id === cid);
			if (!conn) throw { code: 'NOT_FOUND', message: `Connection ${cid} not found` };
			conn.database = dbName;
			return conn;
		}
		case 'db_list_tables':
			return listSchemaTables(state, String(args.connectionId ?? ''));
		case 'db_get_table_structure': {
			const page = queryDbRows(
				state,
				String(args.connectionId ?? ''),
				String(args.schema ?? ''),
				String(args.table ?? '')
			);
			return page.columns;
		}
		case 'db_inspect_table_structure': {
			const cid = String(args.connectionId ?? '');
			const schema = String(args.schema ?? '');
			const table = String(args.table ?? '');
			const conn = state.db.connections.find((c) => c.id === cid);
			const page = queryDbRows(state, cid, schema, table);
			const pkCols = page.columns.filter((c) => c.isPrimaryKey).map((c) => c.name);
			const colLines = page.columns.map(
				(c) =>
					`    "${c.name}" ${c.dataType}${c.nullable ? '' : ' NOT NULL'}${c.defaultValue ? ` DEFAULT ${c.defaultValue}` : ''}`
			);
			if (pkCols.length > 0) {
				colLines.push(`    PRIMARY KEY (${pkCols.map((c) => `"${c}"`).join(', ')})`);
			}
			const ddl = `CREATE TABLE "${schema}"."${table}" (\n${colLines.join(',\n')}\n);`;
			const structure: DbTableStructure = {
				schema,
				table,
				engine: conn?.engine ?? 'postgres',
				columns: page.columns,
				indexes:
					pkCols.length > 0
						? [
								{
									name: `${table}_pkey`,
									columns: pkCols,
									isUnique: true,
									isPrimary: true,
									method: 'btree',
									predicate: null,
									definition: null
								}
							]
						: [],
				foreignKeys: [],
				constraints:
					pkCols.length > 0
						? [
								{
									name: `${table}_pkey`,
									kind: { kind: 'primaryKey' },
									columns: pkCols,
									expression: null
								}
							]
						: [],
				ddl,
				truncated: false
			};
			return structure;
		}
		case 'db_scan_redis_keys': {
			const _req = args.request as RedisScanRequest | undefined;
			const emptyPage: RedisScanPage = {
				keys: [],
				nextCursor: 0,
				hasMore: false,
				totalDbsize: 0
			};
			return emptyPage;
		}
		case 'db_query_rows': {
			const req = args.request as DbRowQueryRequest;
			return queryDbRows(
				state,
				String(args.connectionId ?? ''),
				req.schema,
				req.table,
				req.limit,
				req.offset
			);
		}
		case 'db_insert_row': {
			const req = args.request as DbInsertRowRequest;
			const dbs = state.db.tablesByConnDb[req.connectionId] ?? {};
			for (const tables of Object.values(dbs)) {
				const t = tables.find((item) => item.name === req.table);
				if (t) {
					t.rows.push({ ...req.values });
					return 1;
				}
			}
			return 0;
		}
		case 'db_update_row': {
			const _req = args.request as DbUpdateRowRequest;
			return 1;
		}
		case 'db_delete_row': {
			const req = args.request as DbDeleteRowRequest;
			const dbs = state.db.tablesByConnDb[req.connectionId] ?? {};
			for (const tables of Object.values(dbs)) {
				const t = tables.find((item) => item.name === req.table && item.schema === req.schema);
				if (t) {
					const before = t.rows.length;
					t.rows = t.rows.filter(
						(r) => !Object.entries(req.primaryKeys).every(([k, v]) => r[k] === v)
					);
					return before - t.rows.length;
				}
			}
			return 1;
		}
		case 'db_delete_rows_bulk': {
			const req = args.request as DbBulkDeleteRowsRequest;
			if (req.rows.length > 500) {
				throw {
					code: 'DB_BULK_LIMIT_EXCEEDED',
					message: 'Cannot delete more than 500 rows in a single bulk operation.'
				};
			}
			if (req.rows.length === 0) return 0;
			const dbs = state.db.tablesByConnDb[req.connectionId] ?? {};
			for (const tables of Object.values(dbs)) {
				const t = tables.find((item) => item.name === req.table && item.schema === req.schema);
				if (t) {
					if (!t.hasPrimaryKey) {
						throw {
							code: 'DB_NO_PRIMARY_KEY',
							message: 'Table has no primary key; bulk row deletion is disabled.'
						};
					}
					const before = t.rows.length;
					t.rows = t.rows.filter(
						(r) =>
							!req.rows.some((pks) =>
								Object.entries(pks).every(([k, v]) => r[k] === v)
							)
					);
					return before - t.rows.length;
				}
			}
			return req.rows.length;
		}
		case 'db_export_csv': {
			const req = args.request as DbExportCsvRequest;
			const page = queryDbRows(state, req.connectionId, req.schema, req.table, req.limit ?? 100, 0);
			const header = page.columns.map((c) => c.name).join(',');
			const body = page.rows.map((r) => page.columns.map((c) => JSON.stringify(r[c.name] ?? '')).join(','));
			return [header, ...body].join('\n');
		}
		case 'db_sql_execute': {
			const req = args.request as SqlExecuteRequest;
			const resp = handleSqlExecute(state, req);
			recordMockHistory(req, resp);
			return resp;
		}
		case 'db_sql_list_history': {
			const cid = String(args.connectionId ?? '');
			const search = String(args.search ?? '').trim().toLowerCase();
			const limit = typeof args.limit === 'number' ? args.limit : 200;
			const list = mockHistoryByConn.get(cid) ?? [];
			const filtered = search
				? list.filter(
						(e) =>
							e.sql.toLowerCase().includes(search) ||
							(e.dbName?.toLowerCase().includes(search) ?? false)
					)
				: list;
			return filtered.slice(0, limit);
		}
		case 'db_sql_delete_history_entry': {
			const cid = String(args.connectionId ?? '');
			const entryId = String(args.entryId ?? '');
			const list = mockHistoryByConn.get(cid) ?? [];
			const next = list.filter((e) => e.id !== entryId);
			mockHistoryByConn.set(cid, next);
			return next.length !== list.length;
		}
		case 'db_sql_clear_history': {
			const cid = args.connectionId as string | null | undefined;
			if (cid) {
				const count = mockHistoryByConn.get(cid)?.length ?? 0;
				mockHistoryByConn.delete(cid);
				return count;
			}
			let total = 0;
			for (const arr of mockHistoryByConn.values()) total += arr.length;
			mockHistoryByConn.clear();
			return total;
		}
		case 'db_sql_list_snippets': {
			const cid = args.connectionId as string | null | undefined;
			const search = String(args.search ?? '').trim().toLowerCase();
			return mockSnippets.filter((s) => {
				if (cid && s.connectionId && s.connectionId !== cid) return false;
				if (!search) return true;
				return (
					s.name.toLowerCase().includes(search) ||
					s.sql.toLowerCase().includes(search) ||
					(s.description?.toLowerCase().includes(search) ?? false)
				);
			});
		}
		case 'db_sql_save_snippet': {
			const input = args.input as SaveSqlSnippetInput;
			const now = Date.now();
			const id = input.id?.trim() || nextId('snip');
			const existingIdx = mockSnippets.findIndex((s) => s.id === id);
			const saved: SqlSnippet = {
				id,
				name: input.name.trim(),
				sql: input.sql.trim(),
				description: input.description?.trim() || null,
				connectionId: input.connectionId ?? null,
				engine: input.engine ?? null,
				createdAtMs: existingIdx >= 0 ? mockSnippets[existingIdx]!.createdAtMs : now,
				updatedAtMs: now
			};
			if (existingIdx >= 0) {
				mockSnippets = mockSnippets.map((s) => (s.id === id ? saved : s));
			} else {
				mockSnippets = [saved, ...mockSnippets];
			}
			return saved;
		}
		case 'db_sql_delete_snippet': {
			const sid = String(args.snippetId ?? '');
			const before = mockSnippets.length;
			mockSnippets = mockSnippets.filter((s) => s.id !== sid);
			return mockSnippets.length !== before;
		}
		case 'db_sql_explain':
			return handleSqlExplain(state, args.request as SqlExplainRequest);
		case 'db_sql_list_databases':
			return state.db.databasesByConn[String(args.connectionId ?? '')] ?? ['main'];
		case 'db_sql_set_tab_database':
			return {
				tabId: String(args.tabId ?? 'q1'),
				connId: String(args.connectionId ?? 'pg-local'),
				dbName: (args.dbName as string | null) ?? null
			};
		case 'db_sql_close_tab':
			return null;

		// Builds & Networks & Registry
		case 'list_builds':
			return state.builds;
		case 'get_build_logs':
			return state.buildLogs[String(args.buildId ?? '')] ?? [];
		case 'start_image_build': {
			const spec = args.spec as BuildImageSpec;
			const build: BuildRecord = {
				id: nextId('bld'),
				tag: spec.tag,
				contextPath: spec.contextPath,
				dockerfile: spec.dockerfile ?? 'Dockerfile',
				status: 'succeeded',
				startedAt: Date.now(),
				durationMs: 3200,
				steps: [
					{ index: 1, command: 'FROM node:22-alpine', cached: !spec.noCache, durationMs: 200, status: 'succeeded' },
					{ index: 2, command: 'COPY . .', cached: false, durationMs: 1200, status: 'succeeded' },
					{ index: 3, command: 'exporting to image', cached: false, durationMs: 1800, status: 'succeeded' }
				],
				errorMessage: null
			};
			state.builds.unshift(build);
			state.buildLogs[build.id] = ['#1 Building ' + spec.tag, '#2 Done in 3.2s'];
			return build;
		}
		case 'list_buildkit_cache':
			return state.buildkitCache;
		case 'prune_buildkit_cache': {
			const all = Boolean(args.all);
			const before = state.buildkitCache.length;
			state.buildkitCache = state.buildkitCache.filter((c) => (all ? false : c.inUse));
			return { cachesDeleted: before - state.buildkitCache.length, spaceReclaimedBytes: 940 * 1024 * 1024 };
		}
		case 'list_networks':
			return state.networks;
		case 'create_network': {
			const spec = args.spec as CreateNetworkSpec;
			const net: NetworkSummary = {
				id: nextId('net'),
				name: spec.name,
				driver: spec.driver,
				scope: 'local',
				subnet: spec.subnet ?? '172.24.0.0/16',
				gateway: spec.gateway ?? '172.24.0.1',
				isBuiltIn: false,
				endpoints: []
			};
			state.networks.push(net);
			return net;
		}
		case 'remove_network': {
			const nid = String(args.networkId ?? '');
			state.networks = state.networks.filter((n) => n.id !== nid);
			return null;
		}
		case 'remove_networks_bulk': {
			const ids = (args.networkIds ?? []) as string[];
			const idSet = new Set(ids);
			state.networks = state.networks.filter((n) => n.isBuiltIn || !idSet.has(n.id));
			return { removedIds: ids, failures: [] };
		}
		case 'prune_unused_networks': {
			const removed = state.networks.filter((n) => !n.isBuiltIn && n.endpoints.length === 0).map((n) => n.name);
			state.networks = state.networks.filter((n) => n.isBuiltIn || n.endpoints.length > 0);
			return { networksDeleted: removed };
		}
		case 'registry_list_profiles':
			return state.registries;
		case 'registry_login': {
			const input = args.input as RegistryLoginInput;
			const profile = {
				id: nextId('reg'),
				serverAddress: input.serverAddress,
				username: input.username,
				label: input.label ?? input.serverAddress,
				hasStoredSecret: true
			};
			state.registries.push(profile);
			return profile;
		}
		case 'registry_logout': {
			const pid = String(args.profileId ?? '');
			state.registries = state.registries.filter((r) => r.id !== pid);
			return null;
		}

		// Container Logs
		case 'start_container_logs': {
			const containerId = String(args.containerId ?? '');
			const sessionId = nextId('log-sess');
			activeLogSessions.set(sessionId, containerId);
			const lines = state.logsByContainer[containerId] ?? [
				{
					seq: 1,
					timestamp: '2026-12-03T08:00:00.000Z',
					stream: 'stdout',
					severity: 'info',
					message: `[${containerId.slice(0, 8)}] Container started (mock stream)`
				}
			];
			setTimeout(() => {
				safeEmit(CONTAINER_LOGS_STATUS_EVENT, {
					sessionId,
					containerId,
					status: 'started',
					message: null
				});
				safeEmit(CONTAINER_LOGS_EVENT, {
					sessionId,
					containerId,
					lines,
					droppedCount: 0
				});
			}, 25);
			return { sessionId, containerId };
		}
		case 'stop_container_logs':
		case 'stop_stream': {
			activeLogSessions.delete(String(args.sessionId ?? ''));
			return null;
		}
		case 'get_container_logs_snapshot': {
			const sessionId = String(args.sessionId ?? '');
			const cid = activeLogSessions.get(sessionId) ?? '';
			return state.logsByContainer[cid] ?? [];
		}

		// Exec Terminal
		case 'start_exec_session': {
			const containerId = String(args.containerId ?? '');
			const shell = String(args.shell ?? '/bin/sh');
			const sessionId = nextId('exec-sess');
			const execId = nextId('exec');
			activeExecSessions.set(sessionId, { containerId, shell });
			const c = findContainer(state, containerId);
			const cname = c?.summary.name ?? containerId.slice(0, 8);
			setTimeout(() => {
				safeEmit(EXEC_STATUS_EVENT, {
					sessionId,
					containerId,
					status: 'running',
					message: null,
					code: null
				});
				safeEmit(EXEC_OUTPUT_EVENT, {
					sessionId,
					data: `Connected to ${cname} (${shell})\r\nroot@${cname}:/# `
				});
			}, 30);
			return { sessionId, execId, containerId, shell };
		}
		case 'write_exec_stdin': {
			const sessionId = String(args.sessionId ?? '');
			const data = String(args.data ?? '');
			const sess = activeExecSessions.get(sessionId);
			const c = sess ? findContainer(state, sess.containerId) : undefined;
			const cname = c?.summary.name ?? 'container';
			if (data.includes('\r') || data.includes('\n')) {
				safeEmit(EXEC_OUTPUT_EVENT, {
					sessionId,
					data: `\r\nroot@${cname}:/# `
				});
			} else {
				safeEmit(EXEC_OUTPUT_EVENT, { sessionId, data });
			}
			return null;
		}
		case 'resize_exec_session':
			return null;
		case 'stop_exec_session': {
			activeExecSessions.delete(String(args.sessionId ?? ''));
			return null;
		}

		default:
			throw { code: 'UNKNOWN_COMMAND', message: `Unhandled mock command: ${cmd}` };
	}
}

export function installMockIpc(mode: MockMode): void {
	if (activeMode === mode && mockState) return;

	if (telemetryTimer) {
		clearInterval(telemetryTimer);
		telemetryTimer = null;
	}
	clearMocks();

	activeMode = mode;
	mockState = createStateForMode(mode);
	mockHistoryByConn = new Map<string, SqlHistoryEntry[]>();
	mockSnippets =
		mode === '1'
			? [
					{
						id: 'snip-demo-1',
						name: 'Recent Users',
						sql: 'SELECT id, email, plan, created_at FROM public.users ORDER BY id DESC LIMIT 20;',
						description: 'List latest user accounts',
						connectionId: null,
						engine: 'postgres',
						createdAtMs: Date.now() - 60_000,
						updatedAtMs: Date.now() - 60_000
					}
				]
			: [];

	mockWindows('main');
	mockIPC((cmd, payload) => handleCommand(cmd, payload as Record<string, unknown>), {
		shouldMockEvents: true
	});

	telemetryTimer = setInterval(() => {
		if (!mockState) return;
		mockState.telemetry.sampledAt = Date.now();
		safeEmit('telemetry:snapshot', { ...mockState.telemetry });
	}, 5000);
}

export function clearMockIpc(): void {
	if (telemetryTimer) {
		clearInterval(telemetryTimer);
		telemetryTimer = null;
	}
	activeMode = null;
	mockState = null;
	activeLogSessions.clear();
	activeExecSessions.clear();
	mockHistoryByConn.clear();
	mockSnippets = [];
	clearMocks();
}

export async function maybeInstallMockIpc(queryMockParam?: string | null): Promise<MockMode | null> {
	if (typeof window === 'undefined') return null;

	const param =
		queryMockParam !== undefined
			? queryMockParam
			: new URLSearchParams(window.location.search).get('mock');

	if (param === '0' || param === 'off') {
		clearMockIpc();
		return null;
	}

	const parsed = parseMockMode(param);
	if (parsed) {
		installMockIpc(parsed);
		return parsed;
	}

	// If VITE_KEEL_MOCK=1 was set at build time and we're not inside real Tauri WebView
	if (import.meta.env.VITE_KEEL_MOCK === '1' && !('__TAURI_INTERNALS__' in window)) {
		installMockIpc('1');
		return '1';
	}

	return activeMode;
}
