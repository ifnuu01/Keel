<script lang="ts">
	import {
		AlertCircle,
		AlertTriangle,
		Database,
		Loader2,
		Lock,
		LockOpen,
		Pencil,
		Play,
		Plus,
		RefreshCw,
		Trash2
	} from 'lucide-svelte';
	import { onMount, tick } from 'svelte';
	import PageHeader from '$lib/components/layout/PageHeader.svelte';
	import CopySqlButton from '$lib/components/shared/CopySqlButton.svelte';
	import EmptyState from '$lib/components/shared/EmptyState.svelte';
	import ConnectionModal from '$lib/components/databases/ConnectionModal.svelte';
	import CreateDatabaseModal from '$lib/components/databases/CreateDatabaseModal.svelte';
	import CreateTableModal from '$lib/components/databases/CreateTableModal.svelte';
	import DataGrid from '$lib/components/databases/DataGrid.svelte';
	import RowInspector from '$lib/components/databases/RowInspector.svelte';
	import SchemaTree from '$lib/components/databases/SchemaTree.svelte';
	import SqlConsole from '$lib/components/databases/SqlConsole.svelte';
	import CustomDropdown, { type DropdownOption } from '$lib/components/shared/CustomDropdown.svelte';
	import SegmentedControl, { type SegmentOption } from '$lib/components/shared/SegmentedControl.svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import SplitPane from '$lib/components/shared/SplitPane.svelte';
	import ToggleSwitch from '$lib/components/shared/ToggleSwitch.svelte';
	import type { DbEngine } from '$lib/ipc/contracts';
	import {
		dbStore,
		isSystemDatabase,
		supportsDatabaseDdl,
		type StudioTab
	} from '$lib/stores/databases.svelte';
	import { engineStore } from '$lib/stores/engine.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	const NO_DB_SENTINEL = '__keel_no_db__';

	const STUDIO_TABS: readonly SegmentOption<StudioTab>[] = [
		{ value: 'tables', label: 'Tables' },
		{ value: 'sql-console', label: 'SQL Console' }
	];

	function formatEngineDisplay(engine: DbEngine): string {
		switch (engine) {
			case 'postgres':
				return 'PostgreSQL';
			case 'mysql':
				return 'MySQL';
			case 'mariadb':
				return 'MariaDB';
			case 'sqlite':
				return 'SQLite';
			case 'libsql':
				return 'Turso / libSQL';
			case 'mongodb':
				return 'MongoDB';
			case 'redis':
				return 'Redis';
		}
	}

	const connectionOptions = $derived<DropdownOption<string>[]>(
		dbStore.connections.map((conn) => ({
			value: conn.id,
			label: conn.engine === 'sqlite' && !conn.port ? conn.name : `${conn.name} · :${conn.port}`,
			dot: conn.containerRunning ? 'bg-[var(--k-running)]' : 'bg-[var(--k-paused)]'
		}))
	);

	const activeDbValue = $derived(dbStore.selectedDatabase || NO_DB_SENTINEL);
	const activeIsManual = $derived(dbStore.activeConnection?.source === 'manual');
	const activeEngine = $derived(dbStore.activeConnection?.engine);
	const isMongodb = $derived(activeEngine === 'mongodb');
	const isRedis = $derived(activeEngine === 'redis');
	let showSystemDbs = $state(false);
	$effect(() => {
		void dbStore.selectedConnectionId;
		showSystemDbs = false;
	});
	const mongoHasSystemDbs = $derived(
		isMongodb &&
			dbStore.availableDatabases.some((d) => isSystemDatabase(d)) &&
			dbStore.availableDatabases.some((d) => !isSystemDatabase(d))
	);

	const dbOptions = $derived.by<DropdownOption<string>[]>(() => {
		const engine = activeEngine;
		const isMongo = engine === 'mongodb';
		const isRedisEngine = engine === 'redis';
		const omitNoDbSentinel =
			engine === 'mongodb' || engine === 'redis' || engine === 'sqlite' || engine === 'libsql';
		const hideSystem =
			isMongo &&
			mongoHasSystemDbs &&
			!showSystemDbs &&
			!(dbStore.selectedDatabase && isSystemDatabase(dbStore.selectedDatabase));
		const seen = new Set<string>();
		const rawNames: string[] = [];
		for (const dbName of dbStore.availableDatabases) {
			if (!dbName || seen.has(dbName)) continue;
			if (hideSystem && isSystemDatabase(dbName)) continue;
			seen.add(dbName);
			rawNames.push(dbName);
		}
		if (dbStore.selectedDatabase && !seen.has(dbStore.selectedDatabase)) {
			if (!hideSystem || !isSystemDatabase(dbStore.selectedDatabase)) {
				rawNames.push(dbStore.selectedDatabase);
			}
		}
		if (isMongo) {
			rawNames.sort((a, b) => {
				const aSys = isSystemDatabase(a) ? 1 : 0;
				const bSys = isSystemDatabase(b) ? 1 : 0;
				if (aSys !== bSys) return aSys - bSys;
				return a.localeCompare(b);
			});
		}
		const opts: DropdownOption<string>[] = omitNoDbSentinel
			? []
			: [{ value: NO_DB_SENTINEL, label: '(server · no db)' }];
		for (const dbName of rawNames) {
			let label = dbName;
			if (isMongo && isSystemDatabase(dbName)) {
				label = `${dbName} (system)`;
			} else if (isRedisEngine) {
				const count =
					dbName === dbStore.selectedDatabase && dbStore.tables[0]?.rowEstimate != null
						? dbStore.tables[0].rowEstimate
						: null;
				label = count != null ? `db${dbName} (${count} keys)` : `db${dbName}`;
			}
			opts.push({
				value: dbName,
				label
			});
		}
		return opts;
	});
	const studioTabs = $derived<readonly SegmentOption<StudioTab>[]>(
		isMongodb
			? [
					{ value: 'tables', label: 'Collections' },
					{ value: 'sql-console', label: 'Query Console' }
				]
			: STUDIO_TABS
	);
	const dbDdlSupported = $derived(supportsDatabaseDdl(activeEngine) && !dbStore.isReadOnly);
	const selectedIsSystemDb = $derived(
		Boolean(dbStore.selectedDatabase && isSystemDatabase(dbStore.selectedDatabase))
	);
	const unsupportedDbReason = $derived(
		dbStore.isReadOnly
			? 'This connection is read-only.'
			: activeEngine === 'sqlite'
			? 'SQLite uses a single local file; creating or dropping databases is not supported.'
			: activeEngine === 'libsql'
				? 'Turso / libSQL instances expose a single main database; create or drop databases via Turso CLI or a new container.'
				: activeEngine === 'redis'
					? 'Redis uses numbered keyspace slots (0-15); creating or dropping databases is not supported.'
					: ''
	);

	let ddlConfirmText = $state<string>('');
	let ddlConfirmCascade = $state<boolean>(false);
	let ddlConfirmInputEl = $state<HTMLInputElement | null>(null);
	let ddlConfirmBtnEl = $state<HTMLButtonElement | null>(null);

	$effect(() => {
		const pending = dbStore.pendingDdlConfirm;
		if (!pending) return;
		ddlConfirmText = '';
		ddlConfirmCascade = false;
		const unregister = navStore.registerOverlay(
			'db-ddl-confirm-modal',
			OVERLAY_PRIORITY.CONFIRM_DIALOG,
			() => dbStore.closeDdlConfirm()
		);
		void tick().then(() => {
			if (pending.kind === 'truncate-table') {
				ddlConfirmBtnEl?.focus();
			} else {
				ddlConfirmInputEl?.focus();
			}
		});
		return unregister;
	});

	onMount(() => {
		void dbStore.refreshConnections(true);
		return dbStore.subscribeConnectionEvents();
	});

	let wasEngineOnline = false;
	$effect(() => {
		const isOnline = engineStore.engineOnline;
		if (isOnline && !wasEngineOnline) {
			void dbStore.refreshConnections(true);
		}
		wasEngineOnline = isOnline;
	});

	function handleDbChange(nextVal: string): void {
		const nextDb = nextVal === NO_DB_SENTINEL ? '' : nextVal;
		void dbStore.selectDatabase(nextDb);
	}

	function handleWindowKeydown(event: KeyboardEvent): void {
		if (event.defaultPrevented || event.key !== 'Escape') return;
		if (
			navStore.cmdkOpen ||
			navStore.activeConfirm ||
			dbStore.connectionModalOpen ||
			dbStore.createTableModalOpen ||
			dbStore.createDatabaseModalOpen ||
			dbStore.importModalOpen ||
			dbStore.pendingDdlConfirm
		) {
			return;
		}
		const target = event.target as HTMLElement | null;
		const tag = target?.tagName ?? '';
		if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
		if (dbStore.studioTab === 'tables' && dbStore.inspectorMode === 'new-row') {
			dbStore.discardRowChanges();
		}
	}

	async function handleDdlConfirmSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		const pending = dbStore.pendingDdlConfirm;
		if (!pending || dbStore.executingDdl) return;
		if (pending.kind !== 'truncate-table' && ddlConfirmText.trim() !== pending.targetName) {
			return;
		}
		await dbStore.confirmDdlAction(ddlConfirmText.trim(), ddlConfirmCascade);
	}
</script>

<svelte:window onkeydown={handleWindowKeydown} />

<PageHeader title="Databases" description="Table browser and SQL console for local databases.">
	{#snippet actions()}
		<SegmentedControl
			options={studioTabs}
			bind:value={dbStore.studioTab}
			ariaLabel="Database Studio view"
		/>
	{/snippet}
</PageHeader>

<div class="flex flex-1 flex-col min-w-0 min-h-0 h-full overflow-hidden">
	{#if dbStore.studioTab === 'tables'}
		<!-- Table Browser Context Bar -->
		<div
			class="px-6 md:px-10 py-2.5 bg-[var(--k-surface-sub)] border-b border-[var(--k-border)] flex flex-wrap items-center justify-between gap-3 shrink-0"
		>
			<div class="flex flex-wrap items-center gap-2.5 min-w-0">
				<div
					class="inline-flex items-center h-8 rounded-[8px] bg-[var(--k-surface)] border border-[var(--k-border)] shadow-[var(--k-shadow)] divide-x divide-[var(--k-border)] overflow-hidden"
				>
					<div class="h-full inline-flex items-center">
						<CustomDropdown
							options={connectionOptions}
							value={dbStore.selectedConnectionId}
							placeholder={dbStore.loadingConnections ? 'Scanning…' : 'Select connection'}
							ariaLabel="Database connection"
							variant="inline"
							onchange={(id) => void dbStore.selectConnection(id)}
						/>
					</div>

					{#if dbStore.activeConnection}
						<div class="h-full inline-flex items-center pl-2.5">
							<span
								class="text-[11px] font-semibold uppercase tracking-wider text-[var(--k-muted)] select-none"
							>
								DB
							</span>
							<CustomDropdown
								options={dbOptions}
								value={activeDbValue}
								placeholder="(server · no db)"
								ariaLabel="Database name"
								variant="inline"
								class="!pl-2"
								onchange={handleDbChange}
							/>
						</div>
					{/if}

					<button
						type="button"
						onclick={() => dbStore.openNewConnectionModal()}
						title="Add local or custom database connection"
						aria-label="Add manual database connection"
						class="px-2.5 h-full inline-flex items-center justify-center text-[var(--k-muted)] hover:text-[var(--k-text)] hover:bg-[var(--k-surface-hover)] transition-colors cursor-pointer"
					>
						<svg
							width="12"
							height="12"
							viewBox="0 0 24 24"
							fill="none"
							stroke="currentColor"
							stroke-width="2.2"
						>
							<line x1="12" y1="5" x2="12" y2="19" />
							<line x1="5" y1="12" x2="19" y2="12" />
						</svg>
					</button>
				</div>

				{#if mongoHasSystemDbs}
					<button
						type="button"
						aria-pressed={showSystemDbs}
						title="Toggle MongoDB system databases (admin, config, local)"
						onclick={() => {
							showSystemDbs = !showSystemDbs;
						}}
						class="h-7 px-2 rounded-[6px] border border-[var(--k-border)] text-[11px] transition-colors cursor-pointer {showSystemDbs
							? 'bg-[var(--k-row-selected)] text-[var(--k-text)] font-medium'
							: 'bg-[var(--k-surface)] text-[var(--k-muted)] hover:text-[var(--k-text)] hover:bg-[var(--k-surface-hover)]'}"
					>
						System DBs
					</button>
				{/if}

				{#if dbStore.activeConnection}
					<span class="text-[12px] text-[var(--k-muted)]">
						{formatEngineDisplay(dbStore.activeConnection.engine)}
					</span>
				{/if}

				{#if dbStore.activeConnection}
					{@const current = dbStore.activeConnection}
					<button
						type="button"
						aria-pressed={dbStore.isReadOnly}
						title={dbStore.isReadOnly
							? 'Keel blocks every change through this connection. Click to allow changes.'
							: 'Block every change through this connection'}
						onclick={() => void dbStore.setReadOnly(current, !dbStore.isReadOnly)}
						class="inline-flex h-7 items-center gap-1.5 rounded-[6px] border border-[var(--k-border)] px-2 text-[11px] transition-colors cursor-pointer {dbStore.isReadOnly
							? 'bg-[var(--k-paused-bg)] font-medium text-[var(--k-paused)]'
							: 'bg-[var(--k-surface)] text-[var(--k-muted)] hover:text-[var(--k-text)] hover:bg-[var(--k-surface-hover)]'}"
					>
						{#if dbStore.isReadOnly}<Lock size={11} />{:else}<LockOpen size={11} />{/if}
						Read-only
					</button>
				{/if}

				{#if activeIsManual && dbStore.activeConnection}
					{@const currentManual = dbStore.activeConnection}
					<div class="flex items-center gap-1">
						<button
							type="button"
							title="Edit manual connection"
							aria-label="Edit manual connection"
							class="k-pane-toggle"
							onclick={() => dbStore.openEditConnectionModal(currentManual)}
						>
							<Pencil size={12} />
						</button>
						<button
							type="button"
							title="Remove manual connection"
							aria-label="Remove manual connection"
							class="k-pane-toggle text-[var(--k-danger)] hover:bg-[var(--k-danger-bg)]"
							onclick={() => void dbStore.deleteManualConnection(currentManual)}
						>
							<Trash2 size={12} />
						</button>
					</div>
				{/if}
			</div>

			{#if dbStore.activeConnection && dbStore.connectionStatus === 'connected'}
				<div class="flex items-center gap-1.5 shrink-0">
					<button
						type="button"
						disabled={!dbDdlSupported}
						title={dbDdlSupported ? 'Create a new database' : unsupportedDbReason}
						aria-label="Create database"
						onclick={() => dbStore.openCreateDatabaseModal()}
						class="k-btn btn-calm h-7 px-2.5 text-[11.5px]"
					>
						<Plus size={12} />
						<span>Database</span>
					</button>
					<button
						type="button"
						disabled={!dbDdlSupported || !dbStore.selectedDatabase || selectedIsSystemDb}
						title={!dbDdlSupported
							? unsupportedDbReason
							: !dbStore.selectedDatabase
								? 'Select a database to drop'
								: selectedIsSystemDb
									? `System database "${dbStore.selectedDatabase}" is protected and cannot be dropped.`
									: `Drop database "${dbStore.selectedDatabase}"`}
						aria-label="Drop database"
						onclick={() => dbStore.requestDropDatabase(dbStore.selectedDatabase)}
						class="k-btn btn-danger h-7 px-2.5 text-[11.5px]"
					>
						<Trash2 size={12} />
						<span>Drop Database</span>
					</button>
				</div>
			{/if}
		</div>
	{/if}

	<!-- Main Workspace -->
	{#if (!dbStore.hasLoadedConnections || dbStore.loadingConnections) && dbStore.connections.length === 0}
		<div class="flex min-h-0 flex-1 bg-[var(--k-surface)]">
			<div class="hidden w-[220px] shrink-0 border-r border-[var(--k-border)] bg-[var(--k-surface-sub)] p-3 md:block">
				<SkeletonRows variant="list" rows={7} />
			</div>
			<div class="min-w-0 flex-1 p-5">
				<SkeletonRows variant="table" rows={7} columns={5} />
			</div>
		</div>
	{:else if !dbStore.activeConnection}
		<EmptyState
			class="bg-[var(--k-surface)]"
			title={dbStore.connections.length === 0
				? 'No databases discovered yet'
				: 'Select a database to start browsing'}
			description="Keel automatically discovers PostgreSQL, MySQL, MariaDB, Turso / libSQL, MongoDB, and Redis containers from your local Docker Engine, or you can add a manual connection profile."
		>
			{#snippet icon()}
				<Database size={20} />
			{/snippet}
			{#snippet actions()}
				<button
					type="button"
					class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
					onclick={() => dbStore.openNewConnectionModal()}
				>
					<Plus size={14} />
					Add Connection
				</button>
				<button
					type="button"
					class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
					disabled={dbStore.loadingConnections}
					onclick={() => void dbStore.refreshConnections(true)}
				>
					<RefreshCw size={13} class={dbStore.loadingConnections ? 'animate-spin' : ''} />
					Rescan Containers
				</button>
			{/snippet}
		</EmptyState>
	{:else if dbStore.connectionStatus === 'stopped-container' || dbStore.connectionStatus === 'starting-container'}
		<EmptyState
			class="bg-[var(--k-surface)]"
			tone="paused"
			title={`Container ${dbStore.activeConnection.name} is stopped`}
			description={`Start this ${formatEngineDisplay(dbStore.activeConnection.engine)} container to browse schemas, inspect rows, and run queries.`}
		>
			{#snippet icon()}
				<Database size={20} />
			{/snippet}
			{#snippet actions()}
				<button
					type="button"
					class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
					disabled={dbStore.connectionStatus === 'starting-container'}
					onclick={() => void dbStore.startStoppedContainerAndConnect()}
				>
					{#if dbStore.connectionStatus === 'starting-container'}
						<Loader2 size={14} class="animate-spin" />
						Starting &amp; Connecting…
					{:else}
						<Play size={14} />
						Start Container
					{/if}
				</button>
			{/snippet}
		</EmptyState>
	{:else if dbStore.connectionStatus === 'connecting'}
		<div class="flex-1 flex flex-col items-center justify-center gap-2.5 p-8 text-center bg-[var(--k-surface)]">
			<Loader2 size={20} class="animate-spin text-[var(--k-muted)]" />
			<p class="text-[13px] font-medium text-[var(--k-text)]">
				Connecting to <span class="font-keel-code">{dbStore.activeConnection.name}</span>…
			</p>
		</div>
	{:else if dbStore.connectionStatus === 'error'}
		<div class="flex-1 flex flex-col items-center justify-center gap-3 p-8 text-center bg-[var(--k-surface)]">
			<span
				class="flex h-11 w-11 items-center justify-center rounded-xl bg-[var(--k-danger-bg)] text-[var(--k-danger)]"
			>
				<AlertTriangle size={20} />
			</span>
			<div class="max-w-[440px]">
				<h2 class="text-[14px] font-semibold text-[var(--k-text)]">
					Could not connect to <span class="font-keel-code">{dbStore.activeConnection.name}</span>
				</h2>
				<p class="mt-1 text-[12.5px] text-[var(--k-muted)]">
					{dbStore.connectionError?.message ?? 'Check connection settings and try again.'}
				</p>
				{#if dbStore.connectionError?.detail}
					<p
						class="mt-2 rounded-[7px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-3 py-2 text-left font-keel-code text-[11px] break-words text-[var(--k-muted)]"
					>
						{dbStore.connectionError.detail}
					</p>
				{/if}
			</div>
			<div class="mt-1 flex items-center gap-2">
				<button
					type="button"
					class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
					onclick={() => void dbStore.connectSelected()}
				>
					<RefreshCw size={13} />
					Retry Connection
				</button>
				{#if activeIsManual && dbStore.activeConnection}
					{@const editTarget = dbStore.activeConnection}
					<button
						type="button"
						class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
						onclick={() => dbStore.openEditConnectionModal(editTarget)}
					>
						<Pencil size={13} />
						Edit Credentials
					</button>
				{/if}
			</div>
		</div>
	{:else if dbStore.studioTab === 'sql-console'}
		<SqlConsole />
	{:else}
		{@const hasRowContext = Boolean(
			dbStore.selectedTable &&
				dbStore.tableSubTab === 'data' &&
				(dbStore.inspectorMode === 'new-row' ||
					(dbStore.rowPage !== null && dbStore.rowPage.rows.length > 0))
		)}
		<!-- 3-Pane Table Browser -->
		<SplitPane
			direction="horizontal"
			secondarySide="start"
			bind:secondarySize={dbStore.schemaPaneWidth}
			bind:collapsed={dbStore.schemaPaneCollapsed}
			collapsible={true}
			showCollapsedRail={true}
			collapseLabel="Hide Tables Sidebar"
			expandLabel="Show Tables Sidebar"
			minSize={160}
			maxSize={360}
			storageKey="keel.db.schemaPaneWidth"
		>
			{#snippet secondary()}
				<SchemaTree />
			{/snippet}

			{#snippet primary()}
				{#if dbStore.inspectorDock === 'bottom'}
					<SplitPane
						direction="vertical"
						secondarySide="end"
						bind:secondarySize={dbStore.inspectorPaneHeight}
						collapsible={true}
						showCollapsedRail={hasRowContext}
						collapsed={!dbStore.showRightInspector}
						onToggleCollapse={() => {
							dbStore.inspectorPaneCollapsed = !dbStore.inspectorPaneCollapsed;
						}}
						collapseLabel="Hide Row Inspector"
						expandLabel="Show Row Inspector"
						minSize={180}
						maxSize={440}
						storageKey="keel.db.inspectorPaneHeight"
						secondaryClass="border-t border-[var(--k-border)]"
					>
						{#snippet primary()}
							<DataGrid />
						{/snippet}

						{#snippet secondary()}
							<RowInspector />
						{/snippet}
					</SplitPane>
				{:else}
					<SplitPane
						direction="horizontal"
						secondarySide="end"
						bind:secondarySize={dbStore.inspectorPaneWidth}
						collapsible={true}
						showCollapsedRail={hasRowContext}
						collapsed={!dbStore.showRightInspector}
						onToggleCollapse={() => {
							dbStore.inspectorPaneCollapsed = !dbStore.inspectorPaneCollapsed;
						}}
						collapseLabel="Hide Row Inspector"
						expandLabel="Show Row Inspector"
						minSize={220}
						maxSize={480}
						storageKey="keel.db.inspectorPaneWidth"
					>
						{#snippet primary()}
							<DataGrid />
						{/snippet}

						{#snippet secondary()}
							<RowInspector />
						{/snippet}
					</SplitPane>
				{/if}
			{/snippet}
		</SplitPane>
	{/if}
</div>

<ConnectionModal />
<CreateDatabaseModal />
<CreateTableModal />

{#if dbStore.pendingDdlConfirm}
	{@const pending = dbStore.pendingDdlConfirm}
	{@const isTruncate = pending.kind === 'truncate-table'}
	{@const isDropDb = pending.kind === 'drop-database'}
	{@const isDropTable = pending.kind === 'drop-table'}
	{@const needsTypedName = !isTruncate}
	{@const confirmMatch = !needsTypedName || ddlConfirmText.trim() === pending.targetName}
	{@const effectiveSql =
		isDropTable && activeEngine === 'postgres' && ddlConfirmCascade
			? pending.sqlPreview.replace(/;$/, ' CASCADE;')
			: pending.sqlPreview}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div
		class="k-modal-backdrop z-[100] px-4"
		onclick={(e) => {
			if (e.target === e.currentTarget && !dbStore.executingDdl) {
				dbStore.closeDdlConfirm();
			}
		}}
	>
		<div
			role="alertdialog"
			aria-modal="true"
			aria-labelledby="ddl-confirm-title"
			class="k-modal w-full max-w-[460px] overflow-hidden flex flex-col max-h-[86vh]"
		>
			<div class="px-5 py-4 border-b border-[var(--k-border)] flex items-start justify-between gap-3">
				<div>
					<h2 id="ddl-confirm-title" class="text-[15.5px] font-bold tracking-tight">
						{#if isTruncate}
							Truncate {isMongodb ? 'collection' : 'table'} "{pending.targetName}"?
						{:else if isDropDb}
							Drop database "{pending.targetName}"?
						{:else}
							Drop {isMongodb ? 'collection' : 'table'} "{pending.targetName}"?
						{/if}
					</h2>
					<p class="text-[12.5px] text-[var(--k-muted)] mt-0.5 leading-relaxed">
						{#if isTruncate}
							This removes all {isMongodb ? 'documents from the collection' : 'rows from the table while preserving its structure'}. This action cannot be undone.
						{:else if isDropDb}
							This permanently deletes the database and all of its {isMongodb ? 'collections and documents' : 'tables, schemas, and data'}.
						{:else}
							This permanently deletes the {isMongodb ? 'collection and all of its documents and indexes' : 'table and all of its rows, indexes, and constraints'}.
						{/if}
					</p>
				</div>
				<button
					type="button"
					aria-label="Close modal"
					disabled={dbStore.executingDdl}
					onclick={() => dbStore.closeDdlConfirm()}
					class="w-7 h-7 rounded-[7px] flex items-center justify-center text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] shrink-0 cursor-pointer"
				>
					<svg
						width="12"
						height="12"
						viewBox="0 0 12 12"
						fill="none"
						stroke="currentColor"
						stroke-width="1.4"
						stroke-linecap="round"
					>
						<path d="M2 2l8 8M10 2l-8 8" />
					</svg>
				</button>
			</div>

			<form onsubmit={handleDdlConfirmSubmit} class="flex min-h-0 flex-1 flex-col">
				<div class="p-5 space-y-3.5 overflow-y-auto k-vscroll text-[12.5px]">
					<div class="space-y-1">
						<div class="flex items-center justify-between gap-2">
							<span class="text-[11.5px] text-[var(--k-muted)]">Statement</span>
							<CopySqlButton text={effectiveSql} ariaLabel="Copy SQL statement" />
						</div>
						<pre
							class="p-2.5 rounded-[7px] bg-[var(--k-surface-sub-solid)] border border-[var(--k-border)] font-keel-code text-[11.5px] text-[var(--k-text)] overflow-x-auto whitespace-pre-wrap break-all">{effectiveSql}</pre>
					</div>

					{#if isDropTable && activeEngine === 'postgres'}
						<div class="flex items-center justify-between gap-3 py-1">
							<div>
								<span class="block text-[12px] text-[var(--k-text)]">CASCADE</span>
								<span class="block text-[11px] text-[var(--k-muted)]">
									Also drop objects referencing this table (e.g. foreign keys, views)
								</span>
							</div>
							<ToggleSwitch bind:checked={ddlConfirmCascade} ariaLabel="Drop table cascade" />
						</div>
					{/if}

					{#if needsTypedName}
						<div class="space-y-1">
							<label for="ddl-confirm-input" class="block text-[11.5px] text-[var(--k-muted)]">
								Type <span class="font-keel-code font-semibold text-[var(--k-text)]">{pending.targetName}</span> to confirm
							</label>
							<input
								bind:this={ddlConfirmInputEl}
								id="ddl-confirm-input"
								type="text"
								required
								bind:value={ddlConfirmText}
								placeholder={pending.targetName}
								class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12.5px] outline-none focus:border-[var(--k-danger)]"
							/>
						</div>
					{/if}

					{#if dbStore.ddlError}
						<div
							role="alert"
							class="flex items-start gap-2 rounded-[7px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3 py-2 text-[12px] text-[var(--k-danger)]"
						>
							<AlertCircle size={14} class="mt-0.5 shrink-0" />
							<span class="min-w-0 flex-1 break-words">{dbStore.ddlError}</span>
						</div>
					{/if}
				</div>

				<div
					class="px-5 py-3.5 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] flex items-center justify-end gap-2 shrink-0"
				>
					<button
						type="button"
						disabled={dbStore.executingDdl}
						onclick={() => dbStore.closeDdlConfirm()}
						class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
					>
						Cancel
					</button>
					<button
						bind:this={ddlConfirmBtnEl}
						type="submit"
						disabled={!confirmMatch || dbStore.executingDdl}
						class="k-btn btn-danger px-3.5 py-1.5 text-[12.5px]"
					>
						{#if dbStore.executingDdl}
							Executing…
						{:else if isTruncate}
							Truncate Table
						{:else if isDropDb}
							Drop Database
						{:else}
							Drop Table
						{/if}
					</button>
				</div>
			</form>
		</div>
	</div>
{/if}
