import type { CliShimStatus, LogLine, WslPrerequisiteReport } from './client';
import type {
	EnginePackageVersions,
	AppConfig,
	AppInfo,
	BuildKitCacheEntry,
	BuildRecord,
	ComposeStackSummary,
	ContainerDetail,
	ContainerSummary,
	DbColumnDef,
	DbConnectionProfile,
	DbRowPage,
	DbSchemaTable,
	DevRadarReport,
	ImageSummary,
	NetworkSummary,
	RegistryProfile,
	TelemetrySnapshot,
	VolumeBackup,
	VolumeSummary,
	WslStatus
} from './contracts';

/**
 * Marker string checked by E2E/build-safety tests to verify mock fixtures are
 * tree-shaken out of the default production `npm run build` output.
 */
export const KEEL_MOCK_FIXTURES_MARKER = '__KEEL_MOCK_FIXTURES_v1__';

export interface MockDbTableData {
	schema: string;
	name: string;
	hasPrimaryKey: boolean;
	columns: DbColumnDef[];
	rows: Record<string, string | number | boolean | null>[];
}

export interface MockDbState {
	connections: DbConnectionProfile[];
	databasesByConn: Record<string, string[]>;
	tablesByConnDb: Record<string, Record<string, MockDbTableData[]>>;
	defaultSqlByConnDb: Record<string, Record<string, string>>;
}

export interface MockState {
	marker: string;
	appInfo: AppInfo;
	appConfig: AppConfig;
	telemetry: TelemetrySnapshot;
	wslStatus: WslStatus;
	wslPrereqs: WslPrerequisiteReport;
	cliShim: CliShimStatus;
	enginePackages: EnginePackageVersions;
	containers: ContainerDetail[];
	images: ImageSummary[];
	volumes: VolumeSummary[];
	volumeBackups: VolumeBackup[];
	builds: BuildRecord[];
	buildLogs: Record<string, string[]>;
	buildkitCache: BuildKitCacheEntry[];
	networks: NetworkSummary[];
	radar: DevRadarReport;
	registries: RegistryProfile[];
	db: MockDbState;
	logsByContainer: Record<string, LogLine[]>;
}

const NOW = 1796260800000; // Deterministic baseline timestamp (2026-12-03)

export function createPopulatedMockState(): MockState {
	const containers: ContainerDetail[] = [
		{
			summary: {
				id: 'a8f31c90b21d',
				name: 'acme-api',
				image: 'node:22-alpine',
				state: 'running',
				status: 'Up 3 hours',
				composeProject: 'acme-stack',
				composeService: 'acme-api',
				ports: [{ hostIp: '0.0.0.0', hostPort: 3000, containerPort: 3000, protocol: 'tcp' }],
				createdAt: NOW - 3 * 3600 * 1000,
				cpuPct: 1.8,
				memoryMb: 128,
				networks: ['acme_default']
			},
			command: ['node', 'dist/server.js'],
			restartPolicy: 'unless-stopped',
			env: [
				{ key: 'NODE_ENV', value: 'development', isSecret: false },
				{ key: 'PORT', value: '3000', isSecret: false },
				{
					key: 'DATABASE_URL',
					value: 'postgres://postgres:devpass@acme-postgres:5432/acme_dev',
					isSecret: true
				},
				{ key: 'JWT_SECRET', value: 'keel_sample_secret_9812', isSecret: true }
			],
			mounts: [
				{
					mountType: 'volume',
					source: 'acme_uploads',
					destination: '/app/uploads',
					readOnly: false,
					isWindowsNtfsPath: false
				}
			],
			labels: {
				'com.docker.compose.project': 'acme-stack',
				'com.docker.compose.service': 'acme-api'
			}
		},
		{
			summary: {
				id: '4e902bd17a8c',
				name: 'acme-postgres',
				image: 'postgres:17-alpine',
				state: 'running',
				status: 'Up 3 hours',
				composeProject: 'acme-stack',
				composeService: 'acme-postgres',
				ports: [{ hostIp: '0.0.0.0', hostPort: 5432, containerPort: 5432, protocol: 'tcp' }],
				createdAt: NOW - 3 * 3600 * 1000,
				cpuPct: 0.9,
				memoryMb: 184,
				networks: ['acme_default']
			},
			command: ['postgres', '-c', 'shared_buffers=256MB'],
			restartPolicy: 'unless-stopped',
			env: [
				{ key: 'POSTGRES_USER', value: 'postgres', isSecret: false },
				{ key: 'POSTGRES_DB', value: 'acme_dev', isSecret: false },
				{ key: 'POSTGRES_PASSWORD', value: 'devpass', isSecret: true },
				{ key: 'POSTGRES_HOST_AUTH_METHOD', value: 'scram-sha-256', isSecret: false }
			],
			mounts: [
				{
					mountType: 'volume',
					source: 'acme_pgdata',
					destination: '/var/lib/postgresql/data',
					readOnly: false,
					isWindowsNtfsPath: false
				}
			],
			labels: {
				'com.docker.compose.project': 'acme-stack',
				'com.docker.compose.service': 'acme-postgres'
			}
		},
		{
			summary: {
				id: '91cd704e119a',
				name: 'acme-redis',
				image: 'valkey:8-alpine',
				state: 'paused',
				status: 'Paused · 3 hours',
				composeProject: 'acme-stack',
				composeService: 'acme-redis',
				ports: [{ hostIp: '0.0.0.0', hostPort: 6379, containerPort: 6379, protocol: 'tcp' }],
				createdAt: NOW - 3 * 3600 * 1000,
				cpuPct: 0.1,
				memoryMb: 32,
				networks: ['acme_default']
			},
			command: ['valkey-server', '--appendonly', 'yes'],
			restartPolicy: 'unless-stopped',
			env: [{ key: 'REDIS_APPENDONLY', value: 'yes', isSecret: false }],
			mounts: [
				{
					mountType: 'volume',
					source: 'acme_redis_data',
					destination: '/data',
					readOnly: false,
					isWindowsNtfsPath: false
				}
			],
			labels: {
				'com.docker.compose.project': 'acme-stack',
				'com.docker.compose.service': 'acme-redis'
			}
		},
		{
			summary: {
				id: 'f21088a6c402',
				name: 'turso-local',
				image: 'libsql-server:latest',
				state: 'running',
				status: 'Up 42 mins',
				composeProject: null,
				composeService: null,
				ports: [{ hostIp: '0.0.0.0', hostPort: 8080, containerPort: 8080, protocol: 'tcp' }],
				createdAt: NOW - 42 * 60 * 1000,
				cpuPct: 0.4,
				memoryMb: 48,
				networks: ['bridge']
			},
			command: ['sqld', '--http-listen-addr', '0.0.0.0:8080'],
			restartPolicy: 'no',
			env: [
				{ key: 'SQLD_NODE', value: 'primary', isSecret: false },
				{ key: 'SQLD_HTTP_LISTEN_ADDR', value: '0.0.0.0:8080', isSecret: false }
			],
			mounts: [
				{
					mountType: 'volume',
					source: 'turso_sqld_data',
					destination: '/var/lib/sqld',
					readOnly: false,
					isWindowsNtfsPath: false
				}
			],
			labels: {}
		},
		{
			summary: {
				id: '7b194d55e018',
				name: 'legacy-worker',
				image: 'python:3.12-slim',
				state: 'exited',
				status: 'Exited (0) 2 days ago',
				composeProject: null,
				composeService: null,
				ports: [],
				createdAt: NOW - 2 * 86400 * 1000,
				cpuPct: null,
				memoryMb: null,
				networks: ['bridge']
			},
			command: ['python', '-m', 'worker.main'],
			restartPolicy: 'no',
			env: [
				{ key: 'PYTHONUNBUFFERED', value: '1', isSecret: false },
				{ key: 'WORKER_CONCURRENCY', value: '4', isSecret: false }
			],
			mounts: [
				{
					mountType: 'bind',
					source: 'C:\\Users\\rivol\\projects\\worker',
					destination: '/workspace',
					readOnly: false,
					isWindowsNtfsPath: true
				}
			],
			labels: {}
		}
	];

	const mb = 1024 * 1024;
	const gb = 1024 * mb;

	const images: ImageSummary[] = [
		{
			id: 'sha256:9f2c11a8d402',
			repoTags: ['postgres:17-alpine'],
			sizeBytes: 248 * mb,
			createdAt: NOW - 4 * 86400 * 1000,
			inUse: true,
			dangling: false
		},
		{
			id: 'sha256:41ab09e3c117',
			repoTags: ['node:22-alpine'],
			sizeBytes: 134 * mb,
			createdAt: NOW - 7 * 86400 * 1000,
			inUse: true,
			dangling: false
		},
		{
			id: 'sha256:88c401fe90b1',
			repoTags: ['libsql-server:latest'],
			sizeBytes: 96 * mb,
			createdAt: NOW - 2 * 86400 * 1000,
			inUse: true,
			dangling: false
		},
		{
			id: 'sha256:319bd20a77e1',
			repoTags: ['<none>:<none>'],
			sizeBytes: 412 * mb,
			createdAt: NOW - 9 * 86400 * 1000,
			inUse: false,
			dangling: true
		},
		{
			id: 'sha256:77ea029c4410',
			repoTags: ['<none>:<none>'],
			sizeBytes: 185 * mb,
			createdAt: NOW - 12 * 86400 * 1000,
			inUse: false,
			dangling: true
		}
	];

	const volumes: VolumeSummary[] = [
		{
			name: 'acme_pgdata',
			driver: 'local',
			mountpoint: '/var/lib/docker/volumes/acme_pgdata/_data',
			sizeBytes: 420 * mb,
			inUse: true,
			usedBy: ['acme-postgres'],
			createdAt: '2026-11-28T09:00:00Z'
		},
		{
			name: 'turso_sqld_data',
			driver: 'local',
			mountpoint: '/var/lib/docker/volumes/turso_sqld_data/_data',
			sizeBytes: 28 * mb,
			inUse: true,
			usedBy: ['turso-local'],
			createdAt: '2026-12-01T10:00:00Z'
		},
		{
			name: 'old_mongo_seed',
			driver: 'local',
			mountpoint: '/var/lib/docker/volumes/old_mongo_seed/_data',
			sizeBytes: 680 * mb,
			inUse: false,
			createdAt: '2026-11-15T14:22:00Z'
		},
		{
			name: 'unused_build_cache',
			driver: 'local',
			mountpoint: '/var/lib/docker/volumes/unused_build_cache/_data',
			sizeBytes: 215 * mb,
			inUse: false,
			createdAt: '2026-11-10T08:15:00Z'
		}
	];

	const builds: BuildRecord[] = [
		{
			id: 'bld-1',
			tag: 'acme-api:dev',
			contextPath: 'C:\\Users\\rivol\\Kantor\\acme-api',
			dockerfile: 'Dockerfile',
			status: 'succeeded',
			startedAt: NOW - 12 * 60 * 1000,
			durationMs: 14200,
			errorMessage: null,
			steps: [
				{ index: 1, command: 'FROM node:22-alpine AS deps', cached: true, durationMs: 0, status: 'succeeded' },
				{ index: 2, command: 'WORKDIR /app', cached: true, durationMs: 0, status: 'succeeded' },
				{ index: 3, command: 'COPY package*.json ./ && RUN npm ci --omit=dev', cached: true, durationMs: 0, status: 'succeeded' },
				{ index: 4, command: 'COPY src ./src', cached: false, durationMs: 1800, status: 'succeeded' },
				{ index: 5, command: 'RUN npm run build', cached: false, durationMs: 10600, status: 'succeeded' },
				{ index: 6, command: 'exporting to image (sha256:41ab09e3c117)', cached: false, durationMs: 1800, status: 'succeeded' }
			]
		},
		{
			id: 'bld-2',
			tag: 'acme-web:dev',
			contextPath: 'C:\\Users\\rivol\\Kantor\\acme-web',
			dockerfile: 'Dockerfile.dev',
			status: 'succeeded',
			startedAt: NOW - 2 * 3600 * 1000,
			durationMs: 6800,
			errorMessage: null,
			steps: [
				{ index: 1, command: 'FROM node:22-alpine', cached: true, durationMs: 0, status: 'succeeded' },
				{ index: 2, command: 'RUN pnpm install --frozen-lockfile', cached: true, durationMs: 0, status: 'succeeded' },
				{ index: 3, command: 'RUN pnpm build', cached: false, durationMs: 5400, status: 'succeeded' },
				{ index: 4, command: 'exporting layers & manifest', cached: false, durationMs: 1400, status: 'succeeded' }
			]
		},
		{
			id: 'bld-3',
			tag: 'worker-sync:latest',
			contextPath: 'C:\\Users\\rivol\\Kantor\\worker-sync',
			dockerfile: 'Dockerfile',
			status: 'failed',
			startedAt: NOW - 86400 * 1000,
			durationMs: 19400,
			errorMessage: 'exit code 101: cargo build --release failed in src/main.rs:48',
			steps: [
				{ index: 1, command: 'FROM rust:1.83-alpine AS builder', cached: true, durationMs: 0, status: 'succeeded' },
				{ index: 2, command: 'COPY Cargo.toml Cargo.lock ./', cached: false, durationMs: 100, status: 'succeeded' },
				{ index: 3, command: 'RUN cargo build --release', cached: false, durationMs: 19300, status: 'failed' }
			]
		}
	];

	const buildLogs: Record<string, string[]> = {
		'bld-1': [
			'#1 [internal] load build definition from Dockerfile',
			'#2 [deps 1/3] FROM docker.io/library/node:22-alpine',
			'#3 [deps 2/3] WORKDIR /app -> CACHED',
			'#4 [deps 3/3] COPY package*.json ./ && RUN npm ci --omit=dev -> CACHED',
			'#5 [builder 1/2] COPY src ./src (1.8s)',
			'#6 [builder 2/2] RUN npm run build (10.6s)',
			'#7 exporting to image sha256:41ab09e3c117 -> acme-api:dev (1.8s)'
		],
		'bld-2': [
			'#1 [1/4] FROM docker.io/library/node:22-alpine -> CACHED',
			'#2 [2/4] RUN pnpm install --frozen-lockfile -> CACHED',
			'#3 [3/4] RUN pnpm build (5.4s)',
			'#4 exporting layers & manifest -> acme-web:dev (1.4s)'
		],
		'bld-3': [
			'#1 [builder 1/3] FROM docker.io/library/rust:1.83-alpine -> CACHED',
			'#2 [builder 2/3] COPY Cargo.toml Cargo.lock ./ (0.1s)',
			'#3 [builder 3/3] RUN cargo build --release',
			'error[E0425]: cannot find value `sync_token` in this scope (src/main.rs:48:17)',
			'exit code 101: cargo build --release failed in src/main.rs:48'
		]
	};

	const buildkitCache: BuildKitCacheEntry[] = [
		{
			id: 'bc-1',
			cacheType: 'exec.cachemount',
			description: 'npm / pnpm global store cache',
			sizeBytes: 480 * mb,
			inUse: true,
			lastUsedAt: '12 mins ago'
		},
		{
			id: 'bc-2',
			cacheType: 'regular',
			description: 'node:22-alpine intermediate layers (acme-api)',
			sizeBytes: 290 * mb,
			inUse: true,
			lastUsedAt: '12 mins ago'
		},
		{
			id: 'bc-3',
			cacheType: 'exec.cachemount',
			description: 'cargo target & crates registry (stale)',
			sizeBytes: 615 * mb,
			inUse: false,
			lastUsedAt: '9 days ago'
		},
		{
			id: 'bc-4',
			cacheType: 'source.local',
			description: 'dangling build context snapshot #91c2',
			sizeBytes: 325 * mb,
			inUse: false,
			lastUsedAt: '14 days ago'
		}
	];

	const networks: NetworkSummary[] = [
		{
			id: 'net-bridge',
			name: 'bridge',
			driver: 'bridge',
			scope: 'local',
			subnet: '172.17.0.0/16',
			gateway: '172.17.0.1',
			isBuiltIn: true,
			endpoints: [
				{ containerId: 'f21088a6c402', containerName: 'turso-local', ipv4Address: '172.17.0.2/16' }
			]
		},
		{
			id: 'net-acme',
			name: 'acme_default',
			driver: 'bridge',
			scope: 'local',
			subnet: '172.18.0.0/16',
			gateway: '172.18.0.1',
			isBuiltIn: false,
			endpoints: [
				{ containerId: 'a8f31c90b21d', containerName: 'acme-api', ipv4Address: '172.18.0.4/16' },
				{ containerId: '4e902bd17a8c', containerName: 'acme-postgres', ipv4Address: '172.18.0.2/16' },
				{ containerId: '91cd704e119a', containerName: 'acme-redis', ipv4Address: '172.18.0.3/16' }
			]
		},
		{
			id: 'net-host',
			name: 'host',
			driver: 'host',
			scope: 'local',
			subnet: null,
			gateway: null,
			isBuiltIn: true,
			endpoints: []
		},
		{
			id: 'net-none',
			name: 'none',
			driver: 'null',
			scope: 'local',
			subnet: null,
			gateway: null,
			isBuiltIn: true,
			endpoints: []
		},
		{
			id: 'net-legacy',
			name: 'legacy_staging_net',
			driver: 'bridge',
			scope: 'local',
			subnet: '172.22.0.0/16',
			gateway: '172.22.0.1',
			isBuiltIn: false,
			endpoints: []
		}
	];

	const radar: DevRadarReport = {
		scannedAt: NOW,
		wslOnline: true,
		ports: [
			{
				pid: 0,
				processName: 'acme-api (node)',
				source: 'docker',
				localAddress: '0.0.0.0',
				localPort: 3000,
				protocol: 'tcp',
				command: 'node dist/server.js',
				isWebService: true,
				isProtected: false,
				conflict: false,
				containerId: 'a8f31c90b21d',
				processStartTime: null
			},
			{
				pid: 18420,
				processName: 'node.exe (vite dev)',
				source: 'host',
				localAddress: '127.0.0.1',
				localPort: 5173,
				protocol: 'tcp',
				command: 'C:\\Users\\rivol\\Kantor\\web-app\\node_modules\\.bin\\vite.cmd',
				isWebService: true,
				isProtected: false,
				conflict: false,
				containerId: null,
				processStartTime: 133840125500000000
			},
			{
				pid: 9214,
				processName: 'postgres.exe (local)',
				source: 'host',
				localAddress: '127.0.0.1',
				localPort: 5432,
				protocol: 'tcp',
				command: 'C:\\Program Files\\PostgreSQL\\17\\bin\\postgres.exe',
				isWebService: false,
				isProtected: false,
				conflict: true,
				containerId: null,
				processStartTime: 133840120000000000
			},
			{
				pid: 0,
				processName: 'turso-local (sqld)',
				source: 'docker',
				localAddress: '0.0.0.0',
				localPort: 8080,
				protocol: 'tcp',
				command: 'sqld --http-listen-addr 0.0.0.0:8080',
				isWebService: true,
				isProtected: false,
				conflict: false,
				containerId: 'f21088a6c402',
				processStartTime: null
			}
		],
		services: [
			{
				pid: 18420,
				name: 'node.exe (vite)',
				framework: 'Vite',
				port: 5173,
				memoryMb: 142,
				url: 'http://localhost:5173',
				source: 'host',
				processStartTime: 133840125500000000
			},
			{
				pid: 22104,
				name: 'python.exe (uvicorn)',
				framework: 'FastAPI',
				port: 8000,
				memoryMb: 210,
				url: 'http://localhost:8000',
				source: 'wsl2',
				processStartTime: 133840100000000000
			},
			{
				pid: 11032,
				name: 'cloudflared.exe',
				framework: 'Tunnel',
				port: 20241,
				memoryMb: 28,
				url: 'http://localhost:20241',
				source: 'host',
				processStartTime: 133840135000000000
			}
		],
		mcpProcesses: [
			{
				pid: 6412,
				ppid: 1024,
				name: 'orca-server',
				command: 'orca-server.exe --stdio',
				memoryMb: 94,
				orphaned: false,
				processStartTime: 133840110000000000
			},
			{
				pid: 29840,
				ppid: 29110,
				name: 'node.exe (mcp-postgres)',
				command: 'node @modelcontextprotocol/server-postgres',
				memoryMb: 168,
				orphaned: true,
				processStartTime: 133840090000000000
			},
			{
				pid: 7188,
				ppid: 880,
				name: 'ollama.exe',
				command: 'ollama.exe serve',
				memoryMb: 1240,
				orphaned: false,
				processStartTime: 133840080000000000
			}
		],
		conflictCount: 1,
		orphanCount: 1,
		orphanRamMb: 168
	};

	const db: MockDbState = {
		connections: [
			{
				id: 'pg-local',
				name: 'acme-postgres',
				engine: 'postgres',
				source: 'docker',
				host: 'localhost',
				port: 5432,
				database: 'acme_dev',
				username: 'postgres',
				containerId: '4e902bd17a8c',
				containerRunning: true,
				hasPassword: true,
				sslMode: 'prefer',
				caCertPath: null
			},
			{
				id: 'turso-local',
				name: 'turso-local',
				engine: 'sqlite',
				source: 'docker',
				host: 'localhost',
				port: 8080,
				database: 'main',
				username: 'admin',
				containerId: 'f21088a6c402',
				containerRunning: true,
				hasPassword: false,
				sslMode: 'disable',
				caCertPath: null
			}
		],
		databasesByConn: {
			'pg-local': ['acme_dev', 'acme_analytics'],
			'turso-local': ['main']
		},
		defaultSqlByConnDb: {
			'pg-local': {
				acme_dev: 'SELECT id, email, full_name, plan, region\nFROM public.users\nORDER BY id ASC;',
				acme_analytics: 'SELECT id, event_name, service, occurred_date\nFROM public.events\nORDER BY id ASC;'
			},
			'turso-local': {
				main: 'SELECT id, title, pinned, updated_at\nFROM notes\nORDER BY id ASC;'
			}
		},
		tablesByConnDb: {
			'pg-local': {
				acme_dev: [
					{
						schema: 'public',
						name: 'users',
						hasPrimaryKey: true,
						columns: [
							{ name: 'id', dataType: 'bigint', nullable: false, isPrimaryKey: true, defaultValue: "nextval('users_id_seq')" },
							{ name: 'email', dataType: 'varchar(255)', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'full_name', dataType: 'varchar(120)', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'plan', dataType: 'varchar(32)', nullable: false, isPrimaryKey: false, defaultValue: "'free'" },
							{ name: 'region', dataType: 'varchar(32)', nullable: false, isPrimaryKey: false, defaultValue: "'ap-southeast-1'" },
							{ name: 'mfa_enabled', dataType: 'boolean', nullable: false, isPrimaryKey: false, defaultValue: 'false' },
							{ name: 'metadata', dataType: 'jsonb', nullable: true, isPrimaryKey: false, defaultValue: null },
							{ name: 'created_at', dataType: 'timestamptz', nullable: false, isPrimaryKey: false, defaultValue: 'now()' }
						],
						rows: [
							{ id: 1, email: 'rina@acme.dev', full_name: 'Rina Wijaya', plan: 'pro', region: 'ap-southeast-1', mfa_enabled: true, metadata: '{"role":"owner","org":"acme-core"}', created_at: '2026-11-28 09:14:22' },
							{ id: 2, email: 'dimas@acme.dev', full_name: 'Dimas Pratama', plan: 'pro', region: 'ap-southeast-1', mfa_enabled: true, metadata: '{"role":"developer","cli":true}', created_at: '2026-11-29 14:02:11' },
							{ id: 3, email: 'nina@acme.dev', full_name: 'Nina Kusuma', plan: 'free', region: 'us-east-1', mfa_enabled: false, metadata: '{"role":"viewer"}', created_at: '2026-11-30 11:45:00' },
							{ id: 4, email: 'budi@acme.dev', full_name: 'Budi Santoso', plan: 'pro', region: 'ap-southeast-1', mfa_enabled: true, metadata: '{"role":"admin","team":"infra"}', created_at: '2026-12-01 08:20:49' }
						]
					},
					{
						schema: 'public',
						name: 'projects',
						hasPrimaryKey: true,
						columns: [
							{ name: 'id', dataType: 'uuid', nullable: false, isPrimaryKey: true, defaultValue: 'gen_random_uuid()' },
							{ name: 'slug', dataType: 'text', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'status', dataType: 'text', nullable: false, isPrimaryKey: false, defaultValue: "'active'" },
							{ name: 'runtime', dataType: 'text', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'owner_id', dataType: 'bigint', nullable: false, isPrimaryKey: false, defaultValue: null }
						],
						rows: [
							{ id: '9a2f-01', slug: 'keel-desktop', status: 'active', runtime: 'tauri-v2', owner_id: 1 },
							{ id: '9a2f-02', slug: 'gliss-translator', status: 'active', runtime: 'rust-native', owner_id: 1 },
							{ id: '9a2f-03', slug: 'legacy-cron', status: 'archived', runtime: 'python-3.12', owner_id: 2 }
						]
					}
				],
				acme_analytics: [
					{
						schema: 'public',
						name: 'events',
						hasPrimaryKey: true,
						columns: [
							{ name: 'id', dataType: 'bigint', nullable: false, isPrimaryKey: true, defaultValue: null },
							{ name: 'event_name', dataType: 'varchar(120)', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'service', dataType: 'varchar(64)', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'occurred_date', dataType: 'date', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'payload', dataType: 'jsonb', nullable: true, isPrimaryKey: false, defaultValue: null }
						],
						rows: [
							{ id: 101, event_name: 'container.start', service: 'acme-api', occurred_date: '2026-12-01', payload: '{"image":"node:22-alpine"}' },
							{ id: 102, event_name: 'db.query.exec', service: 'keel-studio', occurred_date: '2026-12-01', payload: '{"duration_ms":6}' },
							{ id: 103, event_name: 'radar.port_scan', service: 'dev-radar', occurred_date: '2026-12-01', payload: '{"ports":4}' }
						]
					},
					{
						schema: 'public',
						name: 'daily_metrics',
						hasPrimaryKey: true,
						columns: [
							{ name: 'metric_date', dataType: 'date', nullable: false, isPrimaryKey: true, defaultValue: null },
							{ name: 'active_users', dataType: 'integer', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'errors_count', dataType: 'integer', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'p95_ms', dataType: 'integer', nullable: false, isPrimaryKey: false, defaultValue: null }
						],
						rows: [
							{ metric_date: '2026-12-01', active_users: 48, errors_count: 1, p95_ms: 38 },
							{ metric_date: '2026-11-30', active_users: 44, errors_count: 0, p95_ms: 32 }
						]
					}
				]
			},
			'turso-local': {
				main: [
					{
						schema: 'main',
						name: 'notes',
						hasPrimaryKey: true,
						columns: [
							{ name: 'id', dataType: 'integer', nullable: false, isPrimaryKey: true, defaultValue: null },
							{ name: 'title', dataType: 'text', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'pinned', dataType: 'integer', nullable: false, isPrimaryKey: false, defaultValue: '0' },
							{ name: 'updated_at', dataType: 'text', nullable: false, isPrimaryKey: false, defaultValue: null }
						],
						rows: [
							{ id: 1, title: 'Local-first SQLite notes', pinned: 1, updated_at: '2026-12-01 10:12:00' },
							{ id: 2, title: 'libSQL HTTP sync check', pinned: 0, updated_at: '2026-12-01 11:05:30' }
						]
					},
					{
						schema: 'main',
						name: 'sync_state',
						hasPrimaryKey: true,
						columns: [
							{ name: 'table_name', dataType: 'text', nullable: false, isPrimaryKey: true, defaultValue: null },
							{ name: 'wal_frame', dataType: 'integer', nullable: false, isPrimaryKey: false, defaultValue: null },
							{ name: 'synced_at', dataType: 'text', nullable: false, isPrimaryKey: false, defaultValue: null }
						],
						rows: [
							{ table_name: 'notes', wal_frame: 418, synced_at: '2026-12-01 11:06:00' }
						]
					}
				]
			}
		}
	};

	const logsByContainer: Record<string, LogLine[]> = {
		'a8f31c90b21d': [
			{ seq: 1, timestamp: '2026-12-03T06:20:01.104Z', stream: 'stdout', severity: 'info', message: '[acme-api] Listening on http://0.0.0.0:3000 (NODE_ENV=development)' },
			{ seq: 2, timestamp: '2026-12-03T06:20:01.412Z', stream: 'stdout', severity: 'info', message: '[db] Connected to postgres://acme-postgres:5432/acme_dev (pool=10)' },
			{ seq: 3, timestamp: '2026-12-03T07:12:18.882Z', stream: 'stderr', severity: 'warn', message: '[cache] Redis/Valkey ping timeout; falling back to in-memory LRU' },
			{ seq: 4, timestamp: '2026-12-03T08:45:03.219Z', stream: 'stdout', severity: 'info', message: 'GET /api/v1/projects 200 12ms' }
		],
		'4e902bd17a8c': [
			{ seq: 1, timestamp: '2026-12-03T06:19:55.011Z', stream: 'stderr', severity: 'info', message: 'PostgreSQL Database directory appears to contain a database; Skipping initialization' },
			{ seq: 2, timestamp: '2026-12-03T06:19:55.290Z', stream: 'stderr', severity: 'info', message: 'LOG:  starting PostgreSQL 17.2 on x86_64-pc-linux-musl, compiled by gcc' },
			{ seq: 3, timestamp: '2026-12-03T06:19:55.410Z', stream: 'stderr', severity: 'info', message: 'LOG:  listening on IPv4 address "0.0.0.0", port 5432' },
			{ seq: 4, timestamp: '2026-12-03T06:19:55.495Z', stream: 'stderr', severity: 'info', message: 'LOG:  database system is ready to accept connections' },
			{ seq: 5, timestamp: '2026-12-03T08:14:22.100Z', stream: 'stderr', severity: 'warn', message: 'WARNING:  checkpoint_timeout approaching; consider increasing max_wal_size' }
		]
	};

	return {
		marker: KEEL_MOCK_FIXTURES_MARKER,
		appInfo: {
			name: 'Keel',
			version: '0.1.0',
			dataDir: 'C:\\Users\\rivol\\AppData\\Local\\Keel',
			wslDistro: 'keel-docker'
		},
		appConfig: {
			theme: 'light',
			minimizeToTray: true,
			launchAtLogin: false,
			cliShimEnabled: true,
			wslMemoryGb: 4,
			engineMode: 'auto',
			trayCloseBehavior: 'destroy-webview',
			idleSleepMinutes: null,
			onboardingResumePending: false
		},
		telemetry: {
			engineOnline: true,
			keelRamMb: 36,
			wslUsedMb: 1420,
			wslLimitMb: 4096,
			cpuPct: 3.4,
			diskUsedGb: 12.8,
			reclaimableMb: 640,
			activeAlerts: 2,
			sampledAt: NOW,
			runningContainers: 3,
			totalContainers: 5,
			activeEndpoint: '//./pipe/keel_docker_engine',
			wslDistro: 'keel-wsl',
			containersRamMb: 486,
			containerUsage: [
				{ id: 'a8f31c90b21d', cpuPct: 1.8, memoryMb: 212, memoryLimitMb: 4096 },
				{ id: '4e902bd17a8c', cpuPct: 0.4, memoryMb: 186, memoryLimitMb: 4096 },
				{ id: 'f21088a6c402', cpuPct: null, memoryMb: 88, memoryLimitMb: 4096 }
			]
		},
		wslStatus: {
			wslInstalled: true,
			distroExists: true,
			distroRunning: true,
			distroName: 'keel-docker',
			vhdxPath: 'C:\\Users\\rivol\\AppData\\Local\\Keel\\ext4.vhdx',
			vhdxSizeBytes: Math.round(12.8 * gb),
			memoryLimitGb: 4,
			swapGb: 2,
			autoMemoryReclaim: 'gradual',
			sparseVhd: true,
			dnsTunneling: true,
			autoProxy: true,
			guiApplications: false,
			cliShimInstalled: true,
			wslconfigExists: true,
			recommended: {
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
		},
		wslPrereqs: {
			wslInstalled: true,
			wsl2Ready: true,
			virtualizationEnabled: true,
			kernelReady: true,
			distroExists: true,
			distroRunning: true,
			issues: []
		},
		enginePackages: {
			alpine: '3.21.3',
			docker: '27.3.1-r5',
			containerd: '2.0.5-r3',
			runc: '1.2.8-r0',
			updateAvailable: true
		},
		cliShim: {
			installed: true,
			shimDir: 'C:\\Users\\rivol\\AppData\\Local\\Keel\\bin',
			inUserPath: true,
			dockerShimExists: true,
			composeShimExists: true,
			pipeAlias: '//./pipe/docker_engine',
			pipeAvailable: true
		},
		containers,
		images,
		volumes,
		volumeBackups: [
			{
				fileName: 'acme_pgdata_20261202-090000.tar.gz',
				volumeName: 'acme_pgdata',
				createdAt: 1796202000,
				sizeBytes: 96 * mb
			}
		],
		builds,
		buildLogs,
		buildkitCache,
		networks,
		radar,
		registries: [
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
		],
		db,
		logsByContainer
	};
}

export function createOfflineMockState(): MockState {
	const base = createEmptyMockState();
	base.telemetry.engineOnline = false;
	base.telemetry.wslUsedMb = 0;
	base.telemetry.cpuPct = 0;
	base.telemetry.runningContainers = 0;
	base.telemetry.totalContainers = 0;
	base.telemetry.activeEndpoint = null;
	base.telemetry.wslDistro = null;
	base.wslStatus.distroRunning = false;
	base.cliShim.pipeAvailable = false;
	base.radar.wslOnline = false;
	return base;
}

export function createEmptyMockState(): MockState {
	const base = createPopulatedMockState();
	return {
		...base,
		telemetry: {
			...base.telemetry,
			wslUsedMb: 420,
			cpuPct: 0.4,
			reclaimableMb: 0,
			activeAlerts: 0,
			runningContainers: 0,
			totalContainers: 0
		},
		containers: [],
		images: [],
		volumes: [],
		volumeBackups: [],
		builds: [],
		buildLogs: {},
		buildkitCache: [],
		networks: [],
		radar: {
			scannedAt: NOW,
			wslOnline: true,
			ports: [],
			services: [],
			mcpProcesses: [],
			conflictCount: 0,
			orphanCount: 0,
			orphanRamMb: 0
		},
		registries: [],
		db: {
			connections: [],
			databasesByConn: {},
			tablesByConnDb: {},
			defaultSqlByConnDb: {}
		},
		logsByContainer: {}
	};
}

export function buildComposeStacks(containers: ContainerDetail[]): ComposeStackSummary[] {
	const byProject = new Map<string, ContainerSummary[]>();
	for (const c of containers) {
		if (!c.summary.composeProject) continue;
		const list = byProject.get(c.summary.composeProject) ?? [];
		list.push(c.summary);
		byProject.set(c.summary.composeProject, list);
	}
	return Array.from(byProject.entries()).map(([project, list]) => ({
		project,
		workingDir: `C:\\Users\\rivol\\Kantor\\${project}`,
		totalServices: list.length,
		runningServices: list.filter((item) => item.state === 'running').length,
		containers: list
	}));
}

export function listSchemaTables(state: MockState, connectionId: string): DbSchemaTable[] {
	const dbs = state.db.tablesByConnDb[connectionId];
	if (!dbs) return [];
	const conn = state.db.connections.find((c) => c.id === connectionId);
	const dbName = conn?.database ?? Object.keys(dbs)[0] ?? 'main';
	const tables = dbs[dbName] ?? [];
	return tables.map((t) => ({
		schema: t.schema,
		name: t.name,
		rowEstimate: t.rows.length,
		hasPrimaryKey: t.hasPrimaryKey
	}));
}

export function queryDbRows(
	state: MockState,
	connectionId: string,
	schema: string,
	table: string,
	limit = 50,
	offset = 0
): DbRowPage {
	const dbs = state.db.tablesByConnDb[connectionId] ?? {};
	for (const tables of Object.values(dbs)) {
		const found = tables.find((t) => t.name === table && (!schema || t.schema === schema));
		if (found) {
			return {
				schema: found.schema,
				table: found.name,
				columns: found.columns,
				rows: found.rows.slice(offset, offset + limit),
				totalCount: found.rows.length,
				limit,
				offset,
				hasPrimaryKey: found.hasPrimaryKey
			};
		}
	}
	return {
		schema,
		table,
		columns: [],
		rows: [],
		totalCount: 0,
		limit,
		offset,
		hasPrimaryKey: false
	};
}
