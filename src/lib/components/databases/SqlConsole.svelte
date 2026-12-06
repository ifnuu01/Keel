<script lang="ts">
	import { GitBranch, History, Upload } from 'lucide-svelte';
	import ImportDataModal from '$lib/components/databases/ImportDataModal.svelte';
	import SchemaTree from '$lib/components/databases/SchemaTree.svelte';
	import SqlCodeEditor from '$lib/components/databases/SqlCodeEditor.svelte';
	import SqlExplainPanel from '$lib/components/databases/SqlExplainPanel.svelte';
	import SqlHistoryPanel from '$lib/components/databases/SqlHistoryPanel.svelte';
	import SqlResultGrid from '$lib/components/databases/SqlResultGrid.svelte';
	import SqlTabBar from '$lib/components/databases/SqlTabBar.svelte';
	import CustomDropdown, { type DropdownOption } from '$lib/components/shared/CustomDropdown.svelte';
	import SplitPane from '$lib/components/shared/SplitPane.svelte';
	import type { DbEngine, ExplainMode } from '$lib/ipc/contracts';
	import { dbStore, isSystemDatabase } from '$lib/stores/databases.svelte';
	import { sqlConsoleStore } from '$lib/stores/sqlConsole.svelte';

	const NO_DB_SENTINEL = '__keel_no_db__';

	const activeEngine = $derived(dbStore.activeConnection?.engine ?? null);
	const isMongodb = $derived(activeEngine === 'mongodb');
	const isRedis = $derived(activeEngine === 'redis');

	const rowLimitOptions = $derived<DropdownOption<string>[]>(
		isMongodb
			? [
					{ value: '100', label: '100 docs' },
					{ value: '500', label: '500 docs' },
					{ value: '1000', label: '1,000 docs' },
					{ value: '5000', label: '5,000 docs' },
					{ value: '10000', label: '10,000 docs' }
				]
			: [
					{ value: '100', label: '100 rows' },
					{ value: '500', label: '500 rows' },
					{ value: '1000', label: '1,000 rows' },
					{ value: '5000', label: '5,000 rows' },
					{ value: '10000', label: '10,000 rows' }
				]
	);

	let editorRef = $state<{ focusEditor: () => void } | null>(null);
	let resultPaneHeight = $state<number>(260);
	let resultCollapsed = $state<boolean>(false);
	let resultMaximized = $state<boolean>(false);

	$effect(() => {
		if (resultCollapsed && resultMaximized) {
			resultMaximized = false;
		}
	});

	function formatEngineLabel(engine: DbEngine): string {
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

	// Ensure active connection always has at least one SQL tab initialized and column cache warmed
	$effect(() => {
		const conn = dbStore.activeConnection;
		if (conn && dbStore.connectionStatus === 'connected') {
			sqlConsoleStore.syncForConnection(conn);
			if (dbStore.tables.length > 0) {
				void dbStore.ensureTableColumnsLoaded();
			}
		}
	});

	const connTabs = $derived(
		dbStore.activeConnection ? sqlConsoleStore.tabsForConnection(dbStore.activeConnection.id) : []
	);
	const activeTab = $derived(sqlConsoleStore.activeTab);
	const selectedSlice = $derived(activeTab ? sqlConsoleStore.getSelectedSlice(activeTab) : '');
	const hasSelection = $derived(selectedSlice.length > 0);
	const engineLabel = $derived(
		dbStore.activeConnection ? formatEngineLabel(dbStore.activeConnection.engine) : 'SQL'
	);

	const connectionOptions = $derived<DropdownOption<string>[]>(
		dbStore.connections.map((conn) => ({
			value: conn.id,
			label: conn.engine === 'sqlite' && !conn.port ? conn.name : `${conn.name} · :${conn.port}`,
			dot: conn.containerRunning ? 'bg-[var(--k-running)]' : 'bg-[var(--k-paused)]'
		}))
	);

	const databaseOptions = $derived.by<DropdownOption<string>[]>(() => {
		const engine = activeEngine;
		const omitNoDb =
			engine === 'mongodb' || engine === 'redis' || engine === 'sqlite' || engine === 'libsql';
		const seen = new Set<string>();
		const rawNames: string[] = [];

		for (const db of sqlConsoleStore.availableDatabases) {
			if (!db || seen.has(db)) continue;
			seen.add(db);
			rawNames.push(db);
		}

		const tabDb = activeTab?.dbName;
		if (tabDb && !seen.has(tabDb)) {
			rawNames.push(tabDb);
		}

		if (engine === 'mongodb') {
			rawNames.sort((a, b) => {
				const aSys = isSystemDatabase(a) ? 1 : 0;
				const bSys = isSystemDatabase(b) ? 1 : 0;
				if (aSys !== bSys) return aSys - bSys;
				return a.localeCompare(b);
			});
		}

		const opts: DropdownOption<string>[] = omitNoDb
			? []
			: [
					{
						value: NO_DB_SENTINEL,
						label: '(server · no db)'
					}
				];

		for (const db of rawNames) {
			let label = db;
			if (engine === 'mongodb' && isSystemDatabase(db)) {
				label = `${db} (system)`;
			} else if (engine === 'redis') {
				label = `db${db}`;
			}
			opts.push({ value: db, label });
		}

		return opts;
	});

	const mongoTemplates = $derived.by(() => {
		const coll = dbStore.selectedTable?.name || dbStore.tables[0]?.name || 'products';
		return [
			{
				label: 'Find',
				snippet: `db.${coll}.find({}).sort({ _id: -1 }).limit(25)`
			},
			{
				label: 'Aggregate',
				snippet: `db.${coll}.aggregate([\n  { $match: {} },\n  { $limit: 25 }\n])`
			},
			{
				label: 'Count',
				snippet: `db.${coll}.countDocuments({})`
			},
			{
				label: 'Insert',
				snippet: `db.${coll}.insertOne({\n  name: "sample",\n  createdAt: "${new Date().toISOString().slice(0, 10)}"\n})`
			},
			{
				label: 'Update',
				snippet: `db.${coll}.updateOne(\n  { _id: "" },\n  { $set: { updated: true } }\n)`
			}
		];
	});

	function applyMongoTemplate(snippet: string): void {
		sqlConsoleStore.insertSqlIntoActiveTab(snippet, 'replace');
		queueMicrotask(() => editorRef?.focusEditor());
	}

	const activeDbDropdownValue = $derived(activeTab?.dbName ?? NO_DB_SENTINEL);

	const scopeLabel = $derived.by(() => {
		const conn = dbStore.activeConnection;
		if (!conn) return '';
		const base = conn.port ? `${conn.name}:${conn.port}` : conn.name;
		return activeTab?.dbName ? `${base}/${activeTab.dbName}` : base;
	});

	function handleNewTab(): void {
		if (!dbStore.activeConnection) return;
		sqlConsoleStore.newTab(dbStore.activeConnection);
		queueMicrotask(() => editorRef?.focusEditor());
	}

	function handleCloseTab(tabId: string): void {
		sqlConsoleStore.closeTab(tabId, dbStore.activeConnection);
	}

	function handleRun(): void {
		if (!activeTab || !dbStore.activeConnection) return;
		resultCollapsed = false;
		void sqlConsoleStore.runTabSql(activeTab.id, dbStore.activeConnection);
	}

	function handleExplain(mode: ExplainMode = 'plan'): void {
		if (!activeTab || !dbStore.activeConnection) return;
		resultCollapsed = false;
		void sqlConsoleStore.explainTabSql(activeTab.id, dbStore.activeConnection, mode);
	}

	function handleCancel(): void {
		if (!activeTab || !activeTab.running) return;
		void sqlConsoleStore.cancelTabSql(activeTab.id);
	}

	function handleToggleTransaction(): void {
		if (!activeTab || activeTab.running) return;
		sqlConsoleStore.setTabTxMode(
			activeTab.id,
			activeTab.txMode === 'transaction' ? 'auto' : 'transaction'
		);
	}

	function handleRowLimitChange(nextValue: string): void {
		if (!activeTab || activeTab.running) return;
		const parsed = Number.parseInt(nextValue, 10);
		if (!Number.isNaN(parsed)) {
			sqlConsoleStore.setTabRowLimit(activeTab.id, parsed);
		}
	}

	function handleTabDbChange(nextValue: string): void {
		if (!activeTab || !dbStore.activeConnection) return;
		const nextDb = nextValue === NO_DB_SENTINEL ? null : nextValue;
		void sqlConsoleStore.setTabDatabase(activeTab.id, dbStore.activeConnection.id, nextDb);
	}

	function handleWindowKeydown(event: KeyboardEvent): void {
		if (!dbStore.activeConnection) return;
		const key = event.key.toLowerCase();

		if ((event.ctrlKey || event.altKey) && !event.shiftKey && key === 't') {
			event.preventDefault();
			handleNewTab();
			return;
		}

		if ((event.ctrlKey || event.altKey) && !event.shiftKey && key === 'w') {
			if (!activeTab) return;
			event.preventDefault();
			handleCloseTab(activeTab.id);
		}
	}
</script>

<svelte:window onkeydown={handleWindowKeydown} />

<div class="flex flex-1 flex-col min-w-0 min-h-0 h-full overflow-hidden">
	<SqlTabBar
		tabs={connTabs}
		activeTabId={sqlConsoleStore.activeTabId}
		onSelect={(id) => sqlConsoleStore.selectTab(id)}
		onNew={handleNewTab}
		onClose={handleCloseTab}
		onRename={(id, title) => sqlConsoleStore.renameTab(id, title)}
	/>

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
			<SchemaTree
				mode="sql"
				activeDbName={activeTab?.dbName ?? null}
				databases={sqlConsoleStore.availableDatabases}
				onSelectDatabase={(db) => handleTabDbChange(db)}
				onOpenTable={(tbl) => void dbStore.openTableFromSql(tbl)}
			/>
		{/snippet}

		{#snippet primary()}
			<div class="flex-1 flex flex-col min-w-0 min-h-0 h-full bg-[var(--k-surface)]">
				<!-- Per-Tab Connection & Query Actions -->
				<div
					class="px-5 py-2.5 border-b border-[var(--k-border)] bg-[var(--k-surface)] flex flex-wrap items-center justify-between gap-3 shrink-0"
				>
					<div class="flex flex-wrap items-center gap-2.5 min-w-0">
						<div
							class="inline-flex items-center h-8 rounded-[8px] bg-[var(--k-surface-sub)] border border-[var(--k-border)] divide-x divide-[var(--k-border)] overflow-hidden"
						>
							<div class="h-full inline-flex items-center">
								<CustomDropdown
									options={connectionOptions}
									value={dbStore.selectedConnectionId}
									placeholder="Select connection"
									ariaLabel="Database connection"
									variant="inline"
									onchange={(id) => void dbStore.selectConnection(id)}
								/>
							</div>

							<div class="h-full inline-flex items-center pl-2.5">
								<span
									class="text-[11px] font-semibold uppercase tracking-wider text-[var(--k-muted)] select-none"
								>
									DB
								</span>
								<CustomDropdown
									options={databaseOptions}
									value={activeDbDropdownValue}
									placeholder="(server · no db)"
									ariaLabel="Active tab database context"
									variant="inline"
									class="!pl-2"
									disabled={!activeTab || activeTab.running}
									onchange={handleTabDbChange}
								/>
							</div>

							<button
								type="button"
								onclick={() => dbStore.openNewConnectionModal()}
								title="Add Database Connection"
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

						<span class="text-[12px] text-[var(--k-muted)]">{engineLabel}</span>
					</div>

					<div class="flex flex-wrap items-center gap-2">
						{#if activeTab && dbStore.activeConnection?.engine !== 'redis' && dbStore.activeConnection?.engine !== 'mongodb'}
							<button
								type="button"
								aria-pressed={activeTab.txMode === 'transaction'}
								disabled={activeTab.running}
								onclick={handleToggleTransaction}
								title="Wrap all statements in a transaction and roll back on error"
								class="k-btn h-8 px-2.5 text-[12px] {activeTab.txMode === 'transaction'
									? 'border-[var(--k-accent)] bg-[var(--k-accent-soft)] text-[var(--k-accent)]'
									: 'btn-calm'}"
							>
								<span
									class="inline-block h-1.5 w-1.5 rounded-full {activeTab.txMode === 'transaction'
										? 'bg-[var(--k-accent)]'
										: 'bg-[var(--k-muted)]/50'}"
								></span>
								<span>Run as transaction</span>
							</button>
						{/if}

						{#if activeTab?.running && activeTab.scriptProgress}
					{@const prog = activeTab.scriptProgress}
					{@const pct = prog.total > 0 ? Math.min(100, Math.round((prog.done / prog.total) * 100)) : 0}
					<div
						class="px-5 py-2 border-b border-[var(--k-border)] bg-[var(--k-surface-sub)] flex items-center gap-3 text-[12px] shrink-0"
					>
						<span class="font-medium text-[var(--k-text)] shrink-0">
							{activeTab.cancelling ? 'Rolling back…' : 'Running script…'}
						</span>
						<div class="flex-1 h-1.5 rounded-full bg-[var(--k-border)] overflow-hidden min-w-[100px]">
							<div
								class="h-full bg-[var(--k-accent)] transition-all duration-150"
								style="width: {pct}%"
							></div>
						</div>
						<span class="tabular-nums text-[var(--k-muted)] shrink-0">
							{prog.done.toLocaleString()} / {prog.total.toLocaleString()} stmts · {prog.affectedRows.toLocaleString()} rows ({pct}%)
						</span>
					</div>
				{/if}

				{#if activeTab}
							<div
								class="inline-flex items-center h-8 rounded-[8px] bg-[var(--k-surface-sub)] border border-[var(--k-border)] pl-2.5 overflow-hidden"
							>
								<span
									class="text-[11px] font-semibold uppercase tracking-wider text-[var(--k-muted)] select-none"
								>
									Limit
								</span>
								<CustomDropdown
									options={rowLimitOptions}
									value={String(activeTab.rowLimit)}
									placeholder={isMongodb ? '1,000 docs' : '1,000 rows'}
									ariaLabel="Result row limit"
									variant="inline"
									class="!pl-1.5"
									disabled={activeTab.running}
									onchange={handleRowLimitChange}
								/>
							</div>
						{/if}

						<button
							type="button"
							aria-pressed={sqlConsoleStore.historyDrawerOpen}
							onclick={() => sqlConsoleStore.toggleHistoryDrawer()}
							title="Toggle Query History & Saved Snippets"
							class="k-btn h-8 px-2.5 text-[12px] {sqlConsoleStore.historyDrawerOpen
								? 'border-[var(--k-accent)] bg-[var(--k-accent-soft)] text-[var(--k-accent)]'
								: 'btn-calm'}"
						>
							<History size={13} />
							<span>History</span>
						</button>

						{#if !isMongodb && !isRedis}
							<button
								type="button"
								disabled={!activeTab || activeTab.running}
								onclick={() => {
									dbStore.importModalOpen = true;
								}}
								title="Import CSV or SQL file"
								class="k-btn btn-calm h-8 px-2.5 text-[12px]"
							>
								<Upload size={13} />
								<span>Import</span>
							</button>
						{/if}

						<button
							type="button"
							disabled={!activeTab || activeTab.running}
							onclick={() => {
								if (activeTab) {
									sqlConsoleStore.clearTabSql(activeTab.id);
									activeTab.result = null;
									activeTab.explainResult = null;
									activeTab.resultViewMode = 'results';
									activeTab.error = null;
								}
							}}
							class="k-btn btn-calm h-8 px-3 text-[12px]"
						>
							Clear
						</button>

						{#if dbStore.activeConnection?.engine !== 'redis' && dbStore.activeConnection?.engine !== 'mongodb'}
							<button
								type="button"
								disabled={!activeTab || activeTab.running || activeTab.explaining}
								onclick={() => handleExplain('plan')}
								title="Show execution plan (EXPLAIN)"
								class="k-btn btn-calm h-8 px-2.5 text-[12px]"
							>
								<GitBranch size={13} />
								<span>{activeTab?.explaining ? 'Explaining…' : 'Explain'}</span>
							</button>
						{/if}
						{#if activeTab?.running}
							<button
								type="button"
								disabled={activeTab.cancelling}
								onclick={handleCancel}
								class="k-btn btn-danger h-8 px-3 text-[12.5px]"
							>
								{activeTab.cancelling ? 'Cancelling…' : 'Cancel'}
							</button>
						{:else}
							<button
								type="button"
								disabled={!activeTab}
								onclick={handleRun}
								class="k-btn btn-primary h-8 px-3 text-[12.5px]"
							>
								{#if hasSelection}
									Run Selected
								{:else}
									Run Query
								{/if}
							</button>
						{/if}
					</div>
				</div>

				{#if activeTab?.running && activeTab.scriptProgress}
					{@const prog = activeTab.scriptProgress}
					{@const pct = prog.total > 0 ? Math.min(100, Math.round((prog.done / prog.total) * 100)) : 0}
					<div
						class="px-5 py-2 border-b border-[var(--k-border)] bg-[var(--k-surface-sub)] flex items-center gap-3 text-[12px] shrink-0"
					>
						<span class="font-medium text-[var(--k-text)] shrink-0">
							{activeTab.cancelling ? 'Rolling back…' : 'Running script…'}
						</span>
						<div class="flex-1 h-1.5 rounded-full bg-[var(--k-border)] overflow-hidden min-w-[100px]">
							<div
								class="h-full bg-[var(--k-accent)] transition-all duration-150"
								style="width: {pct}%"
							></div>
						</div>
						<span class="tabular-nums text-[var(--k-muted)] shrink-0">
							{prog.done.toLocaleString()} / {prog.total.toLocaleString()} stmts · {prog.affectedRows.toLocaleString()} rows ({pct}%)
						</span>
					</div>
				{/if}

				{#if activeTab}
					<SplitPane
						direction="horizontal"
						secondarySide="end"
						bind:secondarySize={sqlConsoleStore.historyDrawerWidth}
						collapsed={!sqlConsoleStore.historyDrawerOpen}
						collapsible={false}
						showCollapsedRail={false}
						minSize={260}
						maxSize={520}
						storageKey="keel.db.sqlHistoryWidth"
					>
						{#snippet primary()}
							<SplitPane
								direction="vertical"
								secondarySide="end"
								bind:secondarySize={resultPaneHeight}
								bind:collapsed={resultCollapsed}
								collapsible={true}
								showCollapsedRail={true}
								maximized={resultMaximized}
								collapseLabel="Hide Query Result"
								expandLabel="Show Query Result"
								minSize={140}
								maxSize={720}
								storageKey="keel.db.sqlResultHeight"
								primaryClass="p-4"
								secondaryClass="border-t border-[var(--k-border)] bg-[var(--k-surface-sub)]/50 p-4"
							>
								{#snippet primary()}
									<div class="flex flex-1 flex-col min-h-0 h-full gap-2">
										{#if isMongodb}
											<div
												class="flex flex-wrap items-center gap-1.5 px-1 shrink-0"
												role="toolbar"
												aria-label="MongoDB quick query templates"
											>
												<span class="text-[11px] font-medium text-[var(--k-muted)] mr-1">
													Templates:
												</span>
												{#each mongoTemplates as tpl (tpl.label)}
													<button
														type="button"
														disabled={activeTab.running}
														onclick={() => applyMongoTemplate(tpl.snippet)}
														class="h-6 px-2 rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] text-[11px] font-medium text-[var(--k-muted)] hover:text-[var(--k-text)] hover:bg-[var(--k-surface-hover)] transition-colors cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed"
													>
														{tpl.label}
													</button>
												{/each}
											</div>
										{/if}
										<SqlCodeEditor
											bind:this={editorRef}
											value={activeTab.sql}
											engine={activeEngine}
											{engineLabel}
											defaultDbHint={sqlConsoleStore.availableDatabases[0] ?? 'main'}
											cursorLine={activeTab.cursorLine}
											cursorCol={activeTab.cursorCol}
											disabled={activeTab.running}
											tables={dbStore.tables}
											columnsByTable={dbStore.columnsByTable}
											onChange={(nextSql, start, end) =>
												sqlConsoleStore.updateTabSql(activeTab.id, nextSql, start, end)}
											onSelectionChange={(start, end) =>
												sqlConsoleStore.updateTabSelection(activeTab.id, start, end)}
											onFormat={() => sqlConsoleStore.formatTabSql(activeTab.id, activeEngine)}
											onRun={handleRun}
										/>
									</div>
								{/snippet}

								{#snippet secondary()}
									{#if activeTab.resultViewMode === 'explain'}
										<SqlExplainPanel
											explainResult={activeTab.explainResult}
											explaining={activeTab.explaining}
											engine={dbStore.activeConnection?.engine ?? null}
											hasQueryResult={Boolean(activeTab.result || activeTab.error)}
											maximized={resultMaximized}
											onRunExplain={(mode) => handleExplain(mode)}
											onShowResults={() =>
												sqlConsoleStore.setTabResultViewMode(activeTab.id, 'results')}
											onToggleMaximize={() => {
												resultMaximized = !resultMaximized;
											}}
										/>
									{:else}
										<div class="flex flex-1 flex-col min-h-0 gap-2">
											{#if activeTab.explainResult}
												<div class="flex items-center justify-end gap-1.5 shrink-0">
													<button
														type="button"
														onclick={() =>
															sqlConsoleStore.setTabResultViewMode(activeTab.id, 'explain')}
														class="k-btn btn-calm h-6 px-2 text-[11px]"
													>
														<GitBranch size={11} />
														<span>View Last Explain Plan</span>
													</button>
												</div>
											{/if}
											<SqlResultGrid
												result={activeTab.result}
												error={activeTab.error}
												running={activeTab.running}
												cancelling={activeTab.cancelling}
												tabTitle={activeTab.title}
												{scopeLabel}
												maximized={resultMaximized}
												onCancel={handleCancel}
												onToggleMaximize={() => {
													resultMaximized = !resultMaximized;
												}}
											/>
										</div>
									{/if}
								{/snippet}
							</SplitPane>
						{/snippet}

						{#snippet secondary()}
							<SqlHistoryPanel
								connection={dbStore.activeConnection}
								activeSql={activeTab.sql}
								selectedSql={selectedSlice}
								onInsertSql={(sql, mode) => {
									sqlConsoleStore.insertSqlIntoActiveTab(sql, mode);
									queueMicrotask(() => editorRef?.focusEditor());
								}}
								onClose={() => {
									sqlConsoleStore.historyDrawerOpen = false;
								}}
							/>
						{/snippet}
					</SplitPane>
				{/if}
			</div>
		{/snippet}
	</SplitPane>
</div>

<ImportDataModal
	open={dbStore.importModalOpen}
	connection={dbStore.activeConnection}
	activeDb={activeTab?.dbName ?? null}
	tables={dbStore.tables}
	onClose={() => {
		dbStore.importModalOpen = false;
	}}
	onImported={() => {
		if (dbStore.activeConnection) {
			void dbStore.loadTables();
		}
	}}
/>
