/**
 * Shared IPC DTO & Error contracts for Keel.
 * Mirrors `src-tauri/src/contracts.rs` (camelCase JSON serialization).
 * Downstream Wave 2+ modules MUST import types from this module.
 */

// ============================================================================
// Core Error, App Info & Configuration
// ============================================================================

export interface KeelError {
	code: string;
	message: string;
	detail?: string | null;
}

export type ThemePreference = 'light' | 'dark' | 'system';

export type EngineMode = 'keel-isolated' | 'auto';

export type TrayCloseBehavior = 'hide-window' | 'destroy-webview';

export type AutoMemoryReclaimMode = 'disabled' | 'gradual' | 'dropcache';

export interface AppInfo {
	name: string;
	version: string;
	dataDir: string;
	wslDistro: string;
}

export interface AppConfig {
	theme: ThemePreference;
	minimizeToTray: boolean;
	trayCloseBehavior?: TrayCloseBehavior;
	launchAtLogin: boolean;
	cliShimEnabled: boolean;
	wslMemoryGb: number;
	engineMode: EngineMode;
	idleSleepMinutes?: number | null;
	onboardingResumePending?: boolean;
	autoCheckUpdates?: boolean;
	includePrereleases?: boolean;
	lastUpdateCheckEpochMs?: number | null;
}

// ============================================================================
// Docker Entities (Containers, Compose, Images, Volumes, Builds, Networks, Registry)
// ============================================================================

export type ContainerState =
	| 'running'
	| 'paused'
	| 'restarting'
	| 'exited'
	| 'created'
	| 'dead'
	| 'unknown';

export interface PortBinding {
	hostIp: string;
	hostPort: number | null;
	containerPort: number;
	protocol: string;
}

export type MountKind = 'bind' | 'volume' | 'tmpfs';

export interface MountEntry {
	mountType: MountKind;
	source: string;
	destination: string;
	readOnly: boolean;
	isWindowsNtfsPath: boolean;
}

export interface EnvEntry {
	key: string;
	value: string;
	isSecret: boolean;
}

export interface ContainerSummary {
	id: string;
	name: string;
	image: string;
	state: ContainerState;
	status: string;
	composeProject: string | null;
	composeService: string | null;
	ports: PortBinding[];
	createdAt: number;
	cpuPct: number | null;
	memoryMb: number | null;
	networks: string[];
}

export interface ContainerDetail {
	summary: ContainerSummary;
	command: string[];
	restartPolicy: string;
	env: EnvEntry[];
	mounts: MountEntry[];
	labels: Record<string, string>;
}

export interface ComposeStackSummary {
	project: string;
	workingDir: string | null;
	totalServices: number;
	runningServices: number;
	containers: ContainerSummary[];
}

export interface ImageSummary {
	id: string;
	repoTags: string[];
	sizeBytes: number;
	createdAt: number;
	inUse: boolean;
	dangling: boolean;
}

export interface VolumeSummary {
	name: string;
	driver: string;
	mountpoint: string;
	sizeBytes: number | null;
	inUse: boolean;
	createdAt: string | null;
	/** Names of the containers that mount it, running or not. */
	usedBy?: string[];
}

export interface VolumeBackup {
	fileName: string;
	volumeName: string;
	/** Unix seconds. */
	createdAt: number;
	sizeBytes: number;
}

export interface VolumeBackupList {
	folder: string;
	backups: VolumeBackup[];
}

export type BuildStatus = 'running' | 'succeeded' | 'failed' | 'cancelled';

export interface BuildStep {
	index: number;
	command: string;
	cached: boolean;
	durationMs: number;
	status: BuildStatus;
}

export interface BuildRecord {
	id: string;
	tag: string;
	contextPath: string;
	dockerfile: string;
	status: BuildStatus;
	startedAt: number;
	durationMs: number;
	steps: BuildStep[];
	errorMessage: string | null;
	source?: 'ui' | 'cli';
	cachedSteps?: number | null;
	totalSteps?: number | null;
}

export interface BuildKitCacheEntry {
	id: string;
	cacheType: string;
	description: string;
	sizeBytes: number;
	inUse: boolean;
	lastUsedAt: string | null;
}

export interface NetworkEndpoint {
	containerId: string;
	containerName: string;
	ipv4Address: string;
}

export interface NetworkSummary {
	id: string;
	name: string;
	driver: string;
	scope: string;
	subnet: string | null;
	gateway: string | null;
	isBuiltIn: boolean;
	endpoints: NetworkEndpoint[];
}

export interface RegistryProfile {
	id: string;
	serverAddress: string;
	username: string;
	label: string;
	hasStoredSecret: boolean;
}

export interface DockerDeltaEvent {
	entityType: string;
	action: string;
	entityId: string;
	timestamp: number;
}

/** Sent after the event stream (re)connects: anything may have changed while nobody listened. */
export function isEngineResync(event: DockerDeltaEvent): boolean {
	return event.entityType === 'daemon' && event.action === 'keel_resync';
}

// ============================================================================
// Telemetry Snapshot
// ============================================================================

/** Live use of one running container; a value is null until it has been measured. */
export interface ContainerUsage {
	id: string;
	cpuPct: number | null;
	memoryMb: number | null;
	memoryLimitMb: number | null;
}

export interface TelemetrySnapshot {
	engineOnline: boolean;
	keelRamMb: number;
	wslUsedMb: number;
	wslLimitMb: number;
	cpuPct: number;
	diskUsedGb: number;
	reclaimableMb: number;
	activeAlerts: number;
	sampledAt: number;
	runningContainers?: number;
	totalContainers?: number;
	activeEndpoint?: string | null;
	wslDistro?: string | null;
	containersRamMb?: number;
	containerUsage?: ContainerUsage[];
}

// ============================================================================
// WSL2 Provisioning, Config & VHDX Hygiene
// ============================================================================

export interface WslRecommendedProfile {
	hostRamGb: number;
	availableDiskGb: number | null;
	memoryLimitGb: number;
	swapGb: number;
	autoMemoryReclaim: AutoMemoryReclaimMode;
	guiApplications: boolean;
	memoryOptionsGb: number[];
	rationale: string;
}

export interface WslStatus {
	wslInstalled: boolean;
	distroExists: boolean;
	distroRunning: boolean;
	distroName: string;
	vhdxPath: string | null;
	vhdxSizeBytes: number | null;
	memoryLimitGb: number;
	swapGb: number;
	autoMemoryReclaim: AutoMemoryReclaimMode;
	sparseVhd: boolean;
	dnsTunneling: boolean;
	autoProxy: boolean;
	guiApplications: boolean;
	cliShimInstalled: boolean;
	wslconfigExists?: boolean;
	recommended?: WslRecommendedProfile | null;
}

export interface WslConfigUpdate {
	memoryLimitGb: number;
	swapGb: number;
	autoMemoryReclaim: AutoMemoryReclaimMode;
	sparseVhd: boolean;
	dnsTunneling: boolean;
	autoProxy: boolean;
	guiApplications: boolean;
}

export interface DockerContextSetupResult {
	contextName: string;
	host: string;
	created: boolean;
	activated: boolean;
	message: string;
}

export interface VhdxCompactResult {
	beforeBytes: number;
	afterBytes: number;
	reclaimedBytes: number;
	durationMs: number;
}

export interface EnginePackageVersions {
	alpine: string;
	docker: string;
	containerd: string;
	runc: string;
	updateAvailable: boolean;
}

export interface DockerDaemonConfig {
	insecureRegistries: string[];
	registryMirrors: string[];
	customCaHosts: string[];
	buildkitGcEnabled: boolean;
	buildkitGcKeepStorageGb?: number | null;
}

export interface DockerDaemonConfigUpdate {
	insecureRegistries: string[];
	registryMirrors: string[];
	restartDaemon: boolean;
	buildkitGcEnabled?: boolean;
	buildkitGcKeepStorageGb?: number | null;
}

// ============================================================================
// Dev Radar (Host / WSL2 / Docker Ports, Services & AI/MCP Orphans)
// ============================================================================

export type RadarSource = 'host' | 'wsl2' | 'docker';

export interface RadarPortEntry {
	pid: number;
	processName: string;
	source: RadarSource;
	localAddress: string;
	localPort: number;
	protocol: string;
	command: string;
	isWebService: boolean;
	isProtected: boolean;
	conflict: boolean;
	containerId: string | null;
	processStartTime: number | null;
}

export interface RadarServiceEntry {
	pid: number;
	name: string;
	framework: string;
	port: number;
	memoryMb: number;
	url: string;
	source: RadarSource;
	processStartTime: number | null;
}

export interface RadarMcpProcess {
	pid: number;
	ppid: number;
	name: string;
	command: string;
	memoryMb: number;
	orphaned: boolean;
	processStartTime: number | null;
}

export interface DevRadarReport {
	scannedAt: number;
	wslOnline: boolean;
	ports: RadarPortEntry[];
	services: RadarServiceEntry[];
	mcpProcesses: RadarMcpProcess[];
	conflictCount: number;
	orphanCount: number;
	orphanRamMb: number;
}

// ============================================================================
// Database Studio Schemas
// ============================================================================

export type DbEngine = 'postgres' | 'mysql' | 'mariadb' | 'redis' | 'sqlite' | 'libsql' | 'mongodb';
export type DbConnectionSource = 'docker' | 'manual';
export type SslMode = 'disable' | 'prefer' | 'require' | 'verify-ca' | 'verify-full';

export interface DbConnectionProfile {
	id: string;
	name: string;
	engine: DbEngine;
	source: DbConnectionSource;
	host: string;
	port: number;
	database: string;
	username: string;
	containerId: string | null;
	containerRunning: boolean;
	hasPassword: boolean;
	sslMode: SslMode;
	caCertPath: string | null;
	readOnly?: boolean;
}

export interface DbHealthStatus {
	connectionId: string;
	healthy: boolean;
	reconnected: boolean;
	code: string;
	message: string;
}

export interface DbSchemaTable {
	schema: string;
	name: string;
	rowEstimate: number | null;
	hasPrimaryKey: boolean;
}

export interface DbColumnDef {
	name: string;
	dataType: string;
	nullable: boolean;
	isPrimaryKey: boolean;
	defaultValue: string | null;
}

export type DbCellValue = string | number | boolean | null;

export interface DbRowPage {
	schema: string;
	table: string;
	columns: DbColumnDef[];
	rows: Record<string, DbCellValue>[];
	totalCount: number;
	limit: number;
	offset: number;
	hasPrimaryKey: boolean;
}

export interface SqlQueryResult {
	columns: string[];
	rows: DbCellValue[][];
	affectedRows: number | null;
	durationMs: number;
	error: string | null;
}

export interface SqlTabSession {
	tabId: string;
	connId: string;
	dbName: string | null;
}

export type DestructiveSqlKind = 'drop' | 'truncate' | 'unfilteredDelete' | 'unfilteredUpdate';

export interface DestructiveSqlWarning {
	kind: DestructiveSqlKind;
	reason: string;
	statementPreview: string;
}

export type TxMode = 'auto' | 'transaction';

export interface DbCsvExportResult {
	csv: string;
	exportedRows: number;
	totalRows: number;
	truncated: boolean;
}

export interface SqlExecuteRequest {
	tabId: string;
	connectionId: string;
	dbName: string | null;
	sql: string;
	confirmedDestructive: boolean;
	rowLimit?: number;
	txMode?: TxMode;
	timeoutSecs?: number;
}

export interface SqlStatementResult {
	statementIndex: number;
	statementPreview: string;
	columns: string[];
	rows: DbCellValue[][];
	truncated: boolean;
	affectedRows: number | null;
	durationMs: number;
	message: string | null;
}

export interface SqlExecuteResponse {
	tabId: string;
	activeDb: string | null;
	switchedDatabase: boolean;
	columns: string[];
	rows: DbCellValue[][];
	truncated?: boolean;
	rowLimit?: number;
	affectedRows: number | null;
	durationMs: number;
	message: string | null;
	error: string | null;
	requiresConfirmation: boolean;
	destructiveWarning: DestructiveSqlWarning | null;
	results?: SqlStatementResult[];
	resultsTruncated?: boolean;
}

// ============================================================================
// Batched SQL Script Runner & Bulk CSV/SQL Import (TKT-KEEL-43)
// ============================================================================

export type ScriptCommitMode =
	| { mode: 'atomic' }
	| { mode: 'commitEvery'; statements: number };

export type ScriptProgress =
	| { event: 'started'; total: number }
	| { event: 'batch'; done: number; total: number; affectedRows: number }
	| { event: 'finished'; statementCount: number; affectedRows: number; durationMs: number }
	| {
			event: 'failed';
			done: number;
			total: number;
			failedStatementIndex: number | null;
			error: string;
			rolledBack: boolean;
	  };

export interface ScriptRunRequest {
	tabId: string;
	connectionId: string;
	dbName: string | null;
	sql: string;
	confirmedDestructive: boolean;
	commitMode?: ScriptCommitMode;
	batchSize?: number;
	batchTimeoutSecs?: number;
}

export interface ScriptRunSummary {
	tabId: string;
	activeDb: string | null;
	statementCount: number;
	executedStatements: number;
	affectedRows: number;
	durationMs: number;
	rolledBack: boolean;
	cancelled: boolean;
	failedStatementIndex: number | null;
	error: string | null;
	requiresConfirmation: boolean;
	destructiveWarning: DestructiveSqlWarning | null;
}

export type ImportCommitMode =
	| { mode: 'atomic' }
	| { mode: 'commitEvery'; rows: number };

export type ImportProgress =
	| { event: 'started'; total: number }
	| { event: 'batch'; done: number; total: number }
	| { event: 'finished'; rowsImported: number; durationMs: number }
	| {
			event: 'failed';
			done: number;
			total: number;
			failedRow: number | null;
			error: string;
			rolledBack: boolean;
	  };

export interface CsvColumnMapping {
	csvIndex: number;
	columnName: string;
}

export interface CsvPreview {
	headers: string[];
	previewRows: string[][];
	fileSizeBytes: number;
}

export interface CsvImportRequest {
	importId: string;
	connectionId: string;
	dbName: string | null;
	schema: string;
	table: string;
	filePath: string;
	mappings: CsvColumnMapping[];
	hasHeader?: boolean;
	emptyAsNull?: boolean;
	commitMode?: ImportCommitMode;
	batchSize?: number;
	batchTimeoutSecs?: number;
}

export interface SqlImportRequest {
	importId: string;
	connectionId: string;
	dbName: string | null;
	filePath: string;
	commitMode?: ImportCommitMode;
	batchSize?: number;
	batchTimeoutSecs?: number;
}

export interface ImportResultSummary {
	importId: string;
	rowsImported: number;
	durationMs: number;
	rolledBack: boolean;
	cancelled: boolean;
	failedRow: number | null;
	error: string | null;
}

// ============================================================================
// Schema Inspector & Redis Key Coverage (TKT-KEEL-45)
// ============================================================================

export type ConstraintKind =
	| { kind: 'primaryKey' }
	| { kind: 'unique' }
	| { kind: 'check' }
	| { kind: 'foreignKey' }
	| { kind: 'exclusion' }
	| { kind: 'other'; value: string };

export interface DbIndexInfo {
	name: string;
	columns: string[];
	isUnique: boolean;
	isPrimary: boolean;
	method: string;
	predicate: string | null;
	definition: string | null;
}

export interface DbForeignKeyInfo {
	name: string;
	columns: string[];
	referencedSchema: string;
	referencedTable: string;
	referencedColumns: string[];
	onDelete: string;
	onUpdate: string;
}

export interface DbConstraintInfo {
	name: string;
	kind: ConstraintKind;
	columns: string[];
	expression: string | null;
}

export interface DbTableStructure {
	schema: string;
	table: string;
	engine: DbEngine;
	columns: DbColumnDef[];
	indexes: DbIndexInfo[];
	foreignKeys: DbForeignKeyInfo[];
	constraints: DbConstraintInfo[];
	ddl: string;
	truncated: boolean;
}

export type RedisKeyType =
	| { kind: 'string' }
	| { kind: 'list' }
	| { kind: 'set' }
	| { kind: 'zset' }
	| { kind: 'hash' }
	| { kind: 'stream' }
	| { kind: 'none' }
	| { kind: 'other'; value: string };

export interface RedisScanRequest {
	pattern: string | null;
	cursor: number;
	count: number;
}

export interface RedisKeyEntry {
	key: string;
	keyType: RedisKeyType;
	valuePreview: string;
	ttl: number;
	truncated: boolean;
}

export interface RedisScanPage {
	keys: RedisKeyEntry[];
	nextCursor: number;
	hasMore: boolean;
	totalDbsize: number | null;
}

// ============================================================================
// SQL Console History, Saved Snippets & EXPLAIN Contracts (TKT-KEEL-46)
// ============================================================================

export type SqlExecutionStatus = 'success' | 'error';

export interface SqlHistoryEntry {
	id: string;
	connectionId: string;
	dbName: string | null;
	sql: string;
	sqlTruncated: boolean;
	durationMs: number;
	status: SqlExecutionStatus;
	rowCount: number | null;
	affectedRows: number | null;
	error: string | null;
	executedAtMs: number;
}

export interface SqlSnippet {
	id: string;
	name: string;
	sql: string;
	description: string | null;
	connectionId: string | null;
	engine: DbEngine | null;
	createdAtMs: number;
	updatedAtMs: number;
}

export interface SaveSqlSnippetInput {
	id?: string | null;
	name: string;
	sql: string;
	description?: string | null;
	connectionId?: string | null;
	engine?: DbEngine | null;
}

export type ExplainMode = 'plan' | 'analyze';

export interface SqlExplainRequest {
	tabId: string;
	connectionId: string;
	dbName: string | null;
	sql: string;
	mode?: ExplainMode;
	confirmedDestructive?: boolean;
	timeoutSecs?: number;
}

export interface SqlExplainResponse {
	tabId: string;
	activeDb: string | null;
	engine: DbEngine;
	mode: ExplainMode;
	explainedSql: string;
	targetStatement: string;
	columns: string[];
	rows: DbCellValue[][];
	planLines: string[];
	durationMs: number;
	notice: string | null;
	error: string | null;
	requiresConfirmation: boolean;
	destructiveWarning: DestructiveSqlWarning | null;
}

// ============================================================================
// Table & Database DDL Management (TKT-KEEL-49)
// ============================================================================

export type DdlColumnType =
	| { kind: 'text' }
	| { kind: 'varchar'; value: number }
	| { kind: 'integer' }
	| { kind: 'bigInt' }
	| { kind: 'boolean' }
	| { kind: 'numeric' }
	| { kind: 'timestampTz' }
	| { kind: 'uuid' }
	| { kind: 'jsonb' }
	| { kind: 'blob' };

export type DdlColumnDefault =
	| { kind: 'none' }
	| { kind: 'now' }
	| { kind: 'uuidGen' }
	| { kind: 'bool'; value: boolean }
	| { kind: 'int'; value: number }
	| { kind: 'literal'; value: string };

export interface DdlColumnSpec {
	name: string;
	columnType: DdlColumnType;
	nullable: boolean;
	isPrimaryKey: boolean;
	defaultValue: DdlColumnDefault;
}

export interface CreateTableRequest {
	connectionId: string;
	schema?: string | null;
	tableName: string;
	columns: DdlColumnSpec[];
	ifNotExists?: boolean;
}

export interface TruncateTableRequest {
	connectionId: string;
	schema: string;
	tableName: string;
}

export interface DropTableRequest {
	connectionId: string;
	schema: string;
	tableName: string;
	confirmName: string;
	cascade?: boolean;
}

export interface CreateDatabaseRequest {
	connectionId: string;
	databaseName: string;
	ifNotExists?: boolean;
}

export interface DropDatabaseRequest {
	connectionId: string;
	databaseName: string;
	confirmName: string;
}

export interface DdlExecutionResult {
	statement: string;
	message: string;
}

export interface DropDatabaseResult {
	statement: string;
	message: string;
	nextActiveDatabase: string | null;
}

// ============================================================================
// Keel Doctor Diagnostics (TKT-KEEL-83)
// ============================================================================

export type DiagnosticSeverity = 'OK' | 'INFO' | 'WARN' | 'FAIL';

export type DiagnosticFixKind = 'switchContextKeel' | 'startEngine' | 'copyCommand';

export interface DiagnosticCheck {
	id: string;
	title: string;
	severity: DiagnosticSeverity;
	summary: string;
	detail: string | null;
	fixKind: DiagnosticFixKind | null;
	fixLabel: string | null;
	fixCommand: string | null;
}

export interface DiagnosticsReport {
	generatedAtMs: number;
	passed: boolean;
	okCount: number;
	infoCount: number;
	warnCount: number;
	failCount: number;
	checks: DiagnosticCheck[];
}

// ============================================================================
// Import from Docker Desktop (TKT-KEEL-85)
// ============================================================================

export interface DockerDesktopImageItem {
	id: string;
	repoTags: string[];
	primaryRef: string;
	sizeBytes: number;
	architecture: string | null;
	os: string | null;
	platformWarning: string | null;
	existsInKeel: boolean;
}

export interface DockerDesktopVolumeItem {
	name: string;
	driver: string;
	mountpoint: string;
	sizeBytes: number | null;
	inUseByContainers: string[];
	existsInKeel: boolean;
}

export interface DockerDesktopImportInventory {
	sourceAvailable: boolean;
	sourceEndpoint: string | null;
	sourceError: string | null;
	keelOnline: boolean;
	keelFreeBytes: number | null;
	images: DockerDesktopImageItem[];
	volumes: DockerDesktopVolumeItem[];
}

export interface DockerDesktopImportRequest {
	importId: string;
	images: string[];
	volumes: string[];
	overwriteExistingVolumes?: boolean;
	ignoreDiskWarning?: boolean;
}

export interface DockerDesktopImportProgressEvent {
	importId: string;
	phase: string;
	itemKind: string | null;
	itemName: string | null;
	index: number;
	total: number;
	bytesTransferred: number;
	message: string;
	done: boolean;
	cancelled: boolean;
}

export interface DockerDesktopImportItemResult {
	kind: string;
	name: string;
	status: string;
	bytesTransferred: number;
	warning: string | null;
	error: string | null;
}

export interface DockerDesktopImportSummary {
	importId: string;
	imagesImported: number;
	volumesImported: number;
	skipped: number;
	failed: number;
	cancelled: boolean;
	totalBytesTransferred: number;
	items: DockerDesktopImportItemResult[];
}

// ============================================================================
// Signed Auto-Updater (TKT-KEEL-84)
// ============================================================================

export type UpdateCheckStatus = 'available' | 'upToDate' | 'skipped' | 'offline';

export interface UpdateCheckResult {
	status: UpdateCheckStatus;
	currentVersion: string;
	latestVersion: string | null;
	releaseNotes: string | null;
	releaseUrl: string | null;
	publishedAt: string | null;
	isPortable: boolean;
	isPrerelease: boolean;
	message: string;
}

export interface UpdateProgressEvent {
	phase: string;
	downloadedBytes: number;
	totalBytes: number | null;
	percent: number | null;
	message: string;
}

export type UpdateInstallStatus =
	| 'installed'
	| 'blockedByActiveBuilds'
	| 'portableOnly'
	| 'upToDate';

export interface UpdateInstallResult {
	status: UpdateInstallStatus;
	activeBuilds: number;
	message: string;
}
