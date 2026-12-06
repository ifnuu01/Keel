<script lang="ts">
	import { Copy, GitBranch, Loader2, Maximize2, Minimize2, Play } from 'lucide-svelte';
	import HorizontalScroll from '$lib/components/databases/HorizontalScroll.svelte';
	import type { DbCellValue, DbEngine, ExplainMode, SqlExplainResponse } from '$lib/ipc/contracts';
	import { navStore } from '$lib/stores/navigation.svelte';

	interface Props {
		explainResult: SqlExplainResponse | null;
		explaining: boolean;
		engine: DbEngine | null;
		hasQueryResult: boolean;
		maximized?: boolean;
		onRunExplain: (mode: ExplainMode) => void;
		onShowResults: () => void;
		onToggleMaximize?: () => void;
	}

	let {
		explainResult,
		explaining,
		engine,
		hasQueryResult,
		maximized = false,
		onRunExplain,
		onShowResults,
		onToggleMaximize
	}: Props = $props();

	const analyzeSupported = $derived(
		engine !== null && engine !== 'sqlite' && engine !== 'libsql' && engine !== 'redis' && engine !== 'mongodb'
	);

	function formatCell(val: DbCellValue | undefined): string {
		if (val === null || val === undefined) return 'NULL';
		if (typeof val === 'boolean') return val ? 'true' : 'false';
		return String(val);
	}

	async function copyPlan(): Promise<void> {
		if (!explainResult || explainResult.planLines.length === 0) return;
		try {
			await navigator.clipboard.writeText(explainResult.planLines.join('\n'));
			navStore.pushToast({
				tone: 'info',
				title: 'Copied execution plan',
				durationMs: 2000
			});
		} catch {
			// Clipboard unavailable
		}
	}
</script>

{#if explaining}
	<div
		class="flex h-full min-h-0 flex-1 flex-col rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-3.5 py-2.5 text-[12.5px] text-[var(--k-muted)]"
	>
		<div class="flex items-center justify-between gap-2">
			<div class="flex items-center gap-2">
				<Loader2 size={14} class="animate-spin text-[var(--k-text)]" />
				<span>Generating execution plan…</span>
			</div>
			{#if onToggleMaximize}
				<button
					type="button"
					onclick={onToggleMaximize}
					title={maximized ? 'Restore Plan Panel' : 'Maximize Plan Panel'}
					aria-label={maximized ? 'Restore Plan Panel' : 'Maximize Plan Panel'}
					class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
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
{:else if !explainResult}
	<div
		class="flex h-full min-h-0 flex-1 flex-col items-center justify-center rounded-[8px] border border-dashed border-[var(--k-border)] bg-[var(--k-surface)]/60 p-4 text-center text-[12.5px] text-[var(--k-muted)]"
	>
		Click <span class="font-medium text-[var(--k-text)]">Explain</span> to inspect the query execution plan.
	</div>
{:else}
	<div class="flex h-full min-h-0 flex-1 flex-col rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface)] overflow-hidden">
		<!-- Explain Header -->
		<div
			class="shrink-0 px-3.5 py-1.5 bg-[var(--k-surface-sub)] border-b border-[var(--k-border)] flex flex-wrap items-center justify-between gap-2 text-[12px]"
		>
			<div class="flex items-center gap-2 min-w-0">
				<GitBranch size={13} class="text-[var(--k-accent)] shrink-0" />
				<span class="font-semibold text-[var(--k-text)]">
					{explainResult.mode === 'analyze' ? 'EXPLAIN ANALYZE' : 'Execution Plan'}
				</span>
				<span class="text-[var(--k-muted)] tabular-nums">
					{explainResult.durationMs} ms · {explainResult.engine}
				</span>
			</div>

			<div class="flex items-center gap-1.5">
				{#if hasQueryResult}
					<button
						type="button"
						onclick={onShowResults}
						class="k-btn btn-calm h-6 px-2 text-[11px]"
					>
						Query Results
					</button>
				{/if}

				<button
					type="button"
					onclick={() => onRunExplain('plan')}
					class="k-btn h-6 px-2 text-[11px] {explainResult.mode === 'plan'
						? 'border-[var(--k-accent)] bg-[var(--k-accent-soft)] text-[var(--k-accent)]'
						: 'btn-calm'}"
				>
					Plan
				</button>

				<button
					type="button"
					disabled={!analyzeSupported}
					onclick={() => onRunExplain('analyze')}
					title={analyzeSupported
						? 'Run EXPLAIN ANALYZE (executes query and measures actual runtime)'
						: 'EXPLAIN ANALYZE is not supported on SQLite/Redis'}
					class="k-btn h-6 px-2 text-[11px] {explainResult.mode === 'analyze'
						? 'border-[var(--k-accent)] bg-[var(--k-accent-soft)] text-[var(--k-accent)]'
						: 'btn-calm'}"
				>
					<Play size={10} />
					<span>Analyze</span>
				</button>

				{#if explainResult.planLines.length > 0}
					<button
						type="button"
						onclick={() => void copyPlan()}
						title="Copy execution plan"
						class="k-btn btn-calm h-6 px-2 text-[11px]"
					>
						<Copy size={11} />
						<span>Copy</span>
					</button>
				{/if}

				{#if onToggleMaximize}
					<button
						type="button"
						onclick={onToggleMaximize}
						title={maximized ? 'Restore Plan Panel' : 'Maximize Plan Panel'}
						aria-label={maximized ? 'Restore Plan Panel' : 'Maximize Plan Panel'}
						class="flex h-6 w-6 items-center justify-center rounded-[5px] border border-[var(--k-border)] bg-[var(--k-surface)] text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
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

		{#if explainResult.notice}
			<div
				class="shrink-0 px-3.5 py-1.5 bg-[var(--k-paused-bg)] border-b border-[var(--k-border)] text-[11.5px] text-[var(--k-paused)]"
			>
				{explainResult.notice}
			</div>
		{/if}

		{#if explainResult.explainedSql}
			<div
				class="shrink-0 px-3.5 py-1.5 bg-[var(--k-surface-sub)]/60 border-b border-[var(--k-border)] font-keel-code text-[11px] text-[var(--k-muted)] truncate"
				title={explainResult.explainedSql}
			>
				{explainResult.explainedSql}
			</div>
		{/if}

		{#if explainResult.error}
			<div class="k-vscroll flex-1 min-h-0 overflow-y-auto px-3.5 py-2.5 text-[12.5px] text-[var(--k-danger)] whitespace-pre-wrap break-words">
				{explainResult.error}
			</div>
		{:else if explainResult.columns.length > 1 && explainResult.rows.length > 0}
			<!-- Tabular Explain (MySQL / MariaDB EXPLAIN, SQLite EXPLAIN QUERY PLAN) -->
			<div class="flex-1 min-h-0 overflow-y-auto k-vscroll">
				<HorizontalScroll fadeBg="var(--k-fade)">
					<table class="min-w-[540px] w-full text-left border-collapse text-[12px] tabular-nums">
						<thead class="sticky top-0 z-[1] bg-[var(--k-surface-sub)] border-b border-[var(--k-border)]">
							<tr>
								{#each explainResult.columns as col, colIdx (colIdx)}
									<th class="px-3 py-1.5 font-semibold text-[var(--k-muted)] border-r border-[var(--k-border)] last:border-r-0 whitespace-nowrap">
										{col}
									</th>
								{/each}
							</tr>
						</thead>
						<tbody class="divide-y divide-[var(--k-border)]">
							{#each explainResult.rows as row, rowIdx (rowIdx)}
								<tr class="hover:bg-[var(--k-surface-sub)]">
									{#each explainResult.columns as _col, colIdx (colIdx)}
										<td class="px-3 py-1.5 font-keel-code text-[11.5px] whitespace-nowrap border-r border-[var(--k-border)] last:border-r-0">
											{formatCell(row[colIdx])}
										</td>
									{/each}
								</tr>
							{/each}
						</tbody>
					</table>
				</HorizontalScroll>
			</div>
		{:else}
			<!-- Tree / Text Explain (PostgreSQL EXPLAIN / EXPLAIN ANALYZE, MySQL EXPLAIN ANALYZE) -->
			<div class="flex-1 min-h-0 overflow-auto k-vscroll p-3">
				<pre class="font-keel-code text-[12px] leading-[1.55] text-[var(--k-text)] whitespace-pre m-0">{explainResult.planLines.join('\n')}</pre>
			</div>
		{/if}
	</div>
{/if}
