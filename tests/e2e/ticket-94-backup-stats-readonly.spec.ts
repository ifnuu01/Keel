import { expect, test, type Page } from '@playwright/test';

interface StubWindow {
	__keelCalls: { cmd: string; args?: Record<string, unknown> }[];
	__keelEmit: (event: string, payload: unknown) => void;
	__TAURI_INTERNALS__: unknown;
}

async function installStub(page: Page): Promise<Error[]> {
	const pageErrors: Error[] = [];
	page.on('pageerror', (err) => pageErrors.push(err));
	await page.addInitScript(() => {
		const win = window as unknown as StubWindow;
		const calls: StubWindow['__keelCalls'] = [];
		const callbacks = new Map<number, (data: unknown) => void>();
		const listeners = new Map<string, number[]>();
		let nextCallback = 1;
		win.__keelCalls = calls;
		win.__keelEmit = (event, payload) => {
			for (const id of listeners.get(event) ?? []) callbacks.get(id)?.({ event, id, payload });
		};

		const summary = (id: string, name: string, state: string) => ({
			id,
			name,
			image: 'postgres:16',
			state,
			status: state === 'running' ? 'Up 2 minutes' : 'Exited (0)',
			ports: [],
			composeProject: null,
			composeService: null,
			createdAt: 0,
			cpuPct: null,
			memoryMb: null,
			networks: []
		});
		const containers = [summary('c1', 'shop-db', 'running'), summary('c2', 'old-db', 'exited')];
		const volume = (name: string, usedBy: string[]) => ({
			name,
			driver: 'local',
			mountpoint: `/var/lib/docker/volumes/${name}/_data`,
			sizeBytes: null as number | null,
			inUse: usedBy.length > 0,
			createdAt: null,
			usedBy
		});
		let volumes = [volume('shop_data', ['shop-db']), volume('spare', [])];
		let backups = [
			{
				fileName: 'shop_data_20261202-090000.tar.gz',
				volumeName: 'shop_data',
				createdAt: 1796202000,
				sizeBytes: 1048576
			}
		];
		let releaseBackup: (() => void) | null = null;
		const conn = {
			id: 'c1',
			name: 'Shop',
			engine: 'postgres',
			source: 'manual',
			host: '127.0.0.1',
			port: 5432,
			database: 'shop',
			username: 'demo',
			containerId: null,
			containerRunning: true,
			hasPassword: false,
			sslMode: 'disable',
			caCertPath: null,
			readOnly: false
		};
		const cols = [
			{ name: 'id', dataType: 'bigint', nullable: false, isPrimaryKey: true, defaultValue: null }
		];
		const engine = {
			connected: true,
			activePipe: '//./pipe/keel_docker_engine',
			endpoint: '//./pipe/keel_docker_engine',
			wslDistro: 'keel-wsl',
			message: null
		};

		async function invoke(cmd: string, args: Record<string, unknown> = {}): Promise<unknown> {
			calls.push({ cmd, args });
			switch (cmd) {
				case 'plugin:event|listen': {
					const event = String(args.event);
					listeners.set(event, [...(listeners.get(event) ?? []), Number(args.handler)]);
					return Number(args.handler);
				}
				case 'list_active_builds':
				case 'registry_list_profiles':
				case 'list_compose_stacks':
					return [];
				case 'get_app_config':
					return { theme: 'light', engineMode: 'keel-isolated', onboardingResumePending: false };
				case 'get_engine_status':
					return engine;
				case 'get_telemetry_snapshot':
					return {
						engineOnline: true,
						keelRamMb: 40,
						wslUsedMb: 380,
						wslLimitMb: 4096,
						cpuPct: 1,
						diskUsedGb: 0.5,
						reclaimableMb: 0,
						activeAlerts: 0,
						sampledAt: Date.now(),
						runningContainers: 1,
						totalContainers: 2,
						containersRamMb: 212,
						containerUsage: [{ id: 'c1', cpuPct: 1.84, memoryMb: 212.3, memoryLimitMb: 4096 }]
					};
				case 'list_containers':
					return containers;
				case 'inspect_container':
					return {
						summary: containers.find((c) => c.id === args.id) ?? containers[0],
						command: [],
						restartPolicy: 'no',
						env: [],
						mounts: [],
						labels: {}
					};
				case 'list_volumes':
					return volumes.map((v) => ({ ...v, sizeBytes: args.withSizes ? 2097152 : null }));
				case 'list_volume_backups':
					return { folder: 'C:\\Users\\you\\Keel Backups', backups };
				case 'backup_volume': {
					const channel = args.onBytes as { id: number };
					callbacks.get(channel.id)?.({ index: 0, message: 5242880 });
					await new Promise<void>((resolve) => (releaseBackup = resolve));
					const saved = {
						fileName: `${String(args.volume)}_20261224-100000.tar.gz`,
						volumeName: String(args.volume),
						createdAt: 1798106400,
						sizeBytes: 1024
					};
					backups = [saved, ...backups];
					return saved;
				}
				case 'cancel_volume_transfer':
					releaseBackup?.();
					return true;
				case 'restore_volume_backup': {
					const name = String(args.volume);
					if (volumes.some((v) => v.name === name)) {
						throw { code: 'VOLUME_EXISTS', message: `Volume '${name}' already exists`, detail: null };
					}
					volumes = [...volumes, volume(name, [])];
					return null;
				}
				case 'db_list_connections':
					return [{ ...conn }];
				case 'db_connect':
					return { ...conn };
				case 'db_set_read_only':
					conn.readOnly = args.readOnly === true;
					return { ...conn };
				case 'db_sql_list_databases':
					return ['shop'];
				case 'db_list_tables':
					return [{ schema: 'public', name: 'orders', rowEstimate: 1, hasPrimaryKey: true }];
				case 'db_get_table_structure':
					return cols;
				case 'db_query_rows':
					return {
						schema: 'public',
						table: 'orders',
						columns: cols,
						rows: [{ id: '1' }],
						totalCount: 1,
						limit: 50,
						offset: 0,
						hasPrimaryKey: true
					};
				case 'get_docker_daemon_config':
					return { insecureRegistries: [], registryMirrors: [], customCaHosts: [] };
				case 'export_diagnostics':
					return 'C:\\Users\\you\\Downloads\\keel-diagnostics-20261224-100000.txt';
				default:
					return null;
			}
		}

		win.__TAURI_INTERNALS__ = {
			invoke,
			transformCallback: (callback: (data: unknown) => void) => {
				const id = nextCallback++;
				callbacks.set(id, callback);
				return id;
			},
			unregisterCallback: (id: number) => callbacks.delete(id)
		};
	});
	await page.setViewportSize({ width: 1280, height: 860 });
	return pageErrors;
}

function countCalls(page: Page, cmd: string): Promise<number> {
	return page.evaluate(
		(name) =>
			(window as unknown as StubWindow).__keelCalls.filter((c) => c.cmd === name).length,
		cmd
	);
}

test.describe('TKT-KEEL-94: volume backups, live usage, read-only connections, diagnostics', () => {
	test('A volume is backed up with progress, then restored under a new name', async ({ page }) => {
		const pageErrors = await installStub(page);
		await page.goto('/volumes', { waitUntil: 'networkidle' });
		const backups = page.getByRole('region', { name: 'Backups' });
		await expect(backups).toContainText('shop_data_20261202-090000.tar.gz');
		await expect(page.getByText('In Use · shop-db')).toBeVisible();
		await expect(page.getByText(/local · 2(\.0)? MB/).first()).toBeVisible();
		// Names come with the list; inspecting every container for them is gone.
		expect(await countCalls(page, 'inspect_container')).toBe(0);

		await page.getByRole('button', { name: 'Back Up' }).nth(1).click();
		const progress = page.getByRole('status').filter({ hasText: 'Backing up' });
		await expect(progress).toContainText('spare');
		await expect(progress).toContainText(/5(\.0)? MB/);
		await expect(page.getByRole('button', { name: 'Back Up' }).first()).toBeDisabled();
		await progress.getByRole('button', { name: 'Cancel' }).click();
		await expect(backups).toContainText('spare_20261224-100000.tar.gz');
		await expect(progress).toBeHidden();

		await backups
			.getByRole('button', { name: 'Restore backup shop_data_20261202-090000.tar.gz' })
			.click();
		const name = backups.getByLabel('New volume');
		await expect(name).toHaveValue('shop_data-restored');
		await name.fill('shop_data');
		await backups.getByRole('button', { name: 'Restore', exact: true }).click();
		await expect(page.getByText("Volume 'shop_data' already exists")).toBeVisible();
		await name.fill('shop_data-restored');
		await backups.getByRole('button', { name: 'Restore', exact: true }).click();
		await expect(page.getByText("Restored volume 'shop_data-restored'")).toBeVisible();
		await expect(page.getByLabel('Select volume shop_data-restored')).toBeVisible();
		expect(pageErrors).toEqual([]);
	});

	test('The volume list follows Docker events, also when they never pause', async ({ page }) => {
		await installStub(page);
		await page.goto('/volumes', { waitUntil: 'networkidle' });
		const before = await countCalls(page, 'list_volumes');
		await page.evaluate(async () => {
			const win = window as unknown as StubWindow;
			for (let i = 0; i < 30; i += 1) {
				win.__keelEmit('docker:delta-event', {
					entityType: 'volume',
					action: 'create',
					entityId: 'x',
					timestamp: 0
				});
				await new Promise((resolve) => setTimeout(resolve, 100));
			}
		});
		const after = await countCalls(page, 'list_volumes');
		expect(after).toBeGreaterThan(before);
		expect(after - before).toBeLessThan(5);
	});

	test('Only running containers show CPU and memory', async ({ page }) => {
		const pageErrors = await installStub(page);
		await page.goto('/containers', { waitUntil: 'networkidle' });
		const usage = page.getByTitle('CPU and memory in use now');
		await expect(usage).toHaveText('1.8% · 212 MB');
		await expect(usage).toHaveCount(1);
		await page.getByText('shop-db').first().click();
		await expect(page.locator('#container-right-pane')).toContainText('CPU / memory');
		expect(pageErrors).toEqual([]);
	});

	test('Read-only mode takes the change buttons away and gives them back', async ({ page }) => {
		const pageErrors = await installStub(page);
		await page.goto('/databases', { waitUntil: 'networkidle' });
		await page.getByRole('button', { name: /orders/ }).first().click();
		const toggle = page.getByRole('button', { name: 'Read-only' });
		await expect(toggle).toHaveAttribute('aria-pressed', 'false');
		await expect(page.getByRole('button', { name: 'Create table' })).toBeVisible();
		await expect(page.getByRole('button', { name: '+ Row' })).toBeEnabled();

		await toggle.click();
		await expect(toggle).toHaveAttribute('aria-pressed', 'true');
		await expect(page.getByRole('button', { name: 'Create table' })).toHaveCount(0);
		await expect(page.getByRole('button', { name: 'Create database' })).toBeDisabled();
		await expect(page.getByRole('button', { name: '+ Row' })).toBeDisabled();

		await toggle.click();
		await expect(page.getByRole('button', { name: 'Create table' })).toBeVisible();
		await expect(page.getByRole('button', { name: '+ Row' })).toBeEnabled();
		expect(pageErrors).toEqual([]);
	});

	test('Diagnostics are saved to a file from Settings', async ({ page }) => {
		const pageErrors = await installStub(page);
		await page.goto('/settings', { waitUntil: 'networkidle' });
		await page.getByRole('button', { name: 'Export File' }).click();
		await expect(page.getByText('Diagnostics saved to Downloads')).toBeVisible();
		await expect(page.getByText(/keel-diagnostics-20261224-100000\.txt/)).toBeVisible();
		expect(pageErrors).toEqual([]);
	});
});
