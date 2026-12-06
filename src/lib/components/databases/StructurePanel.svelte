<script lang="ts">
	import { ArrowUpRight, Check, Copy, RefreshCw } from 'lucide-svelte';
	import HorizontalScroll from '$lib/components/databases/HorizontalScroll.svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import type { ConstraintKind } from '$lib/ipc/contracts';
	import { dbStore } from '$lib/stores/databases.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';

	let copiedDdl = $state<boolean>(false);

	const structure = $derived(dbStore.tableStructure);
	const tableDisplayName = $derived.by(() => {
		const tbl = dbStore.selectedTable;
		if (!tbl) return '';
		return tbl.schema && tbl.schema !== 'main' ? `${tbl.schema}.${tbl.name}` : tbl.name;
	});

	const fkColumnSet = $derived.by(() => {
		const set = new Set<string>();
		for (const fk of structure?.foreignKeys ?? []) {
			for (const col of fk.columns) {
				set.add(col);
			}
		}
		return set;
	});

	function formatConstraintKind(kind: ConstraintKind): string {
		switch (kind.kind) {
			case 'primaryKey':
				return 'PRIMARY KEY';
			case 'unique':
				return 'UNIQUE';
			case 'check':
				return 'CHECK';
			case 'foreignKey':
				return 'FOREIGN KEY';
			case 'exclusion':
				return 'EXCLUSION';
			case 'other':
				return kind.value || 'OTHER';
		}
	}

	async function copyDdl(): Promise<void> {
		if (!structure?.ddl) return;
		try {
			await navigator.clipboard.writeText(structure.ddl);
			copiedDdl = true;
			navStore.pushToast({
				tone: 'success',
				title: 'Copied DDL',
				detail: tableDisplayName,
				durationMs: 2000
			});
			setTimeout(() => {
				copiedDdl = false;
			}, 1800);
		} catch {
			navStore.pushToast({
				tone: 'warning',
				title: 'Clipboard unavailable',
				detail: 'Could not copy DDL to clipboard.'
			});
		}
	}
</script>

<div
	class="px-4 py-2 border-b border-[var(--k-border)] flex items-center justify-between gap-2 text-[12.5px] shrink-0"
>
	<div class="flex items-center gap-2 min-w-0">
		<span class="font-semibold truncate">{tableDisplayName} · Structure</span>
		{#if structure?.truncated}
			<span
				class="shrink-0 rounded px-1.5 py-0.5 text-[10.5px] font-medium bg-[var(--k-paused-bg)] text-[var(--k-paused)]"
			>
				Truncated (250+)
			</span>
		{/if}
	</div>
	<div class="flex items-center gap-2.5 shrink-0">
		{#if structure}
			<span class="text-[11.5px] text-[var(--k-muted)] tabular-nums">
				{structure.columns.length} cols · {structure.indexes.length} idx · {structure.foreignKeys
					.length} FK
			</span>
		{/if}
		<button
			type="button"
			disabled={dbStore.loadingStructure}
			onclick={() => void dbStore.loadTableStructure()}
			aria-label="Refresh structure"
			class="k-btn btn-calm h-7 px-2 text-[11.5px]"
		>
			<RefreshCw size={12} class={dbStore.loadingStructure ? 'animate-spin' : ''} />
			<span>Refresh</span>
		</button>
	</div>
</div>

<div class="flex-1 overflow-y-auto k-vscroll min-h-0 p-4 space-y-5">
	{#if dbStore.loadingStructure && !structure}
		<SkeletonRows variant="table" rows={7} columns={4} />
	{:else if dbStore.structureError && !structure}
		<div
			role="alert"
			class="rounded-[8px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] p-4 text-[12.5px] text-[var(--k-danger)]"
		>
			{dbStore.structureError}
		</div>
	{:else if !structure}
		<div class="p-8 text-center text-[12.5px] text-[var(--k-muted)]">
			No structure information available.
		</div>
	{:else}
		<!-- Columns -->
		<section class="rounded-[8px] border border-[var(--k-border)] overflow-hidden bg-[var(--k-surface)]">
			<div
				class="px-3.5 py-2 border-b border-[var(--k-border)] bg-[var(--k-surface-sub)] flex items-center justify-between"
			>
				<h3 class="text-[11.5px] font-semibold uppercase tracking-wider text-[var(--k-muted)]">
					Columns
				</h3>
				<span class="text-[11px] text-[var(--k-muted)] tabular-nums">
					{structure.columns.length}
				</span>
			</div>
			{#if structure.columns.length === 0}
				<div class="px-3.5 py-4 text-[12px] text-[var(--k-muted)]">No columns found.</div>
			{:else}
				<HorizontalScroll fadeBg="var(--k-fade)">
					<table class="min-w-[560px] w-full text-left border-collapse text-[12.5px]">
						<thead class="bg-[var(--k-surface-sub)] border-b border-[var(--k-border)]">
							<tr>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Column</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Type</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Key</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Nullable</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Default</th>
							</tr>
						</thead>
						<tbody class="divide-y divide-[var(--k-border)]">
							{#each structure.columns as col (col.name)}
								<tr>
									<td class="px-3.5 py-2 font-semibold">{col.name}</td>
									<td class="px-3.5 py-2 font-keel-code text-[12px] text-[var(--k-muted)]">
										{col.dataType}
									</td>
									<td class="px-3.5 py-2">
										<div class="inline-flex items-center gap-1">
											{#if col.isPrimaryKey}
												<span
													class="text-[10.5px] px-1.5 py-0.5 rounded-[5px] bg-[var(--k-surface-hover)] border border-[var(--k-border)] font-semibold"
												>
													PK
												</span>
											{/if}
											{#if fkColumnSet.has(col.name)}
												<span
													class="text-[10.5px] px-1.5 py-0.5 rounded-[5px] bg-[var(--k-surface-hover)] border border-[var(--k-border)] text-[var(--k-muted)]"
												>
													FK
												</span>
											{/if}
										</div>
									</td>
									<td class="px-3.5 py-2 text-[var(--k-muted)]">
										{col.nullable ? 'YES' : 'NO'}
									</td>
									<td class="px-3.5 py-2 font-keel-code text-[11.5px] text-[var(--k-muted)]">
										{col.defaultValue ?? '-'}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</HorizontalScroll>
			{/if}
		</section>

		<!-- Indexes -->
		<section class="rounded-[8px] border border-[var(--k-border)] overflow-hidden bg-[var(--k-surface)]">
			<div
				class="px-3.5 py-2 border-b border-[var(--k-border)] bg-[var(--k-surface-sub)] flex items-center justify-between"
			>
				<h3 class="text-[11.5px] font-semibold uppercase tracking-wider text-[var(--k-muted)]">
					Indexes
				</h3>
				<span class="text-[11px] text-[var(--k-muted)] tabular-nums">
					{structure.indexes.length}
				</span>
			</div>
			{#if structure.indexes.length === 0}
				<div class="px-3.5 py-4 text-[12px] text-[var(--k-muted)]">
					No indexes defined on this table.
				</div>
			{:else}
				<HorizontalScroll fadeBg="var(--k-fade)">
					<table class="min-w-[560px] w-full text-left border-collapse text-[12.5px]">
						<thead class="bg-[var(--k-surface-sub)] border-b border-[var(--k-border)]">
							<tr>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Name</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Columns / Expr</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Unique</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Method</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Predicate</th>
							</tr>
						</thead>
						<tbody class="divide-y divide-[var(--k-border)]">
							{#each structure.indexes as idx (idx.name)}
								<tr>
									<td class="px-3.5 py-2 font-semibold">{idx.name}</td>
									<td class="px-3.5 py-2">
										<div class="flex flex-wrap gap-1">
											{#each idx.columns as colExpr, i (`${idx.name}-${i}`)}
												<span
													class="font-keel-code text-[11px] px-1.5 py-0.5 rounded bg-[var(--k-surface-hover)] border border-[var(--k-border)]"
												>
													{colExpr}
												</span>
											{/each}
										</div>
									</td>
									<td class="px-3.5 py-2">
										{#if idx.isPrimary}
											<span
												class="text-[10.5px] px-1.5 py-0.5 rounded bg-[var(--k-row-selected)] font-semibold"
											>
												PRIMARY
											</span>
										{:else if idx.isUnique}
											<span
												class="text-[10.5px] px-1.5 py-0.5 rounded bg-[var(--k-surface-hover)] border border-[var(--k-border)]"
											>
												UNIQUE
											</span>
										{:else}
											<span class="text-[11.5px] text-[var(--k-muted)]">NO</span>
										{/if}
									</td>
									<td class="px-3.5 py-2 font-keel-code text-[11.5px] text-[var(--k-muted)] uppercase">
										{idx.method}
									</td>
									<td class="px-3.5 py-2 font-keel-code text-[11.5px] text-[var(--k-muted)]">
										{idx.predicate ? `WHERE ${idx.predicate}` : '-'}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</HorizontalScroll>
			{/if}
		</section>

		<!-- Foreign Keys -->
		<section class="rounded-[8px] border border-[var(--k-border)] overflow-hidden bg-[var(--k-surface)]">
			<div
				class="px-3.5 py-2 border-b border-[var(--k-border)] bg-[var(--k-surface-sub)] flex items-center justify-between"
			>
				<h3 class="text-[11.5px] font-semibold uppercase tracking-wider text-[var(--k-muted)]">
					Foreign Keys
				</h3>
				<span class="text-[11px] text-[var(--k-muted)] tabular-nums">
					{structure.foreignKeys.length}
				</span>
			</div>
			{#if structure.foreignKeys.length === 0}
				<div class="px-3.5 py-4 text-[12px] text-[var(--k-muted)]">
					No foreign keys defined on this table.
				</div>
			{:else}
				<HorizontalScroll fadeBg="var(--k-fade)">
					<table class="min-w-[560px] w-full text-left border-collapse text-[12.5px]">
						<thead class="bg-[var(--k-surface-sub)] border-b border-[var(--k-border)]">
							<tr>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Constraint</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Column(s)</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">References</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">On Delete</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">On Update</th>
							</tr>
						</thead>
						<tbody class="divide-y divide-[var(--k-border)]">
							{#each structure.foreignKeys as fk (fk.name)}
								{@const refLabel =
									fk.referencedSchema && fk.referencedSchema !== 'main'
										? `${fk.referencedSchema}.${fk.referencedTable}`
										: fk.referencedTable}
								<tr>
									<td class="px-3.5 py-2 font-semibold">{fk.name}</td>
									<td class="px-3.5 py-2 font-keel-code text-[12px]">
										{fk.columns.join(', ')}
									</td>
									<td class="px-3.5 py-2">
										<button
											type="button"
											onclick={() =>
												void dbStore.openReferencedTable(
													fk.referencedSchema,
													fk.referencedTable
												)}
											class="inline-flex items-center gap-1 font-keel-code text-[12px] text-[var(--k-accent)] hover:underline cursor-pointer"
											title="Open referenced table {refLabel}"
										>
											<span>
												{refLabel}({fk.referencedColumns.join(', ')})
											</span>
											<ArrowUpRight size={12} />
										</button>
									</td>
									<td class="px-3.5 py-2 font-keel-code text-[11.5px] text-[var(--k-muted)]">
										{fk.onDelete}
									</td>
									<td class="px-3.5 py-2 font-keel-code text-[11.5px] text-[var(--k-muted)]">
										{fk.onUpdate}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</HorizontalScroll>
			{/if}
		</section>

		<!-- Constraints -->
		<section class="rounded-[8px] border border-[var(--k-border)] overflow-hidden bg-[var(--k-surface)]">
			<div
				class="px-3.5 py-2 border-b border-[var(--k-border)] bg-[var(--k-surface-sub)] flex items-center justify-between"
			>
				<h3 class="text-[11.5px] font-semibold uppercase tracking-wider text-[var(--k-muted)]">
					Constraints
				</h3>
				<span class="text-[11px] text-[var(--k-muted)] tabular-nums">
					{structure.constraints.length}
				</span>
			</div>
			{#if structure.constraints.length === 0}
				<div class="px-3.5 py-4 text-[12px] text-[var(--k-muted)]">
					No table constraints found.
				</div>
			{:else}
				<HorizontalScroll fadeBg="var(--k-fade)">
					<table class="min-w-[560px] w-full text-left border-collapse text-[12.5px]">
						<thead class="bg-[var(--k-surface-sub)] border-b border-[var(--k-border)]">
							<tr>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Name</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Kind</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Columns</th>
								<th class="px-3.5 py-2 font-semibold text-[var(--k-muted)]">Definition</th>
							</tr>
						</thead>
						<tbody class="divide-y divide-[var(--k-border)]">
							{#each structure.constraints as con (`${con.name}-${formatConstraintKind(con.kind)}`)}
								<tr>
									<td class="px-3.5 py-2 font-semibold">{con.name}</td>
									<td class="px-3.5 py-2">
										<span
											class="text-[10.5px] px-1.5 py-0.5 rounded bg-[var(--k-surface-hover)] border border-[var(--k-border)] font-medium"
										>
											{formatConstraintKind(con.kind)}
										</span>
									</td>
									<td class="px-3.5 py-2 font-keel-code text-[11.5px] text-[var(--k-muted)]">
										{con.columns.length > 0 ? con.columns.join(', ') : '-'}
									</td>
									<td class="px-3.5 py-2 font-keel-code text-[11.5px] text-[var(--k-muted)]">
										{con.expression ?? '-'}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</HorizontalScroll>
			{/if}
		</section>

		<!-- DDL -->
		<section class="rounded-[8px] border border-[var(--k-border)] overflow-hidden bg-[var(--k-surface)]">
			<div
				class="px-3.5 py-2 border-b border-[var(--k-border)] bg-[var(--k-surface-sub)] flex items-center justify-between"
			>
				<h3 class="text-[11.5px] font-semibold uppercase tracking-wider text-[var(--k-muted)]">
					DDL
				</h3>
				<button
					type="button"
					onclick={() => void copyDdl()}
					disabled={!structure.ddl}
					aria-label="Copy DDL"
					class="k-btn btn-calm h-6 px-2 text-[11px]"
				>
					{#if copiedDdl}
						<Check size={11} />
						<span>Copied</span>
					{:else}
						<Copy size={11} />
						<span>Copy DDL</span>
					{/if}
				</button>
			</div>
			<pre
				class="p-3.5 font-keel-code text-[12px] leading-relaxed overflow-x-auto bg-[var(--k-surface)] text-[var(--k-text)] whitespace-pre-wrap break-words">{structure.ddl}</pre>
		</section>
	{/if}
</div>
