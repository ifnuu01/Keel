<script lang="ts">
	import { Copy, Loader2, Maximize2, Minimize2 } from 'lucide-svelte';
	import HorizontalScroll from '$lib/components/databases/HorizontalScroll.svelte';
	import type { DbCellValue, SqlExecuteResponse, SqlStatementResult } from '$lib/ipc/contracts';
	import { navStore } from '$lib/stores/navigation.svelte';
	import { formatSqlResultCsv } from '$lib/utils/sql';

	interface Props {
		result: SqlExecuteResponse | null;
		error: string | null;
		running: boolean;
		cancelling?: boolean;
		tabTitle: string;
		scopeLabel: string;
		maximized?: boolean;
		onCancel?: () => void;
		onToggleMaximize?: () => void;
	}

	const DEFAULT_RENDER_CAP = 500;

	let {
		result,
		error,
		running,
		cancelling = false,
		tabTitle,
		scopeLabel,
		maximized = false,
		onCancel,
		onToggleMaximize
	}: Props = $props();

	let showAllRows = $state<boolean>(false);
	let activeResultIdx = $state<number>(0);

	$effect(() => {
		void result;
		activeResultIdx = 0;
		showAllRows = false;
	});

	const resultSets = $derived.by<SqlStatementResult[]>(() => {
		if (!result) return [];
		if (result.results && result.results.length > 0) {
			return result.results;
		}
		if (result.columns.length > 0) {
			return [
				{
					statementIndex: 1,
					statementPreview: '',
					columns: result.columns,
					rows: result.rows,
					truncated: Boolean(result.truncated),
					affectedRows: result.affectedRows,
					durationMs: result.durationMs,
					message: result.message
				}
			];
		}
		return [];
	});

	const activeSet = $derived<SqlStatementResult | null>(
		resultSets[activeResultIdx] ?? resultSets[0] ?? null
	);
	const totalRows = $derived(activeSet?.rows.length ?? 0);
	const isTruncated = $derived(Boolean(activeSet?.truncated));
	const effectiveRowLimit = $derived(result?.rowLimit ?? totalRows);
	const isCapped = $derived(!showAllRows && totalRows > DEFAULT_RENDER_CAP);
	const visibleRows = $derived(
		activeSet ? (isCapped ? activeSet.rows.slice(0, DEFAULT_RENDER_CAP) : activeSet.rows) : []
	);

	function formatCell(val: DbCellValue | undefined): string {
		if (val === null || val === undefined) return '';
		if (typeof val === 'boolean') return val ? 'true' : 'false';
		const text = String(val);
		return text.length > 200 ? `${text.slice(0, 200)}…` : text;
	}

	async function copyCellValue(val: DbCellValue | undefined): Promise<void> {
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

	function exportCsv(): void {
		if (!activeSet || activeSet.columns.length === 0) return;
		const csv = formatSqlResultCsv(activeSet.columns, activeSet.rows);
		const blob = new Blob([csv], { type: 'text/csv;charset=utf-8;' });
		const url = URL.createObjectURL(blob);
		const a = document.createElement('a');
		const safeName = tabTitle.toLowerCase().replace(/[^a-z0-9-_]+/g, '-') || 'query';
		const suffix = resultSets.length > 1 ? `-result-${activeResultIdx + 1}` : '-result';
		a.href = url;
		a.download = `${safeName}${suffix}.csv`;
		document.body.appendChild(a);
		a.click();
		document.body.removeChild(a);
		URL.revokeObjectURL(url);
		if (isTruncated) {
			navStore.pushToast({
				tone: 'warning',
				title: 'Exported CSV (truncated)',
				detail: `Exported ${activeSet.rows.length.toLocaleString()} loaded row(s). Query result was truncated at the ${effectiveRowLimit.toLocaleString()}-row limit.`
			});
		} else {
			navStore.pushToast({
				tone: 'success',
				title: 'Exported CSV',
				detail: `Exported all ${activeSet.rows.length.toLocaleString()} row(s).`
			});
		}
	}
</script>

{#if running}
	<div
		class="flex h-full min-h-0 flex-1 flex-col rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-3.5 py-2.5 text-[12.5px] text-[var(--k-muted)]"
	>
		<div class="flex items-center justify-between gap-2">
			<div class="flex items-center gap-2">
				<Loader2 size={14} class="animate-spin text-[var(--k-text)]" />
				<span>{cancelling ? 'Cancelling query…' : 'Executing query…'}</span>
			</div>
			<div class="flex items-center gap-1.5">
				{#if onCancel}
					<button
						type="button"
						disabled={cancelling}
						onclick={onCancel}
						class="k-btn btn-danger h-6 px-2 text-[11px]"
					>
						{cancelling ? 'Cancelling…' : 'Cancel'}
					</button>
				{/if}
				{#if onToggleMaximize}
					<button
						type="button"
						onclick={onToggleMaximize}
						title={maximized ? 'Restore Result Panel' : 'Maximize Result Panel'}
						aria-label={maximized ? 'Restore Result Panel' : 'Maximize Result Panel'}
						class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					>
						{#if maximized}
							<Minimize2 size={12} />
						{:else}
							<Maximize2 size={12} />
						{/if}
					</button>
				{/if}
			</div>
		</div>
	</div>
{:else if error}
	<div
		class="flex h-full min-h-0 flex-1 flex-col rounded-[8px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] overflow-hidden"
	>
		<div class="flex items-center justify-between gap-2 border-b border-[var(--k-danger-border)]/60 px-3.5 py-1.5 text-[11.5px] font-medium text-[var(--k-danger)]">
			<span>Query Error</span>
			{#if onToggleMaximize}
				<button
					type="button"
					onclick={onToggleMaximize}
					title={maximized ? 'Restore Result Panel' : 'Maximize Result Panel'}
					aria-label={maximized ? 'Restore Result Panel' : 'Maximize Result Panel'}
					class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--k-danger)] transition-colors hover:bg-[var(--k-surface-hover)]"
				>
					{#if maximized}
						<Minimize2 size={12} />
					{:else}
						<Maximize2 size={12} />
					{/if}
				</button>
			{/if}
		</div>
		<div class="k-vscroll flex-1 min-h-0 overflow-y-auto px-3.5 py-2.5 text-[12.5px] text-[var(--k-danger)] whitespace-pre-wrap break-words">
			{error}
		</div>
	</div>
{:else if !result}
	<div
		class="relative flex h-full min-h-0 flex-1 flex-col items-center justify-center rounded-[8px] border border-dashed border-[var(--k-border)] bg-[var(--k-surface)]/60 p-4 text-center text-[12.5px] text-[var(--k-muted)]"
	>
		{#if onToggleMaximize}
			<button
				type="button"
				onclick={onToggleMaximize}
				title={maximized ? 'Restore Result Panel' : 'Maximize Result Panel'}
				aria-label={maximized ? 'Restore Result Panel' : 'Maximize Result Panel'}
				class="absolute top-2.5 right-2.5 flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
			>
				{#if maximized}
					<Minimize2 size={12} />
				{:else}
					<Maximize2 size={12} />
				{/if}
			</button>
		{/if}
		<div>
			Press <span class="font-medium text-[var(--k-text)]">Run Query</span> or
			<span class="font-keel-code text-[11.5px]">Ctrl+Enter</span> (or highlight text to run selection).
			Supports <span class="font-keel-code text-[11.5px]">SHOW DATABASES;</span> and
			<span class="font-keel-code text-[11.5px]">USE &lt;db&gt;;</span>.
		</div>
	</div>
{:else if !activeSet}
	<div
		class="flex h-full min-h-0 flex-1 flex-col rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-3.5 py-2.5 text-[12.5px] text-[var(--k-running)] font-medium tabular-nums"
	>
		<div class="flex items-center justify-between gap-2">
			<span>
				{result.message ??
					(result.affectedRows !== null
						? `${result.affectedRows.toLocaleString()} row${result.affectedRows === 1 ? '' : 's'} affected`
						: 'Statement executed')} · {result.durationMs} ms
			</span>
			{#if onToggleMaximize}
				<button
					type="button"
					onclick={onToggleMaximize}
					title={maximized ? 'Restore Result Panel' : 'Maximize Result Panel'}
					aria-label={maximized ? 'Restore Result Panel' : 'Maximize Result Panel'}
					class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
				>
					{#if maximized}
						<Minimize2 size={12} />
					{:else}
						<Maximize2 size={12} />
					{/if}
				</button>
			{/if}
		</div>
	</div>
{:else}
	<div class="flex h-full min-h-0 flex-1 flex-col rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface)] overflow-hidden">
		{#if resultSets.length > 1}
			<div
				role="tablist"
				aria-label="Query result sets"
				class="shrink-0 flex items-center gap-1 px-2.5 py-1.5 border-b border-[var(--k-border)] bg-[var(--k-surface-sub)] overflow-x-auto no-scrollbar"
			>
				{#each resultSets as rs, idx (`result-${rs.statementIndex}-${idx}`)}
					{@const active = idx === activeResultIdx}
					<button
						type="button"
						role="tab"
						aria-selected={active}
						title={rs.statementPreview || `Result ${idx + 1}`}
						onclick={() => {
							activeResultIdx = idx;
							showAllRows = false;
						}}
						class="inline-flex items-center gap-1.5 shrink-0 px-2.5 py-1 rounded-[6px] text-[11.5px] transition-colors cursor-pointer {active
							? 'bg-[var(--k-surface)] text-[var(--k-text)] font-semibold border border-[var(--k-border-strong)] shadow-[var(--k-pill-shadow)]'
							: 'text-[var(--k-muted)] hover:text-[var(--k-text)] hover:bg-[var(--k-surface-hover)] border border-transparent'}"
					>
						<span>Result {idx + 1}</span>
						<span class="text-[10.5px] opacity-75 tabular-nums">({rs.rows.length})</span>
					</button>
				{/each}
				{#if result.resultsTruncated}
					<span
						class="ml-auto shrink-0 px-2 py-0.5 rounded text-[10.5px] font-medium bg-[var(--k-paused-bg)] text-[var(--k-paused)]"
						title="Only the first 10 result sets are retained to keep memory bounded"
					>
						Capped at {resultSets.length} result sets
					</span>
				{/if}
			</div>
		{/if}

		<div
			class="shrink-0 px-3.5 py-1.5 bg-[var(--k-surface-sub)] border-b border-[var(--k-border)] flex flex-wrap items-center justify-between gap-2 text-[12px] text-[var(--k-running)] font-medium tabular-nums"
		>
			<span>
				{activeSet.rows.length} rows returned · {activeSet.durationMs} ms · {scopeLabel}
			</span>
			<div class="flex items-center gap-1.5">
				<button
					type="button"
					onclick={exportCsv}
					class="k-btn btn-calm h-6 px-2 text-[11px]"
					title={isTruncated
						? `Export ${totalRows.toLocaleString()} loaded rows to CSV (truncated)`
						: 'Export all rows to CSV'}
				>
					CSV
				</button>
				{#if onToggleMaximize}
					<button
						type="button"
						onclick={onToggleMaximize}
						title={maximized ? 'Restore Result Panel' : 'Maximize Result Panel'}
						aria-label={maximized ? 'Restore Result Panel' : 'Maximize Result Panel'}
						class="flex h-6 w-6 items-center justify-center rounded-[5px] border border-[var(--k-border)] bg-[var(--k-surface)] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					>
						{#if maximized}
							<Minimize2 size={12} />
						{:else}
							<Maximize2 size={12} />
						{/if}
					</button>
				{/if}
			</div>
		</div>

		{#if isTruncated}
			<div
				class="shrink-0 px-3.5 py-1.5 bg-[var(--k-paused-bg)] border-b border-[var(--k-border)] flex flex-wrap items-center justify-between gap-2 text-[11.5px] text-[var(--k-paused)]"
			>
				<span>
					Showing first {totalRows.toLocaleString()} rows (truncated at {effectiveRowLimit.toLocaleString()} row limit). CSV export includes only these {totalRows.toLocaleString()} loaded rows.
				</span>
			</div>
		{/if}

		{#if isCapped}
			<div
				class="shrink-0 px-3.5 py-1.5 bg-[var(--k-paused-bg)] border-b border-[var(--k-border)] flex flex-wrap items-center justify-between gap-2 text-[11.5px] text-[var(--k-paused)]"
			>
				<span>
					{#if isTruncated}
						Rendering first {DEFAULT_RENDER_CAP.toLocaleString()} of {totalRows.toLocaleString()} loaded rows (truncated).
					{:else}
						Showing first {DEFAULT_RENDER_CAP.toLocaleString()} of {totalRows.toLocaleString()} rows. CSV export includes all {totalRows.toLocaleString()} rows.
					{/if}
				</span>
				<button
					type="button"
					class="font-medium underline underline-offset-2 cursor-pointer"
					onclick={() => {
						showAllRows = true;
					}}
				>
					Render all {totalRows.toLocaleString()} rows
				</button>
			</div>
		{/if}

		<div class="flex-1 min-h-0 overflow-y-auto k-vscroll">
			<HorizontalScroll fadeBg="var(--k-fade)">
				<table class="min-w-[540px] w-full text-left border-collapse text-[12.5px] tabular-nums">
					<thead class="sticky top-0 z-[1] bg-[var(--k-surface-sub)] border-b border-[var(--k-border)]">
						<tr>
							{#each activeSet.columns as col, colIdx (colIdx)}
								<th
									class="px-3.5 py-2 font-semibold text-[var(--k-muted)] border-r border-[var(--k-border)] last:border-r-0 whitespace-nowrap"
								>
									{col}
								</th>
							{/each}
						</tr>
					</thead>
					<tbody class="divide-y divide-[var(--k-border)]">
						{#each visibleRows as row, rowIdx (rowIdx)}
							<tr class="hover:bg-[var(--k-surface-sub)]">
								{#each activeSet.columns as _col, colIdx (colIdx)}
									{@const cell = row[colIdx]}
									<td
										class="group px-3.5 py-2 whitespace-nowrap border-r border-[var(--k-border)] last:border-r-0"
									>
										<div class="flex items-center justify-between gap-1.5">
											{#if cell === null || cell === undefined}
												<span class="italic text-[var(--k-muted)]">NULL</span>
											{:else}
												<span title={String(cell)}>{formatCell(cell)}</span>
											{/if}
											<button
												type="button"
												title="Copy cell"
												aria-label="Copy cell value"
												class="shrink-0 rounded p-0.5 text-[var(--k-muted)] opacity-0 transition-opacity hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] group-hover:opacity-100 cursor-pointer"
												onclick={() => void copyCellValue(cell)}
											>
												<Copy size={11} />
											</button>
										</div>
									</td>
								{/each}
							</tr>
						{/each}
					</tbody>
				</table>
			</HorizontalScroll>
		</div>
	</div>
{/if}
