<script lang="ts">
	import { Eraser, Plus, Trash2 } from 'lucide-svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import type { DbSchemaTable } from '$lib/ipc/contracts';
	import { dbStore, supportsTableDdl } from '$lib/stores/databases.svelte';

	interface Props {
		mode?: 'tables' | 'sql';
		activeDbName?: string | null;
		databases?: string[];
		onSelectDatabase?: (dbName: string) => void;
		onOpenTable?: (table: DbSchemaTable) => void;
	}

	let {
		mode = 'tables',
		activeDbName = dbStore.selectedDatabase,
		databases = dbStore.availableDatabases,
		onSelectDatabase = (db) => void dbStore.selectDatabase(db),
		onOpenTable = (tbl) => void dbStore.selectTable(tbl)
	}: Props = $props();

	const hasDb = $derived(Boolean(activeDbName && activeDbName.trim().length > 0));
	const isMongodb = $derived(dbStore.activeConnection?.engine === 'mongodb');
	const canTableDdl = $derived(
		supportsTableDdl(dbStore.activeConnection?.engine) && !dbStore.isReadOnly
	);
	const visibleTables = $derived.by(() => {
		const q = dbStore.schemaSearch.trim().toLowerCase();
		if (!q) return dbStore.tables;
		return dbStore.tables.filter(
			(t) => t.name.toLowerCase().includes(q) || t.schema.toLowerCase().includes(q)
		);
	});
	const multipleSchemas = $derived(new Set(dbStore.tables.map((t) => t.schema)).size > 1);
</script>

<aside class="h-full w-full bg-[var(--k-surface-sub)] p-3.5 space-y-2.5 overflow-y-auto k-vscroll">
	{#if hasDb}
		<div
			class="px-2 flex items-center justify-between gap-2 text-[11px] font-semibold uppercase tracking-wider text-[var(--k-muted)]"
		>
			<div class="flex items-center gap-1.5">
				<span>{isMongodb ? 'Collections' : 'Tables'}</span>
				<span class="tabular-nums">{visibleTables.length}</span>
			</div>
			{#if canTableDdl}
				<button
					type="button"
					onclick={() => dbStore.openCreateTableModal()}
					title={isMongodb ? 'Create new collection' : 'Create new table'}
					aria-label={isMongodb ? 'Create collection' : 'Create table'}
					class="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-[5px] text-[10.5px] font-semibold normal-case tracking-normal text-[var(--k-text)] bg-[var(--k-surface)] border border-[var(--k-border)] hover:border-[var(--k-border-strong)] hover:bg-[var(--k-surface-hover)] transition-colors cursor-pointer"
				>
					<Plus size={11} />
					<span>{isMongodb ? 'Collection' : 'Table'}</span>
				</button>
			{/if}
		</div>

		{#if dbStore.tables.length > 12}
			<input
				type="text"
				bind:value={dbStore.schemaSearch}
				placeholder={isMongodb ? 'Filter collections...' : 'Filter tables...'}
				aria-label={isMongodb ? 'Filter collections' : 'Filter tables'}
				class="w-full h-7 px-2.5 rounded-[6px] bg-[var(--k-surface)] border border-[var(--k-border)] text-[12px] outline-none focus:border-[var(--k-border-strong)]"
			/>
		{/if}

		{#if (!dbStore.hasLoadedTables || dbStore.loadingTables) && dbStore.tables.length === 0}
			<SkeletonRows variant="list" rows={7} />
		{:else if visibleTables.length === 0}
			<div class="px-2 py-4 text-[12px] text-[var(--k-muted)]">
				{dbStore.tables.length === 0
					? isMongodb
						? 'No collections found.'
						: 'No tables found.'
					: isMongodb
						? 'No matching collections.'
						: 'No matching tables.'}
			</div>
		{:else}
			<div class="space-y-0.5">
				{#each visibleTables as tbl (`${tbl.schema}.${tbl.name}`)}
					{@const active =
						mode === 'tables' &&
						dbStore.selectedTable?.schema === tbl.schema &&
						dbStore.selectedTable?.name === tbl.name}
					<div
						class="group flex items-center gap-1 rounded-[7px] pr-1 transition-colors {active
							? 'bg-[var(--k-surface)] text-[var(--k-text)] font-semibold shadow-[var(--k-shadow)] border border-[var(--k-border)]'
							: 'text-[var(--k-muted)] hover:text-[var(--k-text)] hover:bg-[var(--k-surface)]/60'}"
					>
						<button
							type="button"
							onclick={() => onOpenTable(tbl)}
							class="flex-1 min-w-0 flex items-center justify-between px-2.5 py-1.5 text-[12.5px] text-left cursor-pointer"
						>
							<span class="truncate">
								{multipleSchemas ? `${tbl.schema}.${tbl.name}` : tbl.name}
							</span>
							<span class="text-[11.5px] tabular-nums shrink-0 ml-2">
								{tbl.rowEstimate ?? '-'}
							</span>
						</button>
						{#if canTableDdl}
							<div
								class="flex items-center gap-0.5 shrink-0 transition-opacity {active
									? 'opacity-100'
									: 'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100'}"
							>
								<button
									type="button"
									onclick={() => dbStore.requestTruncateTable(tbl)}
									title="Truncate {tbl.name}"
									aria-label="Truncate table {tbl.name}"
									class="w-5 h-5 rounded-[5px] flex items-center justify-center text-[var(--k-muted)] hover:text-[var(--k-warning)] hover:bg-[var(--k-warning-soft)] cursor-pointer"
								>
									<Eraser size={11} />
								</button>
								<button
									type="button"
									onclick={() => dbStore.requestDropTable(tbl)}
									title="Drop {tbl.name}"
									aria-label="Drop table {tbl.name}"
									class="w-5 h-5 rounded-[5px] flex items-center justify-center text-[var(--k-muted)] hover:text-[var(--k-danger)] hover:bg-[var(--k-danger-bg)] cursor-pointer"
								>
									<Trash2 size={11} />
								</button>
							</div>
						{/if}
					</div>
				{/each}
			</div>
		{/if}
	{:else}
		<div
			class="px-2 flex items-center justify-between text-[11px] font-semibold uppercase tracking-wider text-[var(--k-muted)]"
		>
			<span>Databases</span>
			<span class="tabular-nums">{databases.length}</span>
		</div>

		{#if databases.length === 0}
			<div class="px-2 py-4 text-[12px] text-[var(--k-muted)]">No databases found.</div>
		{:else}
			<div class="space-y-0.5">
				{#each databases as d (d)}
					<button
						type="button"
						onclick={() => onSelectDatabase(d)}
						class="w-full flex items-center justify-between px-2.5 py-1.5 rounded-[7px] text-[12.5px] text-[var(--k-muted)] hover:text-[var(--k-text)] hover:bg-[var(--k-surface)] transition-colors cursor-pointer"
					>
						<span class="truncate">{d}</span>
					</button>
				{/each}
			</div>
		{/if}
	{/if}
</aside>
