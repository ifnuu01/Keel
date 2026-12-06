<script lang="ts">
	import { tick } from 'svelte';
	import { Upload, FileSpreadsheet, FileCode2, Loader2 } from 'lucide-svelte';
	import CustomDropdown, { type DropdownOption } from '$lib/components/shared/CustomDropdown.svelte';
	import ToggleSwitch from '$lib/components/shared/ToggleSwitch.svelte';
	import { keelClient, normalizeKeelError } from '$lib/ipc/client';
	import type {
		CsvColumnMapping,
		CsvPreview,
		DbColumnDef,
		DbConnectionProfile,
		DbSchemaTable,
		ImportCommitMode,
		ImportProgress,
		ImportResultSummary
	} from '$lib/ipc/contracts';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface Props {
		open: boolean;
		connection: DbConnectionProfile | null;
		activeDb: string | null;
		tables: DbSchemaTable[];
		onClose: () => void;
		onImported?: (summary: ImportResultSummary) => void;
	}

	type ImportKind = 'csv' | 'sql';
	type CommitModeChoice = 'atomic' | 'commit-1000';

	const SKIP_COLUMN_SENTINEL = '__keel_skip_col__';
	const COMMIT_OPTIONS: readonly DropdownOption<CommitModeChoice>[] = [
		{ value: 'atomic', label: 'Single transaction (rollback all on error)' },
		{ value: 'commit-1000', label: 'Commit every 1,000 rows (large files)' }
	];

	let { open, connection, activeDb, tables, onClose, onImported }: Props = $props();

	let kind = $state<ImportKind>('csv');
	let filePath = $state<string>('');
	let selectedFileName = $state<string>('');
	let selectedTableKey = $state<string>('');
	let hasHeader = $state<boolean>(true);
	let emptyAsNull = $state<boolean>(true);
	let commitChoice = $state<CommitModeChoice>('atomic');

	let preview = $state<CsvPreview | null>(null);
	let loadingPreview = $state<boolean>(false);
	let tableColumns = $state<DbColumnDef[]>([]);
	let loadingColumns = $state<boolean>(false);
	let columnAssignments = $state<Record<number, string>>({});

	let importing = $state<boolean>(false);
	let cancelling = $state<boolean>(false);
	let activeImportId = $state<string>('');
	let progressDone = $state<number>(0);
	let progressTotal = $state<number>(0);
	let errorMessage = $state<string | null>(null);
	let summary = $state<ImportResultSummary | null>(null);

	let pathInputEl = $state<HTMLInputElement | null>(null);
	let filePickerEl = $state<HTMLInputElement | null>(null);

	const tableOptions = $derived<DropdownOption<string>[]>(
		tables.map((t) => ({
			value: `${t.schema}.${t.name}`,
			label: t.schema && t.schema !== 'main' ? `${t.schema}.${t.name}` : t.name
		}))
	);

	const selectedTable = $derived<DbSchemaTable | null>(
		tables.find((t) => `${t.schema}.${t.name}` === selectedTableKey) ?? null
	);

	const targetColumnOptions = $derived<DropdownOption<string>[]>([
		{ value: SKIP_COLUMN_SENTINEL, label: '(skip column)' },
		...tableColumns.map((col) => ({
			value: col.name,
			label: `${col.name} (${col.dataType})`
		}))
	]);

	const activeMappings = $derived.by<CsvColumnMapping[]>(() => {
		if (!preview) return [];
		const out: CsvColumnMapping[] = [];
		for (let idx = 0; idx < preview.headers.length; idx += 1) {
			const assigned = columnAssignments[idx];
			if (assigned && assigned !== SKIP_COLUMN_SENTINEL) {
				out.push({ csvIndex: idx, columnName: assigned });
			}
		}
		return out;
	});

	const canStartImport = $derived.by(() => {
		if (!connection || importing || !filePath.trim()) return false;
		if (kind === 'sql') return true;
		return selectedTable !== null && activeMappings.length > 0;
	});

	$effect(() => {
		if (!open) return;

		errorMessage = null;
		summary = null;
		if (!selectedTableKey && tables.length > 0) {
			const first = tables[0]!;
			selectedTableKey = `${first.schema}.${first.name}`;
		}

		const unregister = navStore.registerOverlay(
			'db-import-modal',
			OVERLAY_PRIORITY.FORM_MODAL,
			() => {
				if (!importing) onClose();
			}
		);
		void tick().then(() => {
			pathInputEl?.focus();
		});
		return unregister;
	});

	$effect(() => {
		if (!open || kind !== 'csv' || !connection || !selectedTable) {
			tableColumns = [];
			loadingColumns = false;
			return;
		}
		let cancelled = false;
		const connId = connection.id;
		const schema = selectedTable.schema;
		const table = selectedTable.name;
		loadingColumns = true;
		void keelClient
			.dbGetTableStructure(connId, schema, table)
			.then((cols) => {
				if (cancelled) return;
				tableColumns = cols;
				autoMapHeaders(preview?.headers ?? [], cols);
			})
			.catch(() => {
				if (cancelled) return;
				tableColumns = [];
			})
			.finally(() => {
				if (!cancelled) {
					loadingColumns = false;
				}
			});
		return () => {
			cancelled = true;
		};
	});

	function autoMapHeaders(headers: string[], cols: DbColumnDef[]): void {
		const byLower = new Map<string, string>();
		for (const c of cols) {
			byLower.set(c.name.toLowerCase(), c.name);
		}
		const next: Record<number, string> = {};
		headers.forEach((h, idx) => {
			const matched = byLower.get(h.trim().toLowerCase());
			next[idx] = matched ?? SKIP_COLUMN_SENTINEL;
		});
		columnAssignments = next;
	}

	function parsePreviewTextClient(raw: string): CsvPreview {
		const cleaned = raw.replace(/^\uFEFF/, '');
		const rows: string[][] = [];
		let row: string[] = [];
		let cell = '';
		let inQuotes = false;

		for (let i = 0; i < cleaned.length && rows.length < 6; i += 1) {
			const ch = cleaned[i]!;
			if (inQuotes) {
				if (ch === '"' && cleaned[i + 1] === '"') {
					cell += '"';
					i += 1;
				} else if (ch === '"') {
					inQuotes = false;
				} else {
					cell += ch;
				}
			} else if (ch === '"') {
				inQuotes = true;
			} else if (ch === ',') {
				row.push(cell);
				cell = '';
			} else if (ch === '\r' && cleaned[i + 1] === '\n') {
				row.push(cell);
				rows.push(row);
				row = [];
				cell = '';
				i += 1;
			} else if (ch === '\n') {
				row.push(cell);
				rows.push(row);
				row = [];
				cell = '';
			} else {
				cell += ch;
			}
		}
		if ((cell.length > 0 || row.length > 0) && rows.length < 6) {
			row.push(cell);
			rows.push(row);
		}

		const headers = rows[0] ?? [];
		const previewRows = rows.slice(1, 6);
		return {
			headers,
			previewRows,
			fileSizeBytes: raw.length
		};
	}

	async function handleInspectFile(): Promise<void> {
		const trimmed = filePath.trim();
		if (!trimmed) return;
		errorMessage = null;
		summary = null;
		loadingPreview = true;
		try {
			const res = await keelClient.dbImportPreviewCsv(trimmed, 5);
			preview = res;
			autoMapHeaders(res.headers, tableColumns);
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			errorMessage = err.detail ? `${err.message}: ${err.detail}` : err.message;
			preview = null;
		} finally {
			loadingPreview = false;
		}
	}

	async function handleLocalFileSelect(event: Event): Promise<void> {
		const input = event.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		if (!file) return;
		selectedFileName = file.name;
		if (!filePath.trim()) {
			filePath = file.name;
		}
		if (file.name.toLowerCase().endsWith('.sql')) {
			kind = 'sql';
			preview = null;
			return;
		}
		kind = 'csv';
		errorMessage = null;
		try {
			const sliceText = await file.slice(0, 64 * 1024).text();
			const parsed = parsePreviewTextClient(sliceText);
			preview = { ...parsed, fileSizeBytes: file.size };
			autoMapHeaders(parsed.headers, tableColumns);
		} catch {
			errorMessage = 'Could not read CSV preview from selected file.';
		}
	}

	function resolveCommitMode(): ImportCommitMode {
		return commitChoice === 'atomic'
			? { mode: 'atomic' }
			: { mode: 'commitEvery', rows: 1000 };
	}

	async function handleStartImport(): Promise<void> {
		if (!canStartImport || !connection) return;
		const importId = `imp-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
		activeImportId = importId;
		importing = true;
		cancelling = false;
		progressDone = 0;
		progressTotal = 0;
		errorMessage = null;
		summary = null;

		const onProgress = (ev: ImportProgress) => {
			if (ev.event === 'started') {
				progressTotal = ev.total;
				progressDone = 0;
			} else if (ev.event === 'batch') {
				progressDone = ev.done;
				progressTotal = ev.total;
			} else if (ev.event === 'finished') {
				progressDone = ev.rowsImported;
				progressTotal = ev.rowsImported;
			}
		};

		try {
			let res: ImportResultSummary;
			if (kind === 'csv' && selectedTable) {
				res = await keelClient.dbImportCsv(
					{
						importId,
						connectionId: connection.id,
						dbName: activeDb,
						schema: selectedTable.schema,
						table: selectedTable.name,
						filePath: filePath.trim(),
						mappings: activeMappings,
						hasHeader,
						emptyAsNull,
						commitMode: resolveCommitMode()
					},
					onProgress
				);
			} else {
				res = await keelClient.dbImportSql(
					{
						importId,
						connectionId: connection.id,
						dbName: activeDb,
						filePath: filePath.trim(),
						commitMode: resolveCommitMode()
					},
					onProgress
				);
			}

			summary = res;
			if (res.error) {
				errorMessage = res.error;
			} else {
				navStore.pushToast({
					tone: 'success',
					title: kind === 'csv' ? 'CSV import completed' : 'SQL import completed',
					detail: `${res.rowsImported.toLocaleString()} ${kind === 'csv' ? 'row' : 'statement'}${res.rowsImported === 1 ? '' : 's'} imported in ${res.durationMs} ms.`
				});
				onImported?.(res);
			}
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			errorMessage = err.detail ? `${err.message}: ${err.detail}` : err.message;
		} finally {
			importing = false;
			cancelling = false;
			activeImportId = '';
		}
	}

	async function handleCancelImport(): Promise<void> {
		if (!importing || cancelling || !activeImportId) return;
		cancelling = true;
		try {
			await keelClient.dbImportCancel(activeImportId);
		} catch {
			cancelling = false;
		}
	}

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget && !importing) {
			onClose();
		}
	}

	function formatBytes(bytes: number): string {
		if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
		if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
		return `${bytes} B`;
	}
</script>

{#if open}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="k-modal-backdrop px-4" onclick={handleBackdropClick}>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="db-import-modal-title"
			class="k-modal w-full max-w-[680px] overflow-hidden flex flex-col max-h-[88vh]"
		>
			<div class="px-5 py-4 border-b border-[var(--k-border)] flex items-start justify-between gap-3">
				<div>
					<h2 id="db-import-modal-title" class="text-[15.5px] font-bold tracking-tight">
						Import Data
					</h2>
					<p class="text-[12.5px] text-[var(--k-muted)] mt-0.5 leading-relaxed">
						Stream large <span class="font-keel-code">.csv</span> (COPY / multi-row INSERT) or
						<span class="font-keel-code">.sql</span> files up to 256 MiB in a cancellable transaction.
					</p>
				</div>
				<button
					type="button"
					disabled={importing}
					aria-label="Close import modal"
					onclick={onClose}
					class="w-7 h-7 rounded-[7px] flex items-center justify-center text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] shrink-0 cursor-pointer disabled:opacity-45"
				>
					<svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round">
						<path d="M2 2l8 8M10 2l-8 8" />
					</svg>
				</button>
			</div>

			<div class="p-5 space-y-4 overflow-y-auto k-vscroll text-[12.5px] flex-1 min-h-0">
				<!-- Format Selector -->
				<div class="grid grid-cols-2 gap-2">
					<button
						type="button"
						disabled={importing}
						onclick={() => {
							kind = 'csv';
							errorMessage = null;
						}}
						class="flex items-center gap-2.5 px-3 py-2 rounded-[8px] border text-left transition-colors cursor-pointer {kind === 'csv'
							? 'border-[var(--k-accent)] bg-[var(--k-accent-soft)] text-[var(--k-text)]'
							: 'border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] text-[var(--k-muted)] hover:text-[var(--k-text)]'}"
					>
						<FileSpreadsheet size={15} />
						<div>
							<div class="font-semibold text-[12.5px]">CSV to Table</div>
							<div class="text-[11px] opacity-80">Header mapping &amp; 5-row preview</div>
						</div>
					</button>
					<button
						type="button"
						disabled={importing}
						onclick={() => {
							kind = 'sql';
							errorMessage = null;
						}}
						class="flex items-center gap-2.5 px-3 py-2 rounded-[8px] border text-left transition-colors cursor-pointer {kind === 'sql'
							? 'border-[var(--k-accent)] bg-[var(--k-accent-soft)] text-[var(--k-text)]'
							: 'border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] text-[var(--k-muted)] hover:text-[var(--k-text)]'}"
					>
						<FileCode2 size={15} />
						<div>
							<div class="font-semibold text-[12.5px]">SQL Script File</div>
							<div class="text-[11px] opacity-80">Streaming batched execution</div>
						</div>
					</button>
				</div>

				<!-- File Path & Picker -->
				<div class="space-y-1.5">
					<label for="imp-file-path" class="block text-[11.5px] text-[var(--k-muted)]">
						Local {kind.toUpperCase()} File Path
					</label>
					<div class="flex items-center gap-2">
						<input
							bind:this={pathInputEl}
							id="imp-file-path"
							type="text"
							disabled={importing}
							bind:value={filePath}
							placeholder={kind === 'csv' ? 'C:\\path\\to\\dataset.csv' : 'C:\\path\\to\\dump.sql'}
							class="flex-1 px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12px] outline-none focus:border-[var(--k-text)]"
						/>
						<input
							bind:this={filePickerEl}
							type="file"
							accept={kind === 'csv' ? '.csv,text/csv' : '.sql,text/plain'}
							class="hidden"
							onchange={handleLocalFileSelect}
						/>
						<button
							type="button"
							disabled={importing}
							onclick={() => filePickerEl?.click()}
							class="k-btn btn-calm h-8 px-2.5 text-[12px] shrink-0"
						>
							<Upload size={13} />
							<span>Browse</span>
						</button>
						{#if kind === 'csv'}
							<button
								type="button"
								disabled={importing || loadingPreview || !filePath.trim()}
								onclick={() => void handleInspectFile()}
								class="k-btn btn-calm h-8 px-2.5 text-[12px] shrink-0"
							>
								{loadingPreview ? 'Reading…' : 'Preview'}
							</button>
						{/if}
					</div>
					{#if selectedFileName}
						<div class="text-[11px] text-[var(--k-muted)]">
							Selected: <span class="font-keel-code text-[var(--k-text)]">{selectedFileName}</span>
							{#if preview}
								· {formatBytes(preview.fileSizeBytes)}
							{/if}
						</div>
					{/if}
				</div>

				<!-- CSV Target Table & Options -->
				{#if kind === 'csv'}
					<div class="grid grid-cols-2 gap-3">
						<div class="space-y-1">
							<span class="block text-[11.5px] text-[var(--k-muted)]">Target Table</span>
							<CustomDropdown
								options={tableOptions}
								bind:value={selectedTableKey}
								placeholder={tables.length === 0 ? 'No tables found' : 'Select table'}
								ariaLabel="Target table for CSV import"
								variant="field"
								disabled={importing || tables.length === 0}
								class="w-full"
							/>
						</div>
						<div class="space-y-1">
							<span class="block text-[11.5px] text-[var(--k-muted)]">Transaction Mode</span>
							<CustomDropdown
								options={COMMIT_OPTIONS}
								bind:value={commitChoice}
								ariaLabel="Import transaction mode"
								variant="field"
								disabled={importing}
								class="w-full"
							/>
						</div>
					</div>

					<div class="flex flex-wrap items-center gap-5 pt-0.5">
						<div class="flex items-center gap-2">
							<ToggleSwitch bind:checked={hasHeader} disabled={importing} ariaLabel="First row is header" />
							<span class="text-[12px] text-[var(--k-muted)]">First row is header</span>
						</div>
						<div class="flex items-center gap-2">
							<ToggleSwitch bind:checked={emptyAsNull} disabled={importing} ariaLabel="Empty cells as NULL" />
							<span class="text-[12px] text-[var(--k-muted)]">Treat empty cells as NULL</span>
						</div>
					</div>

					<!-- Header Mapping -->
					{#if preview && preview.headers.length > 0}
						<div class="space-y-1.5">
							<div class="flex items-center justify-between">
								<span class="text-[11.5px] font-semibold text-[var(--k-muted)] uppercase tracking-wider">
									Column Mapping ({activeMappings.length}/{preview.headers.length} mapped)
								</span>
								{#if loadingColumns}
									<span class="text-[11px] text-[var(--k-muted)]">Loading schema…</span>
								{/if}
							</div>
							<div class="rounded-[8px] border border-[var(--k-border)] divide-y divide-[var(--k-border)] max-h-[160px] overflow-y-auto k-vscroll bg-[var(--k-surface-sub-solid)]">
								{#each preview.headers as header, idx (idx)}
									<div class="px-3 py-1.5 flex items-center justify-between gap-3">
										<span class="font-keel-code text-[12px] truncate max-w-[220px]" title={header}>
											{header || `Column ${idx + 1}`}
										</span>
										<div class="w-[260px] shrink-0">
											<CustomDropdown
												options={targetColumnOptions}
												value={columnAssignments[idx] ?? SKIP_COLUMN_SENTINEL}
												ariaLabel={`Map CSV column ${header}`}
												variant="inline"
												disabled={importing}
												onchange={(val) => {
													columnAssignments = { ...columnAssignments, [idx]: val };
												}}
												class="w-full"
											/>
										</div>
									</div>
								{/each}
							</div>
						</div>
					{/if}

					<!-- 5-Row Preview -->
					{#if preview && preview.previewRows.length > 0}
						<div class="space-y-1.5">
							<span class="block text-[11.5px] font-semibold text-[var(--k-muted)] uppercase tracking-wider">
								Preview (First {preview.previewRows.length} Row{preview.previewRows.length === 1 ? '' : 's'})
							</span>
							<div class="rounded-[8px] border border-[var(--k-border)] overflow-x-auto bg-[var(--k-surface-solid)]">
								<table class="w-full text-left border-collapse text-[11.5px] tabular-nums">
									<thead class="bg-[var(--k-surface-sub-solid)] border-b border-[var(--k-border)]">
										<tr>
											{#each preview.headers as h, idx (idx)}
												<th class="px-2.5 py-1.5 font-semibold text-[var(--k-muted)] whitespace-nowrap border-r border-[var(--k-border)] last:border-r-0">
													{h || `Col ${idx + 1}`}
												</th>
											{/each}
										</tr>
									</thead>
									<tbody class="divide-y divide-[var(--k-border)]">
										{#each preview.previewRows as row, rIdx (rIdx)}
											<tr>
												{#each preview.headers as _h, cIdx (cIdx)}
													<td class="px-2.5 py-1 whitespace-nowrap max-w-[180px] truncate border-r border-[var(--k-border)] last:border-r-0">
														{row[cIdx] ?? ''}
													</td>
												{/each}
											</tr>
										{/each}
									</tbody>
								</table>
							</div>
						</div>
					{/if}
				{:else}
					<div class="space-y-1">
						<span class="block text-[11.5px] text-[var(--k-muted)]">Transaction Mode</span>
						<CustomDropdown
							options={COMMIT_OPTIONS}
							bind:value={commitChoice}
							ariaLabel="SQL import transaction mode"
							variant="field"
							disabled={importing}
							class="w-full"
						/>
					</div>
				{/if}

				<!-- Live Progress Bar -->
				{#if importing}
					<div class="rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] p-3 space-y-2">
						<div class="flex items-center justify-between text-[12px]">
							<div class="flex items-center gap-2 font-medium">
								<Loader2 size={14} class="animate-spin text-[var(--k-accent)]" />
								<span>{cancelling ? 'Cancelling and rolling back…' : 'Importing data…'}</span>
							</div>
							<span class="tabular-nums text-[var(--k-muted)]">
								{progressDone.toLocaleString()} {kind === 'csv' ? 'rows' : 'statements'} processed
							</span>
						</div>
						<div class="h-1.5 w-full rounded-full bg-[var(--k-border)] overflow-hidden">
							<div
								class="h-full bg-[var(--k-accent)] transition-all duration-150"
								style="width: {progressTotal > 0 ? Math.min(100, Math.round((progressDone / progressTotal) * 100)) : 35}%"
							></div>
						</div>
					</div>
				{/if}

				<!-- Error Banner -->
				{#if errorMessage}
					<div class="rounded-[8px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3.5 py-2.5 text-[12px] text-[var(--k-danger)] whitespace-pre-wrap break-words">
						{errorMessage}
					</div>
				{/if}

				<!-- Success Summary -->
				{#if summary && !summary.error}
					<div class="rounded-[8px] border border-[var(--k-border)] bg-[var(--k-running-bg)] px-3.5 py-2.5 text-[12px] text-[var(--k-running)] font-medium tabular-nums">
						Imported {summary.rowsImported.toLocaleString()} {kind === 'csv' ? 'row' : 'statement'}{summary.rowsImported === 1 ? '' : 's'} in {summary.durationMs} ms.
					</div>
				{/if}
			</div>

			<div class="px-5 py-3.5 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] flex items-center justify-end gap-2 shrink-0">
				{#if importing}
					<button
						type="button"
						disabled={cancelling}
						onclick={() => void handleCancelImport()}
						class="k-btn btn-danger px-3.5 py-1.5 text-[12.5px]"
					>
						{cancelling ? 'Cancelling…' : 'Cancel Import'}
					</button>
				{:else}
					<button
						type="button"
						onclick={onClose}
						class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
					>
						Close
					</button>
					<button
						type="button"
						disabled={!canStartImport}
						onclick={() => void handleStartImport()}
						class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
					>
						Start Import
					</button>
				{/if}
			</div>
		</div>
	</div>
{/if}
