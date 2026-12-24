<script lang="ts">
	import { onDestroy } from 'svelte';
	import { AlertCircle, ChevronLeft, ChevronRight, Copy, Trash2, X } from 'lucide-svelte';
	import HorizontalScroll from '$lib/components/databases/HorizontalScroll.svelte';
	import StructurePanel from '$lib/components/databases/StructurePanel.svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import type { DbCellValue } from '$lib/ipc/contracts';
	import { dbStore } from '$lib/stores/databases.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';

	const MIN_COL_WIDTH = 72;
	const MAX_COL_WIDTH = 640;

	const isRedis = $derived(dbStore.activeConnection?.engine === 'redis');
	const isMongodb = $derived(dbStore.activeConnection?.engine === 'mongodb');
	let mongoViewMode = $state<'table' | 'json'>('json');
	$effect(() => {
		void dbStore.selectedConnectionId;
		mongoViewMode = dbStore.activeConnection?.engine === 'mongodb' ? 'json' : 'table';
	});
	const totalRows = $derived(dbStore.rowPage?.totalCount ?? 0);
	const rangeStart = $derived(totalRows === 0 ? 0 : dbStore.offset + 1);
	const rangeEnd = $derived(
		totalRows === 0 ? 0 : Math.min(dbStore.offset + (dbStore.rowPage?.rows.length ?? 0), totalRows)
	);
	const hasPrev = $derived(dbStore.offset > 0);
	const hasNext = $derived(dbStore.offset + dbStore.pageSize < totalRows);

	const showBulkSelect = $derived(dbStore.canMutateSelectedTable);
	const pageRowCount = $derived(dbStore.rowPage?.rows.length ?? 0);
	const selectedCount = $derived(dbStore.selectedRowIndices.length);
	const allRowsSelected = $derived(pageRowCount > 0 && selectedCount === pageRowCount);
	const isPartialSelection = $derived(selectedCount > 0 && selectedCount < pageRowCount);

	let tableEl = $state<HTMLTableElement | null>(null);
	let colWidths = $state<Record<string, number>>({});
	let activeResizeCleanup: (() => void) | null = null;
	const hasCustomWidths = $derived(Object.keys(colWidths).length > 0);

	onDestroy(() => {
		activeResizeCleanup?.();
	});

	const tableDisplayName = $derived.by(() => {
		const tbl = dbStore.selectedTable;
		if (!tbl) return '';
		return tbl.schema && tbl.schema !== 'main' ? `${tbl.schema}.${tbl.name}` : tbl.name;
	});

	$effect(() => {
		void tableDisplayName;
		colWidths = {};
	});

	function handleFilterKeydown(event: KeyboardEvent): void {
		if (event.key === 'Enter') {
			event.preventDefault();
			void dbStore.applyWhereFilter();
		} else if (event.key === 'Escape' && (dbStore.whereInput || dbStore.appliedWhere)) {
			event.preventDefault();
			void dbStore.clearWhereFilter();
		}
	}

	function formatCellValue(val: DbCellValue | undefined): string {
		if (val === null || val === undefined) return '';
		if (typeof val === 'boolean') return val ? 'true' : 'false';
		return String(val);
	}

	function expandMongoDocument(row: Record<string, DbCellValue>): Record<string, unknown> {
		const out: Record<string, unknown> = {};
		const cols = dbStore.rowPage?.columns ?? [];
		const keys = cols.length > 0 ? cols.map((c) => c.name) : Object.keys(row);
		for (const key of keys) {
			if (!(key in row)) continue;
			const raw = row[key];
			if (raw === undefined) continue;
			if (typeof raw === 'string') {
				const trimmed = raw.trim();
				if (
					(trimmed.startsWith('{') && trimmed.endsWith('}')) ||
					(trimmed.startsWith('[') && trimmed.endsWith(']'))
				) {
					try {
						out[key] = JSON.parse(trimmed) as unknown;
						continue;
					} catch {
						// Fallback to plain string when value is not nested JSON
					}
				}
			}
			out[key] = raw;
		}
		return out;
	}

	function formatMongoDocJson(row: Record<string, DbCellValue>): string {
		return JSON.stringify(expandMongoDocument(row), null, 2);
	}

	async function copyMongoDocumentJson(
		event: MouseEvent,
		row: Record<string, DbCellValue>
	): Promise<void> {
		event.stopPropagation();
		const text = formatMongoDocJson(row);
		try {
			await navigator.clipboard.writeText(text);
			navStore.pushToast({
				tone: 'info',
				title: 'Copied document JSON',
				durationMs: 2000
			});
		} catch {
			// Clipboard unavailable
		}
	}

	async function copyCellValue(event: MouseEvent, val: DbCellValue | undefined): Promise<void> {
		event.stopPropagation();
		const raw = val === null || val === undefined ? 'NULL' : String(val);
		try {
			await navigator.clipboard.writeText(raw);
			navStore.pushToast({
				tone: 'info',
				title: 'Copied cell value',
				detail: raw.length > 60 ? `${raw.slice(0, 60)}…` : raw,
				durationMs: 2000
			});
		} catch {
			// Clipboard unavailable
		}
	}

	function startColumnResize(event: PointerEvent, colName: string): void {
		event.preventDefault();
		event.stopPropagation();
		if (!tableEl || !dbStore.rowPage) return;

		// Snapshot initial widths across all columns so switching to fixed layout does not jump
		const nextSnapshot: Record<string, number> = { ...colWidths };
		for (const th of tableEl.querySelectorAll<HTMLTableCellElement>('th[data-col-name]')) {
			const name = th.dataset.colName;
			if (name && nextSnapshot[name] === undefined) {
				nextSnapshot[name] = Math.round(th.getBoundingClientRect().width);
			}
		}
		colWidths = nextSnapshot;

		activeResizeCleanup?.();

		const startX = event.clientX;
		const startWidth = nextSnapshot[colName] ?? 160;
		document.body.classList.add('is-resizing');

		const onMove = (moveEv: PointerEvent) => {
			const delta = moveEv.clientX - startX;
			const clamped = Math.max(MIN_COL_WIDTH, Math.min(MAX_COL_WIDTH, Math.round(startWidth + delta)));
			colWidths = {
				...colWidths,
				[colName]: clamped
			};
		};

		const cleanup = () => {
			document.body.classList.remove('is-resizing');
			window.removeEventListener('pointermove', onMove);
			window.removeEventListener('pointerup', cleanup);
			window.removeEventListener('pointercancel', cleanup);
			if (activeResizeCleanup === cleanup) {
				activeResizeCleanup = null;
			}
		};

		activeResizeCleanup = cleanup;
		window.addEventListener('pointermove', onMove);
		window.addEventListener('pointerup', cleanup);
		window.addEventListener('pointercancel', cleanup);
	}
</script>

<section class="flex-1 flex flex-col min-w-0 min-h-0 h-full bg-[var(--k-surface)]">
	{#if (!dbStore.selectedDatabase || !dbStore.selectedTable) && (dbStore.loadingTables || dbStore.loadingRows)}
		<div class="p-4 flex-1 overflow-hidden">
			<SkeletonRows variant="table" rows={8} columns={5} />
		</div>
	{:else if !dbStore.selectedDatabase || !dbStore.selectedTable}
		{@const hasEmptyLoadedDb = Boolean(
			dbStore.selectedDatabase && dbStore.hasLoadedTables && dbStore.tables.length === 0
		)}
		<div class="flex-1 flex flex-col items-center justify-center p-8 text-center">
			<div class="text-[14px] font-semibold">
				{#if !dbStore.selectedDatabase}
					No database selected
				{:else if hasEmptyLoadedDb}
					{isMongodb ? 'No collections in this database' : 'No tables in this database'}
				{:else}
					{isMongodb ? 'No collection selected' : 'No table selected'}
				{/if}
			</div>
			<p class="text-[12.5px] text-[var(--k-muted)] mt-1 max-w-[360px]">
				{#if !dbStore.selectedDatabase}
					Select a database from the sidebar or connection bar above, or switch to the Console to run commands.
				{:else if hasEmptyLoadedDb && isMongodb}
					Create a new collection from the sidebar (+ Collection) or switch to another database.
				{:else if hasEmptyLoadedDb}
					Create a new table from the sidebar (+ Table) or run a query in the SQL Console.
				{:else if isMongodb}
					Select a collection from the sidebar to browse documents, switch between Table and JSON views, or insert new records.
				{:else}
					Select a table from the sidebar to browse rows, inspect columns, or insert new records.
				{/if}
			</p>
		</div>
	{:else}
		{#if dbStore.tableSubTab !== 'data'}
			<StructurePanel />
		{:else}
			<!-- Table Header Bar -->
			<div
				class="px-4 h-10 border-b border-[var(--k-border)] bg-[var(--k-surface)] flex items-center justify-between gap-2 shrink-0"
			>
				<div class="flex items-center gap-2 min-w-0">
					<span class="font-semibold text-[12.5px] truncate min-w-0">{tableDisplayName}</span>
					{#if dbStore.rowPage && !dbStore.rowPage.hasPrimaryKey}
						<span
							class="shrink-0 rounded px-1.5 py-0.5 text-[10.5px] font-medium bg-[var(--k-paused-bg)] text-[var(--k-paused)]"
						>
							Read-only: no PK
						</span>
					{/if}
				</div>

				<div class="flex items-center gap-1.5 shrink-0">
					{#if isMongodb}
						<div
							role="radiogroup"
							aria-label="Document view format"
							class="inline-flex items-center gap-0.5 p-0.5 rounded-[7px] bg-[var(--k-surface-sub)] border border-[var(--k-border)]"
						>
							{#each [['table', 'Table'], ['json', 'JSON']] as const as [viewVal, viewLabel] (viewVal)}
								{@const active = mongoViewMode === viewVal}
								<button
									type="button"
									role="radio"
									aria-checked={active}
									onclick={() => {
										mongoViewMode = viewVal;
									}}
									class="px-2 py-0.5 rounded-[5px] text-[11px] transition-colors cursor-pointer {active
										? 'bg-[var(--k-row-selected)] text-[var(--k-text)] font-semibold'
										: 'text-[var(--k-muted)] hover:text-[var(--k-text)]'}"
								>
									{viewLabel}
								</button>
							{/each}
						</div>
					{/if}
					<button
						type="button"
						disabled={!dbStore.rowPage || dbStore.isReadOnly}
						onclick={() => dbStore.startNewRow()}
						class="k-btn {dbStore.inspectorMode === 'new-row'
							? 'btn-primary'
							: 'btn-calm'} h-7 px-2.5 text-[11.5px]"
					>
						{isMongodb ? '+ Document' : '+ Row'}
					</button>
					<button
						type="button"
						disabled={dbStore.loadingRows}
						onclick={() => void dbStore.loadRows()}
						data-tip="Refresh"
						aria-label="Refresh table"
						class="k-btn btn-calm k-tip k-tip-right w-7 h-7 !p-0"
					>
						<svg
							width="12.5"
							height="12.5"
							viewBox="0 0 24 24"
							fill="none"
							stroke="currentColor"
							stroke-width="2"
							stroke-linecap="round"
							stroke-linejoin="round"
							class={dbStore.loadingRows ? 'animate-spin' : ''}
						>
							<path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8" />
							<path d="M21 3v5h-5" />
						</svg>
					</button>
					<button
						type="button"
						disabled={!dbStore.rowPage || dbStore.exportingCsv}
						onclick={() => void dbStore.exportCurrentCsv()}
						data-tip="Export CSV"
						aria-label="Export CSV"
						class="k-btn btn-calm k-tip k-tip-right h-7 px-2 text-[11.5px]"
					>
						<svg
							width="12"
							height="12"
							viewBox="0 0 24 24"
							fill="none"
							stroke="currentColor"
							stroke-width="2"
							stroke-linecap="round"
							stroke-linejoin="round"
						>
							<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
							<polyline points="7 10 12 15 17 10" />
							<line x1="12" y1="15" x2="12" y2="3" />
						</svg>
						<span>CSV</span>
					</button>
				</div>
			</div>

			<!-- WHERE Filter Bar -->
			<div
				class="px-4 py-1.5 border-b border-[var(--k-border)] bg-[var(--k-surface-sub)] flex flex-col gap-1.5 shrink-0"
			>
				<div class="relative flex items-center w-full h-7">
					<span
						class="absolute left-2.5 text-[10px] font-semibold uppercase tracking-wider text-[var(--k-muted)] pointer-events-none select-none"
					>
						{dbStore.activeConnection?.engine === 'redis'
							? 'MATCH'
							: dbStore.activeConnection?.engine === 'mongodb'
								? 'FILTER'
								: 'WHERE'}
					</span>
					<input
						type="text"
						bind:value={dbStore.whereInput}
						onkeydown={handleFilterKeydown}
						placeholder={dbStore.activeConnection?.engine === 'redis'
							? 'user:*'
							: dbStore.activeConnection?.engine === 'mongodb'
								? 'JSON filter, e.g. {"category": "hardware"}'
								: 'Filter rows (e.g. plan=pro or @acme.dev)...'}
						aria-label="WHERE filter"
						class="w-full h-full pl-[52px] pr-6 rounded-[6px] bg-[var(--k-surface)] border text-[12px] outline-none {dbStore.whereError
							? 'border-[var(--k-danger)]'
							: 'border-[var(--k-border)] focus:border-[var(--k-border-strong)]'}"
					/>
					{#if dbStore.whereInput || dbStore.appliedWhere}
						<button
							type="button"
							onclick={() => void dbStore.clearWhereFilter()}
							class="absolute right-1.5 w-4 h-4 rounded flex items-center justify-center text-[var(--k-muted)] hover:text-[var(--k-text)] cursor-pointer"
							aria-label="Clear WHERE filter"
						>
							<X size={10} />
						</button>
					{/if}
				</div>

				{#if dbStore.whereError}
					<div
						role="alert"
						class="flex items-start gap-2 rounded-[6px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-2.5 py-1.5 text-[11.5px] text-[var(--k-danger)]"
					>
						<AlertCircle size={13} class="mt-0.5 shrink-0" />
						<span class="min-w-0 flex-1 break-words font-keel-code text-[11px]">
							{dbStore.whereError}
						</span>
						<button
							type="button"
							aria-label="Dismiss filter error"
							class="shrink-0 rounded p-0.5 hover:bg-[var(--k-danger)]/15"
							onclick={() => {
								dbStore.whereError = null;
							}}
						>
							<X size={11} />
						</button>
					</div>
				{/if}
			</div>

			<!-- Bulk Selection Action Bar -->
			{#if selectedCount > 0 && showBulkSelect}
				<div
					class="px-4 py-1.5 border-b border-[var(--k-border)] bg-[var(--k-row-selected)] flex flex-wrap items-center justify-between gap-2 shrink-0"
				>
					<span class="text-[12px] font-medium text-[var(--k-text)] tabular-nums">
						{selectedCount} {isMongodb ? 'document' : 'row'}{selectedCount === 1 ? '' : 's'} selected
					</span>
					<div class="flex items-center gap-1.5">
						<button
							type="button"
							disabled={dbStore.bulkDeleting || selectedCount > 500}
							onclick={() => void dbStore.deleteSelectedRowsBulk()}
							class="k-btn btn-danger h-7 px-2.5 text-[11.5px]"
							title={selectedCount > 500 ? 'Maximum 500 rows per bulk delete' : undefined}
						>
							<Trash2 size={12} />
							<span>
								{dbStore.bulkDeleting
									? 'Deleting…'
									: `Delete Selected (${selectedCount})`}
							</span>
						</button>
						<button
							type="button"
							disabled={dbStore.bulkDeleting}
							onclick={() => dbStore.clearRowSelection()}
							class="k-btn btn-calm h-7 px-2.5 text-[11.5px]"
						>
							Clear
						</button>
					</div>
				</div>
			{/if}

			<!-- Data Table -->
			<div class="flex-1 overflow-y-auto k-vscroll min-h-0">
				{#if (dbStore.loadingRows || !dbStore.hasLoadedRows) && !dbStore.rowPage}
					<div class="p-4">
						<SkeletonRows variant="table" rows={8} columns={5} />
					</div>
				{:else if dbStore.rowPage && isMongodb && mongoViewMode === 'json'}
					<div class="p-4 space-y-2.5">
						{#if dbStore.rowPage.rows.length === 0}
							<div
								class="rounded-[8px] border border-dashed border-[var(--k-border)] px-4 py-8 text-center text-[12.5px] text-[var(--k-muted)]"
							>
								{dbStore.appliedWhere
									? `No documents match filter "${dbStore.appliedWhere}".`
									: 'No documents in this collection.'}
							</div>
						{:else}
							{#each dbStore.rowPage.rows as row, rowIdx (rowIdx)}
								{@const isSelected =
									dbStore.inspectorMode !== 'new-row' && dbStore.selectedRowIndex === rowIdx}
								{@const isChecked = dbStore.selectedRowIndices.includes(rowIdx)}
								{@const idDisplay = row['_id'] !== undefined ? formatCellValue(row['_id']) : `#${dbStore.offset + rowIdx + 1}`}
								<!-- svelte-ignore a11y_click_events_have_key_events -->
								<!-- svelte-ignore a11y_no_static_element_interactions -->
								<div
									onclick={() => dbStore.selectRow(rowIdx)}
									class="rounded-[8px] border transition-colors cursor-pointer overflow-hidden {isSelected ||
									isChecked
										? 'border-[var(--k-accent)] bg-[var(--k-row-selected)]'
										: 'border-[var(--k-border)] bg-[var(--k-surface-sub)]/60 hover:border-[var(--k-border-strong)] hover:bg-[var(--k-surface-sub)]'}"
								>
									<div
										class="px-3 py-1.5 border-b border-[var(--k-border)] bg-[var(--k-surface)] flex items-center justify-between gap-2"
									>
										<div class="flex items-center gap-2 min-w-0">
											{#if showBulkSelect}
												<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
												<label
													onclick={(e) => e.stopPropagation()}
													class="inline-flex items-center gap-2 px-2.5 py-1.5 -my-1.5 -ml-2.5 rounded-tl-[7px] cursor-pointer select-none hover:bg-[var(--k-surface-hover)]/70"
												>
													<input
														type="checkbox"
														aria-label="Select document {rowIdx + 1}"
														class="k-check"
														checked={isChecked}
														onchange={() => dbStore.toggleRowSelection(rowIdx)}
													/>
													<span class="text-[11px] font-semibold text-[var(--k-muted)] tabular-nums">
														#{dbStore.offset + rowIdx + 1}
													</span>
												</label>
											{:else}
												<span class="text-[11px] font-semibold text-[var(--k-muted)] tabular-nums">
													#{dbStore.offset + rowIdx + 1}
												</span>
											{/if}
											<span class="font-keel-code text-[11.5px] text-[var(--k-text)] truncate">
												_id: {idDisplay}
											</span>
										</div>
										<button
											type="button"
											title="Copy document JSON"
											aria-label="Copy document JSON"
											onclick={(e) => void copyMongoDocumentJson(e, row)}
											class="k-btn btn-calm h-6 px-2 text-[11px] shrink-0"
										>
											<Copy size={11} />
											<span>Copy JSON</span>
										</button>
									</div>
									<pre
										class="p-3 font-keel-code text-[11.5px] leading-relaxed text-[var(--k-text)] overflow-x-auto whitespace-pre-wrap break-words">{formatMongoDocJson(row)}</pre>
								</div>
							{/each}
						{/if}
					</div>
				{:else if dbStore.rowPage}
					<HorizontalScroll fadeBg="var(--k-fade)">
						<table
							bind:this={tableEl}
							class="min-w-[820px] w-full text-left border-collapse text-[12.5px] {hasCustomWidths
								? 'table-fixed'
								: ''}"
						>
							<thead class="sticky top-0 z-[1] bg-[var(--k-surface-sub)] border-b border-[var(--k-border)]">
								<tr>
									{#if showBulkSelect}
										<th
											class="w-10 min-w-10 max-w-10 p-0 border-r border-[var(--k-border)] text-center"
										>
											<label
												class="flex items-center justify-center w-full h-9 cursor-pointer {pageRowCount === 0
													? 'cursor-not-allowed'
													: ''}"
												title={pageRowCount === 0 ? undefined : 'Select all rows on page'}
											>
												<input
													type="checkbox"
													aria-label="Select all rows on page"
													class="k-check {isPartialSelection ? 'is-partial' : ''}"
													checked={allRowsSelected}
													disabled={pageRowCount === 0}
													onchange={() => dbStore.toggleSelectAllRows()}
												/>
											</label>
										</th>
									{/if}
									{#each dbStore.rowPage.columns as col (col.name)}
										{@const isSorted = dbStore.sortColumn === col.name}
										{@const arrow = isSorted ? (dbStore.sortDirection === 'asc' ? ' ▲' : ' ▼') : ''}
										{@const widthPx = colWidths[col.name]}
										<th
											data-col-name={col.name}
											style={widthPx
												? `width: ${widthPx}px; min-width: ${widthPx}px; max-width: ${widthPx}px;`
												: undefined}
											onclick={() => void dbStore.toggleSort(col.name)}
											title="Click to sort · Drag edge to resize"
											class="relative px-3.5 py-2.5 font-semibold {isSorted
												? 'text-[var(--k-text)]'
												: 'text-[var(--k-muted)]'} border-r border-[var(--k-border)] last:border-r-0 whitespace-nowrap cursor-pointer select-none hover:bg-[var(--k-surface-hover)]/60"
										>
											<span class="block truncate pr-1.5">{col.name}{arrow}</span>
											<button
												type="button"
												tabindex="-1"
												aria-label="Resize {col.name} column"
												data-resize-axis="col"
												onclick={(e) => e.stopPropagation()}
												onpointerdown={(e) => startColumnResize(e, col.name)}
												class="absolute top-0 right-0 bottom-0 w-1.5 border-0 bg-transparent p-0 cursor-col-resize hover:bg-[var(--k-border-strong)]/60"
											></button>
										</th>
									{/each}
								</tr>
							</thead>
							<tbody class="divide-y divide-[var(--k-border)]">
								{#if dbStore.rowPage.rows.length > 0}
									{#each dbStore.rowPage.rows as row, rowIdx (rowIdx)}
										{@const isSelected =
											dbStore.inspectorMode !== 'new-row' && dbStore.selectedRowIndex === rowIdx}
										{@const isChecked = dbStore.selectedRowIndices.includes(rowIdx)}
										<tr
											onclick={() => dbStore.selectRow(rowIdx)}
											class="cursor-pointer transition-colors {isSelected || isChecked
												? 'bg-[var(--k-row-selected)]'
												: 'hover:bg-[var(--k-surface-sub)]'}"
										>
											{#if showBulkSelect}
												<td
													class="w-10 min-w-10 max-w-10 p-0 border-r border-[var(--k-border)] text-center"
													onclick={(e) => e.stopPropagation()}
												>
													<label
														class="flex items-center justify-center w-full h-9 cursor-pointer hover:bg-[var(--k-surface-hover)]/50"
														title="Select row {rowIdx + 1}"
													>
														<input
															type="checkbox"
															aria-label="Select row {rowIdx + 1}"
															class="k-check"
															checked={isChecked}
															onchange={() => dbStore.toggleRowSelection(rowIdx)}
														/>
													</label>
												</td>
											{/if}
											{#each dbStore.rowPage.columns as col (col.name)}
												{@const val = row[col.name]}
												{@const isCode =
													col.name === 'metadata' || col.name === 'payload' || col.name === 'id'}
												{@const widthPx = colWidths[col.name]}
												<td
													style={widthPx
														? `width: ${widthPx}px; min-width: ${widthPx}px; max-width: ${widthPx}px;`
														: undefined}
													title={val === null || val === undefined ? 'NULL' : formatCellValue(val)}
													class="group px-3.5 py-2.5 tabular-nums whitespace-nowrap max-w-[240px] border-r border-[var(--k-border)] last:border-r-0 {isCode
														? 'font-keel-code text-[12px]'
														: ''}"
												>
													<div class="flex items-center justify-between gap-1.5 min-w-0">
														<span class="truncate min-w-0">
															{#if val === null || val === undefined}
																<span
																	class="text-[11px] font-keel-code px-1.5 py-0.5 rounded bg-[var(--k-surface-hover)] text-[var(--k-muted)] italic"
																>
																	NULL
																</span>
															{:else}
																{formatCellValue(val)}
															{/if}
														</span>
														<button
															type="button"
															title="Copy cell"
															aria-label="Copy cell value"
															class="shrink-0 rounded p-0.5 text-[var(--k-muted)] opacity-0 transition-opacity hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] group-hover:opacity-100 cursor-pointer"
															onclick={(e) => void copyCellValue(e, val)}
														>
															<Copy size={11} />
														</button>
													</div>
												</td>
											{/each}
										</tr>
									{/each}
								{:else}
									<tr>
										<td
											colspan={Math.max(1, dbStore.rowPage.columns.length + (showBulkSelect ? 1 : 0))}
											class="px-4 py-8 text-center text-[12.5px] text-[var(--k-muted)]"
										>
											{dbStore.appliedWhere
												? isMongodb
													? `No documents match filter "${dbStore.appliedWhere}".`
													: `No rows match filter "${dbStore.appliedWhere}".`
												: isMongodb
													? 'No documents in this collection.'
													: 'No rows in this table.'}
										</td>
									</tr>
								{/if}
							</tbody>
						</table>
					</HorizontalScroll>
				{/if}
			</div>
		{/if}

		<!-- Bottom Data/Structure & Range Footer -->
		<div
			class="px-4 py-2 border-t border-[var(--k-border)] bg-[var(--k-surface-sub)] flex flex-wrap items-center justify-between gap-2 shrink-0"
		>
			<div
				role="radiogroup"
				aria-label="Table view mode"
				class="inline-flex items-center gap-1 p-0.5 rounded-[7px] bg-[var(--k-surface)] border border-[var(--k-border)]"
			>
				{#each [['data', 'Data'], ['structure', 'Structure']] as const as [modeVal, modeLabel] (modeVal)}
					{@const active = dbStore.tableSubTab === modeVal}
					<button
						type="button"
						role="radio"
						aria-checked={active}
						onclick={() => {
							dbStore.setTableSubTab(modeVal);
						}}
						class="px-3 py-1 rounded-[5px] text-[12px] transition-colors cursor-pointer {active
							? 'bg-[var(--k-row-selected)] text-[var(--k-text)] font-semibold'
							: 'text-[var(--k-muted)] hover:text-[var(--k-text)]'}"
					>
						{modeLabel}
					</button>
				{/each}
			</div>

			<div class="flex items-center gap-2 text-[11.5px] text-[var(--k-muted)] tabular-nums">
				{#if isRedis}
					{@const loadedKeys = dbStore.rowPage?.rows.length ?? 0}
					<span>
						Loaded {loadedKeys} key{loadedKeys === 1 ? '' : 's'}{dbStore.redisTotalDbsize !== null
							? ` of ${dbStore.redisTotalDbsize}`
							: ''} · Page size {dbStore.pageSize}
					</span>
					{#if dbStore.redisHasMore}
						<button
							type="button"
							disabled={dbStore.loadingMoreRedis || dbStore.loadingRows}
							onclick={() => void dbStore.loadMoreRedisKeys()}
							class="k-btn btn-calm h-6 px-2 text-[11px]"
						>
							{dbStore.loadingMoreRedis ? 'Scanning...' : 'Load more'}
						</button>
					{:else if dbStore.rowPage && isMongodb && mongoViewMode === 'json'}
					<div class="p-4 space-y-2.5">
						{#if dbStore.rowPage.rows.length === 0}
							<div
								class="rounded-[8px] border border-dashed border-[var(--k-border)] px-4 py-8 text-center text-[12.5px] text-[var(--k-muted)]"
							>
								{dbStore.appliedWhere
									? `No documents match filter "${dbStore.appliedWhere}".`
									: 'No documents in this collection.'}
							</div>
						{:else}
							{#each dbStore.rowPage.rows as row, rowIdx (rowIdx)}
								{@const isSelected =
									dbStore.inspectorMode !== 'new-row' && dbStore.selectedRowIndex === rowIdx}
								{@const isChecked = dbStore.selectedRowIndices.includes(rowIdx)}
								{@const idDisplay = row['_id'] !== undefined ? formatCellValue(row['_id']) : `#${dbStore.offset + rowIdx + 1}`}
								<!-- svelte-ignore a11y_click_events_have_key_events -->
								<!-- svelte-ignore a11y_no_static_element_interactions -->
								<div
									onclick={() => dbStore.selectRow(rowIdx)}
									class="rounded-[8px] border transition-colors cursor-pointer overflow-hidden {isSelected ||
									isChecked
										? 'border-[var(--k-accent)] bg-[var(--k-row-selected)]'
										: 'border-[var(--k-border)] bg-[var(--k-surface-sub)]/60 hover:border-[var(--k-border-strong)] hover:bg-[var(--k-surface-sub)]'}"
								>
									<div
										class="px-3 py-1.5 border-b border-[var(--k-border)] bg-[var(--k-surface)] flex items-center justify-between gap-2"
									>
										<div class="flex items-center gap-2 min-w-0">
											{#if showBulkSelect}
												<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
												<label
													onclick={(e) => e.stopPropagation()}
													class="inline-flex items-center gap-2 px-2.5 py-1.5 -my-1.5 -ml-2.5 rounded-tl-[7px] cursor-pointer select-none hover:bg-[var(--k-surface-hover)]/70"
												>
													<input
														type="checkbox"
														aria-label="Select document {rowIdx + 1}"
														class="k-check"
														checked={isChecked}
														onchange={() => dbStore.toggleRowSelection(rowIdx)}
													/>
													<span class="text-[11px] font-semibold text-[var(--k-muted)] tabular-nums">
														#{dbStore.offset + rowIdx + 1}
													</span>
												</label>
											{:else}
												<span class="text-[11px] font-semibold text-[var(--k-muted)] tabular-nums">
													#{dbStore.offset + rowIdx + 1}
												</span>
											{/if}
											<span class="font-keel-code text-[11.5px] text-[var(--k-text)] truncate">
												_id: {idDisplay}
											</span>
										</div>
										<button
											type="button"
											title="Copy document JSON"
											aria-label="Copy document JSON"
											onclick={(e) => void copyMongoDocumentJson(e, row)}
											class="k-btn btn-calm h-6 px-2 text-[11px] shrink-0"
										>
											<Copy size={11} />
											<span>Copy JSON</span>
										</button>
									</div>
									<pre
										class="p-3 font-keel-code text-[11.5px] leading-relaxed text-[var(--k-text)] overflow-x-auto whitespace-pre-wrap break-words">{formatMongoDocJson(row)}</pre>
								</div>
							{/each}
						{/if}
					</div>
				{:else if dbStore.rowPage}
						<span class="text-[11px] text-[var(--k-muted)]">End of keyspace</span>
					{/if}
				{:else}
					<span>Showing {rangeStart}-{rangeEnd} of {totalRows} · Limit {dbStore.pageSize}</span>
					{#if hasPrev || hasNext}
						<div class="inline-flex items-center gap-1 ml-1">
							<button
								type="button"
								aria-label="Previous page"
								disabled={!hasPrev || dbStore.loadingRows}
								onclick={() => void dbStore.prevPage()}
								class="k-btn btn-calm h-6 px-1.5 text-[11px]"
							>
								<ChevronLeft size={12} />
							</button>
							<button
								type="button"
								aria-label="Next page"
								disabled={!hasNext || dbStore.loadingRows}
								onclick={() => void dbStore.nextPage()}
								class="k-btn btn-calm h-6 px-1.5 text-[11px]"
							>
								<ChevronRight size={12} />
							</button>
						</div>
					{/if}
				{/if}
			</div>
		</div>
	{/if}
</section>
