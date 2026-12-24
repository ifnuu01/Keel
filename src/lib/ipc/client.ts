import { Channel, invoke } from '@tauri-apps/api/core';
import type {
	AppConfig,
	AppInfo,
	AutoMemoryReclaimMode,
	BuildKitCacheEntry,
	BuildRecord,
	BuildStatus,
	BuildStep,
	ComposeStackSummary,
	ContainerDetail,
	ContainerSummary,
	CsvImportRequest,
	CsvPreview,
	DbCellValue,
	DbColumnDef,
	DbConnectionProfile,
	DbCsvExportResult,
	DbEngine,
	DbHealthStatus,
	DbRowPage,
	DbSchemaTable,
	DbTableStructure,
	DdlExecutionResult,
	DevRadarReport,
	DiagnosticCheck,
	DiagnosticFixKind,
	DiagnosticSeverity,
	DiagnosticsReport,
	DockerContextSetupResult,
	DockerDesktopImageItem,
	DockerDesktopImportInventory,
	DockerDesktopImportItemResult,
	DockerDesktopImportProgressEvent,
	DockerDesktopImportRequest,
	DockerDesktopImportSummary,
	DockerDesktopVolumeItem,
	UpdateCheckResult,
	UpdateCheckStatus,
	UpdateInstallResult,
	UpdateInstallStatus,
	UpdateProgressEvent,
	DockerDaemonConfig,
	DockerDaemonConfigUpdate,
	DropDatabaseRequest,
	DropDatabaseResult,
	DropTableRequest,
	EngineMode,
	CreateDatabaseRequest,
	CreateTableRequest,
	EnvEntry,
	ImageSummary,
	ImportProgress,
	ImportResultSummary,
	KeelError,
	MountEntry,
	NetworkSummary,
	PortBinding,
	RadarSource,
	RedisScanPage,
	RedisScanRequest,
	RegistryProfile,
	SaveSqlSnippetInput,
	ScriptProgress,
	ScriptRunRequest,
	ScriptRunSummary,
	SqlExecuteRequest,
	SqlExecuteResponse,
	SqlExplainRequest,
	SqlExplainResponse,
	SqlHistoryEntry,
	SqlImportRequest,
	SqlSnippet,
	SqlTabSession,
	SslMode,
	TelemetrySnapshot,
	TruncateTableRequest,
	EnginePackageVersions,
	VhdxCompactResult,
	VolumeBackup,
	VolumeBackupList,
	VolumeSummary,
	WslConfigUpdate,
	WslRecommendedProfile,
	WslStatus
} from './contracts';

export interface CreateContainerSpec {
	name?: string | null;
	image: string;
	cmd?: string[] | null;
	entrypoint?: string[] | null;
	workingDir?: string | null;
	env: EnvEntry[];
	ports: PortBinding[];
	mounts: MountEntry[];
	restartPolicy?: string | null;
	labels: Record<string, string>;
	networks: string[];
}

export interface ContainerEditSpec {
	name?: string | null;
	image?: string | null;
	cmd?: string[] | null;
	env?: EnvEntry[] | null;
	ports?: PortBinding[] | null;
	restartPolicy?: string | null;
}

export interface RecreateResult {
	oldContainerId: string;
	newContainerId: string;
	name: string;
	preservedVolumes: string[];
	reattachedNetworks: string[];
}

export type ComposeGroupAction =
	| 'startAll'
	| 'stopAll'
	| 'restartAll'
	| 'pauseAll'
	| 'unpauseAll';

export interface ComposeUpSpec {
	project: string;
	workingDir?: string | null;
	services: CreateContainerSpec[];
}

export interface ComposeActionFailure {
	containerId: string;
	containerName: string;
	error: KeelError;
}

export interface ComposeActionResult {
	project: string;
	action: string;
	succeeded: string[];
	failed: ComposeActionFailure[];
}

export interface RegistryAuth {
	username?: string | null;
	password?: string | null;
	serverAddress?: string | null;
	identityToken?: string | null;
	registryToken?: string | null;
}

export interface PullProgressEvent {
	id: string | null;
	status: string;
	progress: string | null;
	current: number | null;
	total: number | null;
}

export interface PullImageResult {
	image: string;
	tag: string;
	digest: string | null;
	eventsReceived: number;
}

export interface PushImageRequest {
	sourceImage: string;
	targetRepository: string;
	targetTag: string;
	registryProfileId?: string | null;
	pushId?: string | null;
}

export interface PushProgressEvent {
	pushId: string;
	id: string | null;
	status: string;
	progress: string | null;
	current: number | null;
	total: number | null;
}

export interface PushImageResult {
	sourceImage: string;
	targetRef: string;
	digest: string | null;
	eventsReceived: number;
}

export interface PruneOptions {
	pruneContainers: boolean;
	pruneImages: boolean;
	pruneAllUnusedImages: boolean;
	pruneVolumes: boolean;
}

export interface BuildDetailsResponse {
	steps: BuildStep[];
	logs: string[];
}

export interface ActiveBuildEntry extends BuildRecord {
	canCancel: boolean;
	stale: boolean;
	recentLogs: string[];
	lastActivityAt: number;
}

export interface PruneSummary {
	containersDeleted: number;
	imagesDeleted: number;
	volumesDeleted: number;
	spaceReclaimedBytes: number;
}

export interface KillRadarProcessRequest {
	pid: number;
	expectedStartTime: number | null;
	expectedExeName: string;
	source: RadarSource;
}

export interface BulkKillFailure {
	pid: number;
	code: string;
	message: string;
}

export interface BulkKillResult {
	killedCount: number;
	skippedChanged: number;
	failures: BulkKillFailure[];
}

export type SortDirection = 'asc' | 'desc';

export interface ManualConnectionInput {
	id?: string | null;
	name: string;
	engine: DbEngine;
	host: string;
	port: number;
	database: string;
	username: string;
	password?: string | null;
	sslMode?: SslMode;
	caCertPath?: string | null;
}

export interface DbRowQueryRequest {
	schema: string;
	table: string;
	whereClause?: string | null;
	sortColumn?: string | null;
	sortDirection?: SortDirection | null;
	limit: number;
	offset: number;
}

export interface DbInsertRowRequest {
	connectionId: string;
	schema: string;
	table: string;
	values: Record<string, DbCellValue>;
}

export interface DbUpdateRowRequest {
	connectionId: string;
	schema: string;
	table: string;
	primaryKeys: Record<string, DbCellValue>;
	updates: Record<string, DbCellValue>;
}

export interface DbDeleteRowRequest {
	connectionId: string;
	schema: string;
	table: string;
	primaryKeys: Record<string, DbCellValue>;
}

export interface DbBulkDeleteRowsRequest {
	connectionId: string;
	schema: string;
	table: string;
	rows: Record<string, DbCellValue>[];
}

export interface DbExportCsvRequest {
	connectionId: string;
	schema: string;
	table: string;
	whereClause?: string | null;
	sortColumn?: string | null;
	sortDirection?: SortDirection | null;
	limit?: number;
}

export interface PrerequisiteIssue {
	code: string;
	title: string;
	description: string;
	fixHint: string;
	fixCommand: string | null;
}

export interface WslPrerequisiteReport {
	wslInstalled: boolean;
	wsl2Ready: boolean;
	virtualizationEnabled: boolean;
	kernelReady: boolean;
	distroExists: boolean;
	distroRunning: boolean;
	issues: PrerequisiteIssue[];
}

export type WslEnableOutcome = 'alreadyEnabled' | 'rebootRequired' | 'userCancelled';

export interface WslEnableResult {
	outcome: WslEnableOutcome;
	message: string;
	onboardingResumePending: boolean;
	prerequisites: WslPrerequisiteReport;
}

export type ProvisionStageStatus = 'running' | 'completed' | 'failed';

export interface ProvisionProgressEvent {
	step: number;
	totalSteps: number;
	stage: string;
	message: string;
	status: ProvisionStageStatus;
	percent: number;
}

export interface ProvisionRequest {
	rootfsPath?: string | null;
	memoryLimitGb: number;
	swapGb?: number;
	autoMemoryReclaim: AutoMemoryReclaimMode;
	sparseVhd: boolean;
	dnsTunneling?: boolean;
	autoProxy?: boolean;
	guiApplications?: boolean;
	enableCliShim: boolean;
	engineMode?: EngineMode;
}

export interface CliShimStatus {
	installed: boolean;
	shimDir: string;
	inUserPath: boolean;
	dockerShimExists: boolean;
	composeShimExists: boolean;
	pipeAlias: string;
	pipeAvailable: boolean;
}

export interface BuildImageSpec {
	tag: string;
	contextPath: string;
	dockerfile?: string | null;
	noCache: boolean;
	buildArgs: Record<string, string>;
}

export interface BuildProgressEvent {
	buildId: string;
	line: string;
	step: BuildStep | null;
	status: BuildStatus;
}

export interface BuildCachePruneResult {
	cachesDeleted: number;
	spaceReclaimedBytes: number;
}

export interface CreateNetworkSpec {
	name: string;
	driver: string;
	subnet?: string | null;
	gateway?: string | null;
	internal: boolean;
	attachable: boolean;
}

export interface NetworkPruneResult {
	networksDeleted: string[];
}

export interface NetworkRemoveFailure {
	networkId: string;
	code: string;
	message: string;
	detail?: string | null;
}

export interface BulkNetworkRemoveResult {
	removedIds: string[];
	failures: NetworkRemoveFailure[];
}

export interface RegistryLoginInput {
	serverAddress: string;
	username: string;
	secret: string;
	label?: string | null;
}

export type LogSeverity = 'info' | 'warn' | 'error';
export type LogStreamKind = 'stdout' | 'stderr' | 'system';

export interface LogLine {
	seq: number;
	timestamp: string | null;
	stream: LogStreamKind;
	severity: LogSeverity;
	message: string;
}

export interface LogBatchEvent {
	sessionId: string;
	containerId: string;
	lines: LogLine[];
	droppedCount: number;
}

export interface LogStreamStatusEvent {
	sessionId: string;
	containerId: string;
	status: 'started' | 'ended' | 'stopped' | 'error' | string;
	message: string | null;
}

export interface StartLogsResponse {
	sessionId: string;
	containerId: string;
}

export interface ExecSessionInfo {
	sessionId: string;
	execId: string;
	containerId: string;
	shell: string;
}

export interface ExecOutputEvent {
	sessionId: string;
	data: string;
}

export interface ExecStatusEvent {
	sessionId: string;
	containerId: string;
	status: 'running' | 'exited' | 'stopped' | 'error' | string;
	message: string | null;
	code: string | null;
}

export const CONTAINER_LOGS_EVENT = 'docker:container-logs';
export const CONTAINER_LOGS_STATUS_EVENT = 'docker:container-logs-status';
export const EXEC_OUTPUT_EVENT = 'docker:exec-output';
export const EXEC_STATUS_EVENT = 'docker:exec-status';
export const ENGINE_STATUS_EVENT = 'engine:status';
export const DOCKER_PUSH_PROGRESS_EVENT = 'docker:push-progress';
export const DB_CONNECTION_EVENT = 'db:connection-event';

export type EngineLifecycleState = 'stopped' | 'running' | 'sleeping' | 'waking';

export interface EngineStatus {
	connected: boolean;
	activePipe: string;
	endpoint: string;
	wslDistro: string | null;
	message: string | null;
	state?: EngineLifecycleState;
	wokenByCli?: boolean;
}

function isTauriRuntime(): boolean {
	return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function mockConnectedEngineStatus(message: string | null = null): EngineStatus {
	return {
		connected: true,
		activePipe: '//./pipe/docker_engine',
		endpoint: '//./pipe/docker_engine',
		wslDistro: null,
		message
	};
}

/**
 * Typed client error wrapping Rust `KeelError { code, message, detail }`.
 */
export class KeelIpcError extends Error {
	public readonly code: string;
	public readonly detail: string | null;

	constructor(err: KeelError) {
		super(err.message);
		this.name = 'KeelIpcError';
		this.code = err.code;
		this.detail = err.detail ?? null;
	}
}

function isKeelErrorShape(value: unknown): value is KeelError {
	if (typeof value !== 'object' || value === null) return false;
	const candidate = value as Record<string, unknown>;
	return typeof candidate.code === 'string' && typeof candidate.message === 'string';
}

export function normalizeKeelError(raw: unknown): KeelIpcError {
	if (raw instanceof KeelIpcError) return raw;
	if (isKeelErrorShape(raw)) return new KeelIpcError(raw);
	if (typeof raw === 'string') {
		try {
			const parsed: unknown = JSON.parse(raw);
			if (isKeelErrorShape(parsed)) return new KeelIpcError(parsed);
		} catch {
			// Plain string error fallback
		}
		return new KeelIpcError({ code: 'IPC_ERROR', message: raw, detail: null });
	}
	if (raw instanceof Error) {
		return new KeelIpcError({ code: 'IPC_ERROR', message: raw.message, detail: null });
	}
	return new KeelIpcError({
		code: 'UNKNOWN_ERROR',
		message: 'An unexpected IPC error occurred.',
		detail: null
	});
}

export async function invokeCommand<T>(
	command: string,
	args?: Record<string, unknown>
): Promise<T> {
	try {
		return await invoke<T>(command, args);
	} catch (err: unknown) {
		throw normalizeKeelError(err);
	}
}

export const keelClient = {
	getAppInfo(): Promise<AppInfo> {
		return invokeCommand<AppInfo>('get_app_info');
	},
	getAppConfig(): Promise<AppConfig> {
		return invokeCommand<AppConfig>('get_app_config');
	},
	updateAppConfig(config: AppConfig): Promise<AppConfig> {
		return invokeCommand<AppConfig>('update_app_config', { config });
	},
	getTelemetrySnapshot(): Promise<TelemetrySnapshot> {
		return invokeCommand<TelemetrySnapshot>('get_telemetry_snapshot');
	},
	async getEngineStatus(): Promise<EngineStatus> {
		if (!isTauriRuntime()) {
			return mockConnectedEngineStatus(null);
		}
		return invokeCommand<EngineStatus>('get_engine_status');
	},
	async startEngine(): Promise<EngineStatus> {
		if (!isTauriRuntime()) {
			return mockConnectedEngineStatus('Connected (mock mode)');
		}
		return invokeCommand<EngineStatus>('start_engine');
	},
	async sleepEngine(): Promise<EngineStatus> {
		if (!isTauriRuntime()) {
			return {
				connected: false,
				activePipe: '//./pipe/keel_docker_engine',
				endpoint: '//./pipe/keel_docker_engine',
				wslDistro: 'keel-wsl',
				message: 'Engine sleeping (mock mode)',
				state: 'sleeping',
				wokenByCli: false
			};
		}
		return invokeCommand<EngineStatus>('sleep_engine');
	},
	async stopEngine(): Promise<EngineStatus> {
		if (!isTauriRuntime()) {
			return {
				connected: false,
				activePipe: '',
				endpoint: '',
				wslDistro: null,
				message: 'Docker Engine stopped (mock mode)',
				state: 'stopped',
				wokenByCli: false
			};
		}
		return invokeCommand<EngineStatus>('stop_engine');
	},
	reconnectEngine(): Promise<TelemetrySnapshot> {
		return invokeCommand<TelemetrySnapshot>('reconnect_engine');
	},
	listContainers(all = true): Promise<ContainerSummary[]> {
		return invokeCommand<ContainerSummary[]>('list_containers', { all });
	},
	inspectContainer(id: string): Promise<ContainerDetail> {
		return invokeCommand<ContainerDetail>('inspect_container', { id });
	},
	createContainer(spec: CreateContainerSpec): Promise<string> {
		return invokeCommand<string>('create_container', { spec });
	},
	startContainer(id: string): Promise<void> {
		return invokeCommand<void>('start_container', { id });
	},
	stopContainer(id: string, timeoutSecs?: number): Promise<void> {
		return invokeCommand<void>('stop_container', { id, timeoutSecs });
	},
	restartContainer(id: string, timeoutSecs?: number): Promise<void> {
		return invokeCommand<void>('restart_container', { id, timeoutSecs });
	},
	pauseContainer(id: string): Promise<void> {
		return invokeCommand<void>('pause_container', { id });
	},
	unpauseContainer(id: string): Promise<void> {
		return invokeCommand<void>('unpause_container', { id });
	},
	renameContainer(id: string, newName: string): Promise<void> {
		return invokeCommand<void>('rename_container', { id, newName });
	},
	removeContainer(id: string, force = false, removeVolumes = false): Promise<void> {
		return invokeCommand<void>('remove_container', { id, force, removeVolumes });
	},
	editRecreateContainer(id: string, patch: ContainerEditSpec): Promise<RecreateResult> {
		return invokeCommand<RecreateResult>('edit_recreate_container', { id, patch });
	},
	listComposeStacks(all = true): Promise<ComposeStackSummary[]> {
		return invokeCommand<ComposeStackSummary[]>('list_compose_stacks', { all });
	},
	composeUp(spec: ComposeUpSpec): Promise<ComposeActionResult> {
		return invokeCommand<ComposeActionResult>('compose_up', { spec });
	},
	composeGroupAction(
		project: string,
		action: ComposeGroupAction
	): Promise<ComposeActionResult> {
		return invokeCommand<ComposeActionResult>('compose_group_action', { project, action });
	},
	composeDown(project: string, removeVolumes = false): Promise<ComposeActionResult> {
		return invokeCommand<ComposeActionResult>('compose_down', { project, removeVolumes });
	},
	listImages(): Promise<ImageSummary[]> {
		return invokeCommand<ImageSummary[]>('list_images');
	},
	pullImage(
		image: string,
		tag?: string,
		auth?: RegistryAuth
	): Promise<PullImageResult> {
		return invokeCommand<PullImageResult>('pull_image', { image, tag, auth });
	},
	tagImage(
		sourceImage: string,
		targetRepository: string,
		targetTag: string
	): Promise<string> {
		return invokeCommand<string>('tag_image', { sourceImage, targetRepository, targetTag });
	},
	pushImage(request: PushImageRequest): Promise<PushImageResult> {
		return invokeCommand<PushImageResult>('push_image', { request });
	},
	cancelImagePush(pushId: string): Promise<boolean> {
		return invokeCommand<boolean>('cancel_image_push', { pushId });
	},
	removeImage(imageId: string, force = false, noprune = false): Promise<string[]> {
		return invokeCommand<string[]>('remove_image', { imageId, force, noprune });
	},
	removeImageTags(tags: string[], noprune = false): Promise<string[]> {
		return invokeCommand<string[]>('remove_image_tags', { tags, noprune });
	},
	getDockerDaemonConfig(): Promise<DockerDaemonConfig> {
		return invokeCommand<DockerDaemonConfig>('get_docker_daemon_config');
	},
	updateDockerDaemonConfig(update: DockerDaemonConfigUpdate): Promise<DockerDaemonConfig> {
		return invokeCommand<DockerDaemonConfig>('update_docker_daemon_config', { update });
	},
	uploadRegistryCaCert(host: string, pemContent: string): Promise<DockerDaemonConfig> {
		return invokeCommand<DockerDaemonConfig>('upload_registry_ca_cert', { host, pemContent });
	},
	deleteRegistryCaCert(host: string): Promise<DockerDaemonConfig> {
		return invokeCommand<DockerDaemonConfig>('delete_registry_ca_cert', { host });
	},
	/** Measuring sizes makes Docker walk every volume, so it is only done when asked for. */
	listVolumes(withSizes = false): Promise<VolumeSummary[]> {
		return invokeCommand<VolumeSummary[]>('list_volumes', { withSizes });
	},
	listVolumeBackups(): Promise<VolumeBackupList> {
		return invokeCommand<VolumeBackupList>('list_volume_backups');
	},
	backupVolume(
		volume: string,
		transferId: string,
		onBytes: (bytes: number) => void
	): Promise<VolumeBackup> {
		return invokeCommand<VolumeBackup>('backup_volume', {
			volume,
			transferId,
			onBytes: new Channel<number>(onBytes)
		});
	},
	restoreVolumeBackup(
		fileName: string,
		volume: string,
		transferId: string,
		onBytes: (bytes: number) => void
	): Promise<void> {
		return invokeCommand<void>('restore_volume_backup', {
			fileName,
			volume,
			transferId,
			onBytes: new Channel<number>(onBytes)
		});
	},
	cancelVolumeTransfer(transferId: string): Promise<boolean> {
		return invokeCommand<boolean>('cancel_volume_transfer', { transferId });
	},
	deleteVolumeBackup(fileName: string): Promise<void> {
		return invokeCommand<void>('delete_volume_backup', { fileName });
	},
	openVolumeBackupFolder(): Promise<void> {
		return invokeCommand<void>('open_volume_backup_folder');
	},
	removeVolume(name: string, force = false): Promise<void> {
		return invokeCommand<void>('remove_volume', { name, force });
	},
	pruneReclaimable(options?: PruneOptions): Promise<PruneSummary> {
		return invokeCommand<PruneSummary>('prune_reclaimable', { options });
	},
	getWslStatus(): Promise<WslStatus> {
		return invokeCommand<WslStatus>('get_wsl_status');
	},
	getWslRecommendedProfile(): Promise<WslRecommendedProfile> {
		return invokeCommand<WslRecommendedProfile>('get_wsl_recommended_profile');
	},
	checkWslPrerequisites(): Promise<WslPrerequisiteReport> {
		return invokeCommand<WslPrerequisiteReport>('check_wsl_prerequisites');
	},
	enableWsl2Elevated(): Promise<WslEnableResult> {
		return invokeCommand<WslEnableResult>('enable_wsl2_elevated');
	},
	updateWslConfig(update: WslConfigUpdate): Promise<WslConfigUpdate> {
		return invokeCommand<WslConfigUpdate>('update_wsl_config', { update });
	},
	provisionKeelWsl(request: ProvisionRequest): Promise<WslStatus> {
		return invokeCommand<WslStatus>('provision_keel_wsl', { request });
	},
	compactKeelVhdx(forceShutdownOtherDistros = false): Promise<VhdxCompactResult> {
		return invokeCommand<VhdxCompactResult>('compact_keel_vhdx', { forceShutdownOtherDistros });
	},
	getEnginePackageVersions(): Promise<EnginePackageVersions> {
		return invokeCommand<EnginePackageVersions>('get_engine_package_versions');
	},
	upgradeEnginePackages(): Promise<EnginePackageVersions> {
		return invokeCommand<EnginePackageVersions>('upgrade_engine_packages');
	},
	getCliShimStatus(): Promise<CliShimStatus> {
		return invokeCommand<CliShimStatus>('get_cli_shim_status');
	},
	setCliShimEnabled(enabled: boolean): Promise<CliShimStatus> {
		return invokeCommand<CliShimStatus>('set_cli_shim_enabled', { enabled });
	},
	async setupDockerContextKeel(activate = true): Promise<DockerContextSetupResult> {
		if (!isTauriRuntime()) {
			return {
				contextName: 'keel',
				host: 'npipe:////./pipe/keel_docker_engine',
				created: true,
				activated: activate,
				message:
					"Created and activated Docker context 'keel' (npipe:////./pipe/keel_docker_engine)."
			};
		}
		return invokeCommand<DockerContextSetupResult>('setup_docker_context_keel', { activate });
	},
	async restartWsl2(forceShutdownOtherDistros = false): Promise<EngineStatus> {
		if (!isTauriRuntime()) {
			return mockConnectedEngineStatus('WSL2 restarted (mock mode)');
		}
		return invokeCommand<EngineStatus>('restart_wsl2', { forceShutdownOtherDistros });
	},
	scanDevRadar(): Promise<DevRadarReport> {
		return invokeCommand<DevRadarReport>('scan_dev_radar');
	},
	killRadarProcess(request: KillRadarProcessRequest): Promise<void> {
		return invokeCommand<void>('kill_radar_process', { request });
	},
	killRadarOrphans(targets: KillRadarProcessRequest[]): Promise<BulkKillResult> {
		return invokeCommand<BulkKillResult>('kill_radar_orphans', { targets });
	},
	stopRadarDockerContainer(containerId: string): Promise<void> {
		return invokeCommand<void>('stop_radar_docker_container', { containerId });
	},
	openRadarUrl(url: string): Promise<void> {
		return invokeCommand<void>('open_radar_url', { url });
	},
	dbListConnections(): Promise<DbConnectionProfile[]> {
		return invokeCommand<DbConnectionProfile[]>('db_list_connections');
	},
	dbSetReadOnly(connectionId: string, readOnly: boolean): Promise<DbConnectionProfile> {
		return invokeCommand<DbConnectionProfile>('db_set_read_only', { connectionId, readOnly });
	},
	dbSaveManualConnection(input: ManualConnectionInput): Promise<DbConnectionProfile> {
		return invokeCommand<DbConnectionProfile>('db_save_manual_connection', { input });
	},
	dbDeleteManualConnection(connectionId: string): Promise<void> {
		return invokeCommand<void>('db_delete_manual_connection', { connectionId });
	},
	dbConnect(connectionId: string): Promise<DbConnectionProfile> {
		return invokeCommand<DbConnectionProfile>('db_connect', { connectionId });
	},
	dbDisconnect(connectionId: string): Promise<void> {
		return invokeCommand<void>('db_disconnect', { connectionId });
	},
	dbSwitchDatabase(connectionId: string, database: string): Promise<DbConnectionProfile> {
		return invokeCommand<DbConnectionProfile>('db_switch_database', { connectionId, database });
	},
	dbStartContainerAndConnect(connectionId: string): Promise<DbConnectionProfile> {
		return invokeCommand<DbConnectionProfile>('db_start_container_and_connect', { connectionId });
	},
	dbCheckHealth(connectionId: string): Promise<DbHealthStatus> {
		return invokeCommand<DbHealthStatus>('db_check_health', { connectionId });
	},
	dbListTables(connectionId: string): Promise<DbSchemaTable[]> {
		return invokeCommand<DbSchemaTable[]>('db_list_tables', { connectionId });
	},
	dbGetTableStructure(
		connectionId: string,
		schema: string,
		table: string
	): Promise<DbColumnDef[]> {
		return invokeCommand<DbColumnDef[]>('db_get_table_structure', {
			connectionId,
			schema,
			table
		});
	},
	async dbInspectTableStructure(
		connectionId: string,
		schema: string,
		table: string
	): Promise<DbTableStructure> {
		if (!isTauriRuntime()) {
			return {
				schema,
				table,
				engine: 'postgres',
				columns: [],
				indexes: [],
				foreignKeys: [],
				constraints: [],
				ddl: `-- Structure unavailable outside Tauri runtime for ${schema}.${table}`,
				truncated: false
			};
		}
		return invokeCommand<DbTableStructure>('db_inspect_table_structure', {
			connectionId,
			schema,
			table
		});
	},
	async dbScanRedisKeys(
		connectionId: string,
		request: RedisScanRequest
	): Promise<RedisScanPage> {
		if (!isTauriRuntime()) {
			return {
				keys: [],
				nextCursor: 0,
				hasMore: false,
				totalDbsize: 0
			};
		}
		return invokeCommand<RedisScanPage>('db_scan_redis_keys', {
			connectionId,
			request
		});
	},
	dbQueryRows(connectionId: string, request: DbRowQueryRequest): Promise<DbRowPage> {
		return invokeCommand<DbRowPage>('db_query_rows', { connectionId, request });
	},
	dbInsertRow(request: DbInsertRowRequest): Promise<number> {
		return invokeCommand<number>('db_insert_row', { request });
	},
	dbUpdateRow(request: DbUpdateRowRequest): Promise<number> {
		return invokeCommand<number>('db_update_row', { request });
	},
	dbDeleteRow(request: DbDeleteRowRequest): Promise<number> {
		return invokeCommand<number>('db_delete_row', { request });
	},
	dbDeleteRowsBulk(request: DbBulkDeleteRowsRequest): Promise<number> {
		return invokeCommand<number>('db_delete_rows_bulk', { request });
	},
	dbExportCsv(request: DbExportCsvRequest): Promise<DbCsvExportResult> {
		return invokeCommand<DbCsvExportResult>('db_export_csv', { request });
	},
	dbCreateTable(request: CreateTableRequest): Promise<DdlExecutionResult> {
		return invokeCommand<DdlExecutionResult>('db_create_table', { request });
	},
	dbTruncateTable(request: TruncateTableRequest): Promise<DdlExecutionResult> {
		return invokeCommand<DdlExecutionResult>('db_truncate_table', { request });
	},
	dbDropTable(request: DropTableRequest): Promise<DdlExecutionResult> {
		return invokeCommand<DdlExecutionResult>('db_drop_table', { request });
	},
	dbCreateDatabase(request: CreateDatabaseRequest): Promise<DdlExecutionResult> {
		return invokeCommand<DdlExecutionResult>('db_create_database', { request });
	},
	dbDropDatabase(request: DropDatabaseRequest): Promise<DropDatabaseResult> {
		return invokeCommand<DropDatabaseResult>('db_drop_database', { request });
	},
	dbSqlExecute(request: SqlExecuteRequest): Promise<SqlExecuteResponse> {
		return invokeCommand<SqlExecuteResponse>('db_sql_execute', { request });
	},
	dbSqlCancel(tabId: string): Promise<boolean> {
		return invokeCommand<boolean>('db_sql_cancel', { tabId });
	},
	dbSqlListDatabases(connectionId: string): Promise<string[]> {
		return invokeCommand<string[]>('db_sql_list_databases', { connectionId });
	},
	dbSqlSetTabDatabase(
		tabId: string,
		connectionId: string,
		dbName: string | null
	): Promise<SqlTabSession> {
		return invokeCommand<SqlTabSession>('db_sql_set_tab_database', {
			tabId,
			connectionId,
			dbName
		});
	},
	dbSqlCloseTab(tabId: string): Promise<void> {
		return invokeCommand<void>('db_sql_close_tab', { tabId });
	},
	async dbSqlListHistory(
		connectionId: string,
		search?: string | null,
		limit?: number
	): Promise<SqlHistoryEntry[]> {
		if (!isTauriRuntime()) {
			return [];
		}
		return invokeCommand<SqlHistoryEntry[]>('db_sql_list_history', {
			connectionId,
			search: search ?? null,
			limit
		});
	},
	async dbSqlDeleteHistoryEntry(connectionId: string, entryId: string): Promise<boolean> {
		if (!isTauriRuntime()) {
			return false;
		}
		return invokeCommand<boolean>('db_sql_delete_history_entry', {
			connectionId,
			entryId
		});
	},
	async dbSqlClearHistory(connectionId?: string | null): Promise<number> {
		if (!isTauriRuntime()) {
			return 0;
		}
		return invokeCommand<number>('db_sql_clear_history', {
			connectionId: connectionId ?? null
		});
	},
	async dbSqlListSnippets(
		connectionId?: string | null,
		search?: string | null
	): Promise<SqlSnippet[]> {
		if (!isTauriRuntime()) {
			return [];
		}
		return invokeCommand<SqlSnippet[]>('db_sql_list_snippets', {
			connectionId: connectionId ?? null,
			search: search ?? null
		});
	},
	async dbSqlSaveSnippet(input: SaveSqlSnippetInput): Promise<SqlSnippet> {
		if (!isTauriRuntime()) {
			const now = Date.now();
			return {
				id: input.id ?? `preview-snip-${now}`,
				name: input.name.trim(),
				sql: input.sql.trim(),
				description: input.description ?? null,
				connectionId: input.connectionId ?? null,
				engine: input.engine ?? null,
				createdAtMs: now,
				updatedAtMs: now
			};
		}
		return invokeCommand<SqlSnippet>('db_sql_save_snippet', { input });
	},
	async dbSqlDeleteSnippet(snippetId: string): Promise<boolean> {
		if (!isTauriRuntime()) {
			return false;
		}
		return invokeCommand<boolean>('db_sql_delete_snippet', { snippetId });
	},
	async dbSqlExplain(request: SqlExplainRequest): Promise<SqlExplainResponse> {
		if (!isTauriRuntime()) {
			return {
				tabId: request.tabId,
				activeDb: request.dbName,
				engine: 'postgres',
				mode: request.mode ?? 'plan',
				explainedSql: `EXPLAIN ${request.sql.trim()}`,
				targetStatement: request.sql.trim(),
				columns: ['QUERY PLAN'],
				rows: [['Seq Scan on table  (cost=0.00..10.00 rows=100 width=32)']],
				planLines: ['Seq Scan on table  (cost=0.00..10.00 rows=100 width=32)'],
				durationMs: 1,
				notice: 'Preview mode (Tauri backend not attached)',
				error: null,
				requiresConfirmation: false,
				destructiveWarning: null
			};
		}
		return invokeCommand<SqlExplainResponse>('db_sql_explain', { request });
	},
	async dbSqlRunScript(
		request: ScriptRunRequest,
		onProgress?: (event: ScriptProgress) => void
	): Promise<ScriptRunSummary> {
		if (!isTauriRuntime()) {
			onProgress?.({ event: 'started', total: 1 });
			onProgress?.({ event: 'finished', statementCount: 1, affectedRows: 0, durationMs: 1 });
			return {
				tabId: request.tabId,
				activeDb: request.dbName,
				statementCount: 1,
				executedStatements: 1,
				affectedRows: 0,
				durationMs: 1,
				rolledBack: false,
				cancelled: false,
				failedStatementIndex: null,
				error: null,
				requiresConfirmation: false,
				destructiveWarning: null
			};
		}
		const channel = new Channel<ScriptProgress>();
		channel.onmessage = (event) => {
			onProgress?.(event);
		};
		return invokeCommand<ScriptRunSummary>('db_sql_run_script', {
			request,
			onProgress: channel
		});
	},
	async dbImportPreviewCsv(filePath: string, maxRows = 5): Promise<CsvPreview> {
		if (!isTauriRuntime()) {
			return {
				headers: ['id', 'name', 'email'],
				previewRows: [
					['1', 'Alice', 'alice@example.com'],
					['2', 'Bob', 'bob@example.com']
				],
				fileSizeBytes: 128
			};
		}
		return invokeCommand<CsvPreview>('db_import_preview_csv', { filePath, maxRows });
	},
	async dbImportCsv(
		request: CsvImportRequest,
		onProgress?: (event: ImportProgress) => void
	): Promise<ImportResultSummary> {
		if (!isTauriRuntime()) {
			onProgress?.({ event: 'started', total: 2 });
			onProgress?.({ event: 'batch', done: 2, total: 2 });
			onProgress?.({ event: 'finished', rowsImported: 2, durationMs: 4 });
			return {
				importId: request.importId,
				rowsImported: 2,
				durationMs: 4,
				rolledBack: false,
				cancelled: false,
				failedRow: null,
				error: null
			};
		}
		const channel = new Channel<ImportProgress>();
		channel.onmessage = (event) => {
			onProgress?.(event);
		};
		return invokeCommand<ImportResultSummary>('db_import_csv', {
			request,
			onProgress: channel
		});
	},
	async dbImportSql(
		request: SqlImportRequest,
		onProgress?: (event: ImportProgress) => void
	): Promise<ImportResultSummary> {
		if (!isTauriRuntime()) {
			onProgress?.({ event: 'started', total: 1 });
			onProgress?.({ event: 'batch', done: 1, total: 1 });
			onProgress?.({ event: 'finished', rowsImported: 1, durationMs: 3 });
			return {
				importId: request.importId,
				rowsImported: 1,
				durationMs: 3,
				rolledBack: false,
				cancelled: false,
				failedRow: null,
				error: null
			};
		}
		const channel = new Channel<ImportProgress>();
		channel.onmessage = (event) => {
			onProgress?.(event);
		};
		return invokeCommand<ImportResultSummary>('db_import_sql', {
			request,
			onProgress: channel
		});
	},
	async dbImportCancel(importId: string): Promise<boolean> {
		if (!isTauriRuntime()) {
			return true;
		}
		return invokeCommand<boolean>('db_import_cancel', { importId });
	},
	listBuilds(): Promise<BuildRecord[]> {
		return invokeCommand<BuildRecord[]>('list_builds');
	},
	listActiveBuilds(): Promise<ActiveBuildEntry[]> {
		return invokeCommand<ActiveBuildEntry[]>('list_active_builds');
	},
	cancelBuild(buildId: string): Promise<boolean> {
		return invokeCommand<boolean>('cancel_build', { buildId });
	},
	getBuildLogs(buildId: string): Promise<string[]> {
		return invokeCommand<string[]>('get_build_logs', { buildId });
	},
	getBuildDetails(buildId: string): Promise<BuildDetailsResponse> {
		return invokeCommand<BuildDetailsResponse>('get_build_details', { buildId });
	},
	deleteBuilds(buildIds: string[]): Promise<number> {
		return invokeCommand<number>('delete_builds', { buildIds });
	},
	startImageBuild(spec: BuildImageSpec): Promise<BuildRecord> {
		return invokeCommand<BuildRecord>('start_image_build', { spec });
	},
	listBuildkitCache(): Promise<BuildKitCacheEntry[]> {
		return invokeCommand<BuildKitCacheEntry[]>('list_buildkit_cache');
	},
	pruneBuildkitCache(all: boolean): Promise<BuildCachePruneResult> {
		return invokeCommand<BuildCachePruneResult>('prune_buildkit_cache', { all });
	},
	listNetworks(): Promise<NetworkSummary[]> {
		return invokeCommand<NetworkSummary[]>('list_networks');
	},
	createNetwork(spec: CreateNetworkSpec): Promise<NetworkSummary> {
		return invokeCommand<NetworkSummary>('create_network', { spec });
	},
	removeNetwork(networkId: string): Promise<void> {
		return invokeCommand<void>('remove_network', { networkId });
	},
	removeNetworksBulk(networkIds: string[]): Promise<BulkNetworkRemoveResult> {
		return invokeCommand<BulkNetworkRemoveResult>('remove_networks_bulk', { networkIds });
	},
	pruneUnusedNetworks(): Promise<NetworkPruneResult> {
		return invokeCommand<NetworkPruneResult>('prune_unused_networks');
	},
	registryListProfiles(): Promise<RegistryProfile[]> {
		return invokeCommand<RegistryProfile[]>('registry_list_profiles');
	},
	registryLogin(input: RegistryLoginInput): Promise<RegistryProfile> {
		return invokeCommand<RegistryProfile>('registry_login', { input });
	},
	registryLogout(profileId: string): Promise<void> {
		return invokeCommand<void>('registry_logout', { profileId });
	},
	startContainerLogs(containerId: string, tail = 500): Promise<StartLogsResponse> {
		return invokeCommand<StartLogsResponse>('start_container_logs', { containerId, tail });
	},
	stopContainerLogs(sessionId: string): Promise<void> {
		return invokeCommand<void>('stop_container_logs', { sessionId });
	},
	getContainerLogsSnapshot(sessionId: string): Promise<LogLine[]> {
		return invokeCommand<LogLine[]>('get_container_logs_snapshot', { sessionId });
	},
	startExecSession(
		containerId: string,
		shell = '/bin/sh',
		cols?: number,
		rows?: number
	): Promise<ExecSessionInfo> {
		return invokeCommand<ExecSessionInfo>('start_exec_session', {
			containerId,
			shell,
			cols,
			rows
		});
	},
	writeExecStdin(sessionId: string, data: string): Promise<void> {
		return invokeCommand<void>('write_exec_stdin', { sessionId, data });
	},
	resizeExecSession(sessionId: string, cols: number, rows: number): Promise<void> {
		return invokeCommand<void>('resize_exec_session', { sessionId, cols, rows });
	},
	stopExecSession(sessionId: string): Promise<void> {
		return invokeCommand<void>('stop_exec_session', { sessionId });
	},
	stopStream(sessionId: string): Promise<void> {
		return invokeCommand<void>('stop_stream', { sessionId });
	},
	async runDiagnostics(): Promise<DiagnosticsReport> {
		if (!isTauriRuntime()) {
			return {
				generatedAtMs: Date.now(),
				passed: true,
				okCount: 9,
				infoCount: 0,
				warnCount: 0,
				failCount: 0,
				checks: [
					{
						id: 'wsl2_installed',
						title: 'WSL2 Platform',
						severity: 'OK',
						summary: 'WSL2 is installed and ready (preview mock)',
						detail: null,
						fixKind: null,
						fixLabel: null,
						fixCommand: null
					}
				]
			};
		}
		return invokeCommand<DiagnosticsReport>('run_diagnostics');
	},
	exportDiagnostics(): Promise<string> {
		return invokeCommand<string>('export_diagnostics');
	},
	async inspectDockerDesktopImport(): Promise<DockerDesktopImportInventory> {
		if (!isTauriRuntime()) {
			return {
				sourceAvailable: false,
				sourceEndpoint: null,
				sourceError: 'Docker Desktop import requires the Tauri desktop runtime',
				keelOnline: true,
				keelFreeBytes: 64 * 1024 * 1024 * 1024,
				images: [],
				volumes: []
			};
		}
		return invokeCommand<DockerDesktopImportInventory>('inspect_docker_desktop_import');
	},
	async startDockerDesktopImport(
		request: DockerDesktopImportRequest
	): Promise<DockerDesktopImportSummary> {
		return invokeCommand<DockerDesktopImportSummary>('start_docker_desktop_import', { request });
	},
	async cancelDockerDesktopImport(importId: string): Promise<boolean> {
		if (!isTauriRuntime()) return true;
		return invokeCommand<boolean>('cancel_docker_desktop_import', { importId });
	},
	async checkForUpdates(force = false): Promise<UpdateCheckResult> {
		if (!isTauriRuntime()) {
			return {
				status: 'upToDate',
				currentVersion: '0.1.6',
				latestVersion: null,
				releaseNotes: null,
				releaseUrl: null,
				publishedAt: null,
				isPortable: false,
				isPrerelease: false,
				message: 'Keel is up to date (preview mock)'
			};
		}
		return invokeCommand<UpdateCheckResult>('check_for_updates', { force });
	},
	async installAvailableUpdate(forceCancelBuilds = false): Promise<UpdateInstallResult> {
		if (!isTauriRuntime()) {
			return {
				status: 'upToDate',
				activeBuilds: 0,
				message: 'Updater requires Tauri desktop runtime'
			};
		}
		return invokeCommand<UpdateInstallResult>('install_available_update', { forceCancelBuilds });
	}
};

export type {
	DiagnosticCheck,
	DiagnosticFixKind,
	DiagnosticSeverity,
	DiagnosticsReport,
	DockerDesktopImageItem,
	DockerDesktopImportInventory,
	DockerDesktopImportItemResult,
	DockerDesktopImportProgressEvent,
	DockerDesktopImportRequest,
	DockerDesktopImportSummary,
	DockerDesktopVolumeItem,
	UpdateCheckResult,
	UpdateCheckStatus,
	UpdateInstallResult,
	UpdateInstallStatus,
	UpdateProgressEvent
};
