<script lang="ts">
	interface Props {
		variant?: 'table' | 'container-groups' | 'list' | 'cards' | 'inspector';
		rows?: number;
		columns?: number;
		class?: string;
	}

	let {
		variant = 'table',
		rows = 5,
		columns = 5,
		class: className = ''
	}: Props = $props();

	const rowIndices = $derived(Array.from({ length: Math.max(1, rows) }, (_, idx) => idx));
	const colIndices = $derived(Array.from({ length: Math.max(2, columns) }, (_, idx) => idx));

	function widthClass(rowIdx: number, colIdx = 0): string {
		const widths = ['w-3/4', 'w-2/3', 'w-4/5', 'w-1/2', 'w-5/6'];
		return widths[(rowIdx + colIdx) % widths.length] ?? 'w-2/3';
	}
</script>

<div role="status" aria-busy="true" aria-label="Loading" class="w-full {className}">
	<span class="sr-only">Loading…</span>

	{#if variant === 'container-groups'}
		<div class="space-y-4">
			{#each [0, 1] as groupIdx (groupIdx)}
				<div class="space-y-2">
					<div class="flex items-center justify-between px-1">
						<div class="k-skeleton h-3 w-40"></div>
						<div class="k-skeleton h-5 w-24 rounded-md"></div>
					</div>
					<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden">
						{#each rowIndices as rIdx (`${groupIdx}-${rIdx}`)}
							<div class="flex items-center justify-between gap-4 px-4 py-3">
								<div class="flex min-w-0 flex-1 items-center gap-3">
									<div class="k-skeleton h-4 w-4 shrink-0 rounded"></div>
									<div class="k-skeleton h-2 w-2 shrink-0 rounded-full"></div>
									<div class="min-w-0 flex-1 space-y-1.5">
										<div class="k-skeleton h-3.5 {widthClass(rIdx, groupIdx)} max-w-[220px]"></div>
										<div class="k-skeleton h-2.5 w-36"></div>
									</div>
								</div>
								<div class="flex shrink-0 items-center gap-2">
									<div class="k-skeleton h-5 w-16 rounded-full"></div>
									<div class="k-skeleton h-7 w-14 rounded-md"></div>
								</div>
							</div>
						{/each}
					</div>
				</div>
			{/each}
		</div>
	{:else if variant === 'cards'}
		<div class="grid grid-cols-1 gap-2.5 md:grid-cols-2">
			{#each rowIndices as rIdx (rIdx)}
				<div class="k-inset-card flex items-center justify-between gap-3 p-3.5">
					<div class="min-w-0 flex-1 space-y-2">
						<div class="flex items-center gap-2">
							<div class="k-skeleton h-6 w-6 shrink-0 rounded-md"></div>
							<div class="k-skeleton h-3.5 {widthClass(rIdx)} max-w-[160px]"></div>
							<div class="k-skeleton h-5 w-12 rounded"></div>
						</div>
						<div class="k-skeleton h-2.5 w-3/4"></div>
					</div>
					<div class="flex shrink-0 items-center gap-1.5">
						<div class="k-skeleton h-7 w-14 rounded-md"></div>
						<div class="k-skeleton h-7 w-14 rounded-md"></div>
					</div>
				</div>
			{/each}
		</div>
	{:else if variant === 'list'}
		<div class="divide-y divide-[var(--k-border)] overflow-hidden">
			{#each rowIndices as rIdx (rIdx)}
				<div class="flex items-center justify-between gap-3 px-4 py-3">
					<div class="min-w-0 flex-1 space-y-1.5">
						<div class="k-skeleton h-3.5 {widthClass(rIdx)} max-w-[240px]"></div>
						<div class="k-skeleton h-2.5 w-1/2 max-w-[160px]"></div>
					</div>
					<div class="k-skeleton h-5 w-14 shrink-0 rounded"></div>
				</div>
			{/each}
		</div>
	{:else if variant === 'inspector'}
		<div class="space-y-4">
			<div class="space-y-2 border-b border-[var(--k-border)] pb-4">
				<div class="flex items-center justify-between gap-2">
					<div class="k-skeleton h-5 w-44"></div>
					<div class="k-skeleton h-5 w-16 rounded-md"></div>
				</div>
				<div class="k-skeleton h-8 w-full rounded-[8px]"></div>
			</div>
			{#each rowIndices as rIdx (rIdx)}
				<div class="flex items-center justify-between gap-3 py-1">
					<div class="k-skeleton h-3 w-24"></div>
					<div class="k-skeleton h-3 {widthClass(rIdx)} max-w-[180px]"></div>
				</div>
			{/each}
		</div>
	{:else}
		<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden">
			<div class="flex items-center justify-between gap-3 bg-[var(--k-surface-sub)] px-5 py-2.5">
				<div class="k-skeleton h-3.5 w-28"></div>
				<div class="k-skeleton h-6 w-16 rounded-md"></div>
			</div>
			{#each rowIndices as rIdx (rIdx)}
				<div class="flex items-center justify-between gap-4 px-5 py-3.5">
					<div
						class="grid min-w-0 flex-1 items-center gap-3"
						style="grid-template-columns: repeat({Math.max(1, colIndices.length - 1)}, minmax(0, 1fr));"
					>
						{#each colIndices.slice(0, -1) as cIdx (`${rIdx}-${cIdx}`)}
							<div class="k-skeleton h-3.5 {widthClass(rIdx, cIdx)}"></div>
						{/each}
					</div>
					<div class="flex shrink-0 items-center gap-2">
						<div class="k-skeleton h-7 w-14 rounded-md"></div>
					</div>
				</div>
			{/each}
		</div>
	{/if}
</div>
